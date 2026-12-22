//! Collects the findings of all pages while the scan is running and merges equal ones.

use super::journal::{Journal, Key};
use super::table::Table;
use super::{
    ApiCallEntry, CookieEntry, EventEntry, HostEntry, HostState, PageEntry, PassEntry,
    ResourceEntry, Sightings, StorageEntry,
};
use crate::browser::{self, Cookie, Initiator, Request, Scan, Setter, Status, Store, Stored};
use crate::codes::{Banner, Event};
use crate::crawl::{Notes, Page, Source};
use crate::extract::StaticRef;
use crate::pass::{Moment, Pass};
use crate::scope::{Relation, Scope};
use crate::text::{mask_random, redact_query};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use url::Url;

/// Addresses that almost every library contains as text and that load nothing.
const CODE_NOISE: &[&str] = &["www.w3.org", "schema.org", "example.com", "localhost"];
const MAX_EVENTS: usize = 500;
/// Limits per host, type and resource. They keep the report readable.
const MAX_RESOURCES: usize = 500;
const MAX_PASSIVE_RESOURCES: usize = 20;
const MAX_INITIATORS: usize = 20;
const MAX_FILES: usize = 50;
/// These types are all alike, a few examples are enough.
const PASSIVE: &[&str] = &["image", "font", "media", "text_track", "preflight", "other"];

#[derive(Debug)]
pub(crate) struct Collector {
    pub(super) scope: Scope,
    pub(super) passes: BTreeMap<Pass, PassEntry>,
    pub(super) pages: Table<Url, PageEntry>,
    pub(super) hosts: Table<String, HostEntry>,
    /// Key: (address, type, status)
    pub(super) resources: Table<(String, String, Status), ResourceEntry>,
    /// Key: (name, domain, path)
    pub(super) cookies: Table<(String, String, String), CookieEntry>,
    /// Key: (store, origin, name)
    pub(super) storage: Table<(Store, String, String), StorageEntry>,
    /// Key: (function, calling files)
    pub(super) api_calls: Table<(String, Vec<String>), ApiCallEntry>,
    /// Hosts only the proxy has seen
    unseen: BTreeSet<String>,
    pub(super) notes: Notes,
    pub(super) events: VecDeque<EventEntry>,
    next_event: u64,
    pub(super) journal: Journal,
}

impl Collector {
    pub(crate) fn new(scope: Scope) -> Self {
        Self {
            scope,
            passes: BTreeMap::new(),
            pages: Table::default(),
            hosts: Table::default(),
            resources: Table::default(),
            cookies: Table::default(),
            storage: Table::default(),
            api_calls: Table::default(),
            unseen: BTreeSet::new(),
            notes: Notes::default(),
            events: VecDeque::new(),
            next_event: 0,
            journal: Journal::default(),
        }
    }

    /// After a redirect at the beginning, for example to https.
    pub(crate) fn set_scope(&mut self, scope: Scope) {
        self.scope = scope;
    }

    pub(crate) fn notes(&mut self) -> &mut Notes {
        &mut self.notes
    }

    pub(crate) fn log(&mut self, at: u64, event: Event) {
        let id = self.next_event;
        self.next_event += 1;
        self.events.push_back(EventEntry { id, at, event });
        self.journal.touch(Key::Event(id));
        if self.events.len() > MAX_EVENTS
            && let Some(old) = self.events.pop_front()
        {
            self.journal.forget(Key::Event(old.id));
        }
    }

    /// A newly found page. What does its HTML mention, even if the browser never loads it?
    pub(crate) fn add_page(&mut self, url: &Url, page: &Page) {
        let new = || page_entry(url, page.source, page.found_on.clone());
        let Some((id, _)) = self.pages.entry(url.clone(), new) else {
            return;
        };
        self.journal.touch(Key::Page(id));
        for StaticRef { url: found, kind } in &page.refs {
            let Ok(target) = page.base.join(found) else {
                continue;
            };
            if *kind != "preconnect" {
                self.add_code_reference(target.as_str(), url);
                continue;
            }
            // Opens a connection without loading a file.
            let initiator = Initiator::page("parser");
            if let Some(request) = Request::new(target.as_str(), "GET", "preconnect", initiator)
                && self.scope.relation(&request.host) != Relation::Website
            {
                self.add_request(Pass::FIRST, id, &request);
            }
        }
    }

