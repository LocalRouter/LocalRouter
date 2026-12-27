//! What changed settings of providers, MCP servers and wrappers do in the
//! running core, and what of them is saved.

mod common;

use std::net::TcpListener;
use std::sync::Arc;

use common::{call, free_port, new_home, Home};
use lr_api_keys::keychain_trait::KeychainStorage;
use lr_config::{AppConfig, ConfigManager};
use lr_core::launcher::reverse_proxy::ReverseProxyService;
use lr_core::{dispatch, Core};
use lr_mcp::McpServerManager;
use lr_providers::registry::ProviderRegistry;
use serde_json::{json, Value};
use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

fn refused(core: &Core, name: &str, args: Value) -> String {
    let app = core.handle();
    let result = app.runtime().block_on(dispatch::dispatch(app, name, args));
    result.expect_err(name).to_string()
}

/// What the settings file says, which is what the next start sees.
fn saved(home: &Home) -> AppConfig {
    serde_yaml::from_slice(&std::fs::read(home.dir.join("settings.yaml")).unwrap()).unwrap()
}

fn saved_provider(home: &Home, name: &str) -> lr_config::ProviderConfig {
    let provider = |p: &lr_config::ProviderConfig| p.name == name;
    saved(home).providers.into_iter().find(provider).unwrap()
}

fn add_provider(core: &Core, name: &str, base_url: &str) {
    let config = json!({
        "base_url": base_url, "api_key": "key-1", "custom_headers": "X-Team: a",
    });
    call(
        core,
        "create_provider_instance",
        json!({ "instanceName": name, "providerType": "openai_compatible", "config": config }),
    );
}

/// What the running provider was made from.
fn running_provider(core: &Core, name: &str) -> Value {
    call(core, "get_provider_config", json!({ "instanceName": name }))
}

fn providers_keep_their_secrets(core: &Core, home: &Home) {
    let update = |config: Value| {
        call(
            core,
            "update_provider_instance",
            json!({ "instanceName": "Kept", "providerType": "openai_compatible", "config": config }),
        );
        running_provider(core, "Kept")
    };
    add_provider(core, "Kept", "http://127.0.0.1:9/v1");

    let running = update(json!({ "base_url": "http://127.0.0.1:10/v1" }));
    assert_eq!(running["base_url"], "http://127.0.0.1:10/v1");
    assert_eq!(running["api_key"], "key-1");
    assert_eq!(running["custom_headers"], "X-Team: a");

    let running = update(json!({
        "base_url": "http://127.0.0.1:10/v1", "api_key": "", "custom_headers": "",
    }));
    assert_eq!(running["api_key"], "key-1");
    assert_eq!(running["custom_headers"], "");
    let running = update(json!({ "base_url": "http://127.0.0.1:10/v1", "api_key": "key-2" }));
    assert_eq!(running["api_key"], "key-2");
    assert_eq!(running.get("custom_headers"), None);

    let file = std::fs::read_to_string(home.dir.join("settings.yaml")).unwrap();
    assert!(!file.contains("key-1") && !file.contains("key-2") && !file.contains("X-Team"));
}

fn a_clone_is_as_enabled_as_its_source(core: &Core, home: &Home) {
    add_provider(core, "Off", "http://127.0.0.1:9/v1");
    call(
        core,
        "set_provider_enabled",
        json!({ "instanceName": "Off", "enabled": false }),
    );
    call(
        core,
        "clone_provider_instance",
        json!({ "instanceName": "Off" }),
    );
    let registry = core.handle().state::<Arc<ProviderRegistry>>();
    assert_eq!(registry.is_provider_enabled("Clone of Off"), Some(false));
    assert!(!saved_provider(home, "Clone of Off").enabled);
    assert_eq!(running_provider(core, "Clone of Off")["api_key"], "key-1");

    // One engine on this machine, one provider for it.
    let config = json!({ "base_url": "http://127.0.0.1:9" });
    call(
        core,
        "create_provider_instance",
        json!({ "instanceName": "Ollama", "providerType": "ollama", "config": config }),
    );
    let count = saved(home).providers.len();
    let error = refused(
        core,
        "clone_provider_instance",
        json!({ "instanceName": "Ollama" }),
    );
    assert!(error.contains("added once"), "{error}");
    assert_eq!(saved(home).providers.len(), count);
}

