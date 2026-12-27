//! Which proxy settings in a tool's config are LocalRouter's.
//!
//! The settings that point a tool at the inspection proxy are also where a
//! user keeps a proxy and a CA of their own, such as their company's. So a
//! setting is only removed while it holds a value of LocalRouter's, and the
//! user's value it replaced is kept and put back then.

use super::ca_bundle::combined_bundle_path;
use super::integrations::is_client_key;
use serde_json::Value;
use std::collections::BTreeMap;

/// The substring a proxy URL for `client_id` always contains (the start of
/// its userinfo). Client ids are UUIDs, so this does not match by accident.
pub fn url_marker(client_id: &str) -> String {
    format!("://{client_id}:")
}

/// What tells LocalRouter's values from the user's.
#[derive(Debug, Clone, Default)]
pub struct Ours {
    client_ids: Vec<String>,
    /// The root CA and the combined bundle.
    ca_paths: Vec<String>,
}

impl Ours {
    /// `client_ids` are all known clients, including deleted ones whose tool
    /// may still be configured.
    pub fn new(client_ids: impl IntoIterator<Item = String>, ca_cert_path: &str) -> Self {
        let bundle = combined_bundle_path().map(|path| path.display().to_string());
        let ca_paths = [ca_cert_path.to_string()].into_iter().chain(bundle);
        Self {
            client_ids: client_ids.into_iter().collect(),
            ca_paths: ca_paths.filter(|path| !path.is_empty()).collect(),
        }
    }

    /// Whether this proxy URL is LocalRouter's: for a known client, or with
    /// the secret of a client that is no longer known.
    pub fn is_proxy(&self, url: &str) -> bool {
        let password = url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(userinfo, _)| userinfo.split_once(':'))
            .map(|(_, password)| password);
        password.is_some_and(is_client_key)
            || self
                .client_ids
                .iter()
                .any(|id| url.contains(&url_marker(id)))
    }

    pub fn is_ca(&self, path: &str) -> bool {
        self.ca_paths.iter().any(|ours| ours == path)
    }

    /// Whether the text of a config file names one of LocalRouter's CA files,
    /// as it is or as a JSON string (where a backslash is escaped).
    pub fn is_ca_named_in(&self, content: &str) -> bool {
        self.ca_paths
            .iter()
            .any(|path| content.contains(path) || content.contains(&path.replace('\\', "\\\\")))
    }
}

/// The user's values that LocalRouter's replaced, by the name of the setting.
pub type Replaced = BTreeMap<String, Value>;

/// What a setting is for, which decides whether its value is LocalRouter's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Proxy,
    Ca,
    /// Makes the tool use the proxy: LocalRouter's as long as the proxy is.
    WithProxy,
}

/// Settings by name, in whatever format a tool keeps them.
pub trait Settings {
    /// The value to tell whose it is.
    fn text(&self, key: &str) -> Option<String>;
    /// The setting as the user wrote it, for [`Self::put_back`].
    fn keep(&self, key: &str) -> Option<Value>;
    fn set(&mut self, key: &str, value: &Value);
    fn put_back(&mut self, key: &str, kept: &Value) {
        self.set(key, kept);
    }
    fn remove(&mut self, key: &str);
}

impl Settings for serde_json::Map<String, Value> {
    fn text(&self, key: &str) -> Option<String> {
        self.get(key)?.as_str().map(str::to_string)
    }
    fn keep(&self, key: &str) -> Option<Value> {
        self.get(key).cloned()
    }
    fn set(&mut self, key: &str, value: &Value) {
        self.insert(key.to_string(), value.clone());
    }
    fn remove(&mut self, key: &str) {
        // Keeps the order of the others.
        self.retain(|name, _| name != key);
    }
}

impl Settings for serde_yaml::Mapping {
    fn text(&self, key: &str) -> Option<String> {
        self.get(key)?.as_str().map(str::to_string)
    }
    fn keep(&self, key: &str) -> Option<Value> {
        // A value JSON cannot hold is no proxy setting the tool understands.
        serde_json::to_value(self.get(key)?).ok()
    }
    fn set(&mut self, key: &str, value: &Value) {
        let value = serde_yaml::to_value(value).unwrap_or_default();
        self.insert(key.into(), value);
    }
    fn remove(&mut self, key: &str) {
        self.shift_remove(key);
    }
}

