//! Operates cookie banners. The rules for more than 2000 of them come from autoconsent by
//! `DuckDuckGo` (`vendor/autoconsent`). `unknown_banner.js` takes care of all others.

use super::frames::SharedFrames;
use super::visitor;
use crate::codes::Banner;
use crate::pass::Choice;
use crate::text::sanitize;
use anyhow::{Context, Result, bail};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::dom::GetContentQuadsParams;
use chromiumoxide::cdp::browser_protocol::page::{CreateIsolatedWorldParams, FrameId};
use chromiumoxide::cdp::js_protocol::runtime::{EvaluateParams, ExecutionContextId};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

const AUTOCONSENT: &str = include_str!("../../vendor/autoconsent/autoconsent.js");
const RULES: &str = include_str!("../../vendor/autoconsent/rules.json");
const BRIDGE: &str = include_str!("consent.js");
const UNKNOWN_BANNER: &str = include_str!("unknown_banner.js");

const POLL: Duration = Duration::from_millis(100);
/// A banner may take this long to disappear after the click.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
const EVALUATE_TIMEOUT: Duration = Duration::from_secs(5);
/// We look for a banner in no more frames than this.
const MAX_FRAMES: usize = 12;

/// autoconsent searches up to this often, at intervals of at least half a second.
const RETRIES: u32 = 20;

/// How thorough is the search?
#[derive(Debug, Clone, Copy)]
pub(super) struct Patience {
    /// This long we wait for a banner. Some are late.
    search: Duration,
    /// After that, this long it may take until the decision is clicked.
    click: Duration,
}

