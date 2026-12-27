//! Multi-segment streaming orchestrator
//!
//! Streams all agentic loop iterations through a single SSE connection.
//! Between iterations (during tool execution), the stream pauses naturally
//! and SSE keepalive prevents timeout. Intermediate `finish_reason: "tool_calls"`
//! events are suppressed when all tools are MCP-only.

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use dashmap::DashMap;
use futures::StreamExt;
use parking_lot::RwLock;
use serde_json::{json, Value};

use lr_config::{Client, McpViaLlmConfig};
use lr_mcp::McpGateway;
use lr_providers::{
    ChatMessage, ChatMessageContent, ChunkChoice, ChunkDelta, CompletionChunk, CompletionRequest,
    FunctionCall, FunctionCallDelta, ToolCall, ToolCallDelta,
};
use lr_router::Router;
use lr_types::AppResult;

use crate::gateway_client::GatewayClient;
use crate::manager::McpViaLlmError;
use crate::orchestrator::{self, TurnMonitor};
use crate::session::{McpViaLlmSession, PendingMixedExecution, PriorTurnTotals};

/// How a streamed turn is shaped for the endpoint that asked for it.
#[derive(Debug, Clone, Default)]
pub(crate) struct StreamOptions {
    /// `TurnOptions::withhold_tool_call_deltas`
    pub withhold_tool_call_deltas: bool,
    /// `TurnOptions::separate_assistant_messages`
    pub separate_assistant_messages: bool,
    /// `TurnOptions::session_key`, stamped on the session once the turn's
    /// last chunk has been delivered
    pub session_key: Option<String>,
    /// `TurnOptions::persist_pending`
    pub persist_pending: Option<crate::session::PendingPersistence>,
}

/// Run the agentic loop with multi-segment streaming.
///
/// Returns a stream of `CompletionChunk`s that the caller wraps in SSE.
/// Multiple LLM iterations are streamed through the same connection,
/// with intermediate tool_calls finish reasons suppressed.
pub async fn run_agentic_loop_streaming(
    gateway: Arc<McpGateway>,
    router: Arc<Router>,
    client: &Client,
    session: Arc<RwLock<McpViaLlmSession>>,
    request: CompletionRequest,
    config: &McpViaLlmConfig,
    allowed_servers: Vec<String>,
    pending_executions: Arc<DashMap<String, PendingMixedExecution>>,
    guardrail_gate: Option<crate::manager::GuardrailGate>,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    on_transformed_request: orchestrator::TransformedRequestCallback,
    monitor: TurnMonitor,
    options: StreamOptions,
) -> Result<Pin<Box<dyn futures::Stream<Item = AppResult<CompletionChunk>> + Send>>, McpViaLlmError>
{
    let turn = router.auto_turn_budget(&client.id, &request);
    let fallback = turn
        .as_ref()
        .map(|_| orchestrator::turn_fallback_metadata(&router, &client.id, &request));
    let future = Box::pin(run_agentic_loop_stream_inner(
        gateway,
        router,
        client,
        session,
        request,
        config,
        allowed_servers,
        pending_executions,
        guardrail_gate,
        memory_service,
        on_transformed_request,
        monitor,
        options,
    ));
    if let Some(turn) = turn {
        orchestrator::run_with_turn_budget(turn, fallback.unwrap(), future).await
    } else {
        future.await
    }
}

async fn run_agentic_loop_stream_inner(
    gateway: Arc<McpGateway>,
    router: Arc<Router>,
    client: &Client,
    session: Arc<RwLock<McpViaLlmSession>>,
    mut request: CompletionRequest,
    config: &McpViaLlmConfig,
    allowed_servers: Vec<String>,
    pending_executions: Arc<DashMap<String, PendingMixedExecution>>,
    guardrail_gate: Option<crate::manager::GuardrailGate>,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    on_transformed_request: orchestrator::TransformedRequestCallback,
    monitor: TurnMonitor,
    options: StreamOptions,
) -> Result<Pin<Box<dyn futures::Stream<Item = AppResult<CompletionChunk>> + Send>>, McpViaLlmError>
{
    let started_at = Instant::now();
    let timeout = std::time::Duration::from_secs(config.max_loop_timeout_seconds);
    let max_iterations = config.max_loop_iterations;

    // Respect tool_choice: "none" — the client explicitly disabled tool use,
    // so skip the agentic loop entirely and pass through to the provider.
    if request
        .tool_choice
        .as_ref()
        .is_some_and(|tc| tc.is_none_mode())
    {
        tracing::info!(
            "MCP via LLM streaming: tool_choice is 'none', skipping agentic loop for client {}",
            &client.id[..8.min(client.id.len())]
        );
        request.stream = true;
        let (stream, _) = router
            .stream_complete(&client.id, request)
            .await
            .map_err(McpViaLlmError::from)?;
        return Ok(gated_stream(stream, guardrail_gate));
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
            orchestrator::inject_server_instructions(&mut request, instructions);
        }
    } else {
        // Gateway was already initialized (e.g. by list_tools_for_preview) —
        // pick up any pending instructions that were stored at that time.
        let pending = session.write().pending_gateway_instructions.take();
        if let Some(instructions) = pending {
            session.write().gateway_instructions = Some(instructions.clone());
            orchestrator::inject_server_instructions(&mut request, &instructions);
        } else {
            // Re-inject persisted instructions for multi-turn conversations
            let instructions = session.read().gateway_instructions.clone();
            if let Some(ref instructions) = instructions {
                orchestrator::inject_server_instructions(&mut request, instructions);
            }
        }
    }

    // Capture original client tool names before MCP injection.
    // Any tool call not matching MCP or client tools is a hallucinated name.
    let client_tool_names: HashSet<String> = request
        .tools
        .as_ref()
        .map(|tools| tools.iter().map(|t| t.function.name.clone()).collect())
        .unwrap_or_default();

    // Fetch MCP tools
    let mcp_tools = gw_client.list_tools().await?;
    let mut mcp_tool_names: HashSet<String> = mcp_tools.iter().map(|t| t.name.clone()).collect();

    if mcp_tools.is_empty() {
        tracing::info!(
            "MCP via LLM streaming: no MCP tools available for client {}, passing through",
            &client.id[..8.min(client.id.len())]
        );
        request.stream = true;
        let (stream, _) = router
            .stream_complete(&client.id, request)
            .await
            // The router's error as it is: its status (rate limit, context
            // length, …) is what the client must get.
            .map_err(McpViaLlmError::from)?;
        return Ok(gated_stream(stream, guardrail_gate));
    }

    tracing::info!(
        "MCP via LLM streaming: {} MCP tools available for client {}",
        mcp_tools.len(),
        &client.id[..8.min(client.id.len())]
    );

    // Merge MCP tools into request
    orchestrator::inject_mcp_tools(&mut request, &mcp_tools);

    // Always inject ResourceRead tool
    orchestrator::inject_resource_read_tool(&mut request);
    mcp_tool_names.insert(orchestrator::RESOURCE_READ_TOOL_NAME.to_string());

    // Inject PromptRead tool (lazy — prompts are only fetched when the LLM calls it)
    let prompts = match gw_client.list_prompts().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("MCP via LLM streaming: failed to list prompts: {}", e);
            Vec::new()
        }
    };
    if !prompts.is_empty() {
        tracing::info!(
            "MCP via LLM streaming: {} prompts available for PromptRead",
            prompts.len(),
        );
        orchestrator::inject_prompt_read_tool(&mut request, &prompts);
        mcp_tool_names.insert(orchestrator::PROMPT_READ_TOOL_NAME.to_string());
    }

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

    // Capture state needed for the spawned task
    let client_id = client.id.clone();
    let client_name = client.name.clone();
    let roots = gw_client.roots().to_vec();
    let servers = gw_client.allowed_servers().to_vec();
    let gw_session_key = session.read().gateway_session_key.clone();
    let perms = orchestrator::GatewayPermissions::from_client_and_session(client, gw_session_key);

    // Channel for streaming chunks to the caller
    let (tx, rx) = tokio::sync::mpsc::channel::<AppResult<CompletionChunk>>(64);

    // Carry the same budget into the spawned loop; task locals are not inherited.
    let turn_context = lr_router::adaptive::current_turn();
    let turn_fallback = turn_context
        .as_ref()
        .map(|_| orchestrator::turn_fallback_metadata(&router, &client_id, &request));
    // Spawn the multi-segment streaming loop. It carries the request's
    // admission handoff, so each segment's strategy share is held until the
    // server has recorded the request.
    lr_types::spawn_traced(lr_router::AdmissionHandoff::carry_current(async move {
        let disconnected = tx.clone();
        let future = Box::pin(streaming_loop(
            gateway,
            router,
            session,
            request,
            &client_id,
            &client_name,
            mcp_tool_names,
            &client_tool_names,
            &prompts,
            roots,
            servers,
            &perms,
            tx.clone(),
            started_at,
            timeout,
            max_iterations,
            pending_executions,
            guardrail_gate,
            memory_service,
            monitor,
            options,
        ));
        let budgeted = async move {
            if let Some(turn) = turn_context {
                orchestrator::run_with_turn_budget(turn, turn_fallback.unwrap(), future).await
            } else {
                future.await
            }
        };
        // A client that goes away stops the loop: the in-flight LLM stream
        // or tool call is dropped instead of running to completion for
        // nobody (tool calls can wait minutes on an approval popup).
        let result = tokio::select! {
            result = budgeted => result,
            _ = disconnected.closed() => {
                tracing::info!(
                    "MCP via LLM streaming: client disconnected, stopping the tool loop"
                );
                Ok(())
            }
        };

        if let Err(e) = result {
            tracing::error!("MCP via LLM streaming loop error: {}", e);
            let _ = tx.send(Err(stream_error(e))).await;
        }
    }));

    Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
}

