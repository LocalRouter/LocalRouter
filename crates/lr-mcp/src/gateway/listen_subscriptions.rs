//! Resource subscriptions of a downstream `subscriptions/listen` stream
//! (2026-07-28): each URI is subscribed at its server while the stream is
//! open. A server knows one subscription per URI and session, which the
//! stream shares with the client's `resources/subscribe`, the Push Relay and
//! other streams, so it ends with the last of them.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::RwLock;

use super::gateway::McpGateway;
use super::session::GatewaySession;
use crate::protocol::{JsonRpcRequest, RequestClientMeta};
use lr_types::AppResult;

/// How long a stream's acknowledgement waits for its subscriptions; URIs of
/// servers that take longer are left out of it.
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The subscriptions a stream holds. They end when this drops.
#[derive(Default)]
pub struct ListenSubscriptions(Vec<ListenHold>);

impl ListenSubscriptions {
    /// The subscribed URIs, in the order asked for.
    pub fn uris(&self) -> Vec<&str> {
        self.0.iter().map(|hold| hold.uri.as_str()).collect()
    }
}

struct ListenHold {
    gateway: McpGateway,
    session: Arc<RwLock<GatewaySession>>,
    server_id: String,
    uri: String,
}

impl ListenHold {
    async fn new(
        gateway: &McpGateway,
        session: &Arc<RwLock<GatewaySession>>,
        server_id: String,
        uri: String,
    ) -> Self {
        let mut state = session.write().await;
        *state
            .listen_resource_subscriptions
            .entry((server_id.clone(), uri.clone()))
            .or_default() += 1;
        drop(state);
        Self {
            gateway: gateway.clone(),
            session: session.clone(),
            server_id,
            uri,
        }
    }
}

impl Drop for ListenHold {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (gateway, session) = (self.gateway.clone(), self.session.clone());
        let held = (
            std::mem::take(&mut self.server_id),
            std::mem::take(&mut self.uri),
        );
        runtime.spawn(async move { gateway.release_listen_hold(&session, held).await });
    }
}

impl McpGateway {
    /// Subscribe to `uris` for a `subscriptions/listen` stream of the session,
    /// connecting its servers if they are not yet. The result names those
    /// that worked: a URI nobody offers, one the client may not read and one
    /// whose server takes no subscriptions are missing.
    pub async fn subscribe_for_listen(
        &self,
        session_key: &str,
        uris: Vec<String>,
        params: Option<&Value>,
    ) -> ListenSubscriptions {
        let mut subscriptions = ListenSubscriptions::default();
        let Some(session) = self.get_session(session_key).filter(|_| !uris.is_empty()) else {
            return subscriptions;
        };
        let client_meta = RequestClientMeta::from_params(params);
        let subscribing = async {
            self.connect_for_listen(&session, &client_meta).await?;
            for uri in uris {
                if subscriptions.0.iter().any(|hold| hold.uri == uri) {
                    continue;
                }
                match self.listen_to_resource(&session, uri.clone()).await {
                    Ok(Some(hold)) => subscriptions.0.push(hold),
                    Ok(None) => tracing::debug!("No subscription to {uri} for a listen stream"),
                    Err(e) => tracing::warn!("Subscribing to {uri} for a listen stream: {e}"),
                }
            }
            AppResult::Ok(())
        };
        match tokio::time::timeout(SUBSCRIBE_TIMEOUT, subscribing).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("No servers for a listen stream's resources: {e}"),
            Err(_) => {
                tracing::warn!("Some resources of a listen stream were not subscribed in time")
            }
        }
        subscriptions
    }

    async fn connect_for_listen(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        client_meta: &RequestClientMeta,
    ) -> AppResult<()> {
        self.initialize_session_backends(session, client_meta)
            .await?;
        // Slow servers go on connecting in the background
        while session.read().await.initialization_pending {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    async fn listen_to_resource(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        uri: String,
    ) -> AppResult<Option<ListenHold>> {
        let Some(target) = self
            .resolve_resource_target(session, None, Some(&uri))
            .await?
        else {
            return Ok(None);
        };
        let server_id = target.server_id;
        let transports = {
            let state = session.read().await;
            if !state
                .mcp_permissions
                .resolve_resource(&server_id, &uri)
                .is_enabled()
            {
                return Ok(None);
            }
            state.transports.clone()
        };
        // The stateless revision has no resources/subscribe
        let Some(transports) = transports.filter(|t| !t.revision(&server_id).is_stateless()) else {
            return Ok(None);
        };
        // Held before the request: the first update may precede its answer
        let hold = ListenHold::new(self, session, server_id, uri).await;
        let response = transports
            .send_request(&hold.server_id, subscribe_request(&hold.uri))
            .await?;
        Ok(response.error.is_none().then_some(hold))
    }

    async fn release_listen_hold(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        held: (String, String),
    ) {
        let transports = {
            let mut state = session.write().await;
            let holds = &mut state.listen_resource_subscriptions;
            // No entry: the server was taken from the client meanwhile
            let Some(count) = holds.get_mut(&held) else {
                return;
            };
            *count -= 1;
            if *count > 0 {
                return;
            }
            holds.remove(&held);
            if state.holds_resource(&held.0, &held.1) {
                return;
            }
            state.transports.clone()
        };
        let (server_id, uri) = held;
        let Some(transports) = transports.filter(|t| t.is_running(&server_id)) else {
            return;
        };
        let request = JsonRpcRequest::new(
            Some(json!(format!("_unlisten_{uri}"))),
            "resources/unsubscribe".to_string(),
            Some(json!({ "uri": uri })),
        );
        if let Err(e) = transports.send_request(&server_id, request).await {
            tracing::debug!("Unsubscribing {uri} on {server_id} after a listen stream: {e}");
        }
        // A stream opened in its place may have subscribed before this ended
        // the subscription
        if session.read().await.holds_resource(&server_id, &uri) {
            if let Err(e) = transports
                .send_request(&server_id, subscribe_request(&uri))
                .await
            {
                tracing::warn!("Subscribing to {uri} again on {server_id}: {e}");
            }
        }
    }
}

fn subscribe_request(uri: &str) -> JsonRpcRequest {
    JsonRpcRequest::new(
        Some(json!(format!("_listen_{uri}"))),
        "resources/subscribe".to_string(),
        Some(json!({ "uri": uri })),
    )
}
