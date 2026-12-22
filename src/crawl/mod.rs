//! Finds all pages with plain HTTP requests.

mod http;
mod queue;
mod robots;

use crate::codes::{Failure, Problem};
use crate::extract::{self, Extracted, StaticRef};
use crate::live::Live;
use crate::refusal::Reason;
use crate::scope::{Relation, Scope, Target, path_and_query};
use crate::text::{entries, regex, sanitize};
use anyhow::Result;
use futures::stream::{self, FuturesUnordered, StreamExt};
use http::{Body, Fetched, HttpClient};
use queue::{Job, Queue};
use regex::Regex;
use robots::Robots;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, LazyLock};
use url::Url;

const MAX_SITEMAPS: usize = 200;
const MAX_REDIRECTS: usize = 10;
/// We remember no more skipped links than this.
const MAX_DANGEROUS: usize = 10_000;
/// The maximum number of requests per page. Stops endless redirects.
const MAX_REQUESTS_PER_PAGE: usize = 10;
/// Guessed addresses are requested this slowly, so that they do not look like an attack.
const GUESSING_CONCURRENCY: usize = 2;
/// Content types of `WordPress` that have pages of their own.
const WORDPRESS_TYPES: &[&str] = &["pages", "posts", "product"];
const WORDPRESS_PAGE_SIZE: usize = 100;

const COMMON_PATHS: &str = include_str!("../../data/common-paths.txt");

/// Paths in JavaScript that lead to data and not to pages.
static DATA_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^/(api|ajax|rest|graphql|wp-json|wp-admin|_next|_nuxt)(/|$)"));

/// How was a page discovered?
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Start,
    /// Passed along with the order
    Given,
    Sitemap,
    Link,
    /// `onclick`, `data-href` or a path in JavaScript
    Hint,
    /// A forbidden path in robots.txt
    Robots,
    /// A link that JavaScript created in the browser
    Rendered,
    /// The public list of contents that `WordPress` offers
    Wordpress,
    /// One of the addresses many websites have
    Guess,
}

impl Source {
    /// Did someone claim that this page exists?
    fn is_certain(self) -> bool {
        !matches!(self, Self::Hint | Self::Robots | Self::Guess)
    }
}

#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "every switch is an option of its own"
)]
pub(crate) struct Options {
    pub(crate) concurrency: usize,
    pub(crate) max_pages: usize,
    pub(crate) max_variants: usize,
    pub(crate) ignore_robots: bool,
    pub(crate) js_paths: bool,
    pub(crate) common_paths: bool,
    pub(crate) insecure: bool,
    pub(crate) accept_language: String,
    /// Address of our own proxy
    pub(crate) proxy: String,
}

#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) source: Source,
    pub(crate) found_on: Option<Url>,
    /// Relative links are resolved against this address (`<base href>`)
    pub(crate) base: Url,
    pub(crate) refs: BTreeSet<StaticRef>,
    pub(crate) fingerprint: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct BrokenLink {
    #[serde(flatten)]
    pub(crate) problem: Problem,
    pub(crate) found_on: Option<Url>,
}

/// What attracted attention during the scan but is not a page.
#[derive(Debug, Default, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "every one is a fact of its own in the report"
)]
pub(crate) struct Notes {
    /// Not opened on purpose (logout, delete, ...)
    pub(crate) skipped_dangerous: BTreeSet<Url>,
    pub(crate) blocked_by_robots: BTreeSet<Url>,
    pub(crate) broken_links: BTreeMap<Url, BrokenLink>,
    /// Here the website turned the crawler away
    pub(crate) refused_pages: BTreeMap<Url, Reason>,
    /// Addresses of the website the browser could never load, no matter how slowly
    pub(crate) refused_files: BTreeMap<String, Reason>,
    /// Sitemap entries that only redirect: address -> target
    pub(crate) sitemap_redirects: BTreeMap<Url, String>,
    /// Hosts of sitemaps we did not read. If one belongs to the website, it is an alias.
    pub(crate) foreign_sitemaps: BTreeSet<String>,
    pub(crate) sitemap_limit_reached: bool,
    /// Every address returns the same page, as JavaScript apps do. Pages that do not exist
    /// cannot be recognised then.
    pub(crate) same_page_everywhere: bool,
    pub(crate) skipped_variants: usize,
    pub(crate) page_limit_reached: bool,
    /// Known addresses left open because of the page limit or a ban
    pub(crate) unvisited: usize,
    /// The website has locked us out, the scan is incomplete
    pub(crate) blocked: bool,
    /// Targets in the own network the website tried to reach
    pub(crate) private_targets: BTreeSet<String>,
    /// Third parties that throttled requests of the browser
    pub(crate) throttled_third_parties: BTreeSet<String>,
}

