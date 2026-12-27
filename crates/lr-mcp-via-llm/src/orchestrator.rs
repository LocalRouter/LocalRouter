//! Agentic loop orchestrator
//!
//! Runs the core loop: call LLM → inspect for tool calls → execute MCP tools
//! → re-call LLM → repeat until final response or limit reached.
//!
//! When mixed tool calls are detected (both MCP and client tools), MCP tools
//! are executed in the background while client tools are returned immediately.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use serde_json::{json, Value};

use lr_config::{Client, McpViaLlmConfig};
use lr_mcp::protocol::Root;
use lr_mcp::McpGateway;
use lr_providers::{
    ChatMessage, ChatMessageContent, CompletionRequest, CompletionResponse, Tool, ToolCall,
    ToolChoice,
};
use lr_router::Router;

use crate::gateway_client::{GatewayClient, McpPrompt, McpTool};
use crate::manager::McpViaLlmError;
use crate::orchestrator_stream::{
    execute_prompt_read_background, execute_resource_read_background,
};
use crate::pending::messages_beside_results;
use crate::session::{McpViaLlmSession, PendingMixedExecution, PriorTurnTotals};

/// Bundled gateway permissions for background tool execution.
/// Extracted from a `Client` so background tasks can call `handle_request_with_skills`.
#[derive(Clone)]
pub(crate) struct GatewayPermissions {
    pub deadline: Option<tokio::time::Instant>,
    pub client_id: String,
    pub session_key: String,
    pub mcp_permissions: lr_config::McpPermissions,
    pub skills_permissions: lr_config::SkillsPermissions,
    pub client_name: String,
    pub marketplace_permission: lr_config::PermissionState,
    pub coding_agent_permission: lr_config::PermissionState,
    pub coding_agent_type: Option<lr_config::CodingAgentType>,
    pub context_management_overrides: Option<lr_config::ContextManagementOverrides>,
    pub mcp_sampling_permission: lr_config::PermissionState,
    pub mcp_elicitation_permission: lr_config::PermissionState,
    pub memory_enabled: Option<bool>,
    pub memory_folder: Option<String>,
    pub client_mode: lr_config::ClientMode,
}

impl GatewayPermissions {
    pub fn from_client_and_session(client: &Client, session_key: String) -> Self {
        Self {
            deadline: lr_router::adaptive::current_turn().and_then(|turn| turn.deadline()),
            client_id: client.id.clone(),
            session_key,
            mcp_permissions: client.mcp_permissions.clone(),
            skills_permissions: client.skills_permissions.clone(),
            client_name: client.name.clone(),
            marketplace_permission: client.marketplace_permission.clone(),
            coding_agent_permission: client.coding_agent_permission.clone(),
            coding_agent_type: client.coding_agent_type,
            context_management_overrides: Some(lr_config::ContextManagementOverrides {
                context_management_enabled: client.context_management_enabled,
                catalog_compression_enabled: client.catalog_compression_enabled,
            }),
            mcp_sampling_permission: client.mcp_sampling_permission.clone(),
            mcp_elicitation_permission: client.mcp_elicitation_permission.clone(),
            memory_enabled: client.memory_enabled,
            memory_folder: client.memory_folder.clone(),
            client_mode: client.effective_client_mode(),
        }
    }
}

/// Monitor wiring of one turn: the request's own `LlmCall` event (reused by
/// the first LLM call), the callbacks for the events of later calls, and
/// the session and endpoint those events carry.
#[derive(Clone, Default)]
pub(crate) struct TurnMonitor {
    pub session_id: Option<String>,
    pub emit: Option<crate::manager::MonitorEmitFn>,
    pub update: Option<crate::manager::MonitorUpdateFn>,
    pub llm_call_event_id: Option<String>,
    /// Endpoint the client called (e.g. `/v1/responses`)
    pub endpoint: String,
}

impl TurnMonitor {
    /// The event of LLM call `iteration`: the request's own event for the
    /// first call, a new `LlmCall` event for every later one.
    pub(crate) fn iteration_event(
        &self,
        iteration: u32,
        client: (&str, &str),
        request: &CompletionRequest,
        stream: bool,
        tool_count: usize,
    ) -> IterationEvent {
        let event = |id: String, later: bool| IterationEvent {
            fail: self.update.clone().filter(|_| later && !id.is_empty()),
            id,
        };
        if iteration == 0 {
            return event(self.llm_call_event_id.clone().unwrap_or_default(), false);
        }
        let Some(emit_fn) = self.emit.as_ref() else {
            return event(String::new(), true);
        };
        let id = emit_fn(
            lr_monitor::MonitorEventType::LlmCall,
            Some(client.0.to_string()),
            Some(client.1.to_string()),
            self.session_id.clone(),
            lr_monitor::MonitorEventData::LlmCall {
                client_api: lr_monitor::LlmApi::from_path(&self.endpoint),
                upstream_api: None,
                requested_model: Some(request.model.clone()),
                cached_input_tokens: None,
                endpoint: self.endpoint.clone(),
                model: request.model.clone(),
                stream,
                message_count: request.messages.len(),
                has_tools: tool_count > 0,
                tool_count,
                request_body: serde_json::to_value(request).unwrap_or_default(),
                source: lr_monitor::LlmCallSource::Api,
                protocol: lr_monitor::LlmProtocol::Openai,
                raw_request: None,
                raw_response: None,
                transformed_body: None,
                transformations_applied: None,
                provider: None,
                status_code: None,
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
                reasoning_tokens: None,
                cost_usd: None,
                latency_ms: None,
                finish_reason: None,
                content_preview: None,
                streamed: None,
                response_body: None,
                error: None,
                routing_info: None,
                trace_id: None,
                duplicate_hop: None,
            },
            lr_monitor::EventStatus::Pending,
            None,
        );
        event(id, true)
    }
}

/// The monitor event of one LLM call. A call that ends without an answer
/// (failed, or dropped with an abandoned turn) completes it as Error, except
/// the request's own event (first call): the endpoint reports the failure of
/// the whole turn on it.
pub(crate) struct IterationEvent {
    /// Empty when nothing is recorded
    pub id: String,
    /// Set while the event is this value's to fail
    fail: Option<crate::manager::MonitorUpdateFn>,
}

impl IterationEvent {
    /// The call was answered and the event completed.
    pub fn completed(mut self) {
        self.fail = None;
    }

    pub fn failed(mut self, error: &str) {
        self.fail_with(error);
    }

    fn fail_with(&mut self, error: &str) {
        let Some(update_fn) = self.fail.take() else {
            return;
        };
        let error = error.to_string();
        update_fn(
            &self.id,
            Box::new(move |event| {
                event.status = lr_monitor::EventStatus::Error;
                if let lr_monitor::MonitorEventData::LlmCall {
                    error: ref mut e, ..
                } = &mut event.data
                {
                    *e = Some(error);
                }
            }),
        );
    }
}

impl Drop for IterationEvent {
    fn drop(&mut self) {
        self.fail_with("The request ended before the model answered");
    }
}

/// Result of the agentic loop
#[allow(clippy::large_enum_variant)]
pub enum OrchestratorResult {
    /// Loop completed — return this response to the client
    Complete(CompletionResponse),
    /// Mixed tools detected — MCP tools running in background, return client tools to client
    PendingMixed {
        /// Response containing only client tool calls
        client_response: CompletionResponse,
        /// Background MCP execution state
        pending: PendingMixedExecution,
    },
}

/// Sanitize malformed tool call arguments to prevent provider errors on subsequent iterations.
/// Replaces invalid JSON arguments with `"{}"` so the conversation remains valid when re-sent.
/// The input of a tool that `tools` declares as `custom` is free-form text and stays as it is.
pub(crate) fn sanitize_tool_call_arguments(message: &mut ChatMessage, tools: Option<&[Tool]>) {
    let is_custom = |name: &str| {
        tools
            .into_iter()
            .flatten()
            .any(|tool| tool.tool_type == "custom" && tool.function.name == name)
    };
    if let Some(ref mut tool_calls) = message.tool_calls {
        for tc in tool_calls.iter_mut() {
            if !is_custom(&tc.function.name)
                && serde_json::from_str::<Value>(&tc.function.arguments).is_err()
            {
                tc.function.arguments = "{}".to_string();
            }
        }
    }
}

/// Run the agentic loop for an MCP via LLM request
///
/// If `guardrail_gate` is provided, it will be awaited after the first LLM call
/// returns but before executing any tools or returning a response. This allows
/// guardrails to run in parallel with the LLM call for lower latency.
/// Callback for emitting the transformed request event from the orchestrator.
pub type TransformedRequestCallback =
    Option<Box<dyn FnOnce(serde_json::Value, Vec<String>) + Send>>;

pub async fn run_agentic_loop(
    gateway: Arc<McpGateway>,
    router: &Router,
    client: &Client,
    session: Arc<RwLock<McpViaLlmSession>>,
    request: CompletionRequest,
    config: &McpViaLlmConfig,
    allowed_servers: Vec<String>,
    guardrail_gate: Option<crate::manager::GuardrailGate>,
    prior: PriorTurnTotals,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    on_transformed_request: TransformedRequestCallback,
    monitor: TurnMonitor,
    separate_assistant_messages: bool,
) -> Result<OrchestratorResult, McpViaLlmError> {
    let turn = router.auto_turn_budget(&client.id, &request);
    let fallback = turn
        .as_ref()
        .map(|_| turn_fallback_metadata(router, &client.id, &request));
    let future = Box::pin(run_agentic_loop_inner(
        gateway,
        router,
        client,
        session,
        request,
        config,
        allowed_servers,
        guardrail_gate,
        prior,
        memory_service,
        on_transformed_request,
        monitor,
        separate_assistant_messages,
    ));
    if let Some(turn) = turn {
        let mut result = run_with_turn_budget(turn.clone(), fallback.unwrap(), future).await?;
        match &mut result {
            OrchestratorResult::Complete(response) => turn.apply_response(response),
            OrchestratorResult::PendingMixed {
                client_response, ..
            } => turn.apply_response(client_response),
        }
        Ok(result)
    } else {
        future.await
    }
}

