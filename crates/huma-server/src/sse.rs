//! Real-time Server-Sent Events (SSE) change notification hub with strict RBAC filtering.

use crate::auth::Principal;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use huma_core::hlc::Hlc;
use huma_core::ids::{HeadId, OrgId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

/// Real-time catalog change event published whenever a sync push commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SseChangeEvent {
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub server_seq: u64,
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_id: Option<HeadId>,
    pub writer_device_id: String,
    pub hlc: Hlc,
    pub created_at: String,
}

/// Broadcast hub fanning out live sync notifications to subscribed Desktop clients.
#[derive(Debug, Clone)]
pub struct SseHub {
    tx: broadcast::Sender<SseChangeEvent>,
}

impl SseHub {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(64));
        Self { tx }
    }

    /// Publishes an event to all active SSE subscribers (non-blocking; drops only if no listeners).
    pub fn publish(&self, event: SseChangeEvent) {
        let _ = self.tx.send(event);
    }

    /// Publishes a batch of events in commit order.
    pub fn publish_all(&self, events: impl IntoIterator<Item = SseChangeEvent>) {
        for ev in events {
            let _ = self.tx.send(ev);
        }
    }

    /// Subscribes to the raw broadcast channel.
    pub fn subscribe(&self) -> broadcast::Receiver<SseChangeEvent> {
        self.tx.subscribe()
    }

    /// Builds an Axum [`Sse`] response stream strictly filtered by `principal`'s tenant (`org_id`),
    /// per-project RBAC grants, and optional `project_filter`.
    pub fn subscribe_filtered(
        &self,
        principal: Principal,
        project_filter: Option<ProjectId>,
    ) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
        let rx = self.subscribe();

        // Emit an immediate SSE comment frame so HTTP headers flush cleanly over TCP as soon as
        // the subscription is live (without emitting a spurious data event).
        let ready = stream::once(async { Ok::<Event, Infallible>(Event::default().comment("ready")) });

        let updates = BroadcastStream::new(rx).filter_map(move |item| {
            let ev = match item {
                Ok(ev) => ev,
                Err(_) => return None,
            };

            // 1. Strict multi-tenant isolation
            if ev.org_id != principal.org_id {
                return None;
            }
            // 2. Strict per-project RBAC check
            if !principal.can_read_project(ev.project_id.as_str()) {
                return None;
            }
            // 3. Optional caller project filter
            if let Some(ref filter_pid) = project_filter {
                if &ev.project_id != filter_pid {
                    return None;
                }
            }

            let sse_event = Event::default()
                .id(ev.server_seq.to_string())
                .event(ev.event_type.clone())
                .json_data(&ev)
                .ok()?;
            Some(Ok::<Event, Infallible>(sse_event))
        });

        Sse::new(ready.chain(updates)).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
    }
}
