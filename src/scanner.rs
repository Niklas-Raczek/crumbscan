//! The course of a scan: find pages, check them in the browser and write everything into
//! [`Live`] meanwhile.

use crate::browser::{self, Findings, Visit, Work};
use crate::codes::{Event, Failure};
use crate::crawl::{self, Crawler, Source};
use crate::live::{Live, Phase};
use crate::net::GuardProxy;
use crate::pass::{Device, Pass};
use crate::picker::Picker;
use crate::request::ScanRequest;
use crate::scope::Scope;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

/// The network must be quiet for this long before a page counts as finished.
const SETTLE: Duration = Duration::from_millis(500);
/// We look for a cookie banner on this many different pages.
const MAX_BANNER_PAGES: usize = 3;

/// What the operator of the service allows for a scan.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Permissions {
    /// May the website reach addresses in the own network?
    pub(crate) private_network: bool,
    pub(crate) no_sandbox: bool,
}

/// Runs a scan until it is finished or `cancel` is triggered. What was found until then is
/// in `live` in any case.
pub(crate) async fn run(
    request: ScanRequest,
    permissions: Permissions,
    live: Arc<Live>,
    cancel: CancellationToken,
) -> Result<(), Failure> {
    let scope = Scope::new(&request.url, &request.aliases)?;
    let proxy = GuardProxy::start(permissions.private_network).await?;
    let Some(crawler) = cancel
        .run_until_cancelled(start_crawler(scope, &request, &proxy, &live))
        .await
    else {
        return Ok(());
    };
    let mut scanner = Scanner {
        crawler: crawler?,
        options: browser::Options {
            tabs: request.tabs.into(),
            timeout: Duration::from_secs(request.timeout_seconds),
            stay: Duration::from_secs(request.stay_seconds),
            settle: SETTLE,
            insecure: request.insecure,
            no_sandbox: permissions.no_sandbox,
            proxy: proxy.url(),
            languages: request.languages().join(","),
            timezone: request.timezone,
        },
        proxy,
        live,
        cancel,
        banner_page: None,
        has_results: false,
    };
    scanner.crawl().await;
    // Maybe the website only objects to the simple search for pages.
    scanner.live.pace().start_over();
    Ok(scanner.run(Picker::new(request.fast)).await?)
}

async fn start_crawler(
    scope: Scope,
    request: &ScanRequest,
    proxy: &GuardProxy,
    live: &Arc<Live>,
) -> Result<Crawler, Failure> {
    let number = |value: u32| usize::try_from(value).unwrap_or(usize::MAX);
    let options = crawl::Options {
        concurrency: request.concurrency.into(),
        max_pages: number(request.max_pages),
        max_variants: number(request.max_variants),
        ignore_robots: request.ignore_robots,
        js_paths: request.js_paths,
        common_paths: request.common_paths,
        insecure: request.insecure,
        accept_language: request.accept_language(),
        proxy: proxy.url(),
    };
    let host = scope.base().host_str().unwrap_or_default().to_owned();
    let crawler = Crawler::start(scope, options, &request.urls, Arc::clone(live)).await;
    if crawler.is_err() && proxy.refused().contains(&host) {
        return Err(Failure::PrivateNetwork { host });
    }
    crawler
}

/// Carries out all passes of a scan.
struct Scanner {
    crawler: Crawler,
    proxy: GuardProxy,
    options: browser::Options,
    live: Arc<Live>,
    cancel: CancellationToken,
    /// Here the cookie banner could be operated before
    banner_page: Option<Url>,
    has_results: bool,
}

impl Scanner {
    async fn crawl(&mut self) {
        self.live.set_phase(Phase::Crawling, None);
        let before = self.crawler.pages().len();
        self.cancel
            .clone()
            .run_until_cancelled(self.crawler.run())
            .await;
        let new_pages = self.crawler.pages().len() - before;
        if new_pages > 0 {
            self.live.log(Event::CrawlFinished { new_pages });
        }
    }

