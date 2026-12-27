use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse, McpResource};
use crate::transport::SessionTransportSet;
use lr_types::{AppError, AppResult};

use super::merger::merge_resources;
use super::router::{broadcast_request, separate_results};
use super::session::GatewaySession;
use super::types::*;

use super::firewall::McpItem;
use super::gateway::McpGateway;
use super::gateway_tools::{
    is_cancelled, request_cancelled, unless_cancelled, FirewallDecisionResult,
};

impl McpGateway {
    /// Handle resources/list request
    pub(crate) async fn handle_resources_list(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let request_id = request.id.clone();
        let session_read = session.read().await;

        // Check cache
        if let Some(cached) = &session_read.cached_resources {
            if cached.is_valid() {
                let resources = session_read.visible_resources(&cached.data);
                let result = session_read
                    .with_initialization_failures(cached.result("resources", &resources));
                drop(session_read);

                tracing::debug!(
                    "resources/list returning {} cached resources (request_id={:?})",
                    resources.len(),
                    request_id
                );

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

        tracing::info!(
            "resources/list fetching from {} servers (request_id={:?})",
            allowed_servers.len(),
            request_id
        );

        // Fetch from servers
        let (mut resources, failures) = self
            .fetch_and_merge_resources(&allowed_servers, request.clone(), &transports)
            .await?;

        tracing::info!(
            "resources/list fetched {} resources with {} failures (request_id={:?})",
            resources.len(),
            failures.len(),
            request_id
        );

        {
            let state = session.read().await;
            self.remember_discovery(
                &state,
                &state.allowed_servers,
                "resources",
                &mut resources,
                &failures,
                |item| (&item.server_id, &item.original_name),
            );
        }

        // Update session mappings, cache, failures, and mark as fetched
        {
            let mut session_write = session.write().await;
            session_write.update_resource_mappings(&resources, &failures);
            session_write.last_broadcast_failures = failures.clone();
            session_write.resources_list_fetched = true;

            let cache_ttl = session_write.cache_ttl_manager.get_ttl();
            session_write.cached_resources =
                Some(CachedList::new(resources.clone(), cache_ttl).with_failures(failures.clone()));
        }

        // Apply permissions and catalog compression (filter deferred resources)
        let resources = session.read().await.visible_resources(&resources);

        let mut result = json!({"resources": resources});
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

    /// Fetch and merge resources from servers
    pub(crate) async fn fetch_and_merge_resources(
        &self,
        server_ids: &[String],
        request: JsonRpcRequest,
        transports: &Arc<SessionTransportSet>,
    ) -> AppResult<(Vec<NamespacedResource>, Vec<ServerFailure>)> {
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
                "resources/list: all {} servers failed to respond",
                failures.len()
            );
        }

        // Parse resources from results, exhausting pagination for each server
        let mut server_resources: Vec<(String, Vec<McpResource>)> = Vec::new();

        for (server_id, value) in successes {
            let Some(mut all_items) = value
                .get("resources")
                .and_then(|v| serde_json::from_value::<Vec<McpResource>>(v.clone()).ok())
            else {
                failures.push(ServerFailure {
                    server_id,
                    error: "Invalid resources catalog response".into(),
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
                        "resources/list pagination: hit max page limit ({}) for server {}",
                        MAX_PAGES,
                        server_id
                    );
                    complete = false;
                    break;
                }

                let page_request = JsonRpcRequest::new(
                    Some(json!(format!("page-{}", page))),
                    "resources/list".to_string(),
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
                                .and_then(|r| r.get("resources"))
                                .and_then(|v| {
                                    serde_json::from_value::<Vec<McpResource>>(v.clone()).ok()
                                })
                                .is_none()
                        {
                            complete = false;
                            break;
                        }
                        if let Some(result) = &response.result {
                            if let Some(resources) = result.get("resources").and_then(|r| {
                                serde_json::from_value::<Vec<McpResource>>(r.clone()).ok()
                            }) {
                                all_items.extend(resources);
                            }
                            next_cursor = result
                                .get("nextCursor")
                                .and_then(|c| c.as_str())
                                .map(|s| s.to_string());
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(
                            "resources/list pagination error for server {} (page {}): {}",
                            server_id,
                            page,
                            e
                        );
                        complete = false;
                        break;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "resources/list pagination timeout for server {} (page {})",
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
                    error: "Incomplete resources catalog pagination".into(),
                });
                continue;
            }

            if !all_items.is_empty() {
                if page > 1 {
                    tracing::info!(
                        "resources/list: fetched {} resources from server {} across {} pages",
                        all_items.len(),
                        server_id,
                        page
                    );
                }
                server_resources.push((server_id, all_items));
            }
        }

        // Build server ID to human-readable name mapping
        let name_mapping = self.build_server_id_to_name_mapping(server_ids);

        Ok((
            merge_resources(server_resources, &failures, Some(&name_mapping)),
            failures,
        ))
    }

    /// Handle resources/read request
    pub(crate) async fn handle_resources_read(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let cancellation = self.track_request(&session, request.id.as_ref()).await;
        // Missing-resource error code differs per revision:
        // -32002 (legacy) vs -32602 (2026-07-28, JSON-RPC Invalid Params)
        let not_found_code = session
            .read()
            .await
            .protocol_revision
            .resource_not_found_code();

        // Extract resource URI or name from params
        let params = match request.params.as_ref() {
            Some(p) => p,
            None => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::invalid_params("Missing params"),
                ));
            }
        };

        // A namespaced name routes first; else the URI (the standard form).
        // Neither needs a prior resources/list (see `resolve_resource_target`).
        let resource_name = params.get("name").and_then(|n| n.as_str());
        let uri_param = params.get("uri").and_then(|u| u.as_str());
        if resource_name.is_none() && uri_param.is_none() {
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::invalid_params("Missing resource name or URI"),
            ));
        }
        let ResourceTarget {
            server_id,
            original_name,
            uri: target_uri,
        } = match self
            .resolve_resource_target(&session, resource_name, uri_param)
            .await?
        {
            Some(target) => target,
            None => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::custom(
                        not_found_code,
                        match resource_name {
                            Some(name) => format!("Resource not found: {name}"),
                            None => format!("Resource URI not found: {}", uri_param.unwrap_or("")),
                        },
                        None,
                    ),
                ));
            }
        };

        // The URI permissions are checked for is the one that is read
        let uri = uri_param.map(str::to_string).or(target_uri);

        // Resource permissions are keyed by URI
        let permitted = {
            let session_read = session.read().await;
            match &uri {
                Some(uri) => session_read
                    .mcp_permissions
                    .resolve_resource(&server_id, uri)
                    .is_enabled(),
                None => session_read
                    .mcp_permissions
                    .resolve_server(&server_id)
                    .is_enabled(),
            }
        };
        if !permitted {
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::custom(
                    not_found_code,
                    format!(
                        "Resource not found: {}",
                        resource_name
                            .or_else(|| params.get("uri").and_then(|u| u.as_str()))
                            .unwrap_or_default()
                    ),
                    None,
                ),
            ));
        }

        // MCP reads a resource by its URI. `name` is LocalRouter's own
        // addition and goes no further: it would also become the `Mcp-Name`
        // header, which must name the URI. Only a name without a known URI
        // is passed on, without its namespace.
        let mut transformed_request = request.clone();
        if let Some(obj) = transformed_request
            .params
            .as_mut()
            .and_then(Value::as_object_mut)
        {
            match &uri {
                Some(uri) => {
                    obj.remove("name");
                    obj.insert("uri".to_string(), json!(uri));
                }
                None => {
                    obj.insert("name".to_string(), json!(original_name));
                }
            }
        }

        let item = McpItem::Resource {
            uri: uri.clone().unwrap_or_else(|| original_name.clone()),
        };
        let shown = uri.as_deref().or(resource_name).unwrap_or_default();
        let decision = unless_cancelled(
            &cancellation,
            self.check_firewall_mcp_item(&session, &server_id, shown, item, &request),
        )
        .await;
        match decision {
            None => return Ok(request_cancelled(request.id)),
            Some(Err(e)) => return Err(e),
            Some(Ok(FirewallDecisionResult::Blocked(response))) => return Ok(response),
            // There is nothing to edit in it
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

        // Emit pending monitor event for resource read
        let (mon_client_id, mon_client_name, mon_session_id) = {
            let s = session.read().await;
            (
                Some(s.client_id.clone()),
                Some(s.client_name.clone()),
                s.monitor_session_id.clone(),
            )
        };
        let mon_uri = uri
            .as_deref()
            .or(resource_name)
            .unwrap_or_default()
            .to_string();
        let mon_event_id = self.emit_monitor_event(
            lr_monitor::MonitorEventType::McpResourceRead,
            mon_client_id,
            mon_client_name,
            mon_session_id,
            lr_monitor::MonitorEventData::McpResourceRead {
                uri: mon_uri.clone(),
                server_id: server_id.clone(),
                server_name: None,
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
                if let lr_monitor::MonitorEventData::McpResourceRead {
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

    /// Handle resources/subscribe request
    ///
    /// Subscribes to change notifications for a specific resource.
    /// When the resource changes, the backend server sends notifications/resources/updated.
    pub(crate) async fn handle_resources_subscribe(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        // Extract URI from params
        let uri = match request.params.as_ref().and_then(|p| p.get("uri")) {
            Some(Value::String(uri)) => uri.clone(),
            _ => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::invalid_params("Missing or invalid 'uri' parameter".to_string()),
                ));
            }
        };

        // Look up the server that owns this resource
        let server_id = match self
            .resolve_resource_target(&session, None, Some(&uri))
            .await?
        {
            Some(target) => target.server_id,
            None => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::custom(-32602, format!("Resource URI not found: {uri}"), None),
                ));
            }
        };
        // Same rule as resources/read: a resource the client may not read is
        // not found, so it cannot be watched either.
        if !session
            .read()
            .await
            .mcp_permissions
            .resolve_resource(&server_id, &uri)
            .is_enabled()
        {
            return Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::custom(-32602, format!("Resource URI not found: {uri}"), None),
            ));
        }

        // Check if server supports subscriptions
        {
            let session_read = session.read().await;
            if let Some(caps) = &session_read.merged_capabilities {
                let supports_subscribe = caps
                    .capabilities
                    .resources
                    .as_ref()
                    .and_then(|r| r.subscribe)
                    .unwrap_or(false);

                if !supports_subscribe {
                    return Ok(JsonRpcResponse::error(
                        request.id.unwrap_or(Value::Null),
                        JsonRpcError::custom(
                            -32601,
                            "Resource subscriptions not supported by backend servers".to_string(),
                            Some(json!({
                                "workaround": "Use notifications/resources/list_changed for general updates"
                            })),
                        ),
                    ));
                }
            }
        }

        // Forward subscription request to the backend server
        let transports = {
            let session_read = session.read().await;
            session_read
                .transports
                .clone()
                .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?
        };

        let backend_request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: request.id.clone(),
            method: "resources/subscribe".to_string(),
            params: Some(json!({ "uri": uri })),
        };

        match transports.send_request(&server_id, backend_request).await {
            Ok(response) => {
                // If successful, track the subscription in the session
                if response.error.is_none() {
                    let mut session_write = session.write().await;
                    session_write.subscribe_resource(uri.clone(), server_id.clone());
                    tracing::info!("Subscribed to resource {} on server {}", uri, server_id);
                }
                Ok(response)
            }
            Err(e) => Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::custom(-32603, format!("Subscription failed: {}", e), None),
            )),
        }
    }

    /// Handle resources/unsubscribe request
    ///
    /// Unsubscribes from change notifications for a specific resource.
    pub(crate) async fn handle_resources_unsubscribe(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        // Extract URI from params
        let uri = match request.params.as_ref().and_then(|p| p.get("uri")) {
            Some(Value::String(uri)) => uri.clone(),
            _ => {
                return Ok(JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    JsonRpcError::invalid_params("Missing or invalid 'uri' parameter".to_string()),
                ));
            }
        };

        // Check if we're subscribed and get the server_id
        let server_id = {
            let session_read = session.read().await;
            match session_read.subscribed_resources.get(&uri) {
                Some(server_id) => server_id.clone(),
                None => {
                    // Not subscribed - return success anyway (idempotent)
                    return Ok(JsonRpcResponse::success(
                        request.id.unwrap_or(Value::Null),
                        json!({}),
                    ));
                }
            }
        };

        // The Push Relay (for an event consumer) or a listen stream may still
        // hold this resource on the same connection: then only this
        // subscription ends.
        {
            let mut session_write = session.write().await;
            session_write.unsubscribe_resource(&uri);
            if session_write.holds_resource(&server_id, &uri) {
                return Ok(JsonRpcResponse::success(
                    request.id.unwrap_or(Value::Null),
                    json!({}),
                ));
            }
        }

        // Forward unsubscribe request to the backend server
        let transports = {
            let session_read = session.read().await;
            session_read
                .transports
                .clone()
                .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?
        };

        let backend_request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: request.id.clone(),
            method: "resources/unsubscribe".to_string(),
            params: Some(json!({ "uri": uri })),
        };

        match transports.send_request(&server_id, backend_request).await {
            Ok(response) => {
                tracing::info!("Unsubscribed from resource {} on server {}", uri, server_id);
                Ok(response)
            }
            Err(e) => Ok(JsonRpcResponse::error(
                request.id.unwrap_or(Value::Null),
                JsonRpcError::custom(-32603, format!("Unsubscribe failed: {}", e), None),
            )),
        }
    }

    /// Handle resources/templates/list request
    ///
    /// Broadcasts to all servers and merges resource template results,
    /// namespacing template names with server_id prefix.
    pub(crate) async fn handle_resource_templates_list(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        let ids = session.read().await.allowed_servers.clone();
        self.refresh_resource_templates(session, request, ids).await
    }

    pub(super) async fn refresh_resource_templates(
        &self,
        session: Arc<RwLock<GatewaySession>>,
        request: JsonRpcRequest,
        allowed_servers: Vec<String>,
    ) -> AppResult<JsonRpcResponse> {
        let request_id = request.id.clone();
        let session_read = session.read().await;
        let transports = session_read
            .transports
            .clone()
            .ok_or_else(|| AppError::Mcp("Session not initialized".to_string()))?;
        drop(session_read);

        let timeout = Duration::from_secs(self.config.server_timeout_seconds);
        let max_retries = self.config.max_retry_attempts;
        let deadline = tokio::time::Instant::now() + timeout;

        let results =
            broadcast_request(&allowed_servers, request, &transports, timeout, max_retries).await;

        let (successes, mut failures) = separate_results(results);

        // Merge resource templates from all servers, namespacing names with
        // the server's slug as tools, resources and prompts are, exhausting
        // pagination for each server
        let name_mapping = self.build_server_id_to_name_mapping(&allowed_servers);
        let mut all_templates: Vec<serde_json::Value> = Vec::new();

        for (server_id, value) in successes {
            // Collect templates from the first page
            let Some(mut server_templates) = value
                .get("resourceTemplates")
                .and_then(Value::as_array)
                .cloned()
            else {
                failures.push(ServerFailure {
                    server_id,
                    error: "Invalid resource template catalog response".into(),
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
                        "resources/templates/list pagination: hit max page limit ({}) for server {}",
                        MAX_PAGES,
                        server_id
                    );
                    complete = false;
                    break;
                }

                let page_request = JsonRpcRequest::new(
                    Some(json!(format!("page-{}", page))),
                    "resources/templates/list".to_string(),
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
                                .and_then(|r| r.get("resourceTemplates"))
                                .and_then(Value::as_array)
                                .is_none()
                        {
                            complete = false;
                            break;
                        }
                        if let Some(result) = &response.result {
                            if let Some(templates) =
                                result.get("resourceTemplates").and_then(|t| t.as_array())
                            {
                                server_templates.extend(templates.iter().cloned());
                            }
                            next_cursor = result
                                .get("nextCursor")
                                .and_then(|c| c.as_str())
                                .map(|s| s.to_string());
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(
                            "resources/templates/list pagination error for server {} (page {}): {}",
                            server_id,
                            page,
                            e
                        );
                        complete = false;
                        break;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "resources/templates/list pagination timeout for server {} (page {})",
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
                    error: "Incomplete resource template catalog pagination".into(),
                });
                continue;
            }

            if page > 1 {
                tracing::info!(
                    "resources/templates/list: fetched {} templates from server {} across {} pages",
                    server_templates.len(),
                    server_id,
                    page
                );
            }

            // Namespace the template names
            for template in server_templates {
                let mut namespaced = template;
                if let Some(obj) = namespaced.as_object_mut() {
                    if let Some(name) = obj
                        .get("name")
                        .and_then(|n| n.as_str())
                        .map(|n| n.to_string())
                    {
                        obj.insert("server_id".into(), json!(server_id));
                        obj.insert("original_name".into(), json!(name));
                        let prefix = name_mapping.get(&server_id).unwrap_or(&server_id);
                        let ns_name = apply_namespace(prefix, &name);
                        obj.insert("name".to_string(), serde_json::json!(ns_name));
                    }
                }
                all_templates.push(namespaced);
            }
        }

        {
            let state = session.read().await;
            self.remember_discovery(
                &state,
                &allowed_servers,
                "resourceTemplates",
                &mut all_templates,
                &failures,
                |item| {
                    (
                        item["server_id"].as_str().unwrap_or(""),
                        item["original_name"].as_str().unwrap_or(""),
                    )
                },
            );
            all_templates = self.visible_cached_templates(&state, all_templates);
        }

        // Store failures for diagnostics
        if !failures.is_empty() {
            let mut session_write = session.write().await;
            session_write.last_broadcast_failures = failures.clone();
        }

        let mut result = json!({ "resourceTemplates": all_templates });
        if !failures.is_empty() {
            result["_meta"] = json!({"partial_failure":true,"failures":failures});
        }
        let result = session.read().await.with_initialization_failures(result);
        Ok(JsonRpcResponse::success(
            request_id.unwrap_or(Value::Null),
            result,
        ))
    }
}