impl Notes {
    /// Is there something we know of but could not check?
    pub(crate) fn has_gaps(&self) -> bool {
        self.blocked
            || self.page_limit_reached
            || self.sitemap_limit_reached
            || !self.blocked_by_robots.is_empty()
            || !self.refused_pages.is_empty()
            || !self.refused_files.is_empty()
            || !self.throttled_third_parties.is_empty()
    }
}

/// What an error page looks like that is delivered with status 200.
#[derive(Debug)]
struct Soft404 {
    text_hash: u64,
    title: String,
}

impl Soft404 {
    /// When in doubt, it is a real page: better check one error page too many than miss a
    /// real one.
    fn matches(&self, page: &Extracted) -> bool {
        self.text_hash == page.text_hash
            || (!page.title.is_empty() && self.title == page.title && says_not_found(&page.title))
    }
}

fn says_not_found(title: &str) -> bool {
    static NOT_FOUND: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?i)\b404\b|not found|doesn.t exist|does not exist|nicht gefunden|nicht verfügbar|existiert nicht|introuvable|non trouvée|no encontrad|não encontrad|non trovat|niet gevonden|nie znaleziono|nenalezen|nenájden|nem található|nu a fost găsit|hittades inte|ikke fundet|ikke funnet|ei löydy|bulunamadı|δεν βρέθηκε|не найден|не знайден|не е намерен|nije pronađen|ni najden|見つかりません|未找到|找不到|찾을 수 없",
        )
    });
    NOT_FOUND.is_match(title)
}

#[derive(Debug)]
pub(crate) struct Crawler {
    http: HttpClient,
    scope: Scope,
    options: Options,
    robots: Robots,
    soft404: Option<Soft404>,
    /// Every address returns the same page, so guessing is pointless
    is_app: bool,
    has_guessed: bool,
    queue: Queue,
    requested: usize,
    pages: BTreeMap<Url, Page>,
    /// CSS and JS files of the website that were examined already
    assets_done: HashSet<Url>,
    live: Arc<Live>,
}

impl Crawler {
    /// Checks the start page, robots.txt, sitemaps and the behaviour for wrong addresses.
    /// `given` are further addresses that came with the order.
    pub(crate) async fn start(
        scope: Scope,
        options: Options,
        given: &[String],
        live: Arc<Live>,
    ) -> Result<Self, Failure> {
        let pace = Arc::clone(live.pace());
        let (proxy, language) = (&options.proxy, &options.accept_language);
        let http = HttpClient::new(proxy, options.insecure, language, pace)?;
        let (scope, start) = resolve_start(&http, scope).await?;
        http.set_start(scope.base().clone());
        live.edit(|report| report.set_scope(scope.clone()));

        let mut crawler = Self {
            http,
            scope,
            robots: Robots::default(),
            soft404: None,
            is_app: false,
            has_guessed: false,
            queue: Queue::new(options.max_variants),
            requested: 0,
            options,
            pages: BTreeMap::new(),
            assets_done: HashSet::new(),
            live,
        };
        crawler.load_robots().await;
        crawler.learn_soft404(&start).await;

        let base = crawler.scope.base().clone();
        crawler.add_link(&base, base.as_str(), Source::Start);
        for address in given {
            crawler.add_link(&base, address, Source::Given);
        }
        crawler.load_sitemaps().await;
        if crawler.options.ignore_robots {
            // Forbidden paths often reveal pages that are linked nowhere else.
            let paths: Vec<String> = crawler
                .robots
                .disallowed_paths()
                .map(str::to_owned)
                .collect();
            for path in paths {
                crawler.add_link(&base, &path, Source::Robots);
            }
        }
        Ok(crawler)
    }

    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(crate) fn pages(&self) -> &BTreeMap<Url, Page> {
        &self.pages
    }

