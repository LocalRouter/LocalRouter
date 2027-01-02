use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) const CONFIG_VERSION: u32 = 35;

/// Keyring service name for provider API keys
pub const PROVIDER_KEYRING_SERVICE: &str = "LocalRouter-Providers";

/// Account of [`PROVIDER_KEYRING_SERVICE`] that holds a provider's custom HTTP
/// headers.
pub fn provider_headers_account(provider_name: &str) -> String {
    format!("{provider_name}:custom_headers")
}

/// Keyring service name for MCP server secrets
pub const MCP_KEYRING_SERVICE: &str = "LocalRouter-McpServers";

/// Keyring account holding an MCP server's bearer token.
pub fn mcp_bearer_token_account(server_id: &str) -> String {
    format!("{server_id}_bearer_token")
}

/// `token_ref` of bearer tokens from marketplace installs before 0.0.155,
/// which stored the token under the bare server id instead of
/// [`mcp_bearer_token_account`].
pub const LEGACY_PENDING_BEARER_TOKEN_REF: &str = "pending";

/// Keyring service name for client secrets
pub const CLIENT_KEYRING_SERVICE: &str = "LocalRouter-Clients";

/// Keyring service name for OAuth client secrets
pub const OAUTH_CLIENT_KEYRING_SERVICE: &str = "LocalRouter-OAuthClients";

/// Suffix for auto-generated client strategy names
pub const CLIENT_STRATEGY_NAME_SUFFIX: &str = "'s strategy";

/// Generate a strategy name for a client
pub fn client_strategy_name(client_name: &str) -> String {
    format!("{}{}", client_name, CLIENT_STRATEGY_NAME_SUFFIX)
}

/// Convert a string to a filesystem-safe slug.
/// "This is My Client!" → "this-is-my-client"
pub fn slugify(name: &str) -> String {
    let mut result = String::new();
    let mut last_was_hyphen = true; // trim leading hyphens
    for c in name.chars() {
        if c.is_alphanumeric() {
            result.push(c.to_ascii_lowercase());
            last_was_hyphen = false;
        } else if !last_was_hyphen {
            result.push('-');
            last_was_hyphen = true;
        }
    }
    if result.ends_with('-') {
        result.pop();
    }
    result
}

/// Generate a unique memory folder slug, appending `-2`, `-3`, etc. if needed.
pub fn unique_memory_folder(name: &str, existing: &[String]) -> String {
    let base = slugify(name);
    let base = if base.is_empty() {
        "unnamed".to_string()
    } else {
        base
    };
    if !existing.contains(&base) {
        return base;
    }
    let mut n = 2;
    loop {
        let candidate = format!("{}-{}", base, n);
        if !existing.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The prefix the gateway gives an MCP server's tools, from the server's name.
///
/// - "My MCP Server" → "my-mcp-server"
/// - "GitHub  API" → "github-api"
///
/// Only ASCII letters and digits count: LLM APIs take no others in tool names.
pub fn mcp_server_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_was_separator = true; // avoid leading dash
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_was_separator = false;
        } else if !last_was_separator {
            slug.push('-');
            last_was_separator = true;
        }
    }
    // trim trailing dash
    if slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// `name`, or `name` with a number if its [`mcp_server_slug`] is empty or that
/// of one of `others`: servers with the same slug would offer their tools
/// under the same names, and only one of them would get the calls.
pub fn unique_mcp_server_name<'a>(name: &str, others: impl IntoIterator<Item = &'a str>) -> String {
    let taken: Vec<String> = others.into_iter().map(mcp_server_slug).collect();
    let is_free = |name: &String| {
        let slug = mcp_server_slug(name);
        !slug.is_empty() && !taken.contains(&slug)
    };
    let name = name.trim().to_string();
    if is_free(&name) {
        return name;
    }
    let nothing_left = mcp_server_slug(&name).is_empty();
    let numbered = |n: usize| {
        if nothing_left {
            format!("{name} (mcp-{n})").trim_start().to_string()
        } else {
            format!("{name} ({n})")
        }
    };
    let first = if nothing_left { 1 } else { 2 };
    (first..)
        .map(numbered)
        .find(is_free)
        .expect("some number is free")
}

/// Time window for rate limits
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitTimeWindow {
    Minute,
    Hour,
    Day,
}

impl RateLimitTimeWindow {
    pub fn to_seconds(self) -> i64 {
        match self {
            RateLimitTimeWindow::Minute => 60,
            RateLimitTimeWindow::Hour => 3600,
            RateLimitTimeWindow::Day => 86400,
        }
    }
}

/// Rate limit configuration for strategies
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StrategyRateLimit {
    pub limit_type: RateLimitType,
    pub value: f64,
    pub time_window: RateLimitTimeWindow,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Available models selection configuration
///
/// Determines which models are allowed for a strategy. The selection is evaluated in order:
/// 1. If `selected_all` is true, all models are allowed (including future ones)
/// 2. Otherwise, check if provider is in `selected_providers`
/// 3. Otherwise, check if specific model is in `selected_models`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AvailableModelsSelection {
    /// If true, all models are allowed (including future models from new providers)
    #[serde(default = "default_selected_all")]
    pub selected_all: bool,
    /// Providers where ALL models are selected (including future models from that provider)
    #[serde(default)]
    pub selected_providers: Vec<String>,
    /// Individual models selected as (provider, model) pairs
    #[serde(default)]
    pub selected_models: Vec<(String, String)>,
}

fn default_selected_all() -> bool {
    true
}

impl Default for AvailableModelsSelection {
    fn default() -> Self {
        Self::all()
    }
}

impl AvailableModelsSelection {
    /// Create a selection that allows all models
    pub fn all() -> Self {
        Self {
            selected_all: true,
            selected_providers: vec![],
            selected_models: vec![],
        }
    }

    /// Create a selection that allows no models (empty selection)
    pub fn none() -> Self {
        Self {
            selected_all: false,
            selected_providers: vec![],
            selected_models: vec![],
        }
    }

    /// Check if a model is allowed by this selection
    ///
    /// Returns true if:
    /// 1. `selected_all` is true, OR
    /// 2. The provider is in `selected_providers`, OR
    /// 3. The specific (provider, model) pair is in `selected_models`
    pub fn is_model_allowed(&self, provider_name: &str, model_id: &str) -> bool {
        // If all models are selected, everything is allowed
        if self.selected_all {
            return true;
        }

        // Check if the provider is in the selected_providers list
        if self
            .selected_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(provider_name))
        {
            return true;
        }

        // Check if the specific (provider, model) pair is in selected_models
        self.selected_models
            .iter()
            .any(|(p, m)| p.eq_ignore_ascii_case(provider_name) && m.eq_ignore_ascii_case(model_id))
    }
}

/// MCP filesystem root configuration
///
/// Represents a directory boundary for MCP servers.
/// Note: Roots are advisory only, not enforced as a security boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RootConfig {
    /// File URI (must use file:// scheme)
    pub uri: String,

    /// Optional display name for the root
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Whether this root is enabled
    #[serde(default = "default_root_enabled")]
    pub enabled: bool,
}

fn default_root_enabled() -> bool {
    true
}

/// Auto model configuration for localrouter/auto virtual model
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoModelConfig {
    /// Permission state for auto-routing (Allow/Ask/Off)
    #[serde(default)]
    pub permission: PermissionState,
    /// Backward-compat: old `enabled` bool → migrated to `permission` in v18
    #[serde(default, skip_serializing)]
    pub enabled: Option<bool>,
    /// Custom model name for the auto router (default: "localrouter/auto")
    #[serde(
        default = "default_auto_model_name",
        deserialize_with = "deserialize_auto_model_name"
    )]
    pub model_name: String,
    /// Prioritized models list (in order) for fallback
    pub prioritized_models: Vec<(String, String)>,
    /// Available models (out of rotation)
    #[serde(default)]
    pub available_models: Vec<(String, String)>,
    /// User-defined model routing policy (legacy strong/weak configs migrate on read).
    #[serde(
        default,
        alias = "routellm_config",
        skip_serializing_if = "Option::is_none"
    )]
    pub routing_policy: Option<crate::RoutingPolicy>,
    #[serde(
        default,
        skip_serializing_if = "crate::AdaptiveRoutingConfig::is_default"
    )]
    pub adaptive_routing: crate::AdaptiveRoutingConfig,
    #[serde(
        default,
        skip_serializing_if = "crate::SessionRoutingConfig::is_default"
    )]
    pub session_routing: crate::SessionRoutingConfig,
}

impl Default for AutoModelConfig {
    fn default() -> Self {
        Self {
            permission: PermissionState::default(),
            enabled: None,
            model_name: default_auto_model_name(),
            prioritized_models: Vec::new(),
            available_models: Vec::new(),
            routing_policy: None,
            adaptive_routing: Default::default(),
            session_routing: Default::default(),
        }
    }
}

impl AutoModelConfig {
    /// Whether every chat request has at least one candidate model, so the
    /// auto model may be listed and accepted. Each request ends with the
    /// policy's default route and then the priority list, so an enabled policy
    /// stands in for an empty priority list only when its default route names
    /// models of its own. Models on other routes are reached only when chosen,
    /// so they cannot keep fallback requests from failing.
    pub fn has_chat_candidates(&self) -> bool {
        !self.prioritized_models.is_empty()
            || self
                .routing_policy
                .as_ref()
                .is_some_and(|policy| policy.enabled && !policy.default_route_models().is_empty())
    }

    /// Migrate the old `enabled` bool field into `permission` if present.
    /// Called during config migration v18.
    pub fn migrate_enabled_field(&mut self) {
        if let Some(was_enabled) = self.enabled.take() {
            if self.permission == PermissionState::Off {
                self.permission = if was_enabled {
                    PermissionState::Allow
                } else {
                    PermissionState::Off
                };
            }
        }
    }
}

fn default_auto_model_name() -> String {
    "auto".to_string()
}

fn deserialize_auto_model_name<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let s = String::deserialize(deserializer)?;
    Ok(if s.is_empty() || s == "localrouter/auto" {
        default_auto_model_name()
    } else {
        s
    })
}

/// Routing strategy configuration (separate from clients)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Strategy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_profile: Option<crate::RoutingProfileBinding>,
    #[serde(default, skip_serializing_if = "crate::NamedRouteVersions::is_default")]
    pub route_versions: crate::NamedRouteVersions,
    #[serde(
        default,
        skip_serializing_if = "crate::ResponseCacheConfig::is_default"
    )]
    pub response_cache: crate::ResponseCacheConfig,
    /// Unique identifier (UUID)
    pub id: String,
    /// User-defined name
    pub name: String,
    /// Client ID that owns this strategy (if any)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Unified model permissions (hierarchical Allow/Ask/Off)
    /// Replaces both strategy `allowed_models` and client `model_permissions`
    #[serde(default)]
    pub model_permissions: ModelPermissions,
    /// Migration shim: old model whitelist (deserialize only)
    #[serde(default, skip_serializing)]
    pub allowed_models: AvailableModelsSelection,
    /// Auto-routing configuration for localrouter/auto
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_config: Option<AutoModelConfig>,
    /// Rate limits for this strategy
    #[serde(default)]
    pub rate_limits: Vec<StrategyRateLimit>,
    /// When true, the router only uses free-tier models/providers.
    /// When all free providers are exhausted, returns 429 with retry-after.
    #[serde(default)]
    pub free_tier_only: bool,
    /// What to do when free-tier models are exhausted (only used when free_tier_only is true)
    #[serde(default)]
    pub free_tier_fallback: FreeTierFallback,
}

impl Strategy {
    /// Create a new strategy with default settings
    pub fn new(name: String) -> Self {
        Self {
            routing_profile: None,
            route_versions: Default::default(),
            response_cache: Default::default(),
            id: Uuid::new_v4().to_string(),
            name,
            parent: None,
            model_permissions: ModelPermissions {
                global: PermissionState::Allow,
                ..Default::default()
            },
            allowed_models: AvailableModelsSelection::default(),
            auto_config: Some(AutoModelConfig {
                permission: PermissionState::Allow,
                ..Default::default()
            }),
            rate_limits: vec![],
            free_tier_only: false,
            free_tier_fallback: FreeTierFallback::default(),
        }
    }

    /// Create a new strategy owned by a client
    pub fn new_for_client(client_id: String, client_name: String) -> Self {
        Self::new_for_client_with_id(Uuid::new_v4().to_string(), client_id, client_name)
    }

    /// Create a new strategy owned by a client with an explicit id.
    ///
    /// Used by self-heal paths that need to recreate a strategy whose
    /// id is already referenced by a client — keeping the same id
    /// preserves the client → strategy link without rewriting the
    /// client's `strategy_id` field.
    pub fn new_for_client_with_id(
        strategy_id: String,
        client_id: String,
        client_name: String,
    ) -> Self {
        Self {
            routing_profile: None,
            route_versions: Default::default(),
            response_cache: Default::default(),
            id: strategy_id,
            name: client_strategy_name(&client_name),
            parent: Some(client_id),
            model_permissions: ModelPermissions {
                global: PermissionState::Allow,
                ..Default::default()
            },
            allowed_models: AvailableModelsSelection::all(),
            auto_config: Some(AutoModelConfig {
                permission: PermissionState::Allow,
                ..Default::default()
            }),
            rate_limits: vec![],
            free_tier_only: false,
            free_tier_fallback: FreeTierFallback::default(),
        }
    }

    /// Check if a model is allowed by this strategy
    pub fn is_model_allowed(&self, provider: &str, model: &str) -> bool {
        self.model_permissions
            .resolve_model(provider, model)
            .is_enabled()
    }
}

/// Main application configuration structure
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    /// Configuration schema version for migrations
    #[serde(default = "default_version")]
    pub version: u32,

    /// Server configuration
    #[serde(default)]
    pub server: ServerConfig,

    /// HTTPS inspection-proxy configuration
    #[serde(default)]
    pub proxy: ProxyConfig,

    /// Control API for UIs outside this process
    #[serde(default, skip_serializing_if = "crate::ControlConfig::is_default")]
    pub control: crate::ControlConfig,

    /// Multi-hop duplicate request detection
    #[serde(default)]
    pub request_dedupe: RequestDedupeConfig,

    /// Provider configurations
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,

    /// Logging configuration
    #[serde(default)]
    pub logging: LoggingConfig,

    /// OAuth clients for MCP (deprecated, use clients instead)
    #[serde(default)]
    pub oauth_clients: Vec<OAuthClientConfig>,

    /// MCP server configurations
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,

    /// Unified clients (replaces api_keys and oauth_clients)
    #[serde(default)]
    pub clients: Vec<Client>,

    /// Routing strategies (separate from clients, reusable)
    #[serde(default)]
    pub strategies: Vec<Strategy>,

    /// Optional reusable routing content. Existing inline strategies stay unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routing_profiles: Vec<crate::RoutingProfile>,

    /// Pricing overrides for specific provider/model combinations
    /// Format: {provider_name: {model_name: pricing_override}}
    #[serde(default)]
    pub pricing_overrides:
        std::collections::HashMap<String, std::collections::HashMap<String, ModelPricingOverride>>,

    /// UI configuration
    #[serde(default)]
    pub ui: UiConfig,

    /// Update checking configuration
    #[serde(default)]
    pub update: UpdateConfig,

    /// Model cache configuration
    #[serde(default)]
    pub model_cache: ModelCacheConfig,

    /// Global MCP filesystem roots (advisory boundaries)
    #[serde(default)]
    pub roots: Vec<RootConfig>,

    /// Streaming session configuration
    #[serde(default)]
    pub streaming: StreamingConfig,

    /// Whether the setup wizard has been shown (first-run detection)
    #[serde(default)]
    pub setup_wizard_shown: bool,

    /// Launch LocalRouter automatically when the user logs in.
    /// Synced to the OS launch mechanism (macOS LaunchAgent, Windows
    /// registry, XDG autostart) on startup and when toggled in settings.
    #[serde(default = "default_true")]
    pub start_on_boot: bool,

    /// Health check configuration for providers and MCP servers
    #[serde(default)]
    pub health_check: HealthCheckConfig,

    /// Skills configuration (AgentSkills.io)
    #[serde(default)]
    pub skills: SkillsConfig,

    /// Marketplace configuration for MCP server and skill discovery
    #[serde(default)]
    pub marketplace: MarketplaceConfig,

    /// GuardRails configuration for content inspection
    #[serde(default)]
    pub guardrails: GuardrailsConfig,

    /// AI coding agents configuration
    #[serde(default)]
    pub coding_agents: CodingAgentsConfig,

    /// Context management configuration (context-mode integration)
    #[serde(default, skip_serializing_if = "ContextManagementConfig::is_default")]
    pub context_management: ContextManagementConfig,

    /// Prompt compression configuration (LLMLingua-2 integration)
    #[serde(default)]
    pub prompt_compression: PromptCompressionConfig,

    /// JSON repair configuration (automatic JSON healing)
    #[serde(default)]
    pub json_repair: JsonRepairConfig,

    /// MCP via LLM configuration (experimental agentic orchestrator)
    #[serde(default)]
    pub mcp_via_llm: McpViaLlmConfig,

    /// Secret scanning configuration
    #[serde(default)]
    pub secret_scanning: SecretScanningConfig,

    /// Memory configuration (Zillis memsearch integration)
    /// Configured globally, enabled per-client
    #[serde(default)]
    pub memory: MemoryConfig,

    /// Global MCP gateway settings (sampling, elicitation behavior)
    #[serde(default)]
    pub mcp_gateway: McpGatewaySettings,

    /// OpenAI Responses API session-store settings.
    ///
    /// Controls retention of `previous_response_id`-addressable
    /// conversation state stored by the `/v1/responses` endpoint.
    #[serde(default)]
    pub responses: ResponsesApiConfig,

    /// System One decision endpoint (`/v1/systemone`) settings.
    #[serde(default)]
    pub systemone: SystemOneConfig,

    /// Subscription and usage-limit tracking (Dashboard + menu bar).
    #[serde(default)]
    pub usage_tracking: UsageTrackingConfig,

    /// Push Relay: relaying server push between upstream MCP servers and clients.
    #[serde(default, skip_serializing_if = "crate::PushRelayConfig::is_default")]
    pub push_relay: crate::PushRelayConfig,

    /// Password managers offered as built-in MCP servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub password_managers: Vec<crate::PasswordManagerConfig>,
}

/// How `/v1/systemone` handles models whose provider does not speak the
/// System One protocol natively.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemOneEmulation {
    /// Translate onto chat completions (token logprobs when the provider
    /// returns them, otherwise probabilities reported as JSON).
    #[default]
    Auto,
    /// Only native System One providers may answer.
    Off,
}

/// Settings for the System One decision endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemOneConfig {
    /// Whether chat models may answer System One requests by translation.
    #[serde(default)]
    pub emulation: SystemOneEmulation,
    /// Upper bound for `top_logprobs` in letter mode. OpenAI and Ollama cap
    /// it at 20.
    #[serde(default = "default_systemone_top_logprobs")]
    pub letter_top_logprobs: u32,
}

fn default_systemone_top_logprobs() -> u32 {
    20
}

impl Default for SystemOneConfig {
    fn default() -> Self {
        Self {
            emulation: SystemOneEmulation::Auto,
            letter_top_logprobs: default_systemone_top_logprobs(),
        }
    }
}

/// Retention policy for `/v1/responses` sessions persisted in
/// `lr-responses-sessions`.
///
/// Defaults match OpenAI's documented behaviour (30-day retention) so
/// clients can switch between their API and LocalRouter without
/// surprises. Both windows are user-tunable via settings.yaml.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResponsesApiConfig {
    /// Maximum age (in days) a stored session is kept before the
    /// background sweeper prunes it. Default: 30.
    #[serde(default = "default_responses_retention_days")]
    pub retention_days: u32,

    /// Maximum idle duration (in hours) that a
    /// `previous_response_id` chain remains usable for continuation.
    /// Sessions older than this are treated as expired on lookup
    /// (rows remain in the DB until the retention sweep). Default: 24.
    #[serde(default = "default_responses_active_window_hours")]
    pub active_window_hours: u32,
}

impl Default for ResponsesApiConfig {
    fn default() -> Self {
        Self {
            retention_days: default_responses_retention_days(),
            active_window_hours: default_responses_active_window_hours(),
        }
    }
}

fn default_responses_retention_days() -> u32 {
    30
}

fn default_responses_active_window_hours() -> u32 {
    24
}

/// Pricing override for a specific model
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPricingOverride {
    /// Input/prompt price per million tokens
    pub input_per_million: f64,
    /// Output/completion price per million tokens
    pub output_per_million: f64,
}

/// UI configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiConfig {
    /// Enable dynamic activity graph in system tray icon.
    /// When false, shows a static icon with notification overlays only.
    /// When true, shows a live token usage sparkline graph.
    #[serde(default)]
    pub tray_graph_enabled: bool,

    /// Graph refresh rate
    /// - Fast (1): 1 second per bar, 30 second total (start fresh)
    /// - Medium (10): 10 seconds per bar, 5 minute total (interpolated from minute data)
    /// - Slow (60): 1 minute per bar, 30 minute total (direct mapping)
    #[serde(default = "default_tray_graph_refresh_rate")]
    pub tray_graph_refresh_rate_secs: u64,

    /// Whether the sidebar is expanded (showing labels) or collapsed (icons only).
    /// Defaults to true (expanded) on fresh installs.
    #[serde(default = "default_sidebar_expanded")]
    pub sidebar_expanded: bool,

    /// Per-item tray statistics (which clients / LLMs the tray icon and
    /// tray menu report on, and how).
    #[serde(default)]
    pub tray_stats: TrayStatsConfig,
}

/// What a tray stats item reports on.
///
/// Each variant maps 1:1 onto a metrics tier key (see `metric_type`), so
/// every source type reads from the same store. Variants must never be
/// renamed or removed — they are persisted in `settings.yaml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum TraySource {
    /// Every request through LocalRouter (`llm_global`).
    All,
    /// A single client (`llm_key:{id}`).
    Client { id: String },
    /// A provider instance, e.g. `anthropic` (`llm_provider:{instance}`).
    Provider { instance: String },
    /// A single model in the dashboard's `{provider_instance}/{model_id}`
    /// form (`llm_model:{id}`).
    Model { id: String },
    /// A subscription / rate-limit usage window from the usage tracker
    /// (e.g. account `anthropic:subscription`, window `seven_day`). Not a
    /// metrics tier: its panel shows the window's used share.
    Usage { account: String, window: String },
}

impl TraySource {
    /// Metrics tier key for this source.
    pub fn metric_type(&self) -> String {
        match self {
            TraySource::All => "llm_global".to_string(),
            TraySource::Client { id } => format!("llm_key:{}", id),
            TraySource::Provider { instance } => format!("llm_provider:{}", instance),
            TraySource::Model { id } => format!("llm_model:{}", id),
            // No metrics tier; reads as an empty series.
            TraySource::Usage { account, window } => format!("usage:{}|{}", account, window),
        }
    }

    /// Whether this is a usage-limit window rather than request traffic.
    pub fn is_usage(&self) -> bool {
        matches!(self, TraySource::Usage { .. })
    }

    /// Stable string form used in tray menu item ids and the like.
    pub fn key(&self) -> String {
        match self {
            TraySource::All => "all".to_string(),
            TraySource::Client { id } => format!("client:{}", id),
            TraySource::Provider { instance } => format!("provider:{}", instance),
            TraySource::Model { id } => format!("model:{}", id),
            TraySource::Usage { account, window } => format!("usage:{}|{}", account, window),
        }
    }

    /// Parse a string produced by [`TraySource::key`].
    pub fn from_key(key: &str) -> Option<Self> {
        if key == "all" {
            return Some(TraySource::All);
        }
        if let Some(id) = key.strip_prefix("client:") {
            return Some(TraySource::Client { id: id.to_string() });
        }
        if let Some(instance) = key.strip_prefix("provider:") {
            return Some(TraySource::Provider {
                instance: instance.to_string(),
            });
        }
        if let Some(id) = key.strip_prefix("model:") {
            return Some(TraySource::Model { id: id.to_string() });
        }
        if let Some((account, window)) = key
            .strip_prefix("usage:")
            .and_then(|rest| rest.split_once('|'))
        {
            return Some(TraySource::Usage {
                account: account.to_string(),
                window: window.to_string(),
            });
        }
        None
    }

    /// Name to derive the default panel label from (before truncation).
    /// `client_name` is the resolved client name for `Client` sources.
    pub fn default_label_seed<'a>(&'a self, client_name: Option<&'a str>) -> &'a str {
        match self {
            TraySource::All => "ALL",
            TraySource::Client { id } => client_name.unwrap_or(id.as_str()),
            TraySource::Provider { instance } => instance.as_str(),
            TraySource::Model { id } => id.rsplit('/').next().unwrap_or(id.as_str()),
            TraySource::Usage { window, .. } => window.as_str(),
        }
    }

    /// Default label for a usage window: provider initial plus the window,
    /// e.g. `A7D` (Claude weekly), `O5H` (ChatGPT 5-hour), `AF7` (Claude's
    /// weekly Fable cap), `GHM` (Copilot monthly).
    pub fn usage_label_seed(&self) -> Option<String> {
        let TraySource::Usage { account, window } = self else {
            return None;
        };
        let provider = account.split(':').next().unwrap_or(account);
        let prefix = match provider {
            "github-copilot" => "GH".to_string(),
            p => p.chars().take(1).collect::<String>().to_uppercase(),
        };
        let suffix = match window.as_str() {
            "five_hour" => "5H".to_string(),
            "seven_day" => "7D".to_string(),
            "monthly" => "M".to_string(),
            w => match w.strip_prefix("seven_day_") {
                Some(model) => format!(
                    "{}7",
                    model.chars().next().unwrap_or('W').to_ascii_uppercase()
                ),
                None => w.chars().take(2).collect(),
            },
        };
        Some(format!("{prefix}{suffix}"))
    }
}

/// One row of the tray stats item list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrayStatsItem {
    pub source: TraySource,
    /// Whether the item is currently shown (unchecked rows keep their
    /// label and position).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// User-provided panel label (≤ 4 chars, uppercased at render time).
    /// `None` derives one from the item's name; an empty label hides this
    /// item's panel label (the tray menu line still uses the derived one).
    #[serde(default)]
    pub label: Option<String>,
    /// Panel color in color mode (`#RRGGBB`). `None` uses the provider's
    /// color for provider, model and usage items, and the stacked vendor
    /// graph (or the menu-bar tint) otherwise.
    #[serde(default)]
    pub color: Option<String>,
}

impl TrayStatsItem {
    pub fn new(source: TraySource) -> Self {
        Self {
            source,
            enabled: true,
            label: None,
            color: None,
        }
    }

    /// Whether the user cleared this item's panel label.
    pub fn label_hidden(&self) -> bool {
        self.label
            .as_deref()
            .is_some_and(|l| normalize_tray_label(l).is_empty())
    }
}

/// Maximum characters in a tray panel label (letters are stacked
/// vertically, one per 8px row, in a 32px-tall icon).
pub const TRAY_LABEL_MAX_CHARS: usize = 4;

/// Normalize a label seed into a tray panel label: uppercase ASCII
/// alphanumerics only, at most [`TRAY_LABEL_MAX_CHARS`] characters.
pub fn normalize_tray_label(seed: &str) -> String {
    seed.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(TRAY_LABEL_MAX_CHARS)
        .collect()
}

/// Where tray panel labels go.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayLabelMode {
    /// No labels.
    #[default]
    Off,
    /// Label stacked vertically beside the content (graph at full size).
    Beside,
    /// Label above the content (graph at reduced height).
    Above,
}

/// What each tray panel shows (one choice for every item).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayDisplay {
    /// Request items: sparkline of recent throughput. Usage windows: an
    /// outlined gauge of the window's used share. (`usage_bar` was a
    /// separate request-traffic gauge; it now reads as `graph`.)
    #[default]
    #[serde(alias = "usage_bar")]
    Graph,
    /// The figure drawn as text (usage over the period, or a window's %).
    Number,
}

/// Which metric the panels (graph, gauge, number) and the tray menu lines
/// report.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayUsageMetric {
    #[default]
    Tokens,
    Cost,
    Requests,
}

/// Rolling window the usage figures are summed over.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayUsagePeriod {
    Hour,
    #[default]
    Day,
    Week,
    Month,
}

impl TrayUsagePeriod {
    pub fn seconds(&self) -> i64 {
        match self {
            TrayUsagePeriod::Hour => 3_600,
            TrayUsagePeriod::Day => 86_400,
            TrayUsagePeriod::Week => 7 * 86_400,
            TrayUsagePeriod::Month => 30 * 86_400,
        }
    }