async fn run_agentic_loop_inner(
    gateway: Arc<McpGateway>,
    router: &Router,
    client: &Client,
    session: Arc<RwLock<McpViaLlmSession>>,
    mut request: CompletionRequest,
    config: &McpViaLlmConfig,
    allowed_servers: Vec<String>,
    mut guardrail_gate: Option<crate::manager::GuardrailGate>,
    prior: PriorTurnTotals,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    on_transformed_request: TransformedRequestCallback,
    monitor: TurnMonitor,
    separate_assistant_messages: bool,
) -> Result<OrchestratorResult, McpViaLlmError> {
    let started_at = Instant::now();
    let timeout = std::time::Duration::from_secs(config.max_loop_timeout_seconds);

    // Respect tool_choice: "none" — the client explicitly disabled tool use,
    // so skip the agentic loop entirely and pass through to the provider.
    if request
        .tool_choice
        .as_ref()
        .is_some_and(|tc| tc.is_none_mode())
    {
        tracing::info!(
            "MCP via LLM: tool_choice is 'none', skipping agentic loop for client {}",
            &client.id[..8.min(client.id.len())]
        );
        request.stream = false;
        let (response, _) = router
            .complete(&client.id, request)
            .await
            .map_err(McpViaLlmError::from)?;
        await_guardrail_gate(guardrail_gate.take()).await?;
        return Ok(OrchestratorResult::Complete(response));
    }

    let (gateway_session_key, gateway_initialized) = {
        let s = session.read();
        (s.gateway_session_key.clone(), s.gateway_initialized)
    };

    // Set up gateway client for MCP operations
    let mut gw_client = GatewayClient::new(&gateway, client, gateway_session_key, allowed_servers);
    gw_client.monitor_session_id = monitor.session_id.clone();

    // Initialize gateway session if needed and inject server instructions.
    // Instructions are persisted in the session so they are re-injected on
    // every turn of a multi-turn conversation.
    if !gateway_initialized {
        let instructions = gw_client.initialize().await?;
        let mut s = session.write();
        s.gateway_initialized = true;
        if let Some(ref instructions) = instructions {
            s.gateway_instructions = Some(instructions.clone());
            inject_server_instructions(&mut request, instructions);
        }
    } else {
        // Gateway was already initialized (e.g. by list_tools_for_preview) —
        // pick up any pending instructions that were stored at that time.
        let pending = session.write().pending_gateway_instructions.take();
        if let Some(instructions) = pending {
            session.write().gateway_instructions = Some(instructions.clone());
            inject_server_instructions(&mut request, &instructions);
        } else {
            // Re-inject persisted instructions for multi-turn conversations
            let instructions = session.read().gateway_instructions.clone();
            if let Some(ref instructions) = instructions {
                inject_server_instructions(&mut request, instructions);
            }
        }
    }

    // Capture original client tool names before MCP injection.
    // Any tool call not matching MCP or client tools is a hallucinated name and must not
    // be returned to the client — instead we send an error tool result and continue the loop.
    let client_tool_names: HashSet<String> = request
        .tools
        .as_ref()
        .map(|tools| tools.iter().map(|t| t.function.name.clone()).collect())
        .unwrap_or_default();

    // Fetch MCP tools
    let mcp_tools = gw_client.list_tools().await?;

    if mcp_tools.is_empty() {
        tracing::info!(
            "MCP via LLM: no MCP tools available for client {}, passing through",
            &client.id[..8.min(client.id.len())]
        );
        // No MCP tools available - just call the router directly (non-streaming)
        // Streaming passthrough is handled by the streaming orchestrator
        request.stream = false;
        let (response, _) = router
            .complete(&client.id, request)
            .await
            .map_err(McpViaLlmError::from)?;
        await_guardrail_gate(guardrail_gate.take()).await?;
        return Ok(OrchestratorResult::Complete(response));
    }

    tracing::info!(
        "MCP via LLM: {} MCP tools available for client {}",
        mcp_tools.len(),
        &client.id[..8.min(client.id.len())]
    );

    // Merge MCP tools into request
    inject_mcp_tools(&mut request, &mcp_tools);

    // Always inject ResourceRead tool
    inject_resource_read_tool(&mut request);

    // Inject PromptRead tool (lazy — prompts are only fetched when the LLM calls it)
    let prompts = match gw_client.list_prompts().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("MCP via LLM: failed to list prompts: {}", e);
            Vec::new()
        }
    };
    if !prompts.is_empty() {
        tracing::info!(
            "MCP via LLM: {} prompts available for PromptRead",
            prompts.len(),
        );
        inject_prompt_read_tool(&mut request, &prompts);
    }
    let mut mcp_tool_names = gateway_tool_names(&mcp_tools, &prompts);

    // Emit the transformed request event (after all MCP injections)
    if let Some(callback) = on_transformed_request {
        let mut transformations = vec!["mcp_tool_injection".to_string()];
        transformations.push("mcp_resource_read_tool".to_string());
        if !prompts.is_empty() {
            transformations.push("mcp_prompt_read_tool".to_string());
        }
        let request_json = serde_json::to_value(&request).unwrap_or_default();
        callback(request_json, transformations);
    }

    // This request's own LLM calls; `prior` holds what the loop did before
    // it stopped for client tools on an earlier request.
    let mut total_prompt_tokens: u64 = 0;
    let mut total_completion_tokens: u64 = 0;
    let mut mcp_tools_called: Vec<String> = Vec::new();
    let mut usage_entries: Vec<lr_providers::TokenUsage> = Vec::new();
    // Text of assistant messages that ended in gateway-executed tool calls,
    // reported apart from the final message when asked for.
    let mut preceding_messages: Vec<String> = Vec::new();
    // Earlier mixed-tool HTTP requests were already charged. Keep history for
    // continuation, but aggregate gateway costs only for this request's calls.
    let mut gateway_costs: Vec<Option<f64>> = Vec::new();
    let request_anchor = session.read().client_message_hashes.last().copied();
    if ends_with_gateway_results(&request.messages, &mcp_tool_names) {
        release_satisfied_tool_choice(&mut request, &mcp_tool_names, &client_tool_names);
    }

    let mut iteration: u32 = 0;
    loop {
        // Check max iterations
        let max_iter = config.max_loop_iterations.max(1);
        if iteration >= max_iter {
            return Err(McpViaLlmError::MaxIterations(max_iter));
        }

        // Out of time. Once tools have run, the model still gets to answer
        // with their results: a tool may have waited for the user's approval.
        let timed_out = started_at.elapsed() > timeout;
        if timed_out && iteration == 0 {
            return Err(McpViaLlmError::Timeout(config.max_loop_timeout_seconds));
        }

        // Keep session alive during long-running loops
        session.write().touch();

        tracing::info!(
            "MCP via LLM: iteration {} for client {}",
            iteration + 1,
            &client.id[..8.min(client.id.len())]
        );

        // Always non-streaming for now
        let mut completion_request = request.clone();
        completion_request.stream = false;

        // On the last allowed iteration, strip tools and force a text response
        // so the LLM summarizes what it found instead of returning empty content.
        let is_last_iteration = timed_out || iteration + 1 >= max_iter;
        if is_last_iteration {
            tracing::info!(
                "MCP via LLM: last iteration ({}), stripping tools to force text response",
                iteration + 1
            );
            force_text_answer(&mut completion_request, timed_out);
        }

        // Per-iteration LlmCall event (iteration 0 reuses the endpoint's event)
        let iter_event = monitor.iteration_event(
            iteration,
            (&client.id, &client.name),
            &completion_request,
            false,
            mcp_tool_names.len(),
        );
        let iter_start = std::time::Instant::now();

        // Call the LLM
        let (response, _) = match router.complete(&client.id, completion_request).await {
            Ok(routed) => routed,
            Err(error) => {
                iter_event.failed(&error.to_string());
                return Err(McpViaLlmError::from(error));
            }
        };
        if request.model == "localrouter/auto" {
            request.model = format!("{}/{}", response.provider, response.model);
            request.pre_computed_routing = None;
            lr_providers::session::consume_turn_controls(&mut request);
        }

        // Complete the per-iteration LlmCall event with response data
        if !iter_event.id.is_empty() {
            if let Some(ref update_fn) = monitor.update {
                let latency = iter_start.elapsed().as_millis() as u64;
                let content = response
                    .choices
                    .first()
                    .map(|c| {
                        let mut s = match &c.message.content {
                            lr_providers::ChatMessageContent::Text(t) => t.clone(),
                            _ => String::new(),
                        };
                        if let Some(ref tcs) = c.message.tool_calls {
                            if !tcs.is_empty() {
                                let names: Vec<&str> =
                                    tcs.iter().map(|t| t.function.name.as_str()).collect();
                                s = format!("[tool_calls: {}] {}", names.join(", "), s);
                            }
                        }
                        s
                    })
                    .unwrap_or_default();
                let finish = response
                    .choices
                    .first()
                    .and_then(|c| c.finish_reason.clone());
                let input_t = response.usage.prompt_tokens as u64;
                let output_t = response.usage.completion_tokens as u64;
                let model = response.model.clone();
                let provider = response.provider.clone();
                let upstream = router.upstream_api(&provider);
                update_fn(
                    &iter_event.id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Complete;
                        event.duration_ms = Some(latency);
                        if let lr_monitor::MonitorEventData::LlmCall {
                            model: ref mut m,
                            provider: ref mut p,
                            upstream_api: ref mut ua,
                            status_code: ref mut sc,
                            input_tokens: ref mut it,
                            output_tokens: ref mut ot,
                            total_tokens: ref mut tt,
                            latency_ms: ref mut lm,
                            finish_reason: ref mut fr,
                            content_preview: ref mut cp,
                            streamed: ref mut st,
                            ..
                        } = &mut event.data
                        {
                            *m = model;
                            *p = Some(provider);
                            *ua = upstream;
                            *sc = Some(200);
                            *it = Some(input_t);
                            *ot = Some(output_t);
                            *tt = Some(input_t + output_t);
                            *lm = Some(latency);
                            *fr = finish;
                            *cp = Some(content);
                            *st = Some(false);
                        }
                    }),
                );
            }
        }
        iter_event.completed();

        // Await guardrail gate before processing the response (first iteration only).
        // This allows guardrails to run in parallel with the LLM call.
        await_guardrail_gate(guardrail_gate.take()).await?;

        // Accumulate usage
        total_prompt_tokens += response.usage.prompt_tokens as u64;
        total_completion_tokens += response.usage.completion_tokens as u64;
        usage_entries.push(response.usage.clone());
        gateway_costs.push(lr_providers::gateway::reported_cost(
            response.extensions.as_ref(),
        ));

        // Inspect the response
        let choice = response
            .choices
            .first()
            .ok_or_else(|| McpViaLlmError::Gateway("No choices in LLM response".to_string()))?;

        // Check for tool calls
        if let Some(ref tool_calls) = choice.message.tool_calls {
            if !tool_calls.is_empty() {
                // Classify tool calls into three buckets:
                // 1. MCP tools — execute server-side and loop
                // 2. Client tools — return to client for execution
                // 3. Unknown tools — hallucinated names, send error result and loop
                let mut mcp_calls: Vec<&ToolCall> = Vec::new();
                let mut client_calls: Vec<&ToolCall> = Vec::new();
                let mut unknown_calls: Vec<&ToolCall> = Vec::new();

                for tc in tool_calls {
                    if mcp_tool_names.contains(&tc.function.name) {
                        mcp_calls.push(tc);
                    } else if client_tool_names.contains(&tc.function.name) {
                        client_calls.push(tc);
                    } else {
                        unknown_calls.push(tc);
                    }
                }

                // The time for tools is over, and none was offered.
                if timed_out && client_calls.len() < tool_calls.len() {
                    return Err(McpViaLlmError::Timeout(config.max_loop_timeout_seconds));
                }

                // Handle unknown/hallucinated tool calls: add error results and
                // re-classify as MCP-handled so the loop continues instead of
                // returning broken tool calls to the client.
                if !unknown_calls.is_empty() {
                    tracing::warn!(
                        "MCP via LLM: {} unknown tool calls [{}] (iteration {}), sending error results",
                        unknown_calls.len(),
                        unknown_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );

                    // If there are ONLY unknown calls (no MCP and no client), we need
                    // to add the assistant message + error tool results and continue
                    // the loop so the LLM can retry.
                    if mcp_calls.is_empty() && client_calls.is_empty() {
                        let mut assistant_msg = choice.message.clone();
                        sanitize_tool_call_arguments(&mut assistant_msg, request.tools.as_deref());
                        record_preceding_message(&mut preceding_messages, &assistant_msg);
                        request.messages.push(assistant_msg);

                        for tc in &unknown_calls {
                            let available: Vec<&str> =
                                mcp_tool_names.iter().map(|s| s.as_str()).collect();
                            request.messages.push(ChatMessage {
                                annotations: None,
                                role: "tool".to_string(),
                                content: ChatMessageContent::Text(format!(
                                    "Error: tool '{}' does not exist. Available tools: [{}]",
                                    tc.function.name,
                                    available.join(", ")
                                )),
                                tool_calls: None,
                                tool_call_id: Some(tc.id.clone()),
                                name: None,
                                reasoning_content: None,
                            });
                        }

                        iteration += 1;
                        continue;
                    }

                    // Mixed with real calls: we still need to provide tool results for
                    // the unknown calls so the conversation stays valid. Add them as
                    // if they were MCP calls that errored, then fall through to the
                    // normal MCP/client handling below.
                    // (The assistant message & error results will be appended in the
                    // MCP execution block below.)
                    mcp_calls.append(&mut unknown_calls);
                }

                if !client_calls.is_empty() && !mcp_calls.is_empty() {
                    // Mixed tools: spawn MCP in background, return client tools
                    tracing::info!(
                        "MCP via LLM: mixed tools detected — {} MCP [{}], {} client [{}] (iteration {})",
                        mcp_calls.len(),
                        mcp_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        client_calls.len(),
                        client_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );

                    // Capture the full assistant message and client tool call IDs
                    // before we move `response`
                    let mut full_assistant_message = choice.message.clone();
                    sanitize_tool_call_arguments(
                        &mut full_assistant_message,
                        request.tools.as_deref(),
                    );
                    let client_tool_call_ids: Vec<String> =
                        client_calls.iter().map(|tc| tc.id.clone()).collect();
                    let client_tools_owned: Vec<ToolCall> =
                        client_calls.into_iter().cloned().collect();

                    // Run the gateway's calls in the background
                    let gw_session_key = session.read().gateway_session_key.clone();
                    let mcp_handles = spawn_gateway_calls(
                        &gateway,
                        &mcp_calls,
                        &mcp_tool_names,
                        &prompts,
                        gw_client.roots(),
                        gw_client.allowed_servers(),
                        &GatewayPermissions::from_client_and_session(client, gw_session_key),
                        &mut mcp_tools_called,
                    );

                    let (session_id, client_message_hashes) = session.read().pending_origin();
                    let pending = PendingMixedExecution {
                        full_assistant_message,
                        mcp_handles,
                        client_tool_call_ids,
                        messages_before_mixed: request.messages.clone(),
                        waiting_since: Instant::now(),
                        prior: prior.then(
                            iteration + 1,
                            total_prompt_tokens,
                            total_completion_tokens,
                            &mcp_tools_called,
                            &usage_entries,
                        ),
                        session_id,
                        client_message_hashes,
                    };

                    // Build response with only client tool calls: the
                    // upstream's native object lists the gateway's calls too.
                    let mut client_response = response;
                    strip_native_response(&mut client_response);
                    if let Some(choice) = client_response.choices.first_mut() {
                        choice.message.tool_calls = Some(client_tools_owned);
                    }

                    let client_response = build_final_response(
                        client_response,
                        total_prompt_tokens,
                        total_completion_tokens,
                        &mcp_tools_called,
                        iteration + 1,
                        usage_entries.clone(),
                        gateway_costs.clone(),
                        &prior,
                        &preceding_messages,
                        separate_assistant_messages,
                    );

                    return Ok(OrchestratorResult::PendingMixed {
                        client_response,
                        pending,
                    });
                }

                if !client_calls.is_empty() {
                    // Only client tools — return them directly
                    tracing::info!(
                        "MCP via LLM: {} client tool calls [{}] (iteration {}), returning to client",
                        client_calls.len(),
                        client_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );
                    // The turn ends with the client's calls: the history a
                    // later turn continues from ends with them too, so the
                    // hidden calls before them are found again.
                    session.write().history.finish_turn(
                        request.messages.clone(),
                        choice.message.clone(),
                        joined_reply(
                            separate_assistant_messages,
                            &preceding_messages,
                            &choice.message,
                        ),
                    );
                    return Ok(OrchestratorResult::Complete(build_final_response(
                        response,
                        total_prompt_tokens,
                        total_completion_tokens,
                        &mcp_tools_called,
                        iteration + 1,
                        usage_entries,
                        gateway_costs,
                        &prior,
                        &preceding_messages,
                        separate_assistant_messages,
                    )));
                }

                // No call is left to use the results: do not run the tools.
                if is_last_iteration {
                    return Err(McpViaLlmError::MaxIterations(max_iter));
                }

                // All MCP tools — execute them and loop
                tracing::info!(
                    "MCP via LLM: LLM requested {} MCP tools: [{}] (iteration {})",
                    mcp_calls.len(),
                    mcp_calls
                        .iter()
                        .map(|tc| tc.function.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    iteration + 1
                );

                // Add the assistant message with tool calls to the conversation
                // (sanitize malformed arguments to prevent provider errors on next iteration)
                let mut assistant_msg = choice.message.clone();
                sanitize_tool_call_arguments(&mut assistant_msg, request.tools.as_deref());
                record_preceding_message(&mut preceding_messages, &assistant_msg);
                request.messages.push(assistant_msg);

                let mut tool_ran = false;
                for tool_call in &mcp_calls {
                    let tool_name = &tool_call.function.name;

                    // Handle unknown/hallucinated tool names that were merged in
                    if !mcp_tool_names.contains(tool_name) {
                        let available: Vec<&str> =
                            mcp_tool_names.iter().map(|s| s.as_str()).collect();
                        request.messages.push(ChatMessage {
                            annotations: None,
                            role: "tool".to_string(),
                            content: ChatMessageContent::Text(format!(
                                "Error: tool '{}' does not exist. Available tools: [{}]",
                                tool_name,
                                available.join(", ")
                            )),
                            tool_calls: None,
                            tool_call_id: Some(tool_call.id.clone()),
                            name: None,
                            reasoning_content: None,
                        });
                        continue;
                    }

                    let arguments: Value = match serde_json::from_str(&tool_call.function.arguments)
                    {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::warn!(
                                "MCP via LLM: malformed arguments for tool '{}': {}",
                                tool_name,
                                e
                            );
                            // Add parse error as tool result so LLM can retry
                            let error_content = format!(
                                "Error: invalid JSON arguments: {}. Raw: {}",
                                e, tool_call.function.arguments
                            );
                            request.messages.push(ChatMessage {
                                annotations: None,
                                role: "tool".to_string(),
                                content: ChatMessageContent::Text(error_content),
                                tool_calls: None,
                                tool_call_id: Some(tool_call.id.clone()),
                                name: None,
                                reasoning_content: None,
                            });
                            mcp_tools_called.push(tool_name.clone());
                            continue;
                        }
                    };

                    let tool_start = Instant::now();
                    tracing::debug!(
                        "MCP via LLM: executing tool '{}' (call_id: {})",
                        tool_name,
                        tool_call.id
                    );
                    mcp_tools_called.push(tool_name.clone());
                    tool_ran = true;

                    let result_content = if tool_name == RESOURCE_READ_TOOL_NAME {
                        // resource_read tool — read MCP resource or skill file
                        let name = arguments.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        execute_resource_read(&gw_client, name).await
                    } else if tool_name == PROMPT_READ_TOOL_NAME {
                        // PromptRead tool — lazy prompt fetching with validation
                        execute_prompt_read(&gw_client, &arguments, &prompts).await
                    } else {
                        // Regular MCP tool
                        match gw_client.call_tool(tool_name, arguments).await {
                            Ok(content) => content_to_string(&content),
                            Err(e) => format!("Error executing tool '{}': {}", tool_name, e),
                        }
                    };

                    let tool_duration_ms = tool_start.elapsed().as_millis();
                    let is_error = result_content.starts_with("Error ");
                    tracing::info!(
                        "MCP via LLM: tool '{}' completed in {}ms{}",
                        tool_name,
                        tool_duration_ms,
                        if is_error { " (error)" } else { "" }
                    );

                    // Add tool result message
                    request.messages.push(ChatMessage {
                        annotations: None,
                        role: "tool".to_string(),
                        content: ChatMessageContent::Text(result_content),
                        tool_calls: None,
                        tool_call_id: Some(tool_call.id.clone()),
                        name: None,
                        reasoning_content: None,
                    });
                }

                // Check if any tool call was a marketplace install that changed the tool set.
                // If so, re-fetch tools and update the request for subsequent iterations.
                {
                    let tools_may_have_changed = mcp_calls.iter().any(|tc| {
                        // Check the tool result content for "installed" status indicator
                        // by looking at the last messages we just added
                        request
                            .messages
                            .iter()
                            .rev()
                            .take(mcp_calls.len())
                            .any(|m| {
                                if m.tool_call_id.as_deref() == Some(&tc.id) {
                                    let text = m.content.as_text();
                                    text.contains("\"status\": \"installed\"")
                                        || text.contains("\"status\":\"installed\"")
                                } else {
                                    false
                                }
                            })
                    });

                    if tools_may_have_changed {
                        tracing::info!(
                            "MCP via LLM: marketplace install detected, refreshing tool list"
                        );

                        // Note: We intentionally do NOT re-call initialize() here because
                        // that would destroy and recreate the gateway session, losing the
                        // add_allowed_servers side effect and all other session state.
                        // The install tool response already includes the new server's tools
                        // and instructions, so the LLM has sufficient context.

                        match gw_client.list_tools().await {
                            Ok(refreshed_tools) => {
                                let new_mcp_names = gateway_tool_names(&refreshed_tools, &prompts);

                                if new_mcp_names != mcp_tool_names {
                                    tracing::info!(
                                        "MCP via LLM: tool list changed ({} -> {} tools), updating request",
                                        mcp_tool_names.len(),
                                        new_mcp_names.len()
                                    );
                                    refresh_mcp_tools_in_request(
                                        &mut request,
                                        &mcp_tool_names,
                                        &refreshed_tools,
                                        &prompts,
                                    );
                                    mcp_tool_names = new_mcp_names;
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "MCP via LLM: failed to refresh tools after install: {}",
                                    e
                                );
                            }
                        }
                    }
                }

                // Store updated history in session
                session
                    .write()
                    .history
                    .set_running_turn(request.messages.clone(), request_anchor);

                if tool_ran {
                    release_satisfied_tool_choice(
                        &mut request,
                        &mcp_tool_names,
                        &client_tool_names,
                    );
                }
                iteration += 1;
                continue; // Next iteration
            }
        }

        // No tool calls — return the final response
        tracing::info!(
            "MCP via LLM: completed after {} iterations, {} MCP tools called",
            iteration + 1,
            mcp_tools_called.len()
        );

        // Store final history
        session.write().history.finish_turn(
            request.messages.clone(),
            choice.message.clone(),
            joined_reply(
                separate_assistant_messages,
                &preceding_messages,
                &choice.message,
            ),
        );

        record_in_memory(
            memory_service.as_ref(),
            &session,
            &request.messages,
            choice.message.content.as_text(),
        );

        return Ok(OrchestratorResult::Complete(build_final_response(
            response,
            total_prompt_tokens,
            total_completion_tokens,
            &mcp_tools_called,
            iteration + 1,
            usage_entries,
            gateway_costs,
            &prior,
            &preceding_messages,
            separate_assistant_messages,
        )));
    }
}