    /// Writes something down for the report.
    fn note(&self, change: impl FnOnce(&mut Notes)) {
        self.live.edit(|report| change(report.notes()));
    }

    /// Requests a file of the website with a fixed address.
    async fn read(&self, path: &str) -> Option<Body> {
        let url = self.scope.base().join(path).ok()?;
        let fetched = self.http.get(&url).await.ok()?;
        (fetched.status == 200).then_some(fetched.body)
    }

    async fn load_robots(&mut self) {
        if let Some(Body::Text(text)) = self.read("/robots.txt").await {
            self.robots = Robots::parse(&text);
        }
    }

    /// Some websites answer with "200 OK" even for wrong addresses. We request one that
    /// does not exist and remember what that looks like.
    async fn learn_soft404(&mut self, start: &Fetched) {
        let probe = self.read("/crumbscan-this-page-does-not-exist").await;
        let (Some(Body::Html(probe)), Body::Html(start)) = (probe, &start.body) else {
            return;
        };
        if start.text_hash == probe.text_hash {
            self.is_app = true;
            self.note(|notes| notes.same_page_everywhere = true);
            return;
        }
        self.soft404 = Some(Soft404 {
            text_hash: probe.text_hash,
            title: probe.title,
        });
    }

    async fn load_sitemaps(&mut self) {
        let base = self.scope.base().clone();
        let mut todo = self.robots.sitemaps.clone();
        for usual in ["/sitemap.xml", "/sitemap_index.xml", "/wp-sitemap.xml"] {
            todo.push(usual.to_owned());
        }
        let mut done = HashSet::new();

        while let Some(location) = todo.pop() {
            let Ok(url) = base.join(&location) else {
                continue;
            };
            let host = url.host_str().unwrap_or_default();
            if self.scope.relation(host) != Relation::Website {
                let host = sanitize(host);
                self.note(|notes| {
                    notes.foreign_sitemaps.insert(host);
                });
                continue;
            }
            let url = self.scope.normalize(&url);
            if done.contains(&url) {
                continue;
            }
            // There is no need to know more pages than we may visit.
            if self.queue.len() >= self.request_limit() {
                self.note(|notes| notes.page_limit_reached = true);
                return;
            }
            if done.len() >= MAX_SITEMAPS {
                self.note(|notes| notes.sitemap_limit_reached = true);
                return;
            }
            done.insert(url.clone());
            let Some(Body::Text(xml)) = self.read(url.as_str()).await else {
                continue;
            };
            let locations = extract::sitemap_locs(&xml);
            if xml.contains("<sitemapindex") {
                todo.extend(locations);
            } else {
                for location in locations {
                    self.add_link(&base, &location, Source::Sitemap);
                }
            }
        }
    }

    /// Puts a link into the queue if it is new and allowed.
    pub(crate) fn add_link(&mut self, from: &Url, href: &str, source: Source) {
        let url = match self.scope.classify(from, href) {
            Target::Page(url) => url,
            Target::Dangerous(url) => {
                self.note(|notes| {
                    if notes.skipped_dangerous.len() < MAX_DANGEROUS {
                        notes.skipped_dangerous.insert(url);
                    }
                });
                return;
            }
            Target::Asset | Target::External => return,
        };
        if !self.queue.remember(&url) {
            return;
        }
        let is_allowed = self.options.ignore_robots
            || matches!(source, Source::Start | Source::Given)
            || self.robots.allows(path_and_query(&url));
        if is_allowed {
            let has_origin = matches!(source, Source::Link | Source::Hint | Source::Rendered);
            self.queue
                .push(url, source, has_origin.then(|| from.clone()));
        } else if source.is_certain() {
            self.note(|notes| {
                notes.blocked_by_robots.insert(url);
            });
        }
    }

