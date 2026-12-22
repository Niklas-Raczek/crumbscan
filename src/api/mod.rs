//! The REST API. `API.md` describes every address.

mod auth;
mod error;
mod stream;

pub(crate) use auth::Token;

use crate::request::ScanRequest;
use crate::scans::{Document, Entry, Scans};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, extract::Request};
use error::ApiError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// Enough for a long list of addresses. Everything else is a mistake or an attack.
const MAX_BODY: usize = 2 * 1024 * 1024;

pub(crate) fn router(scans: Arc<Scans>, token: Token) -> Router {
    Router::new()
        .route("/scans", post(start).get(list))
        .route("/scans/{id}", get(status).delete(delete))
        .route("/scans/{id}/stop", post(stop))
        .route("/scans/{id}/live", get(live))
        .route("/scans/{id}/events", get(stream::events))
        .route("/scans/{id}/report", get(report))
        .fallback(async || ApiError::not_found())
        // Applies to everything above, including unknown addresses.
        .layer(middleware::from_fn_with_state(Arc::new(token), auth::check))
        .route("/health", get(async || Json(json!({ "ok": true }))))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn(add_headers))
        .with_state(scans)
}

/// Results are confidential and change all the time, so they must never be cached.
async fn add_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let mut set = |name, value| headers.insert(name, HeaderValue::from_static(value));
    set(header::CACHE_CONTROL, "no-store");
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    response
}

async fn start(
    State(scans): State<Arc<Scans>>,
    request: Result<Json<ScanRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = request?;
    let entry = Entry::Active(scans.start(request)?);
    let body = entry.status_json()?;
    Ok((StatusCode::ACCEPTED, json_response(body)).into_response())
}

async fn list(State(scans): State<Arc<Scans>>) -> Result<Response, ApiError> {
    let mut all: Vec<Value> = Vec::new();
    for entry in scans.list() {
        all.push(serde_json::from_slice(&entry.status_json()?)?);
    }
    Ok(Json(json!({ "scans": all })).into_response())
}

async fn status(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    Ok(json_response(find(&scans, &id)?.status_json()?))
}

#[derive(Debug, Deserialize)]
struct Since {
    /// The state from the last answer
    #[serde(default)]
    since: u64,
}

async fn live(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
    query: Result<Query<Since>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(Since { since }) = query?;
    let body = match find(&scans, &id)? {
        Entry::Active(job) => job.changes_json(since)?.0,
        // Whoever was just watching gets everything once more at the end.
        Entry::Stored(status) => stored_view(&scans, &id, &status).await?,
    };
    Ok(json_response(body))
}

/// The last live view of a stored scan with its final status.
async fn stored_view(scans: &Scans, id: &str, status: &Value) -> Result<Vec<u8>, ApiError> {
    let mut view: Value = serde_json::from_slice(&scans.read(id, Document::Live).await?)?;
    if let Some(view) = view.as_object_mut() {
        view.insert("status".to_owned(), status.clone());
    }
    Ok(serde_json::to_vec(&view)?)
}

async fn report(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let body = match find(&scans, &id)? {
        Entry::Active(job) => job.report()?,
        Entry::Stored(_) => scans.read(&id, Document::Report).await?,
    };
    Ok(json_response(body))
}

async fn stop(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let exists = scans.stop(&id);
    exists
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}

async fn delete(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let exists = scans.delete(&id).await;
    exists
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}

fn find(scans: &Scans, id: &str) -> Result<Entry, ApiError> {
    scans.get(id).ok_or_else(ApiError::not_found)
}

