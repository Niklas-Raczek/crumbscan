//! Stores results on the disk, one folder per scan. Running scans are saved regularly, so
//! that almost nothing is missing even after a crash.

use super::job::Job;
use crate::report::SCHEMA;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::fs;

const STATUS: &str = "status.json";

/// What there is to read about a scan.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Document {
    Live,
    Report,
}

impl Document {
    fn file_name(self) -> &'static str {
        match self {
            Self::Live => "live.json",
            Self::Report => "report.json",
        }
    }
}

#[derive(Debug)]
pub(super) struct Store(PathBuf);

impl Store {
    /// Opens the folder and returns the status of all stored scans.
    pub(super) async fn open(path: PathBuf) -> Result<(Self, BTreeMap<String, Value>)> {
        let context = || format!("The folder {} cannot be used", path.display());
        fs::create_dir_all(&path).await.with_context(context)?;
        // Without this, every scan would be lost at the next restart, and nobody would notice.
        let probe = path.join(".write-test");
        fs::write(&probe, b"")
            .await
            .with_context(|| format!("The service may not write to {}", path.display()))?;
        fs::remove_file(&probe).await.with_context(context)?;
        let mut scans = BTreeMap::new();
        let mut entries = fs::read_dir(&path).await.with_context(context)?;
        while let Some(entry) = entries.next_entry().await.with_context(context)? {
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|name| is_id(name)) else {
                continue;
            };
            match load_status(&entry.path()).await {
                Ok(status) => {
                    scans.insert(id.to_owned(), status);
                }
                Err(error) => eprintln!("Scan {id} is skipped: {error:#}"),
            }
        }
        Ok((Self(path), scans))
    }

    pub(super) async fn save(&self, job: &Job) -> Result<()> {
        let folder = self.0.join(&job.id);
        fs::create_dir_all(&folder).await?;
        let report = job.report()?;
        let (live, _) = job.changes_json(0)?;
        write(&folder, Document::Report.file_name(), &report).await?;
        write(&folder, Document::Live.file_name(), &live).await?;
        write(&folder, STATUS, &job.status_json()?).await
    }

    pub(super) async fn read(&self, id: &str, document: Document) -> Result<Vec<u8>> {
        let path = self.0.join(id).join(document.file_name());
        Ok(fs::read(path).await?)
    }

    pub(super) async fn delete(&self, id: &str) -> Result<()> {
        match fs::remove_dir_all(self.0.join(id)).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }
}

/// This is what the names of our folders look like. We do not touch anything else.
fn is_id(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Writes a draft first and then swaps it. This way the file is never half finished.
async fn write(folder: &Path, name: &str, content: &[u8]) -> Result<()> {
    let draft = folder.join(format!("{name}.draft"));
    fs::write(&draft, content).await?;
    Ok(fs::rename(draft, folder.join(name)).await?)
}

async fn load_status(folder: &Path) -> Result<Value> {
    let mut status: Value = serde_json::from_slice(&fs::read(folder.join(STATUS)).await?)?;
    let schema = status.get("schema").and_then(Value::as_u64);
    ensure!(
        schema == Some(SCHEMA.into()),
        "its format belongs to another version of crumbscan"
    );
    let is_open = matches!(
        status.get("state").and_then(Value::as_str),
        Some("queued" | "running")
    );
    if is_open && let Some(status) = status.as_object_mut() {
        // The service ended in the middle of the scan, without the time to say goodbye.
        status.insert("state".into(), json!("interrupted"));
        status.insert("current".into(), json!([]));
        write(folder, STATUS, &serde_json::to_vec(status)?).await?;
    }
    Ok(status)
}
