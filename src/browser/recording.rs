//! Collects what a tab does while it shows a page.

use crate::codes::Problem;
use crate::pace::Pace;
use crate::refusal::{self, Kind, Refusal};
use crate::scope::{Relation, Scope};
use crate::text::{redact_query, sanitize};
use chromiumoxide::cdp::browser_protocol::network::{self, InitiatorType, ResourceType};
use chromiumoxide::cdp::js_protocol::runtime::{EventBindingCalled, StackTrace};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use url::Url;

/// We record no more requests than this per page.
const MAX_REQUESTS: usize = 10_000;
const MAX_REPORTS: usize = 5_000;
/// The longest chain of files that called each other.
const MAX_STACK: usize = 5;
/// Stands for the page itself in a stack: its markup or a script inside of it.
const PAGE: &str = "page";
/// The function through which `probe.js` sends its reports.
pub(super) const BINDING: &str = "crumbscanReport";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Requested,
    /// Prevented by the browser, for example because of the website's CSP
    Prevented,
    /// Stopped by the scanner. A visitor would have sent it.
    Withheld,
}

/// What caused a request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Initiator {
    /// `parser` (markup or stylesheet), `script`, `redirect`, `preload`, `worker` or `other`
    #[serde(rename = "type")]
    kind: &'static str,
    /// The file that caused it first, then the files that called it
    stack: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) url: String,
    pub(crate) host: String,
    pub(crate) method: String,
    /// `script`, `image`, `font`, `xhr` ...
    pub(crate) kind: String,
    pub(crate) initiator: Initiator,
    pub(crate) status: Status,
    /// Why the browser prevented it
    pub(crate) prevented_by: Option<String>,
}

/// Who set a cookie or stored something.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Setter {
    /// The answer to a request, `page` = the page itself
    Response { url: String },
    /// A script: the calling file first, then the files that called it
    Script { stack: Vec<String> },
}

#[derive(Debug, Clone)]
pub(crate) struct Cookie {
    pub(crate) name: String,
    pub(crate) domain: String,
    pub(crate) path: String,
    /// In seconds, `None` = until the browser is closed
    pub(crate) lifetime: Option<i64>,
    pub(crate) size: i64,
    pub(crate) http_only: bool,
    pub(crate) secure: bool,
    pub(crate) same_site: Option<String>,
    pub(crate) partitioned: bool,
    pub(crate) set_by: BTreeSet<Setter>,
    /// Changes with every new value or expiry. Never leaves the memory.
    pub(super) fingerprint: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Store {
    LocalStorage,
    SessionStorage,
    IndexedDb,
}

/// An entry in one of the stores of the browser.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub(crate) store: Store,
    pub(crate) origin: String,
    pub(crate) name: String,
    pub(crate) set_by: BTreeSet<Setter>,
}

/// The result of a page. We never read out the values of cookies or stores.
#[derive(Debug)]
pub(crate) struct Scan {
    pub(crate) url: Url,
    pub(crate) requests: Vec<Request>,
    pub(crate) cookies: Vec<Cookie>,
    pub(crate) storage: Vec<Stored>,
    /// Functions that reveal something about the device, and who called them
    pub(crate) api_calls: BTreeSet<(String, Vec<String>)>,
    pub(crate) links: Vec<String>,
    pub(crate) problem: Option<Problem>,
    /// Status of the page itself, for example 200 or 403
    pub(crate) status: Option<u16>,
    /// The banner was there again although the visitor had already decided
    pub(crate) banner_returned: bool,
    /// The website refused the page or one of its files: (address, reason)
    pub(crate) refusal: Option<(String, Refusal)>,
    /// Requests that really reached the website, without those served from the cache
    pub(crate) website_requests: usize,
}

impl Scan {
    pub(super) fn new(url: Url) -> Self {
        Self {
            url,
            requests: Vec::new(),
            cookies: Vec::new(),
            storage: Vec::new(),
            api_calls: BTreeSet::new(),
            links: Vec::new(),
            problem: None,
            status: None,
            banner_returned: false,
            refusal: None,
            website_requests: 0,
        }
    }
}

