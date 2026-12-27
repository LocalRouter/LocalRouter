//! Renaming a provider: the settings name it in many places.
use crate::{
    AppConfig, AutoModelConfig, ModelPermissions, NamedRouteVersions, RouteSnapshot, RoutingPolicy,
    TraySource,
};
use std::collections::HashMap;

/// The name a provider had and the one it has now.
struct Rename<'a> {
    old: &'a str,
    new: &'a str,
}

impl Rename<'_> {
    fn name(&self, name: &mut String) {
        if name == self.old {
            *name = self.new.to_string();
        }
    }

    /// `text` with the name in front of `separator` replaced.
    fn qualified(&self, text: &str, separator: &str) -> Option<String> {
        let rest = text.strip_prefix(self.old)?;
        rest.starts_with(separator)
            .then(|| format!("{}{rest}", self.new))
    }

    /// A `provider/model`.
    fn model_id(&self, id: &mut String) {
        if let Some(renamed) = self.qualified(id, "/") {
            *id = renamed;
        }
    }

    fn pairs<'p>(&self, pairs: impl IntoIterator<Item = &'p mut (String, String)>) {
        for (provider, _) in pairs {
            self.name(provider);
        }
    }

    /// What is left under the new name belongs to a provider that is gone.
    fn permissions(&self, permissions: &mut ModelPermissions) {
        rekey(&mut permissions.providers, self);
        let leftover = format!("{}__", self.new);
        let models = std::mem::take(&mut permissions.models);
        permissions.models = models
            .into_iter()
            .filter(|(key, _)| !key.starts_with(&leftover))
            .map(|(key, state)| (self.qualified(&key, "__").unwrap_or(key), state))
            .collect();
    }

    fn policy(&self, policy: &mut Option<RoutingPolicy>) {
        let Some(policy) = policy else { return };
        self.pairs(&mut policy.decision_model);
        for option in &mut policy.options {
            self.pairs(&mut option.models);
        }
    }

    fn auto(&self, auto: &mut AutoModelConfig) {
        self.pairs(&mut auto.prioritized_models);
        self.pairs(&mut auto.available_models);
        self.policy(&mut auto.routing_policy);
    }

    fn snapshot(&self, snapshot: &mut RouteSnapshot) {
        self.pairs(&mut snapshot.prioritized_models);
        self.pairs(&mut snapshot.available_models);
        self.policy(&mut snapshot.routing_policy);
    }

    fn versions(&self, versions: &mut NamedRouteVersions) {
        if let Some(snapshot) = &mut versions.draft {
            self.snapshot(snapshot);
        }
        for revision in &mut versions.revisions {
            self.snapshot(&mut revision.snapshot);
        }
    }
}

/// Move the value of the old name to the new one, in place of any there.
fn rekey<V>(map: &mut HashMap<String, V>, rename: &Rename) {
    let value = map.remove(rename.old);
    map.remove(rename.new);
    map.extend(value.map(|value| (rename.new.to_string(), value)));
}

