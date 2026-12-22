//! The pace of a scan. Crawler and browser share it, because to the website both are the
//! same visitor.
//!
//! As long as the website does not object, the scan runs as fast as the order allows. When it reports a
//! limit, three things happen: the scan pauses, measures how many requests went through
//! until then, and continues below that. If that goes well, it carefully speeds up again. It
//! only gives up when the website accepts nothing at all for the configured time.

use crate::codes::Event;
use crate::refusal::{Kind, Reason, Refusal};
use crate::text::{epoch_millis, sanitize};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

/// The period we measure over.
const WINDOW: Duration = Duration::from_secs(60);
/// Anything shorter would be pure chance.
const MIN_SPAN: Duration = Duration::from_secs(2);
/// From here on, a measurement is reliable enough not to be exceeded anymore.
const FIRM_SPAN: Duration = Duration::from_secs(30);
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const MAX_PAUSE: Duration = Duration::from_secs(10 * 60);
/// How long it has to go well before we speed up again.
const SPEED_UP_AFTER: Duration = Duration::from_secs(30);
const SPEED_UP: f64 = 1.2;
/// After a limit, the scan continues with this share of the measured value ...
const SLOW_DOWN: f64 = 0.75;
/// ... and later with this one at most.
const SAFE_SHARE: f64 = 0.9;
const SLOWEST: f64 = 2.0;
/// Where we start if even the very first request is refused.
const CAUTIOUS: f64 = 30.0;
/// This many refusals in a row without mentioning a limit look like a ban.
const REFUSALS_IN_A_ROW: u32 = 3;
/// How often an address may fail while others work. After that, it is the address itself.
/// The value for a limit is high, because it can hit the same one several times by chance.
const MAX_TRIES: u32 = 3;
const MAX_TRIES_AT_LIMIT: u32 = 8;
/// A ban without mentioning a limit rarely ends by itself. We do not wait as long for it.
const BAN_PATIENCE_DIVISOR: u32 = 4;

/// How many requests does something cause at the website?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Load {
    /// A plain request
    Request,
    /// A page in the browser, with all files of the website
    Visit,
}

/// Permission for a request, with the time it began.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ticket(Instant);

#[derive(Debug)]
pub(crate) struct Pace {
    patience: Duration,
    /// Maximum set by the user
    max_per_minute: Option<f64>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// Allowed requests per minute, `None` = full speed
    allowed: Option<f64>,
    /// The website has refused above this before
    ceiling: Option<f64>,
    next_slot: Instant,
    paused_until: Option<Instant>,
    last_change: Instant,
    /// Accepted requests of the last minute
    accepted: VecDeque<Instant>,
    total: u64,
    /// Start of the measurement
    since: Instant,
    /// Highest rate that went well for a full minute
    proven: f64,
    last_hit: Option<Instant>,
    /// Limits in a row without anything getting through in between
    strikes: u32,
    struggling_since: Option<Instant>,
    /// Requests per minute that went through before the last objection, and whether it was
    /// measured for long enough
    measured: (f64, bool),
    refusals_in_a_row: u32,
    /// From this many refusals without mentioning a limit, we suspect a ban
    suspicious_row: u32,
    tries: HashMap<String, Tries>,
    /// Addresses that are always refused, no matter how slow we are
    hopeless: BTreeMap<String, Reason>,
    /// The address behind the latest slowdowns, and the pace before them
    culprit: Option<Culprit>,
    /// Average number of requests to the website per page in the browser
    visit_cost: f64,
    gave_up: bool,
    limit: Option<Limit>,
    announced: Option<String>,
    /// Third parties that throttled requests of the browser
    third_parties: BTreeSet<String>,
    /// What happened, with the time: the report collects it.
    events: Vec<(u64, Event)>,
}

#[derive(Debug, Default)]
struct Tries {
    count: u32,
    /// `total` at the last failure
    total: u64,
}

#[derive(Debug)]
struct Culprit {
    address: String,
    allowed: Option<f64>,
    ceiling: Option<f64>,
}

/// What is known about the limit of the website.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Limit {
    /// How often were we slowed down?
    hits: u32,
    /// Requests per minute that went through before the website refused
    measured_per_minute: Option<u32>,
    /// Measured for less than half a minute
    is_rough: bool,
    reason: Reason,
    last_hit_at: u64,
}