    /// Searches for pages until there is nothing new anymore.
    pub(crate) async fn run(&mut self) {
        self.follow_links(self.options.concurrency).await;
        if !self.has_guessed && !self.live.pace().has_given_up() {
            self.has_guessed = true;
            self.ask_wordpress().await;
            self.follow_links(self.options.concurrency).await;
            self.guess();
            self.follow_links(GUESSING_CONCURRENCY).await;
        }
        self.live.resolve_names().await;
        let skipped = self.queue.skipped_variants;
        self.note(|notes| notes.skipped_variants = skipped);
    }

    /// Alternates between pages and their scripts.
    async fn follow_links(&mut self, concurrency: usize) {
        loop {
            let before = self.pages.len();
            self.visit_queue(concurrency).await;
            self.scan_assets().await;
            if self.pages.len() == before && self.queue.is_empty() {
                break;
            }
        }
    }

    /// `WordPress` publishes a list of all its pages and posts, including those that are
    /// linked nowhere.
    async fn ask_wordpress(&mut self) {
        #[derive(Deserialize)]
        struct Content {
            link: String,
        }

        let is_wordpress = self.pages.values().any(|page| {
            let mut refs = page.refs.iter();
            refs.any(|found| found.url.contains("/wp-content/"))
        });
        let is_allowed = self.options.ignore_robots || self.robots.allows("/wp-json/wp/v2/pages");
        if !is_wordpress || !is_allowed {
            return;
        }
        let base = self.scope.base().clone();
        for kind in WORDPRESS_TYPES {
            for number in 1.. {
                if self.is_full() || self.queue.len() >= self.request_limit() {
                    return;
                }
                let path = format!(
                    "/wp-json/wp/v2/{kind}?_fields=link&per_page={WORDPRESS_PAGE_SIZE}&page={number}"
                );
                let Some(Body::Text(json)) = self.read(&path).await else {
                    break;
                };
                let contents: Vec<Content> = serde_json::from_str(&json).unwrap_or_default();
                for content in &contents {
                    self.add_link(&base, &content.link, Source::Wordpress);
                }
                if contents.len() < WORDPRESS_PAGE_SIZE {
                    break;
                }
            }
        }
    }

    /// Adds addresses that many websites have without linking to them.
    fn guess(&mut self) {
        if !self.options.common_paths || self.is_app || self.is_full() {
            return;
        }
        let base = self.scope.base().clone();
        for path in entries(COMMON_PATHS) {
            self.add_link(&base, path, Source::Guess);
        }
    }

    async fn visit_queue(&mut self, concurrency: usize) {
        let mut running = FuturesUnordered::new();
        loop {
            while running.len() < concurrency {
                let Some(job) = self.next_job(running.len()) else {
                    break;
                };
                let http = self.http.clone();
                running.push(async move {
                    let result = http.get(&job.url).await;
                    (job, result)
                });
            }
            let Some((job, result)) = running.next().await else {
                break;
            };
            self.handle(job, result);
            self.live.set_queued_pages(self.queue.len() + running.len());
        }
    }

    fn request_limit(&self) -> usize {
        self.options.max_pages.saturating_mul(MAX_REQUESTS_PER_PAGE)
    }

    fn is_full(&self) -> bool {
        self.pages.len() >= self.options.max_pages || self.requested >= self.request_limit()
    }

    fn next_job(&mut self, running: usize) -> Option<Job> {
        let is_full = self.is_full() || self.pages.len() + running >= self.options.max_pages;
        let is_blocked = self.live.pace().has_given_up();
        if (is_full || is_blocked) && !self.queue.is_empty() {
            let open = self.queue.count_untried();
            self.note(|notes| {
                notes.page_limit_reached |= is_full && open > 0;
                notes.blocked |= is_blocked;
                notes.unvisited += open;
            });
            self.queue.clear();
        }
        let job = self.queue.pop()?;
        self.requested += 1;
        Some(job)
    }

