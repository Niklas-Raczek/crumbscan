//! A browser tab that visits one page after the other.

use super::consent::{Operator, Patience};
use super::frames::SharedFrames;
use super::guard::{ReadOnlyGuard, TabRef};
use super::recording::{
    BINDING, Cookie, Initiator, Recording, Request, Scan, SharedRecording, Store, Stored,
};
use super::{Options, Visit, visitor};
use crate::codes::{Banner, Problem};
use crate::pace::Pace;
use crate::pass::{Choice, Moment, Pass};
use crate::refusal::Refusal;
use crate::scope::{Relation, Scope};
use crate::text::sanitize;
use anyhow::{Result, anyhow};
use chromiumoxide::cdp::IntoEventKind;
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use chromiumoxide::cdp::browser_protocol::network;
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, CreateIsolatedWorldParams, DialogType,
    EventJavascriptDialogOpening, FrameId, HandleJavaScriptDialogParams,
};
use chromiumoxide::cdp::browser_protocol::storage::{
    ClearCookiesParams, ClearDataForOriginParams, GetCookiesParams,
};
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams, SetAutoAttachParams,
};
use chromiumoxide::cdp::js_protocol::runtime::{
    AddBindingParams, EvaluateParams, EventExecutionContextCreated,
};
use chromiumoxide::{Browser, Page};
use futures::StreamExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::{sleep, timeout};
use url::Url;

/// Permanent connections never finish, so at some point mere silence is enough.
const QUIET_IS_ENOUGH: Duration = Duration::from_secs(5);
const ACTIVITY_LIMIT: Duration = Duration::from_secs(10);
/// An embedded page that does not answer must not hold up the others for long.
const FRAME_LIMIT: Duration = Duration::from_secs(2);
/// We look into the stores of no more embedded pages than this.
const MAX_FRAMES: usize = 30;

/// On the first page of every layout we stay longer by this factor. Some scripts start with a
/// delay, and equal scripts have equal delays.
const SAMPLE_FACTOR: u32 = 3;
/// This is how Chromium reports that the website does not answer at all.
const NO_ANSWER: [&str; 5] = [
    "ERR_CONNECTION",
    "ERR_TIMED_OUT",
    "ERR_TUNNEL",
    "ERR_EMPTY_RESPONSE",
    "ERR_PROXY",
];
/// How often a tab tries to click its decision in the banner.
pub(super) const CONSENT_ATTEMPTS: usize = 3;

const PROBE_JS: &str = include_str!("probe.js");

/// Scrolls through the page, so that lazy images and embedded content load as well.
const SCROLL_JS: &str = "(async () => {
    const end = Math.min(document.documentElement.scrollHeight, 40000);
    for (let y = 0; y < end; y += 700) { scrollTo(0, y); await new Promise(r => setTimeout(r, 25)); }
    scrollTo(0, 0);
})()";

const LINKS_JS: &str = "(() => ({
    links: [...document.querySelectorAll('a[href], area[href]')].slice(0, 20000)
        .map(a => String(a.href).slice(0, 2000)),
    // An ordinary profile connects to these, ours does not.
    preconnects: [...document.querySelectorAll('link[rel~=preconnect]')].slice(0, 100)
        .map(link => String(link.href).slice(0, 2000)),
}))()";

/// Reads names only, never values. The limits protect against deliberately huge lists.
const STORAGE_JS: &str = "(async () => {
    const names = list => list.slice(0, 1000).map(name => String(name).slice(0, 300));
    const keys = get => { try { return names(Object.keys(get())); } catch { return []; } };
    let indexed_db = [];
    try { indexed_db = names((await indexedDB.databases()).map(d => d.name)); } catch {}
    const local_storage = keys(() => localStorage);
    const session_storage = keys(() => sessionStorage);
    return { origin: self.origin, local_storage, session_storage, indexed_db };
})()";
const CLEAR_STORAGE_JS: &str = "for (const name of ['localStorage', 'sessionStorage']) {
    try { self[name].clear(); } catch {}
}";

