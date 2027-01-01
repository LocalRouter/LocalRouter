use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::protocol::{
    JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, McpTool,
};
use crate::transport::SessionTransportSet;
use lr_types::{AppError, AppResult};

use super::merger::merge_tools;
use super::router::{broadcast_request, separate_results};
use super::session::GatewaySession;
use super::types::*;

use super::access_control::{self, FirewallCheckContext, FirewallCheckResult};
use super::firewall::{self, FirewallApprovalAction, McpItem};
use super::gateway::McpGateway;

/// Which indexing settings govern a tool response.
#[derive(Clone, Copy)]
enum IndexingScope<'a> {
    /// Upstream MCP server tool (`gateway_indexing`, keyed by server slug)
    Gateway,
    /// Built-in virtual server tool (`virtual_indexing`, keyed by server id)
    Virtual { server_id: &'a str },
}

/// Result of a firewall access decision check
pub enum FirewallDecisionResult {
    /// Proceed with the original request unchanged
    Proceed,
    /// Proceed but apply edits from the user
    ProceedWithEdits {
        edited_arguments: Option<serde_json::Value>,
    },
    /// Block the request with this error response
    Blocked(JsonRpcResponse),
}

impl McpGateway {
    /// Send a tool call to a backend, resolving MRTR `input_required`
    /// rounds (2026-07-28, SEP-2322) via the elicitation manager.
    ///
    /// Legacy backends return plain results and take the fast path
    /// unchanged. Only elicitation input requests are supported — sampling
    /// is deprecated in 2026-07-28 and never had an input-request shape
    /// LocalRouter forwards. At most three input rounds are resolved. A client
    /// that cancels meanwhile withdraws the input popup, and the call is not
    /// sent again.
    pub(crate) async fn send_tool_call_with_mrtr(
        &self,
        transports: &Arc<SessionTransportSet>,
        server_id: &str,
        mut request: JsonRpcRequest,
        session_key: &str,
        cancellation: &Option<super::session_lifecycle::RunningRequest>,
    ) -> AppResult<JsonRpcResponse> {
        const MAX_INPUT_ROUNDS: usize = 3;

        for _round in 0..=MAX_INPUT_ROUNDS {
            let response = match transports.send_request(server_id, request.clone()).await {
                Err(AppError::McpSessionExpired) => {
                    // A 404 with a negotiated session ID means the server did
                    // not execute this call. Repair and retry just this explicit
                    // rejection; never replay a timeout or broken response stream.
                    let session = self.sessions.get(session_key).map(|s| s.value().clone());
                    let Some(session) = session else {
                        return Err(AppError::McpSessionExpired);
                    };
                    self.recover_session_servers(&session, vec![server_id.to_string()])
                        .await;
                    if transports.needs_reconnect(server_id).await {
                        return Err(AppError::McpSessionExpired);
                    }
                    transports.send_request(server_id, request.clone()).await?
                }
                other => other?,
            };

            let Some(result) = response.result.as_ref() else {
                return Ok(response);
            };
            if result.get("resultType").and_then(|v| v.as_str())
                != Some(crate::protocol::RESULT_TYPE_INPUT_REQUIRED)
            {
                return Ok(response);
            }

            let request_state = result.get("requestState").cloned();
            let input_requests = result
                .get("inputRequests")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if input_requests.is_empty() {
                return Err(AppError::Mcp(format!(
                    "Backend {} returned input_required without inputRequests",
                    server_id
                )));
            }

            tracing::info!(
                "Backend {} requires input ({} request(s)); resolving via elicitation",
                server_id,
                input_requests.len()
            );

            let mut input_responses = Vec::new();
            for input_request in &input_requests {
                let id = input_request.get("id").cloned().unwrap_or(Value::Null);
                let method = input_request
                    .get("method")
                    .and_then(|v| v.as_str())
                    .unwrap_or("elicitation/create");
                let params = input_request
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                if !method.starts_with("elicitation/") {
                    return Err(AppError::Mcp(format!(
                        "Backend {} requested unsupported input kind '{}' \
                         (only elicitation is supported; sampling is deprecated in 2026-07-28)",
                        server_id, method
                    )));
                }

                if !self.elicitation_offered(session_key).await {
                    input_responses.push(json!({ "id": id, "response": { "action": "decline" } }));
                    continue;
                }

                let message = params
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Server requests input")
                    .to_string();
                let schema = params
                    .get("requestedSchema")
                    .or_else(|| params.get("schema"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                let answer = unless_cancelled(
                    cancellation,
                    self.elicitation_manager.request_input_for_session(
                        server_id.to_string(),
                        Some(session_key.to_string()),
                        crate::protocol::ElicitationRequest { message, schema },
                        None,
                    ),
                )
                .await;
                let Some(answer) = answer else {
                    return Ok(request_cancelled(request.id));
                };

                let response_value = match answer {
                    Ok(resp) => json!({ "action": "accept", "content": resp.data }),
                    Err(e) => {
                        tracing::warn!("MRTR elicitation for backend {} failed: {}", server_id, e);
                        json!({ "action": "decline" })
                    }
                };
                input_responses.push(json!({ "id": id, "response": response_value }));
            }

            if is_cancelled(cancellation) {
                return Ok(request_cancelled(request.id));
            }

            // Retry the original call carrying the collected responses and
            // the echoed request state.
            let params = request.params.get_or_insert_with(|| json!({}));
            if let Some(obj) = params.as_object_mut() {
                obj.insert("inputResponses".to_string(), Value::Array(input_responses));
                if let Some(state) = &request_state {
                    obj.insert("requestState".to_string(), state.clone());
                }
            }
        }

        Err(AppError::Mcp(format!(
            "Backend {} still required input after {} MRTR rounds",
            server_id, MAX_INPUT_ROUNDS
        )))
    }

    /// Whether a server may ask the user for input in this session.
    async fn elicitation_offered(&self, session_key: &str) -> bool {
        if matches!(
            *self.live_elicitation_mode.read(),
            lr_config::ElicitationMode::Off
        ) {
            return false;
        }
        match self.get_session(session_key) {
            Some(session) => session.read().await.client_mode != lr_config::ClientMode::LlmOnly,
            None => true,
        }
    }

    /// Handle tools/list request
    pub(crate) async fn handle_tools_list(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let session_read = session.read().await;

        // Check cache
        if let Some(cached) = &session_read.cached_tools {
            if cached.is_valid() {
                let filtered = session_read.visible_tools(&cached.data);
                let mut tools: Vec<serde_json::Value> = filtered
                    .iter()
                    .map(|t| serde_json::to_value(t).unwrap_or_default())
                    .collect();

                // Append tools from virtual servers
                self.append_virtual_server_tools(&mut tools, &session_read);
                let result =
                    session_read.with_initialization_failures(cached.result("tools", &tools));
                drop(session_read);

                tracing::info!("handle_tools_list CACHED: returning {} tools", tools.len(),);

                return Ok(JsonRpcResponse::success(
                    request.id.unwrap_or(Value::Null),
                    result,
                ));
            }
        }

        drop(session_read);

        let tools = self
            .refresh_tools_catalog(&session, request.clone())
            .await?;

        // Check if there were any failures during fetch
        let session_read = session.read().await;
        let failures = session_read
            .cached_tools
            .as_ref()
            .map(|cache| cache.failures.clone())
            .unwrap_or_default();
        let filtered = session_read.visible_tools(&tools);
        let mut all_tools: Vec<serde_json::Value> = filtered
            .iter()
            .map(|t| serde_json::to_value(t).unwrap_or_default())
            .collect();

        // Append tools from virtual servers
        self.append_virtual_server_tools(&mut all_tools, &session_read);
        drop(session_read);

        let mut result = json!({"tools": all_tools});
        if !failures.is_empty() {
            result["_meta"] = json!({
                "partial_failure": true,
                "failures": failures
            });
        }

        let result = session.read().await.with_initialization_failures(result);
        Ok(JsonRpcResponse::success(
            request.id.unwrap_or(Value::Null),
            result,
        ))
    }

    /// Fetch the merged tool list from the session's servers and store it as
    /// the session's tool mappings, cache, and failures.
    pub(crate) async fn refresh_tools_catalog(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<Vec<NamespacedTool>> {
        let (allowed_servers, transports) = {
            let session_read = session.read().await;
            (
                session_read.allowed_servers.clone(),
                session_read
                    .transports
                    .clone()
                    .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?,
            )
        };

        let (mut tools, failures) = self
            .fetch_and_merge_tools(&allowed_servers, request, &transports)
            .await?;

        {
            let state = session.read().await;
            self.remember_discovery(
                &state,
                &state.allowed_servers,
                "tools",
                &mut tools,
                &failures,
                |item| (&item.server_id, &item.original_name),
            );
        }

        let mut session_write = session.write().await;
        session_write.update_tool_mappings(&tools, &failures);
        session_write.last_broadcast_failures = failures.clone();
        let cache_ttl = session_write.cache_ttl_manager.get_ttl();
        session_write.cached_tools =
            Some(CachedList::new(tools.clone(), cache_ttl).with_failures(failures));

        Ok(tools)
    }

    /// Fetch and merge tools from servers
    pub(crate) async fn fetch_and_merge_tools(
        &self,
        server_ids: &[String],
        request: JsonRpcRequest,
        transports: &Arc<SessionTransportSet>,
    ) -> AppResult<(Vec<NamespacedTool>, Vec<ServerFailure>)> {
        let timeout = Duration::from_secs(self.config.server_timeout_seconds);
        let max_retries = self.config.max_retry_attempts;
        let deadline = tokio::time::Instant::now() + timeout;

        let results =
            broadcast_request(server_ids, request, transports, timeout, max_retries).await;

        let (successes, mut failures) = separate_results(results);

        // Even if every server failed, return an empty list plus failures:
        // virtual tools (skills, search, ...) are still served, and callers
        // report the failures as partial_failure metadata.
        if successes.is_empty() && !failures.is_empty() {
            tracing::warn!(
                "tools/list: all {} servers failed to respond",
                failures.len()
            );
        }

        // Parse tools from results, exhausting pagination for each server
        let mut server_tools: Vec<(String, Vec<McpTool>)> = Vec::new();

        for (server_id, value) in successes {
            let Some(mut all_items) = value
                .get("tools")
                .and_then(|v| serde_json::from_value::<Vec<McpTool>>(v.clone()).ok())
            else {
                failures.push(ServerFailure {
                    server_id,
                    error: "Invalid tools catalog response".into(),
                });
                continue;
            };
            let mut complete = true;

            // Exhaust pagination if the server returned a nextCursor
            let mut next_cursor = value
                .get("nextCursor")
                .and_then(|c| c.as_str())
                .map(|s| s.to_string());
            let mut page = 1u32;
            const MAX_PAGES: u32 = 100;

            while let Some(cursor) = next_cursor.take() {
                if page >= MAX_PAGES {
                    tracing::warn!(
                        "tools/list pagination: hit max page limit ({}) for server {}",
                        MAX_PAGES,
                        server_id
                    );
                    complete = false;
                    break;
                }

                let page_request = JsonRpcRequest::new(
                    Some(json!(format!("page-{}", page))),
                    "tools/list".to_string(),
                    Some(json!({ "cursor": cursor })),
                );

                match tokio::time::timeout_at(
                    deadline,
                    transports.send_request(&server_id, page_request),
                )
                .await
                {
                    Ok(Ok(response)) => {
                        if response.error.is_some()
                            || response
                                .result
                                .as_ref()
                                .and_then(|r| r.get("tools"))
                                .and_then(|v| {
                                    serde_json::from_value::<Vec<McpTool>>(v.clone()).ok()
                                })
                                .is_none()
                        {
                            complete = false;
                            break;
                        }
                        if let Some(result) = &response.result {
                            if let Some(tools) = result.get("tools").and_then(|t| {
                                serde_json::from_value::<Vec<McpTool>>(t.clone()).ok()
                            }) {
                                all_items.extend(tools);
                            }
                            next_cursor = result
                                .get("nextCursor")
                                .and_then(|c| c.as_str())
                                .map(|s| s.to_string());
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(
                            "tools/list pagination error for server {} (page {}): {}",
                            server_id,
                            page,
                            e
                        );
                        complete = false;
                        break;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "tools/list pagination timeout for server {} (page {})",
                            server_id,
                            page
                        );
                        complete = false;
                        break;
                    }
                }

                page += 1;
            }

            if !complete {
                failures.push(ServerFailure {
                    server_id,
                    error: "Incomplete tools catalog pagination".into(),
                });
                continue;
            }

            if !all_items.is_empty() {
                if page > 1 {
                    tracing::info!(
                        "tools/list: fetched {} tools from server {} across {} pages",
                        all_items.len(),
                        server_id,
                        page
                    );
                }
                server_tools.push((server_id, all_items));
            }
        }

        // Build server ID to human-readable name mapping
        let name_mapping = self.build_server_id_to_name_mapping(server_ids);

        Ok((
            merge_tools(server_tools, &failures, Some(&name_mapping)),
            failures,
        ))
    }

    /// Handle tools/call request
    pub(crate) async fn handle_tools_call(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let mut request = request;
        // With references where the client sent them.
        let mut sent = None;
        if let Some(context) = lr_types::secret_context::current() {
            let params = request.params.as_mut();
            let tool = params.as_ref().and_then(|p| p["name"].as_str());
            let tool = tool.unwrap_or_default().to_string();
            if let Some(arguments) = params.and_then(|p| p.get_mut("arguments")) {
                sent = Some(arguments.clone());
                context.restore_for_tool(arguments, &tool).await?;
            }
        }
        let cancellation = self.track_request(&session, request.id.as_ref()).await;
        // Extract tool name from params
        let tool_name = match request
            .params
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        {
            Some(name) => name.to_string(),
            None => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::invalid_params("Missing tool name in params"),
                ));
            }
        };

        // Check virtual servers
        let matching_vs = {
            let virtual_servers = self.virtual_servers.read();
            virtual_servers
                .iter()
                .find(|vs| vs.owns_tool(&tool_name))
                .cloned()
        };
        if let Some(vs) = matching_vs {
            tracing::debug!(
                "Gateway tool call dispatched to virtual server: tool={}, vs={}",
                tool_name,
                vs.display_name()
            );
            return self
                .dispatch_virtual_tool_call(vs, session, &tool_name, request, sent, cancellation)
                .await;
        }

        // Look up tool in session mapping to get server_id (UUID) and original_name
        // The mapping stores: namespaced_name -> (server_id, original_name)
        // where namespaced_name uses human-readable server name but server_id is the UUID for routing
        // Protected arguments are checked against the tool's input schema,
        // which only the cached list has.
        let needs_schema = lr_types::secret_context::current()
            .is_some_and(|context| context.validates_arguments());
        let lookup = || async {
            let state = session.read().await;
            let mapped = state.tool_mapping.get(&tool_name).cloned();
            let schema = state
                .cached_tools
                .as_ref()
                .filter(|_| needs_schema)
                .and_then(|cache| cache.data.iter().find(|tool| tool.name == tool_name))
                .map(|tool| tool.input_schema.clone());
            (mapped, schema)
        };
        let (mut mapped, mut protected_schema) = lookup().await;
        // tools/list fills both. Clients may call a tool from a list they
        // fetched on an earlier session (reconnect, session expiry, server
        // restart), and a server may have invalidated the cached list since,
        // so refresh once before failing.
        if mapped.is_none() || (needs_schema && protected_schema.is_none()) {
            let list_request = JsonRpcRequest::new(
                Some(json!("_tools_call_lookup")),
                "tools/list".to_string(),
                None,
            );
            match self.refresh_tools_catalog(&session, list_request).await {
                Ok(_) => (mapped, protected_schema) = lookup().await,
                Err(e) => tracing::warn!(
                    "tools/call: refreshing tool list for {} failed: {}",
                    tool_name,
                    e
                ),
            }
        }
        let Some((server_id, original_name)) = mapped else {
            // A tool whose server failed to start is not "not found": say
            // which server is down and why, so the model stops retrying.
            let failures = session.read().await.last_broadcast_failures.clone();
            let unavailable = self.build_unavailable_server_infos(&failures);
            let error = match unavailable_server_error(&tool_name, &unavailable) {
                Some(message) => JsonRpcError::new(crate::protocol::TOOL_NOT_FOUND, message, None),
                None => JsonRpcError::tool_not_found(&tool_name),
            };
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                error,
            ));
        };

        if needs_schema && protected_schema.is_none() {
            return Err(AppError::InvalidParams(
                "Protected tool has no input schema".into(),
            ));
        }
        if let Some(schema) = &protected_schema {
            let arguments = request
                .params
                .as_ref()
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or(json!({}));
            lr_secret_scanner::schema::validate(schema, &arguments)?;
        }

        // Firewall check for MCP tools
        // Pass both namespaced name (for session tracking/display) and original name (for permission lookup)
        let firewall_result = unless_cancelled(
            &cancellation,
            self.check_firewall_mcp_tool(
                &session,
                &tool_name,
                &original_name,
                &server_id,
                &request,
            ),
        )
        .await;
        let Some(firewall_result) = firewall_result else {
            return Ok(request_cancelled(request.id));
        };
        let firewall_result = firewall_result?;

        if let FirewallDecisionResult::Blocked(resp) = &firewall_result {
            return Ok(resp.clone());
        }

        // Capture firewall action for monitor event before destructuring
        let mon_firewall_action = match &firewall_result {
            FirewallDecisionResult::Proceed => None,
            FirewallDecisionResult::ProceedWithEdits { .. } => {
                Some("proceed_with_edits".to_string())
            }
            FirewallDecisionResult::Blocked(_) => Some("blocked".to_string()),
        };

        // Transform request: Strip namespace
        let mut transformed_request = request.clone();
        if let Some(params) = transformed_request.params.as_mut() {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("name".to_string(), json!(original_name));
            }
        }

        // Apply edited arguments from firewall edit mode
        if let FirewallDecisionResult::ProceedWithEdits {
            edited_arguments: Some(new_args),
        } = firewall_result
        {
            sent = None;
            if let Some(params) = transformed_request.params.as_mut() {
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("arguments".to_string(), new_args);
                }
            }
        }

        if let Some(context) = lr_types::secret_context::current() {
            if let Some(arguments) = transformed_request
                .params
                .as_mut()
                .and_then(|p| p.get_mut("arguments"))
            {
                context.restore_for_tool(arguments, &tool_name).await?;
                if let Some(schema) = &protected_schema {
                    lr_secret_scanner::schema::validate(schema, arguments)?;
                }
            }
            let s = session.read().await;
            let check = access_control::check_needs_approval(&FirewallCheckContext::McpTool {
                permissions: &s.mcp_permissions,
                server_id: &server_id,
                original_tool_name: &original_name,
                session_approved: s.firewall_session_approvals.contains(&tool_name),
                session_denied: s.firewall_session_denials.contains(&tool_name),
            });
            if s.client_id != "internal-test" && check == FirewallCheckResult::Deny {
                return Err(AppError::InvalidParams(
                    "Protected tool call denied by effective permissions".into(),
                ));
            }
        }

        tracing::info!(
            "Gateway routing tools/call to server {}: tool={}, request_id={:?}",
            server_id,
            original_name,
            transformed_request.id
        );

        let transports = {
            let session_read = session.read().await;
            session_read
                .transports
                .clone()
                .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?
        };

        // Track the call for cancellation forwarding
        let pending_guard = super::session::PendingCallGuard::track(
            &session,
            transformed_request.id.as_ref(),
            &server_id,
        )
        .await;

        // From here on a cancellation is forwarded to the server
        if is_cancelled(&cancellation) {
            return Ok(request_cancelled(transformed_request.id));
        }

        // Emit pending monitor event for MCP tool call
        let (mon_client_id, mon_client_name, mon_session_id) = {
            let s = session.read().await;
            (
                Some(s.client_id.clone()),
                Some(s.client_name.clone()),
                s.monitor_session_id.clone(),
            )
        };
        let accepted = transformed_request.params.as_ref();
        let accepted = accepted.and_then(|p| p.get("arguments"));
        let arguments = sent.or_else(|| accepted.cloned()).unwrap_or(Value::Null);
        let mon_event_id = self.emit_monitor_event(
            lr_monitor::MonitorEventType::McpToolCall,
            mon_client_id,
            mon_client_name,
            mon_session_id,
            lr_monitor::MonitorEventData::McpToolCall {
                tool_name: tool_name.clone(),
                server_id: server_id.clone(),
                server_name: None,
                arguments,
                firewall_action: mon_firewall_action,
                latency_ms: None,
                success: None,
                response_preview: None,
                error: None,
            },
            lr_monitor::EventStatus::Pending,
            None,
        );

        let tool_call_start = std::time::Instant::now();

        // Route to server. Stateless (2026-07-28) backends may answer with
        // resultType: "input_required" (MRTR, SEP-2322); those rounds are
        // resolved through the elicitation manager before returning.
        let session_key_for_mrtr = { session.read().await.session_key.clone() };
        let mut result = self
            .send_tool_call_with_mrtr(
                &transports,
                &server_id,
                transformed_request,
                &session_key_for_mrtr,
                &cancellation,
            )
            .await;

        drop(pending_guard);

        if let Ok(response) = result.as_mut() {
            self.protect_model_response(response).await?;
        }
        if let (Some(context), Err(error)) = (lr_types::secret_context::current(), result.as_mut())
        {
            let message = match error {
                AppError::Mcp(message)
                | AppError::Provider(message)
                | AppError::Router(message)
                | AppError::Internal(message)
                | AppError::InvalidParams(message) => Some(message),
                _ => None,
            };
            if let Some(message) = message {
                let mut value = Value::String(message.clone());
                lr_types::secret_context::prepare(&context, &mut value).await?;
                *message = value.as_str().unwrap_or_default().into();
            }
        }
        let tool_call_latency = tool_call_start.elapsed().as_millis() as u64;

        // Update the monitor event with response data
        match &result {
            Ok(response) => {
                tracing::info!(
                    "Gateway received response from server {}: response_id={:?}, has_error={}",
                    server_id,
                    response.id,
                    response.error.is_some()
                );

                let response_preview = response
                    .result
                    .as_ref()
                    .map(|r| serde_json::to_string_pretty(r).unwrap_or_default())
                    .unwrap_or_default();
                let error_msg = response
                    .error
                    .as_ref()
                    .map(|e| e.message.clone())
                    .or_else(|| {
                        response.is_tool_error().then(|| {
                            "Upstream MCP tool returned an error; inspect the tool result"
                                .to_string()
                        })
                    });
                let success = response.error.is_none() && !response.is_tool_error();
                let status = if success {
                    lr_monitor::EventStatus::Complete
                } else {
                    lr_monitor::EventStatus::Error
                };
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = status;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms: ref mut lm,
                            success: ref mut s,
                            response_preview: ref mut rp,
                            error: ref mut e,
                            ..
                        } = &mut event.data
                        {
                            *lm = Some(tool_call_latency);
                            *s = Some(success);
                            *rp = Some(response_preview);
                            *e = error_msg;
                        }
                    }),
                );
            }
            Err(e) => {
                tracing::error!(
                    "Gateway failed to get response from server {}: {}",
                    server_id,
                    e
                );

                let err_msg = e.to_string();
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Error;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms: ref mut lm,
                            success: ref mut s,
                            response_preview: ref mut rp,
                            error: ref mut er,
                            ..
                        } = &mut event.data
                        {
                            *lm = Some(tool_call_latency);
                            *s = Some(false);
                            *rp = Some(String::new());
                            *er = Some(err_msg);
                        }
                    }),
                );
            }
        }

        // Context management: compress large responses
        if let Ok(response) = result {
            let compressed = self
                .maybe_compress_response(&session, &tool_name, response, IndexingScope::Gateway)
                .await;
            Ok(compressed)
        } else {
            result
        }
    }

    /// Let the client cancel this request until the guard drops. `None` for a
    /// request without an id.
    pub(crate) async fn track_request(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        id: Option<&Value>,
    ) -> Option<super::session_lifecycle::RunningRequest> {
        let id = super::session::pending_request_key(id.filter(|id| !id.is_null())?);
        let session_key = session.read().await.session_key.clone();
        Some(self.running_requests.track(&session_key, &id))
    }

    /// Check access control for an MCP tool call.
    /// Returns a `FirewallDecisionResult` indicating whether to proceed, apply edits, or block.
    ///
    /// `tool_name` is the namespaced name (e.g. `filesystem__write_file`) used for session tracking.
    /// `original_tool_name` is the raw name (e.g. `write_file`) used for permission lookup.
    /// `server_id` is the UUID used for permission lookup and routing.
    async fn check_firewall_mcp_tool(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        tool_name: &str,
        original_tool_name: &str,
        server_id: &str,
        request: &JsonRpcRequest,
    ) -> AppResult<FirewallDecisionResult> {
        let session_read = session.read().await;

        // Bypass firewall for internal test client (Try It Out UI).
        // The test client is for testing tool behavior, not permission enforcement.
        if session_read.client_id == "internal-test" {
            drop(session_read);
            return Ok(FirewallDecisionResult::Proceed);
        }

        let ctx = FirewallCheckContext::McpTool {
            permissions: &session_read.mcp_permissions,
            server_id,
            original_tool_name,
            session_approved: session_read.firewall_session_approvals.contains(tool_name),
            session_denied: session_read.firewall_session_denials.contains(tool_name),
        };
        let result = access_control::check_needs_approval(&ctx);
        let client_id = session_read.client_id.clone();
        drop(session_read);

        self.apply_firewall_result(
            session,
            result,
            &client_id,
            tool_name,
            server_id,
            request,
            Some(firewall::InterceptCategory::Mcp),
            None,
        )
        .await
    }

    /// Check access to a resource or prompt, asking the user where the
    /// client's permission says so. `name` is what the popup shows.
    pub(crate) async fn check_firewall_mcp_item(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        server_id: &str,
        name: &str,
        item: McpItem,
        request: &JsonRpcRequest,
    ) -> AppResult<FirewallDecisionResult> {
        let (result, client_id) = {
            let session_read = session.read().await;
            if session_read.client_id == "internal-test" {
                return Ok(FirewallDecisionResult::Proceed);
            }
            let key = item.session_key(server_id);
            let ctx = FirewallCheckContext::McpItem {
                permissions: &session_read.mcp_permissions,
                server_id,
                item: &item,
                session_approved: session_read.firewall_session_approvals.contains(&key),
                session_denied: session_read.firewall_session_denials.contains(&key),
            };
            (
                access_control::check_needs_approval(&ctx),
                session_read.client_id.clone(),
            )
        };
        self.apply_firewall_result(
            session,
            result,
            &client_id,
            name,
            server_id,
            request,
            None,
            Some(item),
        )
        .await
    }

    /// Apply a unified FirewallCheckResult, returning a FirewallDecisionResult.
    ///
    /// For Allow/Deny, returns immediately. For Ask, requests user approval via popup.
    async fn apply_firewall_result(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        result: FirewallCheckResult,
        client_id: &str,
        tool_name: &str,
        server_or_skill_name: &str,
        request: &JsonRpcRequest,
        intercept_category: Option<firewall::InterceptCategory>,
        item: Option<McpItem>,
    ) -> AppResult<FirewallDecisionResult> {
        let what = match &item {
            None => "Tool call",
            Some(McpItem::Resource { .. }) => "Resource",
            Some(McpItem::Prompt { .. }) => "Prompt",
        };
        // Answers for the session are kept under this
        let approval_key = match &item {
            None => tool_name.to_string(),
            Some(item) => item.session_key(server_or_skill_name),
        };
        // Monitor intercept: override Allow → Ask if intercept rule matches
        let result = if result == FirewallCheckResult::Allow
            && intercept_category
                .is_some_and(|category| self.firewall_manager.should_intercept(client_id, category))
        {
            tracing::info!(
                "Monitor intercept: overriding Allow → Ask for tool {} (client={})",
                tool_name,
                client_id
            );
            FirewallCheckResult::Ask
        } else {
            result
        };

        match result {
            FirewallCheckResult::Allow => Ok(FirewallDecisionResult::Proceed),
            FirewallCheckResult::Deny => {
                tracing::info!(
                    "Firewall denied tool call: client={}, tool={}",
                    client_id,
                    tool_name
                );
                Ok(FirewallDecisionResult::Blocked(JsonRpcResponse::error(
                    request.id.clone().unwrap_or(Value::Null),
                    JsonRpcError::custom(
                        -32600,
                        format!("{what} '{tool_name}' denied by firewall policy"),
                        None,
                    ),
                )))
            }
            FirewallCheckResult::Ask => {
                // Get client name for display
                let client_name = {
                    let session_read = session.read().await;
                    let name = session_read.client_name.clone();
                    if name.is_empty() {
                        session_read.client_id.clone()
                    } else {
                        name
                    }
                };

                // Extract arguments preview (truncated) and full arguments
                let mut full_arguments = request
                    .params
                    .as_ref()
                    .and_then(|p| p.get("arguments"))
                    .cloned();

                if let (Some(context), Some(arguments)) =
                    (lr_types::secret_context::current(), full_arguments.as_mut())
                {
                    context.protect(arguments)?;
                }
                let arguments_preview = full_arguments
                    .as_ref()
                    .map(|args| firewall::truncate_arguments_preview(args, 200))
                    .unwrap_or_else(|| "{}".to_string());

                tracing::info!(
                    "Firewall requesting approval: client={}, tool={}, server/skill={}",
                    client_id,
                    tool_name,
                    server_or_skill_name
                );

                // Request approval (blocks until user responds or timeout)
                let response = match item {
                    None => {
                        self.firewall_manager
                            .request_approval(
                                client_id.to_string(),
                                client_name,
                                tool_name.to_string(),
                                server_or_skill_name.to_string(),
                                arguments_preview,
                                None,
                                full_arguments,
                            )
                            .await?
                    }
                    Some(item) => {
                        self.firewall_manager
                            .request_mcp_item_approval(
                                client_id.to_string(),
                                client_name,
                                tool_name.to_string(),
                                server_or_skill_name.to_string(),
                                item,
                                arguments_preview,
                                full_arguments,
                            )
                            .await?
                    }
                };

                let edited_arguments = response.edited_arguments;

                match response.action {
                    FirewallApprovalAction::AllowOnce => {
                        tracing::info!(
                            "Firewall: tool {} allowed once (client={})",
                            tool_name,
                            client_id
                        );
                        if edited_arguments.is_some() {
                            Ok(FirewallDecisionResult::ProceedWithEdits { edited_arguments })
                        } else {
                            Ok(FirewallDecisionResult::Proceed)
                        }
                    }
                    FirewallApprovalAction::AllowSession => {
                        tracing::info!(
                            "Firewall: tool {} allowed for session (client={})",
                            tool_name,
                            client_id
                        );
                        let mut session_write = session.write().await;
                        session_write
                            .firewall_session_approvals
                            .insert(approval_key);
                        if edited_arguments.is_some() {
                            Ok(FirewallDecisionResult::ProceedWithEdits { edited_arguments })
                        } else {
                            Ok(FirewallDecisionResult::Proceed)
                        }
                    }
                    FirewallApprovalAction::Allow1Minute
                    | FirewallApprovalAction::Allow1Hour
                    | FirewallApprovalAction::AllowPermanent
                    | FirewallApprovalAction::AllowCategories => {
                        tracing::info!(
                            "Firewall: tool {} allowed ({:?}, client={})",
                            tool_name,
                            response.action,
                            client_id
                        );
                        if edited_arguments.is_some() {
                            Ok(FirewallDecisionResult::ProceedWithEdits { edited_arguments })
                        } else {
                            Ok(FirewallDecisionResult::Proceed)
                        }
                    }
                    FirewallApprovalAction::Deny => {
                        tracing::info!(
                            "Firewall: user denied tool {} (client={})",
                            tool_name,
                            client_id
                        );
                        Ok(FirewallDecisionResult::Blocked(JsonRpcResponse::error(
                            request.id.clone().unwrap_or(Value::Null),
                            JsonRpcError::custom(
                                -32600,
                                format!("{what} '{tool_name}' denied by user"),
                                None,
                            ),
                        )))
                    }
                    FirewallApprovalAction::DenySession => {
                        tracing::info!(
                            "Firewall: tool {} denied for session (client={})",
                            tool_name,
                            client_id
                        );
                        let mut session_write = session.write().await;
                        session_write.firewall_session_denials.insert(approval_key);
                        Ok(FirewallDecisionResult::Blocked(JsonRpcResponse::error(
                            request.id.clone().unwrap_or(Value::Null),
                            JsonRpcError::custom(
                                -32600,
                                format!("{what} '{tool_name}' denied by user"),
                                None,
                            ),
                        )))
                    }
                    FirewallApprovalAction::DenyAlways
                    | FirewallApprovalAction::ReplaceSecrets
                    | FirewallApprovalAction::ContinueWithRedaction
                    | FirewallApprovalAction::RedactOnce
                    | FirewallApprovalAction::BlockCategories
                    | FirewallApprovalAction::Deny1Hour
                    | FirewallApprovalAction::DisableClient => {
                        tracing::info!(
                            "Firewall: tool {} denied permanently (client={})",
                            tool_name,
                            client_id
                        );
                        Ok(FirewallDecisionResult::Blocked(JsonRpcResponse::error(
                            request.id.clone().unwrap_or(Value::Null),
                            JsonRpcError::custom(
                                -32600,
                                format!("{what} '{tool_name}' denied by user"),
                                None,
                            ),
                        )))
                    }
                }
            }
        }
    }

    /// Append tools from all registered virtual servers to the tools list.
    pub(crate) fn append_virtual_server_tools(
        &self,
        tools: &mut Vec<serde_json::Value>,
        session: &GatewaySession,
    ) {
        let virtual_servers = self.virtual_servers.read();

        // Collect deferred virtual-server slugs from the compression plan
        let deferred_virtual: std::collections::HashSet<&str> = session
            .active_catalog_compression()
            .map(|plan| {
                plan.deferred_servers
                    .iter()
                    .map(|d| d.server_slug.as_str())
                    .collect()
            })
            .unwrap_or_default();

        for vs in virtual_servers.iter() {
            if let Some(state) = session.virtual_server_state.get(vs.id()) {
                let virtual_tools = vs.list_tools(state.as_ref());
                let server_deferred = deferred_virtual.contains(vs.id());

                if server_deferred {
                    // Only defer tools that the virtual server explicitly allows
                    let deferrable: std::collections::HashSet<String> =
                        vs.deferrable_tools(state.as_ref()).into_iter().collect();
                    let activated = session.activated_tools();

                    for tool in virtual_tools {
                        let is_deferrable = deferrable.contains(&tool.name);
                        let is_activated =
                            activated.map(|a| a.contains(&tool.name)).unwrap_or(false);

                        // Include if: not deferrable, or activated via ctx_search
                        if !is_deferrable || is_activated {
                            tools.push(serde_json::to_value(&tool).unwrap_or_default());
                        }
                    }
                } else {
                    for tool in virtual_tools {
                        tools.push(serde_json::to_value(&tool).unwrap_or_default());
                    }
                }
            }
        }
    }

    /// Dispatch a tool call to a virtual server with firewall checks.
    async fn dispatch_virtual_tool_call(
        &self,
        vs: Arc<dyn super::virtual_server::VirtualMcpServer>,
        session: Arc<RwLock<GatewaySession>>,
        tool_name: &str,
        request: JsonRpcRequest,
        sent: Option<Value>,
        cancellation: Option<super::session_lifecycle::RunningRequest>,
    ) -> AppResult<JsonRpcResponse> {
        use super::virtual_server::*;

        if let Some(Err(refused)) = sent
            .as_ref()
            .map(|sent| vs.check_references(tool_name, sent))
        {
            let id = request.id.unwrap_or(Value::Null);
            let result = json!({
                "content": [{ "type": "text", "text": refused }], "isError": true,
            });
            return Ok(JsonRpcResponse::success(id, result));
        }

        let protected_schema = if lr_types::secret_context::current()
            .is_some_and(|context| context.validates_arguments())
        {
            let s = session.read().await;
            let state = s.virtual_server_state.get(vs.id()).ok_or_else(|| {
                AppError::InvalidParams("Missing protected virtual tool state".into())
            })?;
            Some(
                vs.list_tools(state.as_ref())
                    .into_iter()
                    .find(|tool| tool.name == tool_name)
                    .map(|tool| tool.input_schema)
                    .ok_or_else(|| {
                        AppError::InvalidParams("Protected virtual tool has no input schema".into())
                    })?,
            )
        } else {
            None
        };
        if let Some(schema) = &protected_schema {
            lr_secret_scanner::schema::validate(
                schema,
                &request
                    .params
                    .as_ref()
                    .and_then(|p| p.get("arguments"))
                    .cloned()
                    .unwrap_or(json!({})),
            )?;
        }

        // 1. Permission check (read lock, then drop)
        let (firewall_result, client_id, client_name) = {
            let session_read = session.read().await;

            // Bypass firewall for internal test client (Try It Out UI).
            // The test client is for testing tool behavior, not permission enforcement.
            let is_internal_test = session_read.client_id == "internal-test";

            let state = match session_read.virtual_server_state.get(vs.id()) {
                Some(s) => s,
                None => {
                    return Ok(JsonRpcResponse::error(
                        request.id.unwrap_or(Value::Null),
                        JsonRpcError::custom(
                            -32601,
                            format!(
                                "Virtual server '{}' has no session state",
                                vs.display_name()
                            ),
                            None,
                        ),
                    ));
                }
            };

            // Installing asks even in Try It Out, where a model may call the tool
            let result = if is_internal_test && vs.id() != "_marketplace" {
                VirtualFirewallResult::Handled(FirewallDecisionResult::Proceed)
            } else {
                let approved = session_read.firewall_session_approvals.contains(tool_name);
                let denied = session_read.firewall_session_denials.contains(tool_name);
                let arguments = request.params.as_ref().and_then(|p| p.get("arguments"));
                vs.check_permissions(state.as_ref(), tool_name, arguments, approved, denied)
            };

            (
                result,
                session_read.client_id.clone(),
                session_read.client_name.clone(),
            )
        };

        // 2. Apply firewall
        let vs_intercept_category = match vs.id() {
            "_skills" => firewall::InterceptCategory::Skill,
            "_marketplace" => firewall::InterceptCategory::Marketplace,
            "_coding_agents" => firewall::InterceptCategory::CodingAgent,
            "_push_relay" => firewall::InterceptCategory::PushEvent,
            _ => firewall::InterceptCategory::Mcp,
        };
        let decision = match firewall_result {
            VirtualFirewallResult::Standard(check) => {
                let mut asked = request.clone();
                if let Some(arguments) = asked
                    .params
                    .as_mut()
                    .and_then(|params| params.get_mut("arguments"))
                {
                    vs.name_what_is_asked(arguments).await;
                }
                let decision = unless_cancelled(
                    &cancellation,
                    self.apply_firewall_result(
                        &session,
                        check,
                        &client_id,
                        tool_name,
                        vs.id(),
                        &asked,
                        Some(vs_intercept_category),
                        None,
                    ),
                )
                .await;
                match decision {
                    Some(decision) => decision?,
                    None => return Ok(request_cancelled(request.id)),
                }
            }
            VirtualFirewallResult::Handled(d) => d,
        };

        // Handle Blocked / ProceedWithEdits
        let (mut arguments, sent) = match decision {
            FirewallDecisionResult::Blocked(resp) => return Ok(resp),
            FirewallDecisionResult::ProceedWithEdits {
                edited_arguments: Some(new_args),
            } => (new_args, None),
            _ => {
                let params = request.params.as_ref();
                let arguments = params.and_then(|p| p.get("arguments")).cloned();
                (arguments.unwrap_or(json!({})), sent)
            }
        };

        // Keep the accepted arguments in their protected form for Monitor.
        let mut mon_arguments = sent.unwrap_or_else(|| arguments.clone());
        vs.hide_from_monitor(tool_name, &mut mon_arguments);
        if let Some(context) = lr_types::secret_context::current() {
            context.restore_for_tool(&mut arguments, tool_name).await?;
            if let Some(schema) = &protected_schema {
                lr_secret_scanner::schema::validate(schema, &arguments)?;
            }
            let s = session.read().await;
            let state = s.virtual_server_state.get(vs.id()).ok_or_else(|| {
                AppError::InvalidParams("Missing protected virtual tool state".into())
            })?;
            if s.client_id != "internal-test" {
                let checked = vs.check_permissions(
                    state.as_ref(),
                    tool_name,
                    Some(&arguments),
                    s.firewall_session_approvals.contains(tool_name),
                    s.firewall_session_denials.contains(tool_name),
                );
                if matches!(
                    checked,
                    VirtualFirewallResult::Standard(FirewallCheckResult::Deny)
                        | VirtualFirewallResult::Handled(FirewallDecisionResult::Blocked(_))
                ) {
                    return Err(AppError::InvalidParams(
                        "Protected virtual tool denied by effective permissions".into(),
                    ));
                }
            }
        }

        // 3. Clone state out of session (can't hold lock across await)
        let state = {
            let session_read = session.read().await;
            match session_read.virtual_server_state.get(vs.id()) {
                Some(s) => s.clone_box(),
                None => {
                    return Ok(JsonRpcResponse::error(
                        request.id.unwrap_or(Value::Null),
                        JsonRpcError::tool_not_found(tool_name),
                    ));
                }
            }
        };

        // 4. Prepare client name and emit pending monitor event
        let display_client_name = if client_name.is_empty() {
            client_id.clone()
        } else {
            client_name
        };
        let mon_session_id = {
            let s = session.read().await;
            s.monitor_session_id.clone()
        };
        let mon_event_id = self.emit_monitor_event(
            lr_monitor::MonitorEventType::McpToolCall,
            Some(client_id.clone()),
            Some(display_client_name.clone()),
            mon_session_id,
            lr_monitor::MonitorEventData::McpToolCall {
                tool_name: tool_name.to_string(),
                server_id: vs.id().to_string(),
                server_name: Some(vs.display_name().to_string()),
                arguments: mon_arguments,
                firewall_action: None,
                latency_ms: None,
                success: None,
                response_preview: None,
                error: None,
            },
            lr_monitor::EventStatus::Pending,
            None,
        );

        let tool_call_start = std::time::Instant::now();

        // 5. Call handler
        let mut result = vs
            .handle_tool_call(
                state,
                tool_name,
                arguments,
                &client_id,
                &display_client_name,
            )
            .await;

        if let Some(context) = lr_types::secret_context::current() {
            match &mut result {
                VirtualToolCallResult::Success(response)
                | VirtualToolCallResult::SuccessWithSideEffects { response, .. } => {
                    lr_types::secret_context::prepare(&context, response).await?
                }
                VirtualToolCallResult::ToolError(message) => {
                    let mut value = Value::String(message.clone());
                    lr_types::secret_context::prepare(&context, &mut value).await?;
                    *message = value.as_str().unwrap_or_default().into();
                }
                _ => {}
            }
        }
        let tool_call_latency = tool_call_start.elapsed().as_millis() as u64;

        // 6. Apply result and update monitor event
        match result {
            VirtualToolCallResult::Success(response) => {
                let preview = serde_json::to_string_pretty(&response).ok();
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Complete;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms,
                            success,
                            response_preview,
                            ..
                        } = &mut event.data
                        {
                            *latency_ms = Some(tool_call_latency);
                            *success = Some(true);
                            *response_preview = preview;
                        }
                    }),
                );
                let response =
                    JsonRpcResponse::success(request.id.unwrap_or(Value::Null), response);
                Ok(self
                    .maybe_compress_virtual_response(&vs, &session, tool_name, response)
                    .await)
            }
            VirtualToolCallResult::SuccessWithSideEffects {
                response,
                invalidate_cache,
                send_list_changed,
                state_update,
                add_allowed_servers,
            } => {
                let preview = serde_json::to_string_pretty(&response).ok();
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Complete;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms,
                            success,
                            response_preview,
                            ..
                        } = &mut event.data
                        {
                            *latency_ms = Some(tool_call_latency);
                            *success = Some(true);
                            *response_preview = preview;
                        }
                    }),
                );
                if state_update.is_some() || invalidate_cache {
                    let mut sw = session.write().await;
                    if let Some(updater) = state_update {
                        if let Some(state) = sw.virtual_server_state.get_mut(vs.id()) {
                            updater(state.as_mut());
                        }
                    }
                    if invalidate_cache {
                        sw.invalidate_tools_cache();
                    }
                }
                if let Some(new_servers) = add_allowed_servers {
                    // Marketplace installs grant the server in client settings.
                    // Record the grant before taking the shared attachment path.
                    {
                        let mut state = session.write().await;
                        state
                            .marketplace_servers
                            .extend(new_servers.iter().cloned());
                        state.requested_servers.extend(new_servers.iter().cloned());
                        state.requested_servers.sort_unstable();
                        state.requested_servers.dedup();
                    }
                    self.recover_session_servers(&session, new_servers).await;
                }
                if send_list_changed {
                    if let Some(broadcast) = &self.notification_broadcast {
                        let notification = JsonRpcNotification {
                            jsonrpc: "2.0".to_string(),
                            method: "notifications/tools/list_changed".to_string(),
                            params: None,
                        };
                        // The change is this session's (activated tools,
                        // newly installed server): notify only its client.
                        let key = session_notification_key(&session.read().await.session_key);
                        let _ = broadcast.send((key, notification));
                    }
                }
                let response =
                    JsonRpcResponse::success(request.id.unwrap_or(Value::Null), response);
                Ok(self
                    .maybe_compress_virtual_response(&vs, &session, tool_name, response)
                    .await)
            }
            VirtualToolCallResult::NotHandled => {
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Error;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms,
                            success,
                            error,
                            ..
                        } = &mut event.data
                        {
                            *latency_ms = Some(tool_call_latency);
                            *success = Some(false);
                            *error = Some("Tool not handled".to_string());
                        }
                    }),
                );
                Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::tool_not_found(tool_name),
                ))
            }
            VirtualToolCallResult::ToolError(e) => {
                let err_msg = e.clone();
                self.update_monitor_event(
                    &mon_event_id,
                    Box::new(move |event| {
                        event.status = lr_monitor::EventStatus::Error;
                        event.duration_ms = Some(tool_call_latency);
                        if let lr_monitor::MonitorEventData::McpToolCall {
                            latency_ms,
                            success,
                            error,
                            ..
                        } = &mut event.data
                        {
                            *latency_ms = Some(tool_call_latency);
                            *success = Some(false);
                            *error = Some(err_msg);
                        }
                    }),
                );
                Ok(JsonRpcResponse::success(
                    request.id.unwrap_or(Value::Null),
                    json!({
                        "content": [{
                            "type": "text",
                            "text": format!("Error: {}", e)
                        }],
                        "isError": true
                    }),
                ))
            }
        }
    }

    /// Compress a tool call response if context management is enabled and it exceeds the threshold.
    ///
    /// Indexes the full response into context-mode FTS5 and replaces it with a truncated
    /// preview + search hint. Responses from ctx_* tools are never compressed.
    /// Tool Responses Indexing for a virtual server tool (skills, memory, …),
    /// governed by the virtual indexing settings.
    async fn maybe_compress_virtual_response(
        &self,
        vs: &Arc<dyn super::virtual_server::VirtualMcpServer>,
        session: &Arc<RwLock<GatewaySession>>,
        tool_name: &str,
        response: JsonRpcResponse,
    ) -> JsonRpcResponse {
        if !vs.is_tool_indexable(tool_name) {
            return response;
        }
        self.maybe_compress_response(
            session,
            tool_name,
            response,
            IndexingScope::Virtual { server_id: vs.id() },
        )
        .await
    }

    async fn maybe_compress_response(
        &self,
        session: &Arc<RwLock<GatewaySession>>,
        tool_name: &str,
        mut response: JsonRpcResponse,
        scope: IndexingScope<'_>,
    ) -> JsonRpcResponse {
        if let Err(error) = self.protect_model_response(&mut response).await {
            return JsonRpcResponse::error(
                response.id,
                JsonRpcError::invalid_params(error.to_string()),
            );
        }
        // Never compress error responses
        if response.error.is_some() {
            return response;
        }

        let result = match &response.result {
            Some(r) => r,
            None => return response,
        };

        // Extract text content and measure size
        let full_text = extract_text_from_result(result);
        if full_text.is_empty() {
            return response;
        }

        // Check context management state and extract store in a single lock acquisition
        let (threshold, run_id, store, search_tool_name, read_tool_name) = {
            let mut session_write = session.write().await;
            if let Some(state) = session_write.virtual_server_state.get_mut("_context_mode") {
                if let Some(cm_state) = state
                    .as_any_mut()
                    .downcast_mut::<super::context_mode::ContextModeSessionState>(
                ) {
                    if !cm_state.response_indexing_enabled
                        || full_text.len() <= cm_state.response_threshold_bytes
                    {
                        return response;
                    }
                    // Skip compression for our own search/read tools
                    if tool_name == cm_state.search_tool_name
                        || tool_name == cm_state.read_tool_name
                    {
                        return response;
                    }
                    let eligible = match scope {
                        IndexingScope::Gateway => {
                            let (server_slug, original_name) = match tool_name.split_once("__") {
                                Some((s, t)) => (s, t),
                                None => (tool_name, tool_name),
                            };
                            cm_state
                                .gateway_indexing
                                .is_tool_eligible(server_slug, original_name)
                        }
                        IndexingScope::Virtual { server_id } => cm_state
                            .virtual_indexing
                            .is_tool_eligible(server_id, tool_name),
                    };
                    if !eligible {
                        return response;
                    }
                    let run_id = cm_state.next_run_id(tool_name);
                    (
                        cm_state.response_threshold_bytes,
                        run_id,
                        cm_state.store.clone(),
                        cm_state.search_tool_name.clone(),
                        cm_state.read_tool_name.clone(),
                    )
                } else {
                    return response;
                }
            } else {
                return response;
            }
        };

        let source = format!("{}:{}", tool_name, run_id);
        let byte_size = full_text.len();

        // Index full content into native ContentStore and build the
        // placeholder. Use spawn_blocking since ContentStore uses parking_lot::Mutex.
        let source_idx = source.clone();
        let full_text_for_index = full_text.clone();
        let indexed = tokio::task::spawn_blocking(move || {
            let index = store
                .index_bounded(
                    &source_idx,
                    &full_text_for_index,
                    super::context_mode::RESPONSE_INDEX_MAX_BYTES,
                )
                .map_err(|e| e.to_string())?;
            let text = super::context_mode::compressed_response_text(
                &full_text_for_index,
                &index,
                threshold,
                super::context_mode::ToolNames {
                    search: &search_tool_name,
                    read: &read_tool_name,
                },
            );
            // A placeholder that is not smaller than the response saves
            // nothing and costs the model a read: send the response as is.
            if text.len() >= full_text_for_index.len() {
                let _ = store.delete(&source_idx);
                return Ok(None);
            }
            Ok(Some(text))
        })
        .await
        .unwrap_or_else(|e| Err(format!("Index task panicked: {}", e)));

        let compressed_text = match indexed {
            Ok(Some(text)) => text,
            Ok(None) => return response,
            Err(e) => {
                tracing::warn!(
                    "Failed to index response for {} ({}): {}",
                    tool_name,
                    source,
                    e
                );
                return response;
            }
        };

        // Build new response with compressed content. structuredContent
        // carries the same payload, so it goes too (the gateway never lists an
        // outputSchema, so clients do not require it).
        let mut new_result = result.clone();
        if let Some(obj) = new_result.as_object_mut() {
            obj.remove("structuredContent");
        }
        // Only the text is indexed: images, audio, links and embedded
        // resources stay in the response.
        if let Some(content) = new_result.get_mut("content").and_then(|c| c.as_array_mut()) {
            content.retain(|item| item.get("text").and_then(Value::as_str).is_none());
            content.insert(
                0,
                json!({
                    "type": "text",
                    "text": compressed_text,
                }),
            );
        }

        let saved = byte_size.saturating_sub(compressed_text.len()) as u64;
        if let Some(cb) = self.on_context_saved.read().as_ref() {
            cb(saved);
        }

        tracing::info!(
            "Compressed response for {} ({} bytes → {} bytes, source={})",
            tool_name,
            byte_size,
            compressed_text.len(),
            source
        );

        JsonRpcResponse {
            result: Some(new_result),
            ..response
        }
    }
}

