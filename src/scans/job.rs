//! A single scan, from its acceptance to its end.

use crate::codes::Failure;
use crate::live::{Live, Progress};
use crate::report::{Changes, SCHEMA};
use crate::request::ScanRequest;
use crate::text::epoch_millis;
use serde::Serialize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// Waits until another scan is finished
    Queued,
    Running,
    Finished,
    /// Stopped by the user
    Stopped,
    Failed,
    /// The service ended while the scan was running
    Interrupted,
}

#[derive(Debug)]
pub(crate) struct Job {
    pub(super) id: String,
    pub(super) request: ScanRequest,
    pub(super) live: Arc<Live>,
    pub(super) cancel: CancellationToken,
    created_at: u64,
    course: Mutex<Course>,
}

/// What changes in the life of a scan.
#[derive(Debug, Clone, Serialize)]
struct Course {
    state: State,
    started_at: Option<u64>,
    finished_at: Option<u64>,
    /// The reason if the scan has failed
    error: Option<Failure>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Status<'a> {
    id: &'a str,
    /// Version of the format of everything that belongs to this scan
    schema: u32,
    #[serde(flatten)]
    course: Course,
    created_at: u64,
    request: &'a ScanRequest,
    #[serde(flatten)]
    progress: Progress<'a>,
}

/// What a viewer gets to see.
#[derive(Debug, Serialize)]
struct View<'a> {
    status: Status<'a>,
    #[serde(flatten)]
    changes: Changes<'a>,
}

impl Job {
    pub(super) fn new(
        id: String,
        request: ScanRequest,
        live: Live,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            id,
            request,
            live: Arc::new(live),
            cancel,
            created_at: epoch_millis(),
            course: Mutex::new(Course {
                state: State::Queued,
                started_at: None,
                finished_at: None,
                error: None,
            }),
        }
    }

    fn course(&self) -> MutexGuard<'_, Course> {
        self.course.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn begin(&self) {
        self.live.start();
        let mut course = self.course();
        course.state = State::Running;
        course.started_at = Some(epoch_millis());
    }

    pub(super) fn end(&self, state: State, error: Option<Failure>) {
        if state == State::Finished {
            self.live.close_plan();
        }
        self.live.finish();
        let mut course = self.course();
        course.state = state;
        course.finished_at = Some(epoch_millis());
        course.error = error;
    }

    pub(super) fn created_at(&self) -> u64 {
        self.created_at
    }

    fn status<'a>(&'a self, progress: Progress<'a>) -> Status<'a> {
        Status {
            id: &self.id,
            schema: SCHEMA,
            course: self.course().clone(),
            created_at: self.created_at,
            request: &self.request,
            progress,
        }
    }

    pub(crate) fn status_json(&self) -> serde_json::Result<Vec<u8>> {
        self.live.read(u64::MAX, |progress, _| {
            serde_json::to_vec(&self.status(progress))
        })
    }

    /// The status and everything that is new since the state `since`, plus the new state.
    pub(crate) fn changes_json(&self, since: u64) -> serde_json::Result<(Vec<u8>, u64)> {
        self.live.read(since, |progress, changes| {
            let revision = changes.revision;
            let status = self.status(progress);
            Ok((serde_json::to_vec(&View { status, changes })?, revision))
        })
    }

    /// The report as JSON.
    pub(crate) fn report(&self) -> serde_json::Result<Vec<u8>> {
        let is_finished = self.course().state == State::Finished;
        self.live.report(is_finished)
    }
}
