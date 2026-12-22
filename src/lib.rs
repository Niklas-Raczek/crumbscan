//! Crumbscan collects the cookies, browser storage and connections of a website.
//!
//! The service accepts orders through a REST API ([`api`]), manages them ([`scans`]) and
//! carries them out ([`scanner`]):
//!   1. `crawl` finds all pages, fast and without a browser.
//!   2. `browser` loads the pages in Chromium and records what happens.
//!   3. Links that only JavaScript creates go back to step 1.
//!
//! Every finding goes to [`live`] at once, where the API picks it up. [`pace`] decides how
//! fast the scan goes on.
//!
//! The scanner only collects facts. It neither judges them nor puts them into sentences:
//! there are only codes ([`codes`]), numbers and names.
//!
//! Scanned websites are not trusted. `SECURITY.md` explains what that means.

mod api;
mod browser;
mod codes;
mod config;
mod crawl;
mod extract;
mod live;
mod net;
mod pace;
mod pass;
mod picker;
mod refusal;
mod report;
mod request;
mod scanner;
mod scans;
mod scope;
mod text;

pub use config::Config;

use anyhow::{Context, Result};
use api::Token;
use scans::Scans;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Starts the service. It runs until `shutdown` is triggered and then ends all scans
/// properly.
pub async fn serve(config: Config, shutdown: CancellationToken) -> Result<()> {
    let token = Token::load(&config.token_file).await?;
    let listen = config.listen;
    let scans = Scans::open(config, shutdown.clone()).await?;
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("The address {listen} cannot be opened"))?;
    eprintln!("Crumbscan listens on http://{listen}");
    axum::serve(listener, api::router(scans.clone(), token))
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await?;
    scans.close().await;
    Ok(())
}