/// The outcome of `wait`, or `None` as soon as the client cancels the
/// request, which withdraws the approval popup it waits for.
pub(crate) async fn unless_cancelled<T>(
    request: &Option<super::session_lifecycle::RunningRequest>,
    wait: impl std::future::Future<Output = T>,
) -> Option<T> {
    let Some(request) = request else {
        return Some(wait.await);
    };
    tokio::select! {
        biased;
        _ = request.token().cancelled() => None,
        outcome = wait => Some(outcome),
    }
}

pub(crate) fn is_cancelled(request: &Option<super::session_lifecycle::RunningRequest>) -> bool {
    request
        .as_ref()
        .is_some_and(|request| request.token().is_cancelled())
}

/// The answer to a request its client cancelled before it was sent on.
pub(crate) fn request_cancelled(id: Option<Value>) -> JsonRpcResponse {
    JsonRpcResponse::error(
        id.unwrap_or(Value::Null),
        JsonRpcError::custom(-32000, "Request cancelled by the client".to_string(), None),
    )
}

/// Error text for a call to a tool whose server (by namespace prefix) is
/// among the session's unavailable servers, or `None` if it is not.
fn unavailable_server_error(
    tool_name: &str,
    unavailable: &[super::merger::UnavailableServerInfo],
) -> Option<String> {
    let slug = tool_name.split_once(NAMESPACE_SEPARATOR)?.0;
    let server = unavailable.iter().find(|u| u.name == slug)?;
    Some(format!(
        "Tool not found: {} \u{2014} its MCP server \"{}\" is unavailable: {}",
        tool_name, server.name, server.error
    ))
}

