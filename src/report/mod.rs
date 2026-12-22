//! The report: plain facts about a website, without any judgement. It grows page by page and
//! can be read at any time.

mod collector;
mod journal;
mod table;
mod view;

pub(crate) use collector::Collector;
pub(crate) use view::{Changes, Counts, PassView};

use crate::browser::{Initiator, Setter, Status, Store};
use crate::codes::{Banner, Event, Problem};
use crate::crawl::Source;
use crate::pass::{Device, Moment, Pass};
use crate::scope::Relation;
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use table::PageSet;
use url::Url;

/// Grows with every change that could break a program reading the results.
pub(crate) const SCHEMA: u32 = 1;

/// On which pages, at which moments and on which devices did something occur?
#[derive(Debug, Default)]
struct Sightings {
    devices: BTreeSet<Device>,
    pages: BTreeMap<Moment, PageSet>,
}

impl Sightings {
    fn add(&mut self, pass: Pass, page: usize) {
        self.devices.insert(pass.device);
        self.pages.entry(pass.moment).or_default().insert(page);
    }

    fn contains(&self, moment: Moment) -> bool {
        self.pages.contains_key(&moment)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum HostState {
    /// Only mentioned in the source code
    InCode,
    /// The page tried to connect, but the browser prevented it
    Prevented,
    Connected,
}

#[derive(Debug, Serialize)]
struct HostEntry {
    host: String,
    relation: Relation,
    state: HostState,
    /// The third party a subdomain of the website points to by DNS
    cname: Option<String>,
    #[serde(skip)]
    is_name_checked: bool,
    /// `script`, `image`, `font` ...
    types: BTreeSet<String>,
    methods: BTreeSet<String>,
    /// Files of the website that mention this host in their source code
    found_in: BTreeSet<String>,
    /// There were more resources than the report lists
    has_more_resources: bool,
    #[serde(skip)]
    resource_counts: HashMap<String, usize>,
    #[serde(skip)]
    seen: Sightings,
}

/// One address that was requested.
#[derive(Debug, Serialize)]
struct ResourceEntry {
    /// Without the values of its parameters
    url: String,
    host: String,
    #[serde(rename = "type")]
    kind: String,
    status: Status,
    /// Why the browser prevented it, for example `csp`
    prevented_by: Option<String>,
    methods: BTreeSet<String>,
    initiators: BTreeSet<Initiator>,
    #[serde(skip)]
    seen: Sightings,
}

#[derive(Debug, Serialize)]
struct CookieEntry {
    name: String,
    domain: String,
    path: String,
    relation: Relation,
    /// `null` = until the browser is closed
    lifetime_seconds: Option<i64>,
    /// Length of name and value
    size: i64,
    http_only: bool,
    secure: bool,
    same_site: Option<String>,
    /// Only valid in combination with the visited website (CHIPS)
    partitioned: bool,
    set_by: BTreeSet<Setter>,
    #[serde(skip)]
    seen: Sightings,
}

#[derive(Debug, Serialize)]
struct StorageEntry {
    store: Store,
    origin: String,
    relation: Relation,
    name: String,
    set_by: BTreeSet<Setter>,
    #[serde(skip)]
    seen: Sightings,
}

/// A script used a browser function that reveals something about the visitor's device.
#[derive(Debug, Serialize)]
struct ApiCallEntry {
    api: String,
    /// The calling file first, then the files that called it
    stack: Vec<String>,
    #[serde(skip)]
    seen: Sightings,
}

#[derive(Debug, Serialize)]
struct PageEntry {
    url: Url,
    source: Source,
    found_on: Option<Url>,
    checked_in_browser: bool,
    #[serde(serialize_with = "problem_list")]
    problems: BTreeMap<Pass, Problem>,
}

fn problem_list<S: Serializer>(
    problems: &BTreeMap<Pass, Problem>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Entry<'a> {
        #[serde(flatten)]
        pass: Pass,
        #[serde(flatten)]
        problem: &'a Problem,
    }
    serializer.collect_seq(problems.iter().map(|(pass, problem)| Entry {
        pass: *pass,
        problem,
    }))
}

#[derive(Debug, Serialize)]
struct PassEntry {
    #[serde(flatten)]
    pass: Pass,
    /// `null`: there was no decision to make in this pass
    banner: Option<Banner>,
    blocked: bool,
    error: Option<String>,
    /// Pages checked in the browser
    pages: PageSet,
    /// Here the banner appeared again although the visitor had already decided
    banner_returned: PageSet,
}

impl PassEntry {
    fn new(pass: Pass) -> Self {
        Self {
            pass,
            banner: None,
            blocked: false,
            error: None,
            pages: PageSet::default(),
            banner_returned: PageSet::default(),
        }
    }
}

/// An event with its place in the course of the scan.
#[derive(Debug, Clone, Serialize)]
struct EventEntry {
    id: u64,
    at: u64,
    #[serde(flatten)]
    event: Event,
}
