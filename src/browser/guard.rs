//! Write protection: the browser only sends what a mere visit would send.
//!
//! Trackers and many contents load by POST. That is allowed, otherwise everything after it
//! would be missing in the report. Never allowed are submitted forms, changes by PUT or
//! DELETE, and data to addresses of the website that sound like an order, an account or a
//! message.
//!
//! Requests are intercepted for the whole browser and not per tab. Only this way service
//! workers, shared workers and data sent while leaving a page are covered, too.

use super::recording::{Initiator, Request, Scan, SharedRecording, Status, type_name};
use crate::codes::Problem;
use crate::scope::Scope;
use anyhow::Result;
use chromiumoxide::Browser;
use chromiumoxide::cdp::browser_protocol::browser::BrowserContextId;
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EnableParams, EventRequestPaused, FailRequestParams,
};
use chromiumoxide::cdp::browser_protocol::network::{ErrorReason, ResourceType};
use chromiumoxide::cdp::browser_protocol::target::EventTargetCreated;
use chromiumoxide::listeners::EventStream;
use futures::StreamExt;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::sleep;
use url::Url;

/// A new worker can send requests before we know about it.
const ATTEMPTS: usize = 10;
const ATTEMPT_PAUSE: Duration = Duration::from_millis(20);

/// An open tab, as far as the guard needs to know it.
#[derive(Debug)]
pub(super) struct TabRef {
    pub(super) id: String,
    pub(super) profile: BrowserContextId,
    pub(super) recording: SharedRecording,
}

pub(super) struct ReadOnlyGuard<'a> {
    browser: &'a Browser,
    scope: &'a Scope,
    paused: Mutex<Option<EventStream<EventRequestPaused>>>,
    created: Mutex<Option<EventStream<EventTargetCreated>>>,
    tabs: Mutex<Vec<TabRef>>,
    /// Which profile, and so which tab, does a worker belong to?
    workers: Mutex<HashMap<String, BrowserContextId>>,
    /// Requests for which no tab was found
    unassigned: Mutex<Vec<Request>>,
}

impl<'a> ReadOnlyGuard<'a> {
    /// From here on, the browser holds every request until [`Self::run`] decides.
    pub(super) async fn enable(browser: &'a Browser, scope: &'a Scope) -> Result<Self> {
        let paused = browser.event_listener::<EventRequestPaused>().await?;
        let created = browser.event_listener::<EventTargetCreated>().await?;
        browser.execute(EnableParams::default()).await?;
        Ok(Self {
            browser,
            scope,
            paused: Mutex::new(Some(paused)),
            created: Mutex::new(Some(created)),
            tabs: Mutex::default(),
            workers: Mutex::default(),
            unassigned: Mutex::default(),
        })
    }

    pub(super) fn register(&self, tab: TabRef) {
        lock(&self.tabs).push(tab);
    }

    pub(super) fn unregister(&self, id: &str) {
        lock(&self.tabs).retain(|tab| tab.id != id);
    }

    /// Runs until the browser is closed.
    pub(super) async fn run(&self) {
        let (paused, created) = (lock(&self.paused).take(), lock(&self.created).take());
        let (Some(paused), Some(created)) = (paused, created) else {
            return;
        };
        let decisions = paused.for_each_concurrent(None, |event| async move {
            self.decide(&event).await;
        });
        let workers = created.for_each(|event| async move {
            let target = &event.target_info;
            if target.r#type.ends_with("worker")
                && let Some(profile) = &target.browser_context_id
            {
                lock(&self.workers).insert(target.target_id.inner().clone(), profile.clone());
            }
        });
        futures::join!(decisions, workers);
    }

    async fn decide(&self, event: &EventRequestPaused) {
        let method = event.request.method.as_str();
        let is_allowed = is_allowed(method, &event.request.url, &event.resource_type, self.scope);

        // The tab itself sees requests with a network ID. We report all others to it.
        if event.network_id.is_none() {
            let kind = type_name(&event.resource_type, true);
            let frame = event.frame_id.inner();
            let is_worker = lock(&self.workers).contains_key(frame);
            let initiator = Initiator::without_stack(if is_worker { "worker" } else { "other" });
            if let Some(mut request) = Request::new(&event.request.url, method, &kind, initiator) {
                if !is_allowed {
                    request.status = Status::Withheld;
                }
                self.assign(frame, request).await;
            }
        }

        let id = event.request_id.clone();
        // Only fails if the page is gone by now, and the request with it.
        if is_allowed {
            let _ = self.browser.execute(ContinueRequestParams::new(id)).await;
        } else {
            let refuse = FailRequestParams::new(id, ErrorReason::BlockedByClient);
            let _ = self.browser.execute(refuse).await;
        }
    }

    async fn assign(&self, frame: &str, request: Request) {
        for _ in 0..ATTEMPTS {
            if let Some(recording) = self.recording_of(frame) {
                recording.lock().add_without_id(request);
                return;
            }
            sleep(ATTEMPT_PAUSE).await;
        }
        lock(&self.unassigned).push(request);
    }

    /// Nothing may disappear silently: what belongs to no tab is listed at the start page.
    pub(super) fn unassigned(&self, start: &Url) -> Option<Scan> {
        let requests = std::mem::take(&mut *lock(&self.unassigned));
        if requests.is_empty() {
            return None;
        }
        let mut scan = Scan::new(start.clone());
        scan.problem = Some(Problem::UnassignedRequests {
            count: requests.len(),
        });
        scan.requests = requests;
        Some(scan)
    }

    fn recording_of(&self, frame: &str) -> Option<SharedRecording> {
        let profile = lock(&self.workers).get(frame).cloned();
        lock(&self.tabs)
            .iter()
            .find(|tab| {
                tab.id == frame
                    || profile.as_ref() == Some(&tab.profile)
                    || tab.recording.lock().has_frame(frame)
            })
            .map(|tab| tab.recording.clone())
    }
}

fn is_allowed(method: &str, url: &str, kind: &ResourceType, scope: &Scope) -> bool {
    match method {
        "GET" | "HEAD" | "OPTIONS" => true,
        // A page opened by POST is a submitted form.
        "POST" => {
            *kind != ResourceType::Document
                && Url::parse(url).is_ok_and(|url| scope.may_receive_data(&url))
        }
        _ => false,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_visit_sends_is_allowed() {
        let scope = Scope::new("https://shop.test", &[]).unwrap();
        let allowed = |method, url, kind| is_allowed(method, url, &kind, &scope);
        let (tracker, shop) = ("https://tracker.test/c", "https://shop.test/graphql");

        assert!(allowed("GET", shop, ResourceType::Document));
        assert!(allowed("POST", tracker, ResourceType::Ping));
        assert!(allowed("POST", shop, ResourceType::Fetch));
        assert!(!allowed("POST", shop, ResourceType::Document));
        assert!(!allowed("POST", tracker, ResourceType::Document));
        assert!(!allowed(
            "POST",
            "https://shop.test/order",
            ResourceType::Fetch
        ));
        assert!(!allowed("DELETE", tracker, ResourceType::Fetch));
        assert!(!allowed("PUT", shop, ResourceType::Xhr));
    }
}
