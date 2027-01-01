//! What the client commands leave behind in the settings, in the client
//! manager and among the pending approvals.

use std::collections::BTreeMap;

use lr_api_keys::{keychain_trait::KeychainStorage, MockKeychain};
use lr_clients::{ClientManager, TokenStore};
use lr_config::{CategoryActionEntry, Client, PermissionState};
use lr_mcp::gateway::firewall::{
    FirewallApprovalAction, FirewallApprovalResponse, FirewallApprovalSession, FirewallManager,
    GuardrailApprovalDetails, InterceptCategory, InterceptRule,
};
use lr_types::{AppError, AppResult};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::*;

type BeforeStore = Box<dyn Fn(&str) -> AppResult<()> + Send + Sync>;

/// A keychain whose `store` does something first.
struct Hooked {
    inner: MockKeychain,
    before_store: BeforeStore,
}

impl KeychainStorage for Hooked {
    fn store(&self, service: &str, account: &str, secret: &str) -> AppResult<()> {
        (self.before_store)(account)?;
        self.inner.store(service, account, secret)
    }
    fn get(&self, service: &str, account: &str) -> AppResult<Option<String>> {
        self.inner.get(service, account)
    }
    fn delete(&self, service: &str, account: &str) -> AppResult<()> {
        self.inner.delete(service, account)
    }
}

struct Bench {
    app: AppHandle,
    _dir: tempfile::TempDir,
}

impl Bench {
    fn new(edit: impl FnOnce(&mut lr_config::AppConfig)) -> Self {
        Self::with_keychain(edit, Arc::new(MockKeychain::new()))
    }

    fn with_keychain(
        edit: impl FnOnce(&mut lr_config::AppConfig),
        keychain: Arc<dyn KeychainStorage>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = lr_config::AppConfig::default();
        edit(&mut config);
        let clients = Arc::new(ClientManager::with_keychain(
            config.clients.clone(),
            keychain,
        ));
        let mut manager = ConfigManager::new(config, dir.path().join("settings.yaml"));
        let synced = clients.clone();
        manager.set_client_sync_callback(Arc::new(move |list| synced.sync_clients(list)));
        let app = AppHandle::new(tokio::runtime::Handle::current());
        app.manage(manager);
        app.manage(clients);
        app.manage(Arc::new(TokenStore::new()));
        app.manage(Arc::new(lr_providers::registry::ProviderRegistry::new()));
        Self { app, _dir: dir }
    }

    async fn run(&self, command: &str, args: Value) -> Result<Value, String> {
        crate::dispatch::dispatch(&self.app, command, args)
            .await
            .map(|json| serde_json::from_str(&json).unwrap())
            .map_err(|e| e.to_string())
    }

    fn config(&self) -> lr_config::AppConfig {
        self.app.state::<ConfigManager>().get()
    }

    fn edit(&self, edit: impl FnOnce(&mut lr_config::AppConfig)) {
        self.app.state::<ConfigManager>().update(edit).unwrap();
    }

    fn signs_in(&self, id: &str) -> bool {
        let clients = self.app.state::<Arc<ClientManager>>();
        clients.get_client(id).unwrap().enabled
    }
}

fn client(id: &str) -> Client {
    let mut client = Client::new_with_strategy(id.to_string(), "strat".to_string());
    client.id = id.to_string();
    client
}

fn reverse_client(id: &str, enabled: bool) -> Client {
    Client {
        enabled,
        llm_mode: LlmMode::ReverseProxy,
        reverse_proxy: Some(lr_config::ClientReverseProxy {
            listen_host: "127.0.0.1".into(),
            listen_port: 8080,
            upstream_url: "http://127.0.0.1:9".into(),
            provider_instance: None,
            paused: false,
        }),
        ..client(id)
    }
}

fn with_clients(clients: Vec<Client>) -> impl FnOnce(&mut lr_config::AppConfig) {
    move |config| {
        let mut strategy = lr_config::Strategy::new("s".into());
        strategy.id = "strat".into();
        config.strategies = vec![strategy];
        config.clients = clients;
    }
}

