//! Remembers for every frame of a page the context in which its scripts run.

use chromiumoxide::cdp::browser_protocol::page::FrameId;
use chromiumoxide::cdp::js_protocol::runtime::{EventExecutionContextCreated, ExecutionContextId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Debug, Clone, Default)]
pub(super) struct SharedFrames(Arc<Mutex<HashMap<String, ExecutionContextId>>>);

impl SharedFrames {
    pub(super) fn on_created(&self, event: &EventExecutionContextCreated) {
        let details = event.context.aux_data.as_ref();
        let text = |key: &str| details?.get(key)?.as_str().map(str::to_owned);
        if text("type").as_deref() == Some("default")
            && let Some(frame) = text("frameId")
        {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(frame, event.context.id);
        }
    }

    pub(super) fn page_context(&self, frame: &FrameId) -> Option<ExecutionContextId> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(frame.inner())
            .copied()
    }
}