/// The inner streaming loop that runs in a spawned task.
async fn streaming_loop(
    gateway: Arc<McpGateway>,
    router: Arc<Router>,
    session: Arc<RwLock<McpViaLlmSession>>,
    mut request: CompletionRequest,
    client_id: &str,
    client_name: &str,
    mut mcp_tool_names: HashSet<String>,
    client_tool_names: &HashSet<String>,
    prompts: &[crate::gateway_client::McpPrompt],
    roots: Vec<lr_mcp::protocol::Root>,
    servers: Vec<String>,
    permissions: &orchestrator::GatewayPermissions,
    tx: tokio::sync::mpsc::Sender<AppResult<CompletionChunk>>,
    started_at: Instant,
    timeout: std::time::Duration,
    max_iterations: u32,
    pending_executions: Arc<DashMap<String, PendingMixedExecution>>,
    mut guardrail_gate: Option<crate::manager::GuardrailGate>,
    memory_service: Option<Arc<lr_memory::MemoryService>>,
    monitor: TurnMonitor,
    options: StreamOptions,
) -> Result<(), McpViaLlmError> {
    let mut iteration: u32 = 0;
    // What the loop did so far: reported with the last chunk and carried
    // into a pending mixed execution.
    let mut prompt_tokens: u64 = 0;
    let mut completion_tokens: u64 = 0;
    let mut mcp_tools_called: Vec<String> = Vec::new();
    let mut usage_entries: Vec<lr_providers::TokenUsage> = Vec::new();
    // Chunk ids of earlier LLM calls: each call's chunks get ids of their
    // own, so the endpoint accounts usage per call.
    let mut call_ids = CallIds::default();
    // Chat completions: what the client got as the turn's one assistant
    // message (every iteration's text, joined).
    let mut reply = JoinedReply::new(!options.separate_assistant_messages);
    loop {
        // Check max iterations
        let max_iter = max_iterations.max(1);
        if iteration >= max_iter {
            return Err(McpViaLlmError::MaxIterations(max_iter));
        }

        // Check timeout
        if started_at.elapsed() > timeout {
            return Err(McpViaLlmError::Timeout(timeout.as_secs()));
        }

        // Keep session alive during long-running loops
        session.write().touch();

        tracing::info!(
            "MCP via LLM streaming: iteration {} for client {}",
            iteration + 1,
            &client_id[..8.min(client_id.len())]
        );

        // Stream this iteration
        let mut stream_request = request.clone();
        stream_request.stream = true;

        // On the last allowed iteration, strip tools and force a text response
        // so the LLM summarizes what it found instead of returning empty content.
        let is_last_iteration = iteration + 1 >= max_iterations.max(1);
        if is_last_iteration {
            tracing::info!(
                "MCP via LLM streaming: last iteration ({}), stripping tools to force text response",
                iteration + 1
            );
            stream_request.tools = None;
            stream_request.tool_choice = None;
            stream_request.messages.push(ChatMessage {
                annotations: None,
                role: "system".to_string(),
                content: ChatMessageContent::Text(
                    "You have used all available tool call iterations. You cannot call any more tools. \
                     Respond to the user now with the information you have gathered so far. \
                     If you were unable to fully complete the task, explain what you found and what remains."
                        .to_string(),
                ),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            });
        }

        // Per-iteration LlmCall event (iteration 0 reuses the endpoint's event)
        let iter_event_id = monitor.iteration_event(
            iteration,
            (client_id, client_name),
            &stream_request,
            true,
            mcp_tool_names.len(),
        );
        let iter_start = std::time::Instant::now();

        let (mut provider_stream, _) = match router.stream_complete(client_id, stream_request).await
        {
            Ok(routed) => routed,
            Err(error) => {
                monitor.fail_iteration(iteration, &iter_event_id, &error.to_string());
                return Err(McpViaLlmError::from(error));
            }
        };

        // Accumulate the full message from deltas
        let mut accumulated_content = String::new();
        let mut accumulated_reasoning_content = String::new();
        let mut accumulated_tool_calls: Vec<ToolCallAccumulator> = Vec::new();
        let mut accumulated_role = String::from("assistant");
        let mut finish_reason: Option<String> = None;
        let mut resolved_model: Option<String> = None;
        let mut iteration_usage: Option<lr_providers::TokenUsage> = None;
        let mut tool_routes = ToolDeltaRouter::default();
        // Client tool-call deltas that arrived with the finish chunk; they go
        // out with this loop's own finish chunk.
        let mut late_client_deltas: Vec<ToolCallDelta> = Vec::new();
        // The parallel guardrail check (first iteration only): nothing
        // reaches the client before it allowed the request.
        let mut gate = guardrail_gate.take();
        let mut outbox = Outbox::new(&tx, gate.is_some());
        call_ids.start_call();

        // Stream chunks, forwarding non-final ones to the client
        loop {
            let next = match gate.as_mut() {
                Some(pending) => tokio::select! {
                    biased;
                    verdict = pending => GatedNext::Verdict(verdict),
                    next = provider_stream.next() => GatedNext::Chunk(next),
                },
                None => GatedNext::Chunk(provider_stream.next().await),
            };
            let chunk_result = match next {
                GatedNext::Verdict(verdict) => {
                    gate = None;
                    orchestrator::guardrail_verdict(verdict)?;
                    if !outbox.release().await {
                        return Ok(()); // Client disconnected
                    }
                    continue;
                }
                GatedNext::Chunk(Some(chunk_result)) => chunk_result,
                GatedNext::Chunk(None) => break,
            };
            match chunk_result {
                Ok(mut chunk) => {
                    call_ids.stamp(&mut chunk);
                    strip_native_envelope(&mut chunk);
                    let mut has_finish = false;
                    // Cumulative for the call: the latest report wins.
                    if let Some(usage) = chunk.reported_usage() {
                        iteration_usage = Some(usage);
                    }

                    // Capture the resolved model from chunks (router injects "provider/model")
                    if resolved_model.is_none() && !chunk.model.is_empty() {
                        resolved_model = Some(chunk.model.clone());
                    }

                    if let Some(choice) = chunk.choices.first() {
                        // Accumulate content
                        if let Some(ref content) = choice.delta.content {
                            accumulated_content.push_str(content);
                        }
                        // Accumulate reasoning/thinking content
                        if let Some(ref reasoning) = choice.delta.reasoning_content {
                            accumulated_reasoning_content.push_str(reasoning);
                        }
                        if let Some(ref role) = choice.delta.role {
                            accumulated_role.clone_from(role);
                        }
                        // Accumulate tool call deltas
                        if let Some(ref tool_call_deltas) = choice.delta.tool_calls {
                            accumulate_tool_call_deltas(
                                &mut accumulated_tool_calls,
                                tool_call_deltas,
                            );
                        }
                        if let Some(ref fr) = choice.finish_reason {
                            finish_reason = Some(fr.clone());
                            has_finish = true;
                        }
                    }

                    if has_finish {
                        // Don't forward the finish reason yet — we need to classify
                        // tools first. Tool-call deltas it carries go out with our
                        // own finish chunk; any text and its usage go out now.
                        let mut rest = chunk;
                        if let Some(deltas) = take_tool_call_deltas(&mut rest) {
                            late_client_deltas.extend(tool_routes.route(
                                deltas,
                                &mcp_tool_names,
                                client_tool_names,
                            ));
                        }
                        for choice in &mut rest.choices {
                            choice.finish_reason = None;
                        }
                        if rest.choices.iter().all(|c| {
                            c.delta.content.as_deref().is_none_or(str::is_empty)
                                && c.delta
                                    .reasoning_content
                                    .as_deref()
                                    .is_none_or(str::is_empty)
                        }) {
                            rest.choices.clear();
                        }
                        reply.join(&mut rest);
                        // Usage (also in extensions) and other metadata
                        // the finish chunk carries go out too.
                        if !chunk_is_empty(&rest) && !outbox.send(rest).await {
                            return Ok(()); // Client disconnected
                        }
                    } else {
                        // Forward non-finish chunks to the client. Calls the
                        // gateway executes are never forwarded; a client call
                        // is forwarded once its name shows it is the client's
                        // (renumbered among the client's calls), or held for
                        // the finish chunk when deltas are withheld.
                        let mut chunk = chunk;
                        if let Some(deltas) = take_tool_call_deltas(&mut chunk) {
                            let forward =
                                tool_routes.route(deltas, &mcp_tool_names, client_tool_names);
                            if !options.withhold_tool_call_deltas && !forward.is_empty() {
                                chunk.choices[0].delta.tool_calls = Some(forward);
                            }
                        }
                        if chunk_is_empty(&chunk) {
                            continue;
                        }
                        reply.join(&mut chunk);
                        if !outbox.send(chunk).await {
                            return Ok(()); // Client disconnected
                        }
                    }
                }
                Err(e) => {
                    monitor.fail_iteration(iteration, &iter_event_id, &e.to_string());
                    let _ = tx.send(Err(e)).await;
                    return Ok(());
                }
            }
        }
        if let Some(usage) = &iteration_usage {
            prompt_tokens += u64::from(usage.prompt_tokens);
            completion_tokens += u64::from(usage.completion_tokens);
            usage_entries.push(usage.clone());
        }

        // The guardrail check outlasted the LLM call: its verdict decides
        // before any tool runs or anything is sent.
        orchestrator::await_guardrail_gate(gate.take()).await?;
        if !outbox.release().await {
            return Ok(()); // Client disconnected
        }

        // Reconstruct the full message from accumulated deltas
        if request.model == "localrouter/auto" {
            if let Some(model) = &resolved_model {
                request.model = model.clone();
                request.pre_computed_routing = None;
                lr_providers::session::consume_turn_controls(&mut request);
            }
        }
        let tool_calls = if accumulated_tool_calls.is_empty() {
            None
        } else {
            Some(
                accumulated_tool_calls
                    .iter()
                    .map(|acc| acc.to_tool_call())
                    .collect(),
            )
        };

        let reasoning_content_opt = if accumulated_reasoning_content.is_empty() {
            None
        } else {
            Some(accumulated_reasoning_content.clone())
        };

        let accumulated_message = ChatMessage {
            annotations: None,
            role: accumulated_role,
            content: ChatMessageContent::Text(accumulated_content.clone()),
            tool_calls: tool_calls.clone(),
            tool_call_id: None,
            name: None,
            reasoning_content: reasoning_content_opt.clone(),
        };

        // Complete the per-iteration LlmCall event
        if !iter_event_id.is_empty() {
            if let Some(ref update_fn) = monitor.update {
                let latency = iter_start.elapsed().as_millis() as u64;
                let content = {
                    let mut s = accumulated_content.clone();
                    if let Some(ref tcs) = tool_calls {
                        if !tcs.is_empty() {
                            let names: Vec<&str> =
                                tcs.iter().map(|t| t.function.name.as_str()).collect();
                            s = format!("[tool_calls: {}] {}", names.join(", "), s);
                        }
                    }
                    s
                };
                let finish = finish_reason.clone();
                // Use the resolved model from the stream (includes provider prefix),
                // falling back to the request model if no chunks were received.
                let resolved = resolved_model
                    .clone()
                    .unwrap_or_else(|| request.model.clone());
                // Extract provider name from "provider/model" format
                let provider = resolved
                    .split_once('/')
                    .map(|(p, _)| p.to_string())
                    .unwrap_or_else(|| resolved.clone());
                let upstream = router.upstream_api(&provider);
                let model = resolved;
                // Build synthetic response body so tool calls are visible in the monitor UI
                let synthetic_response_body = {
                    let content_val = if accumulated_content.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(accumulated_content.clone())
                    };
                    let tool_calls_val = tool_calls
                        .as_ref()
                        .map(|tcs| serde_json::to_value(tcs).unwrap_or_default());
                    let mut message_obj = serde_json::json!({
                        "role": "assistant",
                        "content": content_val,
                    });
                    if let Some(tc_val) = tool_calls_val {
                        message_obj["tool_calls"] = tc_val;
                    }
                    if let Some(ref rc) = reasoning_content_opt {
                        message_obj["reasoning_content"] = serde_json::Value::String(rc.clone());
                    }
                    serde_json::json!({
                        "object": "chat.completion",
                        "model": &model,
                        "choices": [{
                            "index": 0,
                            "message": message_obj,
                            "finish_reason": finish.as_deref().unwrap_or("stop"),
                        }],
                        "_streaming": true,
                        "_note": "Reconstructed from streaming response chunks",
                    })
                };
                let usage = iteration_usage.clone();
                update_fn(
                    &iter_event_id,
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
                            response_body: ref mut rb,
                            ..
                        } = &mut event.data
                        {
                            *m = model;
                            *p = Some(provider);
                            *ua = upstream;
                            *sc = Some(200);
                            if let Some(usage) = usage {
                                *it = Some(u64::from(usage.prompt_tokens));
                                *ot = Some(u64::from(usage.completion_tokens));
                                *tt = Some(
                                    u64::from(usage.prompt_tokens)
                                        + u64::from(usage.completion_tokens),
                                );
                            }
                            *lm = Some(latency);
                            *fr = finish;
                            *cp = Some(content);
                            *st = Some(true);
                            *rb = Some(synthetic_response_body);
                        }
                    }),
                );
            }
        }

        let fr = finish_reason.as_deref().unwrap_or("stop");

        // Check for tool calls: some providers (e.g., Ollama) send tool_calls in
        // earlier chunks but set finish_reason to "stop" on the final done chunk.
        // So also check accumulated_tool_calls as a fallback.
        let has_accumulated_tools = tool_calls.is_some();
        if fr == "tool_calls" || fr == "tool_use" || has_accumulated_tools {
            if let Some(ref tcs) = tool_calls {
                // Classify tool calls into three buckets:
                // 1. MCP tools — execute server-side and loop
                // 2. Client tools — return to client for execution
                // 3. Unknown tools — hallucinated names, send error result and loop
                let mut mcp_calls: Vec<&ToolCall> = Vec::new();
                let mut client_calls: Vec<&ToolCall> = Vec::new();
                let mut unknown_calls: Vec<&ToolCall> = Vec::new();

                for tc in tcs {
                    if mcp_tool_names.contains(&tc.function.name) {
                        mcp_calls.push(tc);
                    } else if client_tool_names.contains(&tc.function.name) {
                        client_calls.push(tc);
                    } else {
                        unknown_calls.push(tc);
                    }
                }

                // Handle unknown/hallucinated tool calls
                if !unknown_calls.is_empty() {
                    tracing::warn!(
                        "MCP via LLM streaming: {} unknown tool calls [{}] (iteration {}), sending error results",
                        unknown_calls.len(),
                        unknown_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );

                    if mcp_calls.is_empty() && client_calls.is_empty() {
                        // Only unknown calls — add error results and continue loop
                        let mut msg = accumulated_message;
                        orchestrator::sanitize_tool_call_arguments(&mut msg);
                        request.messages.push(msg);
                        reply.end_message();
                        if options.separate_assistant_messages
                            && !accumulated_content.is_empty()
                            && tx.send(Ok(message_boundary_chunk())).await.is_err()
                        {
                            return Ok(());
                        }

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

                    // Mixed with real calls — merge unknowns into mcp_calls for error handling
                    mcp_calls.append(&mut unknown_calls);
                }

                if !client_calls.is_empty() && !mcp_calls.is_empty() {
                    // Mixed tools: spawn MCP in background, store pending, return client tools
                    tracing::info!(
                        "MCP via LLM streaming: mixed tools — {} MCP [{}], {} client [{}] (iteration {})",
                        mcp_calls.len(),
                        mcp_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        client_calls.len(),
                        client_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );

                    let mut full_assistant_message = accumulated_message;
                    orchestrator::sanitize_tool_call_arguments(&mut full_assistant_message);
                    let client_tool_call_ids: Vec<String> =
                        client_calls.iter().map(|tc| tc.id.clone()).collect();

                    // Spawn background MCP tool executions
                    let mut mcp_handles = Vec::new();
                    for tool_call in &mcp_calls {
                        let tool_name = tool_call.function.name.clone();
                        let tool_call_id = tool_call.id.clone();

                        // Unknown/hallucinated tools mixed in: return error result
                        if !mcp_tool_names.contains(&tool_name) {
                            let err_msg = format!("Error: tool '{}' does not exist", tool_name);
                            let tc_id = tool_call_id.clone();
                            let handle =
                                lr_types::spawn_traced(async move { (tc_id, Err(err_msg)) });
                            mcp_handles.push(handle);
                            continue;
                        }

                        let arguments: Value =
                            match serde_json::from_str(&tool_call.function.arguments) {
                                Ok(v) => v,
                                Err(e) => {
                                    tracing::warn!(
                                    "MCP via LLM streaming: malformed arguments for tool '{}': {}",
                                    tool_name, e
                                );
                                    let err_msg = format!(
                                        "Error: invalid JSON arguments for tool '{}': {}. Raw: {}",
                                        tool_name, e, tool_call.function.arguments
                                    );
                                    let tc_id = tool_call_id.clone();
                                    let handle =
                                        lr_types::spawn_traced(
                                            async move { (tc_id, Err(err_msg)) },
                                        );
                                    mcp_handles.push(handle);
                                    mcp_tools_called.push(tool_name.clone());
                                    continue;
                                }
                            };

                        let gw = gateway.clone();
                        let cid = client_id.to_string();
                        let srv = servers.clone();
                        let rts = roots.clone();
                        let p = permissions.clone();
                        mcp_tools_called.push(tool_name.clone());

                        let handle = lr_types::spawn_traced(async move {
                            let result = orchestrator::execute_mcp_tool_background(
                                &gw, &cid, srv, rts, &p, &tool_name, arguments,
                            )
                            .await;
                            (tool_call_id, result)
                        });
                        mcp_handles.push(handle);
                    }

                    // Totals from the usage the upstream streamed (none
                    // when it reported none).
                    let turn = PriorTurnTotals::default().then(
                        iteration + 1,
                        prompt_tokens,
                        completion_tokens,
                        &mcp_tools_called,
                        &usage_entries,
                    );
                    let mut pending = PendingMixedExecution {
                        full_assistant_message,
                        mcp_handles,
                        client_tool_call_ids,
                        messages_before_mixed: request.messages.clone(),
                        started_at,
                        prior: turn.clone(),
                        session_id: session.read().id.clone(),
                    };

                    if let Some(persist) = &options.persist_pending {
                        let s = session.read();
                        pending.persist_with(
                            persist.clone(),
                            s.instructions_head.as_deref(),
                            s.gateway_instructions.as_deref(),
                        );
                    }
                    // Store pending execution for later resume
                    pending_executions.insert(client_id.to_string(), pending);

                    // Send finish chunk with the client's calls not yet sent
                    let finish_chunk = client_finish_chunk(
                        &client_calls,
                        options.withhold_tool_call_deltas,
                        std::mem::take(&mut late_client_deltas),
                        &turn,
                    );
                    if tx.send(Ok(finish_chunk)).await.is_ok() {
                        stamp_session_key(&session, &options);
                    }
                    return Ok(());
                }

                if !client_calls.is_empty() {
                    // Only client tools — send the finish chunk with client-only tools and stop
                    tracing::info!(
                        "MCP via LLM streaming: {} client tool calls [{}] (iteration {}), finishing stream",
                        client_calls.len(),
                        client_calls.iter().map(|tc| tc.function.name.as_str()).collect::<Vec<_>>().join(", "),
                        iteration + 1
                    );
                    // The turn ends with the client's calls: the history a
                    // later turn continues from ends with them too, so the
                    // hidden calls before them are found again.
                    session.write().history.finish_turn(
                        request.messages.clone(),
                        accumulated_message.clone(),
                        reply.text(),
                    );

                    let turn = PriorTurnTotals::default().then(
                        iteration + 1,
                        prompt_tokens,
                        completion_tokens,
                        &mcp_tools_called,
                        &usage_entries,
                    );
                    let finish_chunk = client_finish_chunk(
                        &client_calls,
                        options.withhold_tool_call_deltas,
                        std::mem::take(&mut late_client_deltas),
                        &turn,
                    );
                    if tx.send(Ok(finish_chunk)).await.is_ok() {
                        stamp_session_key(&session, &options);
                    }
                    return Ok(());
                }

                // All MCP tools — suppress the finish, execute tools, continue loop
                tracing::info!(
                    "MCP via LLM streaming: LLM requested {} MCP tools: [{}] (iteration {})",
                    mcp_calls.len(),
                    mcp_calls
                        .iter()
                        .map(|tc| tc.function.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    iteration + 1
                );

                // Sanitize malformed arguments to prevent provider errors on next iteration
                let mut accumulated_message = accumulated_message;
                orchestrator::sanitize_tool_call_arguments(&mut accumulated_message);
                request.messages.push(accumulated_message);
                // The text so far was one assistant message; what the model
                // writes after the tool results is another.
                reply.end_message();
                if options.separate_assistant_messages
                    && !accumulated_content.is_empty()
                    && tx.send(Ok(message_boundary_chunk())).await.is_err()
                {
                    return Ok(());
                }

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
                                "MCP via LLM streaming: malformed arguments for tool '{}': {}",
                                tool_name,
                                e
                            );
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
                    mcp_tools_called.push(tool_name.clone());

                    let tool_start = std::time::Instant::now();
                    tracing::debug!(
                        "MCP via LLM streaming: executing tool '{}' (call_id: {})",
                        tool_name,
                        tool_call.id
                    );

                    let result_content = if tool_name == orchestrator::RESOURCE_READ_TOOL_NAME {
                        // resource_read tool — read MCP resource or skill file
                        let name = arguments.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        match execute_resource_read_background(
                            &gateway,
                            client_id,
                            servers.clone(),
                            roots.clone(),
                            permissions,
                            name,
                        )
                        .await
                        {
                            Ok(content) => content,
                            Err(e) => {
                                format!("Error reading resource '{}': {}", name, e)
                            }
                        }
                    } else if tool_name == orchestrator::PROMPT_READ_TOOL_NAME {
                        // PromptRead tool — lazy prompt fetching with validation
                        execute_prompt_read_background(
                            &gateway,
                            client_id,
                            servers.clone(),
                            roots.clone(),
                            permissions,
                            &arguments,
                            prompts,
                        )
                        .await
                    } else {
                        // Regular MCP tool
                        match orchestrator::execute_mcp_tool_background(
                            &gateway,
                            client_id,
                            servers.clone(),
                            roots.clone(),
                            permissions,
                            tool_name,
                            arguments,
                        )
                        .await
                        {
                            Ok(content) => content,
                            Err(e) => {
                                format!("Error executing tool '{}': {}", tool_name, e)
                            }
                        }
                    };

                    let tool_duration_ms = tool_start.elapsed().as_millis();
                    let is_error = result_content.starts_with("Error ");
                    tracing::info!(
                        "MCP via LLM streaming: tool '{}' completed in {}ms{}",
                        tool_name,
                        tool_duration_ms,
                        if is_error { " (error)" } else { "" }
                    );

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

                // Check if any tool call was a marketplace install that changed the tool set
                {
                    let tools_may_have_changed = mcp_calls.iter().any(|tc| {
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
                            "MCP via LLM streaming: marketplace install detected, refreshing tool list"
                        );
                        let gw_client =
                            GatewayClient::from_permissions(&gateway, permissions, servers.clone());
                        match gw_client.list_tools().await {
                            Ok(refreshed_tools) => {
                                let new_mcp_names: HashSet<String> =
                                    refreshed_tools.iter().map(|t| t.name.clone()).collect();
                                if new_mcp_names != mcp_tool_names {
                                    tracing::info!(
                                        "MCP via LLM streaming: tool list changed ({} -> {} tools), updating request",
                                        mcp_tool_names.len(),
                                        new_mcp_names.len()
                                    );
                                    orchestrator::refresh_mcp_tools_in_request(
                                        &mut request,
                                        &mcp_tool_names,
                                        &refreshed_tools,
                                    );
                                    mcp_tool_names = new_mcp_names;
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "MCP via LLM streaming: failed to refresh tools after install: {}",
                                    e
                                );
                            }
                        }
                    }
                }

                // Store updated history
                session
                    .write()
                    .history
                    .set_messages(request.messages.clone());

                iteration += 1;
                continue; // Next iteration
            }
        }

        // No tool calls or finish_reason == "stop" — send the finish chunk and done
        tracing::info!(
            "MCP via LLM streaming: completed after {} iterations",
            iteration + 1
        );

        // Memory: write transcript exchange (fire-and-forget)
        if let Some(ref svc) = memory_service {
            if let Some(path) = session.read().transcript_path.clone() {
                let user_text = request
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == "user")
                    .map(|m| m.content.as_text())
                    .unwrap_or_default();
                let assistant_text = accumulated_message.content.as_text();
                if !user_text.is_empty() && !assistant_text.is_empty() {
                    let svc = svc.clone();
                    let memory_folder = session
                        .read()
                        .memory_folder
                        .clone()
                        .unwrap_or_else(|| client_id.to_string());
                    let file_stem = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let exchange = format!("{}\n\n{}", user_text, assistant_text);
                    let timestamp = chrono::Utc::now().to_rfc3339();
                    lr_types::spawn_traced(async move {
                        if let Err(e) = svc
                            .transcript
                            .append_exchange(&path, &user_text, &assistant_text, &timestamp)
                            .await
                        {
                            tracing::warn!("Memory: failed to write streaming transcript: {}", e);
                        }
                        svc.touch_session(&path);
                        if let Err(e) = svc.index_transcript(&memory_folder, &file_stem, &exchange)
                        {
                            tracing::warn!("Memory: FTS5 index failed: {}", e);
                        }
                    });
                }
            }
        }

        // Store final history
        session.write().history.finish_turn(
            request.messages.clone(),
            accumulated_message,
            reply.text(),
        );

        // Send the final finish chunk, with the loop's totals when it ran
        // tools or several LLM calls
        let turn = PriorTurnTotals::default().then(
            iteration + 1,
            prompt_tokens,
            completion_tokens,
            &mcp_tools_called,
            &usage_entries,
        );
        let finish_chunk = CompletionChunk {
            id: format!("chatcmpl-mcp-{}", uuid::Uuid::new_v4()),
            object: "chat.completion.chunk".to_string(),
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64,
            model: String::new(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    annotations: None,
                    role: None,
                    content: None,
                    tool_calls: None,
                    reasoning_content: None,
                },
                finish_reason,
            }],
            extensions: turn_extensions(&turn),
            usage: None,
            provider: None,
        };
        if tx.send(Ok(finish_chunk)).await.is_ok() {
            stamp_session_key(&session, &options);
        }

        return Ok(());
    }
}