/// Await the parallel guardrail check: tools may run and output may reach
/// the client only once it allowed the request.
pub(crate) async fn await_guardrail_gate(
    gate: Option<crate::manager::GuardrailGate>,
) -> Result<(), McpViaLlmError> {
    match gate {
        Some(gate) => guardrail_verdict(gate.await),
        None => Ok(()),
    }
}

/// The guardrail gate's outcome as an orchestrator result.
pub(crate) fn guardrail_verdict(
    verdict: Result<Result<(), String>, tokio::task::JoinError>,
) -> Result<(), McpViaLlmError> {
    verdict
        .map_err(|e| McpViaLlmError::Gateway(format!("Guardrail task panicked: {}", e)))?
        .map_err(McpViaLlmError::GuardrailDenied)
}

/// The text a chat completions client gets for the turn's final message
/// when earlier assistant messages of the loop are folded into it (`None`
/// when Responses reports them apart, or there are none).
fn joined_reply(
    separate_assistant_messages: bool,
    preceding_messages: &[String],
    final_message: &ChatMessage,
) -> Option<String> {
    if separate_assistant_messages || preceding_messages.is_empty() {
        return None;
    }
    // Content parts (images) cannot be joined to text; keep them as sent.
    let ChatMessageContent::Text(final_text) = &final_message.content else {
        return None;
    };
    Some(crate::session::join_message_texts(
        preceding_messages
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(final_text.as_str())),
    ))
}

