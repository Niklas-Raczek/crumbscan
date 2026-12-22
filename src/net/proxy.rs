//! A small proxy that is the only way to the network for crawler and browser.
//!
//! It has two tasks:
//!   - It keeps websites away from the own network. For this it resolves names itself and
//!     connects to exactly the IP it has checked. So it does not help a website if its name
//!     server suddenly answers `127.0.0.1` when asked again.
//!   - It remembers every contacted host. The report is compared with that list: what the
//!     browser did not mention is noticed here.

use super::address::is_public;
use crate::text::sanitize;
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use url::{Host, Url};

const MAX_HEAD: usize = 64 * 1024;
/// We remember no more hosts than this per list.
const MAX_HOSTS: usize = 10_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
struct Log {
    /// May the website reach addresses in the own network?
    allow_private: bool,
    contacted: Mutex<BTreeSet<String>>,
    refused: Mutex<BTreeSet<String>>,
}

#[derive(Debug)]
pub(crate) struct GuardProxy {
    address: SocketAddr,
    log: Arc<Log>,
    task: JoinHandle<()>,
}

impl GuardProxy {
    pub(crate) async fn start(allow_private: bool) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("the network protection does not start")?;
        let address = listener.local_addr()?;
        let log = Arc::new(Log {
            allow_private,
            ..Log::default()
        });

        let shared = Arc::clone(&log);
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let log = Arc::clone(&shared);
                // Aborted connections are normal and no failure of the scan.
                tokio::spawn(async move { serve(client, &log).await.ok() });
            }
        });
        Ok(Self { address, log, task })
    }

    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Targets in the own network that the website tried to reach.
    pub(crate) fn refused(&self) -> BTreeSet<String> {
        lock(&self.log.refused).clone()
    }

    /// All hosts since the last call.
    pub(crate) fn take_contacted(&self) -> BTreeSet<String> {
        std::mem::take(&mut *lock(&self.log.contacted))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn remember(hosts: &Mutex<BTreeSet<String>>, host: &str) {
    let mut hosts = lock(hosts);
    if hosts.len() < MAX_HOSTS {
        hosts.insert(sanitize(host));
    }
}

impl Drop for GuardProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Head {
    method: String,
    target: String,
    /// All lines after the first one
    headers: Vec<String>,
}

async fn serve(mut client: TcpStream, log: &Log) -> Result<()> {
    let head = timeout(CONNECT_TIMEOUT, read_head(&mut client)).await??;
    if head.method == "CONNECT" {
        tunnel(client, &head, log).await
    } else {
        forward(client, &head, log).await
    }
}

/// HTTPS and WebSockets: the content is encrypted, we only check the target.
async fn tunnel(mut client: TcpStream, head: &Head, log: &Log) -> Result<()> {
    let url = Url::parse(&format!("https://{}", head.target))?;
    let Some(mut server) = connect(&url, log).await else {
        return refuse(client).await;
    };
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// Plain HTTP. Which methods are allowed is up to the guard in the browser.
/// On failure we close without an answer: ours would look like one of the website.
async fn forward(mut client: TcpStream, head: &Head, log: &Log) -> Result<()> {
    let url = Url::parse(&head.target)?;
    if url.scheme() != "http" {
        return Ok(());
    }
    let Some(mut server) = connect(&url, log).await else {
        return Ok(());
    };

    let path = url.query().map_or_else(
        || url.path().to_owned(),
        |query| format!("{}?{query}", url.path()),
    );
    let mut request = format!("{} {path} HTTP/1.1\r\n", head.method);
    for header in &head.headers {
        let name = header.split(':').next().unwrap_or_default();
        if !["connection", "proxy-connection", "keep-alive", "upgrade"]
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
        {
            request.push_str(header);
            request.push_str("\r\n");
        }
    }
    // One connection per request, so every new request is checked again.
    request.push_str("Connection: close\r\n\r\n");
    server.write_all(request.as_bytes()).await?;
    copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

async fn refuse(mut client: TcpStream) -> Result<()> {
    client
        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await?;
    client.shutdown().await?;
    Ok(())
}

/// Connects to the first allowed IP of the target.
async fn connect(url: &Url, log: &Log) -> Option<TcpStream> {
    let port = url.port_or_known_default()?;
    let candidates: Vec<SocketAddr> = match url.host()? {
        Host::Domain(name) => timeout(CONNECT_TIMEOUT, lookup_host((name, port)))
            .await
            .ok()?
            .ok()?
            .collect(),
        Host::Ipv4(ip) => vec![(ip, port).into()],
        Host::Ipv6(ip) => vec![(ip, port).into()],
    };
    let host = url.host_str()?;
    remember(&log.contacted, host);

    let (allowed, private): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|address| log.allow_private || is_public(address.ip()));
    if allowed.is_empty() && !private.is_empty() {
        remember(&log.refused, host);
    }
    for address in allowed {
        if let Ok(Ok(stream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            return Some(stream);
        }
    }
    None
}

async fn read_head(client: &mut TcpStream) -> Result<Head> {
    let mut bytes = Vec::with_capacity(1024);
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() >= MAX_HEAD {
            bail!("the head of the request is too large");
        }
        bytes.push(client.read_u8().await?);
    }
    let text = String::from_utf8(bytes)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target)) = (first.next(), first.next()) else {
        bail!("invalid request");
    };
    Ok(Head {
        method: method.to_owned(),
        target: target.to_owned(),
        headers: lines
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(proxy: &GuardProxy, request: &str) -> String {
        let mut stream = TcpStream::connect(proxy.address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.shutdown().await.unwrap();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[tokio::test]
    async fn private_targets_are_refused() {
        // A real service in the "own network" that must never see a connection.
        let secret = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = secret.local_addr().unwrap().port();
        let proxy = GuardProxy::start(false).await.unwrap();

        for target in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]"] {
            let request = format!("CONNECT {target}:{port} HTTP/1.1\r\n\r\n");
            let answer = ask(&proxy, &request).await;
            assert!(answer.starts_with("HTTP/1.1 403"), "{request} -> {answer}");
        }
        // This number is 127.0.0.1 as well.
        for target in ["127.0.0.1", "2130706433"] {
            let request = format!("GET http://{target}:{port}/ HTTP/1.1\r\n\r\n");
            assert_eq!(ask(&proxy, &request).await, "", "{request}");
        }
        let visit = timeout(Duration::from_millis(100), secret.accept()).await;
        assert!(visit.is_err(), "the internal service was reached");
        assert!(proxy.refused().contains("localhost"));
    }

    #[tokio::test]
    async fn every_host_is_logged_and_bodies_pass() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut head = read_head(&mut stream).await.unwrap();
            let mut body = [0; 4];
            stream.read_exact(&mut body).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\n\r\nda")
                .await
                .unwrap();
            (std::mem::take(&mut head.target), body)
        });

        let proxy = GuardProxy::start(true).await.unwrap();
        let request =
            format!("POST http://localhost:{port}/x?y=1 HTTP/1.1\r\nContent-Length: 4\r\n\r\nbody");
        assert!(ask(&proxy, &request).await.ends_with("da"));
        assert_eq!(received.await.unwrap(), ("/x?y=1".to_owned(), *b"body"));
        assert_eq!(
            proxy.take_contacted(),
            BTreeSet::from(["localhost".to_owned()])
        );
        assert!(proxy.take_contacted().is_empty());
    }
}
