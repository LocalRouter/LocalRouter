use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse, McpPrompt};
use crate::transport::SessionTransportSet;
use lr_types::{AppError, AppResult};

use super::merger::merge_prompts;
use super::router::{broadcast_request, separate_results};
use super::session::GatewaySession;
use super::types::*;

use super::firewall::McpItem;
use super::gateway::McpGateway;
use super::gateway_tools::{
    is_cancelled, request_cancelled, unless_cancelled, FirewallDecisionResult,
};

impl McpGateway {
    /// Handle prompts/list request
    pub(crate) async fn handle_prompts_list(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let session_read = session.read().await;

        // Check cache
        if let Some(cached) = &session_read.cached_prompts {
            if cached.is_valid() {
                let prompts = session_read.visible_prompts(&cached.data);
                let result =
                    session_read.with_initialization_failures(cached.result("prompts", &prompts));
                drop(session_read);

                return Ok(JsonRpcResponse::success(
                    request.id.unwrap_or(Value::Null),
                    result,
                ));
            }
        }

        let allowed_servers = session_read.allowed_servers.clone();
        let transports = session_read
            .transports
            .clone()
            .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?;
        drop(session_read);

        // Fetch from servers
        let (mut prompts, failures) = self
            .fetch_and_merge_prompts(&allowed_servers, request.clone(), &transports)
            .await?;

        {
            let state = session.read().await;
            self.remember_discovery(
                &state,
                &state.allowed_servers,
                "prompts",
                &mut prompts,
                &failures,
                |item| (&item.server_id, &item.original_name),
            );
        }

        // Update session mappings, cache, and failures
        {
            let mut session_write = session.write().await;
            session_write.update_prompt_mappings(&prompts, &failures);
            session_write.last_broadcast_failures = failures.clone();

            let cache_ttl = session_write.cache_ttl_manager.get_ttl();
            session_write.cached_prompts =
                Some(CachedList::new(prompts.clone(), cache_ttl).with_failures(failures.clone()));
        }

        // Apply permissions and catalog compression (filter deferred prompts)
        let prompts = session.read().await.visible_prompts(&prompts);

        let mut result = json!({"prompts": prompts});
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

    /// Fetch and merge prompts from servers
    pub(crate) async fn fetch_and_merge_prompts(
        &self,
        server_ids: &[String],
        request: JsonRpcRequest,
        transports: &Arc<SessionTransportSet>,
    ) -> AppResult<(Vec<NamespacedPrompt>, Vec<ServerFailure>)> {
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
                "prompts/list: all {} servers failed to respond",
                failures.len()
            );
        }

        // Parse prompts from results, exhausting pagination for each server
        let mut server_prompts: Vec<(String, Vec<McpPrompt>)> = Vec::new();

        for (server_id, value) in successes {
            let Some(mut all_items) = value
                .get("prompts")
                .and_then(|v| serde_json::from_value::<Vec<McpPrompt>>(v.clone()).ok())
            else {
                failures.push(ServerFailure {
                    server_id,
                    error: "Invalid prompts catalog response".into(),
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
                        "prompts/list pagination: hit max page limit ({}) for server {}",
                        MAX_PAGES,
                        server_id
                    );
                    complete = false;
                    break;
                }

                let page_request = JsonRpcRequest::new(
                    Some(json!(format!("page-{}", page))),
                    "prompts/list".to_string(),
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
                                .and_then(|r| r.get("prompts"))
                                .and_then(|v| {
                                    serde_json::from_value::<Vec<McpPrompt>>(v.clone()).ok()
                                })
                                .is_none()
                        {
                            complete = false;
                            break;
                        }
                        if let Some(result) = &response.result {
                            if let Some(prompts) = result.get("prompts").and_then(|p| {
                                serde_json::from_value::<Vec<McpPrompt>>(p.clone()).ok()
                            }) {
                                all_items.extend(prompts);
                            }
                            next_cursor = result
                                .get("nextCursor")
                                .and_then(|c| c.as_str())
                                .map(|s| s.to_string());
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(
                            "prompts/list pagination error for server {} (page {}): {}",
                            server_id,
                            page,
                            e
                        );
                        complete = false;
                        break;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "prompts/list pagination timeout for server {} (page {})",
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
                    error: "Incomplete prompts catalog pagination".into(),
                });
                continue;
            }

            if !all_items.is_empty() {
                if page > 1 {
                    tracing::info!(
                        "prompts/list: fetched {} prompts from server {} across {} pages",
                        all_items.len(),
                        server_id,
                        page
                    );
                }
                server_prompts.push((server_id, all_items));
            }
        }

        // Build server ID to human-readable name mapping
        let name_mapping = self.build_server_id_to_name_mapping(server_ids);

