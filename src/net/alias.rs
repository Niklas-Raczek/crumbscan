//! Detects trackers disguised as a subdomain of the website.
//!
//! `metrics.example.com` looks like the website itself but can point to a third party by a
//! DNS entry (CNAME). Browser and report would only see the subdomain.

use dns_lookup::{AddrInfoHints, getaddrinfo};
use std::time::Duration;
use tokio::time::timeout;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Asks the system library for the real name behind a host.
const AI_CANONNAME: i32 = 2;

/// The name a host really points to by DNS. `None` if it is the same.
pub(crate) async fn real_name(host: &str) -> Option<String> {
    let name = host.to_owned();
    let lookup = tokio::task::spawn_blocking(move || {
        let hints = AddrInfoHints {
            flags: AI_CANONNAME,
            ..AddrInfoHints::default()
        };
        getaddrinfo(Some(&name), None, Some(hints))
            .ok()?
            .flatten()
            .find_map(|info| info.canonname)
    });
    let real = timeout(LOOKUP_TIMEOUT, lookup).await.ok()?.ok()??;
    let real = real.trim_end_matches('.').to_ascii_lowercase();
    (!real.is_empty() && real != host).then_some(real)
}