/// A streaming loop failure as the error item the endpoint reports, with
/// the status, type and code a non-streaming request gets.
fn stream_error(error: McpViaLlmError) -> lr_types::AppError {
    error.into_app_error()
}

/// What the streaming loop waits on while a guardrail verdict is pending.
/// A transient value per poll, matched at once: boxing the chunk would only
/// add an allocation per chunk.
#[allow(clippy::large_enum_variant)]
enum GatedNext {
    Verdict(Result<Result<(), String>, tokio::task::JoinError>),
    Chunk(Option<AppResult<CompletionChunk>>),
}

/// Chunks on their way to the client. While a guardrail verdict is pending
/// they are held back; `release` sends them once the request is allowed.
struct Outbox<'a> {
    tx: &'a tokio::sync::mpsc::Sender<AppResult<CompletionChunk>>,
    held: Option<Vec<CompletionChunk>>,
}

impl<'a> Outbox<'a> {
    fn new(tx: &'a tokio::sync::mpsc::Sender<AppResult<CompletionChunk>>, gated: bool) -> Self {
        Self {
            tx,
            held: gated.then(Vec::new),
        }
    }

    /// Send (or hold) a chunk; false once the client has gone.
    async fn send(&mut self, chunk: CompletionChunk) -> bool {
        match &mut self.held {
            Some(held) => {
                held.push(chunk);
                true
            }
            None => self.tx.send(Ok(chunk)).await.is_ok(),
        }
    }