fn a_new_name_reaches_what_uses_the_provider(core: &Core, home: &Home) {
    add_provider(core, "Paid", "http://127.0.0.1:9/v1");
    let config = core.handle().state::<ConfigManager>();
    config
        .update(|cfg| {
            let mut strategy = lr_config::Strategy::new("Blocks".into());
            let permissions = &mut strategy.model_permissions;
            permissions
                .providers
                .insert("Paid".into(), lr_config::PermissionState::Off);
            cfg.strategies.push(strategy);
            cfg.model_cache
                .provider_ttl_overrides
                .insert("Paid".into(), 7);
        })
        .unwrap();
    let rename = |to: &str| json!({ "instanceName": "Paid", "newName": to });

    // Route snapshots do not hold a name like that: nothing changes.
    config
        .update(|cfg| {
            let strategy = cfg.strategies.last_mut().unwrap();
            let auto = strategy.auto_config.as_mut().unwrap();
            strategy.route_versions.draft = Some((&*auto).into());
            let draft = strategy.route_versions.draft.as_mut().unwrap();
            draft.prioritized_models = vec![("Paid".into(), "m".into())];
        })
        .unwrap();
    refused(core, "rename_provider_instance", rename(&"x".repeat(200)));
    assert_eq!(running_provider(core, "Paid")["api_key"], "key-1");

    call(core, "rename_provider_instance", rename("Costly one"));
    let saved = saved(home);
    let permissions = &saved.strategies.last().unwrap().model_permissions;
    assert_eq!(
        permissions.resolve_model("Costly one", "m"),
        lr_config::PermissionState::Off
    );
    assert_eq!(saved.model_cache.provider_ttl_overrides["Costly one"], 7);
    assert!(!serde_json::to_string(&saved).unwrap().contains("Paid"));
    assert_eq!(running_provider(core, "Costly one")["api_key"], "key-1");
}

fn the_periodic_health_check_switch_is_saved(core: &Core, home: &Home) {
    let before = saved(home).health_check.periodic_enabled;
    for enabled in [!before, before] {
        call(
            core,
            "set_periodic_health_enabled",
            json!({ "enabled": enabled }),
        );
        assert_eq!(saved(home).health_check.periodic_enabled, enabled);
    }
}

/// A wrapper on `listen` in front of a server on `upstream`.
fn add_wrapper(core: &Core, name: &str, listen: u16, upstream: u16, provider: &str) -> Value {
    let client = json!({
        "name": name, "llmMode": "reverse_proxy", "mcpMode": "off", "templateId": "reverse-custom",
        "reverseProxy": {
            "listen_host": "127.0.0.1", "listen_port": listen,
            "upstream_url": format!("http://127.0.0.1:{upstream}"), "provider_instance": provider,
        },
    });
    let client = call(core, "create_client", client);
    json!({ "clientId": client[1]["id"] })
}

fn a_stopped_wrapper_stays_stopped(core: &Core, home: &Home) {
    let app = core.handle();
    let service = app.state::<Arc<ReverseProxyService>>();
    let sync = || app.runtime().block_on(service.sync());
    let (listen, upstream) = (free_port(), free_port());
    add_provider(core, "Wrapped", &format!("http://127.0.0.1:{listen}/v1"));
    let client = add_wrapper(core, "Wrapper", listen, upstream, "Wrapped");
    let id = client["clientId"].as_str().unwrap();
    let address = || saved_provider(home, "Wrapped").provider_config.unwrap()["base_url"].clone();
    let at = |port: u16| json!(format!("http://127.0.0.1:{port}/v1"));

    // The provider entry goes along, with its secrets.
    let state = call(core, "start_client_reverse_proxy", client.clone());
    assert_eq!(state["running"], true);
    let running = running_provider(core, "Wrapped");
    assert_eq!(running["base_url"], at(upstream));
    assert_eq!(running["api_key"], "key-1");
    assert_eq!(running["custom_headers"], "X-Team: a");
    assert_eq!(address(), at(upstream));

    let state = call(core, "stop_client_reverse_proxy", client.clone());
    assert_eq!(state["running"], false);
    sync();
    assert!(!service.state_for(id).running);
    let ports = json!({
        "clientId": id, "listenPort": listen, "upstreamUrl": format!("http://127.0.0.1:{upstream}"),
    });
    call(core, "set_client_reverse_proxy_config", ports);
    assert!(!service.state_for(id).running);
    drop(TcpListener::bind(("127.0.0.1", listen)).unwrap());

    call(core, "start_client_reverse_proxy", client.clone());
    sync();
    assert!(service.state_for(id).running);

    // Undone, it also stays so at the next start.
    call(core, "unconfigure_client_reverse_proxy", client.clone());
    assert_eq!(address(), at(listen));
    let registry = app.state::<Arc<ProviderRegistry>>();
    app.runtime()
        .block_on(service.restore_at_startup(&registry));
    let state = service.state_for(id);
    assert!(!state.running && state.error.is_none());
    assert_eq!(address(), at(listen));
}

/// A client can be linked to a provider that is not what it wraps.
fn a_wrapper_leaves_other_providers_alone(core: &Core, home: &Home) {
    add_provider(core, "Remote", "https://gw.example/v1");
    let client = add_wrapper(core, "Generic", free_port(), free_port(), "Remote");
    for command in [
        "start_client_reverse_proxy",
        "configure_client_reverse_proxy",
        "unconfigure_client_reverse_proxy",
    ] {
        call(core, command, client.clone());
        let running = running_provider(core, "Remote");
        assert_eq!(running["base_url"], "https://gw.example/v1", "{command}");
        let saved = saved_provider(home, "Remote").provider_config.unwrap();
        assert_eq!(saved["base_url"], "https://gw.example/v1", "{command}");
    }
    let setup = call(core, "get_client_reverse_proxy_setup", client);
    assert_eq!(setup["provider_instance"], Value::Null);
}