    /// Bare window, e.g. "24h" (for per-line suffixes).
    pub fn short(&self) -> &'static str {
        match self {
            TrayUsagePeriod::Hour => "1h",
            TrayUsagePeriod::Day => "24h",
            TrayUsagePeriod::Week => "7d",
            TrayUsagePeriod::Month => "30d",
        }
    }

    /// Short human label, e.g. "last 24h".
    pub fn label(&self) -> &'static str {
        match self {
            TrayUsagePeriod::Hour => "last 1h",
            TrayUsagePeriod::Day => "last 24h",
            TrayUsagePeriod::Week => "last 7d",
            TrayUsagePeriod::Month => "last 30d",
        }
    }
}

/// Tray icon layout. `Extended` renders one panel per item in a wide icon
/// (macOS, GNOME); `Compact` keeps the single global panel (Windows, KDE).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayLayout {
    /// Decide from the platform / desktop environment.
    #[default]
    Auto,
    Extended,
    Compact,
}

/// How the tray graph panels are colored.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayColorMode {
    /// One tint that follows the menu bar's light/dark appearance.
    #[default]
    Monochrome,
    /// Vendor colors: Anthropic traffic and usage in Claude orange, OpenAI
    /// in blue. Request graphs stack the vendors (Anthropic at the bottom,
    /// OpenAI above it, everything else on top in the menu-bar tint).
    Color,
}

/// What usage-limit windows report: the share of the window used, or the
/// share still left.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayUsageShows {
    /// Gauges fill up as the window is used; numbers read e.g. `45%`.
    #[default]
    Used,
    /// Gauges drain as the window is used; numbers read e.g. `55%` (left).
    Remaining,
}

/// Whether a usage bar in the menu bar marks a window that has a
/// usage-limit reset (and whether it is armed to be used automatically).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayResetIndicator {
    /// A circular arrow inside the bar; with a dot in its middle when armed.
    /// `dot` and `tank` were earlier mark styles drawn beside the bar.
    #[default]
    #[serde(alias = "dot", alias = "tank")]
    Arrow,
    /// No mark.
    Off,
}

/// Parse a `#RRGGBB` (or `RRGGBB`) color.
pub fn parse_hex_color(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Standalone tray statistics configuration (independent of client config).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrayStatsConfig {
    /// Ordered item list. `All` is always present; new clients are added
    /// automatically on creation.
    #[serde(default = "default_tray_stats_items")]
    pub items: Vec<TrayStatsItem>,
    /// Where each panel's label goes (or none).
    #[serde(default)]
    pub labels: TrayLabelMode,
    /// What each panel shows.
    #[serde(default)]
    pub display: TrayDisplay,
    /// Metric shown by every panel and led with in the menu lines.
    #[serde(default, alias = "usage_metric")]
    pub metric: TrayUsageMetric,
    #[serde(default)]
    pub usage_period: TrayUsagePeriod,
    #[serde(default)]
    pub layout: TrayLayout,
    /// Whether the graph panels are drawn in the menu-bar tint or with
    /// per-vendor colors.
    #[serde(default)]
    pub color_mode: TrayColorMode,
    /// Color-mode color per provider, keyed by the provider name traffic is
    /// recorded under (a configured provider's name, or the proxy's
    /// `anthropic` / `openai`), as `#RRGGBB`. Providers not listed use a
    /// built-in color.
    #[serde(default)]
    pub provider_colors: std::collections::BTreeMap<String, String>,
    /// Whether usage-limit windows show the share used or the share left.
    #[serde(default)]
    pub usage_shows: TrayUsageShows,
    /// How usage-limit panels mark available (and armed) usage resets.
    #[serde(default)]
    pub reset_indicator: TrayResetIndicator,
}

fn default_tray_stats_items() -> Vec<TrayStatsItem> {
    vec![TrayStatsItem::new(TraySource::All)]
}

impl Default for TrayStatsConfig {
    fn default() -> Self {
        Self {
            items: default_tray_stats_items(),
            labels: TrayLabelMode::default(),
            display: TrayDisplay::default(),
            metric: TrayUsageMetric::default(),
            usage_period: TrayUsagePeriod::default(),
            layout: TrayLayout::default(),
            color_mode: TrayColorMode::default(),
            provider_colors: std::collections::BTreeMap::new(),
            usage_shows: TrayUsageShows::default(),
            reset_indicator: TrayResetIndicator::default(),
        }
    }
}

impl TrayStatsConfig {
    /// Enabled items in display order. `All` is guaranteed to be present
    /// in `items`, so this never silently drops the global view unless the
    /// user unchecked it.
    pub fn enabled_items(&self) -> impl Iterator<Item = &TrayStatsItem> {
        self.items.iter().filter(|i| i.enabled)
    }

    /// Whether `source` already has a row.
    pub fn contains(&self, source: &TraySource) -> bool {
        self.items.iter().any(|i| &i.source == source)
    }

    /// Append a row for `source` if it isn't listed yet.
    pub fn add_source(&mut self, source: TraySource) {
        if !self.contains(&source) {
            self.items.push(TrayStatsItem::new(source));
        }
    }

    /// Remove every row for `source`.
    pub fn remove_source(&mut self, source: &TraySource) {
        self.items.retain(|i| &i.source != source);
    }

    /// Register a newly created client.
    ///
    /// Adds its row (enabled) and, when this takes the tray from a single
    /// panel to two, switches labels on (`Beside`) so the panels can be
    /// told apart. Only that 1 → 2 transition flips labels — going from
    /// two to three leaves whatever the user chose, and a user who turned
    /// labels off with several panels keeps them off.
    pub fn on_client_created(&mut self, client_id: &str) {
        let source = TraySource::Client {
            id: client_id.to_string(),
        };
        if self.contains(&source) {
            return;
        }
        let before = self.enabled_items().count();
        self.items.push(TrayStatsItem::new(source));
        if before == 1 && self.labels == TrayLabelMode::Off {
            self.labels = TrayLabelMode::Beside;
        }
    }

    /// Register a usage window seen for the first time: like a new client,
    /// it gets an enabled row, and labels switch on at the 1 → 2 panel step.
    pub fn on_usage_window_seen(&mut self, account: &str, window: &str) {
        let source = TraySource::Usage {
            account: account.to_string(),
            window: window.to_string(),
        };
        if self.contains(&source) {
            return;
        }
        let before = self.enabled_items().count();
        self.items.push(TrayStatsItem::new(source));
        if before == 1 && self.labels == TrayLabelMode::Off {
            self.labels = TrayLabelMode::Beside;
        }
    }

    /// Ensure the `All` row exists (first, if it had to be added).
    pub fn ensure_all_present(&mut self) {
        if !self.contains(&TraySource::All) {
            self.items.insert(0, TrayStatsItem::new(TraySource::All));
        }
    }
}

/// Update checking mode
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// User must manually click "Check Now" button
    Manual,
    /// Check for updates automatically on a schedule
    #[default]
    Automatic,
}

/// Health check mode for providers and MCP servers
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheckMode {
    /// Check health periodically on a schedule
    #[default]
    Periodic,
    /// Only check health when requests fail
    OnFailure,
}

/// Health check configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthCheckConfig {
    /// Health check mode (periodic or on-failure)
    #[serde(default)]
    pub mode: HealthCheckMode,
    /// Whether periodic health checks are enabled
    /// When false, only on-failure and user-triggered health checks run
    #[serde(default)]
    pub periodic_enabled: bool,
    /// Interval between health checks (in seconds)
    /// Default: 600 (10 minutes)
    #[serde(default = "default_health_check_interval")]
    pub interval_secs: u64,
    /// Timeout for each health check (in seconds)
    /// Default: 5 seconds
    #[serde(default = "default_health_check_timeout")]
    pub timeout_secs: u64,
    /// Initial retry interval for unhealthy providers and MCP servers (seconds).
    /// Automatic recovery applies a 15-second minimum and backs off after failures.
    /// Default: 30 seconds
    #[serde(default = "default_recovery_interval")]
    pub recovery_interval_secs: u64,
    /// Debounce cooldown for on-failure health marking (seconds)
    /// Prevents flooding health updates when many requests fail simultaneously
    /// Default: 10 seconds
    #[serde(default = "default_failure_cooldown")]
    pub failure_cooldown_secs: u64,
}

fn default_health_check_interval() -> u64 {
    600 // 10 minutes
}

fn default_health_check_timeout() -> u64 {
    5 // 5 seconds
}

fn default_recovery_interval() -> u64 {
    30 // 30 seconds
}

fn default_failure_cooldown() -> u64 {
    10 // 10 seconds
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            mode: HealthCheckMode::default(),
            periodic_enabled: false,
            interval_secs: default_health_check_interval(),
            timeout_secs: default_health_check_timeout(),
            recovery_interval_secs: default_recovery_interval(),
            failure_cooldown_secs: default_failure_cooldown(),
        }
    }
}

/// Update checking configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateConfig {
    /// Update checking mode (manual or automatic)
    #[serde(default = "default_update_mode")]
    pub mode: UpdateMode,

    /// Interval between automatic update checks (in days)
    /// Default: 7 days
    #[serde(default = "default_check_interval")]
    pub check_interval_days: u64,

    /// Last time updates were checked
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<DateTime<Utc>>,

    /// Version that user explicitly skipped (won't notify about this version)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_version: Option<String>,

    /// Install available updates and restart once LocalRouter has served no
    /// client requests for several hours. Requires automatic update checks.
    /// On for new installations; configs from before this option existed
    /// keep it off (see config migration v34).
    #[serde(default)]
    pub auto_install: bool,
}

fn default_update_mode() -> UpdateMode {
    UpdateMode::Automatic
}

fn default_check_interval() -> u64 {
    7 // Check weekly
}

/// Model cache configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelCacheConfig {
    /// Default TTL for model cache (seconds)
    #[serde(default = "default_model_cache_ttl")]
    pub default_ttl_seconds: u64,

    /// Per-provider TTL overrides
    #[serde(default)]
    pub provider_ttl_overrides: std::collections::HashMap<String, u64>,

    /// Whether to use models.dev catalog as fallback
    #[serde(default = "default_true")]
    pub use_catalog_fallback: bool,
}

fn default_model_cache_ttl() -> u64 {
    300 // 5 minutes
}

impl Default for ModelCacheConfig {
    fn default() -> Self {
        Self {
            default_ttl_seconds: 300,
            provider_ttl_overrides: std::collections::HashMap::new(),
            use_catalog_fallback: true,
        }
    }
}

/// Streaming session configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamingConfig {
    /// Maximum concurrent streaming sessions per client
    #[serde(default = "default_max_sessions_per_client")]
    pub max_sessions_per_client: usize,

    /// Session timeout in seconds (default: 1 hour)
    #[serde(default = "default_session_timeout")]
    pub session_timeout_secs: u64,

    /// Heartbeat interval in seconds (default: 30s)
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u64,

    /// Maximum pending events in merge channel
    #[serde(default = "default_max_pending_events")]
    pub max_pending_events: usize,

    /// Request timeout in seconds (default: 60s)
    #[serde(default = "default_request_timeout")]
    pub request_timeout_secs: u64,
}

fn default_max_sessions_per_client() -> usize {
    5
}

fn default_session_timeout() -> u64 {
    3600
}

fn default_heartbeat_interval() -> u64 {
    30
}

fn default_max_pending_events() -> usize {
    1000
}

fn default_request_timeout() -> u64 {
    60
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            max_sessions_per_client: default_max_sessions_per_client(),
            session_timeout_secs: default_session_timeout(),
            heartbeat_interval_secs: default_heartbeat_interval(),
            max_pending_events: default_max_pending_events(),
            request_timeout_secs: default_request_timeout(),
        }
    }
}

/// Server configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerConfig {
    /// Primary listen address, also used by local client configuration.
    pub host: String,

    /// Additional addresses on which to serve the same gateway and port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_hosts: Vec<String>,

    /// Optional inbound HTTPS settings for the gateway.
    #[serde(default, skip_serializing_if = "GatewayTlsConfig::is_off")]
    pub tls: GatewayTlsConfig,

    /// Server port
    pub port: u16,

    /// Enable CORS for local development
    pub enable_cors: bool,

    /// Largest request body, in bytes, the native API accepts on its JSON
    /// routes (chat, completions, responses, messages, embeddings, ...).
    /// Audio (25 MiB), image edit (50 MiB), file (16 MiB + multipart
    /// framing) and batch-control routes keep their own fixed limits.
    /// Bounded by [`MIN_REQUEST_BODY_BYTES`]..=[`MAX_REQUEST_BODY_BYTES`].
    #[serde(default = "default_max_request_body_bytes")]
    pub max_request_body_bytes: u64,

    /// Request bodies larger than this, in bytes, reserve room in the
    /// large-body budget for their whole length while they are processed.
    /// Bounded by [`MIN_LARGE_BODY_THRESHOLD_BYTES`]..=[`MAX_LARGE_BODY_THRESHOLD_BYTES`].
    #[serde(default = "default_large_body_threshold_bytes")]
    pub large_body_threshold_bytes: u64,

    /// Bytes of large request bodies the native API holds in memory at once
    /// (the large-body budget). A body larger than the whole budget runs
    /// alone. Bounded by [`MIN_LARGE_BODY_BUDGET_BYTES`]..=[`MAX_LARGE_BODY_BUDGET_BYTES`]
    /// and at least the threshold.
    #[serde(default = "default_large_body_budget_bytes")]
    pub large_body_budget_bytes: u64,

    /// How long, in milliseconds, a large request waits for room in the
    /// budget before it is refused with HTTP 503 and `Retry-After`.
    /// At most [`MAX_LARGE_BODY_WAIT_MS`].
    #[serde(default = "default_large_body_wait_ms")]
    pub large_body_wait_ms: u64,
}

/// A PEM certificate and key for gateway HTTPS on the configured port.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GatewayTlsConfig {
    #[default]
    Off,
    Pem {
        certificate_path: std::path::PathBuf,
        private_key_path: std::path::PathBuf,
        #[serde(default)]
        hostname: Option<String>,
        #[serde(default)]
        trust_certificate_path: Option<std::path::PathBuf>,
        #[serde(default)]
        allow_remote_http: bool,
    },
}

impl GatewayTlsConfig {
    pub fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }
}

/// Default large-body threshold (8 MiB).
pub const DEFAULT_LARGE_BODY_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;
/// Smallest configurable large-body threshold (1 MiB).
pub const MIN_LARGE_BODY_THRESHOLD_BYTES: u64 = 1024 * 1024;
/// Largest configurable large-body threshold (256 MiB, the largest body limit).
pub const MAX_LARGE_BODY_THRESHOLD_BYTES: u64 = MAX_REQUEST_BODY_BYTES;
/// Default large-body budget (512 MiB).
pub const DEFAULT_LARGE_BODY_BUDGET_BYTES: u64 = 512 * 1024 * 1024;
/// Smallest configurable large-body budget (16 MiB).
pub const MIN_LARGE_BODY_BUDGET_BYTES: u64 = 16 * 1024 * 1024;
/// Largest configurable large-body budget (8 GiB).
pub const MAX_LARGE_BODY_BUDGET_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Default wait for room in the large-body budget (3 s).
pub const DEFAULT_LARGE_BODY_WAIT_MS: u64 = 3_000;
/// Longest configurable wait for room in the large-body budget (60 s).
pub const MAX_LARGE_BODY_WAIT_MS: u64 = 60_000;

fn default_large_body_threshold_bytes() -> u64 {
    DEFAULT_LARGE_BODY_THRESHOLD_BYTES
}

fn default_large_body_budget_bytes() -> u64 {
    DEFAULT_LARGE_BODY_BUDGET_BYTES
}

fn default_large_body_wait_ms() -> u64 {
    DEFAULT_LARGE_BODY_WAIT_MS
}

/// The large-body budget settings in effect, clamped to their supported
/// ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LargeBodyLimits {
    pub threshold: usize,
    pub budget: usize,
    pub wait: std::time::Duration,
}

/// Default native API request-body limit (16 MiB).
pub const DEFAULT_MAX_REQUEST_BODY_BYTES: u64 = 16 * 1024 * 1024;
/// Smallest configurable native API request-body limit (1 MiB).
pub const MIN_REQUEST_BODY_BYTES: u64 = 1024 * 1024;
/// Largest configurable native API request-body limit (256 MiB, the HTTPS
/// proxy's cap). The native server holds whole requests in memory, so larger
/// values are refused by validation.
pub const MAX_REQUEST_BODY_BYTES: u64 = 256 * 1024 * 1024;

fn default_max_request_body_bytes() -> u64 {
    DEFAULT_MAX_REQUEST_BODY_BYTES
}

impl ServerConfig {
    pub fn listen_hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.additional_hosts.iter().map(String::as_str))
    }

    /// The addresses to listen on, each once.
    pub fn listen_ips(&self) -> lr_types::AppResult<Vec<std::net::IpAddr>> {
        crate::validation::listen_ips(self.listen_hosts())
    }

    /// The configured native API body limit, clamped to the supported range
    /// so a value that bypassed validation can never disable the limit.
    pub fn request_body_limit(&self) -> usize {
        self.max_request_body_bytes
            .clamp(MIN_REQUEST_BODY_BYTES, MAX_REQUEST_BODY_BYTES) as usize
    }

    /// The large-body threshold, budget and wait, each clamped to its
    /// supported range so a value that bypassed validation can neither
    /// disable the budget nor hold requests indefinitely.
    pub fn large_body_limits(&self) -> LargeBodyLimits {
        let clamp = |value: u64, min: u64, max: u64| {
            usize::try_from(value.clamp(min, max)).unwrap_or(usize::MAX)
        };
        LargeBodyLimits {
            threshold: clamp(
                self.large_body_threshold_bytes,
                MIN_LARGE_BODY_THRESHOLD_BYTES,
                MAX_LARGE_BODY_THRESHOLD_BYTES,
            ),
            budget: clamp(
                self.large_body_budget_bytes,
                MIN_LARGE_BODY_BUDGET_BYTES,
                MAX_LARGE_BODY_BUDGET_BYTES,
            ),
            wait: std::time::Duration::from_millis(
                self.large_body_wait_ms.min(MAX_LARGE_BODY_WAIT_MS),
            ),
        }
    }
}

/// HTTPS inspection-proxy configuration.
///
/// LocalRouter listens as an HTTPS forward proxy on `host:port` so tools that
/// set `HTTPS_PROXY` (e.g. Claude Code) route their LLM traffic through it for
/// inspection in the monitor. The listener always runs; whether a tool's
/// traffic goes through it is decided per client by its proxy `llm_mode` and
/// the tool's own configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Deprecated and ignored: the listener always runs.
    ///
    /// Kept so existing settings files (which all contain `enabled: false`,
    /// the old default) keep deserializing. Honouring it would turn the proxy
    /// off for every existing install; a switch, if one is wanted, needs a
    /// new field with a migration.
    pub enabled: bool,

    /// Proxy listen host (loopback by default).
    pub host: String,

    /// Proxy listen port.
    pub port: u16,

    /// Upstream hosts that receive rewritten (masked) request bodies with a
    /// `Content-Length` instead of chunked framing. The proxy holds such a
    /// body until it ended (encrypted on disk beyond RAM) before sending it.
    /// Hosts that refuse a chunked body are also learned at runtime.
    #[serde(default)]
    pub content_length_hosts: Vec<String>,
}

/// Detection of requests that traverse LocalRouter more than once (gateway →
/// HTTPS proxy → reverse proxy, …). When enabled, every forwarding hop stamps
/// an `X-LocalRouter-Trace` header and downstream hops pass such requests
/// through without active transformations and without counting them again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestDedupeConfig {
    /// Whether to stamp outgoing requests and detect duplicate hops.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for RequestDedupeConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Subscription and usage-limit tracking.
///
/// LocalRouter reads usage limits from the traffic it already carries
/// (rate-limit response headers, usage responses passing through the HTTPS
/// proxy) and, when allowed, by asking providers' usage endpoints directly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsageTrackingConfig {
    /// Master switch. When off nothing is recorded or polled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Query the usage endpoints of providers connected in LocalRouter
    /// (ChatGPT Plus/Pro, GitHub Copilot, OpenRouter, LLM Gateway, Vercel AI
    /// Gateway) in the background.
    #[serde(default = "default_true")]
    pub poll_provider_apis: bool,
    /// Provider instances whose usage endpoints are not queried. Providers
    /// that existed before usage tracking (config v31) start here, so an
    /// upgrade makes no new background requests; providers added later are
    /// queried unless the user turns them off.
    #[serde(default)]
    pub poll_excluded_providers: Vec<String>,
    /// Use the logins of the Claude Code and Codex CLIs on this machine to
    /// query their subscription usage. Off by default: it reads another
    /// app's saved credentials.
    #[serde(default)]
    pub read_cli_logins: bool,
    /// Seconds between usage polls of an account while requests for it keep
    /// coming in.
    #[serde(default = "default_usage_poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// Seconds between usage polls of an account with no recent traffic.
    #[serde(default = "default_usage_idle_poll_interval_secs")]
    pub idle_poll_interval_secs: u64,
    /// Per-account plan overrides, keyed by account id
    /// (e.g. `anthropic:subscription`).
    #[serde(default)]
    pub plans: std::collections::BTreeMap<String, UsagePlanOverride>,
    /// Account ids hidden from the Dashboard and the menu bar.
    #[serde(default)]
    pub hidden_accounts: Vec<String>,
    /// Usage windows (`account|window`) already added to the tray stats
    /// automatically, so one the user removed is not added back.
    #[serde(default)]
    pub tray_items_added: Vec<String>,
    /// Account ids whose usage-limit resets LocalRouter uses on its own
    /// when a request hits the limit.
    #[serde(default)]
    pub auto_reset_accounts: Vec<String>,
    /// Seconds after a reset is used during which usage-limit errors for
    /// the account are answered with a retryable error, while the reset
    /// reaches the provider's servers.
    #[serde(default = "default_reset_grace_secs")]
    pub reset_grace_secs: u64,
    /// After a reset, another is used automatically only once the account
    /// was seen with at least this share (percent) of its limit left.
    #[serde(default = "default_reset_rearm_remaining_percent")]
    pub reset_rearm_remaining_percent: f64,
}

fn default_reset_grace_secs() -> u64 {
    60
}

fn default_reset_rearm_remaining_percent() -> f64 {
    10.0
}

fn default_usage_poll_interval_secs() -> u64 {
    300
}

fn default_usage_idle_poll_interval_secs() -> u64 {
    3600
}

impl Default for UsageTrackingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            poll_provider_apis: true,
            poll_excluded_providers: Vec::new(),
            read_cli_logins: false,
            poll_interval_secs: default_usage_poll_interval_secs(),
            idle_poll_interval_secs: default_usage_idle_poll_interval_secs(),
            plans: Default::default(),
            hidden_accounts: Vec::new(),
            tray_items_added: Vec::new(),
            auto_reset_accounts: Vec::new(),
            reset_grace_secs: default_reset_grace_secs(),
            reset_rearm_remaining_percent: default_reset_rearm_remaining_percent(),
        }
    }
}

/// User override of an account's plan and monthly price.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsagePlanOverride {
    /// Plan name shown in the UI (e.g. "Max 20x").
    #[serde(default)]
    pub plan: Option<String>,
    /// Monthly price in USD, used for value estimates.
    #[serde(default)]
    pub monthly_price_usd: Option<f64>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        // Mirror the server's debug/release port split (server uses 33625/3625).
        #[cfg(debug_assertions)]
        let default_port = 33626;

        #[cfg(not(debug_assertions))]
        let default_port = 3626;

        Self {
            enabled: false,
            host: "127.0.0.1".to_string(),
            port: default_port,
            content_length_hosts: Vec::new(),
        }
    }
}

/// OAuth client configuration for MCP
///
/// The actual client_secret is stored in the OS keychain.
/// This struct contains only metadata and the client_id (which is public).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthClientConfig {
    /// Unique identifier (also used as keyring username)
    pub id: String,

    /// Human-readable name
    pub name: String,

    /// OAuth client_id (public identifier, lr-... format)
    pub client_id: String,

    /// MCP servers this client can access
    #[serde(default)]
    pub linked_server_ids: Vec<String>,

    /// Whether the client is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Creation timestamp
    pub created_at: DateTime<Utc>,

    /// Last used timestamp
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,
}

/// MCP server access control configuration
///
/// Defines which MCP servers a client can access:
/// - `None`: No MCP access at all
/// - `All`: Access to all configured MCP servers
/// - `Specific`: Access only to listed server IDs
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum McpServerAccess {
    /// No MCP access (default for new clients)
    #[default]
    None,
    /// Access to all configured MCP servers
    All,
    /// Access only to specific servers by ID
    Specific(Vec<String>),
}

impl McpServerAccess {
    /// Check if a specific server is accessible
    pub fn can_access(&self, server_id: &str) -> bool {
        match self {
            McpServerAccess::None => false,
            McpServerAccess::All => true,
            McpServerAccess::Specific(servers) => servers.contains(&server_id.to_string()),
        }
    }

    /// Check if any MCP access is granted
    pub fn has_any_access(&self) -> bool {
        !matches!(self, McpServerAccess::None)
    }
}

/// Skills access control configuration
///
/// Defines which skills a client can access:
/// - `None`: No skills access (default)
/// - `All`: Access to all discovered skills
/// - `Specific`: Access only to listed skill names
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SkillsAccess {
    /// No skills access (default for new clients)
    #[default]
    None,
    /// Access to all discovered skills
    All,
    /// Access only to specific skills by name
    Specific(Vec<String>),
}

impl SkillsAccess {
    /// Check if a skill is accessible by its name
    pub fn can_access_by_name(&self, skill_name: &str) -> bool {
        match self {
            SkillsAccess::None => false,
            SkillsAccess::All => true,
            SkillsAccess::Specific(names) => names.iter().any(|n| n == skill_name),
        }
    }

    /// Check if any skills access is granted
    pub fn has_any_access(&self) -> bool {
        !matches!(self, SkillsAccess::None)
    }
}

/// Firewall policy for MCP tool/skill access control
///
/// Determines how tool calls are handled:
/// - `Allow`: Tool call proceeds without restriction
/// - `Ask`: Tool call is held pending user approval (via popup)
/// - `Deny`: Tool call is rejected immediately
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FirewallPolicy {
    /// Allow tool calls without restriction (default)
    #[default]
    Allow,
    /// Hold tool call and ask user for approval
    Ask,
    /// Deny tool call immediately
    Deny,
}

/// Unified permission state for access control
///
/// Merges access control and firewall into a single state:
/// - `Allow`: enabled, no approval needed
/// - `Ask`: enabled, requires approval popup
/// - `Off`: disabled (not accessible)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    /// Resource is enabled and allowed without restriction
    Allow,
    /// Resource is enabled but requires user approval
    Ask,
    /// Resource is disabled/not accessible
    #[default]
    Off,
}

impl PermissionState {
    /// Check if the resource is enabled (Allow or Ask)
    pub fn is_enabled(&self) -> bool {
        !matches!(self, PermissionState::Off)
    }

    /// Check if the resource requires approval
    pub fn requires_approval(&self) -> bool {
        matches!(self, PermissionState::Ask)
    }

    /// Return the more restrictive of two permission states.
    /// Off < Ask < Allow
    pub fn min(&self, other: &PermissionState) -> PermissionState {
        match (self, other) {
            (PermissionState::Off, _) | (_, PermissionState::Off) => PermissionState::Off,
            (PermissionState::Ask, _) | (_, PermissionState::Ask) => PermissionState::Ask,
            _ => PermissionState::Allow,
        }
    }
}

/// How sampling requests from upstream MCP servers are handled.
/// Single property combining mode and permission.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SamplingBehavior {
    /// Forward sampling request to the connected external client without popup.
    /// Supported in: McpOnly, Both.
    /// Falls back to DirectAllow when client mode is McpViaLlm.
    #[default]
    Passthrough,
    /// Route through the LLM provider automatically (no approval popup).
    /// Supported in: McpViaLlm, Both.
    /// Falls back to Passthrough when client mode is McpOnly.
    /// Requires auto routing to be available (localrouter/auto).
    DirectAllow,
    /// Route through the LLM provider after user approves via popup.
    /// Supported in: McpViaLlm, Both.
    /// Falls back to Passthrough when client mode is McpOnly.
    DirectAsk,
    /// Disabled — reject all sampling requests + suppress capability.
    Off,
}

/// Keep old SamplingMode as a migration alias (deserialize only)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SamplingMode {
    #[default]
    Passthrough,
    Direct,
}

/// How elicitation requests from upstream MCP servers are handled
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationMode {
    /// Forward to external client (if client supports it).
    /// Supported in: McpOnly, Both.
    /// Falls back to Direct when client mode is McpViaLlm.
    #[default]
    Passthrough,
    /// Gateway shows its own popup to the user.
    /// Always advertises capability even if client doesn't support it.
    /// Supported in: McpOnly, Both, McpViaLlm.
    Direct,
    /// Disabled — suppress capability entirely.
    Off,
}