fn actions(entries: &[(&str, &str)]) -> Vec<CategoryActionEntry> {
    let entry = |(category, action): &(&str, &str)| CategoryActionEntry {
        category: category.to_string(),
        action: action.to_string(),
    };
    entries.iter().map(entry).collect()
}

// ---- Creating and cloning ----

#[tokio::test]
async fn a_client_that_cannot_be_created_leaves_nothing_behind() {
    let bench = Bench::new(with_clients(vec![reverse_client("first", true)]));
    let args = json!({
        "name": "Second", "llmMode": "reverse_proxy",
        "reverseProxy": reverse_client("x", true).reverse_proxy,
    });
    let error = bench.run("create_client", args).await.unwrap_err();
    assert!(error.contains("8080"), "{error}");
    let left = |bench: &Bench| {
        let config = bench.config();
        let clients = bench.app.state::<Arc<ClientManager>>().list_clients().len();
        (config.clients.len(), config.strategies.len(), clients)
    };
    assert_eq!(left(&bench), (1, 1, 1));

    // A client without a key is of no use either.
    let keychain = Arc::new(Hooked {
        inner: MockKeychain::new(),
        before_store: Box::new(|_| Err(AppError::Config("locked".into()))),
    });
    let bench = Bench::with_keychain(with_clients(vec![client("first")]), keychain);
    for (command, args) in [
        ("create_client", json!({ "name": "Second" })),
        ("clone_client", json!({ "clientId": "first" })),
        (
            "tray_menu_action",
            json!({ "id": "create_and_copy_api_key" }),
        ),
    ] {
        let error = bench.run(command, args).await.unwrap_err();
        assert!(error.contains("locked"), "{command}: {error}");
        assert_eq!(left(&bench), (1, 1, 1), "{command}");
    }
}

#[tokio::test]
async fn a_client_is_created_whole() {
    let bench = Bench::new(|_| {});
    let args = json!({
        "name": "Local", "llmMode": "reverse_proxy", "mcpMode": "off",
        "templateId": "some-app", "reverseProxy": reverse_client("x", true).reverse_proxy,
    });
    let created = bench.run("create_client", args).await.unwrap();
    assert_eq!(created[1]["reverse_proxy"]["listen_port"], 8080);
    let config = bench.config();
    assert_eq!(config.clients[0].llm_mode, LlmMode::ReverseProxy);
    assert_eq!(config.clients[0].mcp_mode, McpMode::Off);
    assert_eq!(config.clients[0].template_id.as_deref(), Some("some-app"));
}

/// The generic template wraps any server. Which provider that is shows in
/// its address only.
#[tokio::test]
async fn a_generic_wrapper_is_linked_to_the_server_at_its_port_or_to_none() {
    let provider = |name: &str, base_url: &str| {
        let mut provider = lr_config::ProviderConfig::default_ollama();
        provider.name = name.into();
        provider.provider_type = lr_config::ProviderType::Custom;
        provider.provider_config = Some(json!({ "base_url": base_url }));
        provider
    };
    let remote = provider("Gateway", "https://gw.example/v1");
    let local = provider("Local", "http://localhost:8000/v1");
    for (providers, linked) in [
        (vec![remote.clone()], None),
        (vec![remote, local], Some("Local")),
    ] {
        let bench = Bench::new(|config| config.providers = providers);
        let args =
            json!({ "name": "W", "llmMode": "reverse_proxy", "templateId": "reverse-custom" });
        let created = bench.run("create_client", args).await.unwrap();
        let binding = &created[1]["reverse_proxy"];
        assert_eq!(binding["listen_port"], 8000);
        assert_eq!(binding["provider_instance"].as_str(), linked);
    }
}

/// A listener the user stopped starts with the mode when that is chosen anew.
#[tokio::test]
async fn choosing_the_wrapper_mode_again_ends_the_pause() {
    let mut wrapper = reverse_client("w", true);
    wrapper.reverse_proxy.as_mut().unwrap().paused = true;
    let bench = Bench::new(with_clients(vec![wrapper]));
    let paused = |bench: &Bench| {
        let config = bench.config();
        config.clients[0].reverse_proxy.as_ref().unwrap().paused
    };
    for (mode, expected) in [
        ("reverse_proxy", true),
        ("gateway", true),
        ("reverse_proxy", false),
    ] {
        let args = json!({ "clientId": "w", "mode": mode });
        bench.run("set_client_llm_mode", args).await.unwrap();
        assert_eq!(paused(&bench), expected, "{mode}");
    }
}