    /// The request was allowed: send what was held and stop holding.
    async fn release(&mut self) -> bool {
        for chunk in self.held.take().unwrap_or_default() {
            if self.tx.send(Ok(chunk)).await.is_err() {
                return false;
            }
        }
        true
    }
}

type ChunkStream = Pin<Box<dyn futures::Stream<Item = AppResult<CompletionChunk>> + Send>>;

/// A pass-through stream (no tool loop) behind the guardrail gate: chunks
/// are held until the verdict, then flow; a denial ends the stream with an
/// error before any of them was sent.
fn gated_stream(stream: ChunkStream, gate: Option<crate::manager::GuardrailGate>) -> ChunkStream {
    let Some(gate) = gate else {
        return stream;
    };
    struct State {
        stream: ChunkStream,
        gate: Option<crate::manager::GuardrailGate>,
        held: std::collections::VecDeque<AppResult<CompletionChunk>>,
        upstream_done: bool,
        failed: bool,
    }
    let state = State {
        stream,
        gate: Some(gate),
        held: Default::default(),
        upstream_done: false,
        failed: false,
    };
    Box::pin(futures::stream::unfold(state, |mut st| async move {
        loop {
            if st.failed {
                return None;
            }
            let Some(pending) = st.gate.as_mut() else {
                if let Some(item) = st.held.pop_front() {
                    return Some((item, st));
                }
                if st.upstream_done {
                    return None;
                }
                return st.stream.next().await.map(|item| (item, st));
            };
            let next = if st.upstream_done {
                GatedNext::Verdict(pending.await)
            } else {
                tokio::select! {
                    biased;
                    verdict = pending => GatedNext::Verdict(verdict),
                    next = st.stream.next() => GatedNext::Chunk(next),
                }
            };
            match next {
                GatedNext::Verdict(verdict) => {
                    st.gate = None;
                    if let Err(error) = orchestrator::guardrail_verdict(verdict) {
                        st.failed = true;
                        st.held.clear();
                        return Some((Err(stream_error(error)), st));
                    }
                }
                GatedNext::Chunk(Some(item)) => st.held.push_back(item),
                GatedNext::Chunk(None) => st.upstream_done = true,
            }
        }
    }))
}

