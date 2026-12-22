//! Small helpers for text that comes from foreign websites.

use regex::Regex;
use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

/// For built-in patterns only. Every one of them is used by at least one test, so an
/// invalid pattern never leaves development.
#[expect(
    clippy::expect_used,
    reason = "the patterns are part of the source code"
)]
pub(crate) fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern is valid")
}

/// The entries of a file in `data/`: one per line, `#` starts a comment.
pub(crate) fn entries(file: &'static str) -> impl Iterator<Item = &'static str> {
    file.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
}

/// Now, in milliseconds since 1970, the way `new Date()` in JavaScript expects it.
pub(crate) fn epoch_millis() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(now.as_millis()).unwrap_or(u64::MAX)
}

/// Cuts a text down to `max` characters.
pub(crate) fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        text.chars()
            .take(max.saturating_sub(1))
            .chain(['…'])
            .collect()
    }
}

/// Makes foreign text harmless: one line, no control characters, limited length.
///
/// Without this, a website could use a cookie name to send commands to a terminal or to
/// forge lines in a log.
pub(crate) fn sanitize(text: &str) -> String {
    sanitize_to(text, 300)
}

fn sanitize_to(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .take(max + 1)
        .map(|c| if is_unsafe(c) { '\u{FFFD}' } else { c })
        .collect();
    shorten(&clean, max)
}

fn is_unsafe(c: char) -> bool {
    c.is_control()
        // Invisible characters that reverse or hide text
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// Replaces random parts of a cookie or storage name with `…`, such as session IDs, hashes
/// and nonces. Otherwise the same cookie would appear once per visit, each time with a new
/// name, and the random part often is a secret itself.
///
/// A random part is a run of letters, digits, `_` and `-` with at least 16 characters, from
/// the first to the last of its pieces that contain a digit. The words around it stay:
/// `wp_woocommerce_session_8f3a…` becomes `wp_woocommerce_session_…`.
pub(crate) fn mask_random(name: &str) -> String {
    const MIN: usize = 16;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find(is_word) {
        let (before, run) = rest.split_at(start);
        let end = run.find(|c: char| !is_word(c)).unwrap_or(run.len());
        let (run, after) = run.split_at(end);
        out.push_str(before);
        out.push_str(&mask_run(run, MIN));
        rest = after;
    }
    out.push_str(rest);
    out
}

fn mask_run(run: &str, min: usize) -> String {
    let mut pieces = Vec::new();
    let mut start = 0;
    for (index, c) in run.char_indices() {
        if c == '_' || c == '-' {
            pieces.push(start..index);
            start = index + c.len_utf8();
        }
    }
    pieces.push(start..run.len());

    let has_digit = |range: &std::ops::Range<usize>| {
        run.get(range.clone())
            .is_some_and(|piece| piece.contains(|c: char| c.is_ascii_digit()))
    };
    let first = pieces.iter().find(|range| has_digit(range));
    let last = pieces.iter().rev().find(|range| has_digit(range));
    match (first, last) {
        (Some(first), Some(last)) if last.end - first.start >= min => {
            let (Some(head), Some(tail)) = (run.get(..first.start), run.get(last.end..)) else {
                return run.to_owned();
            };
            format!("{head}…{tail}")
        }
        _ => run.to_owned(),
    }
}

/// Replaces the parameter values of an address with `…` and keeps their names.
/// Values often are keys or identifiers, which have no place in a report.
pub(crate) fn redact_query(url: &str) -> String {
    const MAX: usize = 500;
    let Ok(mut parsed) = Url::parse(url) else {
        return sanitize_to(url, MAX);
    };
    let names: Vec<String> = parsed
        .query_pairs()
        .map(|(name, _)| name.into_owned())
        .collect();
    parsed.set_query(None);
    parsed.set_fragment(None);

    let mut out = parsed.to_string();
    for (index, name) in names.iter().enumerate() {
        let separator = if index == 0 { '?' } else { '&' };
        // Writing to a string cannot fail.
        let _ = write!(out, "{separator}{name}=…");
    }
    sanitize_to(&out, MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_replaced() {
        assert_eq!(sanitize("a\x1b[2Jb\nc"), "a\u{FFFD}[2Jb\u{FFFD}c");
        assert_eq!(sanitize("x\u{202E}y"), "x\u{FFFD}y");
        assert_eq!(sanitize("größe_1"), "größe_1");
    }

    #[test]
    fn long_text_is_cut() {
        assert_eq!(sanitize(&"x".repeat(10_000)).chars().count(), 300);
        assert_eq!(shorten("abcdef", 4), "abc…");
    }

    #[test]
    fn query_values_are_hidden() {
        assert_eq!(
            redact_query("https://a.test/x.js?apiKey=secret&v=2#part"),
            "https://a.test/x.js?apiKey=…&v=…"
        );
        assert_eq!(redact_query("https://a.test/x.js"), "https://a.test/x.js");
    }

    #[test]
    fn random_parts_of_names_are_hidden() {
        for (name, expected) in [
            (
                ".AspNetCore.Correlation._1r4wuryCJ1vKMR4sLUZgmDaqL2uBL_Af8glWsgBgRo",
                ".AspNetCore.Correlation._…",
            ),
            (
                ".AspNetCore.OpenIdConnect.Nonce.CfDJ8GV3ZB5B8JtMiW3tPDFpZ_Ho8AeTBX1p",
                ".AspNetCore.OpenIdConnect.Nonce.…",
            ),
            (
                "wp_woocommerce_session_0a1b2c3d4e5f60718293a4b5c6d7e8f9",
                "wp_woocommerce_session_…",
            ),
            (
                "mp_0a1b2c3d4e5f60718293a4b5c6d7e8f9_mixpanel",
                "mp_…_mixpanel",
            ),
            (
                "AMCV_EA76ADE95776D2EC7F000101%40AdobeOrg",
                "AMCV_…%40AdobeOrg",
            ),
            ("f47ac10b-58cc-4372-a567-0e02b2c3d479", "…"),
            // Short, without digits or stable: unchanged
            ("_ga_ABC123XYZ", "_ga_ABC123XYZ"),
            ("_hjSessionUser_3456789", "_hjSessionUser_3456789"),
            ("_pk_id.1.1fff", "_pk_id.1.1fff"),
            (
                "MicrosoftApplicationsTelemetryDeviceId",
                "MicrosoftApplicationsTelemetryDeviceId",
            ),
            ("größe_1", "größe_1"),
            ("", ""),
        ] {
            assert_eq!(mask_random(name), expected, "{name}");
        }
    }

    #[test]
    fn comments_are_no_entries() {
        let found: Vec<_> = entries("# title\na\n\n b # why\n").collect();
        assert_eq!(found, ["a", "b"]);
    }
}
