//! Notices when a website turns the scan away. Such pages are not broken but unchecked: the
//! scan slows down, tries again later and reports what is left.

use crate::text::sanitize;
use serde::Serialize;
use std::time::{Duration, SystemTime};

/// How known protection services give themselves away: (header, start of its value, name)
const BOT_PROTECTION: &[(&str, &str, &str)] = &[
    ("x-kpsdk-ct", "", "Kasada"),
    ("cf-mitigated", "", "Cloudflare"),
    ("x-datadome", "", "DataDome"),
    ("x-amzn-waf-action", "", "AWS WAF"),
    ("server", "AkamaiGHost", "Akamai"),
];
/// Some websites announce their limit here.
const LIMIT_HEADERS: &[&str] = &[
    "ratelimit-policy",
    "ratelimit",
    "ratelimit-limit",
    "x-ratelimit-limit",
    "x-rate-limit-limit",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Too many requests, it will work again later
    Limit,
    /// Turned away without an explanation
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(crate) enum Reason {
    HttpStatus { status: u16 },
    BotProtection { status: u16, name: &'static str },
    NoAnswer { detail: String },
}

#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub(crate) kind: Kind,
    pub(crate) reason: Reason,
    /// How long the server wants us to wait
    pub(crate) retry_after: Option<Duration>,
}

impl Refusal {
    /// Checks an answer. `header` returns the value for a lowercase name.
    pub(crate) fn find(status: u16, header: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let kind = match status {
            // 503 is what nginx sends by default when there are too many requests.
            429 | 503 => Kind::Limit,
            // Some services check the browser first and answer with 202 meanwhile.
            202 | 400 | 401 | 403 | 405 => Kind::Refused,
            _ => return None,
        };
        let is_clear = matches!(status, 403 | 429 | 503);
        let protection = BOT_PROTECTION.iter().find(|(name, start, _)| {
            // Some servers use this name for ordinary errors as well.
            (*name != "server" || is_clear)
                && header(name).is_some_and(|value| value.starts_with(start))
        });
        let reason = match protection {
            Some((_, _, name)) => Reason::BotProtection { status, name },
            None if is_clear => Reason::HttpStatus { status },
            None => return None,
        };
        Some(Self {
            kind,
            reason,
            retry_after: header("retry-after").and_then(|value| parse_retry_after(&value)),
        })
    }

    /// Some bans simply do not answer anymore.
    pub(crate) fn no_answer(error: &str) -> Self {
        Self {
            kind: Kind::Refused,
            reason: Reason::NoAnswer {
                detail: sanitize(error),
            },
            retry_after: None,
        }
    }
}

/// Either seconds or a date.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    value.parse().map(Duration::from_secs).ok().or_else(|| {
        let date = httpdate::parse_http_date(value).ok()?;
        date.duration_since(SystemTime::now()).ok()
    })
}

/// What does the website itself say about its limit?
pub(crate) fn announced_limit(header: impl Fn(&str) -> Option<String>) -> Option<String> {
    LIMIT_HEADERS
        .iter()
        .find_map(|name| Some(format!("{name}: {}", sanitize(&header(name)?))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(status: u16, name: &str, value: &str) -> Option<Refusal> {
        Refusal::find(status, |asked| (asked == name).then(|| value.to_owned()))
    }

    #[test]
    fn refusals_are_not_broken_links() {
        let reason = |status, name, value| check(status, name, value).map(|found| found.reason);
        let protection = |status, name| Some(Reason::BotProtection { status, name });
        assert_eq!(reason(400, "x-kpsdk-ct", "abc"), protection(400, "Kasada"));
        assert_eq!(
            reason(403, "server", "AkamaiGHost"),
            protection(403, "Akamai")
        );
        assert_eq!(reason(200, "x-kpsdk-ct", "abc"), None);
        assert_eq!(reason(400, "server", "AkamaiGHost"), None);
        assert_eq!(reason(404, "server", "nginx"), None);
    }

    #[test]
    fn retry_after_may_be_seconds_or_a_date() {
        let wait = |value: &str| check(429, "retry-after", value).unwrap().retry_after;
        assert_eq!(wait("90"), Some(Duration::from_secs(90)));
        let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(100));
        assert!((98..=100).contains(&wait(&date).unwrap().as_secs()));
        assert_eq!(wait("soon"), None);
        assert_eq!(check(429, "", "").unwrap().kind, Kind::Limit);
    }
}