/// Gives each LLM call of a streamed loop chunk ids no earlier call used.
/// Usage, prompt-cache accounting and gateway cost are kept per chunk id
/// downstream; an upstream that reuses one id for every call would
/// otherwise have each call's report replace the previous one's.
#[derive(Default)]
struct CallIds {
    /// Ids the chunks of earlier calls went out with
    earlier: HashSet<String>,
    /// This call's upstream ids and the ids they go out with
    current: std::collections::HashMap<String, String>,
    calls: u32,
}

impl CallIds {
    fn start_call(&mut self) {
        self.earlier.extend(self.current.drain().map(|(_, id)| id));
        self.calls += 1;
    }

    fn stamp(&mut self, chunk: &mut CompletionChunk) {
        let earlier = &self.earlier;
        let calls = self.calls;
        let id = self
            .current
            .entry(chunk.id.clone())
            .or_insert_with(|| {
                let mut id = chunk.id.clone();
                let mut n = calls;
                while earlier.contains(&id) {
                    id = format!("{}-call{n}", chunk.id);
                    n += 1;
                }
                id
            })
            .clone();
        chunk.id = id;
    }
}

/// The turn's text as chat completions reports it: one assistant message
/// holding the text of every assistant message of the loop, separated by
/// `JOINED_MESSAGE_SEPARATOR`. Inactive when the endpoint reports the
/// messages apart.
struct JoinedReply {
    active: bool,
    text: String,
    /// An assistant message ended (gateway tools ran after it); the next
    /// text starts the next one.
    separator_due: bool,
}

impl JoinedReply {
    fn new(active: bool) -> Self {
        Self {
            active,
            text: String::new(),
            separator_due: false,
        }
    }

    fn end_message(&mut self) {
        self.separator_due = self.active && !self.text.is_empty();
    }

    /// Put the separator in front of the first text after a message ended,
    /// and record what is sent.
    fn join(&mut self, chunk: &mut CompletionChunk) {
        if !self.active {
            return;
        }
        let Some(content) = chunk
            .choices
            .first_mut()
            .and_then(|c| c.delta.content.as_mut())
            .filter(|c| !c.is_empty())
        else {
            return;
        };
        if std::mem::take(&mut self.separator_due) {
            content.insert_str(0, crate::session::JOINED_MESSAGE_SEPARATOR);
        }
        self.text.push_str(content);
    }

    /// The joined text, when it is what the client got.
    fn text(&self) -> Option<String> {
        self.active.then(|| self.text.clone())
    }
}

/// The `mcp_via_llm` extension for a loop that called gateway tools or the
/// LLM more than once.
fn turn_extensions(
    turn: &PriorTurnTotals,
) -> Option<std::collections::HashMap<String, serde_json::Value>> {
    (!turn.mcp_tools_called.is_empty() || turn.iterations > 1).then(|| {
        [(
            orchestrator::MCP_VIA_LLM_EXTENSION.to_string(),
            turn.extension(),
        )]
        .into_iter()
        .collect()
    })
}

/// The turn succeeded and its last chunk reached the client: from now on
/// the session holds the history of the response named by the key.
fn stamp_session_key(session: &Arc<RwLock<McpViaLlmSession>>, options: &StreamOptions) {
    if let Some(key) = &options.session_key {
        session.write().explicit_key = Some(key.clone());
    }
}

/// Chunk marking the end of an assistant message that gateway-executed tool
/// calls follow (`StreamOptions::separate_assistant_messages`).
fn message_boundary_chunk() -> CompletionChunk {
    CompletionChunk {
        id: format!("chatcmpl-mcp-{}", uuid::Uuid::new_v4()),
        object: "chat.completion.chunk".to_string(),
        created: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
        model: String::new(),
        choices: Vec::new(),
        extensions: Some(
            [(
                orchestrator::MESSAGE_BOUNDARY_EXTENSION.to_string(),
                serde_json::Value::Bool(true),
            )]
            .into_iter()
            .collect(),
        ),
        usage: None,
        provider: None,
    }
}

/// The finish chunk of an iteration that stops for the client's tools.
/// With deltas withheld it carries the client's calls, complete and
/// numbered among themselves; otherwise only those deltas that came with
/// the upstream's finish chunk (everything else was already forwarded).
fn client_finish_chunk(
    client_calls: &[&ToolCall],
    withhold_tool_call_deltas: bool,
    late_client_deltas: Vec<ToolCallDelta>,
    turn: &PriorTurnTotals,
) -> CompletionChunk {
    let mut chunk = build_finish_chunk_with_tools(client_calls, "tool_calls");
    if !withhold_tool_call_deltas {
        chunk.choices[0].delta.tool_calls =
            (!late_client_deltas.is_empty()).then_some(late_client_deltas);
    }
    chunk.extensions = turn_extensions(turn);
    chunk
}