    /// An external address in a file of the website.
    pub(crate) fn add_code_reference(&mut self, found: &str, file: &Url) {
        let Ok(target) = Url::parse(found) else {
            return;
        };
        let host = target.host_str().unwrap_or_default();
        if host.is_empty()
            || CODE_NOISE.contains(&host)
            || self.scope.relation(host) != Relation::ThirdParty
        {
            return;
        }
        if let Some((id, entry)) = host_entry(&mut self.hosts, &self.scope, host)
            && entry.found_in.len() < MAX_FILES
            && entry.found_in.insert(redact_query(file.as_str()))
        {
            self.journal.touch(Key::Host(id));
        }
    }

    pub(crate) fn start_pass(&mut self, pass: Pass) {
        self.pass(pass);
    }

    fn pass(&mut self, pass: Pass) -> &mut PassEntry {
        self.passes
            .entry(pass)
            .or_insert_with(|| PassEntry::new(pass))
    }

    /// `is_final`: the page will not be visited again in this pass.
    pub(crate) fn add_scan(&mut self, pass: Pass, scan: &Scan, is_final: bool) {
        let Some(page) = self.page_id(&scan.url) else {
            return;
        };
        for request in &scan.requests {
            self.add_request(pass, page, request);
        }
        for cookie in &scan.cookies {
            self.add_cookie(pass, page, cookie);
        }
        for stored in &scan.storage {
            self.add_storage(pass, page, stored);
        }
        for (api, stack) in &scan.api_calls {
            self.add_api_call(pass, page, api, stack);
        }
        if scan.banner_returned {
            self.pass(pass).banner_returned.insert(page);
        }
        if !is_final {
            return;
        }
        let is_checked = scan.status.is_some();
        if is_checked {
            self.pass(pass).pages.insert(page);
        }
        if let Some(entry) = self.pages.get_mut(page) {
            entry.checked_in_browser |= is_checked;
            if let Some(problem) = &scan.problem {
                entry.problems.insert(pass, problem.clone());
            }
            self.journal.touch(Key::Page(page));
        }
    }

    /// The crawler has found every page before, except maybe the start page.
    fn page_id(&mut self, url: &Url) -> Option<usize> {
        let new = || page_entry(url, Source::Start, None);
        self.pages.entry(url.clone(), new).map(|(id, _)| id)
    }

    fn add_request(&mut self, pass: Pass, page: usize, request: &Request) {
        let host_entry = host_entry(&mut self.hosts, &self.scope, &request.host);
        let Some((id, host)) = host_entry else {
            return;
        };
        // Requests we have stopped ourselves count: a visitor would have sent them.
        let state = match request.status {
            Status::Requested | Status::Withheld => HostState::Connected,
            Status::Prevented => HostState::Prevented,
        };
        if state > host.state {
            host.state = state;
            host.seen = Sightings::default();
        }
        if state == host.state {
            host.seen.add(pass, page);
        }
        host.types.insert(request.kind.clone());
        host.methods.insert(request.method.clone());
        self.journal.touch(Key::Host(id));

        if host.relation == Relation::Website && !is_noteworthy(request) {
            return;
        }
        let key = (
            redact_query(&request.url),
            request.kind.clone(),
            request.status,
        );
        if !self.resources.contains(&key) {
            let count = host
                .resource_counts
                .entry(request.kind.clone())
                .or_default();
            let max = if PASSIVE.contains(&request.kind.as_str()) {
                MAX_PASSIVE_RESOURCES
            } else {
                MAX_RESOURCES
            };
            if *count >= max && request.status != Status::Withheld {
                host.has_more_resources = true;
                return;
            }
            *count += 1;
        }
        let entry = self.resources.entry(key.clone(), || ResourceEntry {
            url: key.0,
            host: request.host.clone(),
            kind: key.1,
            status: key.2,
            prevented_by: request.prevented_by.clone(),
            methods: BTreeSet::new(),
            initiators: BTreeSet::new(),
            seen: Sightings::default(),
        });
        if let Some((id, entry)) = entry {
            entry.methods.insert(request.method.clone());
            if entry.initiators.len() < MAX_INITIATORS && request.initiator.is_known() {
                entry.initiators.insert(request.initiator.clone());
            }
            entry.seen.add(pass, page);
            self.journal.touch(Key::Resource(id));
        }
    }