/// A message from `probe.js`.
#[derive(Debug, Deserialize)]
struct Report {
    #[serde(flatten)]
    kind: ReportKind,
    name: String,
    stack: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ReportKind {
    Cookie {
        host: String,
    },
    LocalStorage {
        origin: String,
    },
    SessionStorage {
        origin: String,
    },
    IndexedDb {
        origin: String,
    },
    Api,
    /// A server for WebRTC
    Peer,
}

/// A request, its ID and its position if the ID occurs several times because of redirects.
#[derive(Debug)]
struct Cause {
    id: String,
    position: usize,
}

/// Every kind of event arrives on a channel of its own, so "finished" can come before
/// "started". Therefore everything is stored separately by ID and only put together in
/// [`Recording::finish`].
#[derive(Debug, Default)]
pub(super) struct Recording {
    active: bool,
    main_frame: String,
    /// The address of the page itself, after all redirects
    page: Option<String>,
    /// An ID occurs several times in case of redirects.
    requests: Vec<(String, Request)>,
    /// Workers have no network ID, the guard reports them directly.
    without_id: Vec<Request>,
    closed: HashSet<String>,
    /// Requests that were stopped, by whomever
    stopped: HashMap<String, network::BlockedReason>,
    /// Cookies in answers: (request, name of the cookie)
    set_cookies: Vec<(Cause, String)>,
    /// How many answers have arrived for an ID?
    answered: HashMap<String, usize>,
    /// Reports from `probe.js` about cookies: (host, name, stack)
    script_cookies: Vec<(String, String, Vec<String>)>,
    /// ... and about stores: (store, origin, name, stack)
    script_storage: Vec<(Store, String, String, Vec<String>)>,
    api_calls: BTreeSet<(String, Vec<String>)>,
    reports: usize,
    /// Requests before the click on a banner: (ID, address, host)
    forgotten: Vec<(String, String, String)>,
    /// Windows and embedded pages that belong to this tab
    frames: HashSet<String>,
    /// Latest status of the documents per frame
    statuses: HashMap<String, u16>,
    /// Documents per frame that were refused
    refused: HashMap<String, (String, Refusal)>,
    /// A file of the website did not arrive because of a limit
    limit: Option<(String, Refusal)>,
    /// Answers of the website that are not counted yet: ID -> address
    answers: HashMap<String, String>,
    /// IDs with raw headers. Chromium reports them only if the answer came from the network
    /// and not from one of its caches.
    from_network: HashSet<String>,
    website_requests: usize,
    last_change: Option<Instant>,
}

/// A recording used by several tasks.
#[derive(Debug, Clone, Default)]
pub(super) struct SharedRecording(Arc<Mutex<Recording>>);

impl SharedRecording {
    pub(super) fn lock(&self) -> MutexGuard<'_, Recording> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn start(&self, main_frame: &str) {
        *self.lock() = Recording {
            active: true,
            main_frame: main_frame.to_owned(),
            last_change: Some(Instant::now()),
            ..Recording::default()
        };
    }

    pub(super) fn take(&self) -> Recording {
        std::mem::take(&mut *self.lock())
    }
}

