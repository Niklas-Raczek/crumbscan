//! Everything the scan has to say, as codes with numbers. Turning them into sentences, in
//! whatever language, is up to the application that uses the API.

use crate::pass::Pass;
use crate::refusal::Reason;
use crate::text::sanitize;
use serde::Serialize;
use url::Url;

/// A step in the course of a scan.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(crate) enum Event {
    CrawlFinished {
        new_pages: usize,
    },
    PassStarted {
        #[serde(flatten)]
        pass: Pass,
        pages: usize,
    },
    PassFinished {
        #[serde(flatten)]
        pass: Pass,
        banner: Option<Banner>,
        error: Option<String>,
    },
    /// The website reported a limit, or does not let anything through
    SlowedDown {
        reason: Reason,
        pause_seconds: u64,
        allowed_per_minute: Option<u32>,
    },
    /// Several refusals in a row. After the pause it turns out whether it is a ban.
    BanSuspected {
        reason: Reason,
        pause_seconds: u64,
    },
    /// The website accepts requests again
    Resumed,
    /// This address never works, no matter how slow the scan is
    AddressGivenUp {
        address: String,
        reason: Reason,
    },
    /// The website accepts nothing anymore, the rest stays unchecked
    GaveUp {
        reason: Reason,
    },
}

/// What happened with the cookie banner. No `name`: no rule knows this banner, it was
/// recognised by its text only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Banner {
    NotFound,
    Clicked {
        name: Option<String>,
    },
    /// The banner is there but could not be operated
    Failed {
        name: Option<String>,
    },
}

/// Why a page could not be checked, or not completely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(crate) enum Problem {
    HttpStatus {
        status: u16,
    },
    /// The page says "not found" although its status is 200
    Soft404,
    LoadFailed {
        detail: String,
    },
    /// Not finished after this time. What happened until then is in the report.
    Timeout {
        seconds: u64,
    },
    Unresponsive,
    /// The website turned away the page or one of its own files
    Refused {
        address: String,
        reason: Reason,
    },
    NotChecked {
        cause: Cause,
    },
    /// Requests of the browser that could not be assigned to a page
    UnassignedRequests {
        count: usize,
    },
    BrowserError {
        detail: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    WebsiteBlocked,
    BannerUnusable,
    PassFailed,
}

/// Why a scan ended without a result.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(crate) enum Failure {
    Unreachable {
        detail: String,
    },
    HttpStatus {
        status: u16,
    },
    Refused {
        reason: Reason,
    },
    /// For safety, only the given website is scanned and never the one it redirects to.
    RedirectsElsewhere {
        target: Url,
    },
    TooManyRedirects,
    /// The address points into the own network, which the operator has not allowed
    PrivateNetwork {
        host: String,
    },
    Internal {
        detail: String,
    },
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal {
            detail: sanitize(&format!("{error:#}")),
        }
    }
}