/// The pace as shown to the user. All values count requests to the website itself only.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Speed {
    requests_total: u64,
    requests_last_minute: usize,
    /// Current brake, `null` = full speed
    allowed_per_minute: Option<u32>,
    /// When the scan continues after a pause
    paused_until: Option<u64>,
    limit: Option<Limit>,
    /// What the website itself says about its limit
    announced: Option<String>,
    gave_up: bool,
}

impl Pace {
    pub(crate) fn new(patience: Duration, max_per_minute: Option<u32>) -> Self {
        let now = Instant::now();
        let max_per_minute = max_per_minute.map(f64::from);
        Self {
            patience,
            max_per_minute,
            state: Mutex::new(State {
                allowed: max_per_minute,
                ceiling: None,
                next_slot: now,
                paused_until: None,
                last_change: now,
                accepted: VecDeque::new(),
                total: 0,
                since: now,
                proven: 0.0,
                last_hit: None,
                strikes: 0,
                struggling_since: None,
                measured: (0.0, false),
                refusals_in_a_row: 0,
                suspicious_row: REFUSALS_IN_A_ROW,
                tries: HashMap::new(),
                hopeless: BTreeMap::new(),
                culprit: None,
                visit_cost: 1.0,
                gave_up: false,
                limit: None,
                announced: None,
                third_parties: BTreeSet::new(),
                events: Vec::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until the next request is allowed. `None`: the website accepts nothing anymore.
    pub(crate) async fn wait(&self, load: Load) -> Option<Ticket> {
        loop {
            let free = {
                let mut state = self.lock();
                if state.gave_up {
                    return None;
                }
                let now = Instant::now();
                state.speed_up(now, self.max_per_minute);
                let free = state.next_slot.max(state.paused_until.unwrap_or(now));
                if free <= now {
                    state.paused_until = None;
                    state.next_slot = now + state.spacing(load);
                    return Some(Ticket(now));
                }
                free
            };
            sleep_until(free).await;
        }
    }

    /// The website answered at this address and did not refuse.
    pub(crate) fn count(&self, address: &str) {
        let mut state = self.lock();
        let now = Instant::now();
        state.total += 1;
        state.accepted.push_back(now);
        state.measure(now);
        state.tries.remove(address);
    }

    /// A request or page went through without objection.
    pub(crate) fn accepted(&self, ticket: Ticket) {
        let mut state = self.lock();
        // What was on its way before the limit says nothing about the time after it.
        if state.last_hit.is_none_or(|hit| ticket.0 > hit) {
            if state.strikes > 0 {
                state.say(Event::Resumed);
            }
            if state.refusals_in_a_row >= state.suspicious_row && state.strikes == 1 {
                // False alarm: this website simply has many forbidden pages.
                state.suspicious_row = state.suspicious_row.saturating_mul(2);
            }
            state.strikes = 0;
            state.refusals_in_a_row = 0;
            state.struggling_since = None;
        }
    }

    /// The browser may try even if the crawler was locked out.
    pub(crate) fn start_over(&self) {
        let mut state = self.lock();
        state.gave_up = false;
        state.strikes = 0;
        state.refusals_in_a_row = 0;
        state.suspicious_row = REFUSALS_IN_A_ROW;
        state.struggling_since = None;
        state.paused_until = None;
        state.tries.clear();
    }

    pub(crate) fn take_events(&self) -> Vec<(u64, Event)> {
        std::mem::take(&mut self.lock().events)
    }

    /// The website refused. `true`: this address may try again later.
    pub(crate) fn refused(&self, ticket: Ticket, address: &str, refusal: &Refusal) -> bool {
        let mut state = self.lock();
        // What was on its way before the last slowdown does not slow us down again.
        if state.last_hit.is_none_or(|hit| ticket.0 > hit) {
            state.refusals_in_a_row += 1;
            let patience = match refusal.kind {
                Kind::Limit => Some(self.patience),
                Kind::Refused if state.refusals_in_a_row >= state.suspicious_row => {
                    Some(self.patience / BAN_PATIENCE_DIVISOR)
                }
                Kind::Refused => None,
            };
            if let Some(patience) = patience {
                state.blame(address);
                state.hit(refusal, patience);
            }
        }
        if state.gave_up {
            return false;
        }
        let may_retry = state.count_try(address, refusal.kind);
        if !may_retry && refusal.kind == Kind::Limit {
            state.give_up_on(address, refusal);
        }
        may_retry
    }

    /// Has nothing been accepted since the last slowdown?
    pub(crate) fn is_struggling(&self) -> bool {
        let state = self.lock();
        state.strikes > 0 && !state.gave_up
    }

    pub(crate) fn has_given_up(&self) -> bool {
        self.lock().gave_up
    }

    /// Remembers how many requests a page causes in the browser.
    pub(crate) fn learn_visit(&self, requests: usize) {
        let requests = f64::from(u32::try_from(requests).unwrap_or(u32::MAX)).max(1.0);
        let mut state = self.lock();
        state.visit_cost += (requests - state.visit_cost) * 0.2;
    }

    pub(crate) fn announce(&self, text: String) {
        self.lock().announced = Some(text);
    }

    /// Is this address always refused? Then it is no reason to slow down.
    pub(crate) fn is_hopeless(&self, address: &str) -> bool {
        self.lock().hopeless.contains_key(address)
    }

    pub(crate) fn hopeless(&self) -> BTreeMap<String, Reason> {
        let state = self.lock();
        let entries = state.hopeless.iter();
        entries
            .map(|(address, reason)| (sanitize(address), reason.clone()))
            .collect()
    }

    pub(crate) fn third_party_refused(&self, host: String) {
        self.lock().third_parties.insert(host);
    }

    pub(crate) fn third_parties(&self) -> BTreeSet<String> {
        self.lock().third_parties.clone()
    }

    pub(crate) fn speed(&self) -> Speed {
        let mut state = self.lock();
        let now = Instant::now();
        state.measure(now);
        let pause = state.paused_until.filter(|until| *until > now);
        Speed {
            requests_total: state.total,
            requests_last_minute: state.accepted.len(),
            allowed_per_minute: state.allowed.map(whole),
            paused_until: pause.map(|until| epoch_millis() + millis(until - now)),
            limit: state.limit.clone(),
            announced: state.announced.clone(),
            gave_up: state.gave_up,
        }
    }
}

impl State {
    /// Accepted requests per minute, and whether it was measured for long enough.
    fn measure(&mut self, now: Instant) -> (f64, bool) {
        while self.accepted.front().is_some_and(|at| now - *at >= WINDOW) {
            self.accepted.pop_front();
        }
        let span = (now - self.since).clamp(MIN_SPAN, WINDOW);
        let count = u32::try_from(self.accepted.len()).unwrap_or(u32::MAX);
        let rate = f64::from(count) * 60.0 / span.as_secs_f64();
        if span == WINDOW && self.last_hit.is_none_or(|hit| now - hit >= WINDOW) {
            self.proven = self.proven.max(rate);
        }
        (rate, span >= FIRM_SPAN)
    }

    fn spacing(&self, load: Load) -> Duration {
        let cost = match load {
            Load::Request => 1.0,
            Load::Visit => self.visit_cost,
        };
        self.allowed.map_or(Duration::ZERO, |allowed| {
            Duration::from_secs_f64(60.0 * cost / allowed)
        })
    }

    /// Remembers which address is about to slow us down.
    fn blame(&mut self, address: &str) {
        if self
            .culprit
            .as_ref()
            .is_none_or(|old| old.address != address)
        {
            self.culprit = Some(Culprit {
                address: address.to_owned(),
                allowed: self.allowed,
                ceiling: self.ceiling,
            });
        }
    }

    /// `false`: this address has failed often enough.
    fn count_try(&mut self, address: &str, kind: Kind) -> bool {
        let total = self.total;
        // The same pace went well for a full minute before. So it rather is the address.
        let is_calm = self.measured.0 < self.proven * 0.8;
        let (max, weight) = match kind {
            Kind::Limit if is_calm => (MAX_TRIES_AT_LIMIT, 3),
            Kind::Limit => (MAX_TRIES_AT_LIMIT, 1),
            Kind::Refused => (MAX_TRIES, 1),
        };
        let tries = self.tries.entry(address.to_owned()).or_default();
        // If nothing gets through at all, it is not this address.
        if tries.count == 0 || total > tries.total {
            tries.count += weight;
            tries.total = total;
        }
        tries.count < max
    }

    /// This address always fails. If it was the only reason to slow down, the old pace applies.
    fn give_up_on(&mut self, address: &str, refusal: &Refusal) {
        let reason = refusal.reason.clone();
        self.say(Event::AddressGivenUp {
            address: sanitize(address),
            reason: reason.clone(),
        });
        self.hopeless.insert(address.to_owned(), reason);
        if let Some(culprit) = self.culprit.take_if(|culprit| culprit.address == address) {
            self.allowed = culprit.allowed;
            self.ceiling = culprit.ceiling;
        }
    }

    fn hit(&mut self, refusal: &Refusal, patience: Duration) {
        let now = Instant::now();
        if self.strikes == 0 {
            self.measured = self.measure(now);
        }
        self.strikes += 1;
        self.last_hit = Some(now);
        self.last_change = now;
        // Without a clear statement, the first time is only a suspicion. If nothing gets through
        // after the pause either, it was a ban.
        let is_certain = refusal.kind == Kind::Limit || self.strikes > 1;
        let is_new = self.strikes == if refusal.kind == Kind::Limit { 1 } else { 2 };
        if is_new {
            self.slow_down();
        }
        if is_certain {
            self.remember_limit(refusal, is_new);
        }

        let doubled = FIRST_PAUSE * 2_u32.saturating_pow(self.strikes.min(10) - 1);
        let pause = doubled
            .min(MAX_PAUSE)
            .max(refusal.retry_after.unwrap_or_default());
        let since = *self.struggling_since.get_or_insert(now);
        self.gave_up |= now - since >= patience || pause > patience;
        self.paused_until = (!self.gave_up).then_some(now + pause);

        let (reason, pause_seconds) = (refusal.reason.clone(), pause.as_secs());
        self.say(if self.gave_up {
            Event::GaveUp { reason }
        } else if is_certain {
            Event::SlowedDown {
                reason,
                pause_seconds,
                allowed_per_minute: self.allowed.map(whole),
            }
        } else {
            Event::BanSuspected {
                reason,
                pause_seconds,
            }
        });
    }

    /// Reduces the pace below what went through before the objection.
    fn slow_down(&mut self) {
        let (measured, is_firm) = self.measured;
        if measured == 0.0 {
            self.allowed.get_or_insert(CAUTIOUS);
            return;
        }
        // If the same pace was proven to be fine before, it rather is a single page.
        if measured < self.proven * 0.8 {
            return;
        }
        let slower = self.allowed.map_or(measured, |old| old.min(measured)) * SLOW_DOWN;
        self.allowed = Some(slower.max(SLOWEST));
        if is_firm {
            self.ceiling = Some((measured * SAFE_SHARE).max(SLOWEST));
        }
    }

    fn remember_limit(&mut self, refusal: &Refusal, is_new: bool) {
        let (measured, is_firm) = self.measured;
        let old = self.limit.take();
        let hits = old.as_ref().map_or(0, |old| old.hits) + 1;
        let old = old.map(|old| (old.measured_per_minute, old.is_rough));
        let (measured_per_minute, is_rough) = if is_new && measured > 0.0 {
            (Some(whole(measured)), !is_firm)
        } else {
            old.unwrap_or((None, true))
        };
        self.limit = Some(Limit {
            hits,
            measured_per_minute,
            is_rough,
            reason: refusal.reason.clone(),
            last_hit_at: epoch_millis(),
        });
    }

    fn say(&mut self, event: Event) {
        self.events.push((epoch_millis(), event));
    }

    fn speed_up(&mut self, now: Instant, max_per_minute: Option<f64>) {
        let Some(allowed) = self.allowed else { return };
        if self.last_hit.is_none() || self.strikes > 0 || now - self.last_change < SPEED_UP_AFTER {
            return;
        }
        // A pace we do not make use of is not tested either.
        if self.measure(now).0 < allowed * 0.7 {
            return;
        }
        let limits = [self.ceiling, max_per_minute].into_iter().flatten();
        self.allowed = Some(limits.fold(allowed * SPEED_UP, f64::min));
        self.last_change = now;
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "only shown to the user, never negative"
)]
fn whole(value: f64) -> u32 {
    value.round() as u32
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(kind: Kind, retry_after: Option<u64>) -> Refusal {
        Refusal {
            kind,
            reason: Reason::HttpStatus { status: 429 },
            retry_after: retry_after.map(Duration::from_secs),
        }
    }

    /// A website that accepts `burst` requests at once and `per_minute` after that.
    struct Website {
        per_minute: f64,
        burst: f64,
        stock: f64,
        last: Instant,
    }

    impl Website {
        fn new(per_minute: f64, burst: f64) -> Self {
            let last = Instant::now();
            Self {
                per_minute,
                burst,
                stock: burst,
                last,
            }
        }

        fn accepts(&mut self) -> bool {
            let now = Instant::now();
            let refill = (now - self.last).as_secs_f64() * self.per_minute / 60.0;
            self.stock = (self.stock + refill).min(self.burst);
            self.last = now;
            let accepts = self.stock >= 1.0;
            self.stock -= f64::from(u8::from(accepts));
            accepts
        }
    }

    /// Requests `count` addresses and returns the duration and the number of refusals.
    async fn crawl(pace: &Pace, website: &mut Website, count: usize) -> (Duration, u32) {
        let (start, mut refusals) = (Instant::now(), 0);
        for number in 0..count {
            loop {
                let ticket = pace.wait(Load::Request).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                if website.accepts() {
                    pace.count(&format!("/{number}"));
                    pace.accepted(ticket);
                    break;
                }
                refusals += 1;
                let limit = refusal(Kind::Limit, None);
                assert!(pace.refused(ticket, &format!("/{number}"), &limit));
            }
        }
        (start.elapsed(), refusals)
    }

    #[tokio::test(start_paused = true)]
    async fn finds_the_pace_a_website_accepts() {
        for (per_minute, burst) in [(30.0, 5.0), (120.0, 1.0), (600.0, 50.0)] {
            let pace = Pace::new(Duration::from_secs(3600), None);
            let mut website = Website::new(per_minute, burst);
            crawl(&pace, &mut website, 200).await;
            // Settled: hardly any refusals left, and still not slower than necessary.
            let (duration, refusals) = crawl(&pace, &mut website, 300).await;
            let reached = 300.0 * 60.0 / duration.as_secs_f64();
            assert!(refusals <= 4, "{per_minute}/min: {refusals} refusals");
            assert!(
                reached >= per_minute * 0.5,
                "{per_minute}/min: only {reached:.0}"
            );
        }
    }

    /// Eight requests at a time, like in a real scan.
    #[tokio::test(start_paused = true)]
    async fn no_address_is_lost_to_a_limit() {
        for (per_minute, burst) in [(20.0, 1.0), (60.0, 5.0), (300.0, 20.0)] {
            let pace = Pace::new(Duration::from_secs(3600), None);
            let website = Mutex::new(Website::new(per_minute, burst));
            let open = Mutex::new((0..150).collect::<VecDeque<_>>());
            let worker = || async {
                loop {
                    let ticket = pace.wait(Load::Request).await.unwrap();
                    let Some(number) = open.lock().unwrap().pop_front() else {
                        break;
                    };
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if website.lock().unwrap().accepts() {
                        pace.count(&format!("/{number}"));
                        pace.accepted(ticket);
                        continue;
                    }
                    let limit = refusal(Kind::Limit, None);
                    assert!(pace.refused(ticket, &format!("/{number}"), &limit));
                    open.lock().unwrap().push_back(number);
                }
            };
            futures::future::join_all((0..8).map(|_| worker())).await;
            assert!(pace.hopeless().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_broken_address_does_not_stop_everything() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let mut website = Website::new(1e9, 1e9);
        let broken = refusal(Kind::Limit, None);
        let mut tries = 0;
        loop {
            crawl(&pace, &mut website, 20).await;
            tries += 1;
            let ticket = pace.wait(Load::Request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            if !pace.refused(ticket, "/broken", &broken) {
                break;
            }
        }
        assert!(tries <= MAX_TRIES_AT_LIMIT);
        assert!(pace.is_hopeless("/broken"));
        // The scan does not stay slow because of it.
        assert!(pace.speed().allowed_per_minute.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_that_sometimes_works_is_never_hopeless() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let mut website = Website::new(1e9, 1e9);
        for _ in 0..50 {
            crawl(&pace, &mut website, 20).await;
            let ticket = pace.wait(Load::Request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            assert!(pace.refused(ticket, "/ajax", &refusal(Kind::Limit, None)));
            pace.count("/ajax");
        }
        assert!(!pace.is_hopeless("/ajax"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_limit_means_no_brake() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let (duration, _) = crawl(&pace, &mut Website::new(1e9, 1e9), 1000).await;
        assert!(duration < Duration::from_secs(21), "{duration:?}");
        assert!(pace.speed().limit.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn waits_as_long_as_the_website_asks() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let start = Instant::now();
        let ticket = pace.wait(Load::Request).await.unwrap();
        assert!(pace.refused(ticket, "/", &refusal(Kind::Limit, Some(120))));
        assert!(pace.speed().paused_until.is_some());
        pace.wait(Load::Request).await.unwrap();
        assert_eq!(start.elapsed().as_secs(), 120);
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_only_after_the_configured_time() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let start = Instant::now();
        while let Some(ticket) = pace.wait(Load::Request).await {
            // If everything is blocked, it is not the single address.
            pace.refused(ticket, "/", &refusal(Kind::Limit, None));
        }
        assert!(start.elapsed() >= Duration::from_secs(3600));
        assert!(start.elapsed() < Duration::from_secs(2 * 3600));
        assert!(pace.has_given_up());
    }

    #[tokio::test(start_paused = true)]
    async fn single_forbidden_pages_do_not_slow_the_scan_down() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let forbidden = refusal(Kind::Refused, None);
        let mut answers = Vec::new();
        for _ in 0..3 {
            let ticket = pace.wait(Load::Request).await.unwrap();
            answers.push(pace.refused(ticket, "/internal", &forbidden));
            assert!(!pace.is_struggling());
            tokio::time::sleep(Duration::from_millis(5)).await;
            let ticket = pace.wait(Load::Request).await.unwrap();
            pace.count("/");
            pace.accepted(ticket);
        }
        assert_eq!(answers, [true, true, false]);
        assert!(pace.speed().allowed_per_minute.is_none());
    }

    /// Requests forbidden pages until a ban is suspected.
    async fn visit_until_struggling(pace: &Pace) -> usize {
        for count in 1.. {
            let ticket = pace.wait(Load::Request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            pace.refused(ticket, &format!("/{count}"), &refusal(Kind::Refused, None));
            if pace.is_struggling() {
                return count;
            }
        }
        unreachable!()
    }

    #[tokio::test(start_paused = true)]
    async fn many_forbidden_pages_are_not_mistaken_for_a_ban() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let mut website = Website::new(1e9, 1e9);
        for expected in [3, 6, 12] {
            assert_eq!(visit_until_struggling(&pace).await, expected);
            // The start page still works, so it was a false alarm.
            crawl(&pace, &mut website, 1).await;
        }
        assert!(pace.speed().allowed_per_minute.is_none());
        assert!(pace.speed().limit.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_ban_without_explanation_slows_the_scan_down() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let mut website = Website::new(1e9, 1e9);
        crawl(&pace, &mut website, 100).await;
        visit_until_struggling(&pace).await;
        // Nothing gets through after the pause either.
        let ticket = pace.wait(Load::Request).await.unwrap();
        pace.refused(ticket, "/", &refusal(Kind::Refused, None));
        crawl(&pace, &mut website, 1).await;
        assert!(pace.speed().allowed_per_minute.is_some());
        assert_eq!(pace.speed().limit.unwrap().hits, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn simultaneous_refusals_count_once() {
        let pace = Pace::new(Duration::from_secs(3600), None);
        let mut tickets = Vec::new();
        for _ in 0..8 {
            tickets.push(pace.wait(Load::Request).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        for (number, ticket) in tickets.into_iter().enumerate() {
            pace.refused(ticket, &number.to_string(), &refusal(Kind::Limit, None));
        }
        assert_eq!(pace.speed().limit.unwrap().hits, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn respects_the_configured_maximum() {
        let pace = Pace::new(Duration::from_secs(3600), Some(60));
        let (duration, _) = crawl(&pace, &mut Website::new(1e9, 1e9), 61).await;
        assert_eq!(duration.as_secs(), 60);
    }
}