#[test]
fn a_clone_keeps_the_privacy_policy_but_no_rights() {
    let mut source = client("source");
    source.security.privacy.local_only = true;
    source.security.privacy.no_retention = true;
    source.security.upstream_tools.max_tool_calls = Some(3);
    source.security.admin_mcp.manage = true;
    source.security.credential_expires_at = Some(chrono::Utc::now());
    source.security.review_idle_after_days = Some(5);
    let clone = cloned_client(
        &source,
        "clone".into(),
        "Clone".into(),
        "s".into(),
        "m".into(),
    );
    assert_eq!(clone.security.privacy, source.security.privacy);
    assert_eq!(
        clone.security.upstream_tools,
        source.security.upstream_tools
    );
    assert!(clone.security.admin_mcp.is_default());
    assert_eq!(clone.security.credential_expires_at, None);
    assert_eq!(clone.security.review_idle_after_days, None);
}

// ---- Access ----

#[tokio::test]
async fn a_refused_enable_leaves_the_client_disabled() {
    let clients = vec![reverse_client("on", true), reverse_client("off", false)];
    let bench = Bench::new(with_clients(clients));
    for (command, args) in [
        (
            "toggle_client_enabled",
            json!({ "clientId": "off", "enabled": true }),
        ),
        (
            "tray_menu_action",
            json!({ "id": "toggle_client_enabled_off" }),
        ),
    ] {
        let error = bench.run(command, args).await.unwrap_err();
        assert!(error.contains("8080"), "{command}: {error}");
        assert!(!bench.signs_in("off"), "{command}");
        assert!(!bench.config().clients[1].enabled, "{command}");
    }
}

#[tokio::test]
async fn disabling_a_client_ends_its_tokens_for_good() {
    let bench = Bench::new(with_clients(vec![client("a")]));
    let tokens = bench.app.state::<Arc<TokenStore>>();
    let set = |enabled: bool| json!({ "clientId": "a", "enabled": enabled });
    let tray = || json!({ "id": "toggle_client_enabled_a" });
    for (command, off, on) in [
        ("toggle_client_enabled", set(false), set(true)),
        ("tray_menu_action", tray(), tray()),
    ] {
        let (token, _) = tokens.generate_token("a".into()).unwrap();
        bench.run(command, off).await.unwrap();
        assert!(!bench.signs_in("a"), "{command}");
        bench.run(command, on).await.unwrap();
        assert!(bench.signs_in("a"), "{command}");
        assert_eq!(tokens.verify_token(&token), None, "{command}");
    }
}

#[tokio::test]
async fn rotating_a_key_ends_tokens_issued_up_to_that_moment() {
    let tokens = Arc::new(TokenStore::new());
    let issued = Arc::new(parking_lot::Mutex::new(None));
    let keychain = Hooked {
        inner: MockKeychain::new(),
        before_store: {
            let (tokens, issued) = (tokens.clone(), issued.clone());
            // The old key obtains a token just before it stops working.
            Box::new(move |account| {
                *issued.lock() = Some(tokens.generate_token(account.into())?.0);
                Ok(())
            })
        },
    };
    let bench = Bench::with_keychain(with_clients(vec![client("a")]), Arc::new(keychain));
    let app = &bench.app;
    rotate_client_secret(
        "a".into(),
        {
            let other = AppHandle::new(tokio::runtime::Handle::current());
            other.manage(tokens.clone());
            other.command_state("rotate").unwrap()
        },
        app.state(),
        app.state(),
        app.state(),
        app.clone(),
    )
    .await
    .unwrap();
    let token = issued.lock().take().expect("a token was issued");
    assert_eq!(tokens.verify_token(&token), None);
}