/// Which tool-call deltas of one streamed LLM call the client may see.
///
/// A call is held until its name arrives. Calls to the client's own tools
/// are then released, renumbered `0..` among the client's calls; calls the
/// gateway executes (and calls to tools that do not exist) are dropped.
/// MCP tools win on a name clash, as in the orchestrator's classification.
#[derive(Default)]
struct ToolDeltaRouter {
    calls: Vec<CallRoute>,
    next_client_index: u32,
}

enum CallRoute {
    Unclassified(Vec<ToolCallDelta>),
    Client(u32),
    Hidden,
}

impl ToolDeltaRouter {
    fn route(
        &mut self,
        deltas: Vec<ToolCallDelta>,
        mcp_tool_names: &HashSet<String>,
        client_tool_names: &HashSet<String>,
    ) -> Vec<ToolCallDelta> {
        let mut forward = Vec::new();
        for delta in deltas {
            let idx = delta.index as usize;
            while self.calls.len() <= idx {
                self.calls.push(CallRoute::Unclassified(Vec::new()));
            }
            let name = delta
                .function
                .as_ref()
                .and_then(|f| f.name.as_deref())
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            match &mut self.calls[idx] {
                CallRoute::Client(index) => forward.push(ToolCallDelta {
                    index: *index,
                    ..delta
                }),
                CallRoute::Hidden => {}
                CallRoute::Unclassified(held) => {
                    held.push(delta);
                    let Some(name) = name else { continue };
                    let held = std::mem::take(held);
                    if !mcp_tool_names.contains(&name) && client_tool_names.contains(&name) {
                        let index = self.next_client_index;
                        self.next_client_index += 1;
                        forward.extend(held.into_iter().map(|d| ToolCallDelta { index, ..d }));
                        self.calls[idx] = CallRoute::Client(index);
                    } else {
                        self.calls[idx] = CallRoute::Hidden;
                    }
                }
            }
        }
        forward
    }
}

/// The loop builds the client's stream from several upstream calls. A
/// native Responses upstream's raw envelopes describe one call (its own
/// opening and completion, the gateway's calls) and must not reach an
/// endpoint that passes them through verbatim; the translated view the
/// chunk also carries is what the loop forwards.
fn strip_native_envelope(chunk: &mut CompletionChunk) {
    if let Some(extensions) = chunk.extensions.as_mut() {
        extensions.remove(lr_providers::openai_responses::NATIVE_RESPONSES_SSE_EXT_KEY);
        if extensions.is_empty() {
            chunk.extensions = None;
        }
    }
}

/// True when a chunk has nothing left worth forwarding.
fn chunk_is_empty(chunk: &CompletionChunk) -> bool {
    chunk.usage.is_none()
        && chunk.extensions.is_none()
        && chunk.choices.iter().all(|choice| {
            choice.delta.tool_calls.is_none()
                && choice.delta.role.is_none()
                && choice.delta.content.is_none()
                && choice.delta.reasoning_content.is_none()
                && choice.delta.annotations.is_none()
                && choice.finish_reason.is_none()
        })
}

/// Accumulator for building a complete ToolCall from streaming deltas
struct ToolCallAccumulator {
    id: String,
    tool_type: String,
    name: String,
    arguments: String,
}

impl ToolCallAccumulator {
    fn to_tool_call(&self) -> ToolCall {
        ToolCall {
            id: self.id.clone(),
            tool_type: self.tool_type.clone(),
            function: FunctionCall {
                name: self.name.clone(),
                arguments: self.arguments.clone(),
            },
        }
    }
}

/// Accumulate tool call deltas into complete tool calls
fn accumulate_tool_call_deltas(
    accumulators: &mut Vec<ToolCallAccumulator>,
    deltas: &[ToolCallDelta],
) {
    for delta in deltas {
        let idx = delta.index as usize;

        // Extend the accumulator list if needed
        while accumulators.len() <= idx {
            accumulators.push(ToolCallAccumulator {
                id: String::new(),
                tool_type: "function".to_string(),
                name: String::new(),
                arguments: String::new(),
            });
        }

        let acc = &mut accumulators[idx];

        if let Some(ref id) = delta.id {
            acc.id.clone_from(id);
        }
        if let Some(ref tt) = delta.tool_type {
            acc.tool_type.clone_from(tt);
        }
        if let Some(ref func) = delta.function {
            // Name: use assignment (sent once by providers, not split across deltas)
            if let Some(ref name) = func.name {
                if acc.name.is_empty() {
                    acc.name.clone_from(name);
                }
            }
            // Arguments: always append (streamed incrementally)
            if let Some(ref args) = func.arguments {
                acc.arguments.push_str(args);
            }
        }
    }
}

/// Take the tool-call deltas out of a chunk (those of the first choice;
/// MCP-via-LLM requests ask for one choice, any others are dropped).
fn take_tool_call_deltas(chunk: &mut CompletionChunk) -> Option<Vec<ToolCallDelta>> {
    let mut choices = chunk.choices.iter_mut();
    let first = choices.next()?.delta.tool_calls.take();
    for choice in choices {
        choice.delta.tool_calls = None;
    }
    first
}

/// Build a finish chunk containing only the specified tool calls
fn build_finish_chunk_with_tools(tool_calls: &[&ToolCall], finish_reason: &str) -> CompletionChunk {
    let tool_call_deltas: Vec<ToolCallDelta> = tool_calls
        .iter()
        .enumerate()
        .map(|(i, tc)| ToolCallDelta {
            index: i as u32,
            id: Some(tc.id.clone()),
            tool_type: Some(tc.tool_type.clone()),
            function: Some(FunctionCallDelta {
                name: Some(tc.function.name.clone()),
                arguments: Some(tc.function.arguments.clone()),
            }),
        })
        .collect();

    CompletionChunk {
        id: format!("chatcmpl-mcp-{}", uuid::Uuid::new_v4()),
        object: "chat.completion.chunk".to_string(),
        created: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
        model: String::new(),
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                annotations: None,
                role: None,
                content: None,
                tool_calls: Some(tool_call_deltas),
                reasoning_content: None,
            },
            finish_reason: Some(finish_reason.to_string()),
        }],
        extensions: None,
        usage: None,
        provider: None,
    }
}

/// Execute a resource read in the background via the gateway.
///
/// Tries MCP resource read by name first, then falls back to skill file read
/// for names matching `<skill>/<subpath>`.
async fn execute_resource_read_background(
    gateway: &lr_mcp::McpGateway,
    client_id: &str,
    allowed_servers: Vec<String>,
    roots: Vec<lr_mcp::protocol::Root>,
    permissions: &orchestrator::GatewayPermissions,
    name: &str,
) -> Result<String, String> {
    use lr_mcp::protocol::JsonRpcRequest;

    if name.is_empty() {
        return Err("missing 'name' parameter".to_string());
    }

    // Helper to send a resources/read request
    let read_resource =
        |resource_name: String, servers: Vec<String>, rts: Vec<lr_mcp::protocol::Root>| {
            let request = JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(json!(1)),
                method: "resources/read".to_string(),
                params: Some(json!({ "name": resource_name })),
            };
            gateway.handle_request_with_skills(
                client_id,
                Some(&permissions.session_key),
                servers,
                rts,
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
                None,
            )
        };

    // Try exact read first
    let response = match tokio::time::timeout(
        orchestrator::tool_timeout(permissions)?,
        read_resource(name.to_string(), allowed_servers.clone(), roots.clone()),
    )
    .await
    {
        Ok(result) => result.map_err(|e| format!("resources/read '{}' failed: {}", name, e))?,
        Err(_) => return Err(format!("resources/read '{}' timed out", name)),
    };

    let Some(failure) = response.error else {
        let result = response.result.unwrap_or(json!({}));
        if let Some(contents) = result.get("contents").and_then(|c| c.as_array()) {
            let texts: Vec<String> = contents
                .iter()
                .filter_map(|c| {
                    c.get("text")
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string())
                })
                .collect();
            if !texts.is_empty() {
                return Ok(texts.join("\n"));
            }
        }
        return Ok(orchestrator::content_to_string(&result));
    };

    // Exact match failed — try fuzzy matching via resources/list
    let list_request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "resources/list".to_string(),
        params: Some(json!({})),
    };

    let list_response = match tokio::time::timeout(
        orchestrator::tool_timeout(permissions)?,
        gateway.handle_request_with_skills(
            client_id,
            Some(&permissions.session_key),
            allowed_servers.clone(),
            roots.clone(),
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
            list_request,
            None,
        ),
    )
    .await
    {
        Ok(result) => result.map_err(|e| format!("resources/list failed: {}", e))?,
        Err(_) => return Err(format!("Resource '{}' not found.", name)),
    };

    let resource_names: Vec<String> = list_response
        .result
        .as_ref()
        .and_then(|r| r.get("resources"))
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.get("name")?.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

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
                return Err(format!(
                    "Error reading resource '{}': {}",
                    name, failure.message
                ));
            }
            let retry_response = match tokio::time::timeout(
                orchestrator::tool_timeout(permissions)?,
                read_resource(resolved.clone(), allowed_servers, roots),
            )
            .await
            {
                Ok(result) => {
                    result.map_err(|e| format!("resources/read '{}' failed: {}", resolved, e))?
                }
                Err(_) => return Err(format!("resources/read '{}' timed out", resolved)),
            };

            if let Some(error) = retry_response.error {
                return Err(format!(
                    "Error reading resource '{}': {}",
                    resolved, error.message
                ));
            }

            let result = retry_response.result.unwrap_or(json!({}));
            let content = if let Some(contents) = result.get("contents").and_then(|c| c.as_array())
            {
                let texts: Vec<String> = contents
                    .iter()
                    .filter_map(|c| {
                        c.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect();
                if !texts.is_empty() {
                    texts.join("\n")
                } else {
                    orchestrator::content_to_string(&result)
                }
            } else {
                orchestrator::content_to_string(&result)
            };

            if matches!(match_kind, lr_types::fuzzy::MatchKind::Exact) {
                Ok(content)
            } else {
                Ok(format!(
                    "Note: No resource named '{}' was found. Reading resource '{}' instead.\n\n{}",
                    name, resolved, content
                ))
            }
        }
        None => {
            if resource_names.is_empty() {
                Err(format!(
                    "Resource '{}' not found. No resources are available.",
                    name
                ))
            } else {
                Err(format!(
                    "Resource '{}' not found. Available resources: {}",
                    name,
                    resource_names.join(", ")
                ))
            }
        }
    }
}