/// Global MCP gateway settings (not per-client)
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct McpGatewaySettings {
    /// How sampling requests are handled (single property combining mode + permission)
    #[serde(default)]
    pub sampling: SamplingBehavior,

    /// How elicitation requests are handled
    #[serde(default)]
    pub elicitation_mode: ElicitationMode,
}

fn default_sampling_permission() -> PermissionState {
    PermissionState::Allow
}

/// Custom deserializer that migrates old sampling_mode + sampling_permission to the new sampling field
impl<'de> serde::Deserialize<'de> for McpGatewaySettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            sampling: Option<SamplingBehavior>,
            #[serde(default)]
            sampling_mode: Option<SamplingMode>,
            #[serde(default)]
            sampling_permission: Option<PermissionState>,
            #[serde(default)]
            elicitation_mode: ElicitationMode,
        }

        let raw = Raw::deserialize(deserializer)?;

        // If the new `sampling` field is present, use it directly
        let sampling = if let Some(s) = raw.sampling {
            s
        } else if let Some(mode) = raw.sampling_mode {
            // Migrate from old format: sampling_mode + sampling_permission → SamplingBehavior
            let perm = raw
                .sampling_permission
                .unwrap_or(default_sampling_permission());
            match (&mode, &perm) {
                (_, PermissionState::Off) => SamplingBehavior::Off,
                (SamplingMode::Passthrough, _) => SamplingBehavior::Passthrough,
                (SamplingMode::Direct, PermissionState::Allow) => SamplingBehavior::DirectAllow,
                (SamplingMode::Direct, PermissionState::Ask) => SamplingBehavior::DirectAsk,
            }
        } else {
            SamplingBehavior::default()
        };

        Ok(McpGatewaySettings {
            sampling,
            elicitation_mode: raw.elicitation_mode,
        })
    }
}

/// MCP permission configuration for a client
///
/// Hierarchical permission system:
/// - global: applies to all MCP servers
/// - servers: per-server overrides
/// - tools: per-tool overrides (key: "server_id__tool_name")
/// - resources: per-resource overrides (key: "server_id__resource_uri")
/// - prompts: per-prompt overrides (key: "server_id__prompt_name")
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct McpPermissions {
    /// Global permission for all MCP servers
    #[serde(default)]
    pub global: PermissionState,
    /// Per-server permission overrides (server_id -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub servers: std::collections::HashMap<String, PermissionState>,
    /// Per-tool permission overrides (server_id__tool_name -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub tools: std::collections::HashMap<String, PermissionState>,
    /// Per-resource permission overrides (server_id__resource_uri -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub resources: std::collections::HashMap<String, PermissionState>,
    /// Per-prompt permission overrides (server_id__prompt_name -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub prompts: std::collections::HashMap<String, PermissionState>,
}

impl McpPermissions {
    /// Resolve the effective permission for an MCP server
    pub fn resolve_server(&self, server_id: &str) -> PermissionState {
        self.servers
            .get(server_id)
            .cloned()
            .unwrap_or(self.global.clone())
    }

    /// Resolve the effective permission for an MCP tool
    ///
    /// Resolution order: tool -> server -> global
    pub fn resolve_tool(&self, server_id: &str, tool_name: &str) -> PermissionState {
        let tool_key = format!("{}__{}", server_id, tool_name);
        if let Some(state) = self.tools.get(&tool_key) {
            return state.clone();
        }
        self.resolve_server(server_id)
    }

    /// Resolve the effective permission for an MCP resource
    pub fn resolve_resource(&self, server_id: &str, resource_uri: &str) -> PermissionState {
        let resource_key = format!("{}__{}", server_id, resource_uri);
        if let Some(state) = self.resources.get(&resource_key) {
            return state.clone();
        }
        self.resolve_server(server_id)
    }

    /// Resolve the effective permission for an MCP prompt
    pub fn resolve_prompt(&self, server_id: &str, prompt_name: &str) -> PermissionState {
        let prompt_key = format!("{}__{}", server_id, prompt_name);
        if let Some(state) = self.prompts.get(&prompt_key) {
            return state.clone();
        }
        self.resolve_server(server_id)
    }

    /// Check if a server has any enabled permissions (server-level or sub-item level)
    ///
    /// Returns true if:
    /// - The server itself is enabled (Allow/Ask), OR
    /// - Any tool under this server is explicitly enabled, OR
    /// - Any resource under this server is explicitly enabled, OR
    /// - Any prompt under this server is explicitly enabled
    pub fn has_any_enabled_for_server(&self, server_id: &str) -> bool {
        // Check server-level permission
        if self.resolve_server(server_id).is_enabled() {
            return true;
        }

        // Check if any tools for this server are enabled
        let prefix = format!("{server_id}__");
        for (key, state) in &self.tools {
            if key.starts_with(&prefix) && state.is_enabled() {
                return true;
            }
        }

        // Check if any resources for this server are enabled
        for (key, state) in &self.resources {
            if key.starts_with(&prefix) && state.is_enabled() {
                return true;
            }
        }

        // Check if any prompts for this server are enabled
        for (key, state) in &self.prompts {
            if key.starts_with(&prefix) && state.is_enabled() {
                return true;
            }
        }

        false
    }

    /// IDs of the servers a client may reach: globally enabled servers whose
    /// resolved permission (server override, else global) is enabled, or that
    /// have an explicitly enabled tool/resource/prompt. Preserves input order.
    pub fn allowed_server_ids<'a>(
        &self,
        servers: impl IntoIterator<Item = &'a McpServerConfig>,
    ) -> Vec<String> {
        servers
            .into_iter()
            .filter(|server| server.enabled && self.has_any_enabled_for_server(&server.id))
            .map(|server| server.id.clone())
            .collect()
    }

    /// Check if the client has any MCP access configured at any level
    ///
    /// Returns true if:
    /// - Global MCP permission is enabled, OR
    /// - Any server has an enabled permission, OR
    /// - Any tool/resource/prompt is explicitly enabled
    pub fn has_any_access(&self) -> bool {
        // Check global permission
        if self.global.is_enabled() {
            return true;
        }

        // Check server-level permissions
        for state in self.servers.values() {
            if state.is_enabled() {
                return true;
            }
        }

        // Check tool-level permissions
        for state in self.tools.values() {
            if state.is_enabled() {
                return true;
            }
        }

        // Check resource-level permissions
        for state in self.resources.values() {
            if state.is_enabled() {
                return true;
            }
        }

        // Check prompt-level permissions
        for state in self.prompts.values() {
            if state.is_enabled() {
                return true;
            }
        }

        false
    }
}

/// Skills permission configuration for a client
///
/// Hierarchical permission system:
/// - global: applies to all skills
/// - sources: per-source overrides (key: the configured skill source path)
/// - skills: per-skill overrides
/// - tools: per-skill-tool overrides (key: "skill_name__tool_name")
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SkillsPermissions {
    /// Global permission for all skills
    #[serde(default)]
    pub global: PermissionState,
    /// Per-source permission overrides (source path -> state). The key is the
    /// path exactly as configured in `skills.paths`.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub sources: std::collections::HashMap<String, PermissionState>,
    /// Per-skill permission overrides (skill_name -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub skills: std::collections::HashMap<String, PermissionState>,
    /// Per-skill-tool permission overrides (skill_name__tool_name -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub tools: std::collections::HashMap<String, PermissionState>,
}

impl SkillsPermissions {
    /// Resolve the effective permission for a skill source
    ///
    /// Resolution order: source -> global
    pub fn resolve_source(&self, source: &str) -> PermissionState {
        self.sources
            .get(source)
            .cloned()
            .unwrap_or(self.global.clone())
    }

    /// Resolve the effective permission for a skill loaded from `source`
    ///
    /// Resolution order: skill -> source -> global
    pub fn resolve_skill(&self, source: &str, skill_name: &str) -> PermissionState {
        self.skills
            .get(skill_name)
            .cloned()
            .unwrap_or_else(|| self.resolve_source(source))
    }

    /// Resolve the effective permission for a skill tool
    ///
    /// Resolution order: tool -> skill -> source -> global
    pub fn resolve_tool(&self, source: &str, skill_name: &str, tool_name: &str) -> PermissionState {
        let tool_key = format!("{}__{}", skill_name, tool_name);
        if let Some(state) = self.tools.get(&tool_key) {
            return state.clone();
        }
        self.resolve_skill(source, skill_name)
    }

    /// Check if a skill has any enabled permissions (skill-level or tool-level)
    ///
    /// Returns true if:
    /// - The skill itself is enabled (Allow/Ask), directly or via its source, OR
    /// - Any tool under this skill is explicitly enabled
    pub fn has_any_enabled_for_skill(&self, source: &str, skill_name: &str) -> bool {
        // Check skill-level permission
        if self.resolve_skill(source, skill_name).is_enabled() {
            return true;
        }

        // Check if any tools for this skill are enabled
        let prefix = format!("{skill_name}__");
        for (key, state) in &self.tools {
            if key.starts_with(&prefix) && state.is_enabled() {
                return true;
            }
        }

        false
    }

    /// Check if the client has any skills access configured at any level
    ///
    /// Returns true if:
    /// - Global skills permission is enabled, OR
    /// - Any source, skill or skill tool has an enabled permission
    pub fn has_any_access(&self) -> bool {
        self.global.is_enabled()
            || self
                .sources
                .values()
                .chain(self.skills.values())
                .chain(self.tools.values())
                .any(|state| state.is_enabled())
    }
}

/// Model permission configuration for a client
///
/// Hierarchical permission system:
/// - global: applies to all models
/// - providers: per-provider overrides
/// - models: per-model overrides (key: "provider__model_id")
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelPermissions {
    /// Global permission for all models
    #[serde(default)]
    pub global: PermissionState,
    /// Per-provider permission overrides (provider_name -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub providers: std::collections::HashMap<String, PermissionState>,
    /// Per-model permission overrides (provider__model_id -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub models: std::collections::HashMap<String, PermissionState>,
}

impl ModelPermissions {
    /// Resolve the effective permission for a provider
    pub fn resolve_provider(&self, provider_name: &str) -> PermissionState {
        self.providers
            .get(provider_name)
            .cloned()
            .unwrap_or(self.global.clone())
    }

    /// The entry for a model, under whichever spelling the client uses.
    ///
    /// Providers accept a model id in any letter case, and Ollama also
    /// without its `:latest` tag. The entry with the exact spelling counts
    /// first; of several other spellings, the most restrictive one.
    pub fn model_entry(&self, provider_name: &str, model_id: &str) -> Option<PermissionState> {
        fn untagged(id: &str) -> &str {
            const LATEST: &str = ":latest";
            match id.len().checked_sub(LATEST.len()) {
                Some(end) if id.is_char_boundary(end) && id[end..].eq_ignore_ascii_case(LATEST) => {
                    &id[..end]
                }
                _ => id,
            }
        }
        let model_key = format!("{}__{}", provider_name, model_id);
        if let Some(state) = self.models.get(&model_key) {
            return Some(state.clone());
        }
        self.models
            .iter()
            .filter(|(key, _)| untagged(key).eq_ignore_ascii_case(untagged(&model_key)))
            .map(|(_, state)| state.clone())
            .reduce(|a, b| a.min(&b))
    }

    /// Resolve the effective permission for a model
    ///
    /// Resolution order: model -> provider -> global
    pub fn resolve_model(&self, provider_name: &str, model_id: &str) -> PermissionState {
        self.model_entry(provider_name, model_id)
            .unwrap_or_else(|| self.resolve_provider(provider_name))
    }

    /// Check if a provider has any enabled permissions (provider-level or model-level)
    ///
    /// Returns true if:
    /// - The provider itself is enabled (Allow/Ask), OR
    /// - Any model under this provider is explicitly enabled
    pub fn has_any_enabled_for_provider(&self, provider_name: &str) -> bool {
        // Check provider-level permission
        if self.resolve_provider(provider_name).is_enabled() {
            return true;
        }

        // Check if any models for this provider are enabled
        let prefix = format!("{provider_name}__");
        for (key, state) in &self.models {
            if key.starts_with(&prefix) && state.is_enabled() {
                return true;
            }
        }

        false
    }

    /// Check if the client has any model access configured at any level
    ///
    /// Returns true if:
    /// - Global model permission is enabled, OR
    /// - Any provider has an enabled permission, OR
    /// - Any model is explicitly enabled
    pub fn has_any_access(&self) -> bool {
        // Check global permission
        if self.global.is_enabled() {
            return true;
        }

        // Check provider-level permissions
        for state in self.providers.values() {
            if state.is_enabled() {
                return true;
            }
        }

        // Check model-level permissions
        for state in self.models.values() {
            if state.is_enabled() {
                return true;
            }
        }

        false
    }
}

/// Per-client firewall rules for MCP tools and skills
///
/// Resolution order (most specific wins):
/// 1. `tool_rules["server__tool_name"]` — exact tool match
/// 2. `skill_tool_rules["skill_tool_name"]` — exact skill tool match
/// 3. `server_rules[server_id]` — server-level policy
/// 4. `skill_rules[skill_name]` — skill-level policy
/// 5. `default_policy` — fallback
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FirewallRules {
    /// Default policy when no specific rule matches (default: Allow)
    #[serde(default)]
    pub default_policy: FirewallPolicy,

    /// Per-server policies (server_id -> policy)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub server_rules: std::collections::HashMap<String, FirewallPolicy>,

    /// Per-tool policies (namespaced tool name e.g. "filesystem__write_file" -> policy)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub tool_rules: std::collections::HashMap<String, FirewallPolicy>,

    /// Per-skill policies (skill name -> policy)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub skill_rules: std::collections::HashMap<String, FirewallPolicy>,

    /// Per-skill-tool policies (skill tool name -> policy)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub skill_tool_rules: std::collections::HashMap<String, FirewallPolicy>,
}

impl FirewallRules {
    /// Resolve the effective policy for an MCP tool call
    ///
    /// Checks in order: tool_rules -> server_rules -> default_policy
    pub fn resolve_mcp_tool(&self, tool_name: &str, server_id: &str) -> &FirewallPolicy {
        // Most specific: exact tool name match
        if let Some(policy) = self.tool_rules.get(tool_name) {
            return policy;
        }
        // Server-level match
        if let Some(policy) = self.server_rules.get(server_id) {
            return policy;
        }
        // Fallback
        &self.default_policy
    }

    /// Resolve the effective policy for a skill tool call
    ///
    /// Checks in order: skill_tool_rules -> skill_rules -> default_policy
    pub fn resolve_skill_tool(&self, tool_name: &str, skill_name: &str) -> &FirewallPolicy {
        // Most specific: exact skill tool name match
        if let Some(policy) = self.skill_tool_rules.get(tool_name) {
            return policy;
        }
        // Skill-level match
        if let Some(policy) = self.skill_rules.get(skill_name) {
            return policy;
        }
        // Fallback
        &self.default_policy
    }
}

fn default_skill_tool_name() -> String {
    "SkillRead".to_string()
}

/// Skills configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillsConfig {
    /// Unified list of skill source paths (directories, zip files, .skill files)
    #[serde(default)]
    pub paths: Vec<String>,

    /// Globally disabled skill names
    #[serde(default)]
    pub disabled_skills: Vec<String>,

    /// Enable async script execution tools (default: false)
    #[serde(default)]
    pub async_enabled: bool,

    /// Tool name for the skill read meta-tool (default: "SkillRead")
    #[serde(default = "default_skill_tool_name")]
    pub tool_name: String,

    /// Migration shim: old auto_scan_directories (deserialize only)
    #[serde(default, skip_serializing)]
    pub auto_scan_directories: Vec<String>,

    /// Migration shim: old skill_paths (deserialize only)
    #[serde(default, skip_serializing)]
    pub skill_paths: Vec<String>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            disabled_skills: Vec::new(),
            async_enabled: false,
            tool_name: default_skill_tool_name(),
            auto_scan_directories: Vec::new(),
            skill_paths: Vec::new(),
        }
    }
}

/// Approval mode for coding agent tool/question approvals
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CodingAgentApprovalMode {
    /// Auto-approve all tool usage and questions (dangerous — autonomous mode)
    Allow,
    /// Show approval popup in LocalRouter UI
    Ask,
    /// Forward via MCP elicitation to the client. Not available for the tools
    /// of a session, which runs on after the client's call: those use Ask.
    #[default]
    Elicitation,
}

fn default_tool_prefix() -> String {
    "Agent".to_string()
}

/// Coding agents configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodingAgentsConfig {
    /// Migration shim: old per-agent configurations (deserialize only)
    #[serde(default, skip_serializing)]
    pub agents: Vec<CodingAgentConfig>,

    /// Migration shim: old default working directory (deserialize only)
    #[serde(default, skip_serializing)]
    pub default_working_directory: Option<String>,

    /// Maximum concurrent sessions across all agents (default: 10)
    #[serde(default = "default_max_concurrent_sessions")]
    pub max_concurrent_sessions: usize,

    /// Output ring buffer size per session in lines (default: 1000)
    #[serde(default = "default_output_buffer_size")]
    pub output_buffer_size: usize,

    /// Tool name prefix. Default: "Agent"
    /// If ends with non-alphanumeric char, suffixes are lowercase (e.g., "agent_start")
    /// If ends with alphanumeric char, suffixes are PascalCase (e.g., "AgentStart")
    #[serde(default = "default_tool_prefix")]
    pub tool_prefix: String,

    /// Approval mode for agent tool/question requests
    #[serde(default)]
    pub approval_mode: CodingAgentApprovalMode,
}

impl Default for CodingAgentsConfig {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            default_working_directory: None,
            max_concurrent_sessions: default_max_concurrent_sessions(),
            output_buffer_size: default_output_buffer_size(),
            tool_prefix: default_tool_prefix(),
            approval_mode: CodingAgentApprovalMode::default(),
        }
    }
}

fn default_max_concurrent_sessions() -> usize {
    10
}

fn default_output_buffer_size() -> usize {
    1000
}

/// Whether indexing is enabled or disabled for a given scope.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IndexingState {
    #[default]
    Enable,
    Disable,
}

impl IndexingState {
    /// Whether this is the default state (Enable).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn is_enabled(&self) -> bool {
        matches!(self, IndexingState::Enable)
    }
}

/// Unified MCP Gateway indexing permissions (GLOBAL only).
///
/// Hierarchy: global → server → tool. Absent keys inherit from parent.
/// Controls which gateway tools get their catalog entries and responses indexed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct GatewayIndexingPermissions {
    /// Global default for all gateway tools
    #[serde(default)]
    pub global: IndexingState,
    /// Per-server overrides: server_slug → state
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub servers: HashMap<String, IndexingState>,
    /// Per-tool overrides: "server_slug__tool_name" → state
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tools: HashMap<String, IndexingState>,
}

impl GatewayIndexingPermissions {
    /// Whether these are the default permissions (global Enable, no overrides).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Resolve the indexing state for a specific tool.
    /// Checks: tool override → server override → global default.
    pub fn resolve_tool(&self, server_slug: &str, tool_name: &str) -> &IndexingState {
        // Check tool-level override (namespaced as "server_slug__tool_name")
        let tool_key = format!("{}__{}", server_slug, tool_name);
        if let Some(state) = self.tools.get(&tool_key) {
            return state;
        }
        // Check server-level override
        if let Some(state) = self.servers.get(server_slug) {
            return state;
        }
        // Fall back to global
        &self.global
    }

    /// Resolve the indexing state for a server (used for server welcome text).
    /// Checks: server override → global default.
    pub fn resolve_server(&self, server_slug: &str) -> &IndexingState {
        if let Some(state) = self.servers.get(server_slug) {
            return state;
        }
        &self.global
    }

    /// Whether a tool's output should be indexed.
    pub fn is_tool_eligible(&self, server_slug: &str, tool_name: &str) -> bool {
        self.resolve_tool(server_slug, tool_name).is_enabled()
    }

    /// Whether a server's welcome content should be indexed.
    pub fn is_server_eligible(&self, server_slug: &str) -> bool {
        self.resolve_server(server_slug).is_enabled()
    }

    /// Returns true if any indexing is enabled at any level (global, server, or tool).
    pub fn has_any_enabled(&self) -> bool {
        if self.global.is_enabled() {
            return true;
        }
        self.servers.values().any(|s| s.is_enabled()) || self.tools.values().any(|s| s.is_enabled())
    }
}

/// Client Tools indexing permissions — global default + per-tool overrides.
///
/// Used both in global config (just `global`) and per-client (global override + tools).
/// Absent keys inherit: tool → client global → config global.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientToolsIndexingPermissions {
    /// Client-level override. None = inherit from global config default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<IndexingState>,
    /// Per-tool overrides: tool_name → state
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tools: HashMap<String, IndexingState>,
}

impl ClientToolsIndexingPermissions {
    /// Resolve the indexing state for a specific client tool.
    /// Checks: tool override → self.global → global_default.
    pub fn resolve_tool<'a>(
        &'a self,
        tool_name: &str,
        global_default: &'a IndexingState,
    ) -> &'a IndexingState {
        if let Some(state) = self.tools.get(tool_name) {
            return state;
        }
        if let Some(ref state) = self.global {
            return state;
        }
        global_default
    }

    /// Whether a client tool's output should be indexed.
    pub fn is_tool_eligible(&self, tool_name: &str, global_default: &IndexingState) -> bool {
        self.resolve_tool(tool_name, global_default).is_enabled()
    }
}

fn default_search_tool_name() -> String {
    "IndexSearch".to_string()
}

fn default_read_tool_name() -> String {
    "IndexRead".to_string()
}

/// Context management configuration (native FTS5 search & catalog compression).
///
/// When enabled, uses a per-session native ContentStore for FTS5 search,
/// content indexing, and progressive catalog compression to reduce
/// context window consumption.
///
/// Fields equal to their default are not written to the config file, so a
/// later change of a default reaches every user who never changed it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextManagementConfig {
    /// Enable catalog compression (defer tools/resources/prompts behind ctx_search)
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub catalog_compression: bool,

    /// Progressive catalog compression kicks in above this byte threshold
    #[serde(
        default = "default_catalog_threshold_bytes",
        skip_serializing_if = "is_default_catalog_threshold_bytes"
    )]
    pub catalog_threshold_bytes: usize,

    /// Compress individual tool/resource/prompt responses above this byte threshold
    #[serde(
        default = "default_response_threshold_bytes",
        skip_serializing_if = "is_default_response_threshold_bytes"
    )]
    pub response_threshold_bytes: usize,

    /// Unified MCP Gateway indexing permissions (GLOBAL only)
    #[serde(
        default,
        skip_serializing_if = "GatewayIndexingPermissions::is_default"
    )]
    pub gateway_indexing: GatewayIndexingPermissions,

    /// Built-in virtual MCP server indexing permissions
    #[serde(
        default,
        skip_serializing_if = "GatewayIndexingPermissions::is_default"
    )]
    pub virtual_indexing: GatewayIndexingPermissions,

    /// Default On/Off for client tool indexing (all clients)
    #[serde(default, skip_serializing_if = "IndexingState::is_default")]
    pub client_tools_indexing_default: IndexingState,

    /// Search tool name (default: "IndexSearch")
    #[serde(
        default = "default_search_tool_name",
        skip_serializing_if = "is_default_search_tool_name"
    )]
    pub search_tool_name: String,

    /// Read tool name (default: "IndexRead")
    #[serde(
        default = "default_read_tool_name",
        skip_serializing_if = "is_default_read_tool_name"
    )]
    pub read_tool_name: String,

    /// Enable semantic vector search (hybrid FTS5 + embeddings) globally.
    /// When true and the embedding model is downloaded, all ContentStore instances
    /// (session + memory) use both keyword (FTS5) and vector (cosine similarity) matching.
    #[serde(
        default = "default_vector_search_enabled",
        skip_serializing_if = "is_default_vector_search_enabled"
    )]
    pub vector_search_enabled: bool,
}

/// Per-client context management overrides passed through the gateway API.
/// `None` fields fall back to the global `ContextManagementConfig` defaults.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextManagementOverrides {
    pub context_management_enabled: Option<bool>,
    pub catalog_compression_enabled: Option<bool>,
}

impl ContextManagementConfig {
    /// Whether every field holds its default (the section is then omitted).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Context management is implicitly enabled when any indexing is configured.
    pub fn is_enabled(&self) -> bool {
        self.gateway_indexing.has_any_enabled()
            || self.virtual_indexing.has_any_enabled()
            || self.client_tools_indexing_default.is_enabled()
    }
}

impl Default for ContextManagementConfig {
    fn default() -> Self {
        Self {
            catalog_compression: true,
            catalog_threshold_bytes: default_catalog_threshold_bytes(),
            response_threshold_bytes: default_response_threshold_bytes(),
            gateway_indexing: GatewayIndexingPermissions::default(),
            virtual_indexing: GatewayIndexingPermissions::default(),
            client_tools_indexing_default: IndexingState::default(),
            search_tool_name: default_search_tool_name(),
            read_tool_name: default_read_tool_name(),
            vector_search_enabled: default_vector_search_enabled(),
        }
    }
}

/// Catalogs up to 16 KB stay whole; smaller thresholds hid the tools of
/// nearly every catalog behind search.
pub fn default_catalog_threshold_bytes() -> usize {
    16 * 1024
}

/// Responses up to 16 KB (~4K tokens) reach the model whole; compressing
/// smaller ones only made models read them straight back.
pub fn default_response_threshold_bytes() -> usize {
    16 * 1024
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_default_catalog_threshold_bytes(v: &usize) -> bool {
    *v == default_catalog_threshold_bytes()
}

fn is_default_response_threshold_bytes(v: &usize) -> bool {
    *v == default_response_threshold_bytes()
}

fn is_default_search_tool_name(v: &str) -> bool {
    v == default_search_tool_name()
}

fn is_default_read_tool_name(v: &str) -> bool {
    v == default_read_tool_name()
}

fn is_default_vector_search_enabled(v: &bool) -> bool {
    *v == default_vector_search_enabled()
}

/// Configuration for a single coding agent.
/// An agent is implicitly enabled if its binary is installed on the system.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodingAgentConfig {
    /// Which agent this configures
    pub agent_type: CodingAgentType,

    /// Default working directory for this agent's sessions
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,

    /// Default model override
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,

    /// Default permission mode for new sessions
    #[serde(default)]
    pub permission_mode: CodingPermissionMode,

    /// Extra environment variables to set when spawning
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub env: std::collections::HashMap<String, String>,

    /// Custom binary path (auto-detected if not set)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

/// Supported coding agent types
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CodingAgentType {
    ClaudeCode,
    GeminiCli,
    Codex,
    Amp,
    Aider,
    Cursor,
    Opencode,
    QwenCode,
    Copilot,
    Droid,
    Antigravity,
}

impl CodingAgentType {
    /// Tool name prefix (used in MCP tool names like `{prefix}_start`)
    pub fn tool_prefix(&self) -> &str {
        match self {
            CodingAgentType::ClaudeCode => "claude_code",
            CodingAgentType::GeminiCli => "gemini_cli",
            CodingAgentType::Codex => "codex",
            CodingAgentType::Amp => "amp",
            CodingAgentType::Aider => "aider",
            CodingAgentType::Cursor => "cursor",
            CodingAgentType::Opencode => "opencode",
            CodingAgentType::QwenCode => "qwen_code",
            CodingAgentType::Copilot => "copilot",
            CodingAgentType::Droid => "droid",
            CodingAgentType::Antigravity => "antigravity",
        }
    }

    /// Human-readable display name
    pub fn display_name(&self) -> &str {
        match self {
            CodingAgentType::ClaudeCode => "Claude Code",
            CodingAgentType::GeminiCli => "Gemini CLI",
            CodingAgentType::Codex => "Codex",
            CodingAgentType::Amp => "Amp",
            CodingAgentType::Aider => "Aider",
            CodingAgentType::Cursor => "Cursor",
            CodingAgentType::Opencode => "Opencode",
            CodingAgentType::QwenCode => "Qwen Code",
            CodingAgentType::Copilot => "Copilot",
            CodingAgentType::Droid => "Droid",
            CodingAgentType::Antigravity => "Antigravity",
        }
    }

    /// CLI binary name for auto-detection
    pub fn binary_name(&self) -> &str {
        match self {
            CodingAgentType::ClaudeCode => "claude",
            CodingAgentType::GeminiCli => "gemini",
            CodingAgentType::Codex => "codex",
            CodingAgentType::Amp => "amp",
            CodingAgentType::Aider => "aider",
            CodingAgentType::Cursor => "cursor",
            CodingAgentType::Opencode => "opencode",
            CodingAgentType::QwenCode => "qwen",
            CodingAgentType::Copilot => "copilot",
            CodingAgentType::Droid => "droid",
            CodingAgentType::Antigravity => "agy",
        }
    }

    /// Short description of the agent
    pub fn description(&self) -> &str {
        match self {
            CodingAgentType::ClaudeCode => "Anthropic's agentic coding tool. Operates directly in your terminal, understanding your codebase and executing commands.",
            CodingAgentType::GeminiCli => "Google's AI coding assistant for the command line, powered by Gemini models. Superseded by Antigravity.",
            CodingAgentType::Codex => "OpenAI's autonomous coding agent that can write, run, and debug code in a sandboxed environment.",
            CodingAgentType::Amp => "Sourcegraph's AI coding agent for multi-step code tasks with full project context.",
            CodingAgentType::Aider => "AI pair programming in your terminal. Works with most LLMs, supports Git integration.",
            CodingAgentType::Cursor => "Cursor's CLI agent for AI-powered code editing and generation.",
            CodingAgentType::Opencode => "Open-source terminal AI coding assistant with multi-provider support.",
            CodingAgentType::QwenCode => "Alibaba's coding agent powered by Qwen models.",
            CodingAgentType::Copilot => "GitHub Copilot's CLI extension for terminal-based code assistance.",
            CodingAgentType::Droid => "Autonomous coding agent with a focus on full-stack development.",
            CodingAgentType::Antigravity => "Google's terminal coding agent (`agy`), the successor to Gemini CLI.",
        }
    }

    /// Whether the agent supports model selection via CLI
    pub fn supports_model_selection(&self) -> bool {
        matches!(
            self,
            CodingAgentType::ClaudeCode
                | CodingAgentType::GeminiCli
                | CodingAgentType::Codex
                | CodingAgentType::Aider
                | CodingAgentType::Opencode
                | CodingAgentType::Antigravity
        )
    }

    /// Which permission modes the agent supports
    pub fn supported_permission_modes(&self) -> Vec<CodingPermissionMode> {
        match self {
            CodingAgentType::ClaudeCode => vec![
                CodingPermissionMode::Auto,
                CodingPermissionMode::Supervised,
                CodingPermissionMode::Plan,
            ],
            CodingAgentType::Codex => {
                vec![CodingPermissionMode::Auto, CodingPermissionMode::Supervised]
            }
            // agy has --dangerously-skip-permissions and --mode plan.
            CodingAgentType::Antigravity => vec![
                CodingPermissionMode::Auto,
                CodingPermissionMode::Supervised,
                CodingPermissionMode::Plan,
            ],
            // aider has --yes-always, but no plan mode.
            CodingAgentType::Aider => {
                vec![CodingPermissionMode::Auto, CodingPermissionMode::Supervised]
            }
            _ => vec![CodingPermissionMode::Supervised],
        }
    }

    /// Version flag for the CLI binary (used to detect version)
    pub fn version_flag(&self) -> &str {
        match self {
            CodingAgentType::Aider => "--version",
            _ => "--version",
        }
    }

    /// All known agent types
    pub fn all() -> &'static [CodingAgentType] {
        &[
            CodingAgentType::ClaudeCode,
            CodingAgentType::GeminiCli,
            CodingAgentType::Codex,
            CodingAgentType::Amp,
            CodingAgentType::Aider,
            CodingAgentType::Cursor,
            CodingAgentType::Opencode,
            CodingAgentType::QwenCode,
            CodingAgentType::Copilot,
            CodingAgentType::Droid,
            CodingAgentType::Antigravity,
        ]
    }
}

