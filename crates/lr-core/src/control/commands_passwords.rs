//! Password managers: setting them up, signing in, locking.
//!
//! No command answers with a password. What is typed into a form is handed
//! to the password manager and not kept.

use std::collections::BTreeMap;
use std::sync::Arc;

use lr_config::{ConfigManager, PasswordLockConfig, PasswordManagerConfig};
use lr_core_macros::command;
use lr_passwords::{Kind, SignInStep, Status, Unlock};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::host::{AppHandle, State};
use crate::passwords::{self, PasswordManagers};

#[derive(Serialize)]
pub struct PasswordManagerKind {
    #[serde(flatten)]
    pub kind: Kind,
    /// Whether the program it needs was found.
    pub installed: bool,
}

#[derive(Serialize)]
pub struct PasswordManagerTool {
    pub name: &'static str,
    pub description: &'static str,
    /// Reads secrets: with "Ask" for the password manager, this one asks.
    pub reveals: bool,
}

#[derive(Serialize)]
pub struct PasswordManagerInfo {
    #[serde(flatten)]
    pub config: PasswordManagerConfig,
    /// What its tools start with, before the two underscores.
    pub slug: String,
    pub unlocked: bool,
    pub tools: Vec<PasswordManagerTool>,
}

/// What can be changed about a password manager.
#[derive(Deserialize)]
pub struct PasswordManagerChanges {
    pub name: String,
    pub enabled: bool,
    pub options: BTreeMap<String, String>,
    pub lock: PasswordLockConfig,
    pub protect_all: bool,
    pub ask_before_use: bool,
}

fn info(managers: &PasswordManagers, config: PasswordManagerConfig) -> PasswordManagerInfo {
    PasswordManagerInfo {
        slug: config.slug(),
        unlocked: managers
            .get(&config.id)
            .is_ok_and(|connection| connection.is_unlocked()),
        tools: passwords::TOOLS
            .iter()
            .map(|(name, description)| PasswordManagerTool {
                name,
                description,
                reveals: passwords::reveals(name),
            })
            .collect(),
        config,
    }
}

/// The options a kind has. Others are left out, and so are empty ones.
fn known_options(
    kind: &Kind,
    given: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut options = BTreeMap::new();
    for field in &kind.options {
        let value = given.get(field.key).map(|value| value.trim());
        match value.filter(|value| !value.is_empty()) {
            Some(value)
                if !field.choices.is_empty()
                    && !field.choices.iter().any(|(choice, _)| choice == value) =>
            {
                return Err(format!("{}: choose one of the values", field.label));
            }
            Some(value) => {
                options.insert(field.key.to_string(), value.to_string());
            }
            None if !field.optional => return Err(format!("{} is missing", field.label)),
            None => {}
        }
    }
    Ok(options)
}

fn known_kind(id: &str) -> Result<Kind, String> {
    lr_passwords::kind(id)
        .ok_or_else(|| "This version of LocalRouter does not know this password manager".into())
}

#[command]
pub async fn list_password_manager_kinds() -> Result<Vec<PasswordManagerKind>, String> {
    let mut kinds = Vec::new();
    for kind in lr_passwords::kinds() {
        let installed = match kind.program {
            Some(program) => lr_passwords::is_installed(program).await,
            None => true,
        };
        kinds.push(PasswordManagerKind { kind, installed });
    }
    Ok(kinds)
}

#[command]
pub async fn list_password_managers(
    config_manager: State<'_, ConfigManager>,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<Vec<PasswordManagerInfo>, String> {
    let configured = config_manager.get().password_managers;
    let managers: &Arc<PasswordManagers> = &managers;
    Ok(configured
        .into_iter()
        .map(|config| info(managers, config))
        .collect())
}

/// Who is signed in, and whether it is locked. It asks the program.
#[command]
pub async fn get_password_manager_status(
    id: String,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<Status, String> {
    Ok(managers.get(&id)?.status().await)
}

#[command]
pub async fn create_password_manager(
    kind: String,
    name: Option<String>,
    options: BTreeMap<String, String>,
    config_manager: State<'_, ConfigManager>,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<PasswordManagerInfo, String> {
    let kind = known_kind(&kind)?;
    let options = known_options(&kind, options)?;
    let name = name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| kind.name.to_string());
    let config = PasswordManagerConfig {
        id: uuid::Uuid::new_v4().to_string(),
        name: lr_config::unique_mcp_server_name(&name, config_manager.get().mcp_names("")),
        enabled: true,
        kind: kind.id.into(),
        options,
        lock: PasswordLockConfig::default(),
        protect_all: false,
        ask_before_use: false,
    };
    let added = config.clone();
    config_manager
        .update(|cfg| cfg.password_managers.push(added))
        .map_err(|e| e.to_string())?;
    config_manager.save().await.map_err(|e| e.to_string())?;
    managers.sync().await;
    Ok(info(&managers, config))
}