impl Recording {
    pub(super) fn on_request(&mut self, event: &network::EventRequestWillBeSent) {
        let frame = event.frame_id.as_ref().map(|frame| frame.inner().as_str());
        if let Some(frame) = frame {
            self.frames.insert(frame.to_owned());
        }
        let is_main = frame == Some(self.main_frame.as_str());
        if is_main && event.r#type == Some(ResourceType::Document) {
            self.page = Some(event.request.url.clone());
        }
        let initiator = match &event.redirect_response {
            Some(response) => Initiator {
                kind: "redirect",
                stack: vec![redact_query(&response.url)],
            },
            None => Initiator::new(&event.initiator, is_main.then_some(&event.document_url)),
        };
        let kind = event.r#type.as_ref().unwrap_or(&ResourceType::Other);
        // Asks in advance whether the actual request is allowed (CORS).
        let is_preflight = event.initiator.r#type == InitiatorType::Preflight;
        let (kind, initiator) = if is_preflight {
            ("preflight".to_owned(), Initiator::unknown())
        } else {
            (type_name(kind, is_main), initiator)
        };
        let (url, method) = (&event.request.url, &event.request.method);
        let request = Request::new(url, method, &kind, initiator);
        self.add(event.request_id.inner(), request);
    }

    pub(super) fn on_socket(&mut self, event: &network::EventWebSocketCreated) {
        let initiator = event.initiator.as_ref();
        let initiator = initiator.map_or_else(Initiator::unknown, |found| {
            Initiator::new(found, self.page.as_ref())
        });
        let id = event.request_id.inner();
        self.add(id, Request::new(&event.url, "GET", "websocket", initiator));
        // WebSockets stay open, we do not wait for them.
        self.closed.insert(id.clone());
    }

    fn add(&mut self, id: &str, request: Option<Request>) {
        if let Some(request) = request
            && self.active
            && self.requests.len() < MAX_REQUESTS
        {
            self.requests.push((id.to_owned(), request));
            self.last_change = Some(Instant::now());
        }
    }

    pub(super) fn add_without_id(&mut self, request: Request) {
        if self.active && self.without_id.len() < MAX_REQUESTS {
            self.without_id.push(request);
            self.last_change = Some(Instant::now());
        }
    }

    /// The page could forge these reports, so they are checked like any foreign text.
    pub(super) fn on_report(&mut self, event: &EventBindingCalled) {
        if event.name != BINDING || !self.active || self.reports >= MAX_REPORTS {
            return;
        }
        let Ok(report) = serde_json::from_str::<Report>(&event.payload) else {
            return;
        };
        self.reports += 1;
        let name = sanitize(&report.name);
        let stack: Vec<String> = report
            .stack
            .iter()
            .take(MAX_STACK)
            .map(|file| {
                if file == PAGE {
                    file.clone()
                } else {
                    redact_query(file)
                }
            })
            .collect();
        match report.kind {
            ReportKind::Cookie { host } => self.script_cookies.push((host, name, stack)),
            ReportKind::LocalStorage { origin } => {
                self.add_stored(Store::LocalStorage, origin, name, stack);
            }
            ReportKind::SessionStorage { origin } => {
                self.add_stored(Store::SessionStorage, origin, name, stack);
            }
            ReportKind::IndexedDb { origin } => {
                self.add_stored(Store::IndexedDb, origin, name, stack);
            }
            ReportKind::Api => {
                self.api_calls.insert((name, stack));
            }
            ReportKind::Peer => {
                if let Some(request) = Request::to_peer(&report.name, stack) {
                    self.add_without_id(request);
                }
            }
        }
    }

    fn add_stored(&mut self, store: Store, origin: String, name: String, stack: Vec<String>) {
        self.script_storage.push((store, origin, name, stack));
    }

    pub(super) fn on_headers(
        &mut self,
        event: &network::EventResponseReceivedExtraInfo,
        pace: &Pace,
    ) {
        let id = event.request_id.inner();
        self.from_network.insert(id.clone());
        self.count_answer(id, pace);

        let count = self.answered.entry(id.clone()).or_default();
        let position = *count;
        *count += 1;
        let Some(headers) = event.headers.inner().as_object() else {
            return;
        };
        let names = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
            .filter_map(|(_, value)| value.as_str())
            .flat_map(str::lines)
            .filter_map(|line| line.split('=').next())
            .map(|name| {
                let id = id.clone();
                (Cause { id, position }, sanitize(name.trim()))
            });
        self.set_cookies.extend(names);
    }

    /// Remembers the status of documents, counts and watches out for refusals.
    pub(super) fn on_response(
        &mut self,
        event: &network::EventResponseReceived,
        scope: &Scope,
        pace: &Pace,
    ) {
        let response = &event.response;
        let Ok(status) = u16::try_from(response.status) else {
            return;
        };
        let document = event
            .frame_id
            .as_ref()
            .filter(|_| event.r#type == ResourceType::Document)
            .map(|frame| frame.inner().clone());
        if let Some(frame) = &document {
            self.statuses.insert(frame.clone(), status);
        }

        let url = Url::parse(&response.url).ok();
        let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
        if scope.relation(host) == Relation::ThirdParty {
            if status == 429 {
                pace.third_party_refused(sanitize(host));
            }
            return;
        }
        let header = |name: &str| {
            let mut headers = response.headers.inner().as_object()?.iter();
            let (_, value) = headers.find(|(key, _)| key.eq_ignore_ascii_case(name))?;
            value.as_str().map(str::to_owned)
        };
        if let Some(limit) = refusal::announced_limit(header) {
            pace.announce(limit);
        }
        // The parameters of files often change, those of pages are part of the address.
        let address = if document.is_some() {
            response.url.clone()
        } else {
            redact_query(&response.url)
        };
        let refusal = Refusal::find(status, header).filter(|_| !pace.is_hopeless(&address));
        match (refusal, document) {
            (None, document) => {
                let id = event.request_id.inner();
                self.answers.insert(id.clone(), address);
                self.count_answer(id, pace);
                // Some protection services check first and deliver the real page after that.
                if let Some(frame) = document {
                    self.refused.remove(&frame);
                }
            }
            (Some(refusal), Some(frame)) => {
                self.refused.insert(frame, (address, refusal));
            }
            (Some(refusal), None) if refusal.kind == Kind::Limit => {
                self.limit.get_or_insert((address, refusal));
            }
            (Some(_), None) => {}
        }
    }

    /// Counts an answer as soon as it is certain that it really came from the website.
    fn count_answer(&mut self, id: &str, pace: &Pace) {
        if self.from_network.contains(id)
            && let Some(address) = self.answers.remove(id)
        {
            self.website_requests += 1;
            pace.count(&address);
        }
    }

    pub(super) fn website_requests(&self) -> usize {
        self.website_requests
    }

    /// Has the website refused the page itself or one of its files?
    pub(super) fn refusal(&self) -> Option<(String, Refusal)> {
        let document = self.refused.get(&self.main_frame);
        document.or(self.limit.as_ref()).cloned()
    }

    pub(super) fn status(&self) -> Option<u16> {
        self.statuses.get(&self.main_frame).copied()
    }

    pub(super) fn on_finished(&mut self, event: &network::EventLoadingFinished) {
        self.close(event.request_id.inner());
    }

    pub(super) fn on_failed(&mut self, event: &network::EventLoadingFailed) {
        let id = event.request_id.inner();
        self.close(id);
        if let Some(reason) = &event.blocked_reason {
            self.stopped.insert(id.clone(), reason.clone());
        }
    }

    /// Forgets what happened so far, for example before a click. Addresses are kept, because
    /// cookies are assigned to them later.
    pub(super) fn forget(&mut self) {
        let without_id = self
            .without_id
            .drain(..)
            .map(|request| (String::new(), request));
        self.forgotten.extend(
            self.requests
                .drain(..)
                .chain(without_id)
                .map(|(id, request)| (id, request.url, request.host)),
        );
        self.api_calls.clear();
    }

    pub(super) fn hosts_before_click(&self) -> BTreeSet<String> {
        self.forgotten
            .iter()
            .map(|(_, _, host)| host.clone())
            .collect()
    }

    fn close(&mut self, id: &str) {
        self.closed.insert(id.to_owned());
        self.last_change = Some(Instant::now());
    }

    pub(super) fn has_frame(&self, frame: &str) -> bool {
        self.frames.contains(frame)
    }

    pub(super) fn last_change(&self) -> Option<Instant> {
        self.last_change
    }

    pub(super) fn is_loading(&self) -> bool {
        self.requests
            .iter()
            .any(|(id, _)| !self.closed.contains(id))
    }

    /// Fills in who set the cookies and stored entries, and everything else that was recorded.
    pub(super) fn finish(mut self, scan: &mut Scan) {
        let addresses = self.addresses();
        for cookie in &mut scan.cookies {
            cookie.set_by = self.setters(cookie, &addresses);
        }
        for (store, origin, name, stack) in &self.script_storage {
            let mut entries = scan.storage.iter_mut();
            let entry = entries.find(|entry| {
                entry.store == *store && entry.origin == *origin && entry.name == *name
            });
            if let Some(entry) = entry {
                let stack = stack.clone();
                entry.set_by.insert(Setter::Script { stack });
            }
        }

        // Backwards, because the reason belongs to the last request with this ID.
        for (id, request) in self.requests.iter_mut().rev() {
            match self.stopped.remove(id) {
                None => {}
                // This is how Chromium reports requests that we have stopped ourselves.
                Some(network::BlockedReason::Inspector) => request.status = Status::Withheld,
                Some(reason) => {
                    request.status = Status::Prevented;
                    request.prevented_by = Some(reason.as_ref().replace('-', "_"));
                }
            }
        }
        let requests = self.requests.into_iter().map(|(_, request)| request);
        scan.requests.extend(requests.chain(self.without_id));
        scan.api_calls = self.api_calls;
    }

    /// All requested addresses by ID, in the order of the redirects.
    fn addresses(&self) -> HashMap<String, Vec<(String, String)>> {
        let mut addresses: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let forgotten = self.forgotten.iter();
        let forgotten = forgotten.map(|(id, url, host)| (id, url, host));
        let requests = self.requests.iter();
        let requests = requests.map(|(id, request)| (id, &request.url, &request.host));
        for (id, url, host) in forgotten.chain(requests) {
            let hops = addresses.entry(id.clone()).or_default();
            let is_page = self.page.as_ref() == Some(url);
            let address = if is_page {
                PAGE.to_owned()
            } else {
                redact_query(url)
            };
            hops.push((address, host.clone()));
        }
        addresses
    }

    fn setters(
        &self,
        cookie: &Cookie,
        addresses: &HashMap<String, Vec<(String, String)>>,
    ) -> BTreeSet<Setter> {
        let responses = self.set_cookies.iter().filter_map(|(cause, name)| {
            let hops = addresses.get(&cause.id)?;
            let (url, host) = hops.get(cause.position).or(hops.last())?;
            let fits = *name == cookie.name && belongs_to(host, &cookie.domain);
            fits.then(|| Setter::Response { url: url.clone() })
        });
        let scripts = self
            .script_cookies
            .iter()
            .filter_map(|(host, name, stack)| {
                let fits = *name == cookie.name && belongs_to(host, &cookie.domain);
                fits.then(|| Setter::Script {
                    stack: stack.clone(),
                })
            });
        responses.chain(scripts).collect()
    }
}