    fn add_cookie(&mut self, pass: Pass, page: usize, cookie: &Cookie) {
        let key = (
            mask_random(&cookie.name),
            cookie.domain.clone(),
            cookie.path.clone(),
        );
        let entry = self.cookies.entry(key.clone(), || CookieEntry {
            name: key.0,
            relation: self.scope.relation(&key.1),
            domain: key.1,
            path: key.2,
            lifetime_seconds: cookie.lifetime,
            size: cookie.size,
            http_only: cookie.http_only,
            secure: cookie.secure,
            same_site: cookie.same_site.clone(),
            partitioned: cookie.partitioned,
            set_by: BTreeSet::new(),
            seen: Sightings::default(),
        });
        if let Some((id, entry)) = entry {
            entry.lifetime_seconds = entry.lifetime_seconds.max(cookie.lifetime);
            entry.size = entry.size.max(cookie.size);
            add_setters(&mut entry.set_by, &cookie.set_by);
            entry.seen.add(pass, page);
            self.journal.touch(Key::Cookie(id));
        }
    }

    fn add_storage(&mut self, pass: Pass, page: usize, stored: &Stored) {
        let key = (
            stored.store,
            stored.origin.clone(),
            mask_random(&stored.name),
        );
        let entry = self.storage.entry(key.clone(), || {
            let origin = Url::parse(&stored.origin).ok();
            let host = origin.as_ref().and_then(Url::host_str).unwrap_or_default();
            StorageEntry {
                store: key.0,
                origin: key.1,
                relation: self.scope.relation(host),
                name: key.2,
                set_by: BTreeSet::new(),
                seen: Sightings::default(),
            }
        });
        if let Some((id, entry)) = entry {
            add_setters(&mut entry.set_by, &stored.set_by);
            entry.seen.add(pass, page);
            self.journal.touch(Key::Storage(id));
        }
    }

    fn add_api_call(&mut self, pass: Pass, page: usize, api: &str, stack: &[String]) {
        let key = (api.to_owned(), stack.to_vec());
        let entry = self.api_calls.entry(key.clone(), || ApiCallEntry {
            api: key.0,
            stack: key.1,
            seen: Sightings::default(),
        });
        if let Some((id, entry)) = entry {
            entry.seen.add(pass, page);
            self.journal.touch(Key::ApiCall(id));
        }
    }

    /// Completes a pass. `contacted` are all hosts the browser has connected to according to
    /// the proxy.
    pub(crate) fn finish_pass(
        &mut self,
        pass: Pass,
        findings: &browser::Findings,
        contacted: &BTreeSet<String>,
    ) {
        let entry = self.pass(pass);
        entry.blocked |= findings.blocked;
        if entry.error.is_none() {
            entry.error.clone_from(&findings.error);
        }
        // A pass can run in several rounds, if new pages show up later.
        if findings.banner.is_some() && !matches!(entry.banner, Some(Banner::Clicked { .. })) {
            entry.banner.clone_from(&findings.banner);
        }
        self.add_unseen(pass, findings, contacted);
    }