#[command]
pub async fn update_password_manager(
    id: String,
    changes: PasswordManagerChanges,
    config_manager: State<'_, ConfigManager>,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<PasswordManagerInfo, String> {
    let config = config_manager.get();
    let mut changed = config
        .password_manager(&id)
        .cloned()
        .ok_or("This password manager is no longer set up")?;
    let name = changes.name.trim();
    if name.is_empty() {
        return Err("Enter a name".into());
    }
    if name != changed.name {
        changed.name = lr_config::unique_mcp_server_name(name, config.mcp_names(&id));
    }
    changed.options = known_options(&known_kind(&changed.kind)?, changes.options)?;
    changed.enabled = changes.enabled;
    changed.lock = changes.lock;
    changed.protect_all = changes.protect_all;
    changed.ask_before_use = changes.ask_before_use;
    let wanted = changed.clone();
    config_manager
        .update(|cfg| {
            if let Some(config) = cfg.password_managers.iter_mut().find(|m| m.id == id) {
                *config = wanted;
            }
        })
        .map_err(|e| e.to_string())?;
    config_manager.save().await.map_err(|e| e.to_string())?;
    managers.sync().await;
    Ok(info(&managers, changed))
}

/// Remove a password manager. Its passwords stay redacted: they may still be
/// in files and conversations.
#[command]
pub async fn delete_password_manager(
    id: String,
    config_manager: State<'_, ConfigManager>,
    managers: State<'_, Arc<PasswordManagers>>,
    app: AppHandle,
) -> Result<(), String> {
    let config = config_manager.get();
    if config.password_manager(&id).is_none() {
        return Err("This password manager is no longer set up".into());
    }
    managers.leave(&id).await;
    let prefix = format!("{id}__");
    config_manager
        .update(|cfg| {
            cfg.password_managers.retain(|manager| manager.id != id);
            for client in &mut cfg.clients {
                client.mcp_permissions.servers.remove(&id);
                let tools = &mut client.mcp_permissions.tools;
                tools.retain(|tool, _| !tool.starts_with(&prefix));
            }
        })
        .map_err(|e| e.to_string())?;
    config_manager.save().await.map_err(|e| e.to_string())?;
    managers.sync().await;
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {e}");
    }
    Ok(())
}

/// Start signing in with a form of the kind, or go on with the form the last
/// step asked for.
#[command]
pub async fn password_manager_sign_in(
    id: String,
    form: String,
    values: BTreeMap<String, String>,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<SignInStep, String> {
    let values = values
        .into_iter()
        .map(|(key, value)| (key, Zeroizing::new(value)))
        .collect();
    let connection = managers.get(&id)?;
    let step = connection.sign_in(&form, values).await;
    step.map_err(|e| e.to_string())
}

#[command]
pub async fn password_manager_cancel_sign_in(
    id: String,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<(), String> {
    managers.get(&id)?.cancel_sign_in().await;
    Ok(())
}

#[command]
pub async fn password_manager_sign_out(
    id: String,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<(), String> {
    let connection = managers.get(&id)?;
    connection.sign_out().await.map_err(|e| e.to_string())
}

/// Unlock with a password, or through the password manager's own app if
/// there is none.
#[command]
pub async fn unlock_password_manager(
    id: String,
    password: Option<String>,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<(), String> {
    let how = match password.map(Zeroizing::new) {
        Some(password) if password.is_empty() => return Err("Enter the password".into()),
        Some(password) => Unlock::Password(password),
        None => Unlock::App,
    };
    let connection = managers.get(&id)?;
    connection.unlock(how).await.map_err(|e| e.to_string())
}

#[command]
pub async fn lock_password_manager(
    id: String,
    managers: State<'_, Arc<PasswordManagers>>,
) -> Result<(), String> {
    let connection = managers.get(&id)?;
    connection
        .lock("the user locked it")
        .await
        .map_err(|e| e.to_string())
}