fn json_response(body: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use clap::Parser;
    use reqwest::Method;
    use std::path::Path as FilePath;
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    struct Client {
        base: String,
        token: &'static str,
    }

    impl Client {
        async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut request = client
                .request(method, format!("{}{path}", self.base))
                .bearer_auth(self.token);
            if let Some(body) = body {
                request = request
                    .header("content-type", "application/json")
                    .body(body.to_string());
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            let text = response.text().await.unwrap();
            let json = serde_json::from_str(&text).unwrap_or(Value::String(text));
            (status, json)
        }

        async fn get(&self, path: &str) -> (u16, Value) {
            self.send(Method::GET, path, None).await
        }
    }

    async fn serve(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        format!("http://{address}")
    }

    async fn service(data: &FilePath) -> Client {
        let data = format!("--data={}", data.display());
        let args = [
            "crumbscan",
            "--token-file=x",
            "--local-hosts=127.0.0.1",
            &data,
        ];
        let scans = Scans::open(Config::parse_from(args), CancellationToken::new()).await;
        let base = serve(router(scans.unwrap(), Token::new(TOKEN).unwrap())).await;
        Client { base, token: TOKEN }
    }

    /// A website that turns away every visit. This way the scan ends without a browser.
    async fn unfriendly_website() -> String {
        serve(Router::new().fallback(async || StatusCode::FORBIDDEN)).await
    }

    async fn wait_until_done(client: &Client, id: &str) -> Value {
        for _ in 0..200 {
            let (_, status) = client.get(&format!("/scans/{id}")).await;
            if !matches!(status["state"].as_str(), Some("queued" | "running")) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the scan does not end");
    }

    #[tokio::test]
    async fn nothing_without_the_right_token() {
        let folder = tempfile::tempdir().unwrap();
        let mut client = service(folder.path()).await;
        assert_eq!(client.get("/scans").await.0, 200);
        for token in ["", "wrong", "0123456789abcdef0123456789abcdeF"] {
            client.token = token;
            for path in ["/scans", "/scans/x/report", "/nothing-here"] {
                assert_eq!(client.get(path).await.0, 401, "{path}");
            }
            let order = json!({ "url": "https://example.com" });
            let answer = client.send(Method::POST, "/scans", Some(order)).await;
            assert_eq!(answer.0, 401);
        }
        assert_eq!(client.get("/health").await.0, 200);
        assert!(Token::new("too short").is_err());
    }

    #[tokio::test]
    async fn bad_orders_are_explained() {
        let folder = tempfile::tempdir().unwrap();
        let client = service(folder.path()).await;
        let website = "https://example.com";
        for (order, code, word) in [
            (json!({}), "invalid_request", "url"),
            (
                json!({ "url": "ftp://example.com" }),
                "invalid_request",
                "http",
            ),
            (
                json!({ "url": "https://a:b@example.com" }),
                "invalid_request",
                "credentials",
            ),
            (
                json!({ "url": website, "tabs": 99 }),
                "invalid_request",
                "tabs",
            ),
            (
                json!({ "url": website, "tap": 1 }),
                "invalid_request",
                "tap",
            ),
            // The own network is off limits unless the operator allows it.
            (
                json!({ "url": "http://localhost:8080" }),
                "private_network",
                "localhost",
            ),
            (
                json!({ "url": "http://192.168.0.1" }),
                "private_network",
                "192",
            ),
        ] {
            let answer = client.send(Method::POST, "/scans", Some(order.clone()));
            let (status, body) = answer.await;
            let message = body["error"]["message"].as_str().unwrap();
            assert_eq!(
                (status, &body["error"]["code"]),
                (422, &json!(code)),
                "{order}"
            );
            assert!(message.contains(word), "{order}: {message}");
        }
        assert_eq!(client.get("/scans/../../etc").await.0, 404);
        assert_eq!(client.get("/scans/abc").await.0, 404);
    }

    #[tokio::test]
    async fn results_survive_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let client = service(folder.path()).await;
        let order = json!({ "url": unfriendly_website().await });
        let (status, scan) = client.send(Method::POST, "/scans", Some(order)).await;
        assert_eq!(status, 202);
        let id = scan["id"].as_str().unwrap();
        let done = wait_until_done(&client, id).await;
        assert_eq!(done["state"], "failed");
        let reason = json!({ "code": "http_status", "status": 403 });
        assert_eq!(
            done["error"],
            json!({ "code": "refused", "reason": reason })
        );

        // A crash in the middle of a scan: on the disk it still says "running".
        let file = folder.path().join(id).join("status.json");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("\"failed\"", "\"running\"")).unwrap();

        let client = service(folder.path()).await;
        let (_, list) = client.get("/scans").await;
        assert_eq!(list["scans"][0]["state"], "interrupted");
        let (_, live) = client.get(&format!("/scans/{id}/live")).await;
        assert_eq!(live["status"]["state"], "interrupted");
        let (_, report) = client.get(&format!("/scans/{id}/report")).await;
        assert_eq!(report["is_complete"], false);
        let (_, events) = client.get(&format!("/scans/{id}/events")).await;
        let events = events.as_str().unwrap();
        assert!(events.starts_with("event: snapshot\ndata: {"), "{events}");
        assert!(events.contains("event: end\ndata: interrupted"), "{events}");

        // Results of other versions could be misunderstood.
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("\"schema\":1", "\"schema\":0")).unwrap();
        let (_, list) = service(folder.path()).await.get("/scans").await;
        assert_eq!(list["scans"], json!([]));

        let path = format!("/scans/{id}");
        assert_eq!(client.send(Method::DELETE, &path, None).await.0, 204);
        assert_eq!(client.get(&path).await.0, 404);
        assert!(!folder.path().join(id).exists());
    }
}