/// May this host set cookies for this domain?
fn belongs_to(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

impl Initiator {
    /// `page`: the address of the page itself, if it belongs to the main frame.
    fn new(found: &network::Initiator, page: Option<&String>) -> Self {
        let kind = match found.r#type {
            InitiatorType::Parser => "parser",
            InitiatorType::Script => "script",
            InitiatorType::Preload => "preload",
            _ => "other",
        };
        let page = page.map(|url| without_fragment(url));
        let first: Option<&StackTrace> = found.stack.as_ref();
        let frames = std::iter::successors(first, |trace| trace.parent.as_deref())
            .flat_map(|trace| &trace.call_frames)
            .map(|frame| &frame.url);
        let mut stack: Vec<String> = Vec::new();
        for file in found.url.iter().chain(frames) {
            if stack.len() >= MAX_STACK || !file.starts_with("http") {
                continue;
            }
            let file = if page == Some(without_fragment(file)) {
                PAGE.to_owned()
            } else {
                redact_query(file)
            };
            if stack.last() != Some(&file) {
                stack.push(file);
            }
        }
        Self { kind, stack }
    }

    /// The page itself caused it.
    pub(crate) fn page(kind: &'static str) -> Self {
        Self {
            kind,
            stack: vec![PAGE.to_owned()],
        }
    }

    pub(crate) fn unknown() -> Self {
        Self::without_stack("other")
    }

    pub(super) fn without_stack(kind: &'static str) -> Self {
        Self {
            kind,
            stack: Vec::new(),
        }
    }

    pub(crate) fn is_script(&self) -> bool {
        self.kind == "script"
    }

    pub(crate) fn is_known(&self) -> bool {
        !self.stack.is_empty() || self.kind == "worker"
    }
}

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

