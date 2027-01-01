//! Password managers that LocalRouter offers as built-in MCP servers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{mcp_server_slug, AppConfig, McpPermissions, PermissionState};

/// One signed-in password manager (`password_managers` in the config). It
/// holds no password and no session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordManagerConfig {
    pub id: String,
    /// What clients see: the tools are called `<name>__search` and so on.
    pub name: String,
    #[serde(default = "crate::default_true")]
    pub enabled: bool,
    /// Which one, such as `bitwarden`.
    #[serde(rename = "type")]
    pub kind: String,
    /// What this kind needs to know, such as the path of a database.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub lock: PasswordLockConfig,
    /// Always redact every password of the vault, not only fetched ones.
    #[serde(default)]
    pub protect_all: bool,
    /// Ask each time a password of this vault is put in for its reference.
    #[serde(default)]
    pub ask_before_use: bool,
}

/// When an unlocked vault locks again. The choices are those of Bitwarden's
/// "Vault timeout".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordLockConfig {
    #[serde(default)]
    pub after: PasswordLockAfter,
    /// When the computer was not used for some minutes.
    #[serde(default)]
    pub on_idle: bool,
    #[serde(default = "crate::default_true")]
    pub on_sleep: bool,
    #[serde(default = "crate::default_true")]
    pub on_screen_lock: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasswordLockAfter {
    /// As soon as the tool call that needed the vault has ended.
    Immediately,
    /// When it was not used for this long.
    Minutes(u32),
    /// Only when LocalRouter restarts.
    Restart,
    /// Never: the session is kept in the OS credential store.
    Never,
}

impl Default for PasswordLockAfter {
    fn default() -> Self {
        Self::Minutes(15)
    }
}

impl Default for PasswordLockConfig {
    fn default() -> Self {
        Self {
            after: PasswordLockAfter::default(),
            on_idle: false,
            on_sleep: true,
            on_screen_lock: true,
        }
    }
}

impl PasswordManagerConfig {
    /// The prefix of its tools.
    pub fn slug(&self) -> String {
        mcp_server_slug(&self.name)
    }
}

impl AppConfig {
    pub fn password_manager(&self, id: &str) -> Option<&PasswordManagerConfig> {
        self.password_managers
            .iter()
            .find(|manager| manager.id == id)
    }

    /// The names that give tools their prefix, except that of `id`. They go
    /// to [`unique_mcp_server_name`](crate::unique_mcp_server_name).
    pub fn mcp_names<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        let servers = self.mcp_servers.iter().map(|s| (&s.id, &s.name));
        let managers = self.password_managers.iter().map(|m| (&m.id, &m.name));
        servers
            .chain(managers)
            .filter(move |(other, _)| *other != id)
            .map(|(_, name)| name.as_str())
    }
}

impl McpPermissions {
    /// What a client may do with a tool of a password manager.
    ///
    /// Access is only ever given to the password manager itself: a client
    /// that may use every MCP server does not get passwords with it. "Ask"
    /// is about what reveals something; looking for an item does not.
    pub fn resolve_password_tool(&self, id: &str, tool: &str, reveals: bool) -> PermissionState {
        if let Some(state) = self.tools.get(&format!("{id}__{tool}")) {
            return state.clone();
        }
        match self.servers.get(id) {
            Some(PermissionState::Ask) if !reveals => PermissionState::Allow,
            Some(state) => state.clone(),
            None => PermissionState::Off,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(id: &str, name: &str) -> PasswordManagerConfig {
        PasswordManagerConfig {
            id: id.into(),
            name: name.into(),
            enabled: true,
            kind: "bitwarden".into(),
            options: BTreeMap::new(),
            lock: PasswordLockConfig::default(),
            protect_all: false,
            ask_before_use: false,
        }
    }

    #[test]
    fn settings_survive_a_round_trip_and_have_defaults() {
        let read: PasswordManagerConfig =
            serde_yaml::from_str("{id: a, name: Work, type: bitwarden}").unwrap();
        assert_eq!(read, manager("a", "Work"));
        assert_eq!(read.lock.after, PasswordLockAfter::Minutes(15));
        assert!(read.lock.on_sleep && read.lock.on_screen_lock && !read.lock.on_idle);

        for after in [
            PasswordLockAfter::Immediately,
            PasswordLockAfter::Minutes(240),
            PasswordLockAfter::Restart,
            PasswordLockAfter::Never,
        ] {
            let mut config = AppConfig::default();
            let mut entry = manager("a", "Work");
            entry.lock.after = after;
            entry.options.insert("path".into(), "/x.kdbx".into());
            config.password_managers.push(entry);
            let text = serde_yaml::to_string(&config).unwrap();
            let back: AppConfig = serde_yaml::from_str(&text).unwrap();
            assert_eq!(back.password_managers, config.password_managers);
        }
    }

    #[test]
    fn a_config_without_password_managers_does_not_mention_them() {
        let text = serde_yaml::to_string(&AppConfig::default()).unwrap();
        assert!(!text.contains("password_managers"));
    }

    #[test]
    fn names_give_tools_a_prefix_of_their_own() {
        let mut config = AppConfig::default();
        config
            .password_managers
            .push(manager("a", "Bitwarden Work"));
        let unique = |id, name| crate::unique_mcp_server_name(name, config.mcp_names(id));
        assert_eq!(unique("", "bitwarden-work"), "bitwarden-work (2)");
        assert_eq!(unique("a", "Bitwarden (work)"), "Bitwarden (work)");
        assert_eq!(unique("", "Bitwarden"), "Bitwarden");
    }

    #[test]
    fn access_to_all_servers_does_not_include_password_managers() {
        let mut permissions = McpPermissions {
            global: PermissionState::Allow,
            ..Default::default()
        };
        let resolve =
            |p: &McpPermissions, tool, reveals| p.resolve_password_tool("a", tool, reveals);
        assert_eq!(resolve(&permissions, "search", false), PermissionState::Off);
        assert_eq!(
            resolve(&permissions, "get_item", true),
            PermissionState::Off
        );

        permissions.servers.insert("a".into(), PermissionState::Ask);
        assert_eq!(
            resolve(&permissions, "search", false),
            PermissionState::Allow
        );
        assert_eq!(
            resolve(&permissions, "get_item", true),
            PermissionState::Ask
        );

        permissions
            .tools
            .insert("a__get_item".into(), PermissionState::Allow);
        permissions
            .tools
            .insert("a__search".into(), PermissionState::Ask);
        assert_eq!(resolve(&permissions, "search", false), PermissionState::Ask);
        assert_eq!(
            resolve(&permissions, "get_item", true),
            PermissionState::Allow
        );

        permissions.tools.clear();
        permissions.servers.insert("a".into(), PermissionState::Off);
        assert_eq!(resolve(&permissions, "search", false), PermissionState::Off);
    }
}
