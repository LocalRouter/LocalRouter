/**
 * TypeScript types for Tauri commands (request parameters and return values).
 *
 * This file contains:
 * - Response types: Mirror Rust structs returned from #[tauri::command] functions
 * - Request types: Parameters passed to invoke() calls (at end of file)
 *
 * Each type includes a comment linking to its Rust source file.
 *
 * !! SYNC REQUIRED - UPDATE WHEN MODIFYING TAURI COMMANDS !!
 *
 * When you add or modify a Tauri command:
 * 1. Update/add the response type (if command returns data)
 * 2. Update/add the request params type (in "Command Parameters" section)
 * 3. Update website/src/components/demo/TauriMockSetup.ts with mock data
 * 4. Run `npx tsc --noEmit` to verify types compile
 *
 * Usage:
 *   import type { RoutingPolicyPreview, PreviewRoutingPolicyParams } from '@/types/tauri-commands'
 *   const result = await invoke<RoutingPolicyPreview>('preview_routing_policy', params satisfies PreviewRoutingPolicyParams)
 *
 * See AGENTS.md "Adding/Modifying Tauri Commands" for full checklist.
 */

import type { ApprovalClosed } from '../browser/approvals'

/** Rust: crates/lr-core/src/control/commands_clients.rs - DecodedSecretJwt */
export interface DecodedSecretJwt { header: Record<string, unknown>; payload: Record<string, unknown> }

/** Rust: crates/lr-core/src/control/commands_icons.rs - PNG data URL or no discovered icon. */
export type DiscoveredResourceIcon = string | null

/** Rust: src-tauri/src/ui/commands.rs - take_tapped_approval returns Option<ApprovalClosed>. */
export type TakeTappedApprovalResult = ApprovalClosed | null

/** Rust: src-tauri/src/ui/commands.rs - show_approval_popup returns (). */
export type ShowApprovalPopupResult = null

/** Rust: crates/lr-config/src/storage.rs - ConfigRecovery struct; get_config_recovery returns Option of it. */
export interface ConfigRecovery {
  /** When the server started with the backup (RFC 3339) */
  at: string
  /** Why settings.yaml could not be used */
  error: string
  /** Where the unusable file is now; null if it was empty or could not be copied */
  kept_as: string | null
  /** The backup whose settings are used */
  restored_from: string
}

/** Rust: crates/lr-core/src/control/commands.rs - get_server_status returns this string. */
export type ServerStatus = 'running' | 'stopped'

/** Rust: crates/lr-mcp/src/gateway/sampling_approval.rs - SamplingMessagePreview struct */
export interface SamplingMessagePreview {
  role: string
  content: string
}

/** Rust: crates/lr-mcp/src/gateway/sampling_approval.rs - SamplingApprovalDetails struct */
export interface SamplingApprovalDetails {
  request_id: string
  server_id: string
  message_count: number
  system_prompt: string | null
  /** The last few messages of the request */
  messages_preview: SamplingMessagePreview[]
  model_preferences: unknown | null
  max_tokens: number | null
  timeout_seconds: number
  created_at_secs_ago: number
}

/** Rust: crates/lr-mcp/src/gateway/elicitation.rs - ElicitationDetails struct */
export interface ElicitationDetails {
  request_id: string
  server_id: string
  message: string
  /** JSON Schema of the requested input */
  schema: Record<string, unknown>
  timeout_seconds: number
  created_at_secs_ago: number
}

/**
 * Rust: crates/lr-core/src/control/commands_ui_state.rs - get_ui_state returns
 * BTreeMap<String, serde_json::Value> (durable UI state, `ui_state.json`).
 */
export type UiStateMap = Record<string, unknown>

// =============================================================================
// Permission & Access Control Types
// Rust: crates/lr-config/src/types.rs
// =============================================================================

/**
 * Unified permission state for access control.
 * Rust: crates/lr-config/src/types.rs - PermissionState enum
 */
export type PermissionState = 'allow' | 'ask' | 'off'

/**
 * Hierarchical MCP permission system.
 * Rust: crates/lr-config/src/types.rs - McpPermissions struct
 */
export interface McpPermissions {
  global: PermissionState
  /** Overrides. Rust leaves out the ones that are empty */
  servers?: Record<string, PermissionState>
  tools?: Record<string, PermissionState>
  resources?: Record<string, PermissionState>
  prompts?: Record<string, PermissionState>
}

/**
 * Hierarchical skills permission system.
 * Rust: crates/lr-config/src/types.rs - SkillsPermissions struct
 */
export interface SkillsPermissions {
  global: PermissionState
  /** Per-source overrides keyed by the configured source path. Empty ones are left out */
  sources?: Record<string, PermissionState>
  skills?: Record<string, PermissionState>
  tools?: Record<string, PermissionState>
}

/**
 * Hierarchical coding agents permission system.
 * Rust: crates/lr-config/src/types.rs - CodingAgentsPermissions struct
 */
export interface CodingAgentsPermissions {
  global: PermissionState
  agents?: Record<string, PermissionState>
}

/**
 * Hierarchical model permission system.
 * Rust: crates/lr-config/src/types.rs - ModelPermissions struct
 */
export interface ModelPermissions {
  global: PermissionState
  providers?: Record<string, PermissionState>
  models?: Record<string, PermissionState>
}

// =============================================================================
// Indexing Eligibility Types
// Rust: crates/lr-config/src/types.rs
// =============================================================================

/**
 * Indexing state for gateway and client tools.
 * Rust: crates/lr-config/src/types.rs - IndexingState enum
 */
export type IndexingState = 'enable' | 'disable'

/**
 * Unified MCP Gateway indexing permissions (GLOBAL only).
 * Hierarchy: global → server → tool.
 * Rust: crates/lr-config/src/types.rs - GatewayIndexingPermissions struct
 */
export interface GatewayIndexingPermissions {
  global: IndexingState
  servers?: Record<string, IndexingState>
  tools?: Record<string, IndexingState>
}

/**
 * Virtual MCP server indexing info for UI display.
 * Rust: crates/lr-core/src/control/commands.rs - VirtualMcpIndexingInfo struct
 */
export interface VirtualMcpIndexingInfo {
  id: string
  display_name: string
  tools: VirtualMcpToolIndexingInfo[]
}

/**
 * Single virtual MCP tool indexing info.
 * Rust: crates/lr-core/src/control/commands.rs - VirtualMcpToolIndexingInfo struct
 */
export interface VirtualMcpToolIndexingInfo {
  name: string
  indexable: boolean
}

/**
 * Client Tools indexing permissions — global default + per-tool overrides.
 * Rust: crates/lr-config/src/types.rs - ClientToolsIndexingPermissions struct
 */
export interface ClientToolsIndexingPermissions {
  global: IndexingState | null
  tools: Record<string, IndexingState>
}

/**
 * Known client tool entry from the built-in registry.
 * Rust: crates/lr-config/src/known_client_tools.rs - KnownToolEntry struct
 */
export interface KnownToolEntry {
  name: string
  default_state: IndexingState
  indexable: boolean
}

/** Params for set_gateway_indexing_permission */
export interface SetGatewayIndexingPermissionParams {
  level: string
  key?: string | null
  state: string
}

/** Params for set_virtual_indexing_permission */
export interface SetVirtualIndexingPermissionParams {
  level: string
  key?: string | null
  state: string
}

/** Params for get_known_client_tools */
export interface GetKnownClientToolsParams {
  templateId: string
}

/** Params for get_seen_client_tools */
export interface GetSeenClientToolsParams {
  clientId: string
}

/** Params for get_client_tools_indexing */
export interface GetClientToolsIndexingParams {
  clientId: string
}

/** Params for set_client_tools_indexing */
export interface SetClientToolsIndexingParams {
  clientId: string
  level: string
  key?: string | null
  state?: string | null
}

// =============================================================================
// Client Types
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/**
 * Legacy single-axis client mode. Retained for reference/back-compat; new code
 * uses the independent {@link LlmMode} + {@link McpMode} axes instead.
 * Rust: crates/lr-config/src/types.rs - ClientMode enum
 */
export type ClientMode = 'both' | 'llm_only' | 'mcp_only' | 'mcp_via_llm'

/**
 * LLM access mode (one axis of the former ClientMode).
 * - `off`: no LLM access
 * - `gateway`: native `/v1` endpoints (the historical "on")
 * - `proxy`: HTTPS inspection proxy — decrypt/inspect + firewall (allow/ask/deny,
 *   model enforcement, request transforms) before forwarding
 * - `reverse_proxy`: LocalRouter binds a local provider's original port and
 *   forwards to the relocated provider, monitoring everything in between
 * Rust: crates/lr-config/src/types.rs - LlmMode enum
 */
export type LlmMode = 'off' | 'gateway' | 'proxy' | 'reverse_proxy'

/**
 * Reverse-proxy binding for a client in `reverse_proxy` LLM mode.
 * Rust: crates/lr-config/src/types.rs - ClientReverseProxy struct
 */
export interface ClientReverseProxy {
  /** Address LocalRouter binds (the provider's original host). */
  listen_host: string
  /** Port LocalRouter binds (the provider's original port, e.g. 11434). */
  listen_port: number
  /** Where the relocated provider now listens, e.g. "http://127.0.0.1:11435". */
  upstream_url: string
  /** Provider instance this wraps, kept in sync on relocation. */
  provider_instance?: string | null
  /** The user stopped the listener or undid the wrapping (left out when false). */
  paused?: boolean
}

/**
 * MCP access mode (the other axis of the former ClientMode).
 * - `off`: no MCP access
 * - `gateway`: direct MCP proxy (the historical "on")
 * - `via_llm`: MCP tools injected into LLM chat, executed server-side
 * Rust: crates/lr-config/src/types.rs - McpMode enum
 */
export type McpMode = 'off' | 'gateway' | 'via_llm'

/**
 * Client information returned from list_clients and create_client.
 * Rust: crates/lr-core/src/control/commands_clients.rs - ClientInfo struct
 */
/** Rust: crates/lr-core/src/control/commands_clients.rs - ClientSecurityStatus */
export interface ClientSecurityStatus {
  enabled: boolean
  has_credential: boolean
  credential_active: boolean
  credential_expires_at: string | null
  review_idle_after_days: number | null
  last_used: string | null
  idle_review_due: boolean
}

/** Rust: crates/lr-providers/src/privacy.rs - ProviderPrivacyAssessment */
export interface ProviderPrivacyAssessment {
  allowed: boolean
  requires_gateway_zdr: boolean
  local_execution: 'managed_local_engine' | 'user_attestation' | 'unknown'
  no_retention: 'managed_local_engine' | 'user_attestation' | 'unknown'
  source: string | null
  reviewed_at: number | null
  expires_at: number | null
  reason: string | null
}
/** Rust: crates/lr-core/src/control/commands_clients.rs - ClientPrivacyProvider */
export interface ClientPrivacyProvider { instance_name: string; enabled: boolean; assessment: ProviderPrivacyAssessment }
/** Rust: crates/lr-core/src/control/commands_clients.rs - ClientPrivacyStatus */
export interface ClientPrivacyStatus {
  local_only: boolean
  no_retention: boolean
  metadata_only: boolean
  effective_metadata_only: boolean
  providers: ClientPrivacyProvider[]
}
/** Rust: crates/lr-providers/src/privacy.rs - ProviderPrivacyAttestation */
export interface ProviderPrivacyAttestation {
  local_execution: boolean
  no_retention: boolean
  source: string
  reviewed_at: number
  expires_at: number | null
}

export interface ClientInfo {
  id: string
  name: string
  client_id: string
  enabled: boolean
  strategy_id: string
  /** Per-client context management override (null = inherit global, false = disabled) */
  context_management_enabled: boolean | null
  created_at: string
  last_used: string | null
  mcp_permissions: McpPermissions
  skills_permissions: SkillsPermissions
  coding_agent_permission: PermissionState
  coding_agent_type: CodingAgentType | null
  model_permissions: ModelPermissions
  marketplace_permission: PermissionState
  /** Sampling permission (Allow/Ask/Off) */
  mcp_sampling_permission: PermissionState
  /** Elicitation permission (Allow/Ask/Off) */
  mcp_elicitation_permission: PermissionState
  /** LLM access mode (off, gateway, proxy_inspect, proxy_rewrite) */
  llm_mode: LlmMode
  /** MCP access mode (off, gateway, via_llm) */
  mcp_mode: McpMode
  template_id: string | null
  sync_config: boolean
  /** Reverse-proxy binding (present only for `reverse_proxy` clients). */
  reverse_proxy?: ClientReverseProxy | null
  guardrails_active: boolean
  json_repair_active: boolean
  /** Push Relay permission tree (client → server → event type; absent = inherit) */
  push_permissions: PushPermissions
  /** Webhook callback URLs the user approved for this client */
  push_webhook_urls: string[]
}

/**
 * Effective (inheritance-resolved) configuration for a client.
 * Rust: crates/lr-core/src/control/commands_clients.rs - ClientEffectiveConfig struct
 */
export interface ClientEffectiveConfig {
  strategy_name: string
  context_management_effective: boolean
  context_management_source: 'client' | 'global'
  catalog_compression_effective: boolean
  catalog_compression_source: 'client' | 'global'
  json_repair_effective: boolean
  json_repair_source: 'client' | 'global'
}

/**
 * App capabilities: installation status and supported modes.
 * Rust: crates/lr-core/src/control/commands_clients.rs - AppCapabilities struct
 */
export interface AppCapabilities {
  installed: boolean
  binary_path: string | null
  version: string | null
  supports_try_it_out: boolean
  supports_permanent_config: boolean
}

/**
 * Result of a configure or launch operation.
 * Rust: crates/lr-core/src/control/commands_clients.rs - LaunchResult struct
 */
export interface LaunchResult {
  success: boolean
  message: string
  modified_files: string[]
  backup_files: string[]
  /** For CLI apps: the command the user should run in their terminal */
  terminal_command?: string | null
}

// =============================================================================
// Strategy Types
// Rust: crates/lr-config/src/types.rs
// =============================================================================

/**
 * Models selection configuration for strategies (deprecated, use ModelPermissions on strategy).
 * Rust: crates/lr-config/src/types.rs - AvailableModelsSelection struct
 */
export interface AvailableModelsSelection {
  selected_all: boolean
  selected_providers: string[]
  selected_models: [string, string][]
}

/** Rust: crates/lr-config/src/routing_policy.rs */
export interface RoutingOption {
  id: string
  description: string
  models: [string, string][]
}
export interface RouteCondition { client_ids: string[]; has_tools: boolean | null; has_images: boolean | null; min_context_chars: number | null; max_context_chars: number | null; max_estimated_cost_usd: number | null }
export interface RouteRule { id: string; condition: RouteCondition; branches: { route: string; weight: number }[] }
export interface RoutingPolicy {
  rules?: RouteRule[]
  version: number
  enabled: boolean
  mode: 'semantic' | 'client_mode'
  decision_model: [string, string] | null
  question: string
  options: RoutingOption[]
  default_route: string
  mode_rules: { mode: string; route: string }[]
  min_probability: number
  timeout_ms: number
  max_context_chars: number
  history_messages: number
}
/** Rust: crates/lr-config/src/routing_policy.rs - RoutingPolicyIssue (RoutingPolicy::setup_issue) */
export type RoutingPolicyIssue = 'needs_decision_model' | 'needs_mode_rule' | 'needs_destination_models'
/** Rust: lr-providers::PreComputedRouting */
export interface RoutingDecision {
  route_config_fingerprint?: string | null
  route: string
  source: string
  reason: string
  probabilities: Record<string, number>
  latency_ms: number
  policy_version: number
  context_omitted: number
  classifier_cost_usd: number | null
  classifier_cost_estimated: boolean | null
}
/** Rust: crates/lr-core/src/control/commands_decision_routing.rs */
export interface RoutingCandidateExplanation {
  provider: string
  model: string
  priority: number
  eligible: boolean
  exclusions: string[]
  unknown_checks: string[]
  retry_after_secs: number | null
  gateway_preferences: import('./gateway').GatewayPreferences | null
  pricing: { input_per_million: number; output_per_million: number; source: string } | null
  ordering: CandidateOrdering
  score: number | null
  estimated_request_cost_usd: number | null
  estimated_output_tokens: number
  execution_priority: number
  observed_performance: ObservedPerformance
}
/** Rust: lr-router/src/explanation.rs */
export interface RoutingExplanation {
  named_route?: { alias:string; revision:number | null; modified_since_publication:boolean; profile?:RoutingProfileBinding; profile_preview?:boolean } | null
  session?: Record<string, unknown> | null
  policy_fingerprint: string
  config_fingerprint: string
  active_route: string | null
  classifier_required: boolean
  reason: string
  routes: { route: string; candidates: RoutingCandidateExplanation[] }[]
  no_route: boolean
  runtime_checks: string[]
}
export interface RoutingPolicyPreview {
  decision: RoutingDecision | null
  context: unknown
  explanation: RoutingExplanation
}

/**
 * Auto routing configuration for localrouter/auto virtual model.
 * Rust: crates/lr-config/src/types.rs - AutoModelConfig struct
 */
export type CandidateOrdering = 'priority' | 'estimated_cost' | 'observed_ttft' | 'observed_throughput' | 'least_in_flight'
/** Rust: lr-config/src/adaptive_routing.rs */
export interface AdaptiveRoutingConfig {
  ordering: CandidateOrdering
  min_samples: number
  observation_window_secs: number
  max_attempts: number | null
  attempt_timeout_ms: number | null
  total_timeout_ms: number | null
  infrastructure_cooldown: boolean
}
/** Rust: lr-router/src/adaptive.rs */
export interface ObservedPerformance {
  in_flight: number | null
  ttft_ms: number | null
  output_tokens_per_second: number | null
  ttft_samples: number
  throughput_samples: number
  retry_after_ms: number | null
}
/** Rust: lr-config/src/session_routing.rs */
export interface SessionRoutingConfig {
  enabled: boolean
  classifier_reuse: boolean
  forward_cache_key: boolean
  ttl_secs: number
}
export interface AutoModelConfig {
  permission: PermissionState
  model_name: string
  prioritized_models: [string, string][]
  available_models: [string, string][]
  routing_policy?: RoutingPolicy | null
  adaptive_routing?: AdaptiveRoutingConfig
  session_routing?: SessionRoutingConfig
}

/**
 * Rate limit configuration for strategies.
 * Rust: crates/lr-config/src/types.rs - StrategyRateLimit struct
 */
export interface StrategyRateLimit {
  limit_type: 'requests' | 'input_tokens' | 'output_tokens' | 'total_tokens' | 'cost'
  value: number
  time_window: 'minute' | 'hour' | 'day'
  enabled: boolean
}
/** Rust defaults enabled to true on input; serialized responses always include it. */
export type StrategyRateLimitInput = Omit<StrategyRateLimit, 'enabled'> & { enabled?: boolean }

/**
 * Strategy configuration.
 * Rust: crates/lr-config/src/types.rs - Strategy struct
 */
/** Rust: crates/lr-config/src/types.rs - FreeTierFallback enum */
export type FreeTierFallback = 'off' | 'ask' | 'allow'

/** Rust: crates/lr-config/src/named_routes.rs - RouteSnapshot */
export interface RouteSnapshot { model_name: string; prioritized_models: [string,string][]; available_models: [string,string][]; routing_policy: RoutingPolicy | null; adaptive_routing: AdaptiveRoutingConfig; session_routing: SessionRoutingConfig }
/** Rust: crates/lr-config/src/named_routes.rs - RouteRevision */
export interface RouteRevision { revision:number; label:string; published_at:number; snapshot:RouteSnapshot }
/** Rust: crates/lr-config/src/named_routes.rs - NamedRouteVersions */
export interface NamedRouteVersions { draft:RouteSnapshot | null; active_revision:number | null; revisions:RouteRevision[]; next_revision:number }

/** Rust: crates/lr-core/src/control/commands_named_routes.rs - NamedRouteStatus */
export interface NamedRouteStatus { strategy_id:string; fingerprint:string; active:RouteSnapshot; published_revision:number | null; modified_since_publication:boolean; versions:NamedRouteVersions }
/** Rust: crates/lr-core/src/control/commands_named_routes.rs - NamedRouteAction */
export type NamedRouteAction = { action:'save_draft'; snapshot:RouteSnapshot } | { action:'discard_draft' } | { action:'publish'; label:string } | { action:'rollback'; revision:number } | { action:'remove_revision'; revision:number }

/** Rust: crates/lr-config/src/routing_profiles.rs */
export interface RoutingProfileBinding { profile_id: string; revision: number }
/** Rust: crates/lr-config/src/routing_profiles.rs */
export interface RoutingProfile { id: string; name: string; active: RouteSnapshot; versions: NamedRouteVersions }
/** Rust: crates/lr-core/src/control/commands_routing_profiles.rs */
export interface RoutingProfileClient { client_id: string; client_name: string; strategy_id: string; issues: string[] }
/** Rust: crates/lr-core/src/control/commands_routing_profiles.rs */
export interface RoutingProfileStatus { profile: RoutingProfile; fingerprint: string; clients: RoutingProfileClient[]; revision_clients: Record<string, RoutingProfileClient[]> }
/** Rust: crates/lr-core/src/control/commands_routing_profiles.rs */
export interface RoutingProfilesState { profiles: RoutingProfileStatus[]; strategy: Strategy | null; strategy_fingerprint: string | null; strategy_clients: RoutingProfileClient[] }
/** Rust: crates/lr-core/src/control/commands_routing_profiles.rs */
export type RoutingProfileAction = NamedRouteAction | { action: 'rename'; name: string } | { action: 'delete' }

export interface Strategy {
  routing_profile?: RoutingProfileBinding | null
  model_permissions: ModelPermissions
  route_versions?: NamedRouteVersions
  response_cache?: ResponseCacheConfig
  id: string
  name: string
  parent?: string | null
  allowed_models: AvailableModelsSelection
  /** Always present after config v25 migration (unified model selection) */
  auto_config?: AutoModelConfig | null
  rate_limits: StrategyRateLimit[]
  free_tier_only?: boolean
  free_tier_fallback?: FreeTierFallback
}

// =============================================================================
// Free Tier Types
// Rust: crates/lr-config/src/types.rs, crates/lr-core/src/control/commands_free_tier.rs
// =============================================================================