/// Extract all text content from an MCP result value.
fn extract_text_from_result(result: &Value) -> String {
    result
        .get("content")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Extract the server slug (namespace prefix) from a namespaced name.
/// e.g., "everything-mcp-server__echo" -> "everything-mcp-server"
fn extract_server_slug(namespaced_name: &str) -> &str {
    namespaced_name
        .find(NAMESPACE_SEPARATOR)
        .map(|idx| &namespaced_name[..idx])
        .unwrap_or(namespaced_name)
}

/// Apply catalog compression plan to a tools list:
/// 1. Filter out tools from servers whose tools are deferred
/// 2. Re-include tools that were individually activated via ctx_search
pub(crate) fn apply_catalog_compression_tools(
    tools: &[NamespacedTool],
    plan: Option<&CatalogCompressionPlan>,
    activated: Option<&std::collections::HashSet<String>>,
) -> Vec<NamespacedTool> {
    let plan = match plan {
        Some(p) => p,
        None => return tools.to_vec(),
    };

    // Collect server slugs whose tools are fully deferred
    let deferred_servers: std::collections::HashSet<&str> = plan
        .deferred_servers
        .iter()
        .map(|d| d.server_slug.as_str())
        .collect();

    if deferred_servers.is_empty() {
        return tools.to_vec();
    }

    let original_count = tools.len();

    let result: Vec<NamespacedTool> = tools
        .iter()
        .filter(|tool| {
            let server_slug = extract_server_slug(&tool.name);
            // Include if not from a deferred server, or individually activated via ctx_search
            !deferred_servers.contains(server_slug)
                || activated.map(|a| a.contains(&tool.name)).unwrap_or(false)
        })
        .cloned()
        .collect();

    if result.len() < original_count {
        tracing::info!(
            "Catalog compression: deferred {}/{} tools (servers: {:?})",
            original_count - result.len(),
            original_count,
            deferred_servers,
        );
    }

    result
}

/// Apply catalog compression plan to a resources list:
/// Filter out resources from servers whose resources are deferred,
/// re-including individually activated resources.
pub(crate) fn apply_catalog_compression_resources(
    resources: &[NamespacedResource],
    plan: Option<&CatalogCompressionPlan>,
    activated: Option<&std::collections::HashSet<String>>,
) -> Vec<NamespacedResource> {
    let plan = match plan {
        Some(p) => p,
        None => return resources.to_vec(),
    };

    let deferred_servers: std::collections::HashSet<&str> = plan
        .deferred_servers
        .iter()
        .map(|d| d.server_slug.as_str())
        .collect();

    if deferred_servers.is_empty() {
        return resources.to_vec();
    }

    let original_count = resources.len();
    let result: Vec<NamespacedResource> = resources
        .iter()
        .filter(|r| {
            !deferred_servers.contains(extract_server_slug(&r.name))
                || activated.map(|a| a.contains(&r.name)).unwrap_or(false)
        })
        .cloned()
        .collect();

    if result.len() < original_count {
        tracing::info!(
            "Catalog compression: deferred {}/{} resources (servers: {:?})",
            original_count - result.len(),
            original_count,
            deferred_servers,
        );
    }

    result
}

/// Apply catalog compression plan to a prompts list:
/// Filter out prompts from servers whose prompts are deferred,
/// re-including individually activated prompts.
pub(crate) fn apply_catalog_compression_prompts(
    prompts: &[NamespacedPrompt],
    plan: Option<&CatalogCompressionPlan>,
    activated: Option<&std::collections::HashSet<String>>,
) -> Vec<NamespacedPrompt> {
    let plan = match plan {
        Some(p) => p,
        None => return prompts.to_vec(),
    };

    let deferred_servers: std::collections::HashSet<&str> = plan
        .deferred_servers
        .iter()
        .map(|d| d.server_slug.as_str())
        .collect();

    if deferred_servers.is_empty() {
        return prompts.to_vec();
    }

    let original_count = prompts.len();
    let result: Vec<NamespacedPrompt> = prompts
        .iter()
        .filter(|p| {
            !deferred_servers.contains(extract_server_slug(&p.name))
                || activated.map(|a| a.contains(&p.name)).unwrap_or(false)
        })
        .cloned()
        .collect();

    if result.len() < original_count {
        tracing::info!(
            "Catalog compression: deferred {}/{} prompts (servers: {:?})",
            original_count - result.len(),
            original_count,
            deferred_servers,
        );
    }

    result
}

#[cfg(test)]
mod unavailable_server_tests {
    use super::*;
    use crate::gateway::merger::UnavailableServerInfo;

    #[test]
    fn names_the_unavailable_server_of_a_missing_tool() {
        let down = vec![UnavailableServerInfo {
            name: "atlassian-upwave".to_string(),
            error: "OAuth token expired".to_string(),
        }];
        assert_eq!(
            unavailable_server_error("atlassian-upwave__getJiraIssue", &down).as_deref(),
            Some(
                "Tool not found: atlassian-upwave__getJiraIssue \u{2014} its MCP server \
                 \"atlassian-upwave\" is unavailable: OAuth token expired"
            )
        );
        assert_eq!(unavailable_server_error("github__get_issue", &down), None);
        assert_eq!(unavailable_server_error("no_namespace", &down), None);
    }
}
