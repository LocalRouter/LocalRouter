//! Settings of the control API, through which a UI in another process or on
//! another machine drives this LocalRouter.

use chrono::{DateTime, Utc};
use lr_types::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ControlConfig {
    /// Accept UIs from outside this process. The headless daemon always does.
    pub enabled: bool,
    /// Listen on a port and addresses of its own, which the fields below give.
    /// Otherwise it answers on the gateway's, under its own path.
    pub separate: bool,
    pub host: String,
    /// More addresses to listen on, all with the same port.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_hosts: Vec<String>,
    pub port: u16,
    pub tls: ControlTls,
    pub tokens: Vec<ControlToken>,
}

/// Encryption of the control API.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControlTls {
    /// Plain HTTP, for connections from this machine only.
    Off,
    /// A certificate LocalRouter makes itself. UIs pin its fingerprint.
    /// Connections from this machine may still use plain HTTP.
    #[default]
    SelfSigned,
}

/// An access token. The token itself is shown once and not kept.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlToken {
    pub id: String,
    pub name: String,
    /// Hex SHA-256 of the token.
    pub hash: String,
    /// Names of `lr_control::Grant`s.
    pub grants: Vec<String>,
    pub created_at: DateTime<Utc>,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            separate: false,
            host: "127.0.0.1".to_string(),
            additional_hosts: Vec::new(),
            // Next to the gateway and proxy ports, debug builds apart.
            port: if cfg!(debug_assertions) { 33627 } else { 3627 },
            tls: ControlTls::default(),
            tokens: Vec::new(),
        }
    }
}

impl ControlConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn listen_hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.additional_hosts.iter().map(String::as_str))
    }

    /// The addresses to listen on, each once.
    pub fn listen_ips(&self) -> AppResult<Vec<IpAddr>> {
        crate::validation::listen_ips(self.listen_hosts())
    }

    pub fn validate(&self) -> AppResult<()> {
        let ips = self.listen_ips()?;
        if self.separate && self.tls == ControlTls::Off && !ips.iter().all(IpAddr::is_loopback) {
            return Err(AppError::Config(
                "Remote control from other machines needs encryption".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_machines_need_encryption() {
        let mut control = ControlConfig {
            separate: true,
            tls: ControlTls::Off,
            ..Default::default()
        };
        assert!(control.validate().is_ok());
        control.host = "0.0.0.0".into();
        assert!(control.validate().is_err());
        control.tls = ControlTls::SelfSigned;
        assert!(control.validate().is_ok());
        control.host = "my-host".into();
        assert!(control.validate().is_err());
    }

    #[test]
    fn it_listens_on_chosen_addresses() {
        let mut control = ControlConfig {
            separate: true,
            additional_hosts: vec!["100.64.0.10".into()],
            ..Default::default()
        };
        assert_eq!(control.listen_ips().unwrap().len(), 2);
        assert!(control.validate().is_ok());
        control.tls = ControlTls::Off;
        assert!(control.validate().is_err());
        control.tls = ControlTls::SelfSigned;
        for refused in ["127.0.0.1", "::ffff:127.0.0.1", "0.0.0.0", "utun4"] {
            control.additional_hosts = vec![refused.into()];
            assert!(control.validate().is_err(), "{refused}");
        }
    }

    #[test]
    fn a_partial_section_takes_defaults() {
        let control: ControlConfig = serde_yaml::from_str("enabled: true").unwrap();
        assert!(control.enabled);
        assert!(!control.separate);
        assert_eq!(control.host, "127.0.0.1");
        assert_eq!(control.tls, ControlTls::SelfSigned);
    }
}