#[tokio::test]
async fn the_tray_ticks_what_the_client_may_use() {
    let bench = Bench::new(with_clients(vec![Client {
        llm_mode: LlmMode::Off,
        mcp_mode: McpMode::Gateway,
        ..client("a")
    }]));
    let servers = Arc::new(lr_mcp::McpServerManager::new());
    for id in ["one", "two"] {
        servers.add_config(
            serde_json::from_value(json!({
                "id": id, "name": id, "transport": "http_sse", "enabled": true,
                "transport_config": { "type": "http_sse", "url": "http://127.0.0.1:9" },
                "created_at": "2026-01-01T00:00:00Z",
            }))
            .unwrap(),
        );
    }
    bench.app.manage(servers);
    let root = tempfile::tempdir().unwrap();
    let sources = ["pdf", "docx"].map(|name| {
        let source = root.path().join(name);
        std::fs::create_dir(&source).unwrap();
        let text = format!("---\nname: {name}\ndescription: d\n---\n");
        std::fs::write(source.join("SKILL.md"), text).unwrap();
        source.to_string_lossy().into_owned()
    });
    let skills = lr_skills::SkillManager::with_extraction_root(root.path().join("extracted"));
    skills.initial_scan(&sources, &[]);
    bench.app.manage(Arc::new(skills));
    let ticked = || {
        let menu = crate::control::tray_menu::build_tray_menu(&bench.app, false);
        let menu = serde_json::to_string(&menu).unwrap();
        ["one", "two", "pdf", "docx"].map(|name| menu.contains(&format!("✓  {name}")))
    };
    bench.edit(|config| {
        let permissions = &mut config.clients[0].mcp_permissions;
        permissions.global = PermissionState::Ask;
        permissions.servers = [("two".to_string(), PermissionState::Off)].into();
        let permissions = &mut config.clients[0].skills_permissions;
        permissions.global = PermissionState::Off;
        permissions.sources = [(sources[0].clone(), PermissionState::Ask)].into();
    });
    assert_eq!(ticked(), [true, false, true, false]);
    for id in [
        "toggle_mcp_a_one",
        "toggle_mcp_a_two",
        "toggle_skill_a_pdf",
        "toggle_skill_a_docx",
    ] {
        bench
            .run("tray_menu_action", json!({ "id": id }))
            .await
            .unwrap();
    }
    assert_eq!(ticked(), [false, true, false, true]);
}

// ---- Pending approvals ----

#[derive(Default)]
struct Trackers {
    model: lr_server::state::ModelApprovalTracker,
    guardrail: lr_server::state::GuardrailApprovalTracker,
    denial: lr_server::state::GuardrailDenialTracker,
    free_tier: lr_server::state::FreeTierApprovalTracker,
    auto_router: lr_server::state::AutoRouterApprovalTracker,
}

struct Held {
    firewall: FirewallManager,
    trackers: Trackers,
    waiting: BTreeMap<String, oneshot::Receiver<FirewallApprovalResponse>>,
}

impl Held {
    fn new() -> Self {
        Self {
            firewall: FirewallManager::new(60),
            trackers: Trackers::default(),
            waiting: BTreeMap::new(),
        }
    }

    fn add(&mut self, tool: &str, server: &str, arguments: Value) {
        self.insert(tool, server, arguments, None);
    }

    fn add_guardrail(&mut self) {
        self.insert("m", "p", Value::Null, Some(flagged()));
    }

    fn insert(
        &mut self,
        tool: &str,
        server: &str,
        arguments: Value,
        guardrail_details: Option<GuardrailApprovalDetails>,
    ) {
        let (sender, receiver) = oneshot::channel();
        self.waiting.insert(server.into(), receiver);
        self.firewall.insert_pending(
            server.into(),
            FirewallApprovalSession {
                request_id: server.into(),
                client_id: "a".into(),
                client_name: "a".into(),
                tool_name: tool.into(),
                server_name: server.into(),
                arguments_preview: "{}".into(),
                full_arguments: Some(arguments),
                response_sender: Some(sender),
                created_at: std::time::Instant::now(),
                timeout_seconds: 60,
                is_model_request: false,
                is_guardrail_request: guardrail_details.is_some(),
                is_free_tier_fallback: false,
                is_auto_router_request: false,
                is_mcp_via_llm_request: false,
                is_secret_scan_request: false,
                is_notify_only: false,
                guardrail_details,
                secret_scan_details: None,
                is_push_event_request: false,
                push_event_details: None,
                request_preview: None,
                mcp_item: None,
                password_unlock: None,
                password_use: None,
                password_write: None,
            },
        );
    }