impl std::fmt::Display for CodingAgentType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// Permission mode for coding agent sessions
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodingPermissionMode {
    /// Auto-approve all tool usage
    Auto,
    /// Require approval for tool usage
    #[default]
    Supervised,
    /// Plan-only mode
    Plan,
}

/// Per-client permissions for coding agents
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CodingAgentsPermissions {
    /// Global permission for all coding agents (default: Off)
    #[serde(default)]
    pub global: PermissionState,
    /// Per-agent overrides (agent tool_prefix -> state)
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub agents: std::collections::HashMap<String, PermissionState>,
}

impl CodingAgentsPermissions {
    /// Check if any agent access is possible
    pub fn has_any_access(&self) -> bool {
        self.global.is_enabled() || self.agents.values().any(|s| s.is_enabled())
    }
}

fn default_marketplace_search_tool_name() -> String {
    "MarketplaceSearch".to_string()
}

fn default_marketplace_install_tool_name() -> String {
    "MarketplaceInstall".to_string()
}

/// Marketplace configuration for MCP server and skill discovery
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketplaceConfig {
    /// Whether MCP marketplace is enabled
    #[serde(default)]
    pub mcp_enabled: bool,

    /// Whether Skills marketplace is enabled
    #[serde(default)]
    pub skills_enabled: bool,

    /// Legacy field for backward-compatible deserialization
    #[serde(default, skip_serializing)]
    pub enabled: bool,

    /// MCP server registry URL
    #[serde(default = "default_marketplace_registry_url")]
    pub registry_url: String,

    /// Skill source repos to browse
    #[serde(default = "default_marketplace_skill_sources")]
    pub skill_sources: Vec<MarketplaceSkillSource>,

    /// Search tool name (default: "MarketplaceSearch")
    #[serde(default = "default_marketplace_search_tool_name")]
    pub search_tool_name: String,

    /// Install tool name (default: "MarketplaceInstall")
    #[serde(default = "default_marketplace_install_tool_name")]
    pub install_tool_name: String,
}

impl Default for MarketplaceConfig {
    fn default() -> Self {
        Self {
            mcp_enabled: false,
            skills_enabled: false,
            enabled: false,
            registry_url: default_marketplace_registry_url(),
            skill_sources: default_marketplace_skill_sources(),
            search_tool_name: default_marketplace_search_tool_name(),
            install_tool_name: default_marketplace_install_tool_name(),
        }
    }
}

fn default_marketplace_registry_url() -> String {
    "https://registry.modelcontextprotocol.io/v0.1/servers".to_string()
}

fn default_marketplace_skill_sources() -> Vec<MarketplaceSkillSource> {
    vec![
        MarketplaceSkillSource {
            repo_url: "https://github.com/anthropics/skills".to_string(),
            branch: "main".to_string(),
            path: "skills".to_string(),
            label: "Anthropic".to_string(),
        },
        MarketplaceSkillSource {
            repo_url: "https://github.com/vercel-labs/agent-skills".to_string(),
            branch: "main".to_string(),
            path: "skills".to_string(),
            label: "Vercel".to_string(),
        },
        MarketplaceSkillSource {
            repo_url: "https://github.com/openai/skills".to_string(),
            branch: "main".to_string(),
            path: "skills/.curated".to_string(),
            label: "OpenAI".to_string(),
        },
        MarketplaceSkillSource {
            repo_url: "https://github.com/microsoft/agent-skills".to_string(),
            branch: "main".to_string(),
            path: ".github/skills".to_string(),
            label: "Microsoft".to_string(),
        },
        MarketplaceSkillSource {
            repo_url: "https://github.com/sickn33/antigravity-awesome-skills".to_string(),
            branch: "main".to_string(),
            path: "skills".to_string(),
            label: "Antigravity".to_string(),
        },
    ]
}

/// A skill source repository configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MarketplaceSkillSource {
    /// GitHub repository URL
    pub repo_url: String,

    /// Branch to use (default: main)
    #[serde(default = "default_main_branch")]
    pub branch: String,

    /// Path within the repo containing skills
    #[serde(default)]
    pub path: String,

    /// Human-readable label for this source
    pub label: String,
}

fn default_main_branch() -> String {
    "main".to_string()
}

/// GuardRails configuration for LLM-based content safety
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuardrailsConfig {
    /// Migration shim: old master toggle (deserialize only, not serialized)
    #[serde(default, skip_serializing)]
    pub enabled: bool,

    /// Scan outgoing requests before sending to provider
    #[serde(default = "default_true")]
    pub scan_requests: bool,

    /// Migration shim: old scan_responses (deserialize only, not serialized)
    #[serde(default, skip_serializing)]
    pub scan_responses: bool,

    /// Configured safety models
    #[serde(default = "default_safety_models")]
    pub safety_models: Vec<SafetyModelConfig>,

    /// Default category actions for all clients. Per-client overrides take precedence.
    #[serde(default)]
    pub category_actions: Vec<CategoryActionEntry>,

    /// Default confidence threshold for flagging (0.0-1.0)
    #[serde(default = "default_confidence_threshold")]
    pub default_confidence_threshold: f32,

    /// Run guardrails in parallel with LLM request, buffering response until safe (default: true).
    /// Falls back to sequential when side effects are detected (e.g. web search tools, Perplexity Sonar).
    /// For MCP via LLM, guardrails run in parallel but gate before tool execution.
    #[serde(default = "default_true")]
    pub parallel_guardrails: bool,

    /// Enable the /v1/moderations API endpoint.
    /// When enabled, uses configured safety models to serve moderation requests
    /// in OpenAI-compatible format. Requires auth.
    #[serde(default = "default_true")]
    pub moderation_api_enabled: bool,
}

fn default_confidence_threshold() -> f32 {
    0.5
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scan_requests: true,
            scan_responses: false,
            safety_models: default_safety_models(),
            category_actions: vec![],
            default_confidence_threshold: default_confidence_threshold(),
            parallel_guardrails: true,
            moderation_api_enabled: true,
        }
    }
}

/// Per-client guardrails configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientGuardrailsConfig {
    /// Migration shim: old enabled flag (deserialize only, not serialized).
    #[serde(default, skip_serializing)]
    pub enabled: bool,
    /// Per-category actions override: None = inherit global defaults, Some = client-specific.
    #[serde(default)]
    pub category_actions: Option<Vec<CategoryActionEntry>>,
}

/// Configuration for a single safety model
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SafetyModelConfig {
    /// Unique identifier (e.g. "granite_guardian_2b")
    pub id: String,
    /// Display name
    pub label: String,
    /// Model type: "llama_guard_4", "shield_gemma", "nemotron", "granite_guardian"
    pub model_type: String,
    /// Whether this safety model is active. Disabled models stay in config
    /// but are skipped during guardrails checks.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Use existing provider (e.g. "ollama", "openrouter")
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Model name on the provider (e.g. "granite3-guardian:2b")
    #[serde(default)]
    pub model_name: Option<String>,
    /// Override the global confidence threshold for this model
    #[serde(default)]
    pub confidence_threshold: Option<f32>,
    /// Subset of categories to enable (None = all)
    #[serde(default)]
    pub enabled_categories: Option<Vec<String>>,
    /// Custom prompt template with `{content}` placeholder (for custom model_type)
    #[serde(default)]
    pub prompt_template: Option<String>,
    /// Safe indicator string in model output (e.g. "safe")
    #[serde(default)]
    pub safe_indicator: Option<String>,
    /// Regex to extract category from model output
    #[serde(default)]
    pub output_regex: Option<String>,
    /// Custom mapping from native model labels to safety categories
    #[serde(default)]
    pub category_mapping: Option<Vec<CategoryMappingEntry>>,
}

/// Mapping from a model's native output label to a normalized safety category
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CategoryMappingEntry {
    /// The label as output by the model (e.g. "S1", "violence")
    pub native_label: String,
    /// The normalized safety category (e.g. "violent_crimes", "hate")
    pub safety_category: String,
}

/// Per-category action configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CategoryActionEntry {
    /// SafetyCategory serialized name (e.g. "violent_crimes", "hate")
    pub category: String,
    /// Action: "allow", "notify", "ask", "block"
    #[serde(default = "default_category_action")]
    pub action: String,
}

fn default_category_action() -> String {
    "allow".to_string()
}

/// Default safety models: empty list.
/// Predefined models are catalog entries shown in the picker UI, not active models.
fn default_safety_models() -> Vec<SafetyModelConfig> {
    vec![]
}

/// Prompt compression configuration (LLMLingua-2 via Candle)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PromptCompressionConfig {
    /// Enable prompt compression globally (default: false)
    #[serde(default)]
    pub enabled: bool,

    /// Model for LLMLingua-2: "bert" (660MB, BERT Base Multilingual) or "xlm-roberta" (2.2GB, XLM-RoBERTa Large)
    #[serde(default = "default_compression_model_size")]
    pub model_size: String,

    /// Default compression rate (0.0-1.0, lower = more compression, default: 0.5)
    #[serde(default = "default_compression_rate")]
    pub default_rate: f32,

    /// Compress system prompts too (default: false)
    #[serde(default)]
    pub compress_system_prompt: bool,

    /// Minimum messages before compression activates (default: 6)
    #[serde(default = "default_min_messages")]
    pub min_messages: u32,

    /// Keep last N messages uncompressed (default: 4)
    #[serde(default = "default_preserve_recent")]
    pub preserve_recent: u32,

    /// Minimum word count for a message to be compressed (default: 5)
    #[serde(default = "default_min_message_words")]
    pub min_message_words: u32,

    /// Preserve quoted text and code blocks during compression (default: true)
    #[serde(default = "default_true")]
    pub preserve_quoted_text: bool,

    /// Prepend [abridged] to each compressed message (default: true)
    #[serde(default = "default_true")]
    pub compression_notice: bool,
}

fn default_compression_model_size() -> String {
    "bert".to_string()
}

fn default_compression_rate() -> f32 {
    0.8
}

fn default_min_messages() -> u32 {
    6
}

fn default_preserve_recent() -> u32 {
    4
}

fn default_min_message_words() -> u32 {
    5
}

impl Default for PromptCompressionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_size: default_compression_model_size(),
            default_rate: default_compression_rate(),
            compress_system_prompt: false,
            min_messages: default_min_messages(),
            preserve_recent: default_preserve_recent(),
            min_message_words: default_min_message_words(),
            preserve_quoted_text: true,
            compression_notice: true,
        }
    }
}

/// Per-client prompt compression configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientPromptCompressionConfig {
    /// Enable compression for this client (None=inherit global, Some(bool)=override)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// JSON repair configuration (automatic JSON healing for LLM responses)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRepairConfig {
    /// Enable JSON repair globally (default: true)
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Repair JSON syntax errors: trailing commas, unescaped chars,
    /// missing brackets, markdown wrappers (default: true)
    #[serde(default = "default_true")]
    pub syntax_repair: bool,

    /// Coerce JSON values to match expected schema (default: true)
    /// Requires response_format with json_schema to be effective
    #[serde(default = "default_true")]
    pub schema_coercion: bool,

    /// Remove fields not present in the schema (default: false)
    #[serde(default)]
    pub strip_extra_fields: bool,

    /// Add default values for missing required fields (default: true)
    #[serde(default = "default_true")]
    pub add_defaults: bool,

    /// Normalize enum values (case-insensitive matching) (default: true)
    #[serde(default = "default_true")]
    pub normalize_enums: bool,
}

impl Default for JsonRepairConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            syntax_repair: true,
            schema_coercion: true,
            strip_extra_fields: false,
            add_defaults: true,
            normalize_enums: true,
        }
    }
}

/// Per-client JSON repair configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientJsonRepairConfig {
    /// Enable JSON repair for this client (None=inherit global, Some(bool)=override)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,

    /// Override syntax repair setting
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syntax_repair: Option<bool>,

    /// Override schema coercion setting
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_coercion: Option<bool>,
}

/// Secret scanning action: what to do when a potential secret is detected
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SecretScanAction {
    /// Replace detected secrets with restorable LocalRouter references.
    Redact,
    /// Block the request and show a popup for user decision
    Ask,
    /// Allow the request but show a notification
    #[default]
    Notify,
    /// No scanning
    Off,
}

/// Secret scanning configuration (global)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SecretScanningConfig {
    /// What action to take when a secret is detected
    #[serde(default)]
    pub action: SecretScanAction,

    /// Minimum Shannon entropy for a match to be considered valid (global only)
    #[serde(default = "default_entropy_threshold")]
    pub entropy_threshold: f32,

    /// Whether to scan system messages (default: false)
    #[serde(default)]
    pub scan_system_messages: bool,

    /// Allowlist regex patterns that exclude matches (global only)
    #[serde(default)]
    pub allowlist: Vec<String>,

    /// Strict streaming for the HTTPS proxy (global only). Request bodies
    /// above the stream lag (16 MiB) are normally forwarded while they
    /// upload, staying 16 MiB behind detection, so a secret that first
    /// becomes detectable more than 16 MiB after an earlier occurrence of it
    /// can have that occurrence forwarded. Strict mode holds such bodies
    /// (encrypted on disk beyond RAM) until the whole body was scanned and
    /// every Ask answered, for Redact and Ask. Off by default.
    #[serde(default)]
    pub strict_streaming: bool,
}

impl SecretScanningConfig {
    /// A client can enable inspection even while the global default is Off.
    pub fn enabled_for_any_client(&self, clients: &[Client]) -> bool {
        self.action != SecretScanAction::Off
            || clients.iter().any(|client| {
                client
                    .secret_scanning
                    .action
                    .as_ref()
                    .is_some_and(|action| *action != SecretScanAction::Off)
            })
    }
}

impl Default for SecretScanningConfig {
    fn default() -> Self {
        Self {
            action: SecretScanAction::Notify,
            entropy_threshold: default_entropy_threshold(),
            scan_system_messages: false,
            allowlist: Vec::new(),
            strict_streaming: false,
        }
    }
}

fn default_entropy_threshold() -> f32 {
    3.5
}

/// Per-client secret scanning configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientSecretScanningConfig {
    /// Override action for this client (None = inherit global)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<SecretScanAction>,

    /// Random salt (base64) for this client's dismissed-secret digests.
    /// Generated on the first dismissal; absent until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismiss_salt: Option<String>,

    /// Secrets the user has permanently ignored for this client.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_secrets: Vec<DismissedSecret>,
}

/// A secret permanently ignored for one client.
///
/// The secret itself is never written here — only a salted PBKDF2 digest (see
/// `lr_secret_scanner::dismissal`), so the config file cannot give a reader
/// back the credential. `hint` is the same masked preview already shown in the
/// approval popup and recorded in monitor events, kept so the user can tell
/// entries apart when reviewing or resetting them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DismissedSecret {
    /// Redact this value instead of ignoring it. Legacy entries remain ignored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redact: bool,
    /// Stable identifier, used to remove a single entry.
    pub id: String,
    /// Base64 PBKDF2-HMAC-SHA256 digest of the secret.
    pub hash: String,
    /// Iterations used for this entry, so the cost can be raised later without
    /// invalidating digests written by older versions.
    pub iterations: u32,
    /// Rule that matched, for display.
    pub rule_id: String,
    /// Human-readable rule description, for display.
    pub rule_description: String,
    /// Masked preview of the value (e.g. `AKIA**********MPLE`).
    pub hint: String,
    /// RFC3339 timestamp of when it was dismissed.
    pub dismissed_at: String,
}

// ============================================================================
// Memory Configuration (Zillis memsearch integration)
// ============================================================================

/// Global memory configuration. Memory is enabled per-client, not globally.
///
/// Memory uses native FTS5 full-text search (no external dependencies).
/// Transcripts are indexed automatically and searchable immediately.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemoryConfig {
    /// Whether LLM-based compaction is enabled (default: false).
    /// When false, expired sessions are archived without summarization.
    #[serde(default)]
    pub compaction_enabled: bool,

    /// Compaction LLM model for session summarization, routed through LocalRouter.
    /// Format: "provider/model" (e.g., "anthropic/claude-haiku-4-5-20251001").
    /// None = compaction disabled (raw transcripts kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_model: Option<String>,

    /// Allow the compaction model to use thinking/reasoning (default: false).
    /// When false, sends think=false to providers that support it (e.g., Ollama).
    /// Reasoning models may spend their entire token budget on thinking, leaving
    /// the summary empty, so this is off by default.
    #[serde(default)]
    pub compaction_thinking: bool,

    /// Number of search results to return (default: 5)
    #[serde(default = "default_memory_top_k")]
    pub search_top_k: usize,

    /// Session inactivity timeout in minutes (default: 180 = 3 hours)
    #[serde(default = "default_session_inactivity_minutes")]
    pub session_inactivity_minutes: u64,

    /// Max session duration in minutes (default: 480 = 8 hours)
    #[serde(default = "default_max_session_minutes")]
    pub max_session_minutes: u64,

    /// Tool name for recall (default: "MemoryRecall")
    #[serde(default = "default_memory_recall_tool_name")]
    pub recall_tool_name: String,

    // Legacy fields — kept for backwards-compatible deserialization, ignored at runtime.
    // vector_search_enabled moved to ContextManagementConfig (global setting).
    #[serde(default, skip_serializing)]
    pub vector_search_enabled: Option<bool>,
    #[serde(default, skip_serializing)]
    pub embedding_model: Option<String>,
    #[serde(default, skip_serializing)]
    pub embedding: Option<serde_json::Value>,
    #[serde(default, skip_serializing)]
    pub compaction: Option<serde_json::Value>,
    #[serde(default, skip_serializing)]
    pub auto_start_daemon: Option<bool>,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            compaction_enabled: false,
            compaction_model: None,
            compaction_thinking: false,
            search_top_k: default_memory_top_k(),
            session_inactivity_minutes: default_session_inactivity_minutes(),
            max_session_minutes: default_max_session_minutes(),
            recall_tool_name: default_memory_recall_tool_name(),
            vector_search_enabled: None,
            embedding_model: None,
            embedding: None,
            compaction: None,
            auto_start_daemon: None,
        }
    }
}

fn default_memory_top_k() -> usize {
    5
}

fn default_session_inactivity_minutes() -> u64 {
    180
}

fn default_max_session_minutes() -> u64 {
    480
}

fn default_memory_recall_tool_name() -> String {
    "MemorySearch".to_string()
}

fn default_vector_search_enabled() -> bool {
    true
}

/// MCP via LLM configuration (experimental agentic orchestrator)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpViaLlmConfig {
    /// Session TTL in seconds (default: 3600 = 60 minutes since last activity)
    #[serde(default = "default_mcp_via_llm_session_ttl")]
    pub session_ttl_seconds: u64,

    /// Maximum concurrent sessions (default: 100)
    #[serde(default = "default_mcp_via_llm_max_sessions")]
    pub max_concurrent_sessions: usize,

    /// Maximum agentic loop iterations per request (default: 4, minimum: 1)
    #[serde(default = "default_mcp_via_llm_max_iterations")]
    pub max_loop_iterations: u32,

    /// Maximum total timeout for the agentic loop in seconds (default: 300)
    #[serde(default = "default_mcp_via_llm_max_timeout")]
    pub max_loop_timeout_seconds: u64,
}

fn default_mcp_via_llm_session_ttl() -> u64 {
    3600
}
fn default_mcp_via_llm_max_sessions() -> usize {
    100
}
fn default_mcp_via_llm_max_iterations() -> u32 {
    4
}
fn default_mcp_via_llm_max_timeout() -> u64 {
    300
}

impl Default for McpViaLlmConfig {
    fn default() -> Self {
        Self {
            session_ttl_seconds: default_mcp_via_llm_session_ttl(),
            max_concurrent_sessions: default_mcp_via_llm_max_sessions(),
            max_loop_iterations: default_mcp_via_llm_max_iterations(),
            max_loop_timeout_seconds: default_mcp_via_llm_max_timeout(),
        }
    }
}

/// Deserializer for SkillsAccess (migration shim)
pub(crate) fn deserialize_skills_access<'de, D>(deserializer: D) -> Result<SkillsAccess, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::{self, Visitor};

    struct SkillsAccessVisitor;

    impl<'de> Visitor<'de> for SkillsAccessVisitor {
        type Value = SkillsAccess;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter
                .write_str("'none', 'all', or an object with 'specific' key containing skill names")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            match v {
                "none" => Ok(SkillsAccess::None),
                "all" => Ok(SkillsAccess::All),
                _ => Err(E::custom(format!("unknown variant: {}", v))),
            }
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut specific: Option<Vec<String>> = None;
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "specific" | "Specific" => {
                        specific = Some(map.next_value()?);
                    }
                    _ => {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                }
            }
            match specific {
                Some(skills) => Ok(SkillsAccess::Specific(skills)),
                None => Err(de::Error::custom("expected 'specific' key in map")),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(SkillsAccess::None)
        }
    }

    deserializer.deserialize_any(SkillsAccessVisitor)
}

/// Client mode determines which features are exposed to the client
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientMode {
    /// Full access to both LLM routing and MCP features
    #[default]
    Both,
    /// Only LLM routing (no MCP servers or skills)
    LlmOnly,
    /// Only MCP proxy (no LLM model access)
    McpOnly,
    /// MCP tools injected into LLM requests, executed server-side (experimental)
    McpViaLlm,
}

/// LLM access mode for a client (one half of the former `ClientMode`).
///
/// Splits the LLM axis from the MCP axis so the two can be configured
/// independently. See [`McpMode`] for the other axis.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmMode {
    /// No LLM access (native `/v1` endpoints denied).
    Off,
    /// Native gateway: client calls LocalRouter's `/v1` endpoints directly.
    /// This is the historical "on" behavior.
    #[default]
    Gateway,
    /// HTTPS inspection proxy: the client points `HTTPS_PROXY` at LocalRouter,
    /// which decrypts and inspects the traffic (monitor + metrics) and can
    /// apply the firewall — allow/ask/deny, model enforcement, and request
    /// transforms — before forwarding. Aliases keep old split configs loading.
    #[serde(alias = "proxy_inspect", alias = "proxy_rewrite")]
    Proxy,
    /// Reverse proxy: LocalRouter listens on a local LLM provider's original
    /// port and transparently forwards every request to that provider, which
    /// has been relocated to a different port. Apps keep pointing at the
    /// original address and gain monitoring/metrics without any change.
    /// Requires [`Client::reverse_proxy`] to be set.
    ReverseProxy,
}

/// MCP access mode for a client (one half of the former `ClientMode`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum McpMode {
    /// No MCP access (direct MCP endpoints denied).
    Off,
    /// Direct MCP proxy: client speaks MCP to LocalRouter's `/mcp` endpoints.
    /// This is the historical "on" behavior.
    #[default]
    Gateway,
    /// MCP tools injected into LLM chat requests and executed server-side
    /// (the former `McpViaLlm`). Requires [`LlmMode::Gateway`].
    ViaLlm,
}

/// Reverse-proxy binding for a client in [`LlmMode::ReverseProxy`].
///
/// LocalRouter binds `listen_host:listen_port` — the address the wrapped
/// provider *used* to occupy — and forwards everything to `upstream_url`,
/// where the provider now actually listens.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientReverseProxy {
    /// Address LocalRouter binds (the provider's original host).
    #[serde(default = "default_reverse_listen_host")]
    pub listen_host: String,
    /// Port LocalRouter binds (the provider's original port, e.g. 11434).
    pub listen_port: u16,
    /// Where the relocated provider now listens, e.g. `http://127.0.0.1:11435`.
    pub upstream_url: String,
    /// Provider instance this wraps, so relocation can keep the provider's
    /// own `base_url` pointing at the new upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_instance: Option<String>,
    /// The user stopped the listener or undid the wrapping: it stays off,
    /// also after a restart, until they start or wrap again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

fn default_reverse_listen_host() -> String {
    "127.0.0.1".to_string()
}

impl ClientReverseProxy {
    /// Upstream base URL without a trailing slash.
    pub fn upstream_base(&self) -> &str {
        self.upstream_url.trim_end_matches('/')
    }
}

impl ClientMode {
    /// Map the legacy single-axis mode to the new (LLM, MCP) pair.
    /// Used by config migration and the deserialize-only shim.
    pub fn split(self) -> (LlmMode, McpMode) {
        match self {
            ClientMode::Both => (LlmMode::Gateway, McpMode::Gateway),
            ClientMode::LlmOnly => (LlmMode::Gateway, McpMode::Off),
            ClientMode::McpOnly => (LlmMode::Off, McpMode::Gateway),
            ClientMode::McpViaLlm => (LlmMode::Gateway, McpMode::ViaLlm),
        }
    }
}