#[derive(Debug, Default, Deserialize)]
struct Links {
    links: Vec<String>,
    preconnects: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FrameStorage {
    origin: String,
    local_storage: Vec<String>,
    session_storage: Vec<String>,
    indexed_db: Vec<String>,
}

/// What came out of the click on a banner.
pub(super) struct Decision {
    pub(super) scan: Scan,
    pub(super) banner: Banner,
    /// Hosts that were requested before the click
    pub(super) before_click: BTreeSet<String>,
    /// `false`: the tab hangs or has crashed
    pub(super) is_usable: bool,
}

pub(super) struct Tab<'a> {
    browser: &'a Browser,
    guard: &'a ReadOnlyGuard<'a>,
    page: Page,
    recording: SharedRecording,
    frames: SharedFrames,
    /// Every tab has a profile of its own, with its own cookies and stores.
    profile: BrowserContextId,
    pass: Pass,
    /// After a decision, cookies and stores are kept like those of a real visitor. They are
    /// assigned to the pages that set or renewed them, not to every page that follows.
    known_cookies: HashMap<(String, String, String), u64>,
    known_storage: HashSet<(Store, String, String)>,
}

impl<'a> Tab<'a> {
    pub(super) async fn open(
        browser: &'a Browser,
        guard: &'a ReadOnlyGuard<'a>,
        pass: Pass,
        version: &str,
        scope: &Scope,
        options: &Options,
        shared_pace: &Arc<Pace>,
    ) -> Result<Self> {
        let profile = browser
            .create_browser_context(CreateBrowserContextParams::default())
            .await?;
        let downloads = SetDownloadBehaviorParams::builder()
            .behavior(SetDownloadBehaviorBehavior::Deny)
            .browser_context_id(profile.clone())
            .build()
            .map_err(|error| anyhow!(error))?;
        browser.execute(downloads).await?;

        let target = CreateTargetParams::builder()
            .url("about:blank")
            .browser_context_id(profile.clone())
            .build()
            .map_err(|error| anyhow!(error))?;
        let page = browser.new_page(target).await?;
        let recording = SharedRecording::default();
        guard.register(TabRef {
            id: page.target_id().inner().clone(),
            profile: profile.clone(),
            recording: recording.clone(),
        });

        let tab = Self {
            browser,
            guard,
            page,
            recording,
            frames: SharedFrames::default(),
            profile,
            pass,
            known_cookies: HashMap::new(),
            known_storage: HashSet::new(),
        };
        tab.observe(Recording::on_request).await?;
        let counter = Arc::clone(shared_pace);
        tab.observe(move |recording, event| recording.on_headers(event, &counter))
            .await?;
        let (scope, counter) = (scope.clone(), Arc::clone(shared_pace));
        tab.observe(move |recording, event| recording.on_response(event, &scope, &counter))
            .await?;
        tab.observe(Recording::on_finished).await?;
        tab.observe(Recording::on_failed).await?;
        tab.observe(Recording::on_socket).await?;
        tab.observe(Recording::on_report).await?;
        tab.close_dialogs().await?;
        tab.follow_frames().await?;
        // Otherwise the library attaches itself to service workers and pauses them. Then we
        // would not see what they load.
        tab.page
            .execute(SetAutoAttachParams::new(false, false))
            .await?;
        tab.page.execute(network::EnableParams::default()).await?;
        tab.page.execute(AddBindingParams::new(BINDING)).await?;
        let probe = AddScriptToEvaluateOnNewDocumentParams::new(PROBE_JS);
        tab.page.execute(probe).await?;
        visitor::become_visitor(&tab.page, pass.device, version, options).await?;
        Ok(tab)
    }

    /// Closes the tab with its profile, even if the page in it hangs.
    pub(super) async fn close(self) {
        self.guard.unregister(self.main_frame());
        let _ = self.browser.dispose_browser_context(self.profile).await;
    }

    fn main_frame(&self) -> &str {
        self.page.target_id().inner()
    }