/**
 * Free tier reset period.
 * Rust: crates/lr-config/src/types.rs - FreeTierResetPeriod enum
 */
export type FreeTierResetPeriod = 'daily' | 'monthly' | 'never'

/**
 * Credit detection method.
 * Rust: crates/lr-config/src/types.ts - CreditDetection enum
 */
export type CreditDetection =
  | { type: 'local_only' }
  | { type: 'provider_api' }
  | { type: 'custom_endpoint'; url: string; method: string; headers: [string, string][]; remaining_credits_path: string | null; total_credits_path: string | null; is_free_tier_path: string | null }

/**
 * Free tier kind discriminated union.
 * Rust: crates/lr-config/src/types.rs - FreeTierKind enum
 */
export type FreeTierKind =
  | { kind: 'none' }
  | { kind: 'always_free_local' }
  | { kind: 'subscription' }
  | { kind: 'rate_limited_free'; max_rpm: number; max_rpd: number; max_tpm: number; max_tpd: number; max_monthly_calls: number; max_monthly_tokens: number }
  | { kind: 'credit_based'; budget_usd: number; reset_period: FreeTierResetPeriod; detection: CreditDetection }
  | {
      kind: 'free_models_only'
      /** Always free: exact ids or globs (`*` = any run of characters) */
      free_model_patterns: string[]
      /** Never free: exact ids or globs; checked first */
      excluded_models?: string[]
      /** Ordered rules; the first enabled rule that matches decides */
      rules?: FreeModelRule[]
      max_rpm: number
    }

/**
 * What a matching free-model rule decides.
 * Rust: crates/lr-config/src/types.rs - FreeModelRuleEffect enum
 */
export type FreeModelRuleEffect = 'include' | 'exclude' | 'unknown'

/**
 * How a model id pattern is read.
 * Rust: crates/lr-config/src/types.rs - ModelIdPatternSyntax enum
 */
export type ModelIdPatternSyntax = 'exact' | 'glob' | 'regex' | 'unknown'

/**
 * Comparison of a listing field with a rule's value.
 * Rust: crates/lr-config/src/types.rs - FieldOp enum
 */
export type FieldOp =
  | 'exists'
  | 'not_exists'
  | 'equals'
  | 'not_equals'
  | 'contains'
  | 'matches'
  | 'lt'
  | 'lte'
  | 'gt'
  | 'gte'
  | 'unknown'

/**
 * Where a zero-price rule looks for a model's price.
 * Rust: crates/lr-config/src/types.rs - PriceSource enum
 */
export type PriceSource = 'pricing_override' | 'provider_listing' | 'unknown'

/**
 * Condition of a free-model rule.
 * Rust: crates/lr-config/src/types.rs - FreeModelCondition enum
 */
export type FreeModelCondition =
  | { type: 'model_id'; pattern: string; syntax?: ModelIdPatternSyntax; case_insensitive?: boolean }
  /** `pointer` is a JSON Pointer (RFC 6901) into the model's listing entry */
  | { type: 'field'; pointer: string; op: FieldOp; value?: unknown }
  /** RFC 9535 filter expression; `@` is the model's listing entry */
  | { type: 'json_path'; expression: string }
  | { type: 'zero_price'; sources?: PriceSource[]; input_pointer?: string | null; output_pointer?: string | null }
  | { type: 'unsupported' }

/**
 * One free-model rule.
 * Rust: crates/lr-config/src/types.rs - FreeModelRule struct
 */
export interface FreeModelRule {
  enabled?: boolean
  effect?: FreeModelRuleEffect
  when: FreeModelCondition
  label?: string | null
}

/**
 * What decided whether a model is free.
 * Rust: crates/lr-providers/src/free_models.rs - DecidedBy enum
 */
export type FreeModelDecidedBy =
  | 'no_free_tier'
  | 'provider'
  | 'price_override'
  | 'excluded_list'
  | 'included_list'
  | 'rule'
  | 'no_rule'

/**
 * Whether a model is free for free-tier-only strategies, and why.
 * Rust: crates/lr-providers/src/free_models.rs - FreeModelDecision struct
 * (ModelFreeTierInfo in crates/lr-core/src/control/commands_providers.rs)
 */
export interface ModelFreeTierInfo {
  is_free: boolean
  decided_by: FreeModelDecidedBy
  rule_index: number | null
  reason: string
}

/**
 * A problem with a free-model rule or list entry.
 * Rust: crates/lr-providers/src/free_models.rs - RuleError struct
 */
export interface FreeModelRuleError {
  /** The rule, or null for the always-free / never-free lists */
  rule_index: number | null
  field: string
  message: string
}

/**
 * One model in the free-model rules preview.
 * Rust: crates/lr-core/src/control/commands_free_tier.rs - FreeModelPreviewRow struct
 */
export interface FreeModelPreviewRow {
  model_id: string
  name: string
  enabled: boolean
  has_metadata: boolean
  free: ModelFreeTierInfo
}

/**
 * Result of preview_free_model_rules.
 * Rust: crates/lr-core/src/control/commands_free_tier.rs - FreeModelRulesPreview struct
 */
export interface FreeModelRulesPreview {
  models: FreeModelPreviewRow[]
  errors: FreeModelRuleError[]
  /** Per rule: how many models its condition matches */
  rule_matches: number[]
  free_count: number
  discovery_error: string | null
  metadata_available: boolean
}

/**
 * Provider free tier status for UI display.
 * Rust: crates/lr-core/src/control/commands_free_tier.rs - ProviderFreeTierStatus struct
 */
export interface ProviderFreeTierStatus {
  provider_instance: string
  provider_type: string
  display_name: string
  free_tier: FreeTierKind
  is_user_override: boolean
  supports_credit_check: boolean
  rate_rpm_used: number | null
  rate_rpm_limit: number | null
  rate_rpd_used: number | null
  rate_rpd_limit: number | null
  rate_tpm_used: number | null
  rate_tpm_limit: number | null
  rate_tpd_used: number | null
  rate_tpd_limit: number | null
  rate_monthly_calls_used: number | null
  rate_monthly_calls_limit: number | null
  rate_monthly_tokens_used: number | null
  rate_monthly_tokens_limit: number | null
  credit_used_usd: number | null
  credit_budget_usd: number | null
  credit_remaining_usd: number | null
  is_backed_off: boolean
  backoff_retry_after_secs: number | null
  backoff_reason: string | null
  cost_backoff_active: boolean
  cost_backoff_retry_after_secs: number | null
  cost_backoff_duration_secs: number | null
  cost_backoff_last_trigger: string | null
  cost_backoff_trigger_count: number
  has_capacity: boolean
  status_message: string
}

// =============================================================================
// Provider Types
// Rust: crates/lr-providers/src/registry.rs, src-tauri/src/providers/mod.rs
// =============================================================================

/**
 * Provider instance information.
 * Rust: crates/lr-providers/src/registry.rs - ProviderInstanceInfo struct
 */
export interface ProviderInstanceInfo {
  instance_name: string
  provider_type: string
  provider_name: string
  created_at: string
  enabled: boolean
}

/**
 * One way to install an engine on this platform.
 * Rust: crates/lr-engines/src/detect.rs - InstallOptionView (flattens recipes::InstallOption)
 */
export interface EngineInstallOptionView {
  id: string
  label: string
  /** `command`: a package-manager command; `download`: LocalRouter downloads the release */
  kind: EngineInstallKind
  /** The exact shell command (command options only) */
  command: string | null
  /** What a download option does (download options only) */
  description: string | null
  /** Package manager the command uses, e.g. "brew" (null for downloads) */
  program: string | null
  needs_sudo: boolean
  notes: string | null
  /** The app may run this option (no password prompt needed) */
  runnable: boolean
  /** The command's program is on PATH (always true for downloads) */
  program_found: boolean
  recommended: boolean
}

/** Rust: crates/lr-engines/src/recipes.rs - InstallKind */
export type EngineInstallKind = 'command' | 'download'

/** Where an engine's executable was found. Rust: crates/lr-engines/src/detect.rs - EngineSource */
export type EngineSource = 'override' | 'managed' | 'path'

/** Rust: crates/lr-engines/src/detect.rs - RequirementStatus */
export interface EngineRequirementStatus {
  recipe: string
  display_name: string
  found: boolean
  path: string | null
}

/**
 * Detection result for a Local Embedded provider's engine.
 * Rust: crates/lr-engines/src/detect.rs - EngineStatus
 */
export interface EngineStatus {
  recipe: string
  display_name: string
  found: boolean
  path: string | null
  binary: string | null
  /** Where `path` came from: the chosen file, LocalRouter's managed install, or PATH */
  source: EngineSource | null
  /** Release tag of LocalRouter's managed install, if any */
  managed_tag: string | null
  /** Build of the managed install, e.g. "vulkan" */
  managed_build: string | null
  version: string | null
  build: number | null
  supported: boolean
  unsupported_reason: string | null
  /** A chosen/self-built executable still works when `supported` is false */
  allow_own_binary: boolean
  requirements: EngineRequirementStatus[]
  install: EngineInstallOptionView[]
  docs_url: string
}

/** Rust: crates/lr-engines/src/supervisor.rs - EngineProcessInfo */
export interface EngineProcessInfo {
  key: string
  label: string
  state: 'starting' | 'running' | 'exited' | 'failed'
  port: number | null
  pid: number | null
  uptime_secs: number | null
  idle_secs: number | null
  /** Requests being answered or, while starting, waiting for the engine */
  in_flight: number
  restarts: number
  last_error: string | null
}

/** Payload of the `engine-install-output` event */
export interface EngineInstallOutputEvent {
  run_id: string
  stream: 'stdout' | 'stderr'
  line: string
}

/** Payload of the `engine-install-finished` event */
export interface EngineInstallFinishedEvent {
  run_id: string
  exit_code: number | null
  cancelled: boolean
  error: string | null
}

// ============================================================================
// Local models (Hugging Face Hub, downloads, library, Hugging Face account)
// ============================================================================

/** Rust: crates/lr-local-models/src/hub.rs - HubModelSummary struct */
export interface HubModelSummary {
  id: string
  author: string | null
  downloads: number
  likes: number
  last_modified: string | null
  /** null when not gated, else "auto" / "manual" */
  gated: string | null
  pipeline_tag: string | null
  library_name: string | null
  tags: string[]
  /** Parameter count (gguf.total) */
  parameters: number | null
  architecture: string | null
  context_length: number | null
}

/** Rust: crates/lr-local-models/src/hub.rs - HubPage struct */
export interface HubPage {
  models: HubModelSummary[]
  /** Pass back as `cursor` for the next page */
  next_cursor: string | null
}

/** Rust: crates/lr-local-models/src/hub.rs - HubFile struct */
export interface HubFile {
  path: string
  size: number | null
  sha256: string | null
}

/** Rust: crates/lr-local-models/src/hub.rs - GgufVariant struct */
export interface GgufVariant {
  /** File name without .gguf and the split suffix */
  name: string
  /** Repo paths of the parts, in order */
  files: string[]
  size_bytes: number | null
  /** Quantisation guessed from the file name */
  quant: string | null
  /** Every split part is present */
  complete: boolean
}

/** Rust: crates/lr-core/src/control/commands_local_models.rs - LocalRepoDetails struct */
export interface LocalRepoDetails {
  id: string
  /** Commit SHA; pass back as `revision` */
  sha: string | null
  gated: string | null
  gate_prompt: string | null
  license: string | null
  pipeline_tag: string | null
  repo_url: string
  variants: GgufVariant[]
  files: HubFile[]
}

/** Rust: crates/lr-local-models/src/classify.rs - ModelKind enum */
export type LocalModelKind = 'chat' | 'completion' | 'embedding' | 'reranker' | 'projector' | 'adapter' | 'unsupported'

/** Rust: crates/lr-local-models/src/gguf.rs - GgufSummary struct */
export interface GgufSummary {
  architecture: string | null
  name: string | null
  file_type: number | null
  quant: string | null
  context_length: number | null
  embedding_length: number | null
  block_count: number | null
  head_count: number | null
  head_count_kv: number | null
  key_length: number | null
  value_length: number | null
  sliding_window: number | null
  pooling_type: number | null
  causal: boolean | null
  has_chat_template: boolean
  chat_template_mentions_tools: boolean
  split_count: number | null
  expert_count: number | null
  is_projector: boolean
  has_cls_tensors: boolean
}

/** Rust: crates/lr-local-models/src/fit.rs - KvCacheType enum */
export type KvCacheType = 'f16' | 'q8_0' | 'q4_0'

/** Rust: crates/lr-local-models/src/fit.rs - FitVerdict enum */
export type FitVerdict = 'fits' | 'tight' | 'too_large' | 'unknown'

/** Rust: crates/lr-local-models/src/fit.rs - FitEstimate struct */
export interface FitEstimate {
  weights_bytes: number
  kv_bytes: number
  overhead_bytes: number
  total_bytes: number
  budget_bytes: number | null
  verdict: FitVerdict
  context_length: number
}

/** Rust: crates/lr-local-models/src/hardware.rs - HardwareInfo struct */
export interface HardwareInfo {
  os: string
  arch: string
  total_ram_bytes: number
  available_ram_bytes: number
  cpu_cores: number
  unified_memory: boolean
  gpu_budget_bytes: number | null
}

/** Rust: crates/lr-core/src/control/commands_local_models.rs - RemoteModelInspection struct */
export interface RemoteModelInspection {
  summary: GgufSummary
  kind: LocalModelKind
  fit: FitEstimate
  /** Largest standard context (4K-128K) that fits */
  max_context: number | null
  hardware: HardwareInfo
}

/** Rust: crates/lr-local-models/src/download.rs - DownloadState enum */
export type DownloadState = 'queued' | 'running' | 'paused' | 'verifying' | 'done' | 'failed' | 'cancelled'

/**
 * A download job. Also the payload of the `local-model-download-progress` event.
 * Rust: crates/lr-local-models/src/download.rs - DownloadJobView struct
 */
export interface DownloadJobView {
  id: string
  repo: string
  /** Commit SHA the job is pinned to */
  revision: string
  files: string[]
  state: DownloadState
  bytes_done: number
  bytes_total: number
  speed_bps: number
  current_file: string | null
  error: string | null
  target_dir: string
  /** What the download is for (e.g. `image:<model>`); null for library models */
  purpose: string | null
}

/**
 * Payload of the `local-model-download-finished` event.
 * Rust: crates/lr-core/src/control/commands_local_models.rs - DownloadFinishedEvent struct
 */
export interface DownloadFinishedEvent {
  job: DownloadJobView
  /** Library ids added by a finished download */
  added_models: string[]
  /** Files downloaded but could not be added to the library */
  library_error: string | null
}

/**
 * Payload of the `local-models-library-changed` event.
 * Rust: crates/lr-core/src/control/commands_local_models.rs - LibraryChangedEvent struct
 */
export interface LibraryChangedEvent {
  added_models: string[]
}

/** Rust: crates/lr-local-models/src/library.rs - EntrySource enum */
export type LibraryEntrySource =
  | { type: 'hugging_face'; repo: string; revision: string; files: string[] }
  | { type: 'imported' }

/** Rust: crates/lr-local-models/src/library.rs - LibraryEntry struct */
export interface LibraryEntry {
  id: string
  display_name: string
  source: LibraryEntrySource
  model_path: string
  extra_parts: string[]
  projector_path: string | null
  kind: LocalModelKind
  quant: string | null
  architecture: string | null
  context_length: number | null
  pooling_type: number | null
  has_tools: boolean
  size_bytes: number
  installed_at: string
}

/** Rust: crates/lr-core/src/control/commands_local_models.rs - LocalLibraryView struct */
export interface LocalLibraryView {
  entries: LibraryEntry[]
  disk_usage_bytes: number
  storage_dir: string
}

/**
 * A model with an engine process; models not listed are unloaded.
 * Rust: crates/lr-providers/src/embedded/mod.rs - EmbeddedModelState struct
 */
export interface EmbeddedModelState {
  model: string
  state: 'starting' | 'running' | 'exited' | 'failed'
  port: number | null
  idle_secs: number | null
  last_error: string | null
}

/** Rust: crates/lr-providers/src/embedded/mod.rs - EmbeddedCatalogModel struct */
export interface EmbeddedCatalogModel {
  id: string
  name: string
  /** Approximate download, e.g. "3.8 GB" */
  download_size: string
  guidance: string | null
  downloaded: boolean
  downloading: boolean
  download_error: string | null
  /** 0–1 while downloading, when known */
  progress: number | null
  /** A downloaded model can be deleted from the Models tab */
  removable: boolean
  /** Why the model cannot be downloaded here (e.g. it needs a newer engine) */
  unavailable: string | null
}

/** Rust: crates/lr-local-models/src/auth.rs - HfAccount struct */
export interface HfAccount {
  signed_in: boolean
  method: 'token' | 'oauth' | null
  username: string | null
  /** OAuth access-token expiry (unix seconds) */
  expires_at: number | null
}

/** Rust: crates/lr-core/src/control/commands_local_models.rs - HfSignInStart struct */
export interface HfSignInStart {
  flow_id: string
  /** Open in the browser */
  auth_url: string
}

/** Rust: crates/lr-core/src/control/commands_local_models.rs - HfSignInStatus struct */
export interface HfSignInStatus {
  state: 'pending' | 'success' | 'error' | 'timeout' | 'cancelled'
  message: string | null
  account: HfAccount | null
}

/**
 * Provider type information from the registry.
 * Rust: crates/lr-providers/src/registry.rs - ProviderTypeInfo struct
 */
export interface ProviderTypeInfo {
  provider_type: string
  display_name: string
  category: string
  description: string
  setup_parameters: SetupParameter[]
  default_free_tier: FreeTierKind
  free_tier_short_text: string
  free_tier_long_text: string
  free_tier_notes: string | null
  /** Official docs/homepage; null when the provider has no meaningful page */
  docs_url?: string | null
  /** Page where the user creates or copies their API key */
  api_key_url?: string | null
  /** False for retired types hidden from the Add Provider list (existing instances still load) */
  listed: boolean
}

/**
 * Setup parameter for provider configuration.
 * Rust: crates/lr-providers/src/factory.rs - SetupParameter struct
 */
export interface SetupParameter {
  key: string
  param_type:
    | 'api_key'
    | 'base_url'
    | 'organization'
    | 'model'
    | 'string'
    | 'number'
    | 'boolean'
    | 'headers'
    | 'oauth'
  required: boolean
  description: string
  default_value?: string | null
  sensitive: boolean
}

// =============================================================================
// Model Types
// Rust: src-tauri/src/providers/mod.rs
// =============================================================================

/**
 * Model information.
 * Rust: src-tauri/src/providers/mod.rs - ModelInfo struct
 */
export interface ModelInfo {
  id: string
  name: string
  provider: string
  parameter_count?: number | null
  context_window?: number | null
  supports_streaming: boolean
  capabilities: string[]
  detailed_capabilities?: ModelCapabilities | null
}

/**
 * Detailed model capabilities.
 * Rust: src-tauri/src/providers/mod.rs - ModelCapabilities struct
 */
export interface ModelCapabilities {
  chat: boolean
  completion: boolean
  embeddings: boolean
  function_calling: boolean
  vision: boolean
  json_mode: boolean
  structured_outputs: boolean
}

/**
 * Detailed model info with pricing and free-tier status.
 * Rust: crates/lr-core/src/control/commands_providers.rs - DetailedModelInfo struct
 */
export interface DetailedModelInfo {
  display_name: string
  model_id: string
  provider_instance: string
  provider_type: string
  capabilities: string[]
  context_window: number
  supports_streaming: boolean
  input_price_per_million?: number | null
  output_price_per_million?: number | null
  parameter_count?: string | null
  /** Rust: PricingSource enum */
  pricing_source?: 'catalog' | 'override' | 'listing' | null
  /** Whether the model counts as free under its provider's free tier */
  free_tier_model?: ModelFreeTierInfo | null
}

/**
 * Model pricing information.
 * Rust: crates/lr-catalog/src/types.rs - ModelPricing struct
 */
export interface ModelPricing {
  input_per_million: number
  output_per_million: number
  cache_read_per_million?: number | null
  cache_write_per_million?: number | null
}

// =============================================================================
// Per-provider model settings (manual models, visibility, overrides)
// Rust: crates/lr-config/src/types.rs, crates/lr-core/src/control/commands_providers.rs
// =============================================================================

/**
 * A model capability in a per-model capability override.
 * Rust: crates/lr-config/src/types.rs - ModelCapabilityKind enum
 */
export type ModelCapabilityKind =
  | 'chat'
  | 'completion'
  | 'embedding'
  | 'vision'
  | 'function_calling'
  | 'audio'
  | 'text_to_speech'
  | 'decision'
  | 'image_generation'
  | 'unknown'

/**
 * Price override for one model, per million tokens.
 * Rust: crates/lr-config/src/types.rs - ModelPricingOverride struct
 */
export interface ModelPricingOverride {
  input_per_million: number
  output_per_million: number
}

/**
 * One model's settings within a provider instance.
 * Rust: crates/lr-config/src/types.rs - ModelEntry struct
 */
export interface ModelEntry {
  id: string
  /** Added by hand: offered even when the provider does not list it */
  manual?: boolean
  /** Explicit visibility; absent follows show_new_models (manual models are shown) */
  enabled?: boolean | null
  display_name?: string | null
  context_window?: number | null
  /** Replaces the listed capabilities entirely */
  capabilities?: ModelCapabilityKind[] | null
  pricing?: ModelPricingOverride | null
}

/**
 * Per-provider model settings.
 * Rust: crates/lr-config/src/types.rs - ProviderModelSettings struct
 */
export interface ProviderModelSettings {
  /** Absent: provider default (on, except a listing that names more than is installed) */
  show_new_models?: boolean | null
  entries?: ModelEntry[]
}

/**
 * Where a managed model comes from.
 * Rust: crates/lr-providers/src/model_settings.rs - ModelSource enum
 */
export type ManagedModelSource = 'discovered' | 'manual' | 'manual_and_discovered' | 'missing'

/**
 * One model of a provider instance with its settings applied.
 * Rust: crates/lr-core/src/control/commands_providers.rs - ManagedModelInfo struct
 */
