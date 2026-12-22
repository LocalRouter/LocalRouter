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
    pub host: String,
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
            host: "127.0.0.1".to_string(),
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

    pub fn validate(&self) -> AppResult<()> {
        let ip: IpAddr = self.host.parse().map_err(|_| {
            AppError::Config(format!(
                "Control address '{}' must be an IP address",
                self.host
            ))
        })?;
        if !ip.is_loopback() && self.tls == ControlTls::Off {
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
    fn a_partial_section_takes_defaults() {
        let control: ControlConfig = serde_yaml::from_str("enabled: true").unwrap();
        assert!(control.enabled);
        assert_eq!(control.host, "127.0.0.1");
        assert_eq!(control.tls, ControlTls::SelfSigned);
    }
}