pub(super) fn type_name(kind: &ResourceType, is_main_frame: bool) -> String {
    let name = match kind {
        ResourceType::Document if !is_main_frame => "iframe",
        ResourceType::TextTrack => "text_track",
        ResourceType::EventSource => "event_source",
        ResourceType::SignedExchange => "signed_exchange",
        ResourceType::CspViolationReport => "csp_report",
        other => return other.as_ref().to_ascii_lowercase(),
    };
    name.to_owned()
}

impl Request {
    /// `None` for everything without a target on the network, like `data:` and `blob:`.
    pub(crate) fn new(url: &str, method: &str, kind: &str, initiator: Initiator) -> Option<Self> {
        let parsed = Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
            return None;
        }
        Some(Self {
            host: parsed.host_str()?.to_owned(),
            url: parsed.into(),
            method: sanitize(method),
            kind: kind.to_owned(),
            initiator,
            status: Status::Requested,
            prevented_by: None,
        })
    }

    /// A WebRTC server, for example `stun:stun.example.com:19302`. Our browser does not
    /// connect to it, because that would bypass the proxy. The browser of a visitor does.
    fn to_peer(address: &str, stack: Vec<String>) -> Option<Self> {
        let (scheme, rest) = address.split_once(':')?;
        if !matches!(scheme, "stun" | "stuns" | "turn" | "turns") {
            return None;
        }
        let target = rest.split('?').next()?;
        let parsed = Url::parse(&format!("http://{target}")).ok()?;
        Some(Self {
            host: parsed.host_str()?.to_owned(),
            url: format!("{scheme}:{}", sanitize(target)),
            method: "CONNECT".to_owned(),
            kind: "webrtc".to_owned(),
            initiator: Initiator {
                kind: "script",
                stack,
            },
            status: Status::Withheld,
            prevented_by: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn request(id: &str, url: &str) -> network::EventRequestWillBeSent {
        serde_json::from_value(json!({
            "requestId": id, "loaderId": "L", "documentURL": "https://a.test/#top",
            "request": { "url": url, "method": "GET", "headers": {}, "initialPriority": "High",
                         "referrerPolicy": "origin" },
            "timestamp": 1.0, "wallTime": 1.0, "redirectHasExtraInfo": false, "frameId": "F",
            "type": "Script",
            "initiator": { "type": "script", "stack": { "callFrames": [
                frame("https://cdn.test/jquery.js?v=1"), frame("https://cdn.test/jquery.js?v=1"),
                frame("https://a.test/")] } },
        }))
        .unwrap()
    }

    fn frame(url: &str) -> serde_json::Value {
        json!({ "functionName": "", "scriptId": "1", "url": url, "lineNumber": 1, "columnNumber": 1 })
    }

    fn headers(id: &str, headers: &serde_json::Value) -> network::EventResponseReceivedExtraInfo {
        serde_json::from_value(json!({
            "requestId": id, "blockedCookies": [], "headers": headers,
            "resourceIPAddressSpace": "Public", "statusCode": 200,
        }))
        .unwrap()
    }

    fn response(id: &str, url: &str) -> network::EventResponseReceived {
        serde_json::from_value(json!({
            "requestId": id, "loaderId": "L", "timestamp": 1.0, "type": "Script",
            "hasExtraInfo": true,
            "response": {
                "url": url, "status": 200, "statusText": "", "headers": {}, "mimeType": "",
                "charset": "", "connectionReused": false, "connectionId": 1.0,
                "encodedDataLength": 1.0, "securityState": "secure",
            },
        }))
        .unwrap()
    }

    fn cookie(name: &str, domain: &str) -> Cookie {
        Cookie {
            name: name.to_owned(),
            domain: domain.to_owned(),
            path: "/".to_owned(),
            lifetime: None,
            size: 1,
            http_only: false,
            secure: true,
            same_site: None,
            partitioned: false,
            set_by: BTreeSet::new(),
            fingerprint: 0,
        }
    }

    #[test]
    fn files_from_the_cache_are_not_requests() {
        let scope = Scope::new("https://a.test", &[]).unwrap();
        let pace = Pace::new(Duration::from_secs(1), None);
        let mut recording = Recording::default();
        // The order of the events is not guaranteed.
        recording.on_headers(&headers("1", &json!({})), &pace);
        recording.on_response(&response("1", "https://a.test/a.js"), &scope, &pace);
        recording.on_response(&response("2", "https://a.test/b.js"), &scope, &pace);
        recording.on_headers(&headers("2", &json!({})), &pace);
        recording.on_response(&response("3", "https://a.test/cached.js"), &scope, &pace);
        assert_eq!(recording.website_requests(), 2);
    }

    #[test]
    fn the_chain_of_files_behind_a_request_is_kept() {
        let mut recording = Recording {
            active: true,
            main_frame: "F".into(),
            ..Recording::default()
        };
        recording.on_request(&request("1", "https://tracker.test/t.js"));
        let mut scan = Scan::new(Url::parse("https://a.test/").unwrap());
        recording.finish(&mut scan);
        let initiator = &scan.requests[0].initiator;
        assert_eq!(initiator.stack, ["https://cdn.test/jquery.js?v=…", "page"]);
        assert!(initiator.is_script());
    }

    #[test]
    fn cookies_are_assigned_to_the_hop_that_set_them() {
        let pace = Pace::new(Duration::from_secs(1), None);
        let mut recording = Recording {
            active: true,
            ..Recording::default()
        };
        recording.on_request(&request("1", "https://one.test/r?uid=5"));
        recording.on_request(&request("1", "https://two.test/r"));
        recording.on_headers(
            &headers("1", &json!({ "Set-Cookie": "id=1; Path=/" })),
            &pace,
        );
        recording.on_headers(&headers("1", &json!({ "set-cookie": "a=1\nid=2" })), &pace);
        recording.on_report(&EventBindingCalled {
            name: BINDING.into(),
            payload: r#"{"kind":"cookie","name":"id","host":"www.two.test","stack":["page"]}"#
                .into(),
            execution_context_id: serde_json::from_str("1").unwrap(),
        });
        let mut scan = Scan::new(Url::parse("https://a.test/").unwrap());
        scan.cookies = vec![cookie("id", "one.test"), cookie("id", "two.test")];
        recording.finish(&mut scan);
        let response = |url: &str| Setter::Response { url: url.into() };
        let script = Setter::Script {
            stack: vec!["page".into()],
        };
        let one = BTreeSet::from([response("https://one.test/r?uid=…")]);
        let two = BTreeSet::from([response("https://two.test/r"), script]);
        assert_eq!(
            (&scan.cookies[0].set_by, &scan.cookies[1].set_by),
            (&one, &two)
        );
    }

    #[test]
    fn webrtc_servers_are_connections() {
        let peer = |address| Request::to_peer(address, Vec::new());
        let request = peer("turn:turn.test:3478?transport=udp").unwrap();
        assert_eq!(
            (request.host.as_str(), request.url.as_str()),
            ("turn.test", "turn:turn.test:3478")
        );
        assert!(peer("https://a.test").is_none() && peer("x").is_none());
    }

    #[test]
    fn hosts_set_cookies_only_for_their_own_domain() {
        assert!(belongs_to("www.a.test", "a.test") && belongs_to("a.test", "a.test"));
        assert!(!belongs_to("bada.test", "a.test") && !belongs_to("a.test", "www.a.test"));
    }
}
