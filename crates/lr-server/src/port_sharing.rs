//! Another service on the gateway's port, with paths of its own.

use std::net::SocketAddr;
use std::sync::{Arc, Weak};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use lr_config::GatewayTlsConfig;
use parking_lot::RwLock;
use tower::ServiceExt;

/// Where the gateway listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySockets {
    pub addresses: Vec<SocketAddr>,
    pub tls: GatewayTlsConfig,
}

/// A service that answers beside the gateway, and may use the port alone while
/// the gateway does not listen.
#[async_trait::async_trait]
pub trait PortSharer: Send + Sync {
    /// What answers requests for `path`, if they are not the gateway's. None
    /// of the gateway's middleware applies to them.
    fn claim(&self, path: &str) -> Option<Router>;

    /// For connections that begin with TLS while the gateway has no
    /// certificate of its own.
    fn tls(&self) -> Option<Arc<rustls::ServerConfig>>;

    /// The gateway is about to listen. Returns once the port is free.
    async fn make_room(&self);

    /// The gateway listens, or no longer does.
    fn gateway_listens(&self, sockets: Option<GatewaySockets>);
}

/// Who shares the port, if anyone. Clones refer to the same sharer.
#[derive(Clone, Default)]
pub struct PortSharing(Arc<RwLock<Option<Weak<dyn PortSharer>>>>);

impl PortSharing {
    pub(crate) fn set(&self, sharer: &Arc<dyn PortSharer>) {
        *self.0.write() = Some(Arc::downgrade(sharer));
    }

    pub(crate) fn get(&self) -> Option<Arc<dyn PortSharer>> {
        self.0.read().as_ref()?.upgrade()
    }

    pub(crate) fn tls(&self) -> Option<Arc<rustls::ServerConfig>> {
        self.get()?.tls()
    }
}

/// Outermost layer of the gateway: hands the sharer its requests.
pub(crate) async fn dispatch(
    State(sharing): State<PortSharing>,
    request: Request,
    next: Next,
) -> Response {
    let claimed = sharing
        .get()
        .and_then(|sharer| sharer.claim(request.uri().path()));
    match claimed {
        Some(router) => match router.oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        },
        None => next.run(request).await,
    }
}
