//! An order for a scan, the way the API accepts it.

use crate::text::regex;
use anyhow::{Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;
use std::sync::LazyLock;

const MAX_URL: usize = 2000;
const MAX_URLS: usize = 10_000;
const MAX_ALIASES: usize = 50;
/// A page costs between 20 and 100 requests at the website. A quick human visitor opens one
/// every few seconds.
const DEFAULT_REQUESTS_PER_MINUTE: u32 = 300;

static LANGUAGE: LazyLock<Regex> =
    LazyLock::new(|| regex("^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8}){0,2}$"));
static TIMEZONE: LazyLock<Regex> = LazyLock::new(|| regex("^[A-Za-z0-9_+/-]{1,50}$"));

/// Only `url` is required. Unknown fields are an error, so that no typo goes unnoticed.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "every switch is an option of its own"
)]
pub(crate) struct ScanRequest {
    /// The address to start with, for example `https://example.com`
    pub(crate) url: String,
    /// Further addresses of this website that are known from elsewhere, for example from the
    /// database of a CMS. They can be many, so the status does not repeat them.
    #[serde(skip_serializing)]
    pub(crate) urls: Vec<String>,
    /// Further domains of the same website. Links to them are rewritten to the start
    /// address. Important when scanning a local copy.
    pub(crate) aliases: Vec<String>,
    /// Also check pages that robots.txt forbids. Only for your own websites!
    pub(crate) ignore_robots: bool,
    /// Try paths that appear as text in the website's own scripts
    pub(crate) js_paths: bool,
    /// Try addresses that many websites have, like `/login`
    pub(crate) common_paths: bool,
    /// Check only three of all pages with the same layout in the browser
    pub(crate) fast: bool,
    /// Accept invalid certificates, for example self-signed ones on test servers
    pub(crate) insecure: bool,
    /// Language of the simulated visitor, for example `de-DE`
    pub(crate) language: String,
    /// Time zone of the simulated visitor. Some banners only appear in Europe.
    pub(crate) timezone: String,
    pub(crate) max_pages: u32,
    /// The maximum number of variants of a page that only differ in their parameters
    pub(crate) max_variants: u32,
    /// Browser tabs that are open at the same time
    pub(crate) tabs: u16,
    /// Simultaneous requests while searching for pages
    pub(crate) concurrency: u16,
    /// Maximum duration per page
    pub(crate) timeout_seconds: u64,
    /// Minimum duration per page. Three times as long on the first page of every layout.
    pub(crate) stay_seconds: u64,
    /// Never faster than this, counted at the website itself. About as fast as a quick human
    /// visitor by default, so that the scan does not look like an attack. `None` = as fast as
    /// the website allows. The scan also recognises a limit by itself.
    pub(crate) max_requests_per_minute: Option<u32>,
    /// This long the scan waits if the website does not accept anything anymore
    pub(crate) patience_seconds: u64,
}

impl Default for ScanRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            urls: Vec::new(),
            aliases: Vec::new(),
            ignore_robots: false,
            js_paths: true,
            common_paths: true,
            fast: false,
            insecure: false,
            language: "en-US".to_owned(),
            timezone: "Europe/Berlin".to_owned(),
            max_pages: 5000,
            max_variants: 100,
            tabs: 6,
            concurrency: 8,
            timeout_seconds: 20,
            stay_seconds: 4,
            max_requests_per_minute: Some(DEFAULT_REQUESTS_PER_MINUTE),
            patience_seconds: 3600,
        }
    }
}

impl ScanRequest {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(!self.url.trim().is_empty(), "url is missing");
        ensure!(self.url.len() <= MAX_URL, "url is too long");
        ensure!(self.urls.len() <= MAX_URLS, "more than {MAX_URLS} urls");
        ensure!(
            self.urls.iter().all(|url| url.len() <= MAX_URL),
            "one of the urls is too long"
        );
        ensure!(
            self.aliases.len() <= MAX_ALIASES,
            "more than {MAX_ALIASES} aliases"
        );
        ensure!(
            LANGUAGE.is_match(&self.language),
            "language must look like \"en-US\""
        );
        ensure!(
            TIMEZONE.is_match(&self.timezone),
            "timezone must look like \"Europe/Berlin\""
        );
        let numbers: [(&str, u64, RangeInclusive<u64>); 8] = [
            ("max_pages", self.max_pages.into(), 1..=100_000),
            ("max_variants", self.max_variants.into(), 0..=100_000),
            ("tabs", self.tabs.into(), 1..=32),
            ("concurrency", self.concurrency.into(), 1..=64),
            ("timeout_seconds", self.timeout_seconds, 1..=300),
            ("stay_seconds", self.stay_seconds, 1..=60),
            (
                "max_requests_per_minute",
                self.max_requests_per_minute.unwrap_or(1).into(),
                1..=100_000,
            ),
            ("patience_seconds", self.patience_seconds, 0..=86_400),
        ];
        for (name, value, allowed) in numbers {
            let (from, to) = (allowed.start(), allowed.end());
            ensure!(
                allowed.contains(&value),
                "{name} must be between {from} and {to}"
            );
        }
        Ok(())
    }

    /// What such a visitor usually has set in the browser: `de-DE`, `de`, `en`
    pub(crate) fn languages(&self) -> Vec<&str> {
        let general = self.language.split('-').next().unwrap_or_default();
        let mut languages = vec![self.language.as_str(), general, "en"];
        languages.dedup();
        languages
    }

    /// The same as a header, the way browsers send it: `de-DE,de;q=0.9,en;q=0.8`
    pub(crate) fn accept_language(&self) -> String {
        let languages = self.languages().into_iter().zip([10, 9, 8]);
        let parts: Vec<String> = languages
            .map(|(language, weight)| match weight {
                10 => language.to_owned(),
                _ => format!("{language};q=0.{weight}"),
            })
            .collect();
        parts.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> serde_json::Result<ScanRequest> {
        serde_json::from_str(json)
    }

    #[test]
    fn only_the_url_is_required() {
        let check = |json| parse(json).unwrap().validate();
        check(r#"{"url":"https://a.test"}"#).unwrap();
        for wrong in [
            "{}",
            r#"{"url":"https://a.test","tabs":0}"#,
            r#"{"url":"https://a.test","language":"de\r\nX-Evil: 1"}"#,
            r#"{"url":"https://a.test","timezone":"' --flag"}"#,
        ] {
            assert!(check(wrong).is_err(), "{wrong}");
        }
        // A typo must not go unnoticed.
        assert!(parse(r#"{"url":"https://a.test","ignore_robot":true}"#).is_err());
    }

    #[test]
    fn gentle_by_default_and_full_speed_on_request() {
        let gentle = parse(r#"{"url":"https://a.test"}"#).unwrap();
        assert_eq!(gentle.max_requests_per_minute, Some(300));
        let full = parse(r#"{"url":"https://a.test","max_requests_per_minute":null}"#).unwrap();
        assert_eq!(full.max_requests_per_minute, None);
    }

    #[test]
    fn the_language_becomes_a_header() {
        for (language, expected) in [
            ("de-DE", "de-DE,de;q=0.9,en;q=0.8"),
            ("en-US", "en-US,en;q=0.9"),
            ("en", "en"),
            ("ja", "ja,en;q=0.9"),
        ] {
            let request = ScanRequest {
                language: language.to_owned(),
                ..ScanRequest::default()
            };
            assert_eq!(request.accept_language(), expected);
        }
    }
}