export interface ManagedModelInfo {
  id: string
  /** Display name (override applied) */
  name: string
  source: ManagedModelSource
  /** Offered in /v1/models, pickers and routing */
  enabled: boolean
  has_overrides: boolean
  context_window: number
  capabilities: ModelCapabilityKind[]
  input_price_per_million: number | null
  output_price_per_million: number | null
}

/**
 * A provider instance's models, for its Models tab.
 * Rust: crates/lr-core/src/control/commands_providers.rs - ProviderManagedModels struct
 */
export interface ProviderManagedModels {
  models: ManagedModelInfo[]
  /** Why the last model listing failed, when it did */
  discovery_error: string | null
  /** Whether discovered models without an entry of their own are shown */
  show_new_models: boolean
  /** The listing names more than is installed (FastFlowLM could not tell) */
  new_models_hidden_by_provider: boolean
  /** The provider type has the "Discover models" switch */
  has_discovery_switch: boolean
  discovery_enabled: boolean
  /** Models listed or added but not offered */
  hidden_count: number
}

// =============================================================================
// MCP Server Types
// Rust: crates/lr-core/src/control/commands_mcp.rs, crates/lr-mcp/src/manager.rs
// =============================================================================

/**
 * MCP transport configuration.
 * Rust: crates/lr-config/src/types.rs - McpTransportConfig enum
 */
export type McpTransportConfig =
  | { type: 'stdio'; command: string; args?: string[]; env?: Record<string, string>; cwd?: string | null }
  | { type: 'http_sse'; url: string; headers?: Record<string, string> }
  | { type: 'websocket'; url: string }

/**
 * MCP authentication configuration.
 * Rust: crates/lr-config/src/types.rs - McpAuthConfig enum
 */
export type McpAuthConfig =
  | { type: 'none' }
  | { type: 'bearer_token'; token_ref: string }
  /** Values remain in the keychain; updates use raw headers and blank values retain existing secrets. */
  | { type: 'custom_headers'; header_refs: Record<string, string> }
  | { type: 'oauth'; client_id: string; client_secret_ref: string; auth_url: string; token_url: string; scopes: string[] }
  | { type: 'oauth_browser'; auth_url: string; token_url: string; client_id: string; client_secret_ref: string; scopes: string[]; redirect_uri: string; issuer?: string | null }
  | { type: 'env_vars'; env_refs: Record<string, string> }

/**
 * MCP server information.
 * Rust: crates/lr-core/src/control/commands_mcp.rs - McpServerInfo struct
 */
export interface McpServerInfo {
  id: string
  name: string
  transport: string
  transport_config: McpTransportConfig
  auth_config?: McpAuthConfig | null
  enabled: boolean
  running: boolean
  created_at: string
  proxy_url: string
  gateway_url: string
  url?: string | null
}

/**
 * MCP server capabilities (tools, resources, prompts).
 * Rust: crates/lr-core/src/control/commands_mcp.rs - McpServerCapabilities struct
 */
export interface McpServerCapabilities {
  tools: McpTool[]
  resources: McpResource[]
  prompts: McpPrompt[]
  server_name: string
}

/** Rust: crates/lr-core/src/control/commands_mcp.rs - McpGatewaySettingsResponse struct */
export interface McpGatewaySettingsResponse {
  sampling: 'passthrough' | 'direct_allow' | 'direct_ask' | 'off'
  elicitation_mode: 'passthrough' | 'direct' | 'off'
}

/** Params for set_mcp_gateway_settings */
export interface SetMcpGatewaySettingsParams {
  sampling?: string | null
  elicitationMode?: string | null
}

/**
 * MCP tool definition.
 */
export interface McpTool {
  name: string
  description?: string | null
  input_schema?: Record<string, unknown> | null
}

/**
 * MCP resource definition.
 */
export interface McpResource {
  uri: string
  name: string
  description?: string | null
  mime_type?: string | null
}

/**
 * MCP prompt definition.
 */
export interface McpPrompt {
  name: string
  description?: string | null
  arguments?: McpPromptArgument[] | null
}

/**
 * MCP prompt argument.
 */
export interface McpPromptArgument {
  name: string
  description?: string | null
  required?: boolean
}

// =============================================================================
// Skills Types
// Rust: crates/lr-skills/src/types.rs
// =============================================================================

/**
 * Skill information.
 * Rust: crates/lr-skills/src/types.rs - SkillInfo struct
 */
export interface SkillInfo {
  name: string
  version?: string | null
  description?: string | null
  author?: string | null
  tags: string[]
  extra: Record<string, unknown>
  source_path: string
  /** Directory containing this skill's SKILL.md */
  skill_dir: string
  script_count: number
  reference_count: number
  asset_count: number
  enabled: boolean
}

/**
 * Kind of a configured skill source.
 * Rust: crates/lr-core/src/control/commands.rs - SkillSourceKind enum
 */
export type SkillSourceKind = 'user' | 'marketplace' | 'archive' | 'directory'

/**
 * A configured skill source path and its discovered skills.
 * Rust: crates/lr-core/src/control/commands.rs - SkillSourceInfo struct
 */
export interface SkillSourceInfo {
  /** Source path exactly as configured (key for source-level permissions) */
  path: string
  label: string
  kind: SkillSourceKind
  exists: boolean
  skill_count: number
  /** Why the last scan could not load this source; null when it loaded */
  error: string | null
}

/**
 * Skill tool info returned from get_skill_tools.
 * Rust: crates/lr-core/src/control/commands.rs - SkillToolInfo struct
 */
export interface SkillToolInfo {
  name: string
  description?: string | null
}

/**
 * Skill file info returned from get_skill_files.
 * Rust: crates/lr-core/src/control/commands.rs - SkillFileInfo struct
 */
export interface SkillFileInfo {
  /** Path relative to the skill directory */
  name: string
  /** Absolute path */
  path: string
  category: 'skill_md' | 'script' | 'reference' | 'asset'
  content_preview?: string | null
}

/**
 * Skills configuration.
 * Rust: crates/lr-config/src/types.rs - SkillsConfig struct
 */
export interface SkillsConfig {
  paths: string[]
  disabled_skills: string[]
  async_enabled: boolean
  tool_name: string
}

// =============================================================================
// Push Relay Types
// Rust: crates/lr-config/src/push_relay.rs, crates/lr-core/src/control/commands_push_relay.rs
// =============================================================================

/**
 * Allow / Ask / Off for pushed events — the same vocabulary as MCP permissions
 * (PermissionState). Rust reads an older `block` as `off`.
 * Rust: crates/lr-config/src/push_relay.rs - PushPermission enum
 */
export type PushPermission = 'allow' | 'ask' | 'off'

/**
 * Per-client push permission tree; an absent entry inherits from the level above
 * (event type → server → client → global default).
 * Rust: crates/lr-config/src/push_relay.rs - PushPermissions struct
 */
export interface PushPermissions {
  /** Client-wide override (absent = inherit the global default) */
  global?: PushPermission | null
  /** Per upstream server id (omitted when empty) */
  servers?: Record<string, PushPermission>
  /** Per event type, keyed `server_id__event_name` (omitted when empty) */
  events?: Record<string, PushPermission>
}

/**
 * Delivery mode an upstream offers for an event type (SEP-3415).
 * Rust: crates/lr-config/src/push_relay.rs - EventDeliveryMode enum
 */
export type EventDeliveryMode = 'push' | 'poll' | 'webhook'

/**
 * Global Push Relay settings: the default permission (Allow / Ask / Off, the
 * only global control), the Claude Channels rate and how much event history
 * each client keeps. Every other limit is internal to the relay and not
 * configurable.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushRelayConfigView struct
 */
export interface PushRelayConfig {
  /** Off with no client override enabling anything turns Push Relay off entirely */
  default_permission: PushPermission
  /** Claude Channels messages per client session per minute (default 10, 1–600) */
  channel_messages_per_minute: number
  /** Hours an event stays in a client's journal (default 24, 1–720) */
  history_retention_hours: number
  /** Events kept in each client's journal (default 10,000, 100–1,000,000) */
  history_max_events: number
}

/**
 * One event type an upstream offers.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushEventTypeInfo struct
 */
export interface PushEventTypeInfo {
  /** The upstream's own (unqualified) event name */
  name: string
  description: string | null
  modes: EventDeliveryMode[]
  /** Push or poll is offered (webhook-only types are not supported) */
  supported: boolean
}

/**
 * Remembered push capabilities of one MCP server.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushSourceInfo struct
 */
export interface PushSourceInfo {
  server_id: string
  server_name: string
  enabled: boolean
  /** none = never observed; stale = observed under a different server configuration */
  snapshot_status: 'none' | 'stale' | 'current'
  protocol_version: string | null
  /** When the remembered capabilities last changed (RFC 3339) */
  observed_at: string | null
  channels: boolean
  resource_subscribe: boolean
  events: PushEventTypeInfo[]
  has_consumable_push: boolean
  /**
   * Enabled clients that may receive at least one of this server's push sources
   * (MCP access and a permission other than Off); 0 when push is off for all.
   */
  receiving_clients: number
}

/** Live ingress state of one upstream event type */
export type PushIngressState = 'listening' | 'connecting' | 'reconnecting' | 'idle'

/**
 * Live ingress of one upstream event type.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushEventIngressStatus struct
 */
export interface PushEventIngressStatus {
  /** The upstream's own event name (`channel.message` for Claude Code channel messages) */
  event: string
  /** push, poll, channel or resource (a held `resources/subscribe`) while LocalRouter listens */
  ingress_mode: 'push' | 'poll' | 'channel' | 'resource' | null
  state: PushIngressState
  /** Why the last attempt failed (while reconnecting) */
  last_error: string | null
  /** Open upstream subscriptions (one per connection and arguments) */
  subscriptions: number
  /** Events received since LocalRouter started */
  events_received: number
  /** RFC 3339 */
  last_event_at: string | null
}

/**
 * What LocalRouter is doing with one MCP server's push right now, from the running relay.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - McpServerPushStatus struct
 */
export interface McpServerPushStatus {
  server_id: string
  /** The Push Relay runs in this process */
  relay_running: boolean
  /** At least one event type is being listened to */
  listening: boolean
  /** Event types with live ingress or events received since start; a missing type is idle */
  event_types: PushEventIngressStatus[]
  /** Events received from the server since LocalRouter started */
  events_received: number
  /** RFC 3339 */
  last_event_at: string | null
  /** Clients consuming the server's events right now (stream, recent poll, webhook, watch, channel) */
  consuming_clients: number
  /** Downstream sessions among them */
  consuming_sessions: number
}

/**
 * A server in a client's push tree, with the client's MCP access to it.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - ClientPushServerAccess struct
 */
export interface ClientPushServerAccess {
  server_id: string
  /** MCP permissions allow the server; push never widens MCP access */
  mcp_access: boolean
  effective: PushPermission
}

/**
 * A client's Push Relay settings and what they resolve to.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - ClientPushSettings struct
 */
export interface ClientPushSettings {
  client_id: string
  permissions: PushPermissions
  webhook_urls: string[]
  global_default: PushPermission
  effective_client: PushPermission
  /** Any push can reach this client (the global default or an override is not Off) */
  receives_push: boolean
  servers: ClientPushServerAccess[]
}

/**
 * LocalRouter's entry in Claude Code's config and how to launch Claude.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - ClaudeCodeMcpSetup struct
 */
export interface ClaudeCodeMcpSetup {
  /** http = tools only; stdio_bridge = tools and Channels */
  transport: 'none' | 'http' | 'stdio_bridge' | 'other'
  config_path: string
  launch_command: string
  binary_path: string | null
}

// --- Held events (Ask) ---------------------------------------------------------
// Rust: crates/lr-core/src/control/commands_push_relay.rs. The `push-approvals-changed`
// event fires whenever the held queue changes.

/**
 * Decision recorded for a pushed event (Monitor `McpPushEvent` record).
 * Records stored with the older `blocked` are shown as `off`
 * (see `normalizePushDecision`).
 * Rust: crates/lr-mcp/src/gateway/push_relay/relay.rs - monitor decisions
 */
export type PushEventDecision =
  | 'pending'
  | 'allowed'
  | 'asked_allowed'
  | 'asked_edited'
  | 'denied'
  | 'off'
  | 'hold_cap'
  | 'too_large'

/**
 * How an occurrence reached LocalRouter (Rust: journal.rs - IngressMode).
 * `test` is the built-in test source (send_push_test_event), not an upstream.
 */
export type PushIngressMode = 'push' | 'poll' | 'channel' | 'test'

/**
 * What send_push_test_event sent.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushTestEventResult struct
 */
export interface PushTestEventResult {
  /** Namespaced event id, `localrouter__test-…` */
  event_id: string
  /** `localrouter__test.event` */
  name: string
  /** Clients it was admitted to, each under its own permission (Allow / Ask / Block) */
  client_ids: string[]
}

/**
 * A Claude Code channel message (`notifications/claude/channel`) as a STDIO
 * bridge session receives it, rendered by the relay.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PushChannelPreview struct
 */
export interface PushChannelPreview {
  content: string
  /** `source`, `event`, `event_id` */
  meta: Record<string, string>
}

/**
 * How an occurrence is delivered to a client (Monitor `egress_modes`).
 * Rust: relay.rs - HolderKind::egress (`tools` covers EventPoll/EventWait).
 */
export type PushEgressMode = 'stream' | 'poll' | 'channel' | 'webhook' | 'tools'

/**
 * One held (Ask) event awaiting a decision for one client.
 * Rust: crates/lr-core/src/control/commands_push_relay.rs - PendingPushApproval struct
 */
export interface PendingPushApproval {
  /** The held event's id; pass to submit_push_approval */
  request_id: string
  client_id: string
  client_name: string
  server_id: string
  /** Slugified server name, as used in qualified event names */
  server_name: string
  /** Upstream (unqualified) event name */
  event_name: string
  /** `<server slug>__<event>` */
  qualified_name: string
  event_id: string
  ingress: PushIngressMode
  /** When the event was held (RFC 3339) */
  received_at: string
  /** The event's `data`, as it would be delivered */
  data: unknown
  /** Position in its (client, event type) queue; 0 = being asked now */
  position: number
  /** Other held events of the same type for this client */
  pending_of_type: number
  /** Already decided, waiting for the events ahead of it */
  decided: boolean
  /** The approval popup asking about it, while one is open */
  firewall_request_id: string | null
}

/**
 * What a Push Relay approval popup asks about.
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - PushApprovalKind enum
 */
export type PushApprovalKind = 'event' | 'webhook_url'

/**
 * A locked password manager a client needs (`password_unlock` of an approval).
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - PasswordUnlockDetails struct
 */
export interface PasswordUnlockDetails {
  id: string
  name: string
  /** Which one it is, such as `bitwarden` */
  kind: string
  account: string | null
  server: string | null
  /** What its own app unlocks it with, if that can be tried (again) */
  app: string | null
  /** What can be typed in to unlock it, such as a password */
  password: string | null
  /** Why it is not unlocked yet */
  note: string | null
}

/**
 * A password about to be put in for its reference (`password_use` of an approval).
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - PasswordUseDetails struct
 */
export interface PasswordUseDetails {
  id: string
  name: string
  kind: string
  item: string
  field: string
}

/**
 * What is about to be written to a password manager (`password_write` of an
 * approval). It never has the secrets themselves.
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - PasswordWriteDetails struct
 */
export interface PasswordWriteDetails {
  id: string
  name: string
  kind: string
  /** A new item, or a change of one there is */
  new: boolean
  /** It is deleted, and nothing else here is about it but its name */
  delete: boolean
  note: boolean
  /** What the item is called, as the vault has it if it is there already */
  item: string
  renamed: string | null
  username: string | null
  url: string | null
  password: 'generated' | 'given' | null
  /** Notes from the client */
  notes: boolean
  /** The file whose content becomes the notes */
  file: string | null
}

/**
 * Push Relay details on a firewall approval (`push_event_details`).
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - PushEventApprovalDetails struct
 */
export interface PushEventApprovalDetails {
  kind: PushApprovalKind
  /** Relay id of the held item (`request_id` for submit_push_approval) */
  hold_id: string
  server_id: string
  /** Slugified server name */
  server_name: string
  /** Upstream (unqualified) event name */
  event_name: string
  /** `<server slug>__<event>` */
  qualified_name: string
  event_id: string
  /** `push`, `poll`, `channel` or `resource` (empty for webhook URL approvals) */
  ingress_mode: string
  /** The event's data as received (`{url}` for webhook URL approvals) */
  data: unknown
  /** How the event is rendered for Claude Code Channels */
  rendered_content: string
  webhook_url?: string | null
  /** Held events of this client waiting for a decision */
  pending_for_client: number
  /** Of those, of this event type (including this one) */
  pending_of_type: number
}

/** Answer to a held event. Type-level actions apply to later events of the type; `_always` writes the client's permission tree. */
export type PushApprovalAction =
  | 'allow'
  | 'allow_edited'
  | 'deny'
  | 'allow_all_pending_of_type'
  | 'allow_type_session'
  | 'deny_type_session'
  | 'allow_type_always'
  | 'deny_type_always'

/**
 * Effective context management configuration (every field resolved).
 * Rust: crates/lr-core/src/control/commands.rs - ContextManagementConfigView struct
 */
export interface ContextManagementConfig {
  catalog_compression: boolean
  catalog_threshold_bytes: number
  response_threshold_bytes: number
  gateway_indexing: GatewayIndexingPermissions
  virtual_indexing: GatewayIndexingPermissions
  client_tools_indexing_default: IndexingState
  search_tool_name: string
  read_tool_name: string
  /** Enable semantic vector search globally (hybrid FTS5 + embeddings) */
  vector_search_enabled: boolean
}

/** Params for update_context_management_config */
export interface UpdateContextManagementConfigParams {
  catalogCompression?: boolean
  catalogThresholdBytes?: number
  responseThresholdBytes?: number
  searchToolName?: string
  readToolName?: string
  clientToolsIndexingDefault?: string
  vectorSearchEnabled?: boolean
}

/** Rust: crates/lr-core/src/control/commands.rs - CatalogCompressionPreview */
export interface CatalogCompressionPreview {
  welcome_message: string
  welcome_message_uncompressed: string
  uncompressed_size: number
  compressed_size: number
  welcome_size: number
  tool_definitions_size: number
  compressed_tool_definitions_size: number
  indexed_welcomes_count: number
  deferred_servers_count: number
  welcome_toc_dropped_count: number
  batch_toc_dropped_count: number
  servers: PreviewServerEntry[]
}

/** Rust: crates/lr-core/src/control/commands.rs - PreviewServerEntry */
export interface PreviewServerEntry {
  name: string
  is_virtual: boolean
  tool_names: string[]
  resource_names: string[]
  prompt_names: string[]
  description: string | null
  instructions: string | null
  /** "visible" | "compressed" | "deferred" | "truncated" */
  compression_state: string
  tools: PreviewToolDetail[]
  resources: PreviewResourceDetail[]
  prompts: PreviewPromptDetail[]
}

/** Tool detail for compression preview */
export interface PreviewToolDetail {
  name: string
  description: string | null
  input_schema: unknown | null
}

/** Resource detail for compression preview */
export interface PreviewResourceDetail {
  name: string
  uri: string | null
  description: string | null
}

/** Prompt detail for compression preview */
export interface PreviewPromptDetail {
  name: string
  description: string | null
}

/** Params for preview_catalog_compression */
export interface PreviewCatalogCompressionParams {
  catalogThresholdBytes: number
  source?: string | null
}

/** Params for toggle_client_context_management */
export interface ToggleClientContextManagementParams {
  clientId: string
  enabled: boolean | null
}

/** Params for toggle_client_catalog_compression */
export interface ToggleClientCatalogCompressionParams {
  clientId: string
  enabled: boolean | null
}

/**
 * A catalog source entry from a context management session.
 * Rust: crates/lr-mcp/src/gateway/gateway.rs - CatalogSourceEntry struct
 */
export interface CatalogSourceEntry {
  source_label: string
  item_type: string
  activated: boolean
}

/** Params for get_session_context_sources */
export interface GetSessionContextSourcesParams {
  sessionId: string
}

/** Params for query_session_context_index */
export interface QuerySessionContextIndexParams {
  sessionId: string
  query: string
  source?: string | null
}

/**
 * Active gateway session info.
 * Rust: crates/lr-mcp/src/gateway/gateway.rs - ActiveSessionInfo struct
 */
export interface ActiveSessionInfo {
  session_id: string
  client_id: string
  client_name: string
  duration_secs: number
  initialized_servers: number
  failed_servers: number
  total_tools: number
  context_management_enabled: boolean
  cm_indexed_sources: number
  cm_activated_tools: number
  cm_total_tools: number
  cm_catalog_threshold_bytes: number
}

// =============================================================================
// Response RAG Preview Types
// Rust: crates/lr-core/src/control/commands.rs, crates/lr-context/src/types.rs
// =============================================================================

/** Content type for search hits */
export type RagContentType = 'prose' | 'code'

/** Match layer for search hits */
export type RagMatchLayer = 'porter' | 'trigram' | 'fuzzy'

/** Rust: crates/lr-context/src/types.rs - ChunkToc */
export interface RagChunkToc {
  title: string
  line_ref: string
  depth: number
}

/** Rust: crates/lr-context/src/types.rs - IndexResult */
export interface RagIndexResult {
  source_id: number
  label: string
  total_chunks: number
  code_chunks: number
  total_lines: number
  content_bytes: number
  chunk_titles: RagChunkToc[]
}

/** Rust: crates/lr-context/src/types.rs - SearchHit */
export interface RagSearchHit {
  title: string
  content: string
  source: string
  rank: number
  content_type: RagContentType
  match_layer: RagMatchLayer
  line_start: number
  line_end: number
}

/** Rust: crates/lr-context/src/types.rs - SearchResult */
export interface RagSearchResult {
  query: string
  hits: RagSearchHit[]
  corrected_query: string | null
}

/** Rust: crates/lr-context/src/types.rs - ReadResult */
export interface RagReadResult {
  label: string
  content: string
  total_lines: number
  showing_start: string
  showing_end: string
  /** Offset that continues where this read stopped; null at the end */
  next_offset: string | null
  /** Lines from next_offset to the end */
  remaining_lines: number
}

