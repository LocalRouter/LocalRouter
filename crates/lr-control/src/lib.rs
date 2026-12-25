//! How a UI controls a LocalRouter server in another process or on another
//! machine: the wire types and the client. `lr-core` serves the API.
//!
//! Commands and events are the ones the desktop UI uses in process, carried
//! as JSON over HTTP:
//!
//! - `GET  /control/v1/ping` identifies the service, without a token
//! - `GET  /control/v1/info` describes the server and what the token allows
//! - `POST /control/v1/invoke/{command}` runs a command
//! - `GET  /control/v1/events` streams events, one JSON object per line
//! - `ANY  /control/v1/gateway/{path}` reaches the server's own gateway

mod client;
mod endpoint;
mod protocol;
mod tls;

pub use client::{Client, ClientError, EventOptions, InvokeError, Target};
pub use endpoint::EndpointFile;
pub use protocol::*;
pub use tls::{certificate_fingerprint, normalize_fingerprint, probe_certificate, Presented};
