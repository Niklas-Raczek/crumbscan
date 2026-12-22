//! The current state of a running scan: report, progress and pace.
//! The scan writes into it, the API reads along at any time.

use crate::codes::Event;
use crate::net;
use crate::pace::{Pace, Speed};
use crate::pass::Pass;
use crate::report::{Changes, Collector, Counts, PassView};
use crate::scope::Scope;
use crate::text::epoch_millis;
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

/// We estimate the remaining time from this many recent pages. Fewer would be too inaccurate.
const MAX_RECENT: usize = 50;
const MIN_RECENT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Waiting,
    /// Reading start page, robots.txt and sitemaps
    Starting,
    /// Searching for pages, without a browser
    Crawling,
    /// Checking pages in the browser
    Browsing,
    Done,
}

#[derive(Debug)]
pub(crate) struct Live {
    state: Mutex<State>,
    pace: Arc<Pace>,
}

#[derive(Debug)]
struct State {
    report: Collector,
    phase: Phase,
    pass: Option<Pass>,
    started: Option<Instant>,
    /// Known as soon as the scan ends
    duration: Option<Duration>,
    queued_pages: usize,
    visits_done: usize,
    visits_planned: usize,
    /// When the latest pages were finished
    recent: VecDeque<Instant>,
    current: BTreeMap<usize, Current>,
    next_visit: usize,
}

/// A page that is open in the browser right now.
#[derive(Debug, Clone, Serialize)]
struct Current {
    url: Url,
    since: u64,
}

/// The state of a scan in numbers.
#[derive(Debug, Serialize)]
pub(crate) struct Progress<'a> {
    phase: Phase,
    /// The current pass
    pass: Option<Pass>,
    elapsed_seconds: u64,
    remaining_seconds: Option<u64>,
    /// Share of the checked pages over all passes
    percent: Option<u8>,
    /// Known addresses that still have to be requested
    pages_queued: usize,
    /// Every page counts once per pass
    visits_done: usize,
    visits_planned: usize,
    current: Vec<&'a Current>,
    counts: Counts,
    passes: Vec<PassView<'a>>,
    pace: Speed,
}

/// Shows the page as "currently open" as long as this value lives.
pub(crate) struct OpenVisit<'a> {
    live: &'a Live,
    id: usize,
}

impl Drop for OpenVisit<'_> {
    fn drop(&mut self) {
        self.live.lock().current.remove(&self.id);
    }
}

impl Live {
    pub(crate) fn new(scope: Scope, pace: Pace) -> Self {
        Self {
            pace: Arc::new(pace),
            state: Mutex::new(State {
                report: Collector::new(scope),
                phase: Phase::Waiting,
                pass: None,
                started: None,
                duration: None,
                queued_pages: 0,
                visits_done: 0,
                visits_planned: 0,
                recent: VecDeque::new(),
                current: BTreeMap::new(),
                next_visit: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for (at, event) in self.pace.take_events() {
            state.report.log(at, event);
        }
        state
    }

    pub(crate) fn pace(&self) -> &Arc<Pace> {
        &self.pace
    }

    /// Changes the report.
    pub(crate) fn edit(&self, change: impl FnOnce(&mut Collector)) {
        change(&mut self.lock().report);
    }

    pub(crate) fn log(&self, event: Event) {
        self.edit(|report| report.log(epoch_millis(), event));
    }

    pub(crate) fn start(&self) {
        let mut state = self.lock();
        state.started = Some(Instant::now());
        state.phase = Phase::Starting;
    }

    /// Everything is checked. Passes that were dropped for lack of a banner are not open.
    pub(crate) fn close_plan(&self) {
        let mut state = self.lock();
        state.visits_planned = state.visits_done;
    }

    pub(crate) fn finish(&self) {
        let (third_parties, files) = (self.pace.third_parties(), self.pace.hopeless());
        let mut state = self.lock();
        state.report.notes().throttled_third_parties = third_parties;
        state.report.notes().refused_files = files;
        state.duration = Some(state.elapsed());
        state.phase = Phase::Done;
        state.pass = None;
        state.queued_pages = 0;
    }

    pub(crate) fn set_phase(&self, phase: Phase, pass: Option<Pass>) {
        let mut state = self.lock();
        state.phase = phase;
        state.pass = pass;
    }

    pub(crate) fn set_queued_pages(&self, count: usize) {
        self.lock().queued_pages = count;
    }

    /// `open`: this many pages are left over all passes.
    pub(crate) fn plan(&self, open: usize) {
        let mut state = self.lock();
        state.visits_planned = state.visits_done + open;
    }

    pub(crate) fn open_visit(&self, url: Url) -> OpenVisit<'_> {
        let mut state = self.lock();
        let id = state.next_visit;
        state.next_visit += 1;
        let since = epoch_millis();
        state.current.insert(id, Current { url, since });
        OpenVisit { live: self, id }
    }

    pub(crate) fn visit_done(&self) {
        let mut state = self.lock();
        state.visits_done += 1;
        state.visits_planned = state.visits_planned.max(state.visits_done);
        state.recent.push_back(Instant::now());
        if state.recent.len() > MAX_RECENT {
            state.recent.pop_front();
        }
    }

    /// Checks whether new subdomains of the website actually belong to a third party.
    pub(crate) async fn resolve_names(&self) {
        let hosts = self.lock().report.take_unchecked_subdomains();
        for host in hosts {
            if let Some(real) = net::real_name(&host).await {
                self.edit(|report| report.set_cname(&host, &real));
            }
        }
    }

    /// Passes the state in numbers and everything that changed since `since` to `read`.
    /// Both belong to the same moment.
    pub(crate) fn read<T>(&self, since: u64, read: impl FnOnce(Progress, Changes) -> T) -> T {
        let state = self.lock();
        read(
            state.progress(self.pace.speed()),
            state.report.changes(since),
        )
    }

    /// The complete report as JSON.
    pub(crate) fn report(&self, is_finished: bool) -> serde_json::Result<Vec<u8>> {
        let state = self.lock();
        let pace = self.pace.speed();
        serde_json::to_vec(&state.report.report(is_finished, state.elapsed(), pace))
    }
}

impl State {
    fn elapsed(&self) -> Duration {
        self.duration
            .or_else(|| Some(self.started?.elapsed()))
            .unwrap_or_default()
    }

    fn progress(&self, pace: Speed) -> Progress<'_> {
        let percent = match (self.phase, self.visits_planned) {
            (Phase::Browsing | Phase::Crawling | Phase::Done, 1..) => {
                u8::try_from(self.visits_done * 100 / self.visits_planned).ok()
            }
            _ => None,
        };
        Progress {
            phase: self.phase,
            pass: self.pass,
            elapsed_seconds: self.elapsed().as_secs(),
            remaining_seconds: self.remaining().map(|time| time.as_secs()),
            percent,
            pages_queued: self.queued_pages,
            visits_done: self.visits_done,
            visits_planned: self.visits_planned,
            current: self.current.values().collect(),
            counts: self.report.counts(),
            passes: self.report.pass_views(),
            pace,
        }
    }

    /// Estimated from the speed of the latest pages, including pauses.
    fn remaining(&self) -> Option<Duration> {
        let first = self.recent.front()?;
        if self.phase != Phase::Browsing || self.recent.len() < MIN_RECENT {
            return None;
        }
        let done = u32::try_from(self.recent.len() - 1).ok()?;
        let open = u32::try_from(self.visits_planned - self.visits_done).ok()?;
        (first.elapsed() / done).checked_mul(open)
    }
}