/** Rust: crates/lr-context/src/types.rs - SourceInfo */
export interface RagSourceInfo {
  label: string
  total_lines: number
  chunk_count: number
  code_chunk_count: number
}

/** Rust: crates/lr-core/src/control/commands.rs - RagPreviewIndexResult */
export interface RagPreviewIndexResult {
  compressed_preview: string
  index_result: RagIndexResult
  sources: RagSourceInfo[]
}

/** Params for preview_rag_index */
export interface PreviewRagIndexParams {
  content: string
  label: string
  responseThresholdBytes: number
}

/** Params for preview_rag_search */
export interface PreviewRagSearchParams {
  query?: string | null
  queries?: string[] | null
  limit?: number | null
  source?: string | null
}

/** Params for preview_rag_read */
export interface PreviewRagReadParams {
  label: string
  offset?: string | null
  limit?: number | null
}

// =============================================================================
// Statistics & Metrics Types
// Rust: crates/lr-server/src/state.rs, crates/lr-monitoring/src/graphs.rs
// =============================================================================

/**
 * Graph data for charts.
 * Rust: crates/lr-monitoring/src/graphs.rs - GraphData struct
 */
export interface GraphData {
  labels: string[]
  datasets: Dataset[]
  rate_limits?: RateLimitInfo[] | null
}

/**
 * Dataset for graph charts.
 * Rust: crates/lr-monitoring/src/graphs.rs - Dataset struct
 */
export interface Dataset {
  label: string
  data: number[]
  background_color?: string | null
  border_color?: string | null
  fill?: boolean | null
  tension?: number | null
}

/**
 * Rate limit info for graph annotations.
 * Rust: crates/lr-monitoring/src/graphs.rs - RateLimitInfo struct
 */
export interface RateLimitInfo {
  limit_type: string
  value: number
  time_window_seconds: number
}

/**
 * Time range for metrics queries.
 */
export type TimeRange = 'ten_minutes' | 'hour' | 'day' | 'week' | 'month'

/**
 * Requests that finished in a traffic bucket or range.
 * Rust: crates/lr-monitoring/src/traffic.rs - TrafficCounts struct
 */
export interface TrafficCounts {
  /** Finished LLM requests, failed ones included. */
  llm_requests: number
  llm_errors: number
  /** Finished MCP requests, failed ones included. */
  mcp_requests: number
  mcp_errors: number
  /** Estimated LLM cost in USD. */
  cost_usd: number
}

/**
 * One bucket of the dashboard traffic chart.
 * Rust: crates/lr-monitoring/src/traffic.rs - TrafficBucket struct
 */
export interface TrafficBucket {
  /** Bucket start, Unix seconds. */
  timestamp: number
  /** `null` when the period is not known at this resolution. */
  counts: TrafficCounts | null
}

/**
 * Dashboard traffic chart for one time range.
 * Rust: crates/lr-monitoring/src/traffic.rs - TrafficTimeline struct
 */
export interface TrafficTimeline {
  bucket_secs: number
  /** Oldest first; the last bucket contains the current time. */
  buckets: TrafficBucket[]
  /** Over the whole range, including periods only known as daily totals. */
  totals: TrafficCounts
}

/**
 * Metric type for LLM metrics.
 */
export type MetricType = 'requests' | 'tokens' | 'cost' | 'latency'

/**
 * Metric type for MCP metrics.
 */
export type McpMetricType = 'requests' | 'latency' | 'errors'

// =============================================================================
// Health & Status Types
// Rust: crates/lr-providers/src/health_cache.rs
// =============================================================================

/**
 * Item health status enum.
 * Rust: crates/lr-providers/src/health_cache.rs - ItemHealthStatus enum
 */
export type ItemHealthStatus = 'healthy' | 'degraded' | 'unhealthy' | 'ready' | 'pending' | 'disabled'

/**
 * Aggregate health status for the system.
 * Rust: crates/lr-providers/src/health_cache.rs - AggregateHealthStatus enum
 */
export type AggregateHealthStatus = 'red' | 'green' | 'yellow'

/**
 * Individual item health information.
 * Rust: crates/lr-providers/src/health_cache.rs - ItemHealth struct
 */
export interface ItemHealth {
  name: string
  status: ItemHealthStatus
  latency_ms?: number | null
  error?: string | null
  last_checked: string
}

/**
 * Complete health cache state.
 * Rust: crates/lr-providers/src/health_cache.rs - HealthCacheState struct
 */
export interface HealthCacheState {
  server_running: boolean
  server_host?: string | null
  server_port?: number | null
  /** Why the server failed to start (for example, its port is in use). */
  server_error?: string | null
  providers: Record<string, ItemHealth>
  mcp_servers: Record<string, ItemHealth>
  last_refresh?: string | null
  aggregate_status: AggregateHealthStatus
}

// =============================================================================
// Server Configuration Types
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/**
 * Server configuration information.
 * Rust: crates/lr-core/src/control/commands.rs - ServerConfigInfo struct
 */
export interface ServerConfigInfo {
  host: string
  listen_hosts: string[]
  tls: GatewayTlsConfig
  /** When the certificate in `tls` expires (RFC 3339), if its file can be read. */
  tls_expires_at: string | null
  port: number
  actual_port?: number | null
  /** Why the server failed to start on host:port (for example, the port is in use). */
  start_error: string | null
  enable_cors: boolean
  /** Native API request-body limit in bytes (1 MiB to 256 MiB). */
  max_request_body_bytes: number
  /** Bodies above this many bytes reserve room in the large-body budget (1 MiB to 256 MiB). */
  large_body_threshold_bytes: number
  /** Bytes of large request bodies held in memory at once (16 MiB to 8 GiB, at least the threshold). */
  large_body_budget_bytes: number
  /** How long a large body waits for room in the budget, in milliseconds (0 to 60000). */
  large_body_wait_ms: number
}

/** Rust: crates/lr-config/src/types.rs - GatewayTlsConfig */
export type GatewayTlsConfig =
  | { mode: 'off' }
  | {
      mode: 'pem'
      certificate_path: string
      private_key_path: string
      hostname: string | null
      trust_certificate_path: string | null
      allow_remote_http: boolean
    }

/**
 * Available runtimes detected on the system.
 * Rust: crates/lr-core/src/control/commands.rs - AvailableRuntimes struct
 */
export interface AvailableRuntimes {
  npx: boolean
  uvx: boolean
  docker: boolean
}

/**
 * Network interface information.
 * Rust: crates/lr-core/src/control/commands.rs - NetworkInterface struct
 */
export interface NetworkInterface {
  name: string
  ip: string
  is_loopback: boolean
}

// =============================================================================
// Logging Types
// Rust: crates/lr-monitoring/src/logger.rs, crates/lr-core/src/control/commands.rs
// =============================================================================

/**
 * LLM access log entry.
 * Rust: crates/lr-monitoring/src/logger.rs - AccessLogEntry struct
 */
export interface AccessLogEntry {
  id: string
  timestamp: string
  client_id?: string | null
  provider: string
  model: string
  request_tokens: number
  response_tokens: number
  latency_ms: number
  status: 'success' | 'error'
  cost?: number | null
  error?: string | null
  routellm_win_rate?: number | null
}

/**
 * MCP access log entry.
 * Rust: crates/lr-monitoring/src/mcp_logger.rs - McpAccessLogEntry struct
 */
export interface McpAccessLogEntry {
  id: string
  timestamp: string
  client_id: string
  server_id: string
  method: string
  tool?: string | null
  status: 'success' | 'error'
  latency_ms: number
  transport: string
  firewall_action?: string | null
  error?: string | null
}

/**
 * Logging configuration response.
 * Rust: crates/lr-core/src/control/commands.rs - LoggingConfigResponse struct
 */
export interface LoggingConfigResponse {
  enabled: boolean
  log_dir: string
}

// =============================================================================
// Update Configuration Types
// Rust: crates/lr-config/src/types.rs
// =============================================================================

/**
 * Update mode.
 * Rust: crates/lr-config/src/types.rs - UpdateMode enum
 */
export type UpdateMode = 'manual' | 'automatic'

/**
 * Update configuration.
 * Rust: crates/lr-config/src/types.rs - UpdateConfig struct
 */
export interface UpdateConfig {
  mode: UpdateMode
  check_interval_days: number
  last_check?: string | null
  skipped_version?: string | null
  /** Install updates and restart after 5 hours without client requests. */
  auto_install: boolean
}

// =============================================================================
// Tray & UI Types
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/**
 * Tray graph settings.
 * Rust: crates/lr-core/src/control/commands.rs - TrayGraphSettings struct
 */
export interface TrayGraphSettings {
  enabled: boolean
  refresh_rate_secs: number
}

/**
 * What a tray stats item reports on.
 * Rust: crates/lr-config/src/types.rs - TraySource enum (tag = "kind")
 */
export type TraySource =
  | { kind: 'all' }
  | { kind: 'client'; id: string }
  | { kind: 'provider'; instance: string }
  | { kind: 'model'; id: string }
  /** A usage-limit window, e.g. account `anthropic:subscription`, window `seven_day`. */
  | { kind: 'usage'; account: string; window: string }

/** Rust: crates/lr-config/src/types.rs - TrayStatsItem struct */
export interface TrayStatsItem {
  source: TraySource
  enabled: boolean
  /** Custom panel label (≤ 4 chars, uppercased); null derives from the name, "" hides the panel label */
  label: string | null
  /** Panel color in color mode (`#RRGGBB`); null uses the provider's color (or the stacked graph for All) */
  color: string | null
}

export type TrayLabelMode = 'off' | 'beside' | 'above'
/** Graph: request sparkline, or a gauge for usage windows. Number: the figure as text. */
export type TrayDisplay = 'graph' | 'number'
export type TrayUsageMetric = 'tokens' | 'cost' | 'requests'
export type TrayUsagePeriod = 'hour' | 'day' | 'week' | 'month'
export type TrayLayout = 'auto' | 'extended' | 'compact'
/** Monochrome follows the menu bar's light/dark tint; color uses vendor colors (Anthropic orange, OpenAI blue). */
export type TrayColorMode = 'monochrome' | 'color'
/** Whether usage-limit windows show the share used or the share left */
export type TrayUsageShows = 'used' | 'remaining'

/**
 * Rust: crates/lr-config/src/types.rs - TrayResetIndicator enum. Whether a
 * usage bar marks a window that has a usage reset: a circular arrow inside
 * the bar, with a dot in its middle when armed to be used automatically.
 * Configs saved with the earlier `dot` / `tank` styles load as `arrow`.
 */
export type TrayResetIndicator = 'arrow' | 'off'

/** Rust: crates/lr-config/src/types.rs - TrayStatsConfig struct */
export interface TrayStatsConfig {
  items: TrayStatsItem[]
  labels: TrayLabelMode
  display: TrayDisplay
  metric: TrayUsageMetric
  usage_period: TrayUsagePeriod
  layout: TrayLayout
  color_mode: TrayColorMode
  /** Color-mode color per provider name (`#RRGGBB`); missing names use the built-in color */
  provider_colors: Record<string, string>
  usage_shows: TrayUsageShows
  /** Whether usage bars mark windows with an available (or armed) usage reset. */
  reset_indicator?: TrayResetIndicator
}

/** Rust: crates/lr-core/src/control/commands.rs - TrayPlatformInfo struct */
export interface TrayPlatformInfo {
  os: string
  default_layout: TrayLayout
}

/** Rust: crates/lr-core/src/control/commands.rs - TrayStatsSettings struct */
export interface TrayStatsSettings {
  config: TrayStatsConfig
  platform: TrayPlatformInfo
  /** Providers that can be colored, stacked ones first in stacking order */
  providers: TrayProviderColor[]
}

/** Rust: crates/lr-core/src/control/commands.rs - TrayProviderColor struct */
export interface TrayProviderColor {
  /** Name traffic is recorded under (the `provider_colors` key) */
  name: string
  /** The HTTPS proxy's name for a vendor (Claude Code, Codex) rather than a configured provider */
  proxy: boolean
  /** Built-in color (`#rrggbb`) */
  default_color: string
  /** Whether it is a layer of the stacked All graph */
  stacked: boolean
}

// =============================================================================
// OAuth Types
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/**
 * OAuth flow result.
 * Rust: crates/lr-core/src/control/commands.rs - OAuthFlowResult struct
 */
export interface OAuthFlowResult {
  flow_id: string
  auth_url?: string | null
}

/**
 * MCP OAuth browser flow result.
 * Rust: crates/lr-core/src/control/commands_mcp.rs - OAuthBrowserFlowResult struct
 */
export interface OAuthBrowserFlowResult {
  auth_url: string
  redirect_uri: string
  state: string
}

/**
 * MCP OAuth browser flow status.
 * Rust: crates/lr-core/src/control/commands_mcp.rs - OAuthBrowserFlowStatus struct
 */
export type OAuthBrowserFlowStatus =
  | { type: 'Pending' }
  | { type: 'Success'; expires_in: number }
  | { type: 'Error'; message: string }
  | { type: 'Timeout' }

// =============================================================================
// Marketplace Types
// Rust: crates/lr-marketplace/src/types.rs, crates/lr-config/src/types.rs
// =============================================================================

/**
 * Marketplace skill source configuration.
 * Rust: crates/lr-config/src/types.rs - MarketplaceSkillSource struct
 */
export interface MarketplaceSkillSource {
  repo_url: string
  branch: string
  /** Path within the repository that holds the skills */
  path: string
  label: string
}

/**
 * Marketplace configuration.
 * Rust: crates/lr-config/src/types.rs - MarketplaceConfig struct
 */
export interface MarketplaceConfig {
  mcp_enabled: boolean
  skills_enabled: boolean
  registry_url: string
  skill_sources: MarketplaceSkillSource[]
  search_tool_name: string
  install_tool_name: string
}

/**
 * MCP server package info from marketplace.
 * Rust: crates/lr-marketplace/src/types.rs - McpPackageInfo struct
 */
export interface McpPackageInfo {
  registry: string
  name: string
  version?: string | null
  runtime?: string | null
  /** Program that runs the package, when known */
  command?: string | null
  args: string[]
  env: Record<string, string>
}

/**
 * MCP server remote endpoint.
 * Rust: crates/lr-marketplace/src/types.rs - McpRemoteInfo struct
 */
export interface McpRemoteInfo {
  transport: string
  url: string
  auth?: string | null
  oauth?: { authorization_url: string; token_url: string; scopes: string[] } | null
}

/**
 * MCP server listing from marketplace search.
 * Rust: crates/lr-marketplace/src/types.rs - McpServerListing struct
 */
export interface McpServerListing {
  name: string
  description: string
  source_id: string
  homepage?: string | null
  vendor?: string | null
  packages: McpPackageInfo[]
  remotes: McpRemoteInfo[]
  available_transports: string[]
  install_hint?: string | null
}

/**
 * Skill file info for marketplace listings.
 * Rust: crates/lr-marketplace/src/types.rs - SkillFileInfo struct
 */
export interface SkillFileReference {
  path: string
  url: string
}

/**
 * Skill listing from marketplace search.
 * Rust: crates/lr-marketplace/src/types.rs - SkillListing struct
 */
export interface SkillListing {
  name: string
  description?: string | null
  source_id: string
  author?: string | null
  version?: string | null
  tags: string[]
  source_label: string
  source_repo: string
  source_path: string
  source_branch: string
  skill_md_url: string
  is_multi_file: boolean
  files: SkillFileReference[]
}

/**
 * Start of a skill file, shown before the skill is installed.
 * Rust: crates/lr-marketplace/src/types.rs - SkillFilePreview struct
 */
export interface SkillFilePreview {
  content: string
  /** Whether the file goes on after `content` */
  truncated: boolean
}

/**
 * Marketplace cache status.
 * Rust: crates/lr-marketplace/src/types.rs - CacheStatus struct
 */
export interface CacheStatus {
  mcp_last_refresh: string | null
  skills_last_refresh: string | null
  mcp_cached_queries: number
  skills_cached_sources: number
}

/**
 * MCP server install configuration.
 * Rust: crates/lr-marketplace/src/types.rs - McpInstallConfig struct
 */
export interface McpInstallConfig {
  name: string
  /** "stdio", "http_sse" or "websocket" */
  transport: string
  command?: string | null
  args?: string[]
  url?: string | null
  env?: Record<string, string>
  /** For stdio: working directory. Defaults to the home directory when unset. */
  cwd?: string | null
  /** "none" (the default) or "bearer" */
  auth_type?: string
  bearer_token?: string | null
}

/**
 * Installed server result.
 * Rust: crates/lr-marketplace/src/types.rs - InstalledServer struct
 */
export interface InstalledServer {
  server_id: string
  name: string
}

/**
 * Installed skill result.
 * Rust: crates/lr-marketplace/src/types.rs - InstalledSkill struct
 */
export interface InstalledSkill {
  name: string
  path: string
}

// =============================================================================
// Firewall Approval Types
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/**
 * Firewall approval action.
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - FirewallApprovalAction enum
 */
export type FirewallApprovalAction = 'deny' | 'deny_session' | 'deny_always' | 'block_categories' | 'allow_once' | 'redact_once' | 'replace_secrets' | 'continue_with_redaction' | 'allow_session' | 'allow_1_minute' | 'allow_1_hour' | 'allow_permanent' | 'allow_categories' | 'deny_1_hour'

// =============================================================================
// Active Connections Types
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/**
 * Active connection information.
 * Rust: crates/lr-server/src/state.rs - ActiveConnection struct
 */
export interface ActiveConnection {
  client_id: string
  client_name: string
  connected_at: string
  last_activity: string
  requests_count: number
  transport: string
}

// =============================================================================
// Catalog Types
// Rust: crates/lr-catalog/catalog/catalog.rs
// =============================================================================

/**
 * Model pricing override.
 * Rust: crates/lr-config/src/types.rs - ModelPricingOverride struct
 */
export interface ModelPricingOverride {
  input_per_million: number
  output_per_million: number
}

// =============================================================================
// Inline OAuth Flow Types (for MCP server creation)
// Rust: crates/lr-core/src/control/commands_mcp.rs
// =============================================================================

// =============================================================================
// MCP OAuth Discovery
// Rust: crates/lr-core/src/control/commands_mcp.rs
// =============================================================================

/** Rust: crates/lr-mcp/src/discovery.rs - McpConnectionDiscovery */
export interface McpConnectionDiscovery {
  transport: 'stdio' | 'http_sse'
  server_name: string | null
  server_version: string | null
  protocol_versions: string[]
  capabilities: Record<string, unknown> | null
  auth_method: 'none' | 'oauth_browser' | 'bearer' | 'manual'
  auth_required: boolean
  oauth: {
    issuer: string | null
    authorization_endpoint: string
    token_endpoint: string
    registration_endpoint: string | null
    scopes_supported: string[]
    grant_types_supported: string[]
  } | null
  suggested_headers: string[]
  warnings: string[]
}

/** MCP OAuth endpoint discovery result. Rust: crates/lr-config/src/types.rs */
export interface McpOAuthDiscovery {
  auth_url: string
  token_url: string
  scopes_supported: string[]
  grant_types_supported: string[]
  discovered_at: string
}

// =============================================================================
// Servers & Connection Types (answered by the desktop app itself)
// =============================================================================

/**
 * Where a server runs: inside this app, as a separate process on this machine
 * (paired through its local token file), or anywhere else.
 */
export type ServerKind = 'builtin' | 'local' | 'remote'

/** A server this app can control. Returned by list_servers, add_server and add_local_server */
export interface ServerEntry {
  /** "builtin" or a UUID */
  id: string
  name: string
  kind: ServerKind
  url: string | null
  /** SHA-256 of the pinned certificate, "AB:CD:…" */
  fingerprint: string | null
  active: boolean
  /** Whether it may run and be connected to. Always true, except on Android */
  enabled: boolean
}

/** "failed" means the built-in server did not start, "off" that the user turned the server off. */
export type ConnectionState =
  | 'connected'
  | 'connecting'
  | 'disconnected'
  | 'unauthorized'
  | 'incompatible'
  | 'failed'
  | 'off'

/** Returned by get_connection_status; payload of `connection-status-changed` */
export interface ConnectionStatus {
  server_id: string
  server_name: string
  kind: ServerKind
  state: ConnectionState
  error: string | null
  version: string | null
  os: string | null
  /** The server runs on the machine this UI runs on */
  same_machine: boolean
  /** What this UI may do on the server; null means everything */
  grants: ControlGrant[] | null
}

/**
 * Result of test_server. While the certificate is not trusted, name, version
 * and grants are empty: the token is never sent to an unverified server.
 */
export interface ServerProbe {
  name: string
  version: string
  os: string
  compatible: boolean
  grants: ControlGrant[]
  /** SHA-256 of the certificate the server presented, "AB:CD:…" */
  fingerprint: string | null
  /** CA-trusted, or equal to the fingerprint that was passed in */
  certificate_trusted: boolean
}

/** A server process found on this machine. Returned by detect_local_server */
export interface DetectedServer {
  url: string
  version: string
  pid: number
  /** Id of the server entry when it was already added */
  added_id: string | null
}

/**
 * The service that keeps this computer's gateway running without the app.
 * Returned by get_background_service.
 * Rust: src-tauri/src/backend/service.rs - BackgroundService struct
 */
export interface BackgroundService {
  /** Why it cannot be installed from this app; null when it can */
  unavailable: string | null
  installed: boolean
  running: boolean
  /** Of the running server */
  version: string | null
}

// =============================================================================
// Remote Control Types (answered by the active server)
// =============================================================================

/** What a control token allows. Rust: crates/lr-core/src/dispatch.rs - Grant enum */
export type ControlGrant =
  | 'read'
  | 'monitor'
  | 'configuration'
  | 'providers'
  | 'intercept'
  | 'manage'
  | 'secrets'

export type ControlTlsMode = 'off' | 'self_signed'

/** A token another UI uses to control this server */
export interface ControlTokenInfo {
  id: string
  name: string
  grants: ControlGrant[]
  created_at: string
  last_used_at: string | null
}