/// Unified client configuration (replaces ApiKeyConfig and OAuthClientConfig)
///
/// A client can access both LLM routing and MCP servers using a single secret.
/// Supports two authentication methods:
/// 1. Direct Bearer Token: Authorization: Bearer {client_secret}
/// 2. OAuth Client Credentials: Get temporary token via POST /oauth/token
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Client {
    #[serde(
        default,
        skip_serializing_if = "crate::ClientSecurityConfig::is_default"
    )]
    pub security: crate::ClientSecurityConfig,
    /// Unique identifier (internal, UUID)
    pub id: String,

    /// Human-readable name
    pub name: String,

    /// Whether this client is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Migration shim: old LLM providers access (deserialize only)
    /// Use model_permissions instead
    #[serde(default, skip_serializing)]
    pub allowed_llm_providers: Vec<String>,

    /// Migration shim: old MCP server access (deserialize only)
    /// Use mcp_permissions instead
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "deserialize_mcp_server_access"
    )]
    pub mcp_server_access: McpServerAccess,

    /// Tool Responses Indexing for this client: large tool responses are
    /// indexed and replaced with a preview.
    /// None = inherit global setting (on when any indexing is enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_management_enabled: Option<bool>,

    /// MCP Catalog Indexing for this client: the tool/resource/prompt catalog
    /// is indexed and deferred behind the search tool. Independent of
    /// `context_management_enabled`.
    /// None = inherit global `context_management.catalog_compression`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_compression_enabled: Option<bool>,

    /// Per-client client tools indexing overrides (MCP via LLM only).
    /// None = no overrides, inherit global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_tools_indexing: Option<ClientToolsIndexingPermissions>,

    /// Migration shim: old skills access (deserialize only)
    /// Use skills_permissions instead
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "deserialize_skills_access"
    )]
    pub skills_access: SkillsAccess,

    /// When this client was created
    pub created_at: DateTime<Utc>,

    /// Last time this client was used
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,

    /// Reference to the routing strategy this client uses (required)
    pub strategy_id: String,

    /// MCP filesystem roots override (per-client)
    /// If None, uses global roots from AppConfig
    /// If Some, replaces global roots entirely for this client
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<RootConfig>>,

    /// Migration shim: old per-client sampling permission (deserialize only)
    /// Use mcp_gateway.sampling_permission instead
    #[serde(default = "default_ask", skip_serializing)]
    pub mcp_sampling_permission: PermissionState,

    /// Migration shim: old per-client elicitation permission (deserialize only)
    /// Use mcp_gateway.elicitation_mode instead
    #[serde(default = "default_ask", skip_serializing)]
    pub mcp_elicitation_permission: PermissionState,

    /// Maximum tokens per sampling request (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_sampling_max_tokens: Option<u32>,

    /// Maximum sampling requests per hour (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_sampling_rate_limit: Option<u32>,

    /// Migration shim: old sampling enabled flag (deserialize only)
    #[serde(default, skip_serializing)]
    pub mcp_sampling_enabled: bool,

    /// Migration shim: old sampling requires approval flag (deserialize only)
    #[serde(default = "default_true", skip_serializing)]
    pub mcp_sampling_requires_approval: bool,

    /// Firewall rules for MCP tool/skill access control
    /// Controls per-tool Allow/Ask/Deny policies
    #[serde(default)]
    pub firewall: FirewallRules,

    /// Migration shim: old marketplace enabled flag (deserialize only)
    /// Use marketplace_permission instead
    #[serde(default, skip_serializing)]
    pub marketplace_enabled: bool,

    /// Unified MCP permissions (hierarchical Allow/Ask/Off)
    #[serde(default)]
    pub mcp_permissions: McpPermissions,

    /// Unified Skills permissions (hierarchical Allow/Ask/Off)
    #[serde(default)]
    pub skills_permissions: SkillsPermissions,

    /// Migration shim: old client-level model permissions (deserialize only)
    /// Model permissions now live on the Strategy
    #[serde(default, skip_serializing)]
    pub model_permissions: ModelPermissions,

    /// Marketplace permission state (Allow/Ask/Off)
    #[serde(default)]
    pub marketplace_permission: PermissionState,

    /// Migration shim: old hierarchical coding agents permissions (deserialize only)
    #[serde(default, skip_serializing)]
    pub coding_agents_permissions: CodingAgentsPermissions,

    /// Coding agent permission (Allow/Ask/Off)
    #[serde(default)]
    pub coding_agent_permission: PermissionState,

    /// Which coding agent type this client uses (None = not selected)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent_type: Option<CodingAgentType>,

    /// Migration shim: legacy single-axis client mode (deserialize only).
    /// Replaced by `llm_mode` + `mcp_mode`; read by `migrate_to_v27`.
    #[serde(default, skip_serializing)]
    pub client_mode: ClientMode,

    /// LLM access mode (Off / Gateway / HTTPS Proxy).
    #[serde(default)]
    pub llm_mode: LlmMode,

    /// MCP access mode (Off / Gateway / via LLM).
    #[serde(default)]
    pub mcp_mode: McpMode,

    /// Template ID used to create this client (e.g., "claude-code", "cursor")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,

    /// Auto-sync external app config files when models/secrets/config change.
    /// Only effective when template_id is set.
    #[serde(default)]
    pub sync_config: bool,

    /// Reverse-proxy binding (required when `llm_mode` is
    /// [`LlmMode::ReverseProxy`], ignored otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_proxy: Option<ClientReverseProxy>,

    /// Migration shim: old guardrails_enabled (deserialize only, not serialized)
    #[serde(default, skip_serializing)]
    pub guardrails_enabled: Option<bool>,

    /// Per-client guardrails configuration
    #[serde(default)]
    pub guardrails: ClientGuardrailsConfig,

    /// Per-client prompt compression configuration
    #[serde(default)]
    pub prompt_compression: ClientPromptCompressionConfig,

    /// Per-client JSON repair configuration
    #[serde(default)]
    pub json_repair: ClientJsonRepairConfig,

    /// Per-client secret scanning configuration
    #[serde(default)]
    pub secret_scanning: ClientSecretScanningConfig,

    /// Enable persistent memory for this client (default: disabled)
    /// When enabled, conversations are recorded and stored locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_enabled: Option<bool>,

    /// Folder name for persistent memory storage (slug derived from client name).
    /// Persisted so renaming the client doesn't lose memory data.
    /// Generated once at creation; never changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_folder: Option<String>,

    /// Push Relay permissions (client → server → event type). Empty = inherit
    /// the global default everywhere.
    #[serde(default, skip_serializing_if = "crate::PushPermissions::is_empty")]
    pub push_permissions: crate::PushPermissions,

    /// Webhook callback URLs the user approved for this client.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push_webhook_urls: Vec<String>,
}

impl Client {
    /// Memory folder name (slug if set, falls back to UUID for legacy clients).
    pub fn memory_folder_name(&self) -> &str {
        self.memory_folder.as_deref().unwrap_or(&self.id)
    }

    /// Native LLM gateway is active (client calls `/v1` endpoints directly).
    pub fn llm_gateway_enabled(&self) -> bool {
        self.llm_mode == LlmMode::Gateway
    }

    /// Client routes LLM traffic through the HTTPS inspection proxy.
    pub fn llm_proxy_enabled(&self) -> bool {
        self.llm_mode == LlmMode::Proxy
    }

    /// Client wraps a local provider port via the reverse proxy.
    pub fn llm_reverse_proxy_enabled(&self) -> bool {
        self.llm_mode == LlmMode::ReverseProxy
    }

    /// The reverse-proxy binding, only when the mode actually uses it.
    pub fn active_reverse_proxy(&self) -> Option<&ClientReverseProxy> {
        if self.llm_reverse_proxy_enabled() {
            self.reverse_proxy.as_ref()
        } else {
            None
        }
    }

    /// Direct MCP access is active (client speaks MCP to `/mcp`).
    pub fn mcp_direct_enabled(&self) -> bool {
        self.mcp_mode == McpMode::Gateway
    }

    /// MCP tools are injected into LLM chat and executed server-side.
    pub fn is_mcp_via_llm(&self) -> bool {
        self.mcp_mode == McpMode::ViaLlm
    }

    /// Reconstruct the legacy [`ClientMode`] for MCP gateway internals that
    /// still thread a single enum for sampling/elicitation behavior. The MCP
    /// gateway only distinguishes the MCP-relevant cases, so the LLM proxy
    /// modes collapse onto the nearest legacy equivalent (they don't affect
    /// MCP sampling/elicitation).
    pub fn effective_client_mode(&self) -> ClientMode {
        match (self.llm_mode, self.mcp_mode) {
            (_, McpMode::ViaLlm) => ClientMode::McpViaLlm,
            (LlmMode::Gateway, McpMode::Gateway) => ClientMode::Both,
            (LlmMode::Gateway, McpMode::Off) => ClientMode::LlmOnly,
            // LLM off/proxy with direct MCP → behaves like MCP-only for the gateway.
            (_, McpMode::Gateway) => ClientMode::McpOnly,
            // Degenerate (no MCP, no native LLM) — validation forbids Off+Off,
            // so this only arises for proxy-LLM clients; treat as LLM-only.
            (_, McpMode::Off) => ClientMode::LlmOnly,
        }
    }
}

/// MCP server configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerConfig {
    /// Unique identifier
    pub id: String,

    /// Human-readable name
    pub name: String,

    /// Transport type (STDIO or HTTP/SSE only)
    pub transport: McpTransportType,

    /// Transport-specific configuration
    pub transport_config: McpTransportConfig,

    /// Manual authentication configuration
    /// How LocalRouter authenticates TO this MCP server (outbound)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_config: Option<McpAuthConfig>,

    /// Auto-discovered OAuth configuration (legacy, for auto-detection)
    /// Populated automatically if server has .well-known/oauth-protected-resource
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovered_oauth: Option<McpOAuthDiscovery>,

    /// Legacy OAuth configuration (deprecated, use discovered_oauth)
    /// This field is kept for backward compatibility during migration
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    pub oauth_config: Option<McpOAuthConfig>,

    /// Whether the server is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// One process or connection for all clients, instead of one for each.
    /// For servers that keep nothing per client.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share_connection: bool,

    /// Stop the server after this many minutes without use and start it when
    /// a tool is called. Clients see its tools meanwhile. `None`: it runs for
    /// as long as clients are connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_after_minutes: Option<u32>,

    /// Creation timestamp
    pub created_at: DateTime<Utc>,

    /// What the server offered when it last initialised. Machine-recorded
    /// derived state: excluded from the server's identity
    /// ([`McpServerConfig::same_connection`]) and written without notifying
    /// the UI of a config change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_snapshot: Option<crate::UpstreamCapabilitySnapshot>,
}

/// MCP transport type
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportType {
    /// STDIO transport (spawn subprocess with piped stdin/stdout)
    Stdio,

    /// HTTP with Server-Sent Events (new naming convention)
    #[serde(alias = "sse")]
    HttpSse,

    /// WebSocket transport (bidirectional real-time communication)
    WebSocket,

    /// Server-Sent Events (HTTP + SSE) - DEPRECATED, use HttpSse
    #[deprecated(note = "Use HttpSse instead")]
    #[serde(skip_deserializing)]
    Sse,
}

/// Transport-specific configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransportConfig {
    /// STDIO process configuration
    Stdio {
        /// Full command to execute (parsed using shell-words at runtime)
        /// Example: "npx -y @modelcontextprotocol/server-filesystem /tmp"
        command: String,
        /// Legacy: Command arguments (deprecated, use command string instead)
        /// Kept for backward compatibility with existing configs
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Base environment variables (auth env vars go in McpAuthConfig::EnvVars)
        #[serde(default)]
        env: std::collections::HashMap<String, String>,
        /// Fallback working directory when the client directory cannot be detected.
        ///
        /// `None` (the default) means the user's home directory — see
        /// [`default_mcp_working_dir`]. LocalRouter runs as a background app
        /// whose own CWD is `/` on a GUI launch, so the inherited directory is
        /// never meaningful; servers that resolve relative paths, look for
        /// `.env`/config files, or let `npx` find a local `node_modules` need a
        /// stable, writable directory instead.
        ///
        /// A leading `~` is expanded to the home directory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },

    /// HTTP with Server-Sent Events configuration (new naming)
    #[serde(alias = "sse")]
    HttpSse {
        /// Server URL
        url: String,
        /// Base headers (auth headers go in McpAuthConfig::CustomHeaders or BearerToken)
        #[serde(default)]
        headers: std::collections::HashMap<String, String>,
    },

    /// WebSocket configuration
    WebSocket {
        /// WebSocket server URL (ws:// or wss://)
        url: String,
        /// HTTP headers to send during WebSocket handshake
        #[serde(default)]
        headers: std::collections::HashMap<String, String>,
    },

    /// SSE configuration - DEPRECATED, use HttpSse
    #[serde(skip_deserializing)]
    Sse {
        /// Server URL
        url: String,
        /// HTTP headers
        #[serde(default)]
        headers: std::collections::HashMap<String, String>,
    },
}

impl McpTransportConfig {
    /// Parse STDIO command into executable and arguments.
    ///
    /// Supports two formats for backward compatibility:
    /// 1. New format: Single command string parsed using shell-words
    ///    Example: "npx -y @modelcontextprotocol/server-filesystem /tmp"
    /// 2. Legacy format: Separate command + args fields
    ///
    /// Returns (executable, args, env) or error if parsing fails.
    #[allow(clippy::type_complexity)]
    pub fn parse_stdio_command(
        &self,
    ) -> Result<
        (
            String,
            Vec<String>,
            std::collections::HashMap<String, String>,
        ),
        String,
    > {
        match self {
            McpTransportConfig::Stdio {
                command, args, env, ..
            } => {
                // If legacy args are provided, use them directly
                if !args.is_empty() {
                    return Ok((command.clone(), args.clone(), env.clone()));
                }

                // Parse the command string using shell-words
                let parts = shell_words::split(command)
                    .map_err(|e| format!("Failed to parse command '{}': {}", command, e))?;

                if parts.is_empty() {
                    return Err("Command is empty".to_string());
                }

                let executable = parts[0].clone();
                let parsed_args = parts[1..].to_vec();

                Ok((executable, parsed_args, env.clone()))
            }
            _ => Err("Not a STDIO transport".to_string()),
        }
    }

    /// Resolve the working directory a STDIO server should be spawned in.
    ///
    /// Returns the configured `cwd` (with a leading `~` expanded) when one is
    /// set and non-blank, otherwise the default working directory. Returns
    /// `None` only for non-STDIO transports, or when the home directory cannot
    /// be determined and no explicit `cwd` was configured — in which case the
    /// caller should fall back to inheriting.
    pub fn resolve_stdio_cwd(&self) -> Option<std::path::PathBuf> {
        match self {
            McpTransportConfig::Stdio { cwd, .. } => match cwd {
                Some(dir) if !dir.trim().is_empty() => Some(expand_tilde(dir.trim())),
                _ => default_mcp_working_dir(),
            },
            _ => None,
        }
    }
}

/// Default working directory for STDIO MCP servers: the user's home directory.
///
/// Works across platforms — `dirs::home_dir` maps to `$HOME` on macOS/Linux and
/// the `Known Folder` profile path (`C:\Users\<name>`) on Windows.
pub fn default_mcp_working_dir() -> Option<std::path::PathBuf> {
    dirs::home_dir()
}

/// Expand a leading `~` (alone or followed by a separator) to the home directory.
///
/// Any other path — absolute or relative — is returned unchanged.
pub fn expand_tilde(path: &str) -> std::path::PathBuf {
    let Some(rest) = path.strip_prefix('~') else {
        return std::path::PathBuf::from(path);
    };
    // Only expand `~` and `~/...` — leave `~user` to the OS (we cannot resolve it).
    let rest = match rest {
        "" => "",
        r if r.starts_with('/') || r.starts_with('\\') => &r[1..],
        _ => return std::path::PathBuf::from(path),
    };

    match dirs::home_dir() {
        Some(home) if rest.is_empty() => home,
        Some(home) => home.join(rest),
        None => std::path::PathBuf::from(path),
    }
}

/// OAuth configuration for MCP server (auto-discovered)
///
/// Discovered via /.well-known/oauth-protected-resource endpoint
/// This is the legacy auto-discovery format, kept for compatibility
/// Client credentials stored in keychain service "LocalRouter-McpServerTokens"
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpOAuthConfig {
    /// Authorization endpoint URL
    pub auth_url: String,

    /// Token endpoint URL
    pub token_url: String,

    /// OAuth scopes
    #[serde(default)]
    pub scopes: Vec<String>,

    /// OAuth client_id for this MCP server
    pub client_id: String,

    /// Reference to client_secret in keychain (using server ID as key)
    /// Actual secret stored in keychain, not here
    #[serde(skip)]
    pub client_secret_ref: String,
}

/// Authentication configuration for MCP servers (outbound authentication)
///
/// Configures how LocalRouter authenticates TO external MCP servers.
/// This is separate from how clients authenticate TO LocalRouter (see Client struct).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpAuthConfig {
    /// No authentication required
    None,

    /// Bearer token authentication (Authorization: Bearer {token})
    BearerToken {
        /// Reference to token in keychain
        /// Stored in keyring: service="LocalRouter-McpServers", account=server.id
        token_ref: String,
    },

    /// Custom headers (can include auth headers)
    CustomHeaders {
        /// Map of header name → keychain reference key
        /// Actual header values are stored in keychain (service: "LocalRouter-McpServers")
        header_refs: std::collections::HashMap<String, String>,
    },

    /// Pre-registered OAuth credentials (client credentials flow)
    #[serde(alias = "oauth")]
    OAuth {
        /// OAuth client ID
        client_id: String,

        /// Reference to client secret in keychain
        client_secret_ref: String,

        /// Authorization endpoint URL
        auth_url: String,

        /// Token endpoint URL
        token_url: String,

        /// OAuth scopes to request
        scopes: Vec<String>,
    },

    /// OAuth with browser-based authorization code flow (PKCE)
    /// For user-interactive authentication (GitHub, GitLab, etc.)
    #[serde(rename = "oauth_browser")]
    OAuthBrowser {
        /// OAuth client ID (public)
        client_id: String,

        /// Reference to client secret in keychain
        /// Stored in keyring: service="LocalRouter-McpServers", account="{server_id}_client_secret"
        client_secret_ref: String,

        /// Authorization endpoint URL
        auth_url: String,

        /// Token endpoint URL
        token_url: String,

        /// OAuth scopes to request
        scopes: Vec<String>,

        /// Redirect URI (usually http://localhost:8080/callback)
        /// Must match OAuth app registration
        redirect_uri: String,

        /// Authorization server issuer identifier, when known (RFC 8414).
        /// Used to validate the `iss` authorization-response parameter
        /// (RFC 9207) and to bind cached credentials to their issuer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issuer: Option<String>,
    },

    /// Environment variables (for STDIO only)
    /// Can include API keys, tokens, etc.
    EnvVars {
        /// Map of env var name → keychain reference key
        /// Actual env var values are stored in keychain (service: "LocalRouter-McpServers")
        env_refs: std::collections::HashMap<String, String>,
    },
}

/// Auto-discovered OAuth information (from .well-known endpoint)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpOAuthDiscovery {
    /// Authorization endpoint URL
    pub auth_url: String,

    /// Token endpoint URL
    pub token_url: String,

    /// Supported OAuth scopes
    pub scopes_supported: Vec<String>,

    /// Grant types advertised by the authorization server. Empty when unspecified.
    #[serde(default)]
    pub grant_types_supported: Vec<String>,

    /// When this was discovered
    pub discovered_at: DateTime<Utc>,
}

/// Rate limiter configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RateLimiter {
    /// Type of rate limit
    pub limit_type: RateLimitType,

    /// Limit value
    pub value: f64,

    /// Time window in seconds
    pub time_window_seconds: u64,
}

/// Rate limit type
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitType {
    /// Requests per time window
    Requests,
    /// Input tokens per time window
    InputTokens,
    /// Output tokens per time window
    OutputTokens,
    /// Total tokens per time window
    TotalTokens,
    /// Cost in USD per time window
    Cost,
}

/// What to do when free-tier models are exhausted
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FreeTierFallback {
    /// Return 429 error (no fallback)
    #[default]
    Off,
    /// Show approval popup before using paid models
    Ask,
    /// Automatically proceed with paid models
    Allow,
}

/// Free tier type for a provider
///
/// Providers have fundamentally different free tier models. This enum captures
/// all the variants with a common abstraction.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FreeTierKind {
    /// No known free tier. Always treated as paid.
    #[default]
    None,
    /// Local / self-hosted. Always free, no limits from provider.
    AlwaysFreeLocal,
    /// Subscription-based. Free within existing subscription.
    Subscription,
    /// Rate-limited free access (RPM/RPD/TPM) but no dollar credits.
    /// Used by: Gemini, Groq, Cerebras, Mistral, Cohere
    RateLimitedFree {
        /// Max requests per minute (0 = not tracked)
        #[serde(default)]
        max_rpm: u32,
        /// Max requests per day (0 = not tracked)
        #[serde(default)]
        max_rpd: u32,
        /// Max tokens per minute (0 = not tracked)
        #[serde(default)]
        max_tpm: u64,
        /// Max tokens per day (0 = not tracked)
        #[serde(default)]
        max_tpd: u64,
        /// Monthly call limit (0 = not tracked, Cohere: 1000)
        #[serde(default)]
        max_monthly_calls: u32,
        /// Monthly token limit (0 = not tracked, Mistral: 1B)
        #[serde(default)]
        max_monthly_tokens: u64,
    },
    /// Credit-based free tier (e.g. OpenRouter, xAI, DeepInfra)
    CreditBased {
        /// Budget in USD
        budget_usd: f64,
        /// Reset period
        reset_period: FreeTierResetPeriod,
        /// How credits are tracked
        detection: CreditDetection,
    },
    /// Specific free models only (e.g. Together AI free model, OpenRouter
    /// models listed at $0).
    ///
    /// A model is decided by, in order: `excluded_models` (never free),
    /// `free_model_patterns` (always free), the first enabled rule in `rules`
    /// that matches, else not free.
    FreeModelsOnly {
        /// Model ids that are always free: exact ids, or globs where `*`
        /// matches any run of characters. Always written to the file: builds
        /// before free-model rules require it.
        #[serde(default)]
        free_model_patterns: Vec<String>,
        /// Model ids (or globs) that are never free; checked first
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        excluded_models: Vec<String>,
        /// Ordered rules for the remaining models; the first enabled rule
        /// that matches decides
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<FreeModelRule>,
        /// Rate limits on free models (0 = not tracked)
        #[serde(default)]
        max_rpm: u32,
    },
}

/// One rule deciding whether models of a `FreeModelsOnly` provider are free.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FreeModelRule {
    /// Disabled rules are skipped
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// What a match means
    #[serde(default)]
    pub effect: FreeModelRuleEffect,
    /// The condition a model must meet
    pub when: FreeModelCondition,
    /// Optional note shown in the UI
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// What a matching rule decides.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FreeModelRuleEffect {
    /// Matching models are free
    #[default]
    Include,
    /// Matching models are not free
    Exclude,
    /// An effect this version does not know; a match makes the model not
    /// free
    #[serde(other)]
    Unknown,
}

/// The condition of a free-model rule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FreeModelCondition {
    /// The model id matches a pattern
    ModelId {
        pattern: String,
        #[serde(default)]
        syntax: ModelIdPatternSyntax,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        case_insensitive: bool,
    },
    /// A field of the model's entry in the provider's model listing,
    /// addressed by a JSON Pointer (RFC 6901, e.g. `/tier`), compared with
    /// `value`
    Field {
        pointer: String,
        op: FieldOp,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        value: serde_json::Value,
    },
    /// A JSONPath filter expression (RFC 9535) over the model's listing
    /// entry, where `@` is the model (e.g. `@.tier == 'free'`)
    JsonPath { expression: String },
    /// The model costs nothing: input and output price are $0 in the first
    /// of `sources` that has a price for it
    ZeroPrice {
        #[serde(default = "default_price_sources")]
        sources: Vec<PriceSource>,
        /// JSON Pointer to the input price in the listing entry, when the
        /// listing does not use the usual `pricing` object
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_pointer: Option<String>,
        /// JSON Pointer to the output price in the listing entry
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_pointer: Option<String>,
    },
    /// A condition this version does not know; never makes a model free
    #[serde(other)]
    Unsupported,
}

/// How a model id pattern is read.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelIdPatternSyntax {
    /// The whole id equals the pattern
    Exact,
    /// `*` matches any run of characters; the rest must match exactly
    #[default]
    Glob,
    /// A regular expression found anywhere in the id (anchor with `^…$`)
    Regex,
    /// A syntax this version does not know
    #[serde(other)]
    Unknown,
}

/// Comparison of a listing field with a rule's value.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FieldOp {
    /// Present and not null
    Exists,
    /// Absent or null
    NotExists,
    Equals,
    NotEquals,
    /// String contains the value, or array has an element equal to it
    Contains,
    /// String matches the value as a regular expression
    Matches,
    #[serde(rename = "lt")]
    LessThan,
    #[serde(rename = "lte")]
    LessOrEqual,
    #[serde(rename = "gt")]
    GreaterThan,
    #[serde(rename = "gte")]
    GreaterOrEqual,
    /// An operator this version does not know
    #[serde(other)]
    Unknown,
}

/// Where a zero-price rule looks for a model's price.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    /// The price set for the model on the provider's Models tab
    PricingOverride,
    /// The price in the provider's model listing
    ProviderListing,
    /// A source this version does not know (skipped)
    #[serde(other)]
    Unknown,
}

fn default_price_sources() -> Vec<PriceSource> {
    vec![PriceSource::PricingOverride, PriceSource::ProviderListing]
}

/// Reset period for credit-based free tiers
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FreeTierResetPeriod {
    /// Resets daily
    Daily,
    /// Resets monthly
    Monthly,
    /// One-time credits, never resets
    Never,
}

/// How credit-based free tier usage is detected
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CreditDetection {
    /// All accounting is local (Together, DeepInfra, startup grants)
    LocalOnly,
    /// Use provider's built-in API (OpenRouter `/api/v1/key`)
    ProviderApi,
    /// Custom HTTP endpoint for checking credits
    CustomEndpoint {
        /// URL to check credits
        url: String,
        /// HTTP method (GET or POST)
        method: String,
        /// Headers with {{API_KEY}} template support
        #[serde(default)]
        headers: Vec<(String, String)>,
        /// JSONPath-like dotted path to extract remaining credits
        #[serde(skip_serializing_if = "Option::is_none")]
        remaining_credits_path: Option<String>,
        /// JSONPath-like dotted path to extract total credits
        #[serde(skip_serializing_if = "Option::is_none")]
        total_credits_path: Option<String>,
        /// JSONPath-like dotted path to extract is_free_tier flag
        #[serde(skip_serializing_if = "Option::is_none")]
        is_free_tier_path: Option<String>,
    },
}

/// Provider configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    /// Provider name
    pub name: String,

    /// Provider type
    pub provider_type: ProviderType,

    /// Whether the provider is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Provider-specific configuration (flexible JSON/YAML object)
    ///
    /// Each provider can define its own configuration structure. Common examples:
    ///
    /// **OpenAI:**
    /// ```yaml
    /// provider_config:
    ///   base_url: "https://api.openai.com/v1"  # Custom endpoint
    ///   organization: "org-xyz"                 # Organization ID
    ///   timeout_seconds: 30                     # Request timeout
    /// ```
    ///
    /// **Anthropic:**
    /// ```yaml
    /// provider_config:
    ///   base_url: "https://api.anthropic.com/v1"
    ///   version: "2023-06-01"                   # API version
    /// ```
    ///
    /// **Gemini:**
    /// ```yaml
    /// provider_config:
    ///   base_url: "https://generativelanguage.googleapis.com/v1beta"
    /// ```
    ///
    /// **OpenRouter:**
    /// ```yaml
    /// provider_config:
    ///   app_name: "My Application"
    ///   app_url: "https://myapp.com"
    ///   extra_headers:
    ///     X-Custom: "value"
    /// ```
    ///
    /// **Ollama:**
    /// ```yaml
    /// provider_config:
    ///   base_url: "http://localhost:11434"
    ///   timeout_seconds: 120
    /// ```
    ///
    /// If `None`, providers use their default configuration.
    /// Providers should implement `from_config()` to parse this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_config: Option<serde_json::Value>,

    /// API key reference name for system keyring lookup
    ///
    /// This is the name used to store/retrieve the actual API key from the system keyring:
    /// - macOS: Keychain
    /// - Windows: Credential Manager
    /// - Linux: Secret Service / keyutils
    ///
    /// If `None`, the provider's `name` field is used as the keyring lookup name.
    /// The actual API key is NEVER stored in this config - only in the secure system keyring.
    ///
    /// Use `providers::key_storage` module to manage provider API keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,

    /// Free tier configuration for this provider instance.
    /// If None, uses the provider type's default free tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_tier: Option<FreeTierKind>,

    /// Which of this provider's models are offered and how they are described:
    /// manual models, per-model visibility and per-model overrides. Omitted
    /// from the file while it holds nothing.
    #[serde(default, skip_serializing_if = "ProviderModelSettings::is_default")]
    pub models: ProviderModelSettings,
}

/// Per-provider model list settings, applied on top of the models the
/// provider lists (its "discovered" models).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProviderModelSettings {
    /// Whether discovered models that have no entry of their own are offered.
    /// `None` uses the provider's default: on, except for a listing the
    /// provider marks as not reflecting what is installed (FastFlowLM's full
    /// catalog), where it is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_new_models: Option<bool>,

    /// Per-model entries: manual models, visibility and overrides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ModelEntry>,
}

impl ProviderModelSettings {
    /// True when nothing is configured (the block is not written to disk).
    pub fn is_default(&self) -> bool {
        self.show_new_models.is_none() && self.entries.is_empty()
    }

