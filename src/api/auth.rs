//! There is no answer without the right access token.

use super::error::ApiError;
use anyhow::{Context, Result, ensure};
use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use subtle::ConstantTimeEq;

const MIN_LENGTH: usize = 32;

pub(crate) struct Token(String);

/// The token must not appear in any output.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

impl Token {
    pub(crate) fn new(text: &str) -> Result<Self> {
        let text = text.trim();
        ensure!(
            text.len() >= MIN_LENGTH,
            "the access token needs at least {MIN_LENGTH} characters"
        );
        Ok(Self(text.to_owned()))
    }

    pub(crate) async fn load(path: &Path) -> Result<Self> {
        let text = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("no access token in {}", path.display()))?;
        Self::new(&text)
    }

    /// Always takes the same time, so the response time does not reveal how much is right.
    fn matches(&self, given: &str) -> bool {
        self.0.as_bytes().ct_eq(given.as_bytes()).into()
    }
}

pub(super) async fn check(
    State(token): State<Arc<Token>>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if given.is_some_and(|given| token.matches(given.trim())) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::unauthorized())
    }
}