/** Returned by get_control_settings and update_control_settings */
export interface ControlSettings {
  enabled: boolean
  /** Headless server: remote control is its only UI and cannot be disabled */
  required: boolean
  /** It has a port of its own, given by the next three, instead of the gateway's */
  separate: boolean
  /** Addresses chosen to listen on */
  hosts: string[]
  port: number
  tls: ControlTlsMode
  /** Where UIs on other machines reach it, or on this one if no other can */
  urls: string[]
  /** Those of `hosts` the machine does not have at the moment */
  waiting: string[]
  error: string | null
  fingerprint: string | null
  tokens: ControlTokenInfo[]
}

/** Returned by create_control_token. The token is shown only once. */
export interface CreatedControlToken {
  id: string
  token: string
}

/** One file or folder on the server. */
export interface DirEntry {
  name: string
  path: string
  is_dir: boolean
  size: number | null
}

/** Rust: crates/lr-core/src/control/commands_sign_in.rs - OAuthCallbackAnswer struct */
export interface OAuthCallbackAnswer {
  status: number
  html: string
}

/** Returned by list_dir */
export interface DirListing {
  path: string
  parent: string | null
  entries: DirEntry[]
}

// =============================================================================
// =============================================================================
//
//                        COMMAND REQUEST PARAMETERS
//
// Parameter types for invoke() calls. Use with `satisfies` for type safety:
//   invoke<ResponseType>('command_name', params satisfies ParamsType)
//
// Naming convention: {CommandName}Params (PascalCase command + "Params")
// Note: Rust uses snake_case params, frontend converts to camelCase
//
// =============================================================================
// =============================================================================

// =============================================================================
// Client Commands
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/** Params for create_client */
export interface CreateClientParams {
  name: string
  /** LLM access mode. Null/omitted = backend default ("gateway"). */
  llmMode?: LlmMode | null
  /** MCP access mode. Null/omitted = backend default ("gateway"). */
  mcpMode?: McpMode | null
  /** Template ID (e.g. "claude-code"). Null = no template. */
  templateId?: string | null
  /**
   * Reverse-proxy binding. Omit for `reverse_proxy` templates and the backend
   * fills in that provider's defaults (original port, relocated port, and the
   * matching provider instance).
   */
  reverseProxy?: ClientReverseProxy | null
}

/** Params for delete_client */
export interface DeleteClientParams {
  clientId: string
}

/** Params for clone_client */
export interface CloneClientParams {
  clientId: string
}

/** Params for update_client_name */
export interface UpdateClientNameParams {
  clientId: string
  name: string
}

/** Params for toggle_client_enabled */
export interface ToggleClientEnabledParams {
  clientId: string
  enabled: boolean
}

/** Params for rotate_client_secret */
export interface RotateClientSecretParams {
  clientId: string
}

/** Params for get_client_value */
export interface GetClientValueParams {
  id: string
}

/** Params for get_client_effective_config */
export interface GetClientEffectiveConfigParams {
  clientId: string
}

/**
 * HTTPS inspection-proxy setup details for a client.
 * Rust: crates/lr-core/src/control/commands_clients.rs - ProxySetupInfo struct
 */
export interface ProxySetupInfo {
  /** Whether the proxy listener is currently running. */
  running: boolean
  /** HTTPS_PROXY URL with embedded Basic auth (null if not running). */
  proxy_url: string | null
  /** Path to the root CA the client must trust. */
  ca_cert_path: string
  /** What to assign to ca_env_var: a bundle of the OS's trusted roots plus LocalRouter's CA for variables that replace the trust store (SSL_CERT_FILE), otherwise ca_cert_path. */
  ca_env_path: string
  /** The env var this tool reads for a custom root CA, or null when it has none and uses the OS trust store. Never splice null into a shell command. */
  ca_env_var: string | null
  /** One-off terminal command to launch the tool through the proxy (template-specific). */
  oneoff_command: string | null
  /** Config-file fragment for permanent setup, in that file's own format (JSON, dotenv, YAML, or generated plugin source). */
  settings_json: string | null
  /** Display path of the file automatic/permanent setup writes (null for templates without automatic setup). */
  settings_file: string | null
  /** Whether LocalRouter can write that file itself for this template. */
  supports_auto: boolean
  /** Whether LocalRouter can remove the configuration it wrote. */
  supports_undo: boolean
  /** The root CA must also be trusted in the OS store (tools with no CA setting). */
  requires_system_ca: boolean
  /** Caveats the user should read before applying this setup. */
  notes: string[]
  /** What to do for the change to take effect. */
  restart_hint: string | null
}

/**
 * Trust state of the proxy root CA in the OS trust store.
 * Rust: crates/lr-core/src/launcher/ca_trust.rs - TrustState enum
 */
export type CaTrustState = 'trusted' | 'not_trusted' | 'unknown'

/**
 * Rust: crates/lr-core/src/launcher/ca_trust.rs - CaTrustStatus struct
 */
export interface CaTrustStatus {
  state: CaTrustState
  /** Whether LocalRouter can add/remove the trust itself on this platform. */
  can_manage: boolean
  ca_cert_path: string
  /** Manual steps, for platforms LocalRouter can't manage automatically. */
  manual_instructions: string | null
}

/**
 * State of one client's reverse-proxy listener.
 * Rust: crates/lr-core/src/launcher/reverse_proxy.rs - ReverseListenerState struct
 */
export interface ReverseListenerState {
  running: boolean
  port: number | null
  upstream: string | null
  /** Why the listener isn't running (usually: the port is still occupied). */
  error: string | null
}

/**
 * Reverse-proxy setup details for a client.
 * Rust: crates/lr-core/src/control/commands_reverse_proxy.rs - ReverseProxySetupInfo struct
 */
export interface ReverseProxySetupInfo {
  /** Display name of the wrapped provider ("Ollama"). */
  provider_label: string
  /** Provider key ("ollama", "lmstudio", …), or null for unknown templates. */
  provider_key: string | null
  /** Provider instance in LocalRouter's config that this client wraps. */
  provider_instance: string | null
  /** Address apps keep using. */
  listen_host: string
  listen_port: number
  /** Where the provider is expected to listen after relocation. */
  upstream_url: string
  listener: ReverseListenerState
  /** Whether something is actually answering at the upstream address. */
  upstream_reachable: boolean
  /** Whether the user chooses the ports (generic template) or they are fixed. */
  ports_editable: boolean
  /** Whether LocalRouter can relocate this provider itself. */
  supports_auto: boolean
  supports_undo: boolean
  /** Exactly what automatic relocation would run. */
  auto_commands: string[]
  /** A command the user can run to start the provider on the new port. */
  oneoff_command: string | null
  /** GUI steps for providers that can't be relocated programmatically. */
  manual_steps: string[]
  notes: string[]
  restart_hint: string | null
}

/** Params for get_client_reverse_proxy_setup */
export interface GetClientReverseProxySetupParams {
  clientId: string
}

/** Params for configure_client_reverse_proxy */
export interface ConfigureClientReverseProxyParams {
  clientId: string
}

/** Params for unconfigure_client_reverse_proxy */
export interface UnconfigureClientReverseProxyParams {
  clientId: string
}

/** Params for start_client_reverse_proxy */
export interface StartClientReverseProxyParams {
  clientId: string
}

/** Params for stop_client_reverse_proxy */
export interface StopClientReverseProxyParams {
  clientId: string
}

/** Params for set_client_reverse_proxy_config */
export interface SetClientReverseProxyConfigParams {
  clientId: string
  listenPort: number
  upstreamUrl: string
  providerInstance?: string | null
}

/** Params for get_client_proxy_setup */
export interface GetClientProxySetupParams {
  clientId: string
}

/** Params for configure_client_proxy */
export interface ConfigureClientProxyParams {
  clientId: string
}

/** Params for unconfigure_client_proxy */
export interface UnconfigureClientProxyParams {
  clientId: string
}

/** Params for set_client_llm_mode */
export interface SetClientLlmModeParams {
  clientId: string
  mode: LlmMode
}

/** Params for set_client_mcp_mode */
export interface SetClientMcpModeParams {
  clientId: string
  mode: McpMode
}

/** Params for set_client_template */
export interface SetClientTemplateParams {
  clientId: string
  templateId: string | null
}

/** Params for get_client_guardrails_config */
export interface GetClientGuardrailsConfigParams {
  clientId: string
}

/** Params for update_client_guardrails_config */
export interface UpdateClientGuardrailsConfigParams {
  clientId: string
  configJson: string
}

/** Params for get_app_capabilities */
export interface GetAppCapabilitiesParams {
  templateId: string
}

/** Params for try_it_out_app. The backend resolves modes and permitted models from this client. */
export interface TryItOutAppParams {
  clientId: string
}

/** Params for toggle_client_sync_config */
export interface ToggleClientSyncConfigParams {
  clientId: string
  enabled: boolean
}

/** Params for sync_client_config */
export interface SyncClientConfigParams {
  clientId: string
}

// =============================================================================
// Strategy Commands
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/** Params for create_strategy */
export interface CreateStrategyParams {
  name: string
  parent?: string | null
}

/** Params for get_strategy */
export interface GetStrategyParams {
  strategyId: string
}

/** Params for recover_client_strategy */
export interface RecoverClientStrategyParams {
  clientId: string
}

/** Params for update_strategy */
export interface UpdateStrategyParams {
  responseCache?: ResponseCacheConfig | null
  strategyId: string
  modelPermissions?: ModelPermissions | null
  name?: string | null
  allowedModels?: AvailableModelsSelection | null
  autoConfig?: AutoModelConfig | null
  rateLimits?: StrategyRateLimitInput[] | null
  freeTierOnly?: boolean | null
  freeTierFallback?: FreeTierFallback | null
}

/** Params for delete_strategy */
export interface DeleteStrategyParams {
  strategyId: string
}

/** Status of one client for a specific Optimize feature.
 * Rust: crates/lr-core/src/control/commands_clients.rs - ClientFeatureStatus struct */
export interface ClientFeatureStatus {
  client_id: string
  client_name: string
  /** Whether the feature is effectively active for this client */
  active: boolean
  /** "override" if per-client setting exists, "global" if inherited */
  source: 'override' | 'global'
  /**
   * Feature-specific effective value (e.g. "ask", "notify", "off" for secret_scanning).
   * decision_routing: "routing", or a RoutingPolicyIssue when the enabled policy cannot route.
   */
  effective_value?: string
}

/** Params for get_feature_clients_status */
export interface GetFeatureClientsStatusParams {
  feature: 'json_repair' | 'prompt_compression' | 'guardrails' | 'secret_scanning' | 'catalog_compression' | 'context_management' | 'memory' | 'decision_routing' | 'strong_weak' | 'coding_agents' | 'push_relay'
}

// =============================================================================
// Permission Commands
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/** Permission level for MCP permissions */
export type McpPermissionLevel = 'global' | 'server' | 'tool' | 'resource' | 'prompt'

/** Permission level for skills permissions */
export type SkillsPermissionLevel = 'global' | 'source' | 'skill' | 'tool'

/** Permission level for model permissions */
export type ModelPermissionLevel = 'global' | 'provider' | 'model'

/** Rust: crates/lr-config/src/client_security.rs */
export interface AdminMcpAccess {
  ask: boolean
  configuration: boolean
  manage: boolean
  providers: boolean
  monitor: boolean
  intercept: boolean
}

/** Params for get_client_admin_mcp_access */
export interface GetClientAdminMcpAccessParams { clientId: string }

/** Params for set_client_admin_mcp_access */
export interface SetClientAdminMcpAccessParams {
  clientId: string
  access: AdminMcpAccess
}

/** Params for set_client_mcp_permission */
export interface SetClientMcpPermissionParams {
  clientId: string
  level: McpPermissionLevel
  key?: string | null
  state: PermissionState
  clear?: boolean
}

/** Params for set_client_skills_permission */
export interface SetClientSkillsPermissionParams {
  clientId: string
  level: SkillsPermissionLevel
  key?: string | null
  state: PermissionState
  clear?: boolean
}

/** Params for set_client_model_permission */
export interface SetClientModelPermissionParams {
  clientId: string
  level: ModelPermissionLevel
  key?: string | null
  state: PermissionState
  clear?: boolean
}

/** Params for set_client_marketplace_permission */
export interface SetClientMarketplacePermissionParams {
  clientId: string
  state: PermissionState
}

/** Params for clear_client_mcp_child_permissions */
export interface ClearClientMcpChildPermissionsParams {
  clientId: string
  /** If provided, only clear children of this server. If null, clear all children. */
  serverId?: string | null
}

/** Params for clear_client_skills_child_permissions */
export interface ClearClientSkillsChildPermissionsParams {
  clientId: string
  /** If provided, only clear children of this skill. */
  skillName?: string | null
  /** If provided (and skillName is not), clear the skills of this source and their tools. If both are null, clear all children. */
  sourcePath?: string | null
}

/** Params for clear_client_model_child_permissions */
export interface ClearClientModelChildPermissionsParams {
  clientId: string
  /** If provided, only clear children of this provider. If null, clear all children. */
  provider?: string | null
}

// =============================================================================
// Provider Commands
// Rust: crates/lr-core/src/control/commands_providers.rs
// =============================================================================

/** Params for create_provider_instance */
export interface CreateProviderInstanceParams {
  instanceName: string
  providerType: string
  config: Record<string, string>
}

/** Params for get_provider_config */
export interface GetProviderConfigParams {
  instanceName: string
}

/** Params for update_provider_instance */
export interface UpdateProviderInstanceParams {
  instanceName: string
  providerType: string
  config: Record<string, string>
}

/** Params for rename_provider_instance */
export interface RenameProviderInstanceParams {
  instanceName: string
  newName: string
}

/** Params for remove_provider_instance */
export interface RemoveProviderInstanceParams {
  instanceName: string
}

/** Params for clone_provider_instance */
export interface CloneProviderInstanceParams {
  instanceName: string
}

/** Params for set_provider_enabled */
export interface SetProviderEnabledParams {
  instanceName: string
  enabled: boolean
}

/** Params for check_single_provider_health */
export interface CheckSingleProviderHealthParams {
  instanceName: string
}

/** Event payload for models-provider-loaded */
export interface ProviderModelsPayload {
  provider: string
  models: Array<{ id: string; provider: string }>
}

/** Event payload for models-refresh-started */
export interface ModelsRefreshStartedPayload {
  providers: string[]
}

// =============================================================================
// MCP Server Commands
// Rust: crates/lr-core/src/control/commands_mcp.rs
// =============================================================================

/** Params for create_mcp_server */
export interface CreateMcpServerParams {
  name: string
  transport: string
  transportConfig: Record<string, unknown>
  authConfig?: Record<string, unknown> | null
}

/** Params for delete_mcp_server */
export interface DeleteMcpServerParams {
  serverId: string
}

/** Params for clone_mcp_server */
export interface CloneMcpServerParams {
  serverId: string
}

/** Params for check_single_mcp_health */
export interface CheckSingleMcpHealthParams {
  serverId: string
}

/** Params for update_mcp_server. OAuth updates accept `oauth` or legacy `o_auth`;
 * an empty client_secret preserves the existing pre-generated OAuth secret.
 * Omitting auth_config preserves authentication; null or { type: "none" } clears it.
 * Returns void. */
export interface UpdateMcpServerParams {
  serverId: string
  updates: Record<string, unknown>
}

/** Params for toggle_mcp_server_enabled */
export interface ToggleMcpServerEnabledParams {
  serverId: string
  enabled: boolean
}

/** Params for get_mcp_server_capabilities */
export interface GetMcpServerCapabilitiesParams {
  serverId: string
}

// =============================================================================
// MCP OAuth Commands
// Rust: crates/lr-core/src/control/commands_mcp.rs
// =============================================================================

/** Params for start_mcp_oauth_browser_flow */
export interface StartMcpOAuthBrowserFlowParams {
  serverId: string
}

/** Params for poll_mcp_oauth_browser_status. A successful sign-in refreshes server health. */
export interface PollMcpOAuthBrowserStatusParams {
  serverId: string
}

/** Params for cancel_mcp_oauth_browser_flow */
export interface CancelMcpOAuthBrowserFlowParams {
  serverId: string
}

/** Params for discover_mcp_oauth_endpoints */
export interface DiscoverMcpOAuthEndpointsParams {
  baseUrl: string
}

/** Params for discover_mcp_connection */
export interface DiscoverMcpConnectionParams {
  target: string
  transportOverride: 'stdio' | 'http_sse' | null
  headers: Record<string, string>
  env: Record<string, string>
  cwd: string | null
}

/** Params for test_mcp_oauth_connection */
export interface TestMcpOAuthConnectionParams {
  serverId: string
}

/** Params for revoke_mcp_oauth_tokens */
export interface RevokeMcpOAuthTokensParams {
  serverId: string
}

/** Params for preview_routing_policy. Rust: commands_decision_routing.rs */
export interface PreviewRoutingPolicyParams {
  routeSnapshot?: RouteSnapshot | null
  clientId?: string | null
  strategyId: string
  policy: RoutingPolicy
  prompt: string
  mode: string | null
  executeClassifier?: boolean | null
  requestJson?: string | null
  gatewayOptions?: import('./gateway').GatewayPreferences | null
  endpoint?: 'chat' | 'systemone' | 'decisions' | null
}

// =============================================================================
// Skills Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for add_skill_source */
export interface AddSkillSourceParams {
  path: string
}

/** Params for remove_skill_source */
export interface RemoveSkillSourceParams {
  path: string
}

/** Params for create_skill */
export interface CreateSkillParams {
  name: string
  description: string | null
  content: string
}

/** Params for is_user_created_skill */
export interface IsUserCreatedSkillParams {
  skillPath: string
}

/** Params for delete_user_skill */
export interface DeleteUserSkillParams {
  skillName: string
  skillPath: string
}

/** Params for set_skill_enabled */
export interface SetSkillEnabledParams {
  skillName: string
  enabled: boolean
}

/** Params for set_skills_enabled */
export interface SetSkillsEnabledParams {
  skillNames: string[]
  enabled: boolean
}

/** Params for get_skill_tools */
export interface GetSkillToolsParams {
  skillName: string
}

/** Params for get_skill_files */
export interface GetSkillFilesParams {
  skillName: string
}

// =============================================================================
// Metrics Commands
// Rust: crates/lr-core/src/control/commands_metrics.rs
// =============================================================================

/** Params for get_global_metrics */
export interface GetGlobalMetricsParams {
  timeRange: TimeRange
  metricType: MetricType
}

/** Params for get_traffic_timeline */
export interface GetTrafficTimelineParams {
  timeRange: TimeRange
}

/** Params for get_api_key_metrics */
export interface GetApiKeyMetricsParams {
  apiKeyId: string
  timeRange: TimeRange
  metricType: MetricType
}

/** Params for get_provider_metrics */
export interface GetProviderMetricsParams {
  provider: string
  timeRange: TimeRange
  metricType: MetricType
}

/** Params for get_model_metrics */
export interface GetModelMetricsParams {
  model: string
  timeRange: TimeRange
  metricType: MetricType
}

/** Params for get_strategy_metrics */
export interface GetStrategyMetricsParams {
  strategyId: string
  timeRange: TimeRange
  metricType: MetricType
}

// =============================================================================
// MCP Metrics Commands
// Rust: crates/lr-core/src/control/commands_mcp_metrics.rs
// =============================================================================

/** Params for get_global_mcp_metrics */
export interface GetGlobalMcpMetricsParams {
  timeRange: TimeRange
  metricType: McpMetricType
}

/** Params for get_client_mcp_metrics */
export interface GetClientMcpMetricsParams {
  clientId: string
  timeRange: TimeRange
  metricType: McpMetricType
}

/** Params for get_mcp_server_metrics */
export interface GetMcpServerMetricsParams {
  serverId: string
  timeRange: TimeRange
  metricType: McpMetricType
}

/** Params for get_mcp_method_breakdown */
export interface GetMcpMethodBreakdownParams {
  scope: string
  timeRange: TimeRange
}

// =============================================================================
// Logging Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for get_llm_logs */
export interface GetLlmLogsParams {
  limit?: number
  offset?: number
  clientName?: string
  provider?: string
  model?: string
}

/** Params for get_mcp_logs */
export interface GetMcpLogsParams {
  limit?: number
  offset?: number
  clientId?: string
  serverId?: string
}

/** Params for update_logging_config */
export interface UpdateLoggingConfigParams {
  enabled: boolean
}

// =============================================================================
// Server Config Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for update_server_config */
export interface UpdateServerConfigParams {
  host?: string | null
  listenHosts?: string[] | null
  tls?: GatewayTlsConfig | null
  port?: number | null
  enableCors?: boolean | null
  /** Native API request-body limit in bytes; applies without a restart. */
  maxRequestBodyBytes?: number | null
  /** Large-body threshold in bytes; applies without a restart. */
  largeBodyThresholdBytes?: number | null
  /** Large-body memory budget in bytes; applies without a restart. */
  largeBodyBudgetBytes?: number | null
  /** Large-body wait in milliseconds; applies without a restart. */
  largeBodyWaitMs?: number | null
}

/** Params for generate_gateway_tls_certificate */
export interface GenerateGatewayTlsCertificateParams {
  listenHosts: string[]
  hostname: string | null
}

// =============================================================================
// Update Config Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for update_update_config */
export interface UpdateUpdateConfigParams {
  mode: UpdateMode
  checkIntervalDays: number
  /** Omit to leave the setting unchanged. */
  autoInstall?: boolean | null
}

/** Params for skip_update_version */
export interface SkipUpdateVersionParams {
  version?: string | null
}

// =============================================================================
// OAuth Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for start_oauth_flow */
export interface StartOAuthFlowParams {
  providerId: string
}

/** Params for poll_oauth_status. A successful sign-in refreshes affected provider instances. */
export interface PollOAuthStatusParams {
  providerId: string
}

/** Params for get_oauth_token */
export interface GetOAuthTokenParams {
  providerId: string
}

/** Rust: crates/lr-core/src/control/commands.rs - OAuthCredentialView struct */
export interface OAuthCredentialView {
  access_token: string
  expires_at?: number | null
  account_id?: string | null
}

// =============================================================================
// OAuth Client Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

// =============================================================================
// Firewall Commands
// Rust: crates/lr-core/src/control/commands_clients.rs
// =============================================================================

/** Params for submit_firewall_approval */
export interface SubmitFirewallApprovalParams {
  requestId: string
  action: FirewallApprovalAction
  editedArguments?: string | null
}

