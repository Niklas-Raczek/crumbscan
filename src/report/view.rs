//! Two views of the same rows: the live view with numbers, and the complete report, which
//! lists every single page.

use super::collector::Collector;
use super::journal::Key;
use super::table::{PageSet, Table};
use super::{
    ApiCallEntry, CookieEntry, EventEntry, HostEntry, HostState, PageEntry, PassEntry,
    ResourceEntry, SCHEMA, Sightings, StorageEntry,
};
use crate::codes::Banner;
use crate::crawl::Notes;
use crate::pace::Speed;
use crate::pass::{Device, Moment, Pass};
use crate::scope::Relation;
use crate::text::epoch_millis;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use url::Url;

type Pages = Table<Url, PageEntry>;

/// An entry together with its ID and where it was seen.
#[derive(Debug, Serialize)]
struct Row<'a, E, S> {
    id: usize,
    #[serde(flatten)]
    entry: &'a E,
    #[serde(flatten)]
    seen: S,
}

/// For the report: every page, by its ID.
#[derive(Debug, Serialize)]
struct AllPages<'a> {
    first_seen: Option<Moment>,
    devices: &'a BTreeSet<Device>,
    pages: &'a BTreeMap<Moment, PageSet>,
}

/// For the live view: numbers instead of long lists.
#[derive(Debug, Serialize)]
struct Numbers<'a> {
    first_seen: Option<Moment>,
    devices: &'a BTreeSet<Device>,
    page_counts: BTreeMap<Moment, usize>,
    example_page: Option<&'a Url>,
}

/// For entries that are not seen on pages because they are pages themselves.
#[derive(Debug, Serialize)]
struct Nothing {}

trait Entry {
    fn seen(&self) -> &Sightings;
}

macro_rules! entries {
    ($($entry:ty),+) => {
        $(impl Entry for $entry {
            fn seen(&self) -> &Sightings {
                &self.seen
            }
        })+
    };
}
entries!(
    HostEntry,
    ResourceEntry,
    CookieEntry,
    StorageEntry,
    ApiCallEntry
);

impl Sightings {
    fn first(&self) -> Option<Moment> {
        self.pages.keys().next().copied()
    }

    fn is_before_consent(&self) -> bool {
        self.contains(Moment::BeforeConsent)
    }
}

type Full<'a, E> = Row<'a, E, AllPages<'a>>;
type Brief<'a, E> = Row<'a, E, Numbers<'a>>;

fn full<K, E: Entry>(table: &Table<K, E>) -> Vec<Full<'_, E>> {
    let rows = table.rows().iter().enumerate();
    rows.map(|(id, entry)| Row {
        id,
        entry,
        seen: AllPages {
            first_seen: entry.seen().first(),
            devices: &entry.seen().devices,
            pages: &entry.seen().pages,
        },
    })
    .collect()
}

fn brief<'a, K, E: Entry>(
    table: &'a Table<K, E>,
    id: usize,
    pages: &'a Pages,
) -> Option<Brief<'a, E>> {
    let entry = table.get(id)?;
    let seen = entry.seen();
    let example = seen.pages.values().flat_map(PageSet::iter).next();
    let page_counts = seen.pages.iter();
    Some(Row {
        id,
        entry,
        seen: Numbers {
            first_seen: seen.first(),
            devices: &seen.devices,
            page_counts: page_counts
                .map(|(moment, pages)| (*moment, pages.len()))
                .collect(),
            example_page: example.and_then(|page| Some(&pages.get(page)?.url)),
        },
    })
}

#[derive(Debug, Serialize)]
pub(crate) struct Report<'a> {
    schema: u32,
    scanner: &'static str,
    url: &'a Url,
    created_at: u64,
    /// `false`: the scan is still running or was stopped
    is_finished: bool,
    /// `true`: everything that was found could also be checked
    is_complete: bool,
    /// `true`: there were more findings than the report has room for
    is_truncated: bool,
    duration_seconds: f64,
    passes: Vec<&'a PassEntry>,
    pages: Vec<Row<'a, PageEntry, Nothing>>,
    hosts: Vec<Full<'a, HostEntry>>,
    resources: Vec<Full<'a, ResourceEntry>>,
    cookies: Vec<Full<'a, CookieEntry>>,
    storage: Vec<Full<'a, StorageEntry>>,
    api_calls: Vec<Full<'a, ApiCallEntry>>,
    notes: &'a Notes,
    events: Vec<&'a EventEntry>,
    pace: Speed,
}

/// Everything that changed since a certain state. An entry replaces the one with the same ID.
#[derive(Debug, Serialize)]
pub(crate) struct Changes<'a> {
    /// The new state. The viewer sends it with the next request.
    pub(crate) revision: u64,
    pages: Vec<Row<'a, PageEntry, Nothing>>,
    hosts: Vec<Brief<'a, HostEntry>>,
    resources: Vec<Brief<'a, ResourceEntry>>,
    cookies: Vec<Brief<'a, CookieEntry>>,
    storage: Vec<Brief<'a, StorageEntry>>,
    api_calls: Vec<Brief<'a, ApiCallEntry>>,
    events: Vec<&'a EventEntry>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PassView<'a> {
    #[serde(flatten)]
    pass: Pass,
    pages_checked: usize,
    banner: Option<&'a Banner>,
    blocked: bool,
    error: Option<&'a str>,
}

/// The numbers for an overview.
#[derive(Debug, Serialize)]
pub(crate) struct Counts {
    pages: usize,
    pages_checked: usize,
    /// Pages that could not be checked, or not completely
    pages_with_problems: usize,
    /// Pages at which the website turned the crawler away
    pages_refused: usize,
    broken_links: usize,
    /// Contacted hosts of others, including subdomains that point to a third party
    third_party_hosts: usize,
    third_party_hosts_before_consent: usize,
    subdomains: usize,
    hosts_only_in_code: usize,
    cookies: usize,
    cookies_before_consent: usize,
    storage: usize,
    storage_before_consent: usize,
    api_calls: usize,
    api_calls_before_consent: usize,
}

