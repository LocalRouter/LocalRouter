//! Commands behind the UI's remote-control settings.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use lr_config::{ConfigManager, ControlTls, ControlToken};
use lr_control::Grant;
use lr_core_macros::command;
use serde::Serialize;

use super::{new_token, token_hash, ControlApi};
use crate::host::{AppHandle, State};

const CHANGED: &str = "control-settings-changed";

#[derive(Debug, Clone, Serialize)]
pub struct ControlTokenInfo {
    pub id: String,
    pub name: String,
    pub grants: Vec<Grant>,
    pub created_at: DateTime<Utc>,
    /// Since the server started.
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ControlSettings {
    pub enabled: bool,
    /// Nothing but remote control reaches this server, so it stays on.
    pub required: bool,
    pub host: String,
    pub port: u16,
    pub tls: ControlTls,
    pub url: Option<String>,
    pub error: Option<String>,
    pub fingerprint: Option<String>,
    pub tokens: Vec<ControlTokenInfo>,
}

#[derive(Debug, Serialize)]
pub struct CreatedControlToken {
    pub id: String,
    /// Shown once; only its hash is kept.
    pub token: String,
}

fn settings(api: &ControlApi) -> ControlSettings {
    let config = api.effective();
    let status = api.status();
    ControlSettings {
        enabled: config.enabled,
        required: api.options.required,
        host: config.host,
        port: config.port,
        tls: config.tls,
        url: status.url,
        error: status.error,
        fingerprint: status.fingerprint,
        tokens: config
            .tokens
            .into_iter()
            .map(|token| ControlTokenInfo {
                last_used_at: api.last_used(&token.id),
                grants: token
                    .grants
                    .iter()
                    .filter_map(|g| Grant::parse(g))
                    .collect(),
                id: token.id,
                name: token.name,
                created_at: token.created_at,
            })
            .collect(),
    }
}

async fn changed(app: &AppHandle, config: &ConfigManager) -> Result<(), String> {
    config.save().await.map_err(|e| e.to_string())?;
    app.emit(CHANGED, ()).map_err(|e| e.to_string())
}

#[command]
pub fn get_control_settings(api: State<'_, Arc<ControlApi>>) -> ControlSettings {
    settings(&api)
}

/// Apply new listener settings. When the server cannot listen that way it
/// goes back to the previous ones.
#[command]
pub async fn update_control_settings(
    enabled: bool,
    host: String,
    port: u16,
    tls: ControlTls,
    app: AppHandle,
    config: State<'_, ConfigManager>,
    api: State<'_, Arc<ControlApi>>,
) -> Result<ControlSettings, String> {
    let host = host.trim().to_string();
    if !enabled && api.options.required {
        return Err("Remote control is the only way to reach this server".into());
    }
    let effective = api.effective();
    let fixed = |set: bool, changes: bool, what: &str| {
        if set && changes {
            Err(format!("The {what} is fixed by how the server was started"))
        } else {
            Ok(())
        }
    };
    let options = &api.options;
    fixed(options.host.is_some(), effective.host != host, "address")?;
    fixed(options.port.is_some(), effective.port != port, "port")?;
    fixed(options.tls.is_some(), effective.tls != tls, "encryption")?;

    let before = config.get().control;
    config
        .update(|config| {
            let control = &mut config.control;
            // What the host decided is not the user's setting.
            if !options.required {
                control.enabled = enabled;
            }
            if options.host.is_none() {
                control.host = host;
            }
            if options.port.is_none() {
                control.port = port;
            }
            if options.tls.is_none() {
                control.tls = tls;
            }
        })
        .map_err(|e| e.to_string())?;
    if let Err(error) = api.sync().await {
        let restore = config.update(|config| {
            config.control.enabled = before.enabled;
            config.control.host = before.host;
            config.control.port = before.port;
            config.control.tls = before.tls;
        });
        if let Err(e) = restore {
            tracing::error!("Failed to restore the remote control settings: {e}");
        }
        let _ = api.sync().await;
        return Err(error);
    }
    changed(&app, &config).await?;
    Ok(settings(&api))
}

/// Add a token to the configuration. Also used without a running server.
pub fn add_token(
    config: &ConfigManager,
    name: &str,
    grants: &[Grant],
) -> Result<CreatedControlToken, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The token needs a name".into());
    }
    let mut grants: Vec<Grant> = grants.iter().copied().chain([Grant::Read]).collect();
    grants.sort_unstable();
    grants.dedup();
    let token = new_token().map_err(|e| e.to_string())?;
    let entry = ControlToken {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.to_string(),
        hash: token_hash(&token),
        grants: grants.iter().map(|grant| grant.name().into()).collect(),
        created_at: Utc::now(),
    };
    let id = entry.id.clone();
    config
        .update(|config| config.control.tokens.push(entry))
        .map_err(|e| e.to_string())?;
    Ok(CreatedControlToken { id, token })
}

/// Remove a token from the configuration. Also used without a running server.
pub fn remove_token(config: &ConfigManager, id: &str) -> Result<(), String> {
    let mut found = false;
    config
        .update(|config| {
            let before = config.control.tokens.len();
            config.control.tokens.retain(|token| token.id != id);
            found = config.control.tokens.len() < before;
        })
        .map_err(|e| e.to_string())?;
    if found {
        Ok(())
    } else {
        Err("There is no such token".into())
    }
}

#[command]
pub async fn create_control_token(
    name: String,
    grants: Vec<Grant>,
    app: AppHandle,
    config: State<'_, ConfigManager>,
    api: State<'_, Arc<ControlApi>>,
) -> Result<CreatedControlToken, String> {
    let created = add_token(&config, &name, &grants)?;
    let _ = api.sync().await;
    changed(&app, &config).await?;
    Ok(created)
}

/// Revoke a token. UIs using it are disconnected.
#[command]
pub async fn revoke_control_token(
    id: String,
    app: AppHandle,
    config: State<'_, ConfigManager>,
    api: State<'_, Arc<ControlApi>>,
) -> Result<(), String> {
    remove_token(&config, &id)?;
    let _ = api.sync().await;
    changed(&app, &config).await
}
