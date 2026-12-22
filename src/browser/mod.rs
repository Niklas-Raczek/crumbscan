//! Loads every page in a real Chromium and records what happens.
//!
//! Before the click on a banner, every page is a first visit: no cookies, empty stores.
//! After a decision, every tab keeps its state, just like the browser of a real visitor.

mod consent;
mod frames;
mod guard;
mod recording;
mod tab;
mod visitor;

pub(crate) use recording::{Cookie, Initiator, Request, Scan, Setter, Status, Store, Stored};

use crate::codes::{Banner, Cause, Problem};
use crate::live::Live;
use crate::pace::{Load, Pace};
use crate::pass::{Choice, Device, Pass};
use crate::scope::Scope;
use crate::text::sanitize;
use anyhow::{Context, Result, anyhow};
use chromiumoxide::detection::{DetectionOptions, default_executable};
use chromiumoxide::{Browser, BrowserConfig};
use futures::{StreamExt, future};
use guard::ReadOnlyGuard;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tab::Tab;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use url::Url;

const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Chromium never calls port 1, as a matter of principle.
const DEAD_URL: &str = "http://127.0.0.1:1/";
const DEAD_UPDATE_URL: &str = "url-source=http://127.0.0.1:1/";

#[derive(Debug, Clone)]
pub(crate) struct Options {
    pub(crate) tabs: usize,
    pub(crate) timeout: Duration,
    /// A tab stays on every page for at least this long.
    pub(crate) stay: Duration,
    /// How long must the network be quiet before a page counts as finished?
    pub(crate) settle: Duration,
    pub(crate) insecure: bool,
    pub(crate) no_sandbox: bool,
    pub(crate) proxy: String,
    /// For example `de-DE,de,en`
    pub(crate) languages: String,
    /// For example `Europe/Berlin`
    pub(crate) timezone: String,
}

/// A page that is to be opened in the browser.
#[derive(Debug, Clone)]
pub(crate) struct Visit {
    pub(crate) url: Url,
    /// The first page with this layout. Here we look especially long.
    pub(crate) is_sample: bool,
}

/// What is to be checked in a pass?
#[derive(Debug)]
pub(crate) struct Work<'a> {
    pub(crate) pass: Pass,
    pub(crate) visits: Vec<Visit>,
    /// Here we look for a cookie banner, one after the other
    pub(crate) banner_pages: &'a [Url],
}

/// What remains after a pass. The findings themselves are in the report by then.
#[derive(Debug, Default)]
pub(crate) struct Findings {
    /// Links that only came into being in the browser: address -> page
    pub(crate) links: BTreeMap<String, Url>,
    /// Only for passes with a decision in the banner
    pub(crate) banner: Option<Banner>,
    /// The page on which the banner could be operated
    pub(crate) banner_page: Option<Url>,
    /// Hosts that were contacted before the click on the banner
    pub(crate) before_click: BTreeSet<String>,
    /// The website has locked us out
    pub(crate) blocked: bool,
    /// The pass was aborted, the findings are incomplete
    pub(crate) error: Option<String>,
}

pub(crate) async fn scan(
    work: Work<'_>,
    scope: &Scope,
    options: &Options,
    live: &Live,
    cancel: &CancellationToken,
) -> Result<Findings> {
    let profile = create_profile()?;
    let chromium =
        default_executable(DetectionOptions::default()).map_err(|error| anyhow!(error))?;
    let version = major_version(&chromium).await?;
    let (mut browser, mut handler) = Browser::launch(config(
        options,
        work.pass.device,
        &version,
        &chromium,
        profile.path(),
    )?)
    .await
    .context(
        "Chromium does not start. If it says \"No usable sandbox\", see the section \
             \"Sandbox\" in SECURITY.md",
    )?;
    let connection = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let result = cancel
        .run_until_cancelled(scan_all(&browser, &version, work, scope, options, live))
        .await;

    // Its profile folder can only be deleted safely once Chromium has ended.
    close(&mut browser).await;
    connection.abort();
    result.unwrap_or_else(|| Ok(Findings::default()))
}

async fn close(browser: &mut Browser) {
    let closed = timeout(CLOSE_TIMEOUT, async {
        browser.close().await?;
        browser.wait().await?;
        anyhow::Ok(())
    })
    .await;
    if !matches!(closed, Ok(Ok(()))) {
        // It does not respond anymore, so end it without asking.
        let _ = browser.kill().await;
    }
}

