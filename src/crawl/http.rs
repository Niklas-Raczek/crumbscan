//! Plain requests without a browser. There is only GET here, on purpose.

use crate::extract::{self, Extracted, StaticRef};
use crate::pace::{Load, Pace};
use crate::refusal::{self, Kind, Refusal};
use crate::text::regex;
use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, Proxy, Response, header, redirect};
use std::io::Read;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex;
use url::Url;

const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (compatible; crumbscan/",
    env!("CARGO_PKG_VERSION"),
    ")"
);
/// We read no more than this of a file, not even after unpacking.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// According to the standard, an unpacked sitemap may have 50 MB.
const MAX_UNPACKED: u64 = 50 * 1024 * 1024;
/// After network errors there are more attempts, with growing pauses.
const RETRY_PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];

pub(super) struct Fetched {
    pub(super) status: u16,
    /// Set if the website turned us away
    pub(super) refusal: Option<Refusal>,
    pub(super) body: Body,
}

pub(super) enum Body {
    Html(Box<Extracted>),
    Text(String),
    /// Target of the redirect
    Redirect(String),
    Empty,
    /// Images, PDFs and everything else we are not interested in
    Other,
}

#[derive(Debug, Clone)]
pub(super) struct HttpClient {
    client: Client,
    pace: Arc<Pace>,
    /// The start page. After a pause it tells us whether the website works again.
    start: Arc<OnceLock<Url>>,
    /// After a pause, only a single request goes ahead.
    probing: Arc<Mutex<()>>,
}

impl HttpClient {
    pub(super) fn new(
        proxy: &str,
        insecure: bool,
        accept_language: &str,
        pace: Arc<Pace>,
    ) -> Result<Self> {
        let language = HeaderValue::from_str(accept_language)?;
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(HeaderMap::from_iter([(header::ACCEPT_LANGUAGE, language)]))
            // We check redirects ourselves, otherwise they lead to other websites.
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .tls_danger_accept_invalid_certs(insecure)
            .proxy(Proxy::all(proxy)?)
            .build()?;
        Ok(Self {
            client,
            pace,
            start: Arc::default(),
            probing: Arc::default(),
        })
    }

    /// From now on we know that the website answers at this address.
    pub(super) fn set_start(&self, url: Url) {
        // There is only one start page, a second call would have no effect.
        let _ = self.start.set(url);
    }

    /// Requests an address at the allowed pace. If the website slows us down, this waits as
    /// long as necessary. If the result still is a refusal, it is because of the address.
    pub(super) async fn get(&self, url: &Url) -> Result<Fetched> {
        let mut pauses = RETRY_PAUSES.iter();
        loop {
            self.wait_for_website().await;
            let ticket = self.pace.wait(Load::Request).await;
            let ticket = ticket.context("the website accepts no more requests")?;
            if self.pace.is_struggling() && self.start.get().is_some() {
                // The website slowed us down while we were waiting.
                continue;
            }
            let result = self.get_once(url).await;
            let is_shaky = match &result {
                Ok(fetched) => matches!(fetched.status, 502 | 504),
                Err(_) => true,
            };
            if is_shaky && let Some(pause) = pauses.next() {
                tokio::time::sleep(*pause).await;
                continue;
            }
            let refusal = match &result {
                Ok(Fetched {
                    refusal: Some(refusal),
                    ..
                }) => refusal.clone(),
                Ok(_) => {
                    self.pace.accepted(ticket);
                    return result;
                }
                // If the website was never reachable, it is no ban.
                Err(_) if self.start.get().is_none() => return result,
                Err(error) => Refusal::no_answer(&format!("{error:#}")),
            };
            let may_retry = self.pace.refused(ticket, url.as_str(), &refusal);
            let is_braking = refusal.kind == Kind::Limit || self.pace.is_struggling();
            if !(may_retry && is_braking) {
                return result;
            }
        }
    }

    /// After being slowed down, we only load the start page until it answers again. This
    /// shows whether it was a ban or just a single address.
    async fn wait_for_website(&self) {
        let Some(start) = self.start.get() else {
            return;
        };
        if !self.pace.is_struggling() {
            return;
        }
        let _only_one = self.probing.lock().await;
        while self.pace.is_struggling() {
            let Some(ticket) = self.pace.wait(Load::Request).await else {
                return;
            };
            let refusal = match self.get_once(start).await {
                Ok(fetched) => fetched.refusal,
                Err(error) => Some(Refusal::no_answer(&format!("{error:#}"))),
            };
            match refusal {
                None => self.pace.accepted(ticket),
                Some(refusal) => {
                    self.pace.refused(ticket, start.as_str(), &refusal);
                }
            }
        }
    }

    async fn get_once(&self, url: &Url) -> Result<Fetched> {
        let response = self.client.get(url.clone()).send().await?;
        let status = response.status();
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
        };
        if let Some(limit) = refusal::announced_limit(header) {
            self.pace.announce(limit);
        }
        let refusal = Refusal::find(status.as_u16(), header);
        if refusal.is_none() {
            self.pace.count(url.as_str());
        }
        let body = if status.is_redirection() {
            Body::Redirect(header_text(&response, &header::LOCATION))
        } else {
            read_body(response).await?
        };
        Ok(Fetched {
            status: status.as_u16(),
            refusal,
            body,
        })
    }
}

fn header_text(response: &Response, name: &header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// The server itself can ask for connections, too: `Link: <https://…>; rel=preconnect`
fn preconnects(response: &Response) -> Vec<StaticRef> {
    static PRECONNECT: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"(?i)<([^>]+)>[^,]*\brel="?preconnect"#));
    let headers = response.headers().get_all(header::LINK).iter();
    headers
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| PRECONNECT.captures_iter(value))
        .filter_map(|found| found.get(1))
        .map(|url| StaticRef {
            url: url.as_str().to_owned(),
            kind: "preconnect",
        })
        .collect()
}

async fn read_body(mut response: Response) -> Result<Body> {
    let content_type = header_text(&response, &header::CONTENT_TYPE).to_ascii_lowercase();
    let is_html = content_type.contains("html");
    let preconnects = preconnects(&response);
    let is_text = ["text/", "xml", "javascript", "json"]
        .iter()
        .any(|part| content_type.contains(part));
    // Large sitemaps often are packed (sitemap.xml.gz).
    let is_packed = response.url().path().ends_with(".xml.gz");
    if !is_html && !is_text && !is_packed {
        return Ok(Body::Other);
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let free = MAX_BODY - bytes.len();
        if chunk.len() >= free {
            bytes.extend(chunk.into_iter().take(free));
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    if is_packed && bytes.starts_with(&[0x1f, 0x8b]) {
        let mut unpacked = Vec::new();
        let limit = MAX_UNPACKED;
        GzDecoder::new(bytes.as_slice())
            .take(limit)
            .read_to_end(&mut unpacked)?;
        bytes = unpacked;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();

    if text.trim().is_empty() {
        Ok(Body::Empty)
    } else if is_html {
        // Parsing HTML takes computing time. In a thread of its own it does not block the
        // running downloads.
        let mut page = tokio::task::spawn_blocking(move || extract::html(&text)).await?;
        page.refs.extend(preconnects);
        Ok(Body::Html(Box::new(page)))
    } else {
        Ok(Body::Text(text))
    }
}