/** Params for get_firewall_approval_details */
export interface GetFirewallApprovalDetailsParams {
  requestId: string
}

/** Params for dismiss_firewall_notification (notifications and Secret Scan dismissal) */
export interface DismissFirewallNotificationParams {
  requestId: string
}

/** Params for decode_secret_scan_jwt */
export interface DecodeSecretScanJwtParams { requestId: string; findingIndex: number }

/** Params for reveal_secret_scan_match (reveal button in the secret-scan popup) */
export interface RevealSecretScanMatchParams {
  requestId: string
  findingIndex: number
}

/** Params for get_firewall_full_arguments */
export interface GetFirewallFullArgumentsParams {
  requestId: string
}

/** Params for debug_trigger_firewall_popup */
export interface DebugTriggerFirewallPopupParams {
  popupType?: "mcp_tool" | "llm_model" | "skill" | "marketplace" | "free_tier_fallback" | "coding_agent" | "guardrail" | "secret_scan" | "secret_scan_notify" | "push_event" | null
  sendMultiple?: boolean | null
}

/** Params for debug_set_tray_overlay */
export interface DebugSetTrayOverlayParams {
  overlay?: "none" | "warning_yellow" | "warning_red" | "update_available" | "firewall_pending" | null
}

// =============================================================================
// Marketplace Commands
// Rust: crates/lr-core/src/control/commands_marketplace.rs
// =============================================================================

/** Params for marketplace_set_mcp_enabled */
export interface MarketplaceSetMcpEnabledParams {
  enabled: boolean
}

/** Params for marketplace_set_skills_enabled */
export interface MarketplaceSetSkillsEnabledParams {
  enabled: boolean
}

/** Params for marketplace_set_registry_url */
export interface MarketplaceSetRegistryUrlParams {
  url: string
}

/** Params for marketplace_add_skill_source */
export interface MarketplaceAddSkillSourceParams {
  source: MarketplaceSkillSource
}

/** Params for marketplace_remove_skill_source */
export interface MarketplaceRemoveSkillSourceParams {
  repoUrl: string
}

/** Params for marketplace_search_mcp_servers */
export interface MarketplaceSearchMcpServersParams {
  query: string
  limit?: number
}

/** Params for marketplace_search_skills */
export interface MarketplaceSearchSkillsParams {
  query?: string | null
  source?: string | null
}

/** Params for marketplace_preview_skill_file */
export interface MarketplacePreviewSkillFileParams {
  /** `skill_md_url` of the listing */
  sourceUrl: string
  skillName: string
  /** "SKILL.md" or the path of a listed file */
  path: string
}

/** Params for marketplace_install_mcp_server_direct */
export interface MarketplaceInstallMcpServerDirectParams {
  config: McpInstallConfig
}

/** Params for marketplace_install_skill_direct */
export interface MarketplaceInstallSkillDirectParams {
  sourceUrl: string
  skillName: string
}

/** Params for marketplace_delete_skill */
export interface MarketplaceDeleteSkillParams {
  skillName: string
  skillPath: string
}

/** Params for marketplace_is_skill_from_marketplace */
export interface MarketplaceIsSkillFromMarketplaceParams {
  skillPath: string
}

// =============================================================================
// Tray Graph Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for update_tray_graph_settings */
export interface UpdateTrayGraphSettingsParams {
  enabled: boolean
  refreshRateSecs: number
}

/** Params for update_tray_stats_config */
export interface UpdateTrayStatsConfigParams {
  config: TrayStatsConfig
}

/** Params for render_tray_stats_preview (returns a base64 PNG string) */
export interface RenderTrayStatsPreviewParams {
  config: TrayStatsConfig
  darkUi: boolean
  /** Advances the dummy series so repeated renders animate */
  tick: number
}

// =============================================================================
// Pricing Override Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

// =============================================================================
// Server & Connection Commands (answered by the desktop app itself)
// =============================================================================

/** Params for test_server */
export interface TestServerParams {
  url: string
  token: string | null
  fingerprint: string | null
  /** When editing: reuse the stored token if `token` is null */
  id: string | null
}

/** Params for add_server */
export interface AddServerParams {
  name: string
  url: string
  token: string
  fingerprint: string | null
}

/** Params for update_server. A null token keeps the stored one. */
export interface UpdateServerParams {
  id: string
  name: string
  url: string
  token: string | null
  fingerprint: string | null
}

/** Params for remove_server */
export interface RemoveServerParams {
  id: string
}

/** Params for switch_server */
export interface SwitchServerParams {
  id: string
}

/** Params for set_server_enabled, which only Android has */
export interface SetServerEnabledParams {
  id: string
  enabled: boolean
}

/** Params for await_oauth_sign_in. Returns false when the user has to paste the address the browser ends at. */
export interface AwaitOAuthSignInParams {
  authUrl: string
}

// =============================================================================
// Remote Control Commands (answered by the active server)
// =============================================================================

/** Params for update_control_settings */
export interface UpdateControlSettingsParams {
  enabled: boolean
  separate: boolean
  hosts: string[]
  port: number
  tls: ControlTlsMode
}

/** Params for create_control_token */
export interface CreateControlTokenParams {
  name: string
  grants: ControlGrant[]
}

/** Params for revoke_control_token */
export interface RevokeControlTokenParams {
  id: string
}

/** Params for oauth_relay_callback: the loopback address a sign-in sent the browser to */
export interface OAuthRelayCallbackParams {
  callbackUrl: string
}

/** Params for list_dir. A null path lists the home folder. */
export interface ListDirParams {
  path: string | null
}

// =============================================================================
// Utility Commands
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for open_link */
export interface OpenLinkParams {
  url: string
}

/** Params for open_path */
export interface OpenPathParams {
  path: string
}

/** Params for reveal_path */
export interface RevealPathParams {
  path: string
}

/** Params for create_test_client_for_strategy */
export interface CreateTestClientForStrategyParams {
  strategyId: string
}

// =============================================================================
// GuardRails Types - LLM-based Safety Models
// Rust: crates/lr-guardrails/src/safety_model.rs, crates/lr-config/src/types.rs
// =============================================================================

/** Global guardrails configuration */
export interface GuardrailsConfig {
  scan_requests: boolean
  safety_models: SafetyModelConfig[]
  category_actions: CategoryActionEntry[]
  default_confidence_threshold: number
  parallel_guardrails: boolean
  moderation_api_enabled: boolean
}

/** Per-client guardrails configuration */
export interface ClientGuardrailsConfig {
  category_actions: CategoryActionEntry[] | null
}

/** Configuration for a safety model */
export interface SafetyModelConfig {
  id: string
  label: string
  model_type: string
  enabled: boolean
  provider_id: string | null
  model_name: string | null
  confidence_threshold: number | null
  enabled_categories: string[] | null
  prompt_template: string | null
  safe_indicator: string | null
  output_regex: string | null
  category_mapping: CategoryMappingEntry[] | null
}

/** Mapping from native model label to normalized safety category */
export interface CategoryMappingEntry {
  native_label: string
  safety_category: string
}

/** Rust: SafetyCategory enum - most variants serialize as snake_case strings,
 * but Custom(String) serializes as { custom: "value" } */
export type SafetyCategory = string | { custom: string }

/** Per-category action configuration (always uses string keys in config) */
export interface CategoryActionEntry {
  category: string
  action: "allow" | "notify" | "ask" | "block"
}

/** A flagged category from a safety model verdict */
export interface FlaggedCategory {
  category: SafetyCategory
  confidence: number | null
  native_label: string
}

/** Verdict from a single safety model check */
export interface SafetyVerdict {
  model_id: string
  model_label?: string
  is_safe: boolean
  flagged_categories: FlaggedCategory[]
  confidence: number | null
  raw_output: string
  check_duration_ms: number
}

/** Action required for a specific category */
export interface CategoryActionRequired {
  category: SafetyCategory
  action: "allow" | "notify" | "ask" | "block"
  model_id: string
  /** Flagging model's type (e.g. "llama_guard"), used to resolve `__model:<type>` overrides */
  model_type: string
  confidence: number | null
}

/** Result from running safety checks across all enabled models */
export interface SafetyCheckResult {
  verdicts: SafetyVerdict[]
  actions_required: CategoryActionRequired[]
  total_duration_ms: number
  scan_direction: "request" | "response"
  errors?: SafetyModelError[]
}

/** Rust: crates/lr-guardrails/src/safety_model.rs - SafetyModelError struct */
export interface SafetyModelError {
  model_id: string
  error: string
}

/** Guardrail approval details sent to popup */
export interface GuardrailApprovalDetails {
  verdicts: SafetyVerdict[]
  actions_required: CategoryActionRequired[]
  total_duration_ms: number
  scan_direction: "request" | "response"
  flagged_text: string
}

/** Safety category info returned by get_all_safety_categories */
export interface SafetyCategoryInfo {
  category: string
  display_name: string
  description: string
  supported_by: string[]
}

/** Params for update_guardrails_config */
export interface UpdateGuardrailsConfigParams {
  configJson: string
}

/** Params for test_safety_check */
export interface TestSafetyCheckParams {
  text: string
  clientId?: string | null
}

/** Params for test_safety_model */
export interface TestSafetyModelParams {
  modelId: string
  text: string
}

/** Params for add_safety_model */
export interface AddSafetyModelParams {
  configJson: string
}

/** Params for remove_safety_model */
export interface RemoveSafetyModelParams {
  modelId: string
}

/** Params for toggle_safety_model */
export interface ToggleSafetyModelParams {
  modelId: string
  enabled: boolean
}

/** Params for pull_provider_model */
export interface PullProviderModelParams {
  providerId: string
  modelName: string
}

// =============================================================================
// Free Tier Commands
// Rust: crates/lr-core/src/control/commands_free_tier.rs
// =============================================================================

/** Params for set_provider_free_tier */
export interface SetProviderFreeTierParams {
  providerInstance: string
  freeTier: FreeTierKind | null
}

/** Params for preview_free_model_rules */
export interface PreviewFreeModelRulesParams {
  instanceName: string
  freeTier: FreeTierKind
}

/** Params for get_provider_model_metadata (returns the raw JSON entry or null) */
export interface GetProviderModelMetadataParams {
  instanceName: string
  modelId: string
}

/** Params for reset_provider_free_tier_usage */
export interface ResetProviderFreeTierUsageParams {
  providerInstance: string
}

/** Params for set_provider_free_tier_usage */
export interface SetProviderFreeTierUsageParams {
  providerInstance: string
  creditUsedUsd: number | null
  creditRemainingUsd: number | null
  dailyRequests: number | null
  monthlyRequests: number | null
  monthlyTokens: number | null
}

/** Progress event from provider model pull */
export interface ProviderModelPullProgress {
  status: string
  total: number | null
  completed: number | null
}

// =============================================================================
// Coding Agents Types
// Rust: crates/lr-core/src/control/commands_coding_agents.rs
// =============================================================================

/**
 * Coding agent type enum.
 * Rust: crates/lr-config/src/types.rs - CodingAgentType enum
 */
export type CodingAgentType =
  | 'claude_code'
  | 'gemini_cli'
  | 'codex'
  | 'amp'
  | 'opencode'
  | 'cursor'
  | 'qwen_code'
  | 'copilot'
  | 'droid'
  | 'aider'
  | 'antigravity'

/**
 * Coding agent permission mode.
 * Rust: crates/lr-config/src/types.rs - CodingPermissionMode enum
 */
export type CodingPermissionMode = 'auto' | 'supervised' | 'plan'

/**
 * Coding agent info returned from list_coding_agents.
 * Rust: crates/lr-core/src/control/commands_coding_agents.rs - CodingAgentInfo struct
 */
export interface CodingAgentInfo {
  agentType: CodingAgentType
  displayName: string
  binaryName: string
  installed: boolean
  binaryPath: string | null
  description: string
  supportsModelSelection: boolean
  supportedPermissionModes: CodingPermissionMode[]
  mcpToolPrefix: string
}

/**
 * Coding session info returned from list_coding_sessions.
 * Rust: crates/lr-core/src/control/commands_coding_agents.rs - CodingSessionInfo struct
 */
export interface CodingSessionInfo {
  sessionId: string
  agentType: CodingAgentType
  clientId: string
  workingDirectory: string
  displayText: string
  status: string
  createdAt: string
}

// =============================================================================
// Coding Agents Command Parameters
// Rust: crates/lr-core/src/control/commands_coding_agents.rs
// =============================================================================

/** Params for get_coding_agent_version */
export interface GetCodingAgentVersionParams {
  agentType: CodingAgentType
}

/**
 * Tool definition returned from get_coding_agent_tool_definitions.
 * Rust: crates/lr-core/src/control/commands_coding_agents.rs - ToolDefinition struct
 */
export interface ToolDefinition {
  name: string
  description: string | null
  input_schema: Record<string, unknown>
}

/** Params for get_coding_agent_tool_definitions */
export interface GetCodingAgentToolDefinitionsParams {
  agentType: CodingAgentType
}

/**
 * Detailed coding session info returned from get_coding_session_detail.
 * Rust: crates/lr-coding-agents/src/types.rs - SessionDetail struct
 */
export interface CodingSessionDetail {
  sessionId: string
  agentType: CodingAgentType
  clientId: string
  workingDirectory: string
  displayText: string
  status: string
  createdAt: string
  recentOutput: string[]
  costUsd: number | null
  turnCount: number | null
  result: string | null
  error: string | null
  exitCode: number | null
}

/** Params for get_coding_session_detail */
export interface GetCodingSessionDetailParams {
  sessionId: string
}

/** Params for end_coding_session */
export interface EndCodingSessionParams {
  sessionId: string
}

/** Params for set_client_coding_agent_permission */
export interface SetClientCodingAgentPermissionParams {
  clientId: string
  permission: PermissionState
}

/** Params for set_client_coding_agent_type */
export interface SetClientCodingAgentTypeParams {
  clientId: string
  agentType: CodingAgentType | null
}

/** Params for set_max_coding_sessions */
export interface SetMaxCodingSessionsParams {
  maxSessions: number
}

/** Rust: crates/lr-config/src/types.rs - RequestDedupeConfig struct */
export interface RequestDedupeConfig {
  /** Stamp X-LocalRouter-Trace on forwarded requests and pass duplicate hops through uncounted */
  enabled: boolean
}

/** Params for set_request_dedupe_enabled */
export interface SetRequestDedupeEnabledParams {
  enabled: boolean
}

// ============================================================================
// Usage limits (subscription & rate-limit tracking)
// ============================================================================

/** Rust: crates/lr-config/src/types.rs - UsagePlanOverride struct */
export interface UsagePlanOverride {
  plan: string | null
  monthly_price_usd: number | null
}

/** Rust: crates/lr-config/src/types.rs - UsageTrackingConfig struct */
export interface UsageTrackingConfig {
  enabled: boolean
  poll_provider_apis: boolean
  /** Provider instances whose usage endpoints are not queried. */
  poll_excluded_providers: string[]
  read_cli_logins: boolean
  /** Poll interval while requests for the account keep coming in. */
  poll_interval_secs: number
  /** Poll interval for accounts without recent traffic. */
  idle_poll_interval_secs: number
  plans: Record<string, UsagePlanOverride>
  hidden_accounts: string[]
  /** `account|window` keys already added to the tray stats automatically. */
  tray_items_added: string[]
  /**
   * Accounts whose usage-limit resets are used automatically at the limit.
   * Changed only through `set_usage_auto_reset`.
   */
  auto_reset_accounts: string[]
  /** Seconds after a reset during which usage-limit errors are answered as retryable. */
  reset_grace_secs: number
  /** Share of the limit (percent) that must be left again before another automatic reset. */
  reset_rearm_remaining_percent: number
}

/** Rust: crates/lr-usage/src/types.rs - AccountKind enum */
export type UsageAccountKind = 'subscription' | 'api'

/** Rust: crates/lr-usage/src/types.rs - DataSource enum */
export type UsageDataSource =
  | 'proxy_headers'
  | 'proxy_usage_response'
  | 'gateway_headers'
  | 'provider_api'
  | 'cli_login'

/** Rust: crates/lr-usage/src/view.rs - PaceStatus enum */
export type UsagePaceStatus = 'ok' | 'warning' | 'over'

/**
 * Rust: crates/lr-usage/src/view.rs - SlotBasis enum. What a window's slots
 * come from: the traffic LocalRouter saw (scaled to the reported usage), or
 * the rises between usage readings.
 */
export type UsageSlotBasis = 'traffic' | 'readings'

/** Rust: crates/lr-usage/src/tracker.rs - PastWindow struct */
export interface UsagePastWindow {
  ended_at: number
  peak_percent: number
}

/** Rust: crates/lr-usage/src/view.rs - UsageWindowView struct */
export interface UsageWindowView {
  id: string
  label: string
  used_percent: number
  /** Unix seconds. */
  resets_at: number | null
  window_secs: number | null
  updated_at: number
  source: UsageDataSource
  /** The window reset with no newer reading yet. */
  stale: boolean
  /** Share of the window elapsed (0–1): where even pace would be now. */
  elapsed_fraction: number | null
  projected_percent: number | null
  /** When the limit is hit at the current pace (unix secs), if before reset. */
  limit_eta: number | null
  pace: UsagePaceStatus
  /** Percentage points added per slot (hour or day). */
  slots: number[]
  current_slot: number
  slot_secs: number | null
  /** What `slots` is derived from; `null` without slots. */
  slots_basis: UsageSlotBasis | null
  api_equivalent_usd: number | null
  plan_share_usd: number | null
  history: UsagePastWindow[]
}

/** Rust: crates/lr-usage/src/view.rs - UsageQuotaView struct */
export interface UsageQuotaView {
  /** `<metric>[_<period>]`, e.g. `requests`, `tokens_minute`, `requests_day`. */
  id: string
  /** e.g. "Requests / day". */
  label: string
  limit: number | null
  /** Back to `limit` once the reset time has passed. */
  remaining: number | null
  used_percent: number | null
  resets_at: number | null
  /** Period the limit applies to (60 = per minute), when the provider says. */
  window_secs: number | null
  updated_at: number
}

/** Rust: crates/lr-usage/src/types.rs - CreditsReading struct */
export interface UsageCredits {
  label: string
  balance_usd: number | null
  limit_usd: number | null
  used_usd: number | null
  unlimited: boolean
  currency: string | null
}

/** Rust: crates/lr-usage/src/view.rs - UsageSpendView struct */
export interface UsageSpendView {
  last_24h_usd: number
  last_7d_usd: number
  last_30d_usd: number
  month_to_date_usd: number
  requests_30d: number
  tokens_30d: number
  /** API-equivalent cost per day for the last 30 days, oldest first. */
  daily_usd: number[]
}

/** Rust: crates/lr-usage/src/types.rs - ResetOffer struct */
export interface UsageResetOffer {
  /** Codex credit id, Claude grant id, or `session_reset`. */
  id: string
  title: string
  /** Uses left. */
  count: number
  /** Unix seconds. */
  expires_at: number | null
  /** Window ids it clears; empty = every window. */
  clears: string[]
  usable_now: boolean
}

/** Rust: crates/lr-usage/src/types.rs - ResetInventory struct */
export interface UsageResetInventory {
  /** Resets usable now. */
  available: number
  /** One by one, when the provider lists them. */
  offers: UsageResetOffer[]
}

/** Rust: crates/lr-usage/src/view.rs - ResetKindView struct */
export interface UsageResetKindView {
  /** As it reads in running text: `Fable reset`, `weekly + 5-hour reset`, `full reset`. */
  name: string
  /** Uses left. */
  count: number
  /** When the first of them expires (unix seconds). */
  expires_at: number | null
  /** One can be used now (else only once at the limit). */
  usable_now: boolean
  /** The reset to use next; `null` when the provider gave a count only. */
  offer_id: string | null
  /** Window ids they clear; empty = every window. */
  clears: string[]
  /** Ids of the account's windows they clear. */
  windows: string[]
  /** Every window they clear is known and unused: using one would clear nothing. */
  nothing_to_clear: boolean
}

/** Rust: crates/lr-usage/src/resets.rs - ResetPhase enum */
export type UsageResetPhase = 'armed' | 'redeeming' | 'grace' | 'spent'

/** Rust: crates/lr-usage/src/resets.rs - ResetTrigger enum */
export type UsageResetTrigger = 'manual' | 'auto'

/** Rust: crates/lr-usage/src/resets.rs - ResetEvent struct */
export interface UsageResetEvent {
  /** Unix seconds. */
  at: number
  trigger: UsageResetTrigger
  ok: boolean
  /** `reset`, or the provider's / LocalRouter's reason. */
  outcome: string
}

/** Rust: crates/lr-usage/src/resets.rs - ResetStateView struct */
export interface UsageResetState {
  phase: UsageResetPhase
  /** Automatic resets at the limit are on. */
  auto: boolean
  /** End of the grace period while in it (unix seconds). */
  grace_until: number | null
  last: UsageResetEvent | null
}

/** Rust: crates/lr-usage/src/view.rs - UsageAccountView struct */
export interface UsageAccountView {
  /**
   * e.g. `anthropic:subscription`. A family's further logins (a second
   * ChatGPT account) are `openai:subscription:<login tag>`.
   */
  id: string
  provider: string
  provider_label: string
  kind: UsageAccountKind
  title: string
  /** Who the login belongs to (e.g. a ChatGPT account's email), when known. */
  login_label: string | null
  plan: string | null
  plan_label: string | null
  monthly_price_usd: number | null
  plan_overridden: boolean
  status: string | null
  sources: UsageDataSource[]
  first_seen: number
  last_seen: number
  hidden: boolean
  windows: UsageWindowView[]
  quotas: UsageQuotaView[]
  credits: UsageCredits | null
  /**
   * Whether the provider reports limits at all (rate-limit headers or a usage
   * endpoint); `false` for API providers that document neither.
   */
  reports_limits: boolean
  spend: UsageSpendView
  value_multiplier: number | null
  /** Usage-limit resets, when the provider said. */
  resets: UsageResetInventory | null
  /** `resets` grouped by the limits they clear, as the UI lists them. */
  reset_kinds: UsageResetKindView[]
  /** Reset state, for accounts whose provider offers resets. */
  reset_state: UsageResetState | null
}