async fn scan_all(
    browser: &Browser,
    version: &str,
    work: Work<'_>,
    scope: &Scope,
    options: &Options,
    live: &Live,
) -> Result<Findings> {
    let guard = ReadOnlyGuard::enable(browser, scope).await?;
    let crew = Crew {
        browser,
        guard: &guard,
        scope,
        options,
        pass: work.pass,
        version,
        live,
        queue: Mutex::new(work.visits.into_iter().map(|visit| (visit, true)).collect()),
        links: Mutex::default(),
        before_click: Mutex::default(),
    };
    let result = tokio::select! {
        result = crew.work(work.banner_pages) => result,
        () = guard.run() => Err(anyhow!("Chromium ended unexpectedly")),
    };

    // Even after a crash, what was found until then counts.
    let blocked = crew.pace().has_given_up();
    let (banner, banner_page, error) = match result {
        Ok(Some((banner, page))) => (Some(banner), page, None),
        Ok(None) => (None, None, None),
        Err(error) => (None, None, Some(sanitize(&format!("{error:#}")))),
    };
    crew.report_leftovers(banner.as_ref(), error.is_some());
    if let Some(scan) = guard.unassigned(scope.base()) {
        crew.record(scan, false).await;
    }
    Ok(Findings {
        links: std::mem::take(&mut *lock(&crew.links)),
        banner,
        banner_page,
        before_click: std::mem::take(&mut *lock(&crew.before_click)),
        blocked,
        error,
    })
}

/// The tabs of a pass and what they share.
struct Crew<'a> {
    browser: &'a Browser,
    guard: &'a ReadOnlyGuard<'a>,
    scope: &'a Scope,
    options: &'a Options,
    pass: Pass,
    /// Major version of the browser
    version: &'a str,
    /// Open pages, and whether they may have another try after a failure
    queue: Mutex<VecDeque<(Visit, bool)>>,
    links: Mutex<BTreeMap<String, Url>>,
    before_click: Mutex<BTreeSet<String>>,
    live: &'a Live,
}

impl<'a> Crew<'a> {
    fn pace(&self) -> &Arc<Pace> {
        self.live.pace()
    }

    /// Passes what happened on a page to the report at once.
    async fn record(&self, scan: Scan, is_final: bool) {
        self.live
            .edit(|report| report.add_scan(self.pass, &scan, is_final));
        let found_on = &scan.url;
        let links = scan.links.into_iter();
        lock(&self.links).extend(links.map(|link| (link, found_on.clone())));
        self.live.resolve_names().await;
    }

    /// Returns what came of the banner and on which page it could be operated.
    async fn work(&self, banner_pages: &[Url]) -> Result<Option<(Banner, Option<Url>)>> {
        let mut tab = self.open_tab().await?;
        let choice = self.pass.moment.choice();
        let mut result = None;
        if let Some(choice) = choice {
            let (banner, page) = self.find_banner(&mut tab, choice, banner_pages).await?;
            if page.is_none() {
                tab.close().await;
                // Being locked out does not mean that there is no banner.
                let is_known = !self.pace().has_given_up();
                return Ok(is_known.then_some((banner, None)));
            }
            result = Some((banner, page));
        }
        let page = result.as_ref().and_then(|(_, page)| page.as_ref());
        let decision = choice.zip(page);

        let count = self.options.tabs.min(lock(&self.queue).len()).max(1);
        let others = (1..count).map(|_| async {
            let mut tab = self.open_tab().await?;
            if self.prepare(&mut tab, decision).await? {
                self.visit_pages(tab, decision).await?;
            } else {
                tab.close().await;
            }
            anyhow::Ok(())
        });
        future::try_join(
            self.visit_pages(tab, decision),
            future::try_join_all(others),
        )
        .await?;
        Ok(result)
    }

    /// Nothing is left out silently: what remains is listed as unchecked in the report.
    fn report_leftovers(&self, banner: Option<&Banner>, has_failed: bool) {
        if matches!(banner, Some(Banner::NotFound | Banner::Failed { .. })) {
            // This applies to the whole pass and is noted there.
            return;
        }
        let cause = if has_failed {
            Cause::PassFailed
        } else if self.pace().has_given_up() {
            Cause::WebsiteBlocked
        } else {
            Cause::BannerUnusable
        };
        for (visit, _) in std::mem::take(&mut *lock(&self.queue)) {
            let mut scan = Scan::new(visit.url);
            scan.problem = Some(Problem::NotChecked { cause });
            self.live
                .edit(|report| report.add_scan(self.pass, &scan, true));
        }
    }