    /// Links created by JavaScript can lead to new pages, even after consent. So we repeat
    /// everything until there is nothing new anymore.
    async fn run(&mut self, mut picker: Picker) -> anyhow::Result<()> {
        // We first look for a banner on the start page, then on pages with another layout.
        let mut first = vec![self.crawler.scope().base().clone()];
        loop {
            let mut new = Vec::new();
            loop {
                let batch = picker.pick(self.crawler.pages());
                if batch.is_empty() {
                    break;
                }
                new.extend(batch.clone());
                self.live
                    .plan(batch.len() + count_visits(&Pass::OTHERS, &new));
                if !self.run_pass(Pass::FIRST, batch, &[]).await? {
                    self.skip(&Pass::OTHERS);
                    return Ok(());
                }
            }
            if new.is_empty() {
                return Ok(());
            }

            let mut banner_pages = std::mem::take(&mut first);
            for visit in new.iter().filter(|visit| visit.is_sample) {
                if banner_pages.len() < MAX_BANNER_PAGES && !banner_pages.contains(&visit.url) {
                    banner_pages.push(visit.url.clone());
                }
            }

            for (index, pass) in Pass::OTHERS.into_iter().enumerate() {
                let open = Pass::OTHERS.get(index..).unwrap_or_default();
                self.live.plan(count_visits(open, &new));
                let visits = select(pass, &new);
                if visits.is_empty() {
                    continue;
                }
                let known = self.banner_page.clone().map(|page| vec![page]);
                let pages = known.unwrap_or_else(|| banner_pages.clone());
                if !self.run_pass(pass, visits, &pages).await? {
                    self.skip(open);
                    return Ok(());
                }
            }
        }
    }

    /// `false`: the scan was stopped, or the website accepts nothing anymore.
    async fn run_pass(
        &mut self,
        pass: Pass,
        visits: Vec<Visit>,
        banner_pages: &[Url],
    ) -> anyhow::Result<bool> {
        let pages = visits.len();
        self.live.set_phase(Phase::Browsing, Some(pass));
        self.live.edit(|report| report.start_pass(pass));
        self.live.log(Event::PassStarted { pass, pages });

        let work = Work {
            pass,
            visits,
            banner_pages,
        };
        self.proxy.take_contacted();
        let scope = self.crawler.scope();
        let findings = browser::scan(work, scope, &self.options, &self.live, &self.cancel).await;
        let findings = match findings {
            // What is checked already must not get lost.
            Err(error) if self.has_results => Findings {
                error: Some(format!("{error:#}")),
                ..Findings::default()
            },
            findings => findings?,
        };
        self.has_results = true;
        self.live.log(Event::PassFinished {
            pass,
            banner: findings.banner.clone(),
            error: findings.error.clone(),
        });

        let contacted = self.proxy.take_contacted();
        let refused = self.proxy.refused();
        self.live.edit(|report| {
            report.finish_pass(pass, &findings, &contacted);
            report.notes().private_targets = refused;
        });
        self.live.resolve_names().await;
        for (link, page) in &findings.links {
            self.crawler.add_link(page, link, Source::Rendered);
        }
        if findings.banner_page.is_some() {
            self.banner_page = findings.banner_page;
        }
        if findings.blocked || self.cancel.is_cancelled() {
            return Ok(false);
        }
        self.crawl().await;
        Ok(!self.cancel.is_cancelled())
    }

    /// These passes are dropped because the website accepts nothing anymore. That belongs in
    /// the report as well.
    fn skip(&self, passes: &[Pass]) {
        if self.cancel.is_cancelled() {
            return;
        }
        let blocked = Findings {
            blocked: true,
            ..Findings::default()
        };
        for pass in passes {
            self.live
                .edit(|report| report.finish_pass(*pass, &blocked, &BTreeSet::new()));
        }
    }
}

/// The desktop visits all pages, the phone one page per layout.
fn select(pass: Pass, visits: &[Visit]) -> Vec<Visit> {
    let is_desktop = pass.device == Device::Desktop;
    let visits = visits.iter();
    visits
        .filter(|visit| is_desktop || visit.is_sample)
        .cloned()
        .collect()
}

fn count_visits(passes: &[Pass], visits: &[Visit]) -> usize {
    let passes = passes.iter();
    passes.map(|pass| select(*pass, visits).len()).sum()
}