    /// Re-evaluate with this client and guardrail list, and return what was
    /// decided about the request on `server`.
    fn decided(
        &mut self,
        client: &Client,
        global: &[CategoryActionEntry],
        server: &str,
    ) -> Option<FirewallApprovalAction> {
        let mut config = lr_config::AppConfig::default();
        with_clients(vec![client.clone()])(&mut config);
        config.guardrails.category_actions = global.to_vec();
        let config = ConfigManager::new(config, "unused".into());
        let trackers = &self.trackers;
        reevaluate_pending_approvals(
            &AppHandle::new(tokio::runtime::Handle::current()),
            &self.firewall,
            &config,
            &trackers.model,
            &trackers.guardrail,
            &trackers.denial,
            &trackers.free_tier,
            &trackers.auto_router,
        );
        let answer = self.waiting.get_mut(server).unwrap().try_recv().ok()?;
        Some(answer.action)
    }
}

fn flagged() -> GuardrailApprovalDetails {
    GuardrailApprovalDetails {
        verdicts: vec![],
        actions_required: vec![
            json!({ "category": "violence" }),
            json!({ "category": { "custom": "guardrail_error" } }),
        ],
        total_duration_ms: 0,
        scan_direction: "request".into(),
        flagged_text: String::new(),
    }
}

#[tokio::test]
async fn a_guardrail_request_waits_while_the_global_rules_ask() {
    let ask = actions(&[("__global", "ask")]);
    let mut a = client("a");
    let mut held = Held::new();
    held.add_guardrail();
    assert_eq!(held.decided(&a, &ask, "p"), None);
    a.guardrails.category_actions = Some(vec![]);
    assert_eq!(held.decided(&a, &ask, "p"), None);
    a.guardrails.category_actions = Some(actions(&[("violence", "allow")]));
    assert_eq!(held.decided(&a, &ask, "p"), None);

    // Its own rules allow everything.
    a.guardrails.category_actions = Some(actions(&[("__global", "allow")]));
    assert_eq!(
        held.decided(&a, &ask, "p"),
        Some(FirewallApprovalAction::AllowOnce)
    );

    // "Deny for 1 hour" on one request denies the next.
    a.guardrails.category_actions = None;
    held.add_guardrail();
    held.trackers.denial.add_1_hour_denial("a");
    assert_eq!(
        held.decided(&a, &ask, "p"),
        Some(FirewallApprovalAction::Deny)
    );
}