/** Rust: crates/lr-usage/src/view.rs - UsageSnapshot struct */
export interface UsageSnapshot {
  enabled: boolean
  generated_at: number
  accounts: UsageAccountView[]
}

/** Rust: crates/lr-core/src/control/usage_poller.rs - UsagePollStatus struct */
export interface UsagePollStatus {
  id: string
  label: string
  account_id: string
  last_attempt: number | null
  last_success: number | null
  last_error: string | null
  retry_after: number | null
}

/** Params for update_usage_tracking_config */
export interface UpdateUsageTrackingConfigParams {
  config: UsageTrackingConfig
}

/** Params for forget_usage_account */
export interface ForgetUsageAccountParams {
  accountId: string
}

/** Params for redeem_usage_reset (returns UsageResetEvent) */
export interface RedeemUsageResetParams {
  accountId: string
  /** One of the account's offers; `null` uses the best one. */
  offerId: string | null
}

/** Params for set_usage_auto_reset */
export interface SetUsageAutoResetParams {
  accountId: string
  enabled: boolean
}

/** Params for set_start_on_boot */
export interface SetStartOnBootParams {
  enabled: boolean
}

/**
 * Rust: crates/lr-utils/src/install_source.rs - InstallSource enum
 *
 * How this copy of LocalRouter was installed. "direct" and "appimage" are the
 * only sources the in-app updater is allowed to replace.
 */
export type InstallSource =
  | "direct"
  | "appimage"
  | "homebrew"
  | "scoop"
  | "winget"
  | "aur"
  | "debian"
  | "rpm"
  | "system_package"
  | "flatpak"
  | "snap"
  | "docker"
  | "nix"

/** Rust: src-tauri/src/ui/commands.rs - InstallSourceInfo struct */
export interface InstallSourceInfo {
  source: InstallSource
  /** Human-readable name of how it was installed, e.g. "Homebrew". */
  label: string
  /** False when the updater must not replace this install. */
  self_updatable: boolean
  /** Whether the app looks for new versions, if only to tell the user. */
  checks_for_updates: boolean
  /** Whether an update installs without a question of the system. */
  installs_unattended: boolean
  /** Where to get a new version if no package manager has it. */
  download_url: string | null
  /** Command the user should run to upgrade, when one is known. */
  upgrade_command: string | null
}

/** Params for set_coding_agent_tool_prefix */
export interface SetCodingAgentToolPrefixParams {
  prefix: string
}

/** Params for update_marketplace_tool_names */
export interface UpdateMarketplaceToolNamesParams {
  searchToolName?: string | null
  installToolName?: string | null
}

/** Params for update_skills_tool_names */
export interface UpdateSkillsToolNamesParams {
  toolName?: string | null
}

/** Params for set_periodic_health_enabled */
export interface SetPeriodicHealthEnabledParams {
  enabled: boolean
}

// =============================================================================
// Sidebar Command Parameters
// Rust: crates/lr-core/src/control/commands.rs
// =============================================================================

/** Params for set_sidebar_expanded */
export interface SetSidebarExpandedParams {
  expanded: boolean
}

// =============================================================================
// Prompt Compression Types
// Rust: crates/lr-config/src/types.rs, crates/lr-compression/src/types.rs
// =============================================================================

/** Global prompt compression configuration */
export interface PromptCompressionConfig {
  enabled: boolean
  model_size: string
  default_rate: number
  compress_system_prompt: boolean
  min_messages: number
  preserve_recent: number
  min_message_words: number
  preserve_quoted_text: boolean
  compression_notice: boolean
}

/** Per-client prompt compression configuration */
export interface ClientPromptCompressionConfig {
  enabled: boolean | null
}

/** Compression model status */
export interface CompressionStatus {
  model_downloaded: boolean
  model_loaded: boolean
  model_size_bytes: number | null
  model_repo: string
}

/** Embedding model status (semantic vector search) */
export interface EmbeddingStatus {
  downloaded: boolean
  loaded: boolean
  model_name: string
  model_size_mb: number | null
}

/** Compression test result (from compress_prompt tool) */
export interface CompressionTestResult {
  compressed_text: string
  original_tokens: number
  compressed_tokens: number
  ratio: number
  kept_indices: number[]
  protected_indices: number[]
}

/** Params for test_compression */
export interface TestCompressionParams {
  text: string
  rate: number
  preserveQuoted: boolean
  compressionNotice: boolean
}

/** Params for update_compression_config */
export interface UpdateCompressionConfigParams {
  configJson: string
}

/** Params for get_client_compression_config */
export interface GetClientCompressionConfigParams {
  clientId: string
}

/** Params for update_client_compression_config */
export interface UpdateClientCompressionConfigParams {
  clientId: string
  configJson: string
}

// ============================================================================
// JSON Repair
// ============================================================================

/** Rust: crates/lr-core/src/control/commands.rs - JsonRepairConfig (via lr_config) */
export interface JsonRepairConfig {
  enabled: boolean
  syntax_repair: boolean
  schema_coercion: boolean
  strip_extra_fields: boolean
  add_defaults: boolean
  normalize_enums: boolean
}

/** Per-client JSON repair configuration */
export interface ClientJsonRepairConfig {
  enabled: boolean | null
  syntax_repair: boolean | null
  schema_coercion: boolean | null
}

/** Params for get_client_json_repair_config */
export interface GetClientJsonRepairConfigParams {
  clientId: string
}

/** Params for update_client_json_repair_config */
export interface UpdateClientJsonRepairConfigParams {
  clientId: string
  configJson: string
}

/** JSON repair test result */
export interface JsonRepairTestResult {
  original: string
  repaired: string
  was_modified: boolean
  repairs: JsonRepairAction[]
}

/** A single repair action that was performed */
export type JsonRepairAction =
  | 'stripped_markdown_fences'
  | 'stripped_prose'
  | 'syntax_repaired'
  | { type_coerced: { path: string; from: string; to: string } }
  | { extra_field_removed: { path: string } }
  | { default_added: { path: string } }
  | { enum_normalized: { path: string; from: string; to: string } }

/** Params for update_json_repair_config */
export interface UpdateJsonRepairConfigParams {
  configJson: string
}

/** Params for test_json_repair */
export interface TestJsonRepairParams {
  content: string
  schema: string | null
}

// =============================================================================
// Local Provider Discovery Types
// Rust: crates/lr-providers/src/factory.rs, crates/lr-core/src/control/commands.rs
// =============================================================================

/** Rust: crates/lr-providers/src/factory.rs - DiscoveredProvider struct */
export interface DiscoveredProvider {
  provider_type: string
  instance_name: string
  base_url: string
}

/** Rust: crates/lr-core/src/control/commands.rs - DiscoverProviderResult struct */
export interface DiscoverProviderResult {
  discovered: DiscoveredProvider[]
  added: string[]
  skipped: string[]
}

// =============================================================================
// Secret Scanning Types
// Rust: crates/lr-config/src/types.rs, crates/lr-mcp/src/gateway/firewall.rs
// =============================================================================

/** Secret scan action: what to do when a secret is detected */
export type SecretScanAction = 'off' | 'notify' | 'redact' | 'ask'

/** Rust: crates/lr-config/src/types.rs - SecretScanningConfig */
export interface SecretScanningConfig {
  action: SecretScanAction
  entropy_threshold: number
  scan_system_messages: boolean
  allowlist: string[]
  /** HTTPS proxy: hold request bodies above 16 MiB until fully scanned (Redact/Ask). */
  strict_streaming?: boolean
}

/** Per-client secret scanning configuration */
export interface ClientSecretScanningConfig {
  action: SecretScanAction | null
}

/**
 * A secret permanently ignored for one client.
 * Rust: crates/lr-config/src/types.rs - DismissedSecret struct
 *
 * Only a salted digest is stored — the secret itself is never persisted, so
 * there is no field here that can give it back.
 */
export interface DismissedSecret {
  /** True: redact this value; false/absent: ignore it (legacy entries). */
  redact?: boolean
  id: string
  hash: string
  iterations: number
  rule_id: string
  rule_description: string
  /** Masked preview (e.g. `AKIA**********MPLE`), to tell entries apart */
  hint: string
  /** RFC3339 timestamp */
  dismissed_at: string
}

/** Rust: lr-mcp gateway/firewall.rs - SecretFindingContext */
export interface SecretFindingContext {
  source: string
  line: number
  before: string
  after: string
}

/** UTF-16 offsets into SecretScanApprovalDetails.request_json. */
export interface SecretFindingRequestMatch {
  start: number
  end: number
}

/** Summary of a single secret finding (for approval popup) */
export interface SecretFindingSummary {
  rule_id: string
  rule_description: string
  category: string
  matched_text: string
  entropy: number
  context: SecretFindingContext | null
  request_match: SecretFindingRequestMatch | null
}

/**
 * The resource or prompt an approval is about, where it is not a tool.
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - McpItem enum
 */
export type McpItem =
  | { kind: "resource"; uri: string }
  | { kind: "prompt"; name: string }

/**
 * Read-only beginning of a request too large to edit in an approval popup
 * (model approvals of request bodies the HTTPS proxy streams).
 * Rust: crates/lr-mcp/src/gateway/firewall.rs - RequestPreview struct
 */
export interface RequestPreview {
  /** First bytes of the request as text, detected secrets masked */
  text: string
  /** Bytes of the request received when the preview was taken */
  total_bytes: number
  /** `text` shows only part of the request */
  truncated: boolean
}

/** Secret scan approval details (sent to popup) */
export interface SecretScanApprovalDetails {
  findings: SecretFindingSummary[]
  scan_duration_ms: number
  request_json: string | null
  llm_source: string | null
}

/** Rust: crates/lr-secret-scanner/src/preview.rs - SecretScanPreview */
export interface SecretScanResult {
  redacted_request: string
  model_response: string
  restored_response: string
  round_trip_matches: boolean
  restored_references: number
  warnings: string[]
  findings: SecretFinding[]
  scan_duration_ms: number
  rules_evaluated: number
}

/** A single secret finding */
export interface SecretFinding {
  rule_id: string
  rule_description: string
  category: string
  regex_pattern: string
  keywords: string[]
  rule_entropy_threshold: number | null
  message_index: number
  matched_text: string
  entropy: number
}

/** Metadata about a compiled secret scanning rule */
export interface SecretRuleMetadata {
  id: string
  description: string
  regex: string
  category: string
  entropy_threshold: number | null
  keywords: string[]
  source: string
  source_version: string | null
}

/** Params for get_secret_scanning_config - no params needed */

/** Params for update_secret_scanning_config */
export interface UpdateSecretScanningConfigParams {
  configJson: string
}

/** Params for get_client_secret_scanning_config */
export interface GetClientSecretScanningConfigParams {
  clientId: string
}

/** Params for update_client_secret_scanning_config */
export interface UpdateClientSecretScanningConfigParams {
  clientId: string
  configJson: string
}

/** Params for ignore_secret_permanently (from the secret-scan popup) */
export interface IgnoreSecretPermanentlyParams {
  requestId: string
  findingIndex: number
}

/** Params for redact_secret_permanently (only stores a salted hash). */
export interface RedactSecretPermanentlyParams {
  requestId: string
  findingIndex: number
}

/** Params for list_client_dismissed_secrets */
export interface ListClientDismissedSecretsParams {
  clientId: string
}

/** Params for remove_client_dismissed_secret (entryId omitted = clear all) */
export interface RemoveClientDismissedSecretParams {
  clientId: string
  entryId?: string | null
}

/** Params for test_secret_scan */
export interface TestSecretScanParams {
  input: string
  entropyThreshold?: number | null
  responseTemplate?: string | null
  responseEncoding?: 'plain' | 'json' | 'nested_json' | 'html' | null
}

// =============================================================================
// Feature Support Matrix Types
// Rust: crates/lr-providers/src/lib.rs
// =============================================================================

/**
 * Level of support for a feature or endpoint. `not_implemented` is reserved:
 * the backend reports no endpoint or feature with it today.
 */
export type SupportLevel = 'supported' | 'partial' | 'translated' | 'not_supported' | 'not_implemented'

/** Support information for a single API endpoint */
export interface EndpointSupport {
  name: string
  endpoint: string
  support: SupportLevel
  notes: string | null
}

/** Support information for a single feature */
export interface FeatureSupport {
  name: string
  support: SupportLevel
  notes: string | null
}

/** Complete feature support information for a provider */
export interface ProviderFeatureSupport {
  provider_type: string
  provider_instance: string
  endpoints: EndpointSupport[]
  model_features: FeatureSupport[]
  optimization_features: FeatureSupport[]
}

/** A cell in the feature-endpoint matrix */
export interface MatrixCell {
  support: SupportLevel
  notes: string | null
}

/** A row in the feature × endpoint matrix */
export interface FeatureEndpointRow {
  feature_name: string
  cells: MatrixCell[]
}

/** A row in the feature/endpoint × client mode matrix */
export interface FeatureModeRow {
  name: string
  cells: MatrixCell[]
}

/** Static matrix of optimization features × endpoints × client modes */
export interface FeatureEndpointMatrix {
  endpoints: string[]
  client_modes: string[]
  feature_rows: FeatureEndpointRow[]
  mode_rows: FeatureModeRow[]
}

/** Params for list_provider_models_detailed */
export interface ListProviderModelsDetailedParams {
  instanceName: string
}

/** Params for list_provider_models_managed */
export interface ListProviderModelsManagedParams {
  instanceName: string
  /** Re-fetch the provider's model list first */
  refresh?: boolean | null
}

/** Params for get_provider_model_settings */
export interface GetProviderModelSettingsParams {
  instanceName: string
}

/** Params for set_provider_model_settings */
export interface SetProviderModelSettingsParams {
  instanceName: string
  settings: ProviderModelSettings
}

/** Params for get_provider_feature_support */
export interface GetProviderFeatureSupportParams {
  instanceName: string
}

/** Params for get_all_provider_feature_support - no params needed */

/** Params for get_feature_endpoint_matrix - no params needed */

/**
 * Per-path LocalRouter endpoint support for a provider instance.
 * Rust: crates/lr-core/src/control/commands_providers.rs - ApiPathSupport struct
 */
export interface ApiPathSupport {
  realtime: SupportLevel
  videos: SupportLevel
  /** The provider's video API can cancel a render in progress */
  native_video_cancel: boolean
  /** The provider's video API can delete a finished video's assets */
  native_video_delete: boolean
  rerank: SupportLevel
  ocr: SupportLevel
  search: SupportLevel
  messages: SupportLevel
  messages_count_tokens: SupportLevel
  batches: SupportLevel
  native_batch_cancel: boolean
  native_batch_cleanup: boolean
  chat_completions: SupportLevel
  completions: SupportLevel
  responses: SupportLevel
}

/** Params for engine_status */
export interface EngineStatusParams {
  recipeId: string
  binaryPath?: string | null
  refresh?: boolean
}

/** Params for engine_install */
export interface EngineInstallParams {
  recipeId: string
  optionId: string
}

/** Params for engine_install_cancel */
export interface EngineInstallCancelParams {
  runId: string
}

/** Params for engine_logs and engine_stop */
export interface EngineKeyParams {
  key: string
}

/** Params for local_models_search */
export interface LocalModelsSearchParams {
  query?: string | null
  /** Hub tags, e.g. ["gguf"] */
  filters?: string[] | null
  sort?: 'downloads' | 'likes' | 'trendingScore' | 'lastModified' | null
  cursor?: string | null
  limit?: number | null
}

/** Params for local_models_repo */
export interface LocalModelsRepoParams {
  repo: string
  revision?: string | null
}

/** Params for local_models_inspect_remote */
export interface LocalModelsInspectRemoteParams {
  repo: string
  revision?: string | null
  /** First part of the variant */
  path: string
  /** Total size of the variant */
  sizeBytes: number
  contextLength?: number | null
  kvCache?: KvCacheType | null
}

/** Params for local_models_download_start */
export interface LocalModelsDownloadStartParams {
  repo: string
  revision?: string | null
  files: string[]
}

/** Params for local_models_download_pause, _resume and _cancel */
export interface LocalModelsDownloadIdParams {
  id: string
}

/** Params for local_models_import */
export interface LocalModelsImportParams {
  path: string
}

/** Params for local_models_rename */
export interface LocalModelsRenameParams {
  id: string
  displayName: string
}

/** Params for local_models_remove */
export interface LocalModelsRemoveParams {
  id: string
  deleteFiles: boolean
}

/** Params for local_models_load and local_models_unload */
export interface LocalModelsLoadParams {
  instanceName: string
  model: string
}

/** Params for local_models_states */
export interface LocalModelsStatesParams {
  instanceName: string
}

/** Params for local_models_engine_catalog */
export interface LocalModelsEngineCatalogParams {
  instanceName: string
}

/** Params for local_models_engine_download and local_models_engine_download_cancel */
export interface LocalModelsEngineDownloadParams {
  instanceName: string
  model: string
}

/** Params for local_models_hf_set_token */
export interface LocalModelsHfSetTokenParams {
  token: string
}

/** Params for local_models_hf_sign_in_poll and local_models_hf_sign_in_cancel */
export interface LocalModelsHfSignInFlowParams {
  flowId: string
}

/** Params for get_api_path_support */
export interface GetApiPathSupportParams {
  instanceName: string
}

// ============================================================================
// Memory Configuration Types
// ============================================================================

/** Rust: crates/lr-config/src/types.rs - MemoryConfig struct */
export interface MemoryConfig {
  /** Whether LLM-based compaction is enabled (default: false) */
  compaction_enabled: boolean
  /** Compaction LLM model routed through LocalRouter (e.g., "anthropic/claude-haiku-4-5-20251001") */
  compaction_model: string | null
  /** Allow the compaction model to use thinking/reasoning (default: false) */
  compaction_thinking: boolean
  search_top_k: number
  session_inactivity_minutes: number
  max_session_minutes: number
  /** Tool name for search (default: "MemorySearch"). Read tool is derived as "MemoryRead". */
  recall_tool_name: string
}

/** Params for update_memory_config */
export interface UpdateMemoryConfigParams {
  configJson: string
}

/** Rust: crates/lr-core/src/control/commands.rs - MemoryClientInfo */
export interface MemoryClientInfo {
  client_id: string
  client_name: string
  source_count: number
  total_lines: number
}

/** Rust: crates/lr-core/src/control/commands.rs - CompactionStatsResult */
export interface CompactionStatsResult {
  active_sessions: number
  pending_compaction: number
  archived_sessions: number
  summarized_sessions: number
  indexed_sources: number
  total_lines: number
}

/** Params for get_memory_compaction_stats */
export interface GetMemoryCompactionStatsParams {
  clientId: string
}

/** Params for force_compact_memory */
export interface ForceCompactMemoryParams {
  clientId: string
}

/** Params for recompact_memory */
export interface RecompactMemoryParams {
  clientId: string
}

/** Params for reindex_client_memory */
export interface ReindexClientMemoryParams {
  clientId: string
}

/** Params for read_memory_archive_file */
export interface ReadMemoryArchiveFileParams {
  clientId: string
  filename: string
}

/** Event payload for memory-compact-progress */
export interface MemoryCompactProgress {
  client_id: string
  current: number
  total: number
}

/** Event payload for memory-compact-complete */
export interface MemoryCompactComplete {
  client_id: string
  archived_count: number
  summarized_count: number
}

/** Event payload for memory-recompact-progress */
export interface MemoryRecompactProgress {
  client_id: string
  current: number
  total: number
}

/** Event payload for memory-recompact-complete */
export interface MemoryRecompactComplete {
  client_id: string
  recompacted_count: number
}

/** Event payload for memory-reindex-progress */
export interface MemoryReindexProgress {
  client_id: string
  current: number
  total: number
}

/** Event payload for memory-reindex-complete */
export interface MemoryReindexComplete {
  client_id: string
  indexed_count: number
}

// =============================================================================
// Monitor Types
// Rust: crates/lr-monitor/src/types.rs
// =============================================================================

export type MonitorEventType =
  | 'llm_call'
  | 'mcp_tool_call' | 'mcp_resource_read' | 'mcp_prompt_get'
  | 'mcp_elicitation' | 'mcp_sampling' | 'mcp_push_event'
  | 'guardrail_scan' | 'guardrail_response_scan' | 'secret_scan'
  | 'route_llm_classify'
  | 'routing_decision' | 'auth_error' | 'access_denied'
  | 'rate_limit_event' | 'validation_error' | 'mcp_server_event'
  | 'oauth_event' | 'internal_error' | 'moderation_event'
  | 'connection_error' | 'prompt_compression' | 'json_repair' | 'memory_compaction'
  | 'firewall_decision' | 'sse_connection'
  | 'proxy_passthrough'

export type EventStatus = 'pending' | 'complete' | 'error'

/**
 * Wire protocol of an `llm_call` event (`data.protocol`).
 * Rust: crates/lr-monitor/src/types.rs - LlmProtocol
 */
export type LlmProtocol = 'openai' | 'anthropic' | 'system_one'

/**
 * Wire API of one side of an `llm_call`: the client's (`data.client_api`) or
 * the one LocalRouter spoke upstream (`data.upstream_api`). They differ when
 * the request was translated. `llm_call` data also carries
 * `requested_model` (the model the client asked for) and
 * `cached_input_tokens` (prompt tokens served from the provider's cache).
 * Rust: crates/lr-types/src/llm_api.rs - LlmApi
 */
export type LlmApi =
  | 'chat_completions'
  | 'completions'
  | 'responses'
  | 'anthropic_messages'
  | 'gemini_generate_content'
  | 'cohere_chat'
  | 'ollama_chat'
  | 'system_one'
  | 'decisions'
  | 'embeddings'
  | 'search' | 'ocr' | 'rerank' | 'video' | 'realtime'
  | 'moderations'
  | 'images'
  | 'audio'

/** Rust: crates/lr-monitor/src/types.rs - MonitorConversation */
export interface MonitorConversation {
  id: string
  /** First captured user-message excerpt, not a provider conversation title. */
  title: string
  source: 'explicit' | 'message_history' | 'response_chain'
}

