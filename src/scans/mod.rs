//! Manages all scans: waiting, running and stored ones.

mod job;
mod store;

pub(crate) use job::{Job, State};
pub(crate) use store::Document;

use crate::codes::Failure;
use crate::config::Config;
use crate::live::Live;
use crate::pace::Pace;
use crate::request::ScanRequest;
use crate::scanner::{self, Permissions};
use crate::scope::Scope;
use anyhow::Result;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use store::Store;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use tokio::time::{MissedTickBehavior, interval, sleep};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// This many scans may wait or run at the same time.
const MAX_OPEN: usize = 100;
const SAVE_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) enum Entry {
    /// Waits or runs
    Active(Arc<Job>),
    /// Lies on the disk, this is only its status
    Stored(Arc<Value>),
}

/// Why an order was not accepted.
#[derive(Debug)]
pub(crate) enum Rejection {
    /// Something is wrong with the order
    Invalid(String),
    /// The host is in the own network, which the operator has not allowed
    PrivateNetwork(String),
    /// Too many are waiting already
    Full,
    Internal(anyhow::Error),
}

#[derive(Debug)]
pub(crate) struct Scans {
    config: Config,
    store: Store,
    entries: Mutex<BTreeMap<String, Entry>>,
    slots: Semaphore,
    tasks: TaskTracker,
    shutdown: CancellationToken,
}

