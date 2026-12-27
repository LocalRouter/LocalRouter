//! Ends a request that waits for a person together with the future waiting.

use dashmap::DashMap;
use serde_json::json;
use std::sync::Arc;

use crate::protocol::JsonRpcNotification;

pub(crate) type NotificationSender = tokio::sync::broadcast::Sender<(String, JsonRpcNotification)>;

/// Held while a request waits for its answer. Dropping it, also because the
/// awaiting HTTP request went away, discards the pending session and tells
/// the UIs that there is nothing left to answer.
pub(crate) struct PendingGuard<S> {
    pub pending: Arc<DashMap<String, S>>,
    pub id: String,
    pub broadcast: Option<Arc<NotificationSender>>,
    /// Channel and method of the notification.
    pub resolved: (&'static str, &'static str),
}

impl<S> Drop for PendingGuard<S> {
    fn drop(&mut self) {
        self.pending.remove(&self.id);
        let Some(broadcast) = &self.broadcast else {
            return;
        };
        let (channel, method) = self.resolved;
        let _ = broadcast.send((
            channel.to_string(),
            JsonRpcNotification {
                jsonrpc: "2.0".to_string(),
                method: method.to_string(),
                params: Some(json!({ "request_id": self.id })),
            },
        ));
    }
}