        Ok((
            merge_prompts(server_prompts, &failures, Some(&name_mapping)),
            failures,
        ))
    }

    /// Handle prompts/get request
    pub(crate) async fn handle_prompts_get(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let cancellation = self.track_request(&session, request.id.as_ref()).await;
        // Extract prompt name from params
        let prompt_name = match request
            .params
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        {
            Some(name) => name,
            None => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::invalid_params("Missing prompt name in params"),
                ));
            }
        };

        // Look up prompt in session mapping to get server_id (UUID) and original_name.
        // The mapping is filled by prompts/list; refresh once on a miss so a
        // client holding a list from an earlier session can still get it.
        let mut mapped = session
            .read()
            .await
            .prompt_mapping
            .get(prompt_name)
            .cloned();
        if mapped.is_none() {
            let list_request = JsonRpcRequest::new(
                Some(json!("_prompts_get_lookup")),
                "prompts/list".to_string(),
                None,
            );
            match self
                .handle_prompts_list(session.clone(), list_request)
                .await
            {
                Ok(_) => {
                    mapped = session
                        .read()
                        .await
                        .prompt_mapping
                        .get(prompt_name)
                        .cloned()
                }
                Err(e) => tracing::warn!(
                    "prompts/get: refreshing prompt list for {} failed: {}",
                    prompt_name,
                    e
                ),
            }
        }
        let Some((server_id, original_name)) = mapped else {
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::prompt_not_found(prompt_name),
            ));
        };

        let permitted = session
            .read()
            .await
            .mcp_permissions
            .resolve_prompt(&server_id, &original_name)
            .is_enabled();
        if !permitted {
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::prompt_not_found(prompt_name),
            ));
        }

        // Transform request: Strip namespace
        let mut transformed_request = request.clone();
        if let Some(params) = transformed_request.params.as_mut() {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("name".to_string(), json!(original_name));
            }
        }

        let item = McpItem::Prompt {
            name: original_name.clone(),
        };
        let decision = unless_cancelled(
            &cancellation,
            self.check_firewall_mcp_item(&session, &server_id, prompt_name, item, &request),
        )
        .await;
        match decision {
            None => return Ok(request_cancelled(request.id)),
            Some(Err(e)) => return Err(e),
            Some(Ok(FirewallDecisionResult::Blocked(response))) => return Ok(response),
            Some(Ok(FirewallDecisionResult::ProceedWithEdits {
                edited_arguments: Some(edited),
            })) => {
                if let Some(Value::Object(params)) = transformed_request.params.as_mut() {
                    params.insert("arguments".to_string(), edited);
                }
            }
            Some(Ok(_)) => {}
        }

        // A client cancellation reaches the server from here on
        let pending_guard = super::session::PendingCallGuard::track(
            &session,
            transformed_request.id.as_ref(),
            &server_id,
        )
        .await;
        if is_cancelled(&cancellation) {
            return Ok(request_cancelled(transformed_request.id));
        }

        // Emit pending monitor event for prompt get
        let (mon_client_id, mon_client_name, mon_session_id) = {
            let s = session.read().await;
            (
                Some(s.client_id.clone()),
                Some(s.client_name.clone()),
                s.monitor_session_id.clone(),
            )
        };
        let mon_args = transformed_request
            .params
            .as_ref()
            .and_then(|p| p.get("arguments"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let mon_event_id = self.emit_monitor_event(
            lr_monitor::MonitorEventType::McpPromptGet,
            mon_client_id,
            mon_client_name,
            mon_session_id,
            lr_monitor::MonitorEventData::McpPromptGet {
                prompt_name: prompt_name.to_string(),
                server_id: server_id.clone(),
                server_name: None,
                arguments: mon_args,
                latency_ms: None,
                success: None,
                content_preview: None,
                error: None,
            },
            lr_monitor::EventStatus::Pending,
            None,
        );

        let transports = {
            let session_read = session.read().await;
            session_read
                .transports
                .clone()
                .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?
        };

        let start = std::time::Instant::now();

        let result = transports
            .send_request(&server_id, transformed_request)
            .await;
        drop(pending_guard);

        let latency_ms = start.elapsed().as_millis() as u64;

        // Update monitor event with response data
        let (success, response_preview, error_msg) = match &result {
            Ok(resp) => {
                let preview = resp
                    .result
                    .as_ref()
                    .map(|r| serde_json::to_string_pretty(r).unwrap_or_default())
                    .unwrap_or_default();
                let err = resp.error.as_ref().map(|e| e.message.clone());
                (resp.error.is_none(), preview, err)
            }
            Err(e) => (false, String::new(), Some(e.to_string())),
        };
        let status = if success {
            lr_monitor::EventStatus::Complete
        } else {
            lr_monitor::EventStatus::Error
        };
        self.update_monitor_event(
            &mon_event_id,
            Box::new(move |event| {
                event.status = status;
                event.duration_ms = Some(latency_ms);
                if let lr_monitor::MonitorEventData::McpPromptGet {
                    latency_ms: ref mut lm,
                    success: ref mut s,
                    content_preview: ref mut cp,
                    error: ref mut e,
                    ..
                } = &mut event.data
                {
                    *lm = Some(latency_ms);
                    *s = Some(success);
                    *cp = Some(response_preview);
                    *e = error_msg;
                }
            }),
        );

        result
    }
}