    /// Connections only the proxy has seen, for example a `preconnect` by JavaScript.
    fn add_unseen(
        &mut self,
        pass: Pass,
        findings: &browser::Findings,
        contacted: &BTreeSet<String>,
    ) {
        let has_clicked = matches!(findings.banner, Some(Banner::Clicked { .. }));
        // The proxy does not know which page it was.
        let Some(page) = self.page_id(&self.scope.base().clone()) else {
            return;
        };
        for host in contacted.difference(&findings.before_click) {
            // The proxy only knows the hosts of a whole pass. What occurred without a click
            // could have happened before the click here as well. Then we claim nothing.
            let known = self.hosts.find(host).filter(|entry| {
                // What was only mentioned or prevented is news.
                entry.state == HostState::Connected
            });
            let was_before = known.is_some_and(|entry| entry.seen.contains(Moment::BeforeConsent));
            let is_known = known.is_some_and(|entry| entry.seen.contains(pass.moment));
            let is_unseen = self.unseen.contains(host);
            if ((was_before || is_known) && !is_unseen)
                || self.scope.relation(host) == Relation::Website
            {
                continue;
            }
            let seen_in = Pass {
                moment: if has_clicked && !was_before {
                    pass.moment
                } else {
                    Moment::BeforeConsent
                },
                device: pass.device,
            };
            let initiator = Initiator::unknown();
            let url = format!("https://{host}/");
            if let Some(request) = Request::new(&url, "CONNECT", "connection", initiator) {
                self.unseen.insert(host.clone());
                self.add_request(seen_in, page, &request);
            }
        }
    }

    /// Subdomains of the website for which it is still open who is really behind them.
    pub(crate) fn take_unchecked_subdomains(&mut self) -> BTreeSet<String> {
        self.hosts
            .rows_mut()
            .iter_mut()
            .filter(|entry| entry.relation == Relation::Subdomain && !entry.is_name_checked)
            .map(|entry| {
                entry.is_name_checked = true;
                entry.host.clone()
            })
            .collect()
    }

    /// `host` points to `real` by DNS. Only third parties are interesting.
    pub(crate) fn set_cname(&mut self, host: &str, real: &str) {
        if self.scope.relation(real) == Relation::ThirdParty
            && let Some((id, entry)) = host_entry(&mut self.hosts, &self.scope, host)
        {
            entry.cname = Some(real.to_owned());
            self.journal.touch(Key::Host(id));
        }
    }
}

fn page_entry(url: &Url, source: Source, found_on: Option<Url>) -> PageEntry {
    PageEntry {
        url: url.clone(),
        source,
        found_on,
        checked_in_browser: false,
        problems: BTreeMap::new(),
    }
}

/// The website itself loads countless images and fonts. Of its own requests, only those are
/// listed that run code, embed something or could transfer data.
fn is_noteworthy(request: &Request) -> bool {
    match request.kind.as_str() {
        "document" | "font" | "media" | "text_track" | "manifest" | "prefetch" | "preconnect"
        | "other" => request.method != "GET",
        // Counting pixels are images with parameters that a script has created.
        "image" => request.url.contains('?') && request.initiator.is_script(),
        _ => true,
    }
}

fn add_setters(known: &mut BTreeSet<Setter>, new: &BTreeSet<Setter>) {
    for setter in new {
        if known.len() < MAX_INITIATORS {
            known.insert(setter.clone());
        }
    }
}

fn host_entry<'a>(
    hosts: &'a mut Table<String, HostEntry>,
    scope: &Scope,
    host: &str,
) -> Option<(usize, &'a mut HostEntry)> {
    if host.is_empty() {
        return None;
    }
    hosts.entry(host.to_owned(), || HostEntry {
        host: host.to_owned(),
        relation: scope.relation(host),
        state: HostState::InCode,
        cname: None,
        is_name_checked: false,
        types: BTreeSet::new(),
        methods: BTreeSet::new(),
        found_in: BTreeSet::new(),
        has_more_resources: false,
        resource_counts: HashMap::new(),
        seen: Sightings::default(),
    })
}