impl Scans {
    pub(crate) async fn open(config: Config, shutdown: CancellationToken) -> Result<Arc<Self>> {
        let (store, stored) = Store::open(config.data.clone()).await?;
        let entries = stored
            .into_iter()
            .map(|(id, status)| (id, Entry::Stored(Arc::new(status))))
            .collect();
        Ok(Arc::new(Self {
            slots: Semaphore::new(config.max_scans.max(1).into()),
            config,
            store,
            entries: Mutex::new(entries),
            tasks: TaskTracker::new(),
            shutdown,
        }))
    }

    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self, id: &str) -> Option<Entry> {
        self.entries().get(id).cloned()
    }

    /// All scans, the latest first.
    pub(crate) fn list(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self.entries().values().cloned().collect();
        entries.sort_by_key(|entry| Reverse(entry.created_at()));
        entries
    }

    /// Accepts an order. It begins as soon as there is a free slot.
    pub(crate) fn start(self: &Arc<Self>, request: ScanRequest) -> Result<Arc<Job>, Rejection> {
        let invalid = |error: anyhow::Error| Rejection::Invalid(format!("{error:#}"));
        request.validate().map_err(invalid)?;
        let scope = Scope::new(&request.url, &request.aliases).map_err(invalid)?;
        let host = scope.base().host_str().unwrap_or_default();
        let private_network = self.config.is_local_host_allowed(host);
        if scope.is_local() && !private_network {
            return Err(Rejection::PrivateNetwork(host.to_owned()));
        }
        let permissions = Permissions {
            private_network,
            no_sandbox: self.config.no_sandbox,
        };
        let id = random_id().map_err(Rejection::Internal)?;
        let pace = Pace::new(
            Duration::from_secs(request.patience_seconds),
            request.max_requests_per_minute,
        );
        let live = Live::new(scope, pace);
        let job = Arc::new(Job::new(id, request, live, self.shutdown.child_token()));
        {
            let mut entries = self.entries();
            let open = entries
                .values()
                .filter(|entry| matches!(entry, Entry::Active(_)));
            if open.count() >= MAX_OPEN {
                return Err(Rejection::Full);
            }
            entries.insert(job.id.clone(), Entry::Active(Arc::clone(&job)));
        }
        let this = Arc::clone(self);
        self.tasks
            .spawn(Self::run(this, Arc::clone(&job), permissions));
        Ok(job)
    }

    async fn run(self: Arc<Self>, job: Arc<Job>, permissions: Permissions) {
        self.save(&job).await;
        let slot = job.cancel.run_until_cancelled(self.slots.acquire()).await;
        let mut failure = None;
        if slot.is_some() {
            job.begin();
            failure = self.execute(&job, permissions).await;
        }
        let state = match &failure {
            _ if self.shutdown.is_cancelled() => State::Interrupted,
            _ if job.cancel.is_cancelled() => State::Stopped,
            Some(_) => State::Failed,
            None => State::Finished,
        };
        job.end(state, failure);
        drop(slot);
        // If the disk is full, the result stays available in memory until it works.
        while !self.save(&job).await {
            let pause = sleep(SAVE_EVERY);
            if self.shutdown.run_until_cancelled(pause).await.is_none() {
                return;
            }
        }
        self.archive(&job).await;
    }

    /// Runs the scan and saves it now and then. Returns the reason if it fails.
    async fn execute(&self, job: &Job, permissions: Permissions) -> Option<Failure> {
        // A thread of its own: this way even a bug in the program only ends this one scan.
        let (request, live) = (job.request.clone(), Arc::clone(&job.live));
        let (cancel, runtime) = (job.cancel.clone(), Handle::current());
        let mut engine = tokio::task::spawn_blocking(move || {
            runtime.block_on(scanner::run(request, permissions, live, cancel))
        });
        let mut pulse = interval(SAVE_EVERY);
        pulse.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                result = &mut engine => {
                    let result = result.unwrap_or_else(|error| {
                        Err(anyhow::Error::from(error).into())
                    });
                    return result.err();
                }
                _ = pulse.tick() => {
                    self.save(job).await;
                }
            }
        }
    }

    async fn save(&self, job: &Job) -> bool {
        let result = self.store.save(job).await;
        if let Err(error) = &result {
            eprintln!("Scan {} cannot be saved: {error:#}", job.id);
        }
        result.is_ok()
    }

    /// From now on, the API reads from the disk.
    async fn archive(&self, job: &Arc<Job>) {
        let status = job
            .status_json()
            .and_then(|json| serde_json::from_slice(&json));
        let status = match status {
            Ok(status) => Entry::Stored(Arc::new(status)),
            Err(error) => {
                eprintln!("Scan {} has no status: {error}", job.id);
                return;
            }
        };
        let was_deleted = {
            let mut entries = self.entries();
            let entry = entries.get_mut(&job.id);
            entry.map(|entry| *entry = status).is_none()
        };
        if was_deleted {
            self.delete_files(&job.id).await;
        }
    }

    /// Stops a scan. What it has found until then is kept.
    pub(crate) fn stop(&self, id: &str) -> bool {
        let entry = self.get(id);
        if let Some(Entry::Active(job)) = &entry {
            job.cancel.cancel();
        }
        entry.is_some()
    }

    /// Stops a scan and deletes everything that belongs to it.
    pub(crate) async fn delete(&self, id: &str) -> bool {
        let entry = self.entries().remove(id);
        match &entry {
            // The scan deletes its files itself as soon as it has ended.
            Some(Entry::Active(job)) => job.cancel.cancel(),
            Some(Entry::Stored(_)) => self.delete_files(id).await,
            None => {}
        }
        entry.is_some()
    }

    async fn delete_files(&self, id: &str) {
        if let Err(error) = self.store.delete(id).await {
            eprintln!("Scan {id} cannot be deleted: {error:#}");
        }
    }

    /// Reads a document of a stored scan. `id` must come from [`Self::get`].
    pub(crate) async fn read(&self, id: &str, document: Document) -> Result<Vec<u8>> {
        self.store.read(id, document).await
    }

    pub(crate) fn shutdown(&self) -> &CancellationToken {
        &self.shutdown
    }

    /// Waits until all browsers are closed and all results are saved.
    pub(crate) async fn close(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }
}

impl Entry {
    fn created_at(&self) -> u64 {
        match self {
            Self::Active(job) => job.created_at(),
            Self::Stored(status) => status
                .get("created_at")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        }
    }

    pub(crate) fn status_json(&self) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Active(job) => job.status_json(),
            Self::Stored(status) => serde_json::to_vec(status.as_ref()),
        }
    }
}

/// Impossible to guess, so that nobody can try out the results of others.
fn random_id() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}