    fn handle(&mut self, job: Job, result: Result<Fetched>) {
        if job.is_second_try
            && result
                .as_ref()
                .is_ok_and(|fetched| fetched.refusal.is_none())
        {
            self.note(|notes| {
                notes.refused_pages.remove(&job.url);
            });
        }
        let problem = match result {
            Err(error) if self.live.pace().has_given_up() => {
                let detail = sanitize(&format!("{error:#}"));
                self.note(|notes| {
                    notes.blocked = true;
                    notes
                        .refused_pages
                        .insert(job.url, Reason::NoAnswer { detail });
                });
                return;
            }
            Err(error) => Problem::LoadFailed {
                detail: sanitize(&format!("{error:#}")),
            },
            Ok(Fetched {
                body: Body::Redirect(location),
                ..
            }) => return self.follow(&job, &location),
            Ok(Fetched {
                refusal: Some(refusal),
                ..
            }) => {
                if job.source.is_certain() {
                    let url = job.url.clone();
                    self.note(|notes| {
                        notes.refused_pages.insert(url, refusal.reason);
                    });
                    // There is one more attempt at the end, often at a calmer pace.
                    self.queue.postpone(job);
                }
                return;
            }
            Ok(Fetched { status, .. }) if status >= 400 => Problem::HttpStatus { status },
            Ok(Fetched {
                body: Body::Html(page),
                ..
            }) => {
                if !self
                    .soft404
                    .as_ref()
                    .is_some_and(|soft| soft.matches(&page))
                {
                    return self.add_page(job, *page);
                }
                Problem::Soft404
            }
            Ok(_) => return,
        };
        // Guessed addresses that do not exist are no fault of the website.
        if job.source.is_certain() {
            let link = BrokenLink {
                problem,
                found_on: job.found_on,
            };
            self.note(|notes| {
                notes.broken_links.insert(job.url, link);
            });
        }
    }

    fn follow(&mut self, job: &Job, location: &str) {
        if job.source == Source::Sitemap {
            let (url, target) = (job.url.clone(), sanitize(location));
            self.note(|notes| {
                notes.sitemap_redirects.insert(url, target);
            });
        }
        self.add_link(&job.url, location, job.source);
    }

    fn add_page(&mut self, job: Job, page: Extracted) {
        let base = page
            .base_href
            .as_deref()
            .and_then(|href| job.url.join(href).ok())
            .unwrap_or_else(|| job.url.clone());
        for link in &page.links {
            self.add_link(&base, link, Source::Link);
        }
        for hint in &page.hints {
            self.add_link(&base, hint, Source::Hint);
        }
        self.add_code_paths(&base, page.code_paths);
        let page = Page {
            source: job.source,
            found_on: job.found_on,
            base,
            refs: page.refs,
            fingerprint: page.fingerprint,
        };
        self.live.edit(|report| report.add_page(&job.url, &page));
        self.pages.insert(job.url, page);
    }

    /// Reads all CSS and JS files of the website exactly once and searches them for external
    /// addresses and, if wanted, for paths of the website.
    async fn scan_assets(&mut self) {
        let mut todo: BTreeSet<(Url, AssetKind)> = self
            .pages
            .values()
            .flat_map(|page| {
                page.refs.iter().filter_map(|reference| {
                    let kind = AssetKind::of(reference)?;
                    Some((page.base.join(&reference.url).ok()?, kind))
                })
            })
            .collect();

        while !todo.is_empty() {
            let mut batch = Vec::new();
            for (url, kind) in std::mem::take(&mut todo) {
                let url = match self.scope.relation(url.host_str().unwrap_or_default()) {
                    Relation::Website => self.scope.normalize(&url),
                    Relation::Subdomain | Relation::ThirdParty => continue,
                };
                if self.assets_done.insert(url.clone()) {
                    batch.push((url, kind));
                }
            }

            let http = &self.http;
            let files: Vec<(Url, AssetKind, Result<Fetched>)> = stream::iter(batch)
                .map(|(url, kind)| async move {
                    let fetched = http.get(&url).await;
                    (url, kind, fetched)
                })
                .buffer_unordered(self.options.concurrency)
                .collect()
                .await;

            for (url, kind, fetched) in files {
                if let Ok(Fetched {
                    status: 200,
                    body: Body::Text(text),
                    ..
                }) = fetched
                {
                    todo.extend(self.scan_asset(&url, kind, &text));
                }
            }
        }
    }