/// Keep the text of an assistant message that ended in gateway-executed
/// tool calls, so it can be reported as a message of its own.
fn record_preceding_message(preceding: &mut Vec<String>, message: &ChatMessage) {
    let text = message.content.as_text();
    if !text.is_empty() {
        preceding.push(text);
    }
}

impl PriorTurnTotals {
    /// These totals followed by `iterations` more LLM calls.
    pub(crate) fn then(
        &self,
        iterations: u32,
        prompt_tokens: u64,
        completion_tokens: u64,
        mcp_tools_called: &[String],
        usage_entries: &[lr_providers::TokenUsage],
    ) -> PriorTurnTotals {
        PriorTurnTotals {
            iterations: self.iterations + iterations,
            prompt_tokens: self.prompt_tokens + prompt_tokens,
            completion_tokens: self.completion_tokens + completion_tokens,
            mcp_tools_called: self
                .mcp_tools_called
                .iter()
                .chain(mcp_tools_called)
                .cloned()
                .collect(),
            usage_entries: self
                .usage_entries
                .iter()
                .chain(usage_entries)
                .cloned()
                .collect(),
        }
    }
}

/// Resume an agentic loop after mixed tool execution completes.
///
/// Called when the client returns tool results for client tools while
/// MCP tool results are available from the background execution.
///
/// `incoming_request` is the client's new request (containing tool results).
/// We use it as the base for model/temperature/etc. and replace the messages
/// with our reconstructed history. `guardrail_gate` is the check of that
/// request: the client's tool results are new in it.
pub async fn resume_after_mixed(
    gateway: Arc<McpGateway>,
    router: &Router,
    client: &Client,
    session: Arc<RwLock<McpViaLlmSession>>,
    mut pending: PendingMixedExecution,
    incoming_request: CompletionRequest,
    client_tool_results: Vec<ChatMessage>,
    config: &McpViaLlmConfig,
    allowed_servers: Vec<String>,
    guardrail_gate: Option<crate::manager::GuardrailGate>,
    context_management_config: &lr_config::ContextManagementConfig,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    monitor: TurnMonitor,
    separate_assistant_messages: bool,
) -> Result<OrchestratorResult, McpViaLlmError> {
    // Await all MCP background tasks
    // Keep their handles owned by pending so cancellation of this resume
    // request still aborts unfinished tools via PendingMixedExecution::drop.
    let mut mcp_results: Vec<(String, Result<String, String>)> = Vec::new();
    for handle in &mut pending.mcp_handles {
        match handle.await {
            Ok(result) => mcp_results.push(result),
            Err(e) => {
                tracing::error!("MCP via LLM: background task panicked: {}", e);
                mcp_results.push(("unknown".to_string(), Err(format!("Task panicked: {}", e))));
            }
        }
    }

    tracing::info!(
        "MCP via LLM: resuming after mixed execution — {} MCP results, {} client results",
        mcp_results.len(),
        client_tool_results.len()
    );

    // Reconstruct the full message history:
    // 1. Messages before the mixed call
    // 2. The full assistant message (with ALL tool calls)
    // 3. All tool results (MCP + client) in original order
    // 4. What else the client sent with its results
    let full_assistant_message = std::mem::replace(
        &mut pending.full_assistant_message,
        ChatMessage {
            annotations: None,
            role: String::new(),
            content: ChatMessageContent::Text(String::new()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        },
    );
    let mut messages = std::mem::take(&mut pending.messages_before_mixed);
    // The loop below adds the gateway's instructions again.
    if let Some(instructions) = session.read().gateway_instructions.clone() {
        messages.retain(|m| !(m.role == "system" && m.content.as_text() == instructions));
    }
    messages.push(full_assistant_message.clone());

    // Get context-mode state for client tool indexing (if available)
    let cm_state_for_indexing = {
        let gw_session_key = session.read().gateway_session_key.clone();
        if let Some(gw_session) = gateway.get_session(&gw_session_key) {
            let gw_read = gw_session.read().await;
            gw_read
                .virtual_server_state
                .get("_context_mode")
                .and_then(|s| {
                    s.as_any()
                        .downcast_ref::<lr_mcp::gateway::context_mode::ContextModeSessionState>()
                        .map(|cm| {
                            (
                                // Catalog compression alone does not index responses
                                cm.response_indexing_enabled,
                                cm.store.clone(),
                                cm.response_threshold_bytes,
                                cm.search_tool_name.clone(),
                                cm.read_tool_name.clone(),
                            )
                        })
                })
        } else {
            None
        }
    };

    // Add tool results in the order of the original tool_calls
    if let Some(ref tool_calls) = full_assistant_message.tool_calls {
        for tc in tool_calls {
            // Check if this is an MCP result
            if let Some((_id, ref result)) = mcp_results.iter().find(|(id, _)| id == &tc.id) {
                let content = match result {
                    Ok(c) => c.clone(),
                    Err(e) => format!("Error executing tool '{}': {}", tc.function.name, e),
                };
                messages.push(ChatMessage {
                    annotations: None,
                    role: "tool".to_string(),
                    content: ChatMessageContent::Text(content),
                    tool_calls: None,
                    tool_call_id: Some(tc.id.clone()),
                    name: None,
                    reasoning_content: None,
                });
            } else if let Some(client_result) = client_tool_results
                .iter()
                .find(|m| m.tool_call_id.as_ref() == Some(&tc.id))
            {
                // Check if we should index this client tool result
                let mut result_to_push = client_result.clone();
                if let Some((cm_enabled, ref store, threshold, ref search_name, ref read_name)) =
                    cm_state_for_indexing
                {
                    if cm_enabled
                        && client.is_client_tool_indexing_eligible(
                            &tc.function.name,
                            context_management_config,
                        )
                    {
                        if let ChatMessageContent::Text(ref text) = client_result.content {
                            if let Some(compressed) =
                                lr_mcp::gateway::context_mode::compress_client_tool_response(
                                    store,
                                    &tc.function.name,
                                    text,
                                    threshold,
                                    lr_mcp::gateway::context_mode::ToolNames {
                                        search: search_name,
                                        read: read_name,
                                    },
                                )
                            {
                                result_to_push = ChatMessage {
                                    annotations: None,
                                    content: ChatMessageContent::Text(compressed),
                                    ..client_result.clone()
                                };
                            }
                        }
                    }
                }
                messages.push(result_to_push);
            } else {
                // Missing result — add error placeholder and log warning
                tracing::warn!(
                    "MCP via LLM: no result received for tool call '{}' (tool: '{}') during resume",
                    tc.id,
                    tc.function.name
                );
                messages.push(ChatMessage {
                    annotations: None,
                    role: "tool".to_string(),
                    content: ChatMessageContent::Text(format!(
                        "Error: no result received for tool call '{}' (tool: '{}')",
                        tc.id, tc.function.name
                    )),
                    tool_calls: None,
                    tool_call_id: Some(tc.id.clone()),
                    name: None,
                    reasoning_content: None,
                });
            }
        }
    }

    messages.extend(messages_beside_results(
        &incoming_request.messages,
        &pending.client_tool_call_ids,
    ));

    // Store the reconstructed history
    {
        let mut s = session.write();
        let request_anchor = s.client_message_hashes.last().copied();
        s.history.set_running_turn(messages.clone(), request_anchor);
    }

    // Use the incoming request as base (preserves model, temperature, etc.)
    // and replace messages with our reconstructed history
    let mut request = incoming_request;
    request.messages = messages;
    // Tools will be re-injected by the orchestrator

    // Continue the agentic loop with the reconstructed history, from the
    // totals of the iterations before the mixed call.
    let prior = std::mem::take(&mut pending.prior);
    run_agentic_loop(
        gateway,
        router,
        client,
        session,
        request,
        config,
        allowed_servers,
        guardrail_gate,
        prior,
        memory_service,
        None, // no transformed request callback on resume
        monitor,
        separate_assistant_messages,
    )
    .await
}

/// Drop the upstream's native Responses object from a response the loop
/// rebuilt: it describes one upstream call (with the gateway's calls), not
/// the turn the client gets.
fn strip_native_response(response: &mut CompletionResponse) {
    if let Some(extensions) = response.extensions.as_mut() {
        extensions.remove(lr_providers::openai_responses::NATIVE_RESPONSES_API_EXT_KEY);
        if extensions.is_empty() {
            response.extensions = None;
        }
    }
}

/// Prepare the last LLM call of a loop: without tools, and told to answer with
/// what there is. `timed_out`: it is the last one because the time is up.
pub(crate) fn force_text_answer(request: &mut CompletionRequest, timed_out: bool) {
    let used_up = if timed_out {
        "The time for tool calls is up."
    } else {
        "You have used all available tool call iterations."
    };
    request.tools = None;
    request.tool_choice = None;
    request.messages.push(ChatMessage {
        annotations: None,
        role: "system".to_string(),
        content: ChatMessageContent::Text(format!(
            "{used_up} You cannot call any more tools. \
             Respond to the user now with the information you have gathered so far. \
             If you were unable to fully complete the task, explain what you found and what remains."
        )),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
    });
}

/// Let the model answer once a gateway tool it was made to call has run:
/// drop a `tool_choice` that names a gateway tool, or that requires a call
/// when the client offered no tools. A choice that asks for one of the
/// client's own tools stays until the model calls one.
pub(crate) fn release_satisfied_tool_choice(
    request: &mut CompletionRequest,
    mcp_tool_names: &HashSet<String>,
    client_tool_names: &HashSet<String>,
) {
    let satisfied = match &request.tool_choice {
        Some(ToolChoice::Auto(mode)) => {
            mode == "required" && client_tool_names.is_subset(mcp_tool_names)
        }
        Some(ToolChoice::Specific { function, .. }) => mcp_tool_names.contains(&function.name),
        None => false,
    };
    if satisfied {
        request.tool_choice = None;
    }
}

/// Whether the conversation stands at the results of gateway tools, as it does
/// when a turn that failed after running them is sent again.
pub(crate) fn ends_with_gateway_results(
    messages: &[ChatMessage],
    mcp_tool_names: &HashSet<String>,
) -> bool {
    messages.last().is_some_and(|last| last.role == "tool")
        && messages
            .iter()
            .rfind(|m| m.role == "assistant")
            .and_then(|m| m.tool_calls.as_ref())
            .is_some_and(|calls| {
                calls
                    .iter()
                    .any(|call| mcp_tool_names.contains(&call.function.name))
            })
}

/// Record the turn's exchange in the client's memory, in the background.
pub(crate) fn record_in_memory(
    memory_service: Option<&Arc<lr_memory::MemoryService>>,
    session: &RwLock<McpViaLlmSession>,
    messages: &[ChatMessage],
    assistant_text: String,
) {
    let Some(svc) = memory_service else {
        return;
    };
    let target = session.read().transcript_target();
    let Some((path, memory_folder)) = target else {
        return;
    };
    let user_text = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    if user_text.is_empty() || assistant_text.is_empty() {
        return;
    }
    let svc = svc.clone();
    lr_types::spawn_traced(async move {
        svc.record_exchange(&memory_folder, &path, &user_text, &assistant_text)
            .await;
    });
}

/// Run the gateway's calls of a mixed response in the background, while the
/// client runs its own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_gateway_calls(
    gateway: &Arc<McpGateway>,
    calls: &[&ToolCall],
    mcp_tool_names: &HashSet<String>,
    prompts: &[McpPrompt],
    roots: &[Root],
    allowed_servers: &[String],
    permissions: &GatewayPermissions,
    mcp_tools_called: &mut Vec<String>,
) -> Vec<tokio::task::JoinHandle<(String, Result<String, String>)>> {
    calls
        .iter()
        .map(|call| {
            let id = call.id.clone();
            let name = call.function.name.clone();
            // A name the model made up
            if !mcp_tool_names.contains(&name) {
                let error = format!("Error: tool '{}' does not exist", name);
                return lr_types::spawn_traced(async move { (id, Err(error)) });
            }
            mcp_tools_called.push(name.clone());
            let arguments: Value = match serde_json::from_str(&call.function.arguments) {
                Ok(arguments) => arguments,
                Err(e) => {
                    tracing::warn!(
                        "MCP via LLM: malformed arguments for tool '{}': {}",
                        name,
                        e
                    );
                    // The model gets the parse error and can try again
                    let error = format!(
                        "Error: invalid JSON arguments for tool '{}': {}. Raw: {}",
                        name, e, call.function.arguments
                    );
                    return lr_types::spawn_traced(async move { (id, Err(error)) });
                }
            };
            let gateway = gateway.clone();
            let prompts = prompts.to_vec();
            let roots = roots.to_vec();
            let allowed_servers = allowed_servers.to_vec();
            let permissions = permissions.clone();
            lr_types::spawn_traced(async move {
                let result = if name == RESOURCE_READ_TOOL_NAME {
                    let resource = arguments.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    execute_resource_read_background(
                        &gateway,
                        &permissions.client_id,
                        allowed_servers,
                        roots,
                        &permissions,
                        resource,
                    )
                    .await
                } else if name == PROMPT_READ_TOOL_NAME {
                    Ok(execute_prompt_read_background(
                        &gateway,
                        &permissions.client_id,
                        allowed_servers,
                        roots,
                        &permissions,
                        &arguments,
                        &prompts,
                    )
                    .await)
                } else {
                    execute_mcp_tool_background(
                        &gateway,
                        &permissions.client_id,
                        allowed_servers,
                        roots,
                        &permissions,
                        &name,
                        arguments,
                    )
                    .await
                };
                (id, result)
            })
        })
        .collect()
}