    /// The entry for a model id, if any (exact match).
    pub fn entry(&self, model_id: &str) -> Option<&ModelEntry> {
        self.entries.iter().find(|e| e.id == model_id)
    }

    /// Drop entries that carry no information, and merge duplicate ids
    /// (the last one wins), so the saved block stays minimal.
    pub fn normalized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut kept: Vec<ModelEntry> = Vec::new();
        for entry in self.entries.into_iter().rev() {
            let mut entry = entry;
            entry.id = entry.id.trim().to_string();
            if entry.id.is_empty() || entry.is_empty() || !seen.insert(entry.id.clone()) {
                continue;
            }
            if entry
                .display_name
                .as_deref()
                .is_some_and(|n| n.trim().is_empty())
            {
                entry.display_name = None;
            }
            kept.push(entry);
        }
        kept.reverse();
        self.entries = kept;
        self
    }
}

/// One model's settings within a provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelEntry {
    /// Model id as sent to the provider
    pub id: String,

    /// Added by hand: offered even when the provider does not list it
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,

    /// Explicit visibility; `None` follows `show_new_models` (manual models
    /// are shown)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,

    /// Display name override
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,

    /// Context window override, in tokens
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,

    /// Capabilities override; replaces the listed/derived set entirely
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<ModelCapabilityKind>>,

    /// Price override for this model on this provider instance
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricingOverride>,
}

impl ModelEntry {
    /// Whether any override (beyond visibility) is set.
    pub fn has_overrides(&self) -> bool {
        self.display_name.is_some()
            || self.context_window.is_some()
            || self.capabilities.is_some()
            || self.pricing.is_some()
    }

    /// An entry that changes nothing.
    pub fn is_empty(&self) -> bool {
        !self.manual && self.enabled.is_none() && !self.has_overrides()
    }
}

/// A model capability, as stored in per-model capability overrides.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ModelCapabilityKind {
    Chat,
    Completion,
    Embedding,
    Vision,
    FunctionCalling,
    Audio,
    TextToSpeech,
    Decision,
    ImageGeneration,
    /// A capability written by a newer version; ignored
    #[serde(other)]
    Unknown,
}

/// Provider type
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderType {
    /// Local Ollama instance
    Ollama,
    /// Local LM Studio instance
    #[serde(rename = "lmstudio")]
    LMStudio,
    /// OpenAI API
    OpenAI,
    /// OpenRouter proxy
    OpenRouter,
    /// Anthropic API
    Anthropic,
    /// Gemini API
    Gemini,
    /// Groq API
    Groq,
    /// Mistral API
    Mistral,
    /// Cohere API
    Cohere,
    /// Together AI API
    TogetherAI,
    /// Perplexity API
    Perplexity,
    /// DeepInfra API
    DeepInfra,
    /// Cerebras API
    Cerebras,
    /// xAI API
    #[allow(clippy::upper_case_acronyms)]
    XAI,
    /// Local Jan.ai instance
    Jan,
    /// Local GPT4All instance
    #[serde(rename = "gpt4all")]
    GPT4All,
    /// Local LocalAI instance
    #[serde(rename = "localai")]
    LocalAI,
    /// Local llama.cpp server instance
    #[serde(rename = "llamacpp")]
    LlamaCpp,
    /// GitHub Models inference
    #[serde(rename = "github_models")]
    GitHubModels,
    /// NVIDIA NIM inference
    #[serde(rename = "nvidia_nim")]
    NvidiaNim,
    /// Cloudflare Workers AI
    #[serde(rename = "cloudflare_ai")]
    CloudflareAI,
    /// LLM7.io inference
    #[serde(rename = "llm7")]
    Llm7,
    /// Kluster AI inference
    #[serde(rename = "kluster_ai")]
    KlusterAI,
    /// Hugging Face Inference
    #[serde(rename = "huggingface")]
    HuggingFace,
    /// Zhipu AI (GLM models)
    #[serde(rename = "zhipu")]
    Zhipu,
    /// DigitalOcean Gradient inference (OpenAI-compatible, https://inference.do-ai.run/v1)
    #[serde(rename = "digitalocean")]
    DigitalOcean,
    /// OpenCode Zen (OpenAI-compatible, https://opencode.ai/zen/v1)
    #[serde(rename = "opencode_zen")]
    OpenCodeZen,
    /// OpenCode Go subscription (OpenAI-compatible, https://opencode.ai/zen/go/v1)
    #[serde(rename = "opencode_go")]
    OpenCodeGo,
    /// ChatGPT Plus / Pro subscription (codex_cli OAuth → chatgpt.com/backend-api/codex)
    ///
    /// Distinct from `OpenAI` because it routes to a different
    /// upstream (chatgpt.com backend-api/codex) and uses OAuth
    /// rather than an API key. The factory key
    /// (`openai-chatgpt-plus`) doesn't share metadata or pricing
    /// with the platform OpenAI provider.
    #[serde(
        rename = "openai-chatgpt-plus",
        alias = "chatgpt_plus",
        alias = "ChatGPTPlus"
    )]
    ChatGPTPlus,
    /// TypeSafe hosted Jev (System One decisions)
    #[serde(rename = "typesafe")]
    TypeSafe,
    /// Laya decision model via laya-serve (System One decisions)
    #[serde(rename = "laya")]
    Laya,
    /// Kev decision models via kev.serve (System One decisions)
    #[serde(rename = "kev")]
    Kev,
    /// Any server implementing POST /v1/systemone
    #[serde(rename = "systemone_compatible")]
    SystemOneCompatible,
    /// Von decision model, run by LocalRouter (Local Embedded provider)
    #[serde(rename = "von")]
    Von,
    /// Decider decision models, run by LocalRouter (Local Embedded provider)
    #[serde(rename = "decider")]
    Decider,
    /// Ollaya decision-model server, run by LocalRouter (Local Embedded provider)
    #[serde(rename = "ollaya")]
    Ollaya,
    /// llama.cpp server run by LocalRouter with in-app models (Local Embedded provider)
    #[serde(rename = "llamacpp_embedded")]
    LlamaCppEmbedded,
    /// stable-diffusion.cpp image generation run by LocalRouter (Local Embedded provider)
    #[serde(rename = "sdcpp_embedded")]
    SdCppEmbedded,
    /// LLM Gateway (llmgateway.io)
    #[serde(rename = "llmgateway")]
    LlmGateway,
    /// Vercel AI Gateway
    #[serde(rename = "vercel_ai_gateway")]
    VercelAiGateway,
    /// FastFlowLM local server (AMD Ryzen AI NPU, OpenAI-compatible)
    #[serde(rename = "fastflowlm")]
    FastFlowLM,
    /// Custom provider
    Custom,
}

impl ProviderType {
    /// The provider factory id this config type is created with
    /// (`openrouter`, `openai_compatible`, ...), which is not always its
    /// serialized name (`open_router`, `custom`).
    pub fn factory_id(&self) -> &'static str {
        match self {
            ProviderType::Ollama => "ollama",
            ProviderType::LMStudio => "lmstudio",
            ProviderType::OpenAI => "openai",
            ProviderType::Anthropic => "anthropic",
            ProviderType::Gemini => "gemini",
            ProviderType::OpenRouter => "openrouter",
            ProviderType::Groq => "groq",
            ProviderType::Mistral => "mistral",
            ProviderType::Cohere => "cohere",
            ProviderType::TogetherAI => "togetherai",
            ProviderType::Perplexity => "perplexity",
            ProviderType::DeepInfra => "deepinfra",
            ProviderType::Cerebras => "cerebras",
            ProviderType::XAI => "xai",
            ProviderType::Jan => "jan",
            ProviderType::GPT4All => "gpt4all",
            ProviderType::LocalAI => "localai",
            ProviderType::LlamaCpp => "llamacpp",
            ProviderType::GitHubModels => "github_models",
            ProviderType::NvidiaNim => "nvidia_nim",
            ProviderType::CloudflareAI => "cloudflare_ai",
            ProviderType::Llm7 => "llm7",
            ProviderType::KlusterAI => "kluster_ai",
            ProviderType::HuggingFace => "huggingface",
            ProviderType::Zhipu => "zhipu",
            ProviderType::DigitalOcean => "digitalocean",
            ProviderType::OpenCodeZen => "opencode_zen",
            ProviderType::OpenCodeGo => "opencode_go",
            ProviderType::ChatGPTPlus => "openai-chatgpt-plus",
            ProviderType::TypeSafe => "typesafe",
            ProviderType::Laya => "laya",
            ProviderType::Kev => "kev",
            ProviderType::SystemOneCompatible => "systemone_compatible",
            ProviderType::Von => "von",
            ProviderType::Decider => "decider",
            ProviderType::Ollaya => "ollaya",
            ProviderType::LlamaCppEmbedded => "llamacpp_embedded",
            ProviderType::SdCppEmbedded => "sdcpp_embedded",
            ProviderType::LlmGateway => "llmgateway",
            ProviderType::VercelAiGateway => "vercel_ai_gateway",
            ProviderType::FastFlowLM => "fastflowlm",
            ProviderType::Custom => "openai_compatible",
        }
    }
}

/// Logging configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoggingConfig {
    /// Log level
    pub level: LogLevel,

    /// Enable access logging (disabled by default)
    #[serde(default)]
    pub enable_access_log: bool,

    /// Access log directory (None = use default OS location)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_dir: Option<PathBuf>,

    /// Maximum number of days to keep logs
    #[serde(default = "default_log_retention")]
    pub retention_days: u32,
}

/// Log level
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

// Default value functions for serde
pub(crate) fn default_version() -> u32 {
    CONFIG_VERSION
}

pub(crate) fn default_true() -> bool {
    true
}

fn default_ask() -> PermissionState {
    PermissionState::Ask
}

fn default_log_retention() -> u32 {
    31
}
/// Deserializer for McpServerAccess (migration shim) that supports backward compatibility
/// with the old `allowed_mcp_servers: Vec<String>` format
pub(crate) fn deserialize_mcp_server_access<'de, D>(
    deserializer: D,
) -> Result<McpServerAccess, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::{self, Visitor};

    struct McpServerAccessVisitor;

    impl<'de> Visitor<'de> for McpServerAccessVisitor {
        type Value = McpServerAccess;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("'none', 'all', or an object with 'specific' key containing server IDs, or legacy array of server IDs")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            match v {
                "none" => Ok(McpServerAccess::None),
                "all" => Ok(McpServerAccess::All),
                _ => Err(E::custom(format!("unknown variant: {}", v))),
            }
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            // Legacy format: array of server IDs
            let mut servers = Vec::new();
            while let Some(server) = seq.next_element::<String>()? {
                servers.push(server);
            }
            if servers.is_empty() {
                // Empty array in old format meant "no access"
                Ok(McpServerAccess::None)
            } else {
                Ok(McpServerAccess::Specific(servers))
            }
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            // New format: { "specific": [...] }
            let mut specific: Option<Vec<String>> = None;
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "specific" | "Specific" => {
                        specific = Some(map.next_value()?);
                    }
                    _ => {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                }
            }
            match specific {
                Some(servers) => Ok(McpServerAccess::Specific(servers)),
                None => Err(de::Error::custom("expected 'specific' key in map")),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(McpServerAccess::None)
        }
    }

    deserializer.deserialize_any(McpServerAccessVisitor)
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            server: ServerConfig::default(),
            proxy: ProxyConfig::default(),
            control: crate::ControlConfig::default(),
            request_dedupe: RequestDedupeConfig::default(),
            providers: Vec::new(), // Empty by default, discovered on first startup
            logging: LoggingConfig::default(),
            oauth_clients: Vec::new(),
            mcp_servers: Vec::new(),
            clients: Vec::new(),
            strategies: Vec::new(),
            routing_profiles: Vec::new(),
            pricing_overrides: std::collections::HashMap::new(),
            ui: UiConfig::default(),
            update: UpdateConfig::default(),
            model_cache: ModelCacheConfig::default(),
            roots: Vec::new(),
            streaming: StreamingConfig::default(),
            setup_wizard_shown: false,
            start_on_boot: true,
            health_check: HealthCheckConfig::default(),
            skills: SkillsConfig::default(),
            marketplace: MarketplaceConfig::default(),
            guardrails: GuardrailsConfig::default(),
            coding_agents: CodingAgentsConfig::default(),
            context_management: ContextManagementConfig::default(),
            prompt_compression: PromptCompressionConfig::default(),
            json_repair: JsonRepairConfig::default(),
            mcp_via_llm: McpViaLlmConfig::default(),
            secret_scanning: SecretScanningConfig::default(),
            memory: MemoryConfig::default(),
            mcp_gateway: McpGatewaySettings::default(),
            responses: ResponsesApiConfig::default(),
            systemone: SystemOneConfig::default(),
            usage_tracking: UsageTrackingConfig::default(),
            push_relay: crate::PushRelayConfig::default(),
            password_managers: Vec::new(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        // Use different port for development to avoid conflicts
        #[cfg(debug_assertions)]
        let default_port = 33625;

        #[cfg(not(debug_assertions))]
        let default_port = 3625;

        Self {
            host: "127.0.0.1".to_string(),
            additional_hosts: Vec::new(),
            tls: GatewayTlsConfig::Off,
            port: default_port,
            enable_cors: true,
            max_request_body_bytes: DEFAULT_MAX_REQUEST_BODY_BYTES,
            large_body_threshold_bytes: DEFAULT_LARGE_BODY_THRESHOLD_BYTES,
            large_body_budget_bytes: DEFAULT_LARGE_BODY_BUDGET_BYTES,
            large_body_wait_ms: DEFAULT_LARGE_BODY_WAIT_MS,
        }
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            enable_access_log: false,
            log_dir: None,
            retention_days: 31,
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            tray_graph_enabled: false, // Static icon by default; user can enable activity graph
            tray_graph_refresh_rate_secs: default_tray_graph_refresh_rate(),
            sidebar_expanded: default_sidebar_expanded(),
            tray_stats: TrayStatsConfig::default(),
        }
    }
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            mode: default_update_mode(),
            check_interval_days: default_check_interval(),
            last_check: None,
            skipped_version: None,
            auto_install: true,
        }
    }
}

impl ProviderConfig {
    /// Create default Ollama provider configuration
    pub fn default_ollama() -> Self {
        Self {
            name: "Ollama".to_string(),
            provider_type: ProviderType::Ollama,
            enabled: true,
            provider_config: Some(serde_json::json!({
                "base_url": "http://localhost:11434"
            })),
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        }
    }

    /// Create default LM Studio provider configuration
    pub fn default_lmstudio() -> Self {
        Self {
            name: "LM Studio".to_string(),
            provider_type: ProviderType::LMStudio,
            enabled: true,
            provider_config: Some(serde_json::json!({
                "base_url": "http://localhost:1234/v1"
            })),
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        }
    }

    /// Create default Jan provider configuration
    pub fn default_jan() -> Self {
        Self {
            name: "Jan".to_string(),
            provider_type: ProviderType::Jan,
            enabled: true,
            provider_config: Some(serde_json::json!({
                "base_url": "http://localhost:1337/v1"
            })),
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        }
    }

    /// Create default GPT4All provider configuration
    pub fn default_gpt4all() -> Self {
        Self {
            name: "GPT4All".to_string(),
            provider_type: ProviderType::GPT4All,
            enabled: true,
            provider_config: Some(serde_json::json!({
                "base_url": "http://localhost:4891/v1"
            })),
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        }
    }
}

impl OAuthClientConfig {
    /// Create a new OAuth client configuration
    pub fn new(name: String, client_id: String) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            client_id,
            linked_server_ids: Vec::new(),
            enabled: true,
            created_at: Utc::now(),
            last_used: None,
        }
    }
}

impl Client {
    /// Create a new client with auto-generated client_id and explicit strategy
    /// The secret must be stored separately in the keychain
    pub fn new_with_strategy(name: String, strategy_id: String) -> Self {
        let id = Uuid::new_v4().to_string();
        Self {
            id,
            name,
            enabled: true,
            security: Default::default(),
            allowed_llm_providers: Vec::new(),
            mcp_server_access: McpServerAccess::None,
            context_management_enabled: None,
            catalog_compression_enabled: None,
            client_tools_indexing: None,
            skills_access: SkillsAccess::None,
            created_at: Utc::now(),
            last_used: None,
            strategy_id,
            roots: None,
            mcp_sampling_permission: PermissionState::Ask,
            mcp_elicitation_permission: PermissionState::Ask,
            mcp_sampling_max_tokens: None,
            mcp_sampling_rate_limit: None,
            mcp_sampling_enabled: false,
            mcp_sampling_requires_approval: true,
            firewall: FirewallRules::default(),
            marketplace_enabled: false,
            mcp_permissions: McpPermissions::default(),
            skills_permissions: SkillsPermissions::default(),
            model_permissions: ModelPermissions::default(),
            marketplace_permission: PermissionState::default(),
            client_mode: ClientMode::default(),
            llm_mode: LlmMode::default(),
            mcp_mode: McpMode::default(),
            template_id: None,
            sync_config: false,
            reverse_proxy: None,
            guardrails_enabled: None,
            guardrails: ClientGuardrailsConfig::default(),
            prompt_compression: ClientPromptCompressionConfig::default(),
            json_repair: ClientJsonRepairConfig::default(),
            secret_scanning: ClientSecretScanningConfig::default(),
            coding_agents_permissions: CodingAgentsPermissions::default(),
            coding_agent_permission: PermissionState::default(),
            coding_agent_type: None,
            memory_enabled: None,
            memory_folder: None,
            push_permissions: crate::PushPermissions::default(),
            push_webhook_urls: Vec::new(),
        }
    }

    /// Effective push permission for one upstream event type: the most
    /// specific of this client's overrides, else the global default.
    pub fn push_permission(
        &self,
        global: &crate::PushRelayConfig,
        server_id: &str,
        event_name: &str,
    ) -> crate::PushPermission {
        self.push_permissions
            .effective(global.default_permission, server_id, event_name)
    }

    /// Whether any push source could reach this client: the global default
    /// is not `Off`, or one of its overrides enables something. When false
    /// the relay advertises nothing to it and does no work on its behalf.
    pub fn may_receive_push(&self, global: &crate::PushRelayConfig) -> bool {
        global.default_permission != crate::PushPermission::Off
            || self.push_permissions.enables_anything()
    }

    /// Resolve whether Tool Responses Indexing is enabled for this client.
    /// Checks per-client override first, then falls back to global config.
    pub fn is_context_management_enabled(&self, global: &ContextManagementConfig) -> bool {
        // Per-client override takes precedence
        if let Some(enabled) = self.context_management_enabled {
            return enabled;
        }
        // Fall back to global setting (derived from indexing config)
        global.is_enabled()
    }

    /// Resolve whether MCP Catalog Indexing (catalog compression) is enabled
    /// for this client. Checks per-client override first, then falls back to
    /// global config. Independent of response indexing.
    pub fn is_catalog_compression_enabled(&self, global: &ContextManagementConfig) -> bool {
        if let Some(enabled) = self.catalog_compression_enabled {
            return enabled;
        }
        global.catalog_compression
    }

    /// Resolve the indexing state for a specific client tool.
    /// Checks per-client overrides first, then falls back to global default.
    pub fn resolve_client_tool_indexing<'a>(
        &'a self,
        tool_name: &str,
        global: &'a ContextManagementConfig,
    ) -> &'a IndexingState {
        if let Some(ref perms) = self.client_tools_indexing {
            return perms.resolve_tool(tool_name, &global.client_tools_indexing_default);
        }
        &global.client_tools_indexing_default
    }

    /// Whether a client tool's output should be indexed.
    pub fn is_client_tool_indexing_eligible(
        &self,
        tool_name: &str,
        global: &ContextManagementConfig,
    ) -> bool {
        self.resolve_client_tool_indexing(tool_name, global)
            .is_enabled()
    }

    /// Update last used timestamp
    pub fn mark_used(&mut self) {
        self.last_used = Some(Utc::now());
    }
}

impl McpServerConfig {
    /// Create a new MCP server configuration
    pub fn new(
        name: String,
        transport: McpTransportType,
        transport_config: McpTransportConfig,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            transport,
            transport_config,
            auth_config: None,
            discovered_oauth: None,
            oauth_config: None,
            enabled: true,
            created_at: Utc::now(),
            share_connection: false,
            sleep_after_minutes: None,
            capability_snapshot: None,
        }
    }

    /// How long the server may be unused before it is stopped, if it sleeps.
    pub fn sleep_after(&self) -> Option<std::time::Duration> {
        self.sleep_after_minutes
            .map(|minutes| std::time::Duration::from_secs(u64::from(minutes.max(1)) * 60))
    }

    /// Whether two configurations describe the same connection: everything
    /// except machine-recorded derived state (the capability snapshot) is
    /// equal. Use this, not `==`, to decide whether a live connection is stale.
    pub fn same_connection(&self, other: &Self) -> bool {
        let strip = |config: &Self| Self {
            capability_snapshot: None,
            ..config.clone()
        };
        strip(self) == strip(other)
    }

    /// The remembered capabilities, if they still describe this configuration.
    pub fn current_capability_snapshot(&self) -> Option<&crate::UpstreamCapabilitySnapshot> {
        self.capability_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.is_current_for(self))
    }
}

fn default_tray_graph_refresh_rate() -> u64 {
    60 // Slow: 1 minute per bar (default)
}