fn is_ours(settings: &dyn Settings, key: &str, kind: Kind, ours: &Ours, proxy: bool) -> bool {
    let text = || settings.text(key);
    match kind {
        Kind::Proxy => text().is_some_and(|url| ours.is_proxy(&url)),
        Kind::Ca => text().is_some_and(|path| ours.is_ca(&path)),
        Kind::WithProxy => proxy,
    }
}

fn is_proxy_ours<'a>(
    settings: &dyn Settings,
    mut keys: impl Iterator<Item = (&'a str, Kind)>,
    ours: &Ours,
) -> bool {
    keys.any(|(key, kind)| kind == Kind::Proxy && is_ours(settings, key, kind, ours, false))
}

/// Set `values`, keeping the user's own in `replaced` under `scope` and the
/// key. Values of ours are just renewed: what they replaced stays known.
pub fn put(
    settings: &mut dyn Settings,
    scope: &str,
    values: &[(&str, Kind, Value)],
    ours: &Ours,
    replaced: &mut Replaced,
) {
    let keys = values.iter().map(|(key, kind, _)| (*key, *kind));
    let proxy = is_proxy_ours(settings, keys, ours);
    for (key, kind, value) in values {
        if !is_ours(settings, key, *kind, ours, proxy) {
            let name = format!("{scope}{key}");
            match settings.keep(key) {
                Some(kept) => replaced.insert(name, kept),
                None => replaced.remove(&name),
            };
        }
        settings.set(key, value);
    }
}

/// Remove the values of ours among `keys`, and put back what they replaced.
/// Returns whether there were any.
pub fn take(
    settings: &mut dyn Settings,
    scope: &str,
    keys: &[(&str, Kind)],
    ours: &Ours,
    replaced: &Replaced,
) -> bool {
    let proxy = is_proxy_ours(settings, keys.iter().copied(), ours);
    let mut changed = false;
    for (key, kind) in keys {
        if settings.keep(key).is_none() || !is_ours(settings, key, *kind, ours, proxy) {
            continue;
        }
        match replaced.get(&format!("{scope}{key}")) {
            Some(kept) => settings.put_back(key, kept),
            None => settings.remove(key),
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ours() -> Ours {
        Ours::new(["cid".to_string()], "/ca/root-ca.pem")
    }

    #[test]
    fn a_proxy_is_ours_by_its_client_or_its_secret() {
        for url in [
            "http://cid:anything@127.0.0.1:3626",
            "http://deleted:lr-secret@127.0.0.1:3626",
        ] {
            assert!(ours().is_proxy(url), "{url}");
        }
        for url in [
            "http://corp:8080",
            "http://user:pass@corp:8080",
            "http://corp:8080/lr-secret",
            "http://127.0.0.1:3626",
            "",
        ] {
            assert!(!ours().is_proxy(url), "{url}");
        }
    }

    #[test]
    fn an_escaped_windows_path_is_recognized() {
        let path = r"C:\Users\bob\.localrouter\proxy\root-ca.pem";
        let ours = Ours::new([], path);
        assert!(ours.is_ca_named_in(&json!({ "ca": path }).to_string()));
        assert!(ours.is_ca_named_in(path));
        assert!(!ours.is_ca_named_in(r"C:\Users\bob\corp.pem"));
        // A path that is not known names nothing.
        assert!(!Ours::default().is_ca_named_in(""));
    }

    #[test]
    fn a_renewed_value_does_not_replace_the_kept_one() {
        let mut settings = json!({ "proxy": "http://corp:8080", "mode": "off" });
        let settings = settings.as_object_mut().unwrap();
        let keys = [("proxy", Kind::Proxy), ("mode", Kind::WithProxy)];
        let mut replaced = Replaced::new();
        for port in [3626, 4000] {
            let url = format!("http://cid:s@127.0.0.1:{port}");
            put(
                settings,
                "",
                &[
                    ("proxy", Kind::Proxy, json!(url)),
                    ("mode", Kind::WithProxy, json!("on")),
                ],
                &ours(),
                &mut replaced,
            );
            assert_eq!(settings["proxy"], url);
        }
        assert!(take(settings, "", &keys, &ours(), &replaced));
        assert_eq!(settings["proxy"], "http://corp:8080");
        assert_eq!(settings["mode"], "off");
        assert!(!take(settings, "", &keys, &ours(), &replaced));
    }
}