impl Patience {
    pub(super) const THOROUGH: Self = Self {
        search: Duration::from_secs(10),
        click: Duration::from_secs(20),
    };
    /// For all further pages: is the banner back?
    pub(super) const QUICK: Self = Self {
        search: Duration::from_secs(2),
        click: Duration::from_secs(10),
    };
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Message {
    Eval {
        id: String,
        code: String,
    },
    PopupFound {
        cmp: String,
    },
    OptInResult {
        cmp: String,
        result: bool,
    },
    OptOutResult {
        cmp: String,
        result: bool,
    },
    Report {
        state: State,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct State {
    lifecycle: String,
}

pub(super) struct Operator<'a> {
    page: &'a Page,
    frames: &'a SharedFrames,
    main_frame: FrameId,
    /// Our isolated world in every frame
    worlds: HashMap<FrameId, ExecutionContextId>,
}

impl<'a> Operator<'a> {
    pub(super) fn new(page: &'a Page, frames: &'a SharedFrames) -> Self {
        Self {
            page,
            frames,
            main_frame: FrameId::new(page.target_id().inner().clone()),
            worlds: HashMap::new(),
        }
    }

    /// Looks for a banner and clicks the desired decision. As long as none is in sight,
    /// `not_yet` is called again and again. Everything after that can be a consequence of
    /// the click.
    pub(super) async fn choose(
        &mut self,
        choice: Choice,
        patience: Patience,
        not_yet: impl Fn(),
    ) -> Banner {
        let script = script(choice);
        let mut deadline = Instant::now() + patience.search;
        // The outer `Option`: is there a banner? The inner one: do we know its name?
        let mut seen: Option<Option<String>> = None;
        let mut nothing_here = false;

        while Instant::now() < deadline && !nothing_here {
            self.enter_new_frames(&script).await;
            let Some(messages) = self.collect().await else {
                // The page reloads. If the banner was there already, it was our click.
                match seen {
                    Some(name) => return Banner::Clicked { name },
                    None => continue,
                }
            };
            if messages.is_empty() && seen.is_none() {
                not_yet();
            }
            for (frame, message) in messages {
                match message {
                    Message::Eval { id, code } => self.answer(&frame, &id, code).await,
                    Message::PopupFound { cmp } => {
                        seen = Some(banner_name(&cmp));
                        deadline = Instant::now() + patience.click;
                    }
                    Message::OptInResult { cmp, result: true }
                    | Message::OptOutResult { cmp, result: true } => {
                        return self.confirm(&frame, banner_name(&cmp)).await;
                    }
                    Message::OptInResult { cmp, .. } | Message::OptOutResult { cmp, .. } => {
                        seen = Some(banner_name(&cmp));
                        nothing_here = true;
                    }
                    Message::Report { state } => {
                        nothing_here |=
                            frame == self.main_frame && state.lifecycle == "nothingDetected";
                    }
                    Message::Other => {}
                }
            }
            sleep(POLL).await;
        }

        if self.click_unknown(choice).await {
            let frame = self.main_frame.clone();
            return self.confirm(&frame, seen.flatten()).await;
        }
        seen.map_or(Banner::NotFound, |name| Banner::Failed { name })
    }

    /// A click only counts if the banner is gone after it.
    async fn confirm(&self, frame: &FrameId, name: Option<String>) -> Banner {
        if self.is_gone(frame).await {
            return Banner::Clicked { name };
        }
        // If the mouse click fails, the banner stays open, and we will see that right away.
        let _ = self.click_with_mouse(frame).await;
        if self.is_gone(frame).await {
            Banner::Clicked { name }
        } else {
            Banner::Failed { name }
        }
    }

    async fn is_gone(&self, frame: &FrameId) -> bool {
        let deadline = Instant::now() + CLOSE_LIMIT;
        while Instant::now() < deadline {
            let Some(context) = self.worlds.get(frame) else {
                return true;
            };
            // If the frame does not answer anymore, the page has reloaded after the click.
            if !matches!(
                self.evaluate("crumbscanIsOpen()", *context).await,
                Ok(Value::Bool(true))
            ) {
                return true;
            }
            sleep(POLL).await;
        }
        false
    }

    async fn click_with_mouse(&self, frame: &FrameId) -> Result<()> {
        let context = self.worlds.get(frame).context("the frame is gone")?;
        let mut params = EvaluateParams::new("crumbscanTarget()");
        params.context_id = Some(*context);
        let button = self.page.execute(params).await?.result.result.object_id;
        // This takes the position of embedded frames into account.
        let params = GetContentQuadsParams {
            object_id: Some(button.context("the button is covered")?),
            ..GetContentQuadsParams::default()
        };
        let quads = self.page.execute(params).await?.result.quads;
        let corners = quads.first().context("the button is not visible")?;
        let &[left, top, _, _, right, bottom, ..] = corners.inner().as_slice() else {
            bail!("unexpected position of the button");
        };
        visitor::click(
            self.page,
            f64::midpoint(left, right),
            f64::midpoint(top, bottom),
        )
        .await
    }

    async fn enter_new_frames(&mut self, script: &str) {
        for frame in self.page.frames().await.unwrap_or_default() {
            if self.worlds.len() >= MAX_FRAMES || self.worlds.contains_key(&frame) {
                continue;
            }
            let mut params = CreateIsolatedWorldParams::new(frame.clone());
            params.world_name = Some("crumbscan-banner".to_owned());
            // If a frame is just vanishing, there is nothing to click in it.
            if let Ok(world) = self.page.execute(params).await {
                let context = world.result.execution_context_id;
                self.worlds.insert(frame, context);
                let _ = self.evaluate(script, context).await;
            }
        }
    }

    /// `None`: the page has reloaded meanwhile.
    async fn collect(&mut self) -> Option<Vec<(FrameId, Message)>> {
        let mut messages = Vec::new();
        for (frame, context) in self.worlds.clone() {
            let inbox = self.evaluate("crumbscanInbox.splice(0)", context).await;
            let Ok(Value::Array(inbox)) = inbox else {
                self.worlds.remove(&frame);
                if frame == self.main_frame {
                    return None;
                }
                continue;
            };
            messages.extend(
                inbox
                    .into_iter()
                    .filter_map(|message| serde_json::from_value(message).ok())
                    .map(|message| (frame.clone(), message)),
            );
        }
        Some(messages)
    }

    /// Some rules have to look something up in the world of the page itself.
    async fn answer(&self, frame: &FrameId, id: &str, code: String) {
        let result = match self.frames.page_context(frame) {
            Some(context) => self.evaluate(&code, context).await.unwrap_or_default(),
            None => Value::Bool(false),
        };
        if let Some(context) = self.worlds.get(frame) {
            let answer = json!({ "type": "evalResp", "id": id, "result": result });
            let _ = self
                .evaluate(&format!("autoconsentReceiveMessage({answer})"), *context)
                .await;
        }
    }

    async fn click_unknown(&self, choice: Choice) -> bool {
        let Some(context) = self.worlds.get(&self.main_frame) else {
            return false;
        };
        let choice = match choice {
            Choice::Accept => "accept",
            Choice::Reject => "reject",
        };
        let script = format!("{UNKNOWN_BANNER}('{choice}')");
        let clicked = self.evaluate(&script, *context).await;
        matches!(clicked, Ok(Value::Bool(true)))
    }

    async fn evaluate(&self, script: &str, context: ExecutionContextId) -> Result<Value> {
        let mut params = EvaluateParams::new(script);
        params.context_id = Some(context);
        params.await_promise = Some(true);
        params.return_by_value = Some(true);
        let answer = timeout(EVALUATE_TIMEOUT, self.page.execute(params)).await??;
        Ok(answer.result.result.value.unwrap_or_default())
    }
}

/// This is what autoconsent calls banners it recognised by their text: `HEURISTIC-REJECT`
fn banner_name(cmp: &str) -> Option<String> {
    (!cmp.starts_with("HEURISTIC")).then(|| sanitize(cmp))
}

fn script(choice: Choice) -> String {
    let action = match choice {
        Choice::Accept => "optIn",
        Choice::Reject => "optOut",
    };
    // The braces make it possible to run the script on the same page again. The final `null`
    // keeps Chromium from sending back a huge result.
    format!(
        "{{ const CRUMBSCAN = {{ action: '{action}', retries: {RETRIES}, rules: {RULES} }};\n\
         {BRIDGE}\n{AUTOCONSENT}\n}} null"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_complete() {
        let rules: Value = serde_json::from_str(RULES).unwrap();
        let rules = rules["autoconsent"].as_array().unwrap();
        assert!(rules.len() > 1000);
        let ccm19 = rules.iter().find(|rule| rule["name"] == "ccm19").unwrap();
        assert!(ccm19["optIn"].is_array() && ccm19["optOut"].is_array());
    }

    #[test]
    fn unknown_messages_are_ignored() {
        let parse = |text| serde_json::from_str::<Message>(text).unwrap();
        assert!(matches!(
            parse(r#"{"type":"cmpDetected","cmp":"x"}"#),
            Message::Other
        ));
        assert!(matches!(
            parse(r#"{"type":"optInResult","cmp":"x","result":true,"url":"y"}"#),
            Message::OptInResult { result: true, .. }
        ));
    }
}