impl AppConfig {
    /// Give a provider another name, everywhere the settings name it.
    pub fn rename_provider(&mut self, old: &str, new: &str) {
        let rename = Rename { old, new };
        for provider in &mut self.providers {
            rename.name(&mut provider.name);
        }

        for strategy in &mut self.strategies {
            rename.permissions(&mut strategy.model_permissions);
            if let Some(auto) = &mut strategy.auto_config {
                rename.auto(auto);
            }
            rename.versions(&mut strategy.route_versions);
        }
        for profile in &mut self.routing_profiles {
            rename.snapshot(&mut profile.active);
            rename.versions(&mut profile.versions);
        }
        for client in &mut self.clients {
            let binding = client.reverse_proxy.as_mut();
            if let Some(instance) = binding.and_then(|b| b.provider_instance.as_mut()) {
                rename.name(instance);
            }
            if let Some(model) = &mut client.security.upstream_tools.default_search_model {
                rename.model_id(model);
            }
        }

        for model in &mut self.guardrails.safety_models {
            if let Some(provider) = &mut model.provider_id {
                rename.name(provider);
            }
        }
        if let Some(model) = &mut self.memory.compaction_model {
            rename.model_id(model);
        }
        for excluded in &mut self.usage_tracking.poll_excluded_providers {
            rename.name(excluded);
        }
        rekey(&mut self.pricing_overrides, &rename);
        rekey(&mut self.model_cache.provider_ttl_overrides, &rename);

        let tray = &mut self.ui.tray_stats;
        for item in &mut tray.items {
            match &mut item.source {
                TraySource::Provider { instance } => rename.name(instance),
                TraySource::Model { id } => rename.model_id(id),
                TraySource::All | TraySource::Client { .. } | TraySource::Usage { .. } => {}
            }
        }
        if let Some(color) = tray.provider_colors.remove(old) {
            tray.provider_colors.insert(new.to_string(), color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModelPricingOverride, PermissionState, Strategy};
    use serde_json::json;

    /// A configuration that names the provider `name` wherever one can, next
    /// to `Open`, which begins the same.
    fn everywhere(name: &str) -> AppConfig {
        let pool = json!([[name, "m"], ["Open", "m"]]);
        let policy = json!({
            "decision_model": [name, "judge"],
            "options": [
                { "id": "a", "description": "A", "models": pool },
                { "id": "b", "description": "B" },
            ],
            "default_route": "b",
        });
        let auto = json!({
            "model_name": "auto", "prioritized_models": pool,
            "available_models": [[name, "spare"]], "routing_policy": policy,
        });
        let auto: AutoModelConfig = serde_json::from_value(auto).unwrap();
        let versions = NamedRouteVersions {
            draft: Some(RouteSnapshot::from(&auto)),
            revisions: vec![crate::RouteRevision {
                revision: 1,
                label: "One".into(),
                published_at: 1,
                snapshot: RouteSnapshot::from(&auto),
            }],
            active_revision: Some(1),
            next_revision: 2,
        };

        let mut config = AppConfig::default();
        for provider in [name, "Open"] {
            let mut entry = crate::ProviderConfig::default_ollama();
            entry.name = provider.into();
            config.providers.push(entry);
        }
        let mut strategy = Strategy::new("s".into());
        strategy.model_permissions = ModelPermissions {
            global: PermissionState::Allow,
            providers: [
                (name.to_string(), PermissionState::Off),
                ("Open".to_string(), PermissionState::Ask),
            ]
            .into(),
            models: [
                (format!("{name}__m"), PermissionState::Ask),
                ("Open__m".to_string(), PermissionState::Off),
            ]
            .into(),
        };
        strategy.route_versions = versions.clone();
        strategy.auto_config = Some(auto.clone());
        config.routing_profiles = vec![crate::RoutingProfile {
            id: "p".into(),
            name: "P".into(),
            active: RouteSnapshot::from(&auto),
            versions,
        }];
        let mut client = crate::Client::new_with_strategy("c".into(), strategy.id.clone());
        config.strategies = vec![strategy];
        client.reverse_proxy = Some(crate::ClientReverseProxy {
            listen_host: "127.0.0.1".into(),
            listen_port: 1,
            upstream_url: "http://127.0.0.1:2".into(),
            provider_instance: Some(name.into()),
            paused: false,
        });
        client.security.upstream_tools.default_search_model = Some(format!("{name}/search"));
        config.clients = vec![client];
        config.guardrails.safety_models = vec![serde_json::from_value(json!({
            "id": "guard", "label": "Guard", "model_type": "llama_guard", "provider_id": name,
            "model_name": "m",
        }))
        .unwrap()];
        config.memory.compaction_model = Some(format!("{name}/small"));
        config.usage_tracking.poll_excluded_providers = vec![name.into(), "Open".into()];
        let price = ModelPricingOverride {
            input_per_million: 1.0,
            output_per_million: 2.0,
        };
        config.pricing_overrides = [(name.to_string(), [("m".to_string(), price)].into())].into();
        config.model_cache.provider_ttl_overrides = [(name.to_string(), 7)].into();
        let tray = &mut config.ui.tray_stats;
        tray.add_source(TraySource::Provider {
            instance: name.into(),
        });
        tray.add_source(TraySource::Model {
            id: format!("{name}/m"),
        });
        tray.provider_colors = [(name.to_string(), "#112233".to_string())].into();
        config
    }

    #[test]
    fn a_renamed_provider_is_renamed_everywhere() {
        let mut config = everywhere("OpenX");
        let mut expected = everywhere("My gateway");
        // What an earlier provider of the new name left does not come back.
        let leftovers = &mut config.strategies[0].model_permissions;
        leftovers
            .providers
            .insert("My gateway".into(), PermissionState::Allow);
        leftovers
            .models
            .insert("My gateway__x".into(), PermissionState::Allow);
        config
            .pricing_overrides
            .insert("My gateway".into(), [].into());

        config.rename_provider("OpenX", "My gateway");
        // These have identities and times of their own.
        expected.strategies[0].id = config.strategies[0].id.clone();
        expected.clients = {
            let mut clients = config.clients.clone();
            clients[0].reverse_proxy = expected.clients[0].reverse_proxy.clone();
            clients[0].security = expected.clients[0].security.clone();
            clients
        };
        assert_eq!(config, expected);
        assert!(!serde_json::to_string(&config).unwrap().contains("OpenX"));
        crate::validate_config(&config).unwrap();

        let permissions = &config.strategies[0].model_permissions;
        assert_eq!(
            permissions.resolve_model("My gateway", "other"),
            PermissionState::Off
        );
        assert_eq!(
            permissions.resolve_model("My gateway", "m"),
            PermissionState::Ask
        );
        assert_eq!(permissions.resolve_model("Open", "m"), PermissionState::Off);
    }
}