    async fn open_tab(&self) -> Result<Tab<'a>> {
        Tab::open(
            self.browser,
            self.guard,
            self.pass,
            self.version,
            self.scope,
            self.options,
            self.pace(),
        )
        .await
    }

    async fn replace(&self, tab: &mut Tab<'a>) -> Result<()> {
        let broken = std::mem::replace(tab, self.open_tab().await?);
        broken.close().await;
        Ok(())
    }

    /// Tries the pages one by one until a banner can be operated on one of them.
    async fn find_banner(
        &self,
        tab: &mut Tab<'a>,
        choice: Choice,
        pages: &[Url],
    ) -> Result<(Banner, Option<Url>)> {
        let mut result = Banner::NotFound;
        for url in pages {
            let (banner, is_usable) = self.decide(tab, url, choice).await?;
            match banner {
                Banner::Clicked { .. } if is_usable => return Ok((banner, Some(url.clone()))),
                Banner::NotFound => {}
                Banner::Clicked { name } | Banner::Failed { name } => {
                    result = Banner::Failed { name };
                }
            }
            self.replace(tab).await?;
        }
        Ok((result, None))
    }

    async fn decide(&self, tab: &mut Tab<'a>, url: &Url, choice: Choice) -> Result<(Banner, bool)> {
        while let Some(ticket) = self.pace().wait(Load::Visit).await {
            let open = self.live.open_visit(url.clone());
            let mut decision = tab.decide(url, choice, self.options).await;
            drop(open);
            let refusal = decision.scan.refusal.take();
            let has_clicked = matches!(decision.banner, Banner::Clicked { .. });
            lock(&self.before_click).extend(decision.before_click);
            if has_clicked {
                self.record(decision.scan, false).await;
            } else {
                // Without a click, everything is like in the first pass.
                let requests = decision.scan.requests.into_iter();
                lock(&self.before_click).extend(requests.map(|request| request.host));
            }
            let may_retry = if let Some((address, refusal)) = refusal {
                self.pace().refused(ticket, &address, &refusal)
            } else {
                self.pace().accepted(ticket);
                false
            };
            if has_clicked || !may_retry {
                return Ok((decision.banner, decision.is_usable));
            }
            self.replace(tab).await?;
        }
        Ok((Banner::NotFound, false))
    }

    /// Every tab decides for itself, because each one is a visitor of its own.
    async fn prepare(&self, tab: &mut Tab<'a>, decision: Option<(Choice, &Url)>) -> Result<bool> {
        let Some((choice, url)) = decision else {
            return Ok(true);
        };
        for _ in 0..tab::CONSENT_ATTEMPTS {
            if let (Banner::Clicked { .. }, true) = self.decide(tab, url, choice).await? {
                return Ok(true);
            }
            self.replace(tab).await?;
        }
        Ok(false)
    }

    /// Takes the next page as soon as the previous one is finished and the pace allows it.
    async fn visit_pages(&self, mut tab: Tab<'a>, decision: Option<(Choice, &Url)>) -> Result<()> {
        while !lock(&self.queue).is_empty() {
            let Some(ticket) = self.pace().wait(Load::Visit).await else {
                break;
            };
            let Some((visit, may_retry)) = lock(&self.queue).pop_front() else {
                break;
            };
            let open = self.live.open_visit(visit.url.clone());
            let (mut scan, is_usable) = tab.scan(&visit, self.scope, self.options).await;
            drop(open);
            self.pace().learn_visit(scan.website_requests);

            let next_try = if let Some((address, refusal)) = scan.refusal.take() {
                // With the next try at a calmer pace, hopefully nothing is missing anymore.
                let is_worth_it = self.pace().refused(ticket, &address, &refusal);
                scan.problem = Some(Problem::Refused {
                    address,
                    reason: refusal.reason,
                });
                is_worth_it.then_some(may_retry)
            } else {
                self.pace().accepted(ticket);
                (scan.problem.is_some() && may_retry).then_some(false)
            };
            if let Some(may_retry) = next_try {
                // The findings of the first try count anyway.
                scan.problem = None;
                lock(&self.queue).push_back((visit, may_retry));
                self.record(scan, false).await;
            } else {
                self.record(scan, true).await;
                self.live.visit_done();
            }

            if !is_usable {
                // Crashed or stuck: go on with a fresh tab.
                self.replace(&mut tab).await?;
                if !self.prepare(&mut tab, decision).await? {
                    break;
                }
            }
        }
        tab.close().await;
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// "Chromium 156.0.8078.149 built on ..." -> "156"
async fn major_version(chromium: &Path) -> Result<String> {
    let output = Command::new(chromium).arg("--version").output().await?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split([' ', '.'])
        .find(|part| part.parse::<u32>().is_ok())
        .map(str::to_owned)
        .with_context(|| format!("Unknown version of Chromium: {}", sanitize(&text)))
}

fn config(
    options: &Options,
    device: Device,
    version: &str,
    chromium: &Path,
    profile: &Path,
) -> Result<BrowserConfig> {
    // Careful: chromiumoxide itself puts the "--" in front of every switch.
    let mut config = BrowserConfig::builder()
        .window_size(1440, 900)
        .request_timeout(options.timeout + Duration::from_secs(10))
        .user_data_dir(profile)
        .chrome_executable(chromium)
        // Unlike the setting per tab, this applies to workers as well.
        .arg(("user-agent", visitor::user_agent(device, version).as_str()))
        // The defaults of the library allow popups, which we could not observe.
        .disable_default_args()
        .args([
            // Keep embedded pages in the same process, so that we see their requests.
            "disable-site-isolation-trials",
            // Chromium itself must not phone home.
            "disable-background-networking",
            "disable-breakpad",
            "disable-client-side-phishing-detection",
            "disable-component-update",
            "disable-default-apps",
            "disable-domain-reliability",
            "disable-sync",
            "metrics-recording-only",
            "no-default-browser-check",
            "no-first-run",
            "no-pings",
            // Do not slow down tabs in the background.
            "disable-background-timer-throttling",
            "disable-backgrounding-occluded-windows",
            "disable-renderer-backgrounding",
            // Runs in a container without a graphics card and with little shared memory.
            "disable-dev-shm-usage",
            "disable-gpu",
        ])
        // Trackers often hide from programs. But the report is supposed to show what a real
        // visitor gets.
        .arg(("disable-blink-features", "AutomationControlled"))
        // Requests to Google about accounts and updates cannot be switched off entirely, so
        // they lead nowhere.
        .arg(("gaia-url", DEAD_URL))
        .arg(("component-updater", DEAD_UPDATE_URL))
        .arg(("proxy-server", options.proxy.as_str()))
        // Without this exception, localhost would bypass the proxy.
        .arg(("proxy-bypass-list", "<-loopback>"))
        .arg(("password-store", "basic"))
        .arg((
            "lang",
            options.languages.split(',').next().unwrap_or_default(),
        ))
        .arg(("accept-lang", options.languages.as_str()))
        // Otherwise WebRTC would connect without passing the network protection.
        .arg(("force-webrtc-ip-handling-policy", "disable_non_proxied_udp"))
        .arg((
            "disable-features",
            [
                "IsolateOrigins",
                "site-per-process",
                // Would ask Google as soon as a page has a form.
                "AutofillServerCommunication",
                // Open addresses exactly as given.
                "HttpsUpgrades",
                "HttpsFirstBalancedModeAutoEnable",
                "MediaRouter",
                "OptimizationHints",
                "Translate",
                // Asks Google for the time.
                "NetworkTimeServiceQuerying",
            ]
            .as_slice(),
        ));
    config = if options.insecure {
        // Unlike the setting of the library, this applies to service workers as well.
        config.arg("ignore-certificate-errors")
    } else {
        config.respect_https_errors()
    };
    if options.no_sandbox {
        config = config.no_sandbox();
    }
    config.build().map_err(|error| anyhow!(error))
}

/// Creates the profile folder of the browser. It vanishes together with the value.
fn create_profile() -> Result<TempDir> {
    let profile = tempfile::Builder::new().prefix("crumbscan-").tempdir()?;
    let settings = profile.path().join("Default");
    std::fs::create_dir(&settings)?;
    let preferences = serde_json::json!({
        // Separate profiles count as incognito in Chromium, where third-party cookies are
        // blocked. An ordinary visitor gets them, so we allow them.
        "profile": { "cookie_controls_mode": 0 },
        // Chromium contacts its search engine by itself, and those requests would end up in
        // the report. The Docker image switches it off by policy, but crumbscan has to be
        // clean without it as well.
        "default_search_provider_data": { "template_url_data": {
            "short_name": "none",
            "keyword": "none",
            "url": format!("{DEAD_URL}?q={{searchTerms}}"),
            "prepopulate_id": 0,
            "id": "2",
            "synced_guid": "7c2a6f0e-9a1b-4c1d-8e2f-000000000001",
            "safe_for_autoreplace": false,
            "is_active": 1,
        }},
    });
    std::fs::write(settings.join("Preferences"), preferences.to_string())?;
    Ok(profile)
}