/// (all, those before consent)
fn count<'a, E: Entry + 'a>(entries: impl Iterator<Item = &'a E>) -> (usize, usize) {
    entries.fold((0, 0), |(all, before), entry| {
        let is_before = usize::from(entry.seen().is_before_consent());
        (all + 1, before + is_before)
    })
}

impl Collector {
    pub(crate) fn counts(&self) -> Counts {
        let hosts = self.hosts.rows().iter();
        let connected = hosts.filter(|host| host.state == HostState::Connected);
        let (third_party, others): (Vec<_>, Vec<_>) = connected
            .filter(|host| host.relation != Relation::Website)
            .partition(|host| host.relation == Relation::ThirdParty || host.cname.is_some());
        let (third_party_hosts, third_party_hosts_before_consent) =
            count(third_party.iter().copied());
        let (cookies, cookies_before_consent) = count(self.cookies.rows().iter());
        let (storage, storage_before_consent) = count(self.storage.rows().iter());
        let (api_calls, api_calls_before_consent) = count(self.api_calls.rows().iter());
        let pages = self.pages.rows();
        Counts {
            pages: pages.len(),
            pages_checked: pages.iter().filter(|page| page.checked_in_browser).count(),
            pages_with_problems: pages
                .iter()
                .filter(|page| !page.problems.is_empty())
                .count(),
            pages_refused: self.notes.refused_pages.len(),
            broken_links: self.notes.broken_links.len(),
            third_party_hosts,
            third_party_hosts_before_consent,
            subdomains: others.len(),
            hosts_only_in_code: self
                .hosts
                .rows()
                .iter()
                .filter(|host| host.state == HostState::InCode)
                .count(),
            cookies,
            cookies_before_consent,
            storage,
            storage_before_consent,
            api_calls,
            api_calls_before_consent,
        }
    }

    pub(crate) fn pass_views(&self) -> Vec<PassView<'_>> {
        self.passes
            .values()
            .map(|entry| PassView {
                pass: entry.pass,
                pages_checked: entry.pages.len(),
                banner: entry.banner.as_ref(),
                blocked: entry.blocked,
                error: entry.error.as_deref(),
            })
            .collect()
    }

    /// `since` is the last state of the viewer, 0 for everything.
    pub(crate) fn changes(&self, since: u64) -> Changes<'_> {
        // A state from the future can only be wrong, so there is everything.
        let since = if since > self.journal.revision() {
            0
        } else {
            since
        };
        let mut changes = Changes {
            revision: self.journal.revision(),
            pages: Vec::new(),
            hosts: Vec::new(),
            resources: Vec::new(),
            cookies: Vec::new(),
            storage: Vec::new(),
            api_calls: Vec::new(),
            events: Vec::new(),
        };
        let pages = &self.pages;
        for key in self.journal.since(since) {
            match key {
                Key::Host(id) => changes.hosts.extend(brief(&self.hosts, id, pages)),
                Key::Resource(id) => changes.resources.extend(brief(&self.resources, id, pages)),
                Key::Cookie(id) => changes.cookies.extend(brief(&self.cookies, id, pages)),
                Key::Storage(id) => changes.storage.extend(brief(&self.storage, id, pages)),
                Key::ApiCall(id) => changes.api_calls.extend(brief(&self.api_calls, id, pages)),
                Key::Page(id) => changes
                    .pages
                    .extend(pages.get(id).map(|page| page_row(id, page))),
                Key::Event(id) => {
                    let found = self.events.binary_search_by_key(&id, |event| event.id);
                    let event = found.ok().and_then(|index| self.events.get(index));
                    changes.events.extend(event);
                }
            }
        }
        changes
    }

    /// The report in its current state, even in the middle of a scan.
    pub(crate) fn report(&self, is_finished: bool, duration: Duration, pace: Speed) -> Report<'_> {
        let pages = self.pages.rows().iter().enumerate();
        Report {
            schema: SCHEMA,
            scanner: concat!("crumbscan ", env!("CARGO_PKG_VERSION")),
            url: self.scope.base(),
            created_at: epoch_millis(),
            is_finished,
            is_complete: is_finished && !self.has_gaps(),
            is_truncated: self.is_truncated(),
            duration_seconds: duration.as_secs_f64(),
            passes: self.passes.values().collect(),
            pages: pages.map(|(id, page)| page_row(id, page)).collect(),
            hosts: full(&self.hosts),
            resources: full(&self.resources),
            cookies: full(&self.cookies),
            storage: full(&self.storage),
            api_calls: full(&self.api_calls),
            notes: &self.notes,
            events: self.events.iter().collect(),
            pace,
        }
    }

    fn is_truncated(&self) -> bool {
        self.pages.is_truncated()
            || self.hosts.is_truncated()
            || self.resources.is_truncated()
            || self.cookies.is_truncated()
            || self.storage.is_truncated()
            || self.api_calls.is_truncated()
    }

    /// Is there something we know of but could not check or list?
    fn has_gaps(&self) -> bool {
        self.is_truncated()
            || self.notes.has_gaps()
            || self
                .pages
                .rows()
                .iter()
                .any(|page| !page.problems.is_empty())
            || self
                .passes
                .values()
                .any(|pass| pass.blocked || pass.error.is_some())
    }
}

fn page_row(id: usize, page: &PageEntry) -> Row<'_, PageEntry, Nothing> {
    Row {
        id,
        entry: page,
        seen: Nothing {},
    }
}