fn default_sidebar_expanded() -> bool {
    true // Expanded by default on fresh install
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_discovery_without_grant_types_remains_compatible() {
        let discovery: McpOAuthDiscovery = serde_json::from_value(serde_json::json!({
            "auth_url": "https://example.com/authorize",
            "token_url": "https://example.com/token",
            "scopes_supported": ["read"],
            "discovered_at": "2026-10-24T00:00:00Z"
        }))
        .unwrap();
        assert!(discovery.grant_types_supported.is_empty());
    }

    #[test]
    fn mcp_servers_neither_share_nor_sleep_unless_told_to() {
        let mut server = McpServerConfig::new(
            "s".into(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "s".into(),
                args: vec![],
                env: Default::default(),
                cwd: None,
            },
        );
        let saved = serde_yaml::to_string(&server).unwrap();
        assert!(!saved.contains("share_connection") && !saved.contains("sleep_after"));
        assert_eq!(server, serde_yaml::from_str(&saved).unwrap());
        assert_eq!(server.sleep_after(), None);
        let before = server.clone();
        server.sleep_after_minutes = Some(5);
        assert_eq!(
            server.sleep_after(),
            Some(std::time::Duration::from_secs(300))
        );
        assert!(!server.same_connection(&before));
        let saved = serde_yaml::to_string(&server).unwrap();
        assert_eq!(server, serde_yaml::from_str(&saved).unwrap());
    }

    #[test]
    fn tray_stats_defaults_when_absent_from_yaml() {
        // Old configs have no `tray_stats` key at all.
        let ui: UiConfig = serde_yaml::from_str("tray_graph_enabled: true\n").unwrap();
        assert!(ui.tray_graph_enabled);
        assert_eq!(ui.tray_stats, TrayStatsConfig::default());
        assert_eq!(
            ui.tray_stats.items,
            vec![TrayStatsItem::new(TraySource::All)]
        );
        assert_eq!(ui.tray_stats.labels, TrayLabelMode::Off);
        assert_eq!(ui.tray_stats.display, TrayDisplay::Graph);
        assert_eq!(ui.tray_stats.usage_period, TrayUsagePeriod::Day);
        assert_eq!(ui.tray_stats.color_mode, TrayColorMode::Monochrome);
        assert_eq!(ui.tray_stats.reset_indicator, TrayResetIndicator::Arrow);
    }

    #[test]
    fn tray_reset_indicator_loads_earlier_styles_as_the_arrow() {
        for (yaml, expected) in [
            ("reset_indicator: arrow\n", TrayResetIndicator::Arrow),
            ("reset_indicator: dot\n", TrayResetIndicator::Arrow),
            ("reset_indicator: tank\n", TrayResetIndicator::Arrow),
            ("reset_indicator: off\n", TrayResetIndicator::Off),
        ] {
            let stats: TrayStatsConfig = serde_yaml::from_str(yaml).unwrap();
            assert_eq!(stats.reset_indicator, expected, "{yaml}");
        }
        let yaml = serde_yaml::to_string(&TrayStatsConfig::default()).unwrap();
        assert!(yaml.contains("reset_indicator: arrow"));
    }

    #[test]
    fn tray_color_mode_serde() {
        let stats: TrayStatsConfig = serde_yaml::from_str("color_mode: color\n").unwrap();
        assert_eq!(stats.color_mode, TrayColorMode::Color);
        let yaml = serde_yaml::to_string(&TrayStatsConfig::default()).unwrap();
        assert!(yaml.contains("color_mode: monochrome"));
        assert!(stats.provider_colors.is_empty());
        assert_eq!(stats.usage_shows, TrayUsageShows::Used);
        let shows: TrayStatsConfig = serde_yaml::from_str("usage_shows: remaining\n").unwrap();
        assert_eq!(shows.usage_shows, TrayUsageShows::Remaining);
        let stats: TrayStatsConfig = serde_yaml::from_str(
            "provider_colors:\n  anthropic: '#ff8800'\nitems:\n- source:\n    kind: all\n  color: '#00ff00'\n",
        )
        .unwrap();
        assert_eq!(
            stats.provider_colors.get("anthropic").map(String::as_str),
            Some("#ff8800")
        );
        assert_eq!(stats.items[0].color.as_deref(), Some("#00ff00"));
        // Items saved before colors existed read as uncolored
        let item: TrayStatsItem = serde_yaml::from_str("source:\n  kind: all\n").unwrap();
        assert_eq!(item.color, None);
    }

    #[test]
    fn hex_colors_parse() {
        assert_eq!(parse_hex_color("#D97757"), Some([217, 119, 87]));
        assert_eq!(parse_hex_color("3b82f6"), Some([59, 130, 246]));
        assert_eq!(parse_hex_color("#fff"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
        assert_eq!(parse_hex_color(""), None);
    }

    #[test]
    fn tray_source_serde_and_keys() {
        let sources = vec![
            TraySource::All,
            TraySource::Client { id: "abc".into() },
            TraySource::Provider {
                instance: "anthropic".into(),
            },
            TraySource::Model {
                id: "openai/gpt-5".into(),
            },
            TraySource::Usage {
                account: "anthropic:subscription".into(),
                window: "seven_day".into(),
            },
        ];
        for s in &sources {
            let yaml = serde_yaml::to_string(s).unwrap();
            let back: TraySource = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(&back, s);
            assert_eq!(TraySource::from_key(&s.key()).as_ref(), Some(s));
        }
        assert!(serde_yaml::to_string(&sources[1])
            .unwrap()
            .contains("kind: client"));
        assert_eq!(sources[0].metric_type(), "llm_global");
        assert_eq!(sources[1].metric_type(), "llm_key:abc");
        assert_eq!(sources[2].metric_type(), "llm_provider:anthropic");
        assert_eq!(sources[3].metric_type(), "llm_model:openai/gpt-5");
        assert_eq!(TraySource::from_key("bogus"), None);
    }

    #[test]
    fn tray_usage_sources_labels_and_display_alias() {
        let usage = |account: &str, window: &str| TraySource::Usage {
            account: account.into(),
            window: window.into(),
        };
        assert!(usage("a:subscription", "seven_day").is_usage());
        assert!(!TraySource::All.is_usage());
        assert_eq!(
            usage("anthropic:subscription", "seven_day")
                .usage_label_seed()
                .as_deref(),
            Some("A7D")
        );
        assert_eq!(
            normalize_tray_label(
                &usage("openai:subscription", "five_hour")
                    .usage_label_seed()
                    .unwrap()
            ),
            "O5H"
        );
        assert_eq!(
            normalize_tray_label(
                &usage("anthropic:subscription", "seven_day_fable")
                    .usage_label_seed()
                    .unwrap()
            ),
            "AF7"
        );
        assert_eq!(
            usage("github-copilot:subscription", "monthly")
                .usage_label_seed()
                .as_deref(),
            Some("GHM")
        );
        assert_eq!(TraySource::All.usage_label_seed(), None);
        // The retired request-traffic gauge reads as Graph.
        let display: TrayDisplay = serde_yaml::from_str("usage_bar").unwrap();
        assert_eq!(display, TrayDisplay::Graph);
    }

    #[test]
    fn tray_stats_usage_window_seen_adds_once_and_turns_labels_on() {
        let mut stats = TrayStatsConfig::default();
        stats.on_usage_window_seen("anthropic:subscription", "seven_day");
        assert_eq!(stats.items.len(), 2);
        assert_eq!(stats.labels, TrayLabelMode::Beside);
        stats.labels = TrayLabelMode::Off;
        stats.on_usage_window_seen("anthropic:subscription", "seven_day");
        assert_eq!(stats.items.len(), 2);
        stats.on_usage_window_seen("openai:subscription", "seven_day");
        assert_eq!(stats.items.len(), 3);
        assert_eq!(
            stats.labels,
            TrayLabelMode::Off,
            "only the 1 → 2 step flips labels"
        );
    }

    #[test]
    fn tray_label_normalization_and_seeds() {
        assert_eq!(normalize_tray_label("Claude Code"), "CLAU");
        assert_eq!(normalize_tray_label("gpt-5"), "GPT5");
        assert_eq!(normalize_tray_label("  ---  "), "");
        assert_eq!(normalize_tray_label("ab"), "AB");
        assert_eq!(TraySource::All.default_label_seed(None), "ALL");
        assert_eq!(
            TraySource::Model {
                id: "openai/gpt-5".into()
            }
            .default_label_seed(None),
            "gpt-5"
        );
        assert_eq!(
            TraySource::Client { id: "x".into() }.default_label_seed(Some("Cursor")),
            "Cursor"
        );
        assert_eq!(
            TraySource::Client { id: "x".into() }.default_label_seed(None),
            "x"
        );
    }

    #[test]
    fn tray_stats_new_client_turns_labels_on_only_for_one_to_two() {
        // Fresh install / upgrade: single global graph, no labels
        let mut cfg = TrayStatsConfig::default();
        assert_eq!(cfg.labels, TrayLabelMode::Off);
        assert_eq!(cfg.enabled_items().count(), 1);

        // First new client: 1 → 2 panels, labels come on
        cfg.on_client_created("c1");
        assert_eq!(cfg.enabled_items().count(), 2);
        assert_eq!(cfg.labels, TrayLabelMode::Beside);

        // User turns them off again; the next client must not re-enable them
        cfg.labels = TrayLabelMode::Off;
        cfg.on_client_created("c2");
        assert_eq!(cfg.enabled_items().count(), 3);
        assert_eq!(cfg.labels, TrayLabelMode::Off);

        // Registering the same client twice is a no-op
        cfg.on_client_created("c2");
        assert_eq!(cfg.items.len(), 3);

        // A user choice other than Off is left alone on the 1 → 2 transition
        let mut above = TrayStatsConfig {
            labels: TrayLabelMode::Above,
            ..Default::default()
        };
        above.on_client_created("c1");
        assert_eq!(above.labels, TrayLabelMode::Above);

        // The transition counts enabled panels: an unchecked All plus a
        // new client is still one panel, so labels stay off
        let mut only_new = TrayStatsConfig::default();
        only_new.items[0].enabled = false;
        only_new.on_client_created("c1");
        assert_eq!(only_new.labels, TrayLabelMode::Off);
    }

    #[test]
    fn tray_stats_add_remove_and_ensure_all() {
        let mut cfg = TrayStatsConfig::default();
        let c = TraySource::Client { id: "c1".into() };
        cfg.add_source(c.clone());
        cfg.add_source(c.clone()); // idempotent
        assert_eq!(cfg.items.len(), 2);
        cfg.items[0].enabled = false;
        assert_eq!(cfg.enabled_items().count(), 1);
        cfg.remove_source(&c);
        assert_eq!(cfg.items.len(), 1);
        cfg.items.clear();
        cfg.ensure_all_present();
        assert_eq!(cfg.items[0].source, TraySource::All);
    }

    fn stdio_with_cwd(cwd: Option<&str>) -> McpTransportConfig {
        McpTransportConfig::Stdio {
            command: "echo".to_string(),
            args: vec![],
            env: std::collections::HashMap::new(),
            cwd: cwd.map(|s| s.to_string()),
        }
    }

    /// Configs written before the `cwd` field existed must still load, and must
    /// resolve to the default (home) working directory.
    #[test]
    fn stdio_config_without_cwd_deserializes_and_defaults_to_home() {
        let cfg: McpTransportConfig =
            serde_yaml::from_str("type: stdio\ncommand: npx -y some-server\n").unwrap();
        match &cfg {
            McpTransportConfig::Stdio { cwd, .. } => assert!(cwd.is_none()),
            _ => panic!("expected stdio"),
        }
        assert_eq!(cfg.resolve_stdio_cwd(), dirs::home_dir());
    }

    /// An unset `cwd` is omitted from the serialized form entirely.
    #[test]
    fn stdio_config_without_cwd_is_not_serialized() {
        let yaml = serde_yaml::to_string(&stdio_with_cwd(None)).unwrap();
        assert!(!yaml.contains("cwd"), "unexpected cwd in: {}", yaml);
    }

    #[test]
    fn resolve_stdio_cwd_uses_explicit_directory() {
        assert_eq!(
            stdio_with_cwd(Some("/opt/projects/app")).resolve_stdio_cwd(),
            Some(std::path::PathBuf::from("/opt/projects/app"))
        );
    }

    /// Blank / whitespace-only values are treated as "unset", not as a literal
    /// empty path — a UI that clears the field must fall back to the default.
    #[test]
    fn resolve_stdio_cwd_treats_blank_as_default() {
        assert_eq!(
            stdio_with_cwd(Some("")).resolve_stdio_cwd(),
            dirs::home_dir()
        );
        assert_eq!(
            stdio_with_cwd(Some("   ")).resolve_stdio_cwd(),
            dirs::home_dir()
        );
    }

    #[test]
    fn resolve_stdio_cwd_expands_tilde() {
        let home = dirs::home_dir().expect("home dir required for this test");
        assert_eq!(
            stdio_with_cwd(Some("~")).resolve_stdio_cwd(),
            Some(home.clone())
        );
        assert_eq!(
            stdio_with_cwd(Some("~/code/app")).resolve_stdio_cwd(),
            Some(home.join("code/app"))
        );
    }

    /// `~user` cannot be resolved without querying the OS user database, so it
    /// is passed through untouched rather than mangled into `$HOME/user`.
    #[test]
    fn expand_tilde_leaves_other_forms_untouched() {
        assert_eq!(
            expand_tilde("~someone/code"),
            std::path::PathBuf::from("~someone/code")
        );
        assert_eq!(
            expand_tilde("/abs/path"),
            std::path::PathBuf::from("/abs/path")
        );
        assert_eq!(
            expand_tilde("relative"),
            std::path::PathBuf::from("relative")
        );
    }

    #[test]
    fn resolve_stdio_cwd_is_none_for_non_stdio_transports() {
        let http = McpTransportConfig::HttpSse {
            url: "https://example.com/mcp".to_string(),
            headers: std::collections::HashMap::new(),
        };
        assert_eq!(http.resolve_stdio_cwd(), None);
    }

    /// Configs written before dismissed secrets existed must still load.
    #[test]
    fn client_secret_scanning_config_without_dismissals_deserializes() {
        let cfg: ClientSecretScanningConfig = serde_yaml::from_str("action: ask").unwrap();
        assert_eq!(cfg.action, Some(SecretScanAction::Ask));
        assert!(cfg.dismiss_salt.is_none());
        assert!(cfg.dismissed_secrets.is_empty());

        // ...as must a completely empty one
        let empty: ClientSecretScanningConfig = serde_yaml::from_str("{}").unwrap();
        assert!(empty.dismissed_secrets.is_empty());
    }

    /// Dismissals survive a save/load cycle, and the serialized form carries a
    /// digest and a mask — never anything that reconstructs the secret.
    #[test]
    fn dismissed_secrets_round_trip_without_the_plaintext() {
        let cfg = ClientSecretScanningConfig {
            action: Some(SecretScanAction::Notify),
            dismiss_salt: Some("c2FsdHNhbHRzYWx0c2E=".to_string()),
            dismissed_secrets: vec![DismissedSecret {
                redact: false,
                id: "entry-1".to_string(),
                hash: "ZGlnZXN0".to_string(),
                iterations: 600_000,
                rule_id: "generic-password-assignment".to_string(),
                rule_description: "Generic Password Assignment".to_string(),
                hint: "your_m*********word".to_string(),
                dismissed_at: "2026-07-31T00:00:00Z".to_string(),
            }],
        };

        let yaml = serde_yaml::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("your_mysql_password"),
            "serialized config must not contain the secret: {yaml}"
        );

        let parsed: ClientSecretScanningConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn remembered_redaction_policy_and_legacy_ignore_survive_roundtrip() {
        let legacy = r#"{"id":"e","hash":"digest","iterations":10,"rule_id":"r","rule_description":"Rule","hint":"masked","dismissed_at":"now"}"#;
        let mut entry: DismissedSecret = serde_json::from_str(legacy).unwrap();
        assert!(!entry.redact);
        entry.redact = true;
        let encoded = serde_json::to_string(&entry).unwrap();
        assert!(
            serde_json::from_str::<DismissedSecret>(&encoded)
                .unwrap()
                .redact
        );
    }

    /// An empty exception list must not write noise into every client's config.
    #[test]
    fn empty_dismissals_are_omitted_from_serialization() {
        let yaml = serde_yaml::to_string(&ClientSecretScanningConfig::default()).unwrap();
        assert!(!yaml.contains("dismissed_secrets"), "got: {yaml}");
        assert!(!yaml.contains("dismiss_salt"), "got: {yaml}");
    }

    #[test]
    fn test_default_config() {
        let config = AppConfig::default();
        assert_eq!(config.version, CONFIG_VERSION);
        assert_eq!(config.server.host, "127.0.0.1");
        #[cfg(debug_assertions)]
        assert_eq!(config.server.port, 33625);
        #[cfg(not(debug_assertions))]
        assert_eq!(config.server.port, 3625);
        assert_eq!(config.providers.len(), 0);
        // Strategies are empty by default (created on-demand for clients)
        assert!(config.strategies.is_empty());
    }

    #[test]
    fn test_server_config_default() {
        let server = ServerConfig::default();
        assert_eq!(server.host, "127.0.0.1");
        #[cfg(debug_assertions)]
        assert_eq!(server.port, 33625);
        #[cfg(not(debug_assertions))]
        assert_eq!(server.port, 3625);
        assert!(server.enable_cors);
        assert_eq!(server.max_request_body_bytes, 16 * 1024 * 1024);
        assert_eq!(server.request_body_limit(), 16 * 1024 * 1024);
    }

    #[test]
    fn server_config_without_body_limit_deserializes_to_the_default() {
        let server: ServerConfig =
            serde_yaml::from_str("host: 127.0.0.1\nport: 3625\nenable_cors: true\n").unwrap();
        assert_eq!(
            server.max_request_body_bytes,
            DEFAULT_MAX_REQUEST_BODY_BYTES
        );
    }

    #[test]
    fn large_body_settings_default_to_the_previous_constants() {
        let server: ServerConfig =
            serde_yaml::from_str("host: 127.0.0.1\nport: 3625\nenable_cors: true\n").unwrap();
        assert_eq!(server.large_body_threshold_bytes, 8 * 1024 * 1024);
        assert_eq!(server.large_body_budget_bytes, 512 * 1024 * 1024);
        assert_eq!(server.large_body_wait_ms, 3_000);
        assert_eq!(
            server.large_body_limits(),
            LargeBodyLimits {
                threshold: 8 * 1024 * 1024,
                budget: 512 * 1024 * 1024,
                wait: std::time::Duration::from_secs(3),
            }
        );
        assert_eq!(
            ServerConfig::default().large_body_limits(),
            server.large_body_limits()
        );
    }

    #[test]
    fn large_body_limits_are_clamped_to_the_supported_ranges() {
        let mut server = ServerConfig {
            large_body_threshold_bytes: 0,
            large_body_budget_bytes: 0,
            large_body_wait_ms: u64::MAX,
            ..ServerConfig::default()
        };
        let limits = server.large_body_limits();
        assert_eq!(limits.threshold as u64, MIN_LARGE_BODY_THRESHOLD_BYTES);
        assert_eq!(limits.budget as u64, MIN_LARGE_BODY_BUDGET_BYTES);
        assert_eq!(limits.wait.as_millis() as u64, MAX_LARGE_BODY_WAIT_MS);
        server.large_body_threshold_bytes = u64::MAX;
        server.large_body_budget_bytes = u64::MAX;
        let limits = server.large_body_limits();
        assert_eq!(limits.threshold as u64, MAX_LARGE_BODY_THRESHOLD_BYTES);
        assert_eq!(limits.budget as u64, MAX_LARGE_BODY_BUDGET_BYTES);
    }

    #[test]
    fn request_body_limit_is_clamped_to_the_supported_range() {
        let mut server = ServerConfig {
            max_request_body_bytes: 0,
            ..ServerConfig::default()
        };
        assert_eq!(server.request_body_limit() as u64, MIN_REQUEST_BODY_BYTES);
        server.max_request_body_bytes = u64::MAX;
        assert_eq!(server.request_body_limit() as u64, MAX_REQUEST_BODY_BYTES);
    }

    #[test]
    fn test_logging_config_default() {
        let logging = LoggingConfig::default();
        assert_eq!(logging.level, LogLevel::Info);
        assert!(!logging.enable_access_log); // Disabled by default
        assert_eq!(logging.retention_days, 31);
    }

    #[test]
    fn test_config_serialization() {
        let config = AppConfig::default();
        let yaml = serde_yaml::to_string(&config).unwrap();
        let deserialized: AppConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(config, deserialized);
    }

    #[test]
    fn test_root_config_serialization() {
        let root = RootConfig {
            uri: "file:///Users/test/projects".to_string(),
            name: Some("Projects".to_string()),
            enabled: true,
        };

        let yaml = serde_yaml::to_string(&root).unwrap();
        let deserialized: RootConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(root, deserialized);
    }

    #[test]
    fn test_app_config_with_roots() {
        let config = AppConfig {
            roots: vec![
                RootConfig {
                    uri: "file:///Users/test/projects".to_string(),
                    name: Some("Projects".to_string()),
                    enabled: true,
                },
                RootConfig {
                    uri: "file:///var/data".to_string(),
                    name: None,
                    enabled: true,
                },
            ],
            ..Default::default()
        };

        let yaml = serde_yaml::to_string(&config).unwrap();
        let deserialized: AppConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(config.roots.len(), 2);
        assert_eq!(deserialized.roots.len(), 2);
        assert_eq!(deserialized.roots[0].uri, "file:///Users/test/projects");
        assert_eq!(deserialized.roots[1].name, None);
    }

    #[test]
    fn test_client_with_roots_override() {
        let mut client =
            Client::new_with_strategy("Test Client".to_string(), "test-strategy".to_string());
        client.roots = Some(vec![RootConfig {
            uri: "file:///custom/path".to_string(),
            name: Some("Custom".to_string()),
            enabled: true,
        }]);

        // Verify serialization
        let yaml = serde_yaml::to_string(&client).unwrap();
        let deserialized: Client = serde_yaml::from_str(&yaml).unwrap();
        assert!(deserialized.roots.is_some());
        assert_eq!(deserialized.roots.as_ref().unwrap().len(), 1);
        assert_eq!(
            deserialized.roots.as_ref().unwrap()[0].uri,
            "file:///custom/path"
        );
    }

    #[test]
    fn test_client_sampling_config_defaults() {
        let client =
            Client::new_with_strategy("Test Client".to_string(), "test-strategy".to_string());

        // Sampling defaults to Ask
        assert_eq!(client.mcp_sampling_permission, PermissionState::Ask);

        // Elicitation defaults to Ask
        assert_eq!(client.mcp_elicitation_permission, PermissionState::Ask);

        // No limits by default
        assert!(client.mcp_sampling_max_tokens.is_none());
        assert!(client.mcp_sampling_rate_limit.is_none());
    }

    #[test]
    fn test_client_with_sampling_permission() {
        let mut client =
            Client::new_with_strategy("Test Client".to_string(), "test-strategy".to_string());
        client.mcp_sampling_max_tokens = Some(2000);
        client.mcp_sampling_rate_limit = Some(100);

        // Verify serialization — sampling/elicitation permissions are now migration shims
        // (skip_serializing), so they won't roundtrip via serde. Only max_tokens and rate_limit persist.
        let yaml = serde_yaml::to_string(&client).unwrap();
        let deserialized: Client = serde_yaml::from_str(&yaml).unwrap();

        // Migration shims default to Ask on deserialization (since field is absent)
        assert_eq!(deserialized.mcp_sampling_permission, PermissionState::Ask);
        assert_eq!(
            deserialized.mcp_elicitation_permission,
            PermissionState::Ask
        );
        assert_eq!(deserialized.mcp_sampling_max_tokens, Some(2000));
        assert_eq!(deserialized.mcp_sampling_rate_limit, Some(100));
    }

    // === AvailableModelsSelection tests ===

    #[test]
    fn test_available_models_all() {
        let selection = AvailableModelsSelection::all();
        assert!(selection.is_model_allowed("OpenAI", "gpt-4"));
        assert!(selection.is_model_allowed("Anthropic", "claude-3"));
        assert!(selection.is_model_allowed("Unknown", "any-model"));
    }

    #[test]
    fn test_available_models_none() {
        let selection = AvailableModelsSelection::none();
        assert!(!selection.is_model_allowed("OpenAI", "gpt-4"));
        assert!(!selection.is_model_allowed("Anthropic", "claude-3"));
    }

    #[test]
    fn test_available_models_by_provider() {
        let selection = AvailableModelsSelection {
            selected_all: false,
            selected_providers: vec!["OpenAI".to_string()],
            selected_models: vec![],
        };
        assert!(selection.is_model_allowed("OpenAI", "gpt-4"));
        assert!(selection.is_model_allowed("OpenAI", "gpt-3.5-turbo"));
        assert!(!selection.is_model_allowed("Anthropic", "claude-3"));
    }

    #[test]
    fn test_available_models_by_model() {
        let selection = AvailableModelsSelection {
            selected_all: false,
            selected_providers: vec![],
            selected_models: vec![("OpenAI".to_string(), "gpt-4".to_string())],
        };
        assert!(selection.is_model_allowed("OpenAI", "gpt-4"));
        assert!(!selection.is_model_allowed("OpenAI", "gpt-3.5-turbo"));
        assert!(!selection.is_model_allowed("Anthropic", "claude-3"));
    }

    #[test]
    fn test_available_models_case_insensitive() {
        let selection = AvailableModelsSelection {
            selected_all: false,
            selected_providers: vec!["OpenAI".to_string()],
            selected_models: vec![("Anthropic".to_string(), "Claude-3".to_string())],
        };
        // Provider match is case-insensitive
        assert!(selection.is_model_allowed("openai", "gpt-4"));
        assert!(selection.is_model_allowed("OPENAI", "gpt-4"));
        // Model match is case-insensitive
        assert!(selection.is_model_allowed("anthropic", "claude-3"));
        assert!(selection.is_model_allowed("ANTHROPIC", "CLAUDE-3"));
    }

    // ── Context Management config resolution tests ──────────────────

    fn make_client_with_overrides(cm: Option<bool>) -> Client {
        let mut client = Client::new_with_strategy("test".to_string(), "strat-1".to_string());
        client.context_management_enabled = cm;
        client
    }

    #[test]
    fn test_context_management_falls_back_to_global() {
        // Default config has indexing enabled → is_enabled() = true
        let enabled_config = ContextManagementConfig::default();
        let client = make_client_with_overrides(None);
        assert!(client.is_context_management_enabled(&enabled_config));

        // Config with all indexing disabled → is_enabled() = false
        let disabled_config = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            virtual_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };
        assert!(!client.is_context_management_enabled(&disabled_config));
    }

    #[test]
    fn test_context_management_client_override_wins() {
        // Client explicitly disables even when global indexing is on
        let enabled_config = ContextManagementConfig::default();
        let client = make_client_with_overrides(Some(false));
        assert!(!client.is_context_management_enabled(&enabled_config));

        // Client explicitly enables even when global indexing is off
        let disabled_config = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            virtual_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };
        let client = make_client_with_overrides(Some(true));
        assert!(client.is_context_management_enabled(&disabled_config));
    }

    #[test]
    fn test_context_management_config_serialization() {
        let config = ContextManagementConfig {
            catalog_threshold_bytes: 2000,
            response_threshold_bytes: 500,
            ..Default::default()
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        let deserialized: ContextManagementConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(
            config.catalog_threshold_bytes,
            deserialized.catalog_threshold_bytes
        );
        assert_eq!(
            config.response_threshold_bytes,
            deserialized.response_threshold_bytes
        );
    }

    #[test]
    fn test_context_management_is_enabled_derived_from_indexing() {
        // Default: gateway_indexing.global=Enable, client_tools_indexing_default=Enable
        let config = ContextManagementConfig::default();
        assert!(config.is_enabled());

        // All indexing disabled
        let disabled = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            virtual_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };
        assert!(!disabled.is_enabled());

        // Only client tools indexing enabled
        let client_only = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            virtual_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Enable,
            ..Default::default()
        };
        assert!(client_only.is_enabled());

        // Only a server-level override enabled
        let mut server_only = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };
        server_only
            .gateway_indexing
            .servers
            .insert("fs".to_string(), IndexingState::Enable);
        assert!(server_only.is_enabled());
    }

    #[test]
    fn test_catalog_compression_falls_back_to_global() {
        let global = ContextManagementConfig {
            catalog_compression: true,
            ..Default::default()
        };
        let client = make_client_with_overrides(None);
        assert!(client.is_catalog_compression_enabled(&global));

        let global_no_comp = ContextManagementConfig {
            catalog_compression: false,
            ..Default::default()
        };
        assert!(!client.is_catalog_compression_enabled(&global_no_comp));
    }

    #[test]
    fn test_catalog_compression_client_override_wins() {
        let global = ContextManagementConfig {
            catalog_compression: true,
            ..Default::default()
        };
        // Client explicitly disables
        let mut client = make_client_with_overrides(None);
        client.catalog_compression_enabled = Some(false);
        assert!(!client.is_catalog_compression_enabled(&global));

        // Client explicitly enables even when global is off
        let global_no_comp = ContextManagementConfig {
            catalog_compression: false,
            ..Default::default()
        };
        let mut client = make_client_with_overrides(None);
        client.catalog_compression_enabled = Some(true);
        assert!(client.is_catalog_compression_enabled(&global_no_comp));
    }

    #[test]
    fn test_context_management_config_defaults_catalog_compression_true() {
        // Deserialize empty YAML — catalog_compression should default to true
        let yaml = "catalog_threshold_bytes: 1000\n";
        let config: ContextManagementConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.catalog_compression);
    }

    // --- Gateway Indexing Permission Resolution Tests ---

    #[test]
    fn test_gateway_indexing_global_enable_no_overrides() {
        let perms = GatewayIndexingPermissions::default(); // global=Enable
        assert!(perms.is_tool_eligible("filesystem", "read_file"));
        assert!(perms.is_server_eligible("filesystem"));
    }

    #[test]
    fn test_gateway_indexing_server_disable_overrides_global() {
        let mut perms = GatewayIndexingPermissions::default();
        perms
            .servers
            .insert("filesystem".to_string(), IndexingState::Disable);
        assert!(!perms.is_tool_eligible("filesystem", "read_file"));
        assert!(!perms.is_server_eligible("filesystem"));
        // Other servers still inherit global
        assert!(perms.is_tool_eligible("github", "search"));
    }

    #[test]
    fn test_gateway_indexing_tool_overrides_server() {
        let mut perms = GatewayIndexingPermissions::default();
        perms
            .servers
            .insert("filesystem".to_string(), IndexingState::Disable);
        perms
            .tools
            .insert("filesystem__read_file".to_string(), IndexingState::Enable);
        // Tool override wins over server
        assert!(perms.is_tool_eligible("filesystem", "read_file"));
        // Other tools in server still disabled
        assert!(!perms.is_tool_eligible("filesystem", "write_file"));
    }

    #[test]
    fn test_gateway_indexing_global_disable() {
        let perms = GatewayIndexingPermissions {
            global: IndexingState::Disable,
            ..Default::default()
        };
        assert!(!perms.is_tool_eligible("any_server", "any_tool"));
        assert!(!perms.is_server_eligible("any_server"));
    }

    #[test]
    fn test_gateway_indexing_tool_not_in_map_inherits() {
        let mut perms = GatewayIndexingPermissions::default();
        perms
            .servers
            .insert("filesystem".to_string(), IndexingState::Disable);
        // Tool not in map → inherits from server → Disable
        assert!(!perms.is_tool_eligible("filesystem", "unknown_tool"));
        // Tool in different server not in map → inherits from global → Enable
        assert!(perms.is_tool_eligible("other", "some_tool"));
    }

    // --- Client Tools Indexing Permission Resolution Tests ---

    #[test]
    fn test_client_tools_global_default_enable_no_override() {
        let config = ContextManagementConfig::default(); // client_tools_indexing_default=Enable
        let client = Client::new_with_strategy("test".to_string(), "s".to_string());
        assert!(client.is_client_tool_indexing_eligible("Read", &config));
    }

    #[test]
    fn test_client_tools_client_global_override_disable() {
        let config = ContextManagementConfig::default();
        let mut client = Client::new_with_strategy("test".to_string(), "s".to_string());
        client.client_tools_indexing = Some(ClientToolsIndexingPermissions {
            global: Some(IndexingState::Disable),
            ..Default::default()
        });
        assert!(!client.is_client_tool_indexing_eligible("Read", &config));
    }

    #[test]
    fn test_client_tools_per_tool_disable() {
        let config = ContextManagementConfig::default();
        let mut client = Client::new_with_strategy("test".to_string(), "s".to_string());
        let mut tools = HashMap::new();
        tools.insert("Write".to_string(), IndexingState::Disable);
        client.client_tools_indexing = Some(ClientToolsIndexingPermissions {
            global: None,
            tools,
        });
        assert!(!client.is_client_tool_indexing_eligible("Write", &config));
        // Other tools inherit global default
        assert!(client.is_client_tool_indexing_eligible("Read", &config));
    }

    #[test]
    fn test_client_tools_per_tool_enable_overrides_global_disable() {
        let config = ContextManagementConfig {
            client_tools_indexing_default: IndexingState::Disable,
            ..ContextManagementConfig::default()
        };
        let mut client = Client::new_with_strategy("test".to_string(), "s".to_string());
        let mut tools = HashMap::new();
        tools.insert("Read".to_string(), IndexingState::Enable);
        client.client_tools_indexing = Some(ClientToolsIndexingPermissions {
            global: None,
            tools,
        });
        assert!(client.is_client_tool_indexing_eligible("Read", &config));
        // Other tools inherit global default → Disable
        assert!(!client.is_client_tool_indexing_eligible("Write", &config));
    }

    #[test]
    fn test_client_tools_no_client_override_inherits_global() {
        let config = ContextManagementConfig {
            client_tools_indexing_default: IndexingState::Disable,
            ..ContextManagementConfig::default()
        };
        let client = Client::new_with_strategy("test".to_string(), "s".to_string());
        // No client_tools_indexing → inherits global default
        assert!(!client.is_client_tool_indexing_eligible("Read", &config));
    }

    #[test]
    fn test_context_management_config_tool_name_defaults() {
        let config = ContextManagementConfig::default();
        assert_eq!(config.search_tool_name, "IndexSearch");
        assert_eq!(config.read_tool_name, "IndexRead");
    }

    #[test]
    fn test_context_management_config_tool_names_deserialize() {
        let yaml = r#"
search_tool_name: "ctx_search"
read_tool_name: "ctx_read"
"#;
        let config: ContextManagementConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.search_tool_name, "ctx_search");
        assert_eq!(config.read_tool_name, "ctx_read");
    }

    // ── MCP Gateway Settings tests ──────────────────

    #[test]
    fn test_mcp_gateway_settings_default() {
        let settings = McpGatewaySettings::default();
        assert_eq!(settings.sampling, SamplingBehavior::Passthrough);
        assert_eq!(settings.elicitation_mode, ElicitationMode::Passthrough);
    }

    #[test]
    fn test_mcp_gateway_settings_serde() {
        let settings = McpGatewaySettings {
            sampling: SamplingBehavior::DirectAsk,
            elicitation_mode: ElicitationMode::Off,
        };
        let yaml = serde_yaml::to_string(&settings).unwrap();
        let deserialized: McpGatewaySettings = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(settings.sampling, deserialized.sampling);
        assert_eq!(settings.elicitation_mode, deserialized.elicitation_mode);
    }

    #[test]
    fn test_sampling_behavior_serde() {
        let json = serde_json::to_string(&SamplingBehavior::Passthrough).unwrap();
        assert_eq!(json, "\"passthrough\"");
        let json = serde_json::to_string(&SamplingBehavior::DirectAllow).unwrap();
        assert_eq!(json, "\"direct_allow\"");
        let json = serde_json::to_string(&SamplingBehavior::DirectAsk).unwrap();
        assert_eq!(json, "\"direct_ask\"");
        let json = serde_json::to_string(&SamplingBehavior::Off).unwrap();
        assert_eq!(json, "\"off\"");
    }

    #[test]
    fn test_sampling_mode_serde() {
        // Passthrough
        let json = serde_json::to_string(&SamplingMode::Passthrough).unwrap();
        assert_eq!(json, "\"passthrough\"");
        let deserialized: SamplingMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, SamplingMode::Passthrough);

        // Direct
        let json = serde_json::to_string(&SamplingMode::Direct).unwrap();
        assert_eq!(json, "\"direct\"");
        let deserialized: SamplingMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, SamplingMode::Direct);
    }

    #[test]
    fn test_elicitation_mode_serde() {
        // Passthrough
        let json = serde_json::to_string(&ElicitationMode::Passthrough).unwrap();
        assert_eq!(json, "\"passthrough\"");
        let deserialized: ElicitationMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ElicitationMode::Passthrough);

        // Direct
        let json = serde_json::to_string(&ElicitationMode::Direct).unwrap();
        assert_eq!(json, "\"direct\"");
        let deserialized: ElicitationMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ElicitationMode::Direct);

        // Off
        let json = serde_json::to_string(&ElicitationMode::Off).unwrap();
        assert_eq!(json, "\"off\"");
        let deserialized: ElicitationMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ElicitationMode::Off);
    }

    #[test]
    fn test_app_config_with_mcp_gateway() {
        // New format: sampling field directly
        let yaml = r#"
version: 1
mcp_gateway:
  sampling: direct_ask
  elicitation_mode: "off"
"#;
        let config: AppConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.mcp_gateway.sampling, SamplingBehavior::DirectAsk);
        assert_eq!(config.mcp_gateway.elicitation_mode, ElicitationMode::Off);

        // With mcp_gateway field missing (should use defaults)
        let yaml = r#"