/// An MCP server with one tool that only answers to `token`.
async fn mcp_server(tool: &str, token: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(matchers::method("GET"))
        .respond_with(ResponseTemplate::new(405))
        .mount(&server)
        .await;
    for (method, result) in [
        (
            "initialize",
            json!({
                "protocolVersion": "2025-11-25", "capabilities": { "tools": {} },
                "serverInfo": { "name": "fixture", "version": "1" },
            }),
        ),
        (
            "tools/list",
            json!({ "tools": [{ "name": tool, "inputSchema": { "type": "object" } }] }),
        ),
    ] {
        let answer = move |request: &wiremock::Request| {
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            let answer = json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
            ResponseTemplate::new(200).set_body_json(answer)
        };
        Mock::given(matchers::body_partial_json(json!({ "method": method })))
            .and(matchers::header(
                "authorization",
                format!("Bearer {token}").as_str(),
            ))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    server
}

fn an_mcp_server_ends_with_its_settings(core: &Core) {
    let app = core.handle();
    let manager = app.state::<Arc<McpServerManager>>();
    let [first, second] = ["first", "second"].map(|tool| {
        let start = mcp_server(tool, "token-1");
        app.runtime().block_on(start)
    });
    let transport =
        |server: &MockServer| json!({ "type": "http_sse", "url": server.uri(), "headers": {} });
    let bearer = |token: &str| json!({ "type": "bearer_token", "token": token });
    let created = call(
        core,
        "create_mcp_server",
        json!({
            "name": "Files", "transport": "sse", "transportConfig": transport(&first),
            "authConfig": bearer("token-1"),
        }),
    );
    let id = created["id"].as_str().unwrap();
    let tools = || {
        let listed = call(
            core,
            "get_mcp_server_capabilities",
            json!({ "serverId": id }),
        );
        assert!(manager.is_running(id));
        listed["tools"][0]["name"].clone()
    };
    let update = |updates: Value| {
        call(
            core,
            "update_mcp_server",
            json!({ "serverId": id, "updates": updates }),
        );
        assert!(!manager.is_running(id));
    };

    assert_eq!(tools(), "first");
    update(json!({ "transport_config": transport(&second) }));
    assert_eq!(tools(), "second");
    update(json!({ "auth_config": bearer("token-1") }));

    assert_eq!(tools(), "second");
    let enable = |enabled: bool| {
        call(
            core,
            "toggle_mcp_server_enabled",
            json!({ "serverId": id, "enabled": enabled }),
        );
    };
    enable(false);
    assert!(!manager.is_running(id));
    enable(true);
    assert_eq!(tools(), "second");

    // Tokens of a sign-in end with it, and with the server.
    let keychain = lr_api_keys::CachedKeychain::auto().unwrap();
    let sign_in = |present: bool| {
        for account in ["access_token", "refresh_token", "issuer"] {
            let (service, account) = ("LocalRouter-McpServerTokens", format!("{id}_{account}"));
            if present {
                keychain.store(service, &account, "signed-in").unwrap();
            } else {
                let keychain = lr_api_keys::CachedKeychain::auto().unwrap();
                assert_eq!(keychain.get(service, &account).unwrap(), None, "{account}");
            }
        }
    };
    let browser = json!({ "type": "oauth_browser", "client_id": "c", "scopes": [] });
    update(json!({ "auth_config": browser }));
    sign_in(true);
    update(json!({ "auth_config": bearer("token-1") }));
    sign_in(false);
    sign_in(true);

    // Nothing it signed in with is left of a deleted server.
    let account = lr_config::mcp_bearer_token_account(id);
    let token = |account: &str| {
        let service = lr_config::MCP_KEYRING_SERVICE;
        lr_api_keys::CachedKeychain::auto()
            .unwrap()
            .get(service, account)
            .unwrap()
    };
    assert_eq!(token(&account).as_deref(), Some("token-1"));
    keychain
        .store(lr_config::MCP_KEYRING_SERVICE, "other", "kept")
        .unwrap();
    call(core, "delete_mcp_server", json!({ "serverId": id }));
    assert!(!manager.is_running(id));
    assert_eq!(token(&account), None);
    sign_in(false);
    assert_eq!(token("other").as_deref(), Some("kept"));
}

#[test]
fn settings_apply_to_what_runs_and_are_saved() {
    let home = new_home(|_| {});
    let core = Core::start(Default::default()).unwrap();
    providers_keep_their_secrets(&core, &home);
    a_clone_is_as_enabled_as_its_source(&core, &home);
    a_new_name_reaches_what_uses_the_provider(&core, &home);
    the_periodic_health_check_switch_is_saved(&core, &home);
    a_stopped_wrapper_stays_stopped(&core, &home);
    a_wrapper_leaves_other_providers_alone(&core, &home);
    an_mcp_server_ends_with_its_settings(&core);
    core.shutdown();
}