/// Execute an MCP tool call in the background via the gateway.
///
/// Uses `handle_request_with_skills` so virtual servers (skills, coding agents,
/// marketplace, context-mode) are properly dispatched and firewall popups work.
pub async fn execute_mcp_tool_background(
    gateway: &McpGateway,
    client_id: &str,
    allowed_servers: Vec<String>,
    roots: Vec<Root>,
    permissions: &GatewayPermissions,
    tool_name: &str,
    arguments: Value,
) -> Result<String, String> {
    use lr_mcp::protocol::JsonRpcRequest;

    let request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "tools/call".to_string(),
        params: Some(json!({
            "name": tool_name,
            "arguments": arguments
        })),
    };

    let call = gateway.handle_request_with_skills(
        client_id,
        Some(&permissions.session_key),
        allowed_servers,
        roots,
        permissions.mcp_permissions.clone(),
        permissions.skills_permissions.clone(),
        permissions.client_name.clone(),
        permissions.marketplace_permission.clone(),
        permissions.coding_agent_permission.clone(),
        permissions.coding_agent_type,
        permissions.context_management_overrides.clone(),
        permissions.mcp_sampling_permission.clone(),
        permissions.mcp_elicitation_permission.clone(),
        permissions.memory_enabled,
        permissions.memory_folder.clone(),
        permissions.client_mode,
        lr_config::ClientPushSettings::default(),
        request,
        None, // monitor_session_id
    );
    let response = until_deadline(permissions, call)
        .await?
        .map_err(|e| format!("tools/call '{}' failed: {}", tool_name, e))?;

    if let Some(error) = response.error {
        return Err(format!(
            "tools/call '{}' error: {}",
            tool_name, error.message
        ));
    }

    let result = response.result.unwrap_or(json!({}));

    // Extract text content from MCP tool result
    if let Some(content) = result.get("content") {
        if let Some(arr) = content.as_array() {
            let texts: Vec<String> = arr
                .iter()
                .filter_map(|c| {
                    if c.get("type").and_then(|t| t.as_str()) == Some("text") {
                        c.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .collect();

            if texts.len() == 1 {
                return Ok(texts.into_iter().next().unwrap());
            } else if !texts.is_empty() {
                return Ok(texts.join("\n"));
            }
        }
    }

    Ok(content_to_string(&result))
}

/// Inject MCP tools into the request's tools array
pub(crate) fn inject_mcp_tools(request: &mut CompletionRequest, mcp_tools: &[McpTool]) {
    let provider_tools: Vec<lr_providers::Tool> = mcp_tools
        .iter()
        .map(|t| lr_providers::Tool {
            tool_type: "function".to_string(),
            function: lr_providers::FunctionDefinition {
                name: t.name.clone(),
                description: t.description.clone(),
                parameters: t.input_schema.clone(),
                strict: None,
            },
        })
        .collect();

    // Merge: MCP tools take precedence on name conflicts
    let mcp_names: HashSet<&str> = mcp_tools.iter().map(|t| t.name.as_str()).collect();

    match &mut request.tools {
        Some(existing) => {
            // Remove client tools that conflict with MCP tool names
            let before = existing.len();
            existing.retain(|t| !mcp_names.contains(t.function.name.as_str()));
            let shadowed = before - existing.len();
            if shadowed > 0 {
                tracing::warn!(
                    "MCP via LLM: shadowed {} client tools with MCP tools of the same name",
                    shadowed
                );
            }
            existing.extend(provider_tools);
        }
        None => {
            request.tools = Some(provider_tools);
        }
    }
}

/// The names of the tools the gateway answers for: those of the MCP servers,
/// `ResourceRead`, and `PromptRead` when there are prompts.
pub(crate) fn gateway_tool_names(mcp_tools: &[McpTool], prompts: &[McpPrompt]) -> HashSet<String> {
    mcp_tools
        .iter()
        .map(|t| t.name.as_str())
        .chain([RESOURCE_READ_TOOL_NAME])
        .chain((!prompts.is_empty()).then_some(PROMPT_READ_TOOL_NAME))
        .map(str::to_string)
        .collect()
}

/// Re-inject MCP tools after a tool set change (e.g., marketplace install).
///
/// Removes the gateway's old tools (`old_mcp_names`) from the request and injects
/// the new set, preserving any client-provided tools.
pub(crate) fn refresh_mcp_tools_in_request(
    request: &mut CompletionRequest,
    old_mcp_names: &HashSet<String>,
    new_mcp_tools: &[McpTool],
    prompts: &[McpPrompt],
) {
    if let Some(ref mut tools) = request.tools {
        tools.retain(|t| !old_mcp_names.contains(&t.function.name));
    }
    // Re-inject the refreshed MCP tools (includes any newly installed server's tools)
    inject_mcp_tools(request, new_mcp_tools);
    inject_resource_read_tool(request);
    if !prompts.is_empty() {
        inject_prompt_read_tool(request, prompts);
    }
}

/// Build the final response with aggregated usage and metadata.
///
/// `usage` covers this request's LLM calls: the calls made before a mixed
/// tool call were reported (and billed) on the request that returned the
/// client's tools. The `mcp_via_llm` extension and `request_usage_entries`
/// describe the whole tool loop, `prior` included.
pub(crate) fn build_final_response(
    mut response: CompletionResponse,
    total_prompt_tokens: u64,
    total_completion_tokens: u64,
    mcp_tools_called: &[String],
    iterations: u32,
    usage_entries: Vec<lr_providers::TokenUsage>,
    gateway_costs: Vec<Option<f64>>,
    prior: &PriorTurnTotals,
    preceding_messages: &[String],
    separate_assistant_messages: bool,
) -> CompletionResponse {
    // The last upstream call's cost must never masquerade as the full turn cost.
    if let Some(attribution) = response
        .extensions
        .as_mut()
        .and_then(|e| e.get_mut(lr_providers::gateway::EXTENSION))
    {
        let total = if !gateway_costs.is_empty() {
            gateway_costs
                .iter()
                .copied()
                .collect::<Option<Vec<_>>>()
                .map(|costs| costs.iter().sum::<f64>())
                .filter(|v| v.is_finite())
        } else {
            None
        };
        attribution["cost_scope"] = serde_json::json!("request_total");
        attribution["cost_usd"] = json!(total);
        attribution["cost_source"] = json!(if total.is_some() {
            "reported"
        } else {
            "unknown"
        });
    }
    // Aggregate usage across this request's iterations, the token
    // breakdowns (cached, reasoning) included: they are parts of the summed
    // totals and must not be the last call's alone.
    response.usage.prompt_tokens = total_prompt_tokens as u32;
    response.usage.completion_tokens = total_completion_tokens as u32;
    response.usage.total_tokens = (total_prompt_tokens + total_completion_tokens) as u32;
    if usage_entries.len() > 1 {
        let (prompt_details, completion_details) = summed_usage_details(&usage_entries);
        response.usage.prompt_tokens_details = prompt_details;
        response.usage.completion_tokens_details = completion_details;
    }

    let turn = prior.then(
        iterations,
        total_prompt_tokens,
        total_completion_tokens,
        mcp_tools_called,
        &usage_entries,
    );
    if !turn.mcp_tools_called.is_empty() || turn.iterations > 1 {
        strip_native_response(&mut response);
        let mut extensions = response.extensions.unwrap_or_default();
        extensions.insert(MCP_VIA_LLM_EXTENSION.to_string(), turn.extension());
        response.extensions = Some(extensions);
    }
    if !preceding_messages.is_empty() {
        if separate_assistant_messages {
            let mut extensions = response.extensions.unwrap_or_default();
            extensions.insert(
                PRECEDING_MESSAGES_EXTENSION.to_string(),
                json!(preceding_messages),
            );
            response.extensions = Some(extensions);
        } else if let Some(choice) = response.choices.first_mut() {
            // One chat message per choice: it holds the text of every
            // assistant message of the loop, as the streamed message does.
            if let Some(joined) = joined_reply(false, preceding_messages, &choice.message) {
                choice.message.content = ChatMessageContent::Text(joined);
            }
        }
    }

    // Only include per-iteration breakdown when there were multiple LLM calls
    if turn.usage_entries.len() > 1 {
        response.request_usage_entries = Some(turn.usage_entries);
    }

    response
}

/// The token breakdowns of several LLM calls, summed per field. A field no
/// call reported stays unreported.
fn summed_usage_details(
    entries: &[lr_providers::TokenUsage],
) -> (
    Option<lr_providers::PromptTokensDetails>,
    Option<lr_providers::CompletionTokensDetails>,
) {
    fn add(a: Option<u32>, b: Option<u32>) -> Option<u32> {
        match (a, b) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
        }
    }
    let mut prompt: Option<lr_providers::PromptTokensDetails> = None;
    let mut completion: Option<lr_providers::CompletionTokensDetails> = None;
    for entry in entries {
        if let Some(d) = &entry.prompt_tokens_details {
            let sum = prompt.get_or_insert(lr_providers::PromptTokensDetails {
                anthropic_cache_creation_1h_tokens: None,
                cached_tokens: None,
                cache_creation_tokens: None,
                cache_read_tokens: None,
            });
            sum.anthropic_cache_creation_1h_tokens = add(
                sum.anthropic_cache_creation_1h_tokens,
                d.anthropic_cache_creation_1h_tokens,
            );
            sum.cached_tokens = add(sum.cached_tokens, d.cached_tokens);
            sum.cache_creation_tokens = add(sum.cache_creation_tokens, d.cache_creation_tokens);
            sum.cache_read_tokens = add(sum.cache_read_tokens, d.cache_read_tokens);
        }
        if let Some(d) = &entry.completion_tokens_details {
            let sum = completion.get_or_insert(lr_providers::CompletionTokensDetails {
                reasoning_tokens: None,
                thinking_tokens: None,
                audio_tokens: None,
            });
            sum.reasoning_tokens = add(sum.reasoning_tokens, d.reasoning_tokens);
            sum.thinking_tokens = add(sum.thinking_tokens, d.thinking_tokens);
            sum.audio_tokens = add(sum.audio_tokens, d.audio_tokens);
        }
    }
    (prompt, completion)
}

/// Response extension describing the tool loop of the turn.
pub const MCP_VIA_LLM_EXTENSION: &str = "mcp_via_llm";

/// Response extension holding, in order, the text of assistant messages
/// that ended in gateway-executed tool calls before the final message
/// (`TurnOptions::separate_assistant_messages`).
pub const PRECEDING_MESSAGES_EXTENSION: &str = "localrouter.mcp_via_llm.preceding_messages";

/// Chunk extension marking the end of an assistant message that is followed
/// by gateway-executed tool calls; the next text starts a new message
/// (`TurnOptions::separate_assistant_messages`).
pub const MESSAGE_BOUNDARY_EXTENSION: &str = "localrouter.mcp_via_llm.message_boundary";

impl PriorTurnTotals {
    /// The `mcp_via_llm` extension value for these totals.
    pub(crate) fn extension(&self) -> Value {
        json!({
            "iterations": self.iterations,
            "mcp_tools_called": self.mcp_tools_called,
            "total_prompt_tokens": self.prompt_tokens,
            "total_completion_tokens": self.completion_tokens,
        })
    }
}

/// Convert a serde_json Value to a string for tool result content
pub(crate) fn content_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The single ResourceRead tool name.
pub(crate) const RESOURCE_READ_TOOL_NAME: &str = "ResourceRead";

/// The single PromptRead tool name.
pub(crate) const PROMPT_READ_TOOL_NAME: &str = "PromptRead";

/// Inject a single `resource_read` tool into the request.
///
/// Resource names are listed in MCP server sections of the welcome message.
/// The LLM calls this tool with the name to fetch content.
pub(crate) fn inject_resource_read_tool(request: &mut CompletionRequest) {
    let tool = lr_providers::Tool {
        tool_type: "function".to_string(),
        function: lr_providers::FunctionDefinition {
            name: RESOURCE_READ_TOOL_NAME.to_string(),
            description: Some(
                "Read an MCP resource by name. Resource names are listed in MCP server \
                 sections of the welcome message. If resources are hidden due to compression, \
                 use IndexSearch to discover them."
                    .to_string(),
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Resource name"
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            strict: None,
        },
    };

    match &mut request.tools {
        Some(existing) => existing.push(tool),
        None => request.tools = Some(vec![tool]),
    }
}

/// Execute a resource_read call with fuzzy matching.
///
/// Tries exact match first, then fuzzy match against available resources
/// (lazily fetched on miss). Returns consistent error messages listing
/// available resource names.
async fn execute_resource_read(gw_client: &GatewayClient<'_>, name: &str) -> String {
    if name.is_empty() {
        return "Error: missing 'name' parameter".to_string();
    }

    // Try reading as an MCP resource first (by namespaced name)
    match gw_client.read_resource(name).await {
        Ok(content) => content,
        Err(failure) => {
            // Exact match failed — try fuzzy matching against available resources
            let resource_names = match gw_client.list_resources().await {
                Ok(names) => names,
                Err(e) => {
                    tracing::warn!(
                        "MCP via LLM: failed to list resources for fuzzy match: {}",
                        e
                    );
                    return format!("Resource '{}' not found.", name);
                }
            };

            let candidates: Vec<(usize, &str)> = resource_names
                .iter()
                .enumerate()
                .map(|(i, n)| (i, n.as_str()))
                .collect();

            match lr_types::fuzzy::find_best_match(name, &candidates) {
                Some((idx, match_kind)) => {
                    let resolved = &resource_names[idx];
                    if resolved == name {
                        // It exists, so it was refused or failed
                        return format!("Error reading resource '{name}': {failure}");
                    }
                    match gw_client.read_resource(resolved).await {
                        Ok(content) => {
                            if matches!(match_kind, lr_types::fuzzy::MatchKind::Exact) {
                                content
                            } else {
                                format!(
                                    "Note: No resource named '{}' was found. Reading resource '{}' instead.\n\n{}",
                                    name, resolved, content
                                )
                            }
                        }
                        Err(e) => format!("Error reading resource '{}': {}", resolved, e),
                    }
                }
                None => {
                    // No fuzzy match — list available resources
                    if resource_names.is_empty() {
                        format!("Resource '{}' not found. No resources are available.", name)
                    } else {
                        format!(
                            "Resource '{}' not found. Available resources: {}",
                            name,
                            resource_names.join(", ")
                        )
                    }
                }
            }
        }
    }
}

/// Inject a single `PromptRead` tool into the request.
///
/// Lists available prompt names in the `name` parameter description.
/// The tool is lazy — prompts are only fetched when the LLM calls it.
pub(crate) fn inject_prompt_read_tool(
    request: &mut CompletionRequest,
    prompts: &[crate::gateway_client::McpPrompt],
) {
    let name_desc = if prompts.is_empty() {
        "Prompt name".to_string()
    } else {
        let names: Vec<&str> = prompts.iter().map(|p| p.name.as_str()).collect();
        format!("Prompt name. Available: {}", names.join(", "))
    };

    let tool = lr_providers::Tool {
        tool_type: "function".to_string(),
        function: lr_providers::FunctionDefinition {
            name: PROMPT_READ_TOOL_NAME.to_string(),
            description: Some(
                "Get an MCP prompt by name. Prompt names and descriptions are listed \
                 in MCP server sections of the welcome message. If resources are hidden \
                 due to compression, use IndexSearch to discover them."
                    .to_string(),
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": name_desc
                    },
                    "arguments": {
                        "type": "object",
                        "description": "Optional arguments for parameterized prompts"
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            strict: None,
        },
    };

    match &mut request.tools {
        Some(existing) => existing.push(tool),
        None => request.tools = Some(vec![tool]),
    }
}

/// Execute a PromptRead tool call.
///
/// Serves as both documentation and execution:
/// - Fuzzy-matches the name against known prompts
/// - Validates arguments locally before making network calls
/// - Returns prompt content or helpful error messages
async fn execute_prompt_read(
    gw_client: &GatewayClient<'_>,
    arguments: &Value,
    prompts: &[crate::gateway_client::McpPrompt],
) -> String {
    let name = match arguments.get("name").and_then(|v| v.as_str()) {
        Some(n) => n,
        None => return "Error: missing required 'name' parameter".to_string(),
    };

    // Build candidates for fuzzy matching
    let candidates: Vec<(usize, &str)> = prompts
        .iter()
        .enumerate()
        .map(|(i, p)| (i, p.name.as_str()))
        .collect();

    let (matched_idx, match_kind) = match lr_types::fuzzy::find_best_match(name, &candidates) {
        Some(result) => result,
        None => {
            // No match found — list available prompts
            let available: Vec<&str> = prompts.iter().map(|p| p.name.as_str()).collect();
            return if available.is_empty() {
                format!("Prompt '{}' not found. No prompts are available.", name)
            } else {
                format!(
                    "Prompt '{}' not found. Available prompts: {}",
                    name,
                    available.join(", ")
                )
            };
        }
    };

    let prompt = &prompts[matched_idx];
    let resolved_name = &prompt.name;

    // Build correction note for fuzzy matches
    let correction_note = if !matches!(match_kind, lr_types::fuzzy::MatchKind::Exact) {
        Some(format!(
            "Note: No prompt named '{}' was found. Showing prompt '{}' instead.\n\n",
            name, resolved_name
        ))
    } else {
        None
    };

    // If prompt has arguments, validate them locally before making network call
    if !prompt.arguments.is_empty() {
        let provided_args = arguments
            .get("arguments")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        // Check required arguments are present
        let missing_required: Vec<&str> = prompt
            .arguments
            .iter()
            .filter(|a| a.required && !provided_args.contains_key(&a.name))
            .map(|a| a.name.as_str())
            .collect();

        let has_any_required = prompt.arguments.iter().any(|a| a.required);
        if !missing_required.is_empty() || (has_any_required && provided_args.is_empty()) {
            // Return argument documentation
            let mut doc = format!("Prompt '{}' requires arguments:\n", resolved_name);
            for arg in &prompt.arguments {
                let req = if arg.required { " (required)" } else { "" };
                let desc = arg.description.as_deref().unwrap_or("No description");
                doc.push_str(&format!("- {}{}: {}\n", arg.name, req, desc));
            }
            doc.push_str(&format!(
                "\nCall PromptRead(name=\"{}\", arguments={{...}})",
                resolved_name
            ));
            return doc;
        }

        // Arguments provided — fetch the prompt
        let args_value = Value::Object(provided_args);
        match gw_client.get_prompt(resolved_name, args_value).await {
            Ok(messages) => {
                let content = format_prompt_messages(&messages);
                match correction_note {
                    Some(note) => format!("{}{}", note, content),
                    None => content,
                }
            }
            Err(e) => format!("Error getting prompt '{}': {}", resolved_name, e),
        }
    } else {
        // No-arg prompt — fetch directly
        match gw_client.get_prompt(resolved_name, json!({})).await {
            Ok(messages) => {
                let content = format_prompt_messages(&messages);
                match correction_note {
                    Some(note) => format!("{}{}", note, content),
                    None => content,
                }
            }
            Err(e) => format!("Error getting prompt '{}': {}", resolved_name, e),
        }
    }
}

/// Format prompt messages as readable text.
fn format_prompt_messages(messages: &[Value]) -> String {
    messages
        .iter()
        .filter_map(|m| {
            let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("system");
            let text = m
                .get("content")
                .and_then(|c| {
                    // Content can be string or { type: "text", text: "..." }
                    c.as_str().map(|s| s.to_string()).or_else(|| {
                        c.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    })
                })
                .unwrap_or_default();
            if text.is_empty() {
                None
            } else {
                Some(format!("[{}]: {}", role, text))
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Inject the unified MCP gateway instructions as a system message.
/// Placed after all existing system messages but before the first non-system message.
pub(crate) fn inject_server_instructions(request: &mut CompletionRequest, instructions: &str) {
    let insert_idx = request
        .messages
        .iter()
        .position(|m| m.role != "system")
        .unwrap_or(request.messages.len());

    request.messages.insert(
        insert_idx,
        ChatMessage {
            annotations: None,
            role: "system".to_string(),
            content: ChatMessageContent::Text(instructions.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        },
    );
}

pub(crate) fn turn_fallback_metadata(
    router: &Router,
    client_id: &str,
    request: &CompletionRequest,
) -> serde_json::Value {
    match router.turn_deadline_error(client_id, request) {
        lr_types::AppError::RoutingFailure { explanation, .. }
        | lr_types::AppError::RoutingExhausted { explanation, .. } => *explanation,
        _ => serde_json::json!({"candidate_models":[],"attempts":[],"total_attempts":0}),
    }
}
pub(crate) async fn run_with_turn_budget<F, T>(
    turn: Arc<lr_router::adaptive::TurnBudget>,
    fallback: serde_json::Value,
    future: F,
) -> Result<T, McpViaLlmError>
where
    F: std::future::Future<Output = Result<T, McpViaLlmError>>,
{
    let deadline = turn.deadline();
    let result = lr_router::adaptive::within_turn(turn.clone(), async move {
        if let Some(deadline) = deadline {
            if tokio::time::Instant::now() >= deadline {
                return Err(McpViaLlmError::Router(
                    lr_types::AppError::RoutingDeadlineExceeded { scope: "total" },
                ));
            }
            let result = tokio::time::timeout_at(deadline, future).await;
            if tokio::time::Instant::now() >= deadline {
                Err(McpViaLlmError::Router(
                    lr_types::AppError::RoutingDeadlineExceeded { scope: "total" },
                ))
            } else {
                result.unwrap_or_else(|_| {
                    Err(McpViaLlmError::Router(
                        lr_types::AppError::RoutingDeadlineExceeded { scope: "total" },
                    ))
                })
            }
        } else {
            future.await
        }
    })
    .await;
    match result {
        Err(McpViaLlmError::Router(error)) => {
            Err(McpViaLlmError::Router(turn.annotate_error(error, fallback)))
        }
        result => result,
    }
}
/// The time left until the routing deadline; `None` when there is none.
fn time_to_deadline(
    permissions: &GatewayPermissions,
) -> Result<Option<std::time::Duration>, String> {
    let Some(deadline) = permissions.deadline else {
        return Ok(None);
    };
    deadline
        .checked_duration_since(tokio::time::Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .map(Some)
        .ok_or_else(|| "Routing deadline exceeded before tool execution".into())
}

/// Wait for a gateway request of the tool loop. Only the routing deadline, when
/// there is one, cuts it short: a tool may run long, and a call or a read may
/// wait for the user's approval. The gateway has its own limits.
pub(crate) async fn until_deadline<F: std::future::Future>(
    permissions: &GatewayPermissions,
    call: F,
) -> Result<F::Output, String> {
    match time_to_deadline(permissions)? {
        Some(remaining) => tokio::time::timeout(remaining, call)
            .await
            .map_err(|_| "Routing deadline exceeded during tool execution".into()),
        None => Ok(call.await),
    }
}

#[cfg(test)]
mod turn_budget_tests {
    use super::*;
    #[tokio::test]
    async fn expired_turn_stops_before_tools_and_preserves_routing_metadata() {
        let turn = lr_router::adaptive::TurnBudget::new(
            &lr_config::AdaptiveRoutingConfig {
                total_timeout_ms: Some(100),
                ..Default::default()
            },
            150,
        );
        let result: Result<(), McpViaLlmError> =
            run_with_turn_budget(turn, json!({"selected_route":"test"}), async {
                panic!("expired turn started work");
            })
            .await;
        let Err(McpViaLlmError::Router(lr_types::AppError::RoutingFailure { explanation, .. })) =
            result
        else {
            panic!("missing structured failure")
        };
        assert_eq!(explanation["scope"], "mcp_turn");
        assert_eq!(explanation["selected_route"], "test");
        assert_eq!(explanation["inference_dispatches"], 0);
    }
    #[tokio::test]
    async fn tool_permission_context_keeps_deadline_outside_task_local_scope() {
        let turn = lr_router::adaptive::TurnBudget::new(
            &lr_config::AdaptiveRoutingConfig {
                total_timeout_ms: Some(100),
                ..Default::default()
            },
            150,
        );
        let client = Client::new_with_strategy("test".into(), "default".into());
        let permissions = lr_router::adaptive::within_turn(turn, async {
            GatewayPermissions::from_client_and_session(&client, "session".into())
        })
        .await;
        let expired = until_deadline(&permissions, async { panic!("expired turn ran a tool") });
        assert!(expired.await.is_err());

        tokio::time::pause();
        let mut limited = permissions;
        limited.deadline =
            Some(tokio::time::Instant::now() + std::time::Duration::from_millis(100));
        assert!(until_deadline(&limited, std::future::pending::<()>())
            .await
            .is_err());
        limited.deadline = None;
        let hours = std::time::Duration::from_secs(3 * 60 * 60);
        until_deadline(&limited, tokio::time::sleep(hours))
            .await
            .expect("without a deadline it runs as long as the gateway lets it");
    }

    fn usage(prompt: u32, cached: Option<u32>, reasoning: Option<u32>) -> lr_providers::TokenUsage {
        lr_providers::TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: 5,
            total_tokens: prompt + 5,
            prompt_tokens_details: cached.map(|c| lr_providers::PromptTokensDetails {
                anthropic_cache_creation_1h_tokens: None,
                cached_tokens: Some(c),
                cache_creation_tokens: None,
                cache_read_tokens: None,
            }),
            completion_tokens_details: reasoning.map(|r| lr_providers::CompletionTokensDetails {
                reasoning_tokens: Some(r),
                thinking_tokens: None,
                audio_tokens: None,
            }),
        }
    }

    fn final_response(text: &str, usage: lr_providers::TokenUsage) -> CompletionResponse {
        CompletionResponse {
            id: "r".into(),
            object: "chat.completion".into(),
            created: 0,
            model: "m".into(),
            provider: "p".into(),
            choices: vec![lr_providers::CompletionChoice {
                index: 0,
                message: ChatMessage {
                    annotations: None,
                    role: "assistant".into(),
                    content: ChatMessageContent::Text(text.into()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
                finish_reason: Some("stop".into()),
                logprobs: None,
            }],
            usage,
            system_fingerprint: None,
            service_tier: None,
            extensions: None,
            routellm_win_rate: None,
            request_usage_entries: None,
        }
    }

    /// The loop's usage breakdowns are summed like its totals, not the last
    /// call's alone.
    #[test]
    fn final_usage_sums_the_breakdowns_of_every_call() {
        let entries = vec![usage(100, Some(80), Some(7)), usage(150, Some(120), None)];
        let response = build_final_response(
            final_response("done", entries[1].clone()),
            250,
            10,
            &[],
            2,
            entries,
            Vec::new(),
            &PriorTurnTotals::default(),
            &[],
            false,
        );
        let details = response.usage.prompt_tokens_details.unwrap();
        assert_eq!(details.cached_tokens, Some(200));
        assert_eq!(details.cache_read_tokens, None, "never reported");
        assert_eq!(
            response
                .usage
                .completion_tokens_details
                .unwrap()
                .reasoning_tokens,
            Some(7)
        );
        assert_eq!(response.usage.prompt_tokens, 250);
    }

    /// Chat completions folds the loop's earlier messages into the final
    /// one; Responses gets them apart, as an extension.
    #[test]
    fn earlier_messages_are_joined_for_chat_and_listed_for_responses() {
        let preceding = vec!["Let me look.".to_string()];
        let build = |separate| {
            build_final_response(
                final_response("It says 42", usage(10, None, None)),
                10,
                5,
                &[],
                2,
                vec![usage(10, None, None)],
                Vec::new(),
                &PriorTurnTotals::default(),
                &preceding,
                separate,
            )
        };
        let chat = build(false);
        assert_eq!(
            chat.choices[0].message.content.as_text(),
            "Let me look.\n\nIt says 42"
        );
        assert!(chat
            .extensions
            .as_ref()
            .is_none_or(|e| !e.contains_key(PRECEDING_MESSAGES_EXTENSION)));
        let responses = build(true);
        assert_eq!(responses.choices[0].message.content.as_text(), "It says 42");
        assert_eq!(
            responses.extensions.unwrap()[PRECEDING_MESSAGES_EXTENSION],
            json!(["Let me look."])
        );
    }

    /// The upstream's native Responses object describes one call: a loop
    /// that ran the gateway's tools reports its own turn instead; a single
    /// plain call keeps it.
    #[test]
    fn native_response_object_is_dropped_once_the_loop_ran_tools() {
        let key = lr_providers::openai_responses::NATIVE_RESPONSES_API_EXT_KEY;
        let native = |text| {
            let mut response = final_response(text, usage(10, None, None));
            response.extensions = Some([(key.to_string(), json!({"output": []}))].into());
            response
        };
        let build = |iterations, tools: &[String]| {
            build_final_response(
                native("done"),
                10,
                5,
                tools,
                iterations,
                vec![usage(10, None, None)],
                Vec::new(),
                &PriorTurnTotals::default(),
                &[],
                true,
            )
        };
        let plain = build(1, &[]);
        assert!(plain.extensions.unwrap().contains_key(key));
        let looped = build(2, &["fs__read".to_string()]);
        let extensions = looped.extensions.unwrap();
        assert!(!extensions.contains_key(key));
        assert!(extensions.contains_key(MCP_VIA_LLM_EXTENSION));
    }
}