    /// Searches a file and returns the stylesheets it imports.
    fn scan_asset(&mut self, file: &Url, kind: AssetKind, text: &str) -> Vec<(Url, AssetKind)> {
        let found = match kind {
            AssetKind::Css => extract::css_urls(text),
            AssetKind::Script => extract::js_urls(text),
        };
        let mut imports = Vec::new();
        for url in found.iter().filter_map(|found| file.join(found).ok()) {
            if kind == AssetKind::Css && url.path().to_ascii_lowercase().ends_with(".css") {
                imports.push((url.clone(), kind));
            }
            self.live
                .edit(|report| report.add_code_reference(url.as_str(), file));
            // Full addresses of the website itself may be pages as well.
            if kind == AssetKind::Script {
                self.add_link(file, url.as_str(), Source::Hint);
            }
        }
        if kind == AssetKind::Script {
            self.add_code_paths(file, extract::js_paths(text));
        }
        imports
    }

    /// Strings in JavaScript that look like pages of the website.
    fn add_code_paths(&mut self, from: &Url, paths: Vec<String>) {
        if self.options.js_paths {
            for path in paths {
                if !DATA_PATH.is_match(&path) {
                    self.add_link(from, &path, Source::Hint);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AssetKind {
    Css,
    Script,
}

impl AssetKind {
    fn of(reference: &StaticRef) -> Option<Self> {
        match reference.kind {
            "css" => Some(Self::Css),
            "script" => Some(Self::Script),
            _ => None,
        }
    }
}

/// Follows the start address, for example from http to https or to www.
async fn resolve_start(http: &HttpClient, scope: Scope) -> Result<(Scope, Fetched), Failure> {
    let mut url = scope.base().clone();
    for _ in 0..MAX_REDIRECTS {
        let fetched = http.get(&url).await.map_err(|error| Failure::Unreachable {
            detail: sanitize(&format!("{error:#}")),
        })?;
        let Body::Redirect(location) = &fetched.body else {
            if let Some(refusal) = fetched.refusal {
                return Err(Failure::Refused {
                    reason: refusal.reason,
                });
            }
            if fetched.status >= 400 {
                return Err(Failure::HttpStatus {
                    status: fetched.status,
                });
            }
            return Ok((scope.with_base(url), fetched));
        };
        let next = url.join(location).map_err(anyhow::Error::from)?;
        if !scope.is_same_site(&next) {
            return Err(Failure::RedirectsElsewhere { target: next });
        }
        url = next;
    }
    Err(Failure::TooManyRedirects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_with_the_same_title_are_not_lost() {
        let page = |title: &str, text: &str| {
            extract::html(&format!("<title>{title}</title><p>{text}</p>"))
        };
        let soft404 = |page: &Extracted| Soft404 {
            text_hash: page.text_hash,
            title: page.title.clone(),
        };
        // Many websites have the same title everywhere.
        let same_title = soft404(&page("Acme Inc.", "There is nothing here"));
        assert!(!same_title.matches(&page("Acme Inc.", "Our services")));
        assert!(same_title.matches(&page("Acme Inc.", "There is nothing here")));

        let clear = soft404(&page("Seite nicht gefunden", "Searched for: /a"));
        assert!(clear.matches(&page("Seite nicht gefunden", "Searched for: /b")));
    }

    #[test]
    fn common_paths_are_pages_and_never_dangerous() {
        let scope = Scope::new("https://a.test", &[]).unwrap();
        let mut count = 0;
        for path in entries(COMMON_PATHS) {
            let target = scope.classify(scope.base(), path);
            assert!(matches!(target, Target::Page(_)), "{path}: {target:?}");
            count += 1;
        }
        assert!(count > 200);
    }

    #[test]
    fn data_is_not_mistaken_for_pages() {
        assert!(DATA_PATH.is_match("/api/v2/products") && DATA_PATH.is_match("/graphql"));
        assert!(!DATA_PATH.is_match("/apiary") && !DATA_PATH.is_match("/products"));
    }
}