    /// Passes every event of one kind to the recording.
    async fn observe<E: IntoEventKind + Unpin>(
        &self,
        handle: impl Fn(&mut Recording, &E) + Send + 'static,
    ) -> Result<()> {
        let mut events = self.page.event_listener::<E>().await?;
        let recording = self.recording.clone();
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                handle(&mut recording.lock(), &event);
            }
        });
        Ok(())
    }

    async fn follow_frames(&self) -> Result<()> {
        let mut created = self
            .page
            .event_listener::<EventExecutionContextCreated>()
            .await?;
        let frames = self.frames.clone();
        tokio::spawn(async move {
            while let Some(event) = created.next().await {
                frames.on_created(&event);
            }
        });
        Ok(())
    }

    /// An open `alert()` would stop the page forever.
    async fn close_dialogs(&self) -> Result<()> {
        let mut dialogs = self
            .page
            .event_listener::<EventJavascriptDialogOpening>()
            .await?;
        let page = self.page.clone();
        tokio::spawn(async move {
            while let Some(dialog) = dialogs.next().await {
                // Confirm "Leave this page?", decline everything else.
                let accept = dialog.r#type == DialogType::Beforeunload;
                let _ = page
                    .execute(HandleJavaScriptDialogParams::new(accept))
                    .await;
            }
        });
        Ok(())
    }

    /// Opens a page and makes a decision in the cookie banner. The scan contains only what
    /// happened after the click.
    pub(super) async fn decide(
        &mut self,
        url: &Url,
        choice: Choice,
        options: &Options,
    ) -> Decision {
        let mut scan = Scan::new(url.clone());
        self.recording.start(self.main_frame());
        self.open_page(&mut scan, options).await;
        self.wait_until_quiet(options).await;

        let mut operator = Operator::new(&self.page, &self.frames);
        let recording = self.recording.clone();
        let not_yet = || recording.lock().forget();
        let banner = operator.choose(choice, Patience::THOROUGH, not_yet).await;
        if matches!(banner, Banner::Clicked { .. })
            && let Err(problem) = self
                .look_around(&mut scan, options.stay * SAMPLE_FACTOR, options)
                .await
        {
            scan.problem = Some(problem);
        }
        let before_click = self.recording.lock().hosts_before_click();
        let is_usable = self.leave(&mut scan, options).await;
        Decision {
            scan,
            banner,
            before_click,
            is_usable,
        }
    }

    /// Visits a page. `false`: the tab is not usable anymore.
    pub(super) async fn scan(
        &mut self,
        visit: &Visit,
        scope: &Scope,
        options: &Options,
    ) -> (Scan, bool) {
        let mut scan = Scan::new(visit.url.clone());
        let stay = options.stay * if visit.is_sample { SAMPLE_FACTOR } else { 1 };
        self.recording.start(self.main_frame());
        self.open_page(&mut scan, options).await;
        if let Err(problem) = self.look_around(&mut scan, stay, options).await {
            scan.problem = Some(problem);
        }
        let mut is_clean = self.leave(&mut scan, options).await;
        if self.pass.moment == Moment::BeforeConsent {
            is_clean &= self.clean_up(&scan.requests, scope).await.is_ok();
        }
        (scan, is_clean)
    }

    /// Even if the page does not finish loading, we evaluate what happened until then.
    async fn open_page(&self, scan: &mut Scan, options: &Options) {
        match timeout(options.timeout, self.page.goto(scan.url.as_str())).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                let detail = sanitize(&error.to_string());
                if NO_ANSWER.iter().any(|code| detail.contains(code)) {
                    let address = scan.url.to_string();
                    scan.refusal = Some((address, Refusal::no_answer(&detail)));
                }
                scan.problem = Some(Problem::LoadFailed { detail });
            }
            Err(_) => {
                let seconds = options.timeout.as_secs();
                scan.problem = Some(Problem::Timeout { seconds });
            }
        }
        scan.status = self.recording.lock().status();
        if let Some(status) = scan.status.filter(|status| *status >= 400) {
            scan.problem = Some(Problem::HttpStatus { status });
        }
    }

    /// Stays for a while, behaves like a visitor and collects what is there.
    async fn look_around(
        &self,
        scan: &mut Scan,
        stay: Duration,
        options: &Options,
    ) -> Result<(), Problem> {
        let arrived = Instant::now();
        self.wait_until_quiet(options).await;
        let _ = timeout(ACTIVITY_LIMIT, async {
            visitor::show_activity(&self.page, self.pass.device).await?;
            self.evaluate::<()>(self.main_frame(), SCROLL_JS).await
        })
        .await;
        if let Some(choice) = self.pass.moment.choice() {
            // The decision should still apply. If the banner returns anyway, we click again
            // and write it down.
            let mut operator = Operator::new(&self.page, &self.frames);
            let banner = operator.choose(choice, Patience::QUICK, || {}).await;
            scan.banner_returned = banner != Banner::NotFound;
        }
        sleep(stay.saturating_sub(arrived.elapsed())).await;
        self.wait_until_quiet(options).await;

        let failed = |error: anyhow::Error| Problem::BrowserError {
            detail: sanitize(&format!("{error:#}")),
        };
        scan.cookies = self.cookies().await.map_err(failed)?;
        let found = timeout(
            options.timeout,
            self.evaluate::<Links>(self.main_frame(), LINKS_JS),
        )
        .await
        .map_err(|_| Problem::Unresponsive)?;
        let found = found.map_err(failed)?.unwrap_or_default();
        scan.links = found.links;
        let preconnects = found.preconnects.iter();
        scan.requests.extend(
            preconnects
                .filter_map(|url| Request::new(url, "GET", "preconnect", Initiator::unknown())),
        );
        self.read_storage(scan).await;
        Ok(())
    }

    /// Reads the stores of the page and of everything embedded in it.
    async fn read_storage(&self, scan: &mut Scan) {
        let is_first_visit = self.pass.moment == Moment::BeforeConsent;
        let frames = self.page.frames().await.unwrap_or_default();
        let mut seen = HashSet::new();
        for frame in frames.iter().take(MAX_FRAMES) {
            let frame = frame.inner();
            let found = self.evaluate::<FrameStorage>(frame, STORAGE_JS);
            // If an embedded page is gone by now, there is nothing to read there.
            let Ok(Ok(Some(found))) = timeout(FRAME_LIMIT, found).await else {
                continue;
            };
            if is_first_visit {
                // The next page starts with empty stores again.
                let clear = self.evaluate::<()>(frame, CLEAR_STORAGE_JS);
                let _ = timeout(FRAME_LIMIT, clear).await;
            }
            for (store, names) in [
                (Store::LocalStorage, &found.local_storage),
                (Store::SessionStorage, &found.session_storage),
                (Store::IndexedDb, &found.indexed_db),
            ] {
                for name in names {
                    // Several frames can share the same stores.
                    let (origin, name) = (found.origin.clone(), sanitize(name));
                    if seen.insert((store, origin.clone(), name.clone())) {
                        scan.storage.push(Stored {
                            store,
                            origin,
                            name,
                            set_by: BTreeSet::new(),
                        });
                    }
                }
            }
        }
    }

    /// Keeps what this page has set, renewed or changed.
    fn keep_only_news(&mut self, scan: &mut Scan) {
        scan.cookies.retain(|cookie| {
            let key = (
                cookie.name.clone(),
                cookie.domain.clone(),
                cookie.path.clone(),
            );
            let old = self.known_cookies.insert(key, cookie.fingerprint);
            old != Some(cookie.fingerprint) || !cookie.set_by.is_empty()
        });
        scan.storage.retain(|entry| {
            let key = (entry.store, entry.origin.clone(), entry.name.clone());
            self.known_storage.insert(key) || !entry.set_by.is_empty()
        });
    }

    /// Leaves the page and only evaluates after that: some trackers send data meanwhile.
    async fn leave(&mut self, scan: &mut Scan, options: &Options) -> bool {
        let left = timeout(options.timeout, self.page.goto("about:blank")).await;
        let is_usable = matches!(left, Ok(Ok(_)));
        sleep(Duration::from_millis(50)).await;
        let recording = self.recording.take();
        if scan.refusal.is_none() {
            scan.refusal = recording.refusal();
        }
        scan.website_requests = recording.website_requests();
        recording.finish(scan);
        if self.pass.moment != Moment::BeforeConsent {
            self.keep_only_news(scan);
        }
        is_usable
    }

    async fn cookies(&self) -> Result<Vec<Cookie>> {
        let query = GetCookiesParams::builder()
            .browser_context_id(self.profile.clone())
            .build();
        let answer = self.browser.execute(query).await?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        Ok(answer
            .result
            .cookies
            .iter()
            .map(|cookie| read_cookie(cookie, now))
            .collect())
    }

    /// Runs a script in an isolated world. There the page cannot replace any functions to
    /// foist wrong results on us.
    async fn evaluate<T: DeserializeOwned>(&self, frame: &str, script: &str) -> Result<Option<T>> {
        let world = self
            .page
            .execute(CreateIsolatedWorldParams::new(FrameId::new(frame)))
            .await?;
        let params = EvaluateParams::builder()
            .expression(script)
            .context_id(world.result.execution_context_id)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .map_err(|error| anyhow!(error))?;
        let answer = self.page.execute(params).await?;
        let value = answer.result.result.value;
        Ok(value.and_then(|value| serde_json::from_value(value).ok()))
    }

    async fn wait_until_quiet(&self, options: &Options) {
        let deadline = Instant::now() + options.timeout;
        while Instant::now() < deadline {
            let is_quiet = {
                let recording = self.recording.lock();
                let quiet_for = recording
                    .last_change()
                    .map_or(options.settle, |at| at.elapsed());
                quiet_for >= options.settle
                    && (quiet_for >= QUIET_IS_ENOUGH || !recording.is_loading())
            };
            if is_quiet {
                return;
            }
            sleep(Duration::from_millis(40)).await;
        }
    }

    /// Deletes cookies and stores but keeps the file cache. The next page starts like a first
    /// visit, without downloading every file again.
    async fn clean_up(&self, requests: &[Request], scope: &Scope) -> Result<()> {
        let cookies = ClearCookiesParams::builder()
            .browser_context_id(self.profile.clone())
            .build();
        self.browser.execute(cookies).await?;

        let mut origins = BTreeSet::from([scope.base().origin().ascii_serialization()]);
        origins.extend(
            requests
                .iter()
                .filter(|request| {
                    matches!(request.kind.as_str(), "document" | "iframe")
                        || scope.relation(&request.host) != Relation::ThirdParty
                })
                .filter_map(|request| Url::parse(&request.url).ok())
                .map(|url| url.origin().ascii_serialization()),
        );
        for origin in origins {
            let storage = "local_storage,indexeddb,service_workers,cache_storage,file_systems";
            self.page
                .execute(ClearDataForOriginParams::new(origin, storage))
                .await?;
        }
        Ok(())
    }
}

fn read_cookie(cookie: &network::Cookie, now: f64) -> Cookie {
    #[expect(clippy::cast_possible_truncation, reason = "whole seconds are enough")]
    let lifetime = |expires: f64| (expires - now).round() as i64;
    let mut hasher = DefaultHasher::new();
    (&cookie.value, cookie.expires.to_bits()).hash(&mut hasher);
    Cookie {
        name: sanitize(&cookie.name),
        domain: sanitize(cookie.domain.trim_start_matches('.')),
        path: sanitize(&cookie.path),
        lifetime: (!cookie.session).then(|| lifetime(cookie.expires)),
        size: cookie.size,
        http_only: cookie.http_only,
        secure: cookie.secure,
        same_site: cookie
            .same_site
            .as_ref()
            .map(|value| value.as_ref().to_ascii_lowercase()),
        partitioned: cookie.partition_key.is_some(),
        set_by: BTreeSet::new(),
        fingerprint: hasher.finish(),
    }
}