version: 1
"#;
        let config: AppConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.mcp_gateway.sampling, SamplingBehavior::Passthrough);
        assert_eq!(
            config.mcp_gateway.elicitation_mode,
            ElicitationMode::Passthrough
        );
    }

    #[test]
    fn test_mcp_gateway_settings_migration_from_old_format() {
        // Old format: sampling_mode + sampling_permission → migrated to sampling
        let yaml = r#"
sampling_mode: direct
sampling_permission: ask
elicitation_mode: direct
"#;
        let settings: McpGatewaySettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.sampling, SamplingBehavior::DirectAsk);
        assert_eq!(settings.elicitation_mode, ElicitationMode::Direct);

        // Old format: direct + allow → DirectAllow
        let yaml = r#"
sampling_mode: direct
sampling_permission: allow
"#;
        let settings: McpGatewaySettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.sampling, SamplingBehavior::DirectAllow);

        // Old format: any mode + off → Off
        let yaml = r#"
sampling_mode: passthrough
sampling_permission: "off"
"#;
        let settings: McpGatewaySettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.sampling, SamplingBehavior::Off);

        // Old format: passthrough (any permission) → Passthrough
        let yaml = r#"
sampling_mode: passthrough
sampling_permission: ask
"#;
        let settings: McpGatewaySettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.sampling, SamplingBehavior::Passthrough);

        // New format takes precedence over old fields
        let yaml = r#"
sampling: direct_allow
sampling_mode: passthrough
sampling_permission: "off"
"#;
        let settings: McpGatewaySettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.sampling, SamplingBehavior::DirectAllow);
    }

    #[test]
    fn test_client_mode_defaults() {
        assert_eq!(ClientMode::default(), ClientMode::Both);
        assert_eq!(LlmMode::default(), LlmMode::Gateway);
        assert_eq!(McpMode::default(), McpMode::Gateway);
    }

    #[test]
    fn test_client_mode_split_maps_all_legacy_modes() {
        assert_eq!(
            ClientMode::Both.split(),
            (LlmMode::Gateway, McpMode::Gateway)
        );
        assert_eq!(
            ClientMode::LlmOnly.split(),
            (LlmMode::Gateway, McpMode::Off)
        );
        assert_eq!(
            ClientMode::McpOnly.split(),
            (LlmMode::Off, McpMode::Gateway)
        );
        assert_eq!(
            ClientMode::McpViaLlm.split(),
            (LlmMode::Gateway, McpMode::ViaLlm)
        );
    }

    #[test]
    fn test_client_mode_helpers_and_effective_mode() {
        let mut c = Client::new_with_strategy("t".into(), "s".into());

        // Default is Gateway/Gateway (equivalent to legacy Both).
        assert!(c.llm_gateway_enabled());
        assert!(c.mcp_direct_enabled());
        assert!(!c.is_mcp_via_llm());
        assert!(!c.llm_proxy_enabled());
        assert_eq!(c.effective_client_mode(), ClientMode::Both);

        c.mcp_mode = McpMode::ViaLlm;
        assert!(c.is_mcp_via_llm());
        assert_eq!(c.effective_client_mode(), ClientMode::McpViaLlm);

        c.mcp_mode = McpMode::Off;
        assert_eq!(c.effective_client_mode(), ClientMode::LlmOnly);

        c.llm_mode = LlmMode::Proxy;
        c.mcp_mode = McpMode::Gateway;
        assert!(c.llm_proxy_enabled());
        assert!(!c.llm_gateway_enabled());
        // LLM proxy + direct MCP collapses onto McpOnly for the MCP gateway.
        assert_eq!(c.effective_client_mode(), ClientMode::McpOnly);
    }

    #[test]
    fn test_client_mode_shim_is_deserialize_only() {
        // Old configs carry `client_mode`; it must deserialize into the shim.
        let json = r#"{"client_mode":"mcp_via_llm"}"#;
        #[derive(serde::Deserialize)]
        struct Probe {
            #[serde(default)]
            client_mode: ClientMode,
            #[serde(default)]
            llm_mode: LlmMode,
            #[serde(default)]
            mcp_mode: McpMode,
        }
        let p: Probe = serde_json::from_str(json).unwrap();
        assert_eq!(p.client_mode, ClientMode::McpViaLlm);
        // New fields default until migration projects the shim onto them.
        assert_eq!(p.llm_mode, LlmMode::Gateway);
        assert_eq!(p.mcp_mode, McpMode::Gateway);
    }

    #[test]
    fn test_new_provider_type_serde_roundtrip() {
        let variants = vec![
            (ProviderType::GitHubModels, "github_models"),
            (ProviderType::NvidiaNim, "nvidia_nim"),
            (ProviderType::CloudflareAI, "cloudflare_ai"),
            (ProviderType::Llm7, "llm7"),
            (ProviderType::KlusterAI, "kluster_ai"),
            (ProviderType::HuggingFace, "huggingface"),
            (ProviderType::Zhipu, "zhipu"),
            (ProviderType::DigitalOcean, "digitalocean"),
            (ProviderType::OpenCodeZen, "opencode_zen"),
            (ProviderType::OpenCodeGo, "opencode_go"),
            (ProviderType::TypeSafe, "typesafe"),
            (ProviderType::Laya, "laya"),
            (ProviderType::Kev, "kev"),
            (ProviderType::SystemOneCompatible, "systemone_compatible"),
            (ProviderType::Von, "von"),
            (ProviderType::Decider, "decider"),
            (ProviderType::Ollaya, "ollaya"),
            (ProviderType::LlamaCppEmbedded, "llamacpp_embedded"),
            (ProviderType::SdCppEmbedded, "sdcpp_embedded"),
            (ProviderType::LlmGateway, "llmgateway"),
            (ProviderType::VercelAiGateway, "vercel_ai_gateway"),
            (ProviderType::FastFlowLM, "fastflowlm"),
        ];
        for (variant, expected_str) in &variants {
            // Serialize to JSON string
            let json = serde_json::to_string(variant).unwrap();
            assert_eq!(
                json,
                format!("\"{}\"", expected_str),
                "Serialize {:?}",
                variant
            );

            // Deserialize back
            let deserialized: ProviderType = serde_json::from_str(&json).unwrap();
            assert_eq!(&deserialized, variant, "Roundtrip {:?}", variant);
        }
    }

    #[test]
    fn test_systemone_config_defaults_and_parsing() {
        // Absent section → defaults.
        let cfg: SystemOneConfig = serde_yaml::from_str("{}").unwrap();
        assert_eq!(cfg, SystemOneConfig::default());
        assert_eq!(cfg.emulation, SystemOneEmulation::Auto);
        assert_eq!(cfg.letter_top_logprobs, 20);
        let cfg: SystemOneConfig = serde_yaml::from_str("emulation: off").unwrap();
        assert_eq!(cfg.emulation, SystemOneEmulation::Off);
        // Old configs without the section still load.
        let app: AppConfig = serde_yaml::from_str("{}").unwrap_or_default();
        assert_eq!(app.systemone, SystemOneConfig::default());
    }

    #[test]
    fn test_new_provider_type_yaml_roundtrip() {
        let variants = vec![
            ProviderType::GitHubModels,
            ProviderType::NvidiaNim,
            ProviderType::CloudflareAI,
            ProviderType::Llm7,
            ProviderType::KlusterAI,
            ProviderType::HuggingFace,
            ProviderType::Zhipu,
            ProviderType::DigitalOcean,
            ProviderType::OpenCodeZen,
            ProviderType::OpenCodeGo,
            ProviderType::TypeSafe,
            ProviderType::Laya,
            ProviderType::Kev,
            ProviderType::SystemOneCompatible,
            ProviderType::Von,
            ProviderType::Decider,
            ProviderType::Ollaya,
            ProviderType::LlamaCppEmbedded,
            ProviderType::SdCppEmbedded,
            ProviderType::LlmGateway,
            ProviderType::VercelAiGateway,
            ProviderType::FastFlowLM,
        ];
        for variant in &variants {
            let yaml = serde_yaml::to_string(variant).unwrap();
            let deserialized: ProviderType = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(&deserialized, variant, "YAML roundtrip {:?}", variant);
        }
    }

    #[test]
    fn test_provider_config_with_new_types() {
        // Ensure ProviderConfig with new provider types serializes/deserializes
        let config = ProviderConfig {
            name: "my-github-models".to_string(),
            provider_type: ProviderType::GitHubModels,
            enabled: true,
            provider_config: Some(serde_json::json!({"api_key": "ghp_test"})),
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(yaml.contains("github_models"));
        let deserialized: ProviderConfig = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(deserialized.provider_type, ProviderType::GitHubModels);
        // Nothing configured: no `models` block is written.
        assert!(!yaml.lines().any(|l| l.starts_with("models:")));
    }

    #[test]
    fn provider_model_settings_round_trip() {
        let yaml = r#"
name: Free.ai
provider_type: custom
models:
  show_new_models: false
  entries:
    - id: llama-3.3-70b
      enabled: true
      display_name: Llama 3.3 70B
      context_window: 131072
      capabilities: [chat, function_calling, some_future_capability]
      pricing:
        input_per_million: 0.5
        output_per_million: 1.5
    - id: my-model
      manual: true
"#;
        let config: ProviderConfig = serde_yaml::from_str(yaml).unwrap();
        let models = &config.models;
        assert_eq!(models.show_new_models, Some(false));
        let first = models.entry("llama-3.3-70b").unwrap();
        assert_eq!(
            first.capabilities.as_deref(),
            Some(
                &[
                    ModelCapabilityKind::Chat,
                    ModelCapabilityKind::FunctionCalling,
                    ModelCapabilityKind::Unknown
                ][..]
            )
        );
        assert!(first.has_overrides());
        assert!(models.entry("my-model").unwrap().manual);
        assert!(!models.entry("my-model").unwrap().has_overrides());

        let again: ProviderConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&config).unwrap()).unwrap();
        assert_eq!(again.models.entries.len(), 2);
        assert_eq!(again.models.show_new_models, Some(false));
        // Unset fields are not written.
        let out = serde_yaml::to_string(&again.models.entries[1]).unwrap();
        assert_eq!(out.trim(), "id: my-model\nmanual: true");
    }

    #[test]
    fn provider_model_settings_normalize() {
        let settings = ProviderModelSettings {
            show_new_models: None,
            entries: vec![
                ModelEntry {
                    id: " a ".into(),
                    enabled: Some(false),
                    ..Default::default()
                },
                ModelEntry {
                    id: "empty".into(),
                    ..Default::default()
                },
                ModelEntry {
                    id: "a".into(),
                    display_name: Some("  ".into()),
                    enabled: Some(true),
                    ..Default::default()
                },
                ModelEntry {
                    id: "".into(),
                    manual: true,
                    ..Default::default()
                },
            ],
        }
        .normalized();
        assert_eq!(settings.entries.len(), 1);
        assert_eq!(settings.entries[0].id, "a");
        assert_eq!(settings.entries[0].enabled, Some(true));
        assert_eq!(settings.entries[0].display_name, None);
        assert!(ProviderModelSettings::default().normalized().is_default());
    }

    #[test]
    fn antigravity_is_a_listed_agent_with_the_agy_binary() {
        assert!(CodingAgentType::all().contains(&CodingAgentType::Antigravity));
        assert_eq!(CodingAgentType::Antigravity.binary_name(), "agy");
        assert_eq!(CodingAgentType::Antigravity.display_name(), "Antigravity");
        assert_eq!(CodingAgentType::Antigravity.tool_prefix(), "antigravity");
        // Verified against agy 1.1.13: --model is accepted and we pass it.
        assert!(CodingAgentType::Antigravity.supports_model_selection());
        // --dangerously-skip-permissions and --mode plan are both accepted.
        let modes = CodingAgentType::Antigravity.supported_permission_modes();
        assert!(modes.contains(&CodingPermissionMode::Auto));
        assert!(modes.contains(&CodingPermissionMode::Plan));
    }

    #[test]
    fn gemini_cli_survives_antigravity_being_added() {
        // Removing a serde variant silently breaks every existing config that
        // still names it, so the superseded agent has to stay listed.
        assert!(CodingAgentType::all().contains(&CodingAgentType::GeminiCli));
        assert_eq!(
            serde_json::to_string(&CodingAgentType::GeminiCli).unwrap(),
            "\"gemini_cli\""
        );
    }

    #[test]
    fn coding_agent_types_have_unique_prefixes_and_binaries() {
        let mut prefixes = std::collections::HashSet::new();
        let mut binaries = std::collections::HashSet::new();
        for agent in CodingAgentType::all() {
            assert!(
                prefixes.insert(agent.tool_prefix()),
                "duplicate tool_prefix: {}",
                agent.tool_prefix()
            );
            assert!(
                binaries.insert(agent.binary_name()),
                "duplicate binary_name: {}",
                agent.binary_name()
            );
        }
    }

    #[test]
    fn coding_agent_types_round_trip_through_serde() {
        for agent in CodingAgentType::all() {
            let json = serde_json::to_string(agent).unwrap();
            let back: CodingAgentType = serde_json::from_str(&json).unwrap();
            assert_eq!(*agent, back, "round-trip failed for {json}");
        }
    }

    // ── MCP server access & feature-flag inheritance ────────────────

    fn mcp_server(id: &str, enabled: bool) -> McpServerConfig {
        let mut server = McpServerConfig::new(
            id.to_string(),
            McpTransportType::HttpSse,
            McpTransportConfig::HttpSse {
                url: "http://localhost/mcp".to_string(),
                headers: HashMap::new(),
            },
        );
        server.id = id.to_string();
        server.enabled = enabled;
        server
    }

    #[test]
    fn allowed_server_ids_honours_server_off_under_global_allow() {
        // Mirrors a real client: global allow, one server turned off, and a
        // globally disabled server that must never be started.
        let servers = vec![
            mcp_server("netget", false),
            mcp_server("vocalcord", true),
            mcp_server("atlassian", true),
            mcp_server("datadog", true),
        ];
        let mut perms = McpPermissions {
            global: PermissionState::Allow,
            ..Default::default()
        };
        perms
            .servers
            .insert("vocalcord".to_string(), PermissionState::Off);

        assert_eq!(
            perms.allowed_server_ids(&servers),
            vec!["atlassian".to_string(), "datadog".to_string()]
        );
    }

    #[test]
    fn allowed_server_ids_includes_servers_with_only_child_grants() {
        let servers = vec![
            mcp_server("a", true),
            mcp_server("b", true),
            mcp_server("c", true),
        ];
        let mut perms = McpPermissions::default(); // global off
        perms.servers.insert("a".to_string(), PermissionState::Ask);
        perms
            .tools
            .insert("b__read".to_string(), PermissionState::Allow);
        perms.servers.insert("c".to_string(), PermissionState::Off);
        perms
            .tools
            .insert("c__read".to_string(), PermissionState::Off);

        assert_eq!(
            perms.allowed_server_ids(&servers),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(perms.has_any_access());
        assert!(!McpPermissions {
            servers: HashMap::from([("x".to_string(), PermissionState::Off)]),
            ..Default::default()
        }
        .has_any_access());
    }

    #[test]
    fn mcp_permission_resolution_falls_back_tool_server_global() {
        let mut perms = McpPermissions {
            global: PermissionState::Ask,
            ..Default::default()
        };
        perms
            .servers
            .insert("s".to_string(), PermissionState::Allow);
        perms.tools.insert("s__t".to_string(), PermissionState::Off);
        perms
            .resources
            .insert("s__file:///x".to_string(), PermissionState::Off);
        perms
            .prompts
            .insert("s__p".to_string(), PermissionState::Ask);

        assert_eq!(perms.resolve_tool("s", "t"), PermissionState::Off);
        assert_eq!(perms.resolve_tool("s", "other"), PermissionState::Allow);
        assert_eq!(perms.resolve_tool("unknown", "t"), PermissionState::Ask);
        assert_eq!(
            perms.resolve_resource("s", "file:///x"),
            PermissionState::Off
        );
        assert_eq!(
            perms.resolve_resource("s", "file:///y"),
            PermissionState::Allow
        );
        assert_eq!(perms.resolve_prompt("s", "p"), PermissionState::Ask);
        assert_eq!(perms.resolve_prompt("unknown", "p"), PermissionState::Ask);
    }

    #[test]
    fn response_and_catalog_indexing_inherit_independently() {
        let mut client = Client::new_with_strategy("c".to_string(), "s".to_string());
        let all_on = ContextManagementConfig::default();
        let indexing_off = ContextManagementConfig {
            catalog_compression: false,
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            virtual_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };

        // Inherit both from global
        assert!(client.is_context_management_enabled(&all_on));
        assert!(client.is_catalog_compression_enabled(&all_on));
        assert!(!client.is_context_management_enabled(&indexing_off));
        assert!(!client.is_catalog_compression_enabled(&indexing_off));

        // A response-indexing override leaves catalog inheriting (and vice versa)
        client.context_management_enabled = Some(true);
        assert!(client.is_context_management_enabled(&indexing_off));
        assert!(!client.is_catalog_compression_enabled(&indexing_off));

        client.context_management_enabled = None;
        client.catalog_compression_enabled = Some(true);
        assert!(!client.is_context_management_enabled(&indexing_off));
        assert!(client.is_catalog_compression_enabled(&indexing_off));

        client.catalog_compression_enabled = Some(false);
        assert!(client.is_context_management_enabled(&all_on));
        assert!(!client.is_catalog_compression_enabled(&all_on));
    }

    #[test]
    fn response_indexing_global_default_counts_virtual_indexing() {
        let only_virtual = ContextManagementConfig {
            gateway_indexing: GatewayIndexingPermissions {
                global: IndexingState::Disable,
                ..Default::default()
            },
            client_tools_indexing_default: IndexingState::Disable,
            ..Default::default()
        };
        assert!(only_virtual.is_enabled());
    }

    #[test]
    fn skills_access_counts_tool_level_grants() {
        let mut perms = SkillsPermissions::default(); // global off
        assert!(!perms.has_any_access());
        perms.skills.insert("s".to_string(), PermissionState::Off);
        assert!(!perms.has_any_access());
        perms
            .tools
            .insert("s__run".to_string(), PermissionState::Allow);
        assert!(perms.has_any_access());
        assert!(perms.has_any_enabled_for_skill("/src", "s"));
        assert_eq!(perms.resolve_skill("/src", "s"), PermissionState::Off);
    }

    #[test]
    fn skills_permissions_resolve_through_source() {
        let mut perms = SkillsPermissions::default(); // global off
        perms
            .sources
            .insert("/a".to_string(), PermissionState::Allow);
        assert!(perms.has_any_access());

        // Skills inherit from their source, other sources from global
        assert_eq!(perms.resolve_skill("/a", "s"), PermissionState::Allow);
        assert_eq!(perms.resolve_skill("/b", "s"), PermissionState::Off);
        assert!(perms.has_any_enabled_for_skill("/a", "s"));
        assert!(!perms.has_any_enabled_for_skill("/b", "s"));

        // Skill overrides source, tool overrides skill
        perms.skills.insert("s".to_string(), PermissionState::Ask);
        assert_eq!(perms.resolve_skill("/a", "s"), PermissionState::Ask);
        assert_eq!(perms.resolve_tool("/a", "s", "run"), PermissionState::Ask);
        assert_eq!(perms.resolve_tool("/a", "t", "run"), PermissionState::Allow);
        perms
            .tools
            .insert("s__run".to_string(), PermissionState::Off);
        assert_eq!(perms.resolve_tool("/a", "s", "run"), PermissionState::Off);

        // Source off under global allow
        let mut perms = SkillsPermissions {
            global: PermissionState::Allow,
            ..Default::default()
        };
        perms.sources.insert("/a".to_string(), PermissionState::Off);
        assert_eq!(perms.resolve_skill("/a", "s"), PermissionState::Off);
        assert_eq!(perms.resolve_source("/b"), PermissionState::Allow);
    }

    #[test]
    fn skills_permissions_without_sources_stay_compatible() {
        // Configs written before source-level permissions load unchanged
        let yaml = "global: ask\nskills:\n  weather: allow\ntools:\n  weather__SkillRead: off\n";
        let perms: SkillsPermissions = serde_yaml::from_str(yaml).unwrap();
        assert!(perms.sources.is_empty());
        assert_eq!(
            perms.resolve_skill("/any", "weather"),
            PermissionState::Allow
        );
        assert_eq!(perms.resolve_skill("/any", "other"), PermissionState::Ask);
        assert_eq!(
            perms.resolve_tool("/any", "weather", "SkillRead"),
            PermissionState::Off
        );

        // ...and are written back without a sources key
        let out = serde_yaml::to_string(&perms).unwrap();
        assert!(!out.contains("sources"), "{out}");

        // Source overrides round-trip
        let mut perms = perms;
        perms
            .sources
            .insert("/Users/me/skills".to_string(), PermissionState::Allow);
        let back: SkillsPermissions =
            serde_yaml::from_str(&serde_yaml::to_string(&perms).unwrap()).unwrap();
        assert_eq!(back, perms);
    }

    #[test]
    fn free_models_only_from_older_builds_loads() {
        let yaml = "kind: free_models_only\nfree_model_patterns:\n- \":free\"\nmax_rpm: 20\n";
        let kind: FreeTierKind = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            kind,
            FreeTierKind::FreeModelsOnly {
                free_model_patterns: vec![":free".into()],
                excluded_models: vec![],
                rules: vec![],
                max_rpm: 20,
            }
        );
        // Written the way older builds read it: no new keys while empty,
        // and the pattern list always present.
        let empty = FreeTierKind::FreeModelsOnly {
            free_model_patterns: vec![],
            excluded_models: vec![],
            rules: vec![],
            max_rpm: 0,
        };
        let json = serde_json::to_value(&empty).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "free_models_only", "free_model_patterns": [], "max_rpm": 0})
        );
        // The pattern list may be omitted now.
        let kind: FreeTierKind =
            serde_json::from_str(r#"{"kind":"free_models_only","rules":[]}"#).unwrap();
        assert!(matches!(
            kind,
            FreeTierKind::FreeModelsOnly { max_rpm: 0, .. }
        ));
    }

    #[test]
    fn free_model_rules_round_trip() {
        let kind = FreeTierKind::FreeModelsOnly {
            free_model_patterns: vec!["a".into()],
            excluded_models: vec!["*-preview".into()],
            rules: vec![
                FreeModelRule {
                    enabled: true,
                    effect: FreeModelRuleEffect::Include,
                    when: FreeModelCondition::ModelId {
                        pattern: "*:free".into(),
                        syntax: ModelIdPatternSyntax::Glob,
                        case_insensitive: true,
                    },
                    label: Some("suffix".into()),
                },
                FreeModelRule {
                    enabled: false,
                    effect: FreeModelRuleEffect::Exclude,
                    when: FreeModelCondition::Field {
                        pointer: "/tier".into(),
                        op: FieldOp::Equals,
                        value: serde_json::json!("paid"),
                    },
                    label: None,
                },
                FreeModelRule {
                    enabled: true,
                    effect: FreeModelRuleEffect::Include,
                    when: FreeModelCondition::JsonPath {
                        expression: "@.tier == 'free'".into(),
                    },
                    label: None,
                },
                FreeModelRule {
                    enabled: true,
                    effect: FreeModelRuleEffect::Include,
                    when: FreeModelCondition::ZeroPrice {
                        sources: vec![PriceSource::ProviderListing],
                        input_pointer: Some("/cost/in".into()),
                        output_pointer: None,
                    },
                    label: None,
                },
            ],
            max_rpm: 5,
        };
        let yaml = serde_yaml::to_string(&kind).unwrap();
        let back: FreeTierKind = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(back, kind);
        let json = serde_json::to_value(&kind).unwrap();
        assert_eq!(json["rules"][1]["when"]["op"], "equals");
        assert_eq!(json["rules"][0]["when"]["type"], "model_id");
        // A rule with only a condition gets the defaults.
        let rule: FreeModelRule =
            serde_json::from_str(r#"{"when":{"type":"zero_price"}}"#).unwrap();
        assert!(rule.enabled);
        assert_eq!(rule.effect, FreeModelRuleEffect::Include);
        assert_eq!(
            rule.when,
            FreeModelCondition::ZeroPrice {
                sources: vec![PriceSource::PricingOverride, PriceSource::ProviderListing],
                input_pointer: None,
                output_pointer: None,
            }
        );
    }

    #[test]
    fn free_model_rules_from_newer_builds_still_load() {
        let json = r#"{"kind":"free_models_only","free_model_patterns":[],"rules":[
            {"effect":"maybe","when":{"type":"model_id","pattern":"x","syntax":"wildcard"}},
            {"when":{"type":"script","code":"return true"}},
            {"when":{"type":"field","pointer":"/a","op":"between","value":[1,2]}},
            {"when":{"type":"zero_price","sources":["catalog","provider_listing"]}}
        ]}"#;
        let FreeTierKind::FreeModelsOnly { rules, .. } = serde_json::from_str(json).unwrap() else {
            panic!("expected free_models_only");
        };
        assert_eq!(rules[0].effect, FreeModelRuleEffect::Unknown);
        assert!(matches!(
            rules[0].when,
            FreeModelCondition::ModelId {
                syntax: ModelIdPatternSyntax::Unknown,
                ..
            }
        ));
        assert_eq!(rules[1].when, FreeModelCondition::Unsupported);
        assert!(matches!(
            rules[2].when,
            FreeModelCondition::Field {
                op: FieldOp::Unknown,
                ..
            }
        ));
        assert!(matches!(
            &rules[3].when,
            FreeModelCondition::ZeroPrice { sources, .. }
                if sources == &[PriceSource::Unknown, PriceSource::ProviderListing]
        ));
    }

    #[test]
    fn factory_ids_differ_from_serialized_names() {
        let serialized = |t: ProviderType| {
            serde_json::to_value(t)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(serialized(ProviderType::OpenRouter), "open_router");
        assert_eq!(ProviderType::OpenRouter.factory_id(), "openrouter");
        assert_eq!(serialized(ProviderType::Custom), "custom");
        assert_eq!(ProviderType::Custom.factory_id(), "openai_compatible");
        assert_eq!(ProviderType::TogetherAI.factory_id(), "togetherai");
        assert_eq!(
            ProviderType::LMStudio.factory_id(),
            serialized(ProviderType::LMStudio)
        );
    }
}

#[cfg(test)]
mod reversible_redaction_config_tests {
    use super::*;
    #[test]
    fn client_can_enable_redaction_with_global_scanning_off() {
        let mut config = SecretScanningConfig {
            action: SecretScanAction::Off,
            ..Default::default()
        };
        let mut client = Client::new_with_strategy("fixture".into(), "strategy".into());
        assert!(!config.enabled_for_any_client(&[client.clone()]));
        for action in [
            SecretScanAction::Notify,
            SecretScanAction::Redact,
            SecretScanAction::Ask,
        ] {
            assert_eq!(
                serde_json::from_str::<SecretScanAction>(&serde_json::to_string(&action).unwrap())
                    .unwrap(),
                action
            );
            client.secret_scanning.action = Some(action);
            assert!(config.enabled_for_any_client(&[client.clone()]));
        }
        client.secret_scanning.action = Some(SecretScanAction::Off);
        assert!(!config.enabled_for_any_client(&[client.clone()]));
        config.action = SecretScanAction::Redact;
        assert!(config.enabled_for_any_client(&[client]));
    }
}