/** Rust: crates/lr-monitor/src/types.rs - MonitorEventSummary */
export interface MonitorEventSummary {
  secret_action?: "redact" | "restore" | "protect_warning" | "restore_warning" | "storage_warning" | "storage_recovered" | null
  conversation?: MonitorConversation | null
  payload_redacted?: boolean
  /** Large payloads were shortened to keep the event within the monitor memory budget. */
  payload_trimmed?: boolean
  id: string
  sequence: number
  timestamp: string
  event_type: MonitorEventType
  session_id: string | null
  client_id: string | null
  client_name: string | null
  status: EventStatus
  duration_ms: number | null
  summary: string
  /** Bounded, single-line input and output content for the Monitor list. */
  question: string
  answer: string
  /** For LLM calls: 'api' (native), 'proxy' (inspection proxy), or 'reverse_proxy' (wrapped local provider). */
  source?: 'api' | 'proxy' | 'reverse_proxy' | null
  /** For LLM calls: hop number (≥ 2) when an earlier LocalRouter hop already handled this request (passthrough, not counted). */
  duplicate_hop?: number | null
  /** For LLM calls: cross-hop trace id shared by every LocalRouter hop of one request. */
  trace_id?: string | null
  /** For LLM calls: the API the client called. */
  client_api?: LlmApi | null
  /** For LLM calls: the API LocalRouter used upstream, once known. */
  upstream_api?: LlmApi | null
}

/** Rust: crates/lr-monitor/src/types.rs - MonitorEvent */
export interface MonitorEvent {
  conversation?: MonitorConversation | null
  payload_redacted?: boolean
  /** Large payloads were shortened to keep the event within the monitor memory budget. */
  payload_trimmed?: boolean
  id: string
  sequence: number
  timestamp: string
  event_type: MonitorEventType
  session_id: string | null
  client_id: string | null
  client_name: string | null
  data: Record<string, unknown>
  status: EventStatus
  duration_ms: number | null
}

/** Rust: crates/lr-monitor/src/types.rs - RoutingAttempt */
export interface RoutingAttempt {
  cost_usd?: number | null
  cost_source?: string | null
  exclusions?: string[]
  unknown_checks?: string[]
  provider: string
  model: string
  outcome: string
  error?: string | null
  duration_ms?: number | null
}

/** Rust: crates/lr-monitor/src/types.rs - AutoRoutingInfo */
export interface AutoRoutingInfo {
  session?: Record<string, unknown> | null
  scope?: string | null
  attempt_costs?: { reported_usd: number | null; estimated_usd: number | null; unknown_calls: number } | null
  inference_dispatches?: number | null
  failed_call_costs?: string | null
  explanation?: RoutingExplanation | null
  classifier_latency_ms?: number | null
  classifier_cost_usd?: number | null
  classifier_cost_estimated?: boolean | null
  decision_routing?: RoutingDecision | null
  routellm_tier?: string | null
  routellm_win_rate?: number | null
  candidate_models: string[]
  attempts: RoutingAttempt[]
  total_attempts: number
  successful_attempt?: number | null
}

/** Rust: crates/lr-monitor/src/types.rs - MonitorEventListResponse */
export interface MonitorEventListResponse {
  events: MonitorEventSummary[]
  total: number
}

/** Rust: crates/lr-monitor/src/types.rs - MonitorStats */
export interface MonitorStats {
  total_events: number
  max_capacity: number
  /** Approximate heap bytes currently held by the stored events */
  total_bytes: number
  /** Memory budget; oldest events are evicted once total_bytes exceeds it */
  max_bytes: number
  events_by_type: Record<string, number>
}

/** Rust: crates/lr-monitor/src/types.rs - MonitorEventFilter */
export interface MonitorEventFilter {
  event_types: MonitorEventType[] | null
  session_id: string | null
  client_id: string | null
  status: EventStatus | null
  search: string | null
}

// Monitor Command Parameters

/** Params for get_monitor_events */
export interface GetMonitorEventsParams {
  offset: number
  limit: number
  filter: MonitorEventFilter | null
}

/** Params for get_monitor_event_detail */
export interface GetMonitorEventDetailParams {
  eventId: string
}

/** Params for set_monitor_max_capacity */
export interface SetMonitorMaxCapacityParams {
  capacity: number
}

/** Category of requests to intercept from the monitor page */
/** Rust: crates/lr-mcp/src/gateway/firewall.rs - InterceptCategory enum */
export type InterceptCategory =
  | 'llm'
  | 'mcp'
  | 'skill'
  | 'marketplace'
  | 'coding_agent'
  | 'guardrails'
  | 'secret_scan'
  | 'sampling'
  | 'elicitation'
  | 'push_event'

/** Active intercept rule for the monitor page (transient, not persisted) */
/** Rust: crates/lr-mcp/src/gateway/firewall.rs - InterceptRule struct */
export interface InterceptRule {
  categories: InterceptCategory[]
  client_ids: string[]
}

/** Params for set_monitor_intercept_rule */
export interface SetMonitorInterceptRuleParams {
  rule: InterceptRule | null
  /** Without a rule: clear only the rule with this id. */
  ruleId?: string | null
}

/** Rust: crates/lr-mcp/src/gateway/firewall.rs - MonitorIntercept struct */
export interface MonitorIntercept {
  id: string
  rule: InterceptRule
  /** Set for the temporary rule of an MCP client. */
  expires_in_ms: number | null
}

/** Rust: crates/lr-replay/src/types.rs. Nested replay payloads use Rust's snake_case wire fields. */
export type ReplayEndpoint = 'chat_completions' | 'completions' | 'responses' | 'decisions' | 'system_one'
export interface ReplayInput { endpoint: ReplayEndpoint; body: Record<string, unknown>; source_event_id: string | null }
export type ReplayCheck = { kind: 'contains'; text: string; case_sensitive: boolean } | { kind: 'regex'; pattern: string } | { kind: 'json_valid' } | { kind: 'json_pointer'; pointer: string; expected: unknown } | { kind: 'expected_route'; route: string }
export interface ReplayCase { id: string; name: string; input: ReplayInput; checks: ReplayCheck[] }
export interface ReplayDataset { id: string; revision: number; name: string; cases: ReplayCase[]; saved_at: string | null }
export type ReplayTarget = { kind: 'model'; model: string } | { kind: 'policy'; name: string; policy: RoutingPolicy }
export interface ReplayRunRequest { client_id: string; dataset_id: string | null; cases: ReplayCase[]; targets: ReplayTarget[]; max_output_tokens: number }
export type ReplayStatus = 'running' | 'completed' | 'cancelled' | 'interrupted'
export type ReplayResultStatus = 'pending' | 'running' | 'success' | 'error' | 'cancelled'
export interface ReplayCost { reported_usd: number | null; estimated_usd: number | null; unknown_calls: number; classifier_reported_usd: number | null; classifier_estimated_usd: number | null; classifier_cost_unknown: boolean }
export interface ReplayCheckResult { kind: string; passed: boolean; detail: string | null }
export interface ReplayJudgeGrade { score: number; reasoning: string; rubric_fingerprint: string }
export interface ReplayResultSummary { index: number; case_id: string; case_name: string; target: string; status: ReplayResultStatus; http_request_sent: boolean; http_status: number | null; latency_ms: number | null; input_tokens: number | null; output_tokens: number | null; cost: ReplayCost; checks: ReplayCheckResult[]; error: string | null; judge: ReplayJudgeGrade | null }
export interface ReplayResult extends Omit<ReplayResultSummary, 'index'> { request: unknown | null; response: unknown | null; policy_snapshot: unknown | null; config_fingerprint: string | null; policy_fingerprint: string | null }
export interface ReplayRunSummary { id: string; name: string; client_id: string; status: ReplayStatus; started_at: string; finished_at: string | null; stop_reason: string | null; revision: number; judge_of: string | null; judge_model: string | null; results: ReplayResultSummary[] }
export interface ReplayRun extends Omit<ReplayRunSummary, 'results'> { dataset_id: string | null; cases: ReplayCase[]; targets: ReplayTarget[]; results: ReplayResult[]; judge_rubric: string | null }
export type ReplayArtifactKind = 'dataset' | 'run'
export interface ReplayArtifactSummary { id: string; name: string; kind: ReplayArtifactKind; revision: number; saved_at: string; case_count: number; result_count: number; client_id: string | null }
export interface ReplayArtifact { schema_version: number; summary: ReplayArtifactSummary; value: ReplayDataset | ReplayRun }
export interface ReplayArtifactList { items: ReplayArtifactSummary[]; issues: { id: string; kind: ReplayArtifactKind; error: string }[] }
/** Params for replay_read */
export interface ReplayReadParams { kind: ReplayArtifactKind; id: string }
/** Params for replay_save_dataset */
export interface ReplaySaveDatasetParams { dataset: ReplayDataset }
/** Params for replay_delete */
export interface ReplayDeleteParams extends ReplayReadParams { revision: number }
/** Params for replay_start */
export interface ReplayStartParams { request: ReplayRunRequest }
/** Params for replay_status, replay_get_run, replay_cancel, replay_save_run */
export interface ReplayIdParams { id: string }
/** Params for replay_result */
export interface ReplayResultParams extends ReplayIdParams { index: number }
/** Params for replay_judge */
export interface ReplayJudgeParams extends ReplayIdParams { model: string; rubric: string; indices: number[] }
/** Params for replay_import */
export interface ReplayImportParams { json: string }

/** Params for replay_current_policy */
export interface ReplayCurrentPolicyParams { clientId: string }

/** Rust: crates/lr-replay/src/types.rs - ReplayEstimate */
export interface ReplayEstimate { case_id: string; target: string; estimated_usd: number | null; warnings: string[] }
/** Params for replay_preview */
export type ReplayPreviewParams = ReplayStartParams

/** Params for replay_import_run */
export type ReplayImportRunParams = ReplayImportParams

/** Rust: crates/lr-config/src/response_cache.rs */
export interface ResponseCacheConfig { enabled: boolean; ttl_secs: number; max_entries: number; max_bytes: number }
/** Rust: crates/lr-router/src/response_cache.rs - CacheStats */
export interface ResponseCacheStats { entries: number; bytes: number; hits: number; misses: number; bypasses: number; evictions: number; upstream_requests_avoided: number; avoided_cost_estimate_usd: number | null }
/** Params for get_response_cache_stats and clear_response_cache */
export interface ResponseCacheClientParams { clientId?: string | null }

/** Params for get_client_security */
export interface GetClientSecurityParams { clientId: string }
/** Params for set_client_security */
export interface SetClientSecurityParams {
  clientId: string
  credentialExpiresAt: string | null
  reviewIdleAfterDays: number | null
}
/** Params for revoke_client_credentials */
export interface RevokeClientCredentialsParams { clientId: string }

/** Params for get_client_privacy */
export interface GetClientPrivacyParams { clientId: string }
/** Params for set_client_privacy */
export interface SetClientPrivacyParams { clientId: string; localOnly: boolean; noRetention: boolean; metadataOnly: boolean }
/** Params for attest_provider_privacy; response is a sealed configuration document. */
export interface AttestProviderPrivacyParams { instanceName: string; localExecution: boolean; noRetention: boolean; source: string; expiresAt: number | null }


/** Params for get_named_route */
export interface GetNamedRouteParams { strategyId:string }
/** Params for mutate_named_route */
export interface MutateNamedRouteParams { strategyId:string; expectedFingerprint:string; operation:NamedRouteAction }

/** Params for take_tapped_approval */
export type TakeTappedApprovalParams = Record<string, never>

/** Params for show_approval_popup; Tauri injects the invoking window. */
export type ShowApprovalPopupParams = Record<string, never>

/** Params for get_sampling_approval_details */
export interface GetSamplingApprovalDetailsParams { requestId: string }
/** Params for submit_sampling_approval */
export interface SubmitSamplingApprovalParams { requestId: string; action: 'allow' | 'deny' }
/** Params for get_elicitation_details */
export interface GetElicitationDetailsParams { requestId: string }
/** Params for submit_elicitation_response */
export interface SubmitElicitationResponseParams { requestId: string; data: Record<string, unknown> }
/** Params for cancel_elicitation */
export interface CancelElicitationParams { requestId: string }

/** Params for get_routing_profiles */
export interface GetRoutingProfilesParams { strategyId?: string | null }
/** Params for create_routing_profile */
export interface CreateRoutingProfileParams { name: string; sourceStrategyId?: string | null; sourceProfileId?: string | null; expectedFingerprint?: string | null }
/** Params for mutate_routing_profile */
export interface MutateRoutingProfileParams { profileId: string; expectedFingerprint: string; operation: RoutingProfileAction }
/** Params for bind_routing_profile */
export interface BindRoutingProfileParams { strategyId: string; profileId: string | null; expectedStrategyFingerprint: string; expectedProfileFingerprint?: string | null }

/** Params for discover_resource_icon */
export interface DiscoverResourceIconParams { endpointUrl: string }

// Push Relay Command Parameters

/** Params for get_push_relay_config */
export type GetPushRelayConfigParams = Record<string, never>
/** Params for update_push_relay_config (a value out of its bounds is refused) */
export interface UpdatePushRelayConfigParams {
  defaultPermission?: PushPermission
  channelMessagesPerMinute?: number
  historyRetentionHours?: number
  historyMaxEvents?: number
}
/** Params for list_push_sources */
export type ListPushSourcesParams = Record<string, never>
/** Params for get_mcp_server_push_status */
export interface GetMcpServerPushStatusParams { serverId: string }
/** Params for list_pending_push_approvals (all clients when clientId is omitted) */
export interface ListPendingPushApprovalsParams { clientId?: string | null }
/** Params for submit_push_approval (returns how many held events were decided) */
export interface SubmitPushApprovalParams { requestId: string; action: PushApprovalAction; editedData?: unknown | null }
/** Params for get_client_push_settings */
export interface GetClientPushSettingsParams { clientId: string }
/** Params for set_client_push_permission (state null = inherit) */
export interface SetClientPushPermissionParams {
  clientId: string
  level: 'global' | 'server' | 'event'
  serverId?: string | null
  eventName?: string | null
  state: PushPermission | null
}
/** Params for remove_client_push_webhook_url */
export interface RemoveClientPushWebhookUrlParams { clientId: string; url: string }
/**
 * Params for send_push_test_event. Reaches only sessions that opted into push
 * testing (Try it out's MCP connection; a STDIO bridge with LOCALROUTER_PUSH_TEST=1),
 * of clientId when given. `data` replaces the default `{message, sent_at}`.
 */
export interface SendPushTestEventParams { clientId?: string | null; message?: string | null; data?: unknown | null }
/** Params for preview_push_channel_message: an occurrence in SEP-3415 wire form */
export interface PreviewPushChannelMessageParams {
  event: { eventId?: string; name: string; timestamp?: string; data?: unknown }
}
/** Params for get_claude_code_mcp_setup */
export interface GetClaudeCodeMcpSetupParams { clientId: string }
/** Params for switch_claude_code_to_stdio_bridge */
export interface SwitchClaudeCodeToStdioBridgeParams { clientId: string }

/** Params for get_ui_state */
export type GetUiStateParams = Record<string, never>
/**
 * Params for set_ui_state. Key ≤ 200 characters, value ≤ 16 KB of JSON, at
 * most 500 keys; `null` removes the key.
 */
export interface SetUiStateParams { key: string; value: unknown }

/** Params for reveal_monitor_secret. The backend derives the owner from the retained event. */
export interface RevealMonitorSecretParams { eventId: string; findingIndex: number }

/** Per-finding diagnostics in a retained secret_scan event. */
export interface MonitorSecretFinding {
  rule_id: string
  rule_description: string
  category: string
  matched_text: string
  message_index: number
  value?: string | null
  redacted?: boolean
  replacement?: string | null
  action?: 'redacted' | 'restored' | 'allowed' | 'blocked'
  reference_id?: string
  operation_location?: string
  occurrences?: number
  location?: string
  context_excerpt?: string
}

/** Rust: ui/commands_secret_store.rs - RedactedSecretEntry, flattened StoredSecret. */
export interface RedactedSecretEntry {
  client_id: string
  client_name: string
  ignored: boolean
  reference_id: string
  placeholder: string
  masked_value: string
  last_used_at: number
  expires_at: number
  expired: boolean
  revoked: boolean
}
/** Rust: ui/commands_secret_store.rs - RedactedSecretInventory. */
export interface RedactedSecretInventory { entries: RedactedSecretEntry[]; persistence_warning: string | null }
/** Params for list_redacted_secrets. */
export interface ListRedactedSecretsParams { clientId: string | null }
/** Params for reveal_redacted_secret. */
export interface RevealRedactedSecretParams { clientId: string; referenceId: string }
/** Params for purge_redacted_secrets; null client selects all clients. */
export interface PurgeRedactedSecretsParams { clientId: string | null; referenceId: string | null }

/** Rust: crates/lr-secret-scanner/src/known.rs - Origin struct */
export interface KnownSecretOrigin {
  /** 'marked', or the id of a password manager connection */
  source: string
  /** Id of the item there, or of the "Always redact" decision */
  item: string
  field: string
}
/** Rust: crates/lr-secret-scanner/src/known.rs - KnownSecret struct. The value is not stored. */
export interface KnownSecret {
  id: string
  origins: KnownSecretOrigin[]
  added_at: number
  last_seen_at: number | null
}
/** Rust: crates/lr-core/src/control/commands_secret_store.rs - KnownSecretsOverview struct */
export interface KnownSecretsOverview { entries: KnownSecret[]; problem: string | null }
/** Params for remove_known_secrets: one secret, one origin, or all when both are null */
export interface RemoveKnownSecretsParams { id: string | null; source: string | null }

/** Params for mark_redacted_secret_not_secret; retain issued references for restoration. */
export interface MarkRedactedSecretNotSecretParams { clientId: string; referenceId: string }
/** Params for unmark_redacted_secret_not_secret (undo "Not a secret") */
export interface UnmarkRedactedSecretNotSecretParams { clientId: string; referenceId: string }
/** Params for redacted_secret_is_not_secret; returns boolean */
export interface RedactedSecretIsNotSecretParams { clientId: string; referenceId: string }

// Password managers

/** Rust: crates/lr-passwords/src/kinds.rs - Field struct */
export interface PasswordManagerField {
  key: string
  label: string
  /** Typed without showing it, and never stored */
  secret: boolean
  optional: boolean
  placeholder: string
  help: string
  /** Values to choose from, with what to call them */
  choices: [value: string, label: string][]
}
/** Rust: crates/lr-passwords/src/kinds.rs - Form struct */
export interface PasswordManagerForm {
  id: string
  title: string
  description: string
  fields: PasswordManagerField[]
  /** A page to open first, for signing in there */
  url: string | null
}
/** Rust: crates/lr-core/src/control/commands_passwords.rs - PasswordManagerKind struct */
export interface PasswordManagerKind {
  id: string
  name: string
  description: string
  /** The official program it is used through, and its id for `engine_status` and `engine_install` */
  program: string
  /** Settings of the connection */
  options: PasswordManagerField[]
  /** The ways to sign in; the user picks one */
  sign_in: PasswordManagerForm[]
  /** What unlocks it besides a password, such as "Touch ID" */
  app_unlock: string | null
  /** What clients can change in it */
  writes: PasswordManagerWrites
  /** What becomes of an item that is deleted, if that is possible */
  deleted: string | null
  /** What is different about locking this one */
  lock_note: string | null
  installed: boolean
}
/** Rust: crates/lr-passwords/src/draft.rs - Writes enum */
export type PasswordManagerWrites = 'nothing' | 'new_items' | 'everything'
/** Rust: crates/lr-core/src/passwords/server.rs - Tool struct */
export interface PasswordManagerTool {
  name: string
  description: string
  /** What the password manager has to be able to do */
  writes: PasswordManagerWrites
}
/** Rust: crates/lr-config/src/password_managers.rs - PasswordLockAfter enum */
export type PasswordLockAfter = 'immediately' | { minutes: number } | 'restart' | 'never'
/** Rust: crates/lr-config/src/password_managers.rs - PasswordLockConfig struct */
export interface PasswordLockConfig {
  after: PasswordLockAfter
  on_idle: boolean
  on_sleep: boolean
  on_screen_lock: boolean
}
/** Rust: crates/lr-core/src/control/commands_passwords.rs - PasswordManagerChanges struct */
export interface PasswordManagerChanges {
  name: string
  enabled: boolean
  options: Record<string, string>
  lock: PasswordLockConfig
  /** Always redact every password of the vault, not only fetched ones */
  protect_all: boolean
  /** Ask each time a password of this vault is put in for its reference */
  ask_before_use: boolean
}
/** Rust: crates/lr-core/src/control/commands_passwords.rs - PasswordManagerInfo struct */
export interface PasswordManagerInfo extends Omit<PasswordManagerChanges, 'options'> {
  id: string
  type: string
  /** Absent if there are none */
  options?: Record<string, string>
  /** What its tools start with, before the two underscores */
  slug: string
  unlocked: boolean
  tools: PasswordManagerTool[]
}
/** Rust: crates/lr-passwords/src/connection.rs - Status struct */
export interface PasswordManagerStatus {
  state: 'not_installed' | 'signed_out' | 'locked' | 'unlocked' | 'failed'
  account: { name: string | null; server: string | null }
  /** Why it failed */
  problem: string | null
  /** Seconds until it locks if nobody uses it */
  locks_in: number | null
  /** Its own app can unlock it */
  app: boolean
  /** What can be typed in to unlock it, such as a password */
  password: string | null
}
/** Rust: crates/lr-passwords/src/manager.rs - SignInStep enum */
export type PasswordManagerSignInStep = { step: 'done' } | ({ step: 'form' } & PasswordManagerForm)

/** Params for get_password_manager_status, delete_password_manager, lock_password_manager,
 *  password_manager_cancel_sign_in and password_manager_sign_out */
export interface PasswordManagerParams { id: string }
/** Params for create_password_manager; without a name it gets that of its kind */
export interface CreatePasswordManagerParams { kind: string; name: string | null; options: Record<string, string> }
/** Params for update_password_manager */
export interface UpdatePasswordManagerParams { id: string; changes: PasswordManagerChanges }
/** Params for password_manager_sign_in */
export interface PasswordManagerSignInParams { id: string; form: string; values: Record<string, string> }
/** Params for unlock_password_manager; without a password through its own app */
export interface UnlockPasswordManagerParams { id: string; password: string | null }
