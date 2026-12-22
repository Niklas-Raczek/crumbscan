//! Watching live with server-sent events: the whole state first, then only what is new.

use super::error::ApiError;
use super::{find, stored_view};
use crate::scans::{Entry, Scans};
use axum::extract::{Path, State};
use axum::http::HeaderName;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Interval, MissedTickBehavior, interval};

const EVERY: Duration = Duration::from_secs(1);

struct Viewer {
    scans: Arc<Scans>,
    id: String,
    pulse: Interval,
    /// The last state the viewer knows
    revision: Option<u64>,
    end: Option<Event>,
}

pub(super) async fn events(
    State(scans): State<Arc<Scans>>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    find(&scans, &id)?;
    let shutdown = scans.shutdown().clone().cancelled_owned();
    let events = watch(scans, id).take_until(shutdown);
    // Otherwise an nginx in front of it collects the events instead of passing them on.
    let unbuffered = [(HeaderName::from_static("x-accel-buffering"), "no")];
    Ok((unbuffered, Sse::new(events)).into_response())
}

fn watch(scans: Arc<Scans>, id: String) -> impl Stream<Item = Result<Event, axum::Error>> {
    let mut pulse = interval(EVERY);
    pulse.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let viewer = Viewer {
        scans,
        id,
        pulse,
        revision: None,
        end: None,
    };
    stream::unfold(Some(viewer), |viewer| async {
        let mut viewer = viewer?;
        if let Some(end) = viewer.end.take() {
            return Some((Ok(end), None));
        }
        viewer.pulse.tick().await;
        match viewer.next().await {
            Ok(event) => Some((Ok(event), Some(viewer))),
            Err(error) => {
                eprintln!("live view of {} ended: {error:?}", viewer.id);
                None
            }
        }
    })
}

impl Viewer {
    async fn next(&mut self) -> Result<Event, ApiError> {
        match find(&self.scans, &self.id)? {
            Entry::Active(job) => {
                let (json, revision) = job.changes_json(self.revision.unwrap_or_default())?;
                let is_first = self.revision.replace(revision).is_none();
                Ok(event(if is_first { "snapshot" } else { "update" }, json))
            }
            // Done: the whole, final state once more, then it is over.
            Entry::Stored(status) => {
                let state = status.get("state").and_then(Value::as_str);
                let state = state.unwrap_or_default().to_owned();
                self.end = Some(Event::default().event("end").data(state));
                let view = stored_view(&self.scans, &self.id, &status).await?;
                Ok(event("snapshot", view))
            }
        }
    }
}

fn event(name: &str, json: Vec<u8>) -> Event {
    let data = String::from_utf8(json).unwrap_or_default();
    Event::default().event(name).data(data)
}