#[tokio::test]
async fn tools_of_localrouter_follow_their_own_permission() {
    type Set = fn(&mut Client, PermissionState);
    let own: [(&str, &str, InterceptCategory, Set); 3] = [
        (
            "_coding_agents",
            "AgentStart",
            InterceptCategory::CodingAgent,
            |client, state| client.coding_agent_permission = state,
        ),
        (
            "_marketplace",
            "marketplace__install",
            InterceptCategory::Marketplace,
            |client, state| client.marketplace_permission = state,
        ),
        (
            "_skills",
            "SkillRead",
            InterceptCategory::Skill,
            |client, state| {
                let key = "pdf__SkillRead".to_string();
                client.skills_permissions.tools.insert(key, state);
            },
        ),
    ];
    for (server, tool, category, set) in own {
        let mut a = client("a");
        let mut held = Held::new();
        held.add(tool, server, json!({ "name": "pdf" }));
        set(&mut a, PermissionState::Ask);
        for mcp in [
            PermissionState::Allow,
            PermissionState::Off,
            PermissionState::Ask,
        ] {
            a.mcp_permissions.global = mcp;
            assert_eq!(held.decided(&a, &[], server), None, "{server}");
        }

        // An intercept keeps even an allowed one.
        set(&mut a, PermissionState::Allow);
        held.firewall.set_intercept_rule(Some(InterceptRule {
            categories: vec![category],
            client_ids: vec![],
        }));
        assert_eq!(held.decided(&a, &[], server), None, "{server}");
        held.firewall.set_intercept_rule(None);
        // Each marketplace install is for the user to answer.
        let allowed = (server != "_marketplace").then_some(FirewallApprovalAction::AllowOnce);
        assert_eq!(held.decided(&a, &[], server), allowed, "{server}");

        held.add(tool, server, json!({ "name": "pdf" }));
        set(&mut a, PermissionState::Off);
        a.mcp_permissions.global = PermissionState::Allow;
        assert_eq!(
            held.decided(&a, &[], server),
            Some(FirewallApprovalAction::Deny),
            "{server}"
        );
    }

    // A search in the marketplace is not asked about, only intercepted.
    let mut a = client("a");
    a.marketplace_permission = PermissionState::Ask;
    let mut held = Held::new();
    let search = lr_config::MarketplaceConfig::default().search_tool_name;
    held.add(&search, "_marketplace", json!({}));
    held.firewall.set_intercept_rule(Some(InterceptRule {
        categories: vec![InterceptCategory::Marketplace],
        client_ids: vec![],
    }));
    assert_eq!(held.decided(&a, &[], "_marketplace"), None);
    held.firewall.set_intercept_rule(None);
    assert_eq!(
        held.decided(&a, &[], "_marketplace"),
        Some(FirewallApprovalAction::AllowOnce)
    );

    // Nothing is known about these.
    let mut a = client("a");
    a.mcp_permissions.global = PermissionState::Allow;
    a.skills_permissions.global = PermissionState::Allow;
    let mut held = Held::new();
    held.add("SkillRead", "_skills", json!({}));
    held.add("x", "_something_new", json!({}));
    assert_eq!(held.decided(&a, &[], "_skills"), None);
    assert_eq!(held.decided(&a, &[], "_something_new"), None);
}

#[tokio::test]
async fn a_tool_name_may_contain_two_underscores() {
    let mut a = client("a");
    a.mcp_permissions
        .servers
        .insert("uuid".into(), PermissionState::Allow);
    a.mcp_permissions
        .tools
        .insert("uuid__github__delete_repo".into(), PermissionState::Ask);
    let mut held = Held::new();
    held.add("gw__github__delete_repo", "uuid", json!({}));
    assert_eq!(held.decided(&a, &[], "uuid"), None);

    let info = held.firewall.list_pending().remove(0);
    apply_tool_permission_to_client(&mut a, &info, PermissionState::Off);
    let resolve = |tool: &str| a.mcp_permissions.resolve_tool("uuid", tool);
    assert_eq!(resolve("github__delete_repo"), PermissionState::Off);
    assert_eq!(resolve("github"), PermissionState::Allow);
    assert_eq!(
        held.decided(&a, &[], "uuid"),
        Some(FirewallApprovalAction::Deny)
    );
}

#[test]
fn allowing_everything_for_a_client_overrides_every_global_rule() {
    let config = lr_config::AppConfig {
        guardrails: lr_config::GuardrailsConfig {
            category_actions: actions(&[
                ("__global", "ask"),
                ("violence", "block"),
                ("__model:llama_guard", "ask"),
            ]),
            ..Default::default()
        },
        ..Default::default()
    };
    for own in [None, Some(actions(&[("violence", "block"), ("x", "ask")]))] {
        let mut a = client("a");
        a.guardrails.category_actions = own;
        assert!(guardrails_active_for(&a, &config));
        allow_all_guardrails(&mut a, &config.guardrails.category_actions);
        assert!(!guardrails_active_for(&a, &config));
        assert_eq!(a.guardrails.category_actions.unwrap().len(), 3);
    }
}

#[test]
fn flagged_categories_are_set_without_touching_others() {
    let mut a = client("a");
    a.guardrails.category_actions = Some(actions(&[("violence", "ask"), ("hate", "allow")]));
    set_flagged_categories(&mut a, &flagged(), "block");
    assert_eq!(
        a.guardrails.category_actions.unwrap(),
        actions(&[
            ("violence", "block"),
            ("hate", "allow"),
            ("guardrail_error", "block")
        ])
    );
}