/// Execute a PromptRead tool call in the streaming orchestrator.
///
/// Performs fuzzy matching and argument validation locally, then delegates
/// the actual prompts/get to `execute_prompt_get_background`.
async fn execute_prompt_read_background(
    gateway: &lr_mcp::McpGateway,
    client_id: &str,
    allowed_servers: Vec<String>,
    roots: Vec<lr_mcp::protocol::Root>,
    permissions: &orchestrator::GatewayPermissions,
    arguments: &Value,
    prompts: &[crate::gateway_client::McpPrompt],
) -> String {
    let name = match arguments.get("name").and_then(|v| v.as_str()) {
        Some(n) => n,
        None => return "Error: missing required 'name' parameter".to_string(),
    };

    // Fuzzy match
    let candidates: Vec<(usize, &str)> = prompts
        .iter()
        .enumerate()
        .map(|(i, p)| (i, p.name.as_str()))
        .collect();

    let (matched_idx, match_kind) = match lr_types::fuzzy::find_best_match(name, &candidates) {
        Some(result) => result,
        None => {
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

    let correction_note = if !matches!(match_kind, lr_types::fuzzy::MatchKind::Exact) {
        Some(format!(
            "Note: No prompt named '{}' was found. Showing prompt '{}' instead.\n\n",
            name, resolved_name
        ))
    } else {
        None
    };

    // Validate arguments for parameterized prompts
    if !prompt.arguments.is_empty() {
        let provided_args = arguments
            .get("arguments")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        let missing_required: Vec<&str> = prompt
            .arguments
            .iter()
            .filter(|a| a.required && !provided_args.contains_key(&a.name))
            .map(|a| a.name.as_str())
            .collect();

        let has_any_required = prompt.arguments.iter().any(|a| a.required);
        if !missing_required.is_empty() || (has_any_required && provided_args.is_empty()) {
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

        let args_value = Value::Object(provided_args);
        match execute_prompt_get_background(
            gateway,
            client_id,
            allowed_servers,
            roots,
            permissions,
            resolved_name,
            args_value,
        )
        .await
        {
            Ok(content) => match correction_note {
                Some(note) => format!("{}{}", note, content),
                None => content,
            },
            Err(e) => format!("Error getting prompt '{}': {}", resolved_name, e),
        }
    } else {
        match execute_prompt_get_background(
            gateway,
            client_id,
            allowed_servers,
            roots,
            permissions,
            resolved_name,
            json!({}),
        )
        .await
        {
            Ok(content) => match correction_note {
                Some(note) => format!("{}{}", note, content),
                None => content,
            },
            Err(e) => format!("Error getting prompt '{}': {}", resolved_name, e),
        }
    }
}

/// Execute a prompt get in the background via the gateway.
async fn execute_prompt_get_background(
    gateway: &lr_mcp::McpGateway,
    client_id: &str,
    allowed_servers: Vec<String>,
    roots: Vec<lr_mcp::protocol::Root>,
    permissions: &orchestrator::GatewayPermissions,
    prompt_name: &str,
    arguments: Value,
) -> Result<String, String> {
    use lr_mcp::protocol::JsonRpcRequest;

    let request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "prompts/get".to_string(),
        params: Some(json!({
            "name": prompt_name,
            "arguments": arguments
        })),
    };

    let timeout = orchestrator::tool_timeout(permissions)?;
    let response = match tokio::time::timeout(
        timeout,
        gateway.handle_request_with_skills(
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
        ),
    )
    .await
    {
        Ok(result) => result.map_err(|e| format!("prompts/get '{}' failed: {}", prompt_name, e))?,
        Err(_) => return Err(format!("prompts/get '{}' timed out", prompt_name)),
    };

    if let Some(error) = response.error {
        return Err(format!(
            "prompts/get '{}' error: {}",
            prompt_name, error.message
        ));
    }

    let result = response.result.unwrap_or(json!({}));

    // Extract messages and format as text
    if let Some(messages) = result.get("messages").and_then(|m| m.as_array()) {
        let texts: Vec<String> = messages
            .iter()
            .filter_map(|m| {
                let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("system");
                let text = m.get("content").and_then(|c| {
                    c.as_str().map(|s| s.to_string()).or_else(|| {
                        c.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    })
                })?;
                if text.is_empty() {
                    None
                } else {
                    Some(format!("[{}]: {}", role, text))
                }
            })
            .collect();
        if !texts.is_empty() {
            return Ok(texts.join("\n\n"));
        }
    }

    Ok(orchestrator::content_to_string(&result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(delta: ChunkDelta) -> CompletionChunk {
        CompletionChunk {
            id: "c".into(),
            object: "chat.completion.chunk".into(),
            created: 0,
            model: "m".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta,
                finish_reason: None,
            }],
            extensions: None,
            usage: None,
            provider: None,
        }
    }

    fn tool_delta() -> Vec<ToolCallDelta> {
        vec![ToolCallDelta {
            index: 0,
            id: Some("call-1".into()),
            tool_type: Some("function".into()),
            function: Some(FunctionCallDelta {
                name: Some("fs__read".into()),
                arguments: Some("{}".into()),
            }),
        }]
    }

    fn delta(content: Option<&str>, tool_calls: Option<Vec<ToolCallDelta>>) -> ChunkDelta {
        ChunkDelta {
            annotations: None,
            role: None,
            content: content.map(str::to_string),
            tool_calls,
            reasoning_content: None,
        }
    }

    fn names(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn call_delta(index: u32, name: Option<&str>, arguments: &str) -> ToolCallDelta {
        ToolCallDelta {
            index,
            id: name.map(|n| format!("id-{n}")),
            tool_type: name.map(|_| "function".into()),
            function: Some(FunctionCallDelta {
                name: name.map(str::to_string),
                arguments: Some(arguments.into()),
            }),
        }
    }

    #[test]
    fn gateway_calls_are_dropped_and_client_calls_renumbered() {
        let mcp = names(&["fs__read"]);
        let client = names(&["get_weather"]);
        let mut router = ToolDeltaRouter::default();
        // Gateway call at index 0, client call at index 1.
        assert!(router
            .route(
                vec![call_delta(0, Some("fs__read"), "{\"pa")],
                &mcp,
                &client
            )
            .is_empty());
        let out = router.route(
            vec![
                call_delta(0, None, "th\":1}"),
                call_delta(1, Some("get_weather"), "{\"ci"),
            ],
            &mcp,
            &client,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].index, 0, "the client sees its own call as index 0");
        assert_eq!(out[0].id.as_deref(), Some("id-get_weather"));
        let out = router.route(vec![call_delta(1, None, "ty\":2}")], &mcp, &client);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].index, 0);
        assert_eq!(
            out[0].function.as_ref().unwrap().arguments.as_deref(),
            Some("ty\":2}")
        );
    }

    #[test]
    fn deltas_before_the_name_are_held_then_released_in_order() {
        let mcp = names(&["fs__read"]);
        let client = names(&["get_weather"]);
        let mut router = ToolDeltaRouter::default();
        assert!(router
            .route(vec![call_delta(0, None, "{\"a\"")], &mcp, &client)
            .is_empty());
        let out = router.route(
            vec![call_delta(0, Some("get_weather"), ":1}")],
            &mcp,
            &client,
        );
        let args: Vec<_> = out
            .iter()
            .map(|d| d.function.as_ref().unwrap().arguments.clone().unwrap())
            .collect();
        assert_eq!(args, ["{\"a\"", ":1}"]);
    }

    #[test]
    fn unknown_tools_and_name_clashes_stay_hidden() {
        let mcp = names(&["shared"]);
        let client = names(&["shared", "get_weather"]);
        let mut router = ToolDeltaRouter::default();
        assert!(router
            .route(
                vec![
                    call_delta(0, Some("shared"), "{}"),
                    call_delta(1, Some("hallucinated"), "{}"),
                ],
                &mcp,
                &client,
            )
            .is_empty());
    }

    #[test]
    fn taking_deltas_leaves_text_and_reports_emptiness() {
        let mut c = chunk(delta(Some("thinking"), Some(tool_delta())));
        assert_eq!(take_tool_call_deltas(&mut c).map(|d| d.len()), Some(1));
        assert_eq!(c.choices[0].delta.content.as_deref(), Some("thinking"));
        assert!(!chunk_is_empty(&c));

        let mut only_tools = chunk(delta(None, Some(tool_delta())));
        assert!(take_tool_call_deltas(&mut only_tools).is_some());
        assert!(chunk_is_empty(&only_tools));

        let mut text = chunk(delta(Some("hi"), None));
        assert!(take_tool_call_deltas(&mut text).is_none());
    }

    #[test]
    fn finish_chunk_carries_only_what_was_not_sent() {
        let call = ToolCall {
            id: "call-w".into(),
            tool_type: "function".into(),
            function: FunctionCall {
                name: "get_weather".into(),
                arguments: "{\"city\":\"Oslo\"}".into(),
            },
        };
        let turn = PriorTurnTotals {
            iterations: 2,
            mcp_tools_called: vec!["fs__read".into()],
            ..Default::default()
        };
        let withheld = client_finish_chunk(&[&call], true, Vec::new(), &turn);
        let calls = withheld.choices[0].delta.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].index, 0);
        assert_eq!(
            calls[0].function.as_ref().unwrap().arguments.as_deref(),
            Some("{\"city\":\"Oslo\"}")
        );
        assert_eq!(
            withheld.choices[0].finish_reason.as_deref(),
            Some("tool_calls")
        );
        assert_eq!(
            withheld.extensions.as_ref().unwrap()["mcp_via_llm"]["mcp_tools_called"],
            serde_json::json!(["fs__read"])
        );

        let streamed = client_finish_chunk(&[&call], false, Vec::new(), &turn);
        assert!(
            streamed.choices[0].delta.tool_calls.is_none(),
            "streamed deltas are not repeated"
        );
        assert_eq!(
            streamed.choices[0].finish_reason.as_deref(),
            Some("tool_calls")
        );
    }

    fn text_chunk(id: &str, text: &str) -> CompletionChunk {
        let mut c = chunk(delta(Some(text), None));
        c.id = id.into();
        c
    }

    #[test]
    fn each_llm_call_gets_chunk_ids_of_its_own() {
        let mut ids = CallIds::default();
        ids.start_call();
        let mut a = text_chunk("same", "a");
        let mut b = text_chunk("same", "b");
        ids.stamp(&mut a);
        ids.stamp(&mut b);
        assert_eq!((a.id.as_str(), b.id.as_str()), ("same", "same"));

        // The next call reuses the id: its chunks go out under a new one,
        // the same for all of them.
        ids.start_call();
        let mut c = text_chunk("same", "c");
        let mut d = text_chunk("same", "d");
        let mut other = text_chunk("fresh", "e");
        ids.stamp(&mut c);
        ids.stamp(&mut d);
        ids.stamp(&mut other);
        assert_ne!(c.id, "same");
        assert_eq!(c.id, d.id);
        assert_eq!(other.id, "fresh", "an unused id is kept");

        // A third call reusing it again gets yet another id.
        ids.start_call();
        let mut e = text_chunk("same", "f");
        ids.stamp(&mut e);
        assert!(e.id != "same" && e.id != c.id, "{}", e.id);
    }

    #[test]
    fn chat_text_of_several_messages_is_joined_with_a_blank_line() {
        let mut reply = JoinedReply::new(true);
        let mut first = text_chunk("c", "Let me look.");
        reply.join(&mut first);
        reply.end_message();
        // Role-only and empty chunks do not take the separator.
        let mut role = chunk(delta(None, None));
        reply.join(&mut role);
        let mut second = text_chunk("c", "It says 42");
        reply.join(&mut second);
        let mut third = text_chunk("c", ".");
        reply.join(&mut third);
        assert_eq!(
            second.choices[0].delta.content.as_deref(),
            Some("\n\nIt says 42")
        );
        assert_eq!(third.choices[0].delta.content.as_deref(), Some("."));
        assert_eq!(reply.text().as_deref(), Some("Let me look.\n\nIt says 42."));

        // Nothing before the tools ran: no separator.
        let mut quiet = JoinedReply::new(true);
        quiet.end_message();
        let mut only = text_chunk("c", "Answer");
        quiet.join(&mut only);
        assert_eq!(only.choices[0].delta.content.as_deref(), Some("Answer"));

        // Responses keeps its messages apart.
        let mut apart = JoinedReply::new(false);
        let mut a = text_chunk("c", "A");
        apart.join(&mut a);
        apart.end_message();
        let mut b = text_chunk("c", "B");
        apart.join(&mut b);
        assert_eq!(b.choices[0].delta.content.as_deref(), Some("B"));
        assert_eq!(apart.text(), None);
    }

    fn upstream(texts: &[&'static str]) -> ChunkStream {
        Box::pin(futures::stream::iter(
            texts
                .iter()
                .map(|t| Ok(text_chunk("u", t)))
                .collect::<Vec<_>>(),
        ))
    }

    async fn texts_of(stream: ChunkStream) -> Vec<Result<String, String>> {
        stream
            .map(|item| {
                item.map(|c| c.choices[0].delta.content.clone().unwrap_or_default())
                    .map_err(|e| e.to_string())
            })
            .collect()
            .await
    }

    #[tokio::test]
    async fn pass_through_waits_for_the_guardrail_verdict() {
        // Denied: the client gets the error and none of the text.
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let gate = tokio::spawn(async move { rx.await.unwrap() }).into();
        let mut gated = gated_stream(upstream(&["secret ", "text"]), Some(gate));
        let early = tokio::time::timeout(std::time::Duration::from_millis(50), gated.next()).await;
        assert!(early.is_err(), "nothing is released before the verdict");
        tx.send(Err("blocked".into())).unwrap();
        let out: Vec<_> = gated.collect().await;
        assert_eq!(out.len(), 1, "{out:?}");
        // What a non-streaming request gets for a denial.
        let Some(Err(lr_types::AppError::Classified {
            status,
            error_type,
            code,
            message,
        })) = out.into_iter().next()
        else {
            panic!("a classified denial");
        };
        assert_eq!(
            (status, error_type.as_str(), code.as_deref()),
            (403, "permission_error", Some("guardrail_denied"))
        );
        assert!(message.contains("blocked"), "{message}");

        // Allowed: everything, in order.
        let gate = tokio::spawn(async { Ok(()) }).into();
        let out = texts_of(gated_stream(upstream(&["a", "b", "c"]), Some(gate))).await;
        assert_eq!(out, [Ok("a".into()), Ok("b".into()), Ok("c".into())]);

        // No gate: the stream itself.
        let out = texts_of(gated_stream(upstream(&["x"]), None)).await;
        assert_eq!(out, [Ok("x".into())]);
    }

    /// A native Responses upstream's raw envelope never leaves the loop;
    /// other extensions stay, and a chunk left with nothing is empty.
    #[test]
    fn native_envelopes_are_stripped() {
        let key = lr_providers::openai_responses::NATIVE_RESPONSES_SSE_EXT_KEY;
        let mut only_native = chunk(delta(None, None));
        only_native.choices.clear();
        only_native.extensions =
            Some([(key.to_string(), json!({"type": "response.created"}))].into());
        strip_native_envelope(&mut only_native);
        assert!(only_native.extensions.is_none());
        assert!(chunk_is_empty(&only_native));

        let mut with_usage = text_chunk("c", "hi");
        with_usage.extensions = Some(
            [
                (key.to_string(), json!({})),
                ("usage".to_string(), json!({"prompt_tokens": 1})),
            ]
            .into(),
        );
        strip_native_envelope(&mut with_usage);
        let extensions = with_usage.extensions.unwrap();
        assert!(!extensions.contains_key(key));
        assert!(extensions.contains_key("usage"));
    }

    #[tokio::test]
    async fn held_chunks_go_out_only_when_released() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut outbox = Outbox::new(&tx, true);
        assert!(outbox.send(text_chunk("c", "one")).await);
        assert!(outbox.send(text_chunk("c", "two")).await);
        assert!(rx.try_recv().is_err(), "held while the verdict is pending");
        assert!(outbox.release().await);
        assert!(outbox.send(text_chunk("c", "three")).await);
        let got: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|c| c.unwrap().choices[0].delta.content.clone().unwrap())
            .collect();
        assert_eq!(got, ["one", "two", "three"]);
    }
}
