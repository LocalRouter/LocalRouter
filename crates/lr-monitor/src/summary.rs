use crate::types::{EventStatus, MonitorEvent, MonitorEventData, MonitorEventSummary};

/// `finish_reason` of an LLM call whose client left before the answer's end.
pub const STOPPED_BY_CLIENT: &str = "stopped by the client";

fn secret_action(data: &MonitorEventData) -> Option<&'static str> {
    match data {
        MonitorEventData::SecretScan {
            action_taken,
            findings,
            ..
        } => {
            if action_taken.as_deref() == Some("storage_warning") {
                Some("storage_warning")
            } else if action_taken.as_deref() == Some("storage_recovered") {
                Some("storage_recovered")
            } else if action_taken.as_deref() == Some("protect_warning") {
                Some("protect_warning")
            } else if action_taken.as_deref() == Some("restore_warning") {
                Some("restore_warning")
            } else if action_taken.as_deref() == Some("restore") {
                Some("restore")
            } else if action_taken.as_deref() == Some("redact")
                || findings
                    .as_ref()
                    .and_then(|f| f.as_array())
                    .is_some_and(|findings| {
                        findings.iter().any(|finding| finding["redacted"] == true)
                    })
            {
                Some("redact")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Generate a one-line summary string from event data for list display.
/// For combined events, the summary changes based on status (pending vs complete/error).
pub fn generate_summary(event: &MonitorEvent) -> String {
    if event.payload_redacted {
        return format!("{:?}: payloads not retained", event.event_type);
    }
    match &event.data {
        // LLM Call (combined)
        MonitorEventData::LlmCall {
            endpoint,
            model,
            message_count,
            stream,
            provider,
            total_tokens,
            status_code,
            error,
            routing_info,
            finish_reason,
            ..
        } => match event.status {
            EventStatus::Pending => {
                let stream_label = if *stream { " (stream)" } else { "" };
                format!(
                    "{} → {} ({} msgs{})",
                    endpoint, model, message_count, stream_label
                )
            }
            EventStatus::Complete if finish_reason.as_deref() == Some(STOPPED_BY_CLIENT) => {
                let prov = provider.as_deref().unwrap_or("?");
                format!("{prov}/{model} — {STOPPED_BY_CLIENT}")
            }
            EventStatus::Complete => {
                let prov = provider.as_deref().unwrap_or("?");
                let tokens = total_tokens.unwrap_or(0);
                let retry_label = match routing_info {
                    Some(ri) if ri.total_attempts > 1 => {
                        format!(" ({} attempts)", ri.total_attempts)
                    }
                    _ => String::new(),
                };
                format!("{}/{} — {} tokens{}", prov, model, tokens, retry_label)
            }
            EventStatus::Error => {
                let prov = provider.as_deref().unwrap_or("?");
                let code = status_code.unwrap_or(0);
                let err = error.as_deref().unwrap_or("unknown error");
                format!("{}/{} — HTTP {} {}", prov, model, code, truncate(err, 40))
            }
        },

        // MCP Tool Call
        MonitorEventData::McpToolCall {
            tool_name,
            success,
            error,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("tools/call → {}", tool_name)
            }
            EventStatus::Complete => {
                let status = if success.unwrap_or(true) {
                    "OK"
                } else {
                    "Error"
                };
                format!("tools/call {} ({})", tool_name, status)
            }
            EventStatus::Error => {
                let err = error.as_deref().unwrap_or("failed");
                format!("tools/call {} — {}", tool_name, truncate(err, 40))
            }
        },

        // MCP Resource Read
        MonitorEventData::McpResourceRead {
            uri,
            success,
            error,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("resources/read → {}", truncate(uri, 60))
            }
            EventStatus::Complete => {
                let status = if success.unwrap_or(true) {
                    "OK"
                } else {
                    "Error"
                };
                format!("resources/read {} ({})", truncate(uri, 50), status)
            }
            EventStatus::Error => {
                let err = error.as_deref().unwrap_or("failed");
                format!(
                    "resources/read {} — {}",
                    truncate(uri, 40),
                    truncate(err, 30)
                )
            }
        },

        // MCP Prompt Get
        MonitorEventData::McpPromptGet {
            prompt_name,
            success,
            error,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("prompts/get → {}", prompt_name)
            }
            EventStatus::Complete => {
                let status = if success.unwrap_or(true) {
                    "OK"
                } else {
                    "Error"
                };
                format!("prompts/get {} ({})", prompt_name, status)
            }
            EventStatus::Error => {
                let err = error.as_deref().unwrap_or("failed");
                format!("prompts/get {} — {}", prompt_name, truncate(err, 40))
            }
        },

        MonitorEventData::McpPushEvent {
            event_name,
            decision,
            ..
        } => format!("push {} ({})", event_name, decision),

        // MCP Elicitation
        MonitorEventData::McpElicitation {
            message, action, ..
        } => match event.status {
            EventStatus::Pending => {
                format!("elicitation → {}", truncate(message, 60))
            }
            _ => {
                let act = action.as_deref().unwrap_or("?");
                format!("elicitation ← {}", act)
            }
        },

        // MCP Sampling
        MonitorEventData::McpSampling {
            message_count,
            model_hint,
            action,
            ..
        } => match event.status {
            EventStatus::Pending => {
                let model = model_hint.as_deref().unwrap_or("any");
                format!("sampling → {} msgs ({})", message_count, model)
            }
            _ => {
                let act = action.as_deref().unwrap_or("?");
                format!("sampling ← {}", act)
            }
        },

        // Guardrail Scan (input)
        MonitorEventData::GuardrailScan {
            direction,
            result,
            flagged_categories,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("guardrail scan ({})", direction)
            }
            _ => {
                let res = result.as_deref().unwrap_or("?");
                if let Some(cats) = flagged_categories {
                    if !cats.is_empty() {
                        let cat_names: Vec<&str> =
                            cats.iter().map(|c| c.category.as_str()).collect();
                        return format!("guardrail: {} [{}]", res, cat_names.join(", "));
                    }
                }
                format!("guardrail: {}", res)
            }
        },

        // Guardrail Response Scan (output)
        MonitorEventData::GuardrailResponseScan {
            direction,
            result,
            flagged_categories,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("response guardrail scan ({})", direction)
            }
            _ => {
                let res = result.as_deref().unwrap_or("?");
                if let Some(cats) = flagged_categories {
                    if !cats.is_empty() {
                        let cat_names: Vec<&str> =
                            cats.iter().map(|c| c.category.as_str()).collect();
                        return format!("response guardrail: {} [{}]", res, cat_names.join(", "));
                    }
                }
                format!("response guardrail: {}", res)
            }
        },

        // Secret Scan
        MonitorEventData::SecretScan {
            findings_count,
            action_taken,
            ..
        } => match event.status {
            EventStatus::Pending => "secret scan check".to_string(),
            _ => {
                let count = findings_count.unwrap_or(0);
                let action = action_taken.as_deref().unwrap_or("?");
                let label = match secret_action(&event.data) {
                    Some("storage_warning") => "Secret Storage Unavailable",
                    Some("storage_recovered") => "Secret Storage Recovered",
                    Some("restore_warning") => "Secret Not Restored",
                    Some("protect_warning") => "Secret Scan Warning",
                    Some("restore") => "Secret Restored",
                    Some("redact") => "Secret Redacted",
                    _ => "Secret Scan",
                };
                format!("{label}: {count} references ({action})")
            }
        },

        // RouteLLM Classify
        MonitorEventData::RouteLlmClassify {
            original_model,
            selected_tier,
            win_rate,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("classify: {}", original_model)
            }
            _ => {
                let tier = selected_tier.as_deref().unwrap_or("?");
                let rate = win_rate.unwrap_or(0.0);
                format!("classified: {} (win_rate={:.2})", tier, rate)
            }
        },

        // ---- Standalone events (unchanged) ----
        MonitorEventData::RoutingDecision {
            routing_type,
            original_model,
            final_model,
            ..
        } => {
            if original_model == final_model {
                format!("{}: {}", routing_type, final_model)
            } else {
                format!("{}: {} → {}", routing_type, original_model, final_model)
            }
        }

        MonitorEventData::AuthError {
            error_type,
            endpoint,
            status_code,
            ..
        } => {
            format!("HTTP {} {} — {}", status_code, endpoint, error_type)
        }
        MonitorEventData::AccessDenied {
            reason,
            endpoint,
            status_code,
            ..
        } => {
            format!("HTTP {} {} — {}", status_code, endpoint, reason)
        }

        MonitorEventData::RateLimitEvent {
            reason,
            status_code,
            ..
        } => {
            format!("HTTP {} — {}", status_code, reason)
        }

        MonitorEventData::ValidationError {
            endpoint,
            field,
            message,
            ..
        } => {
            if let Some(f) = field {
                format!("{} — {} ({})", endpoint, message, f)
            } else {
                format!("{} — {}", endpoint, message)
            }
        }

        MonitorEventData::McpServerEvent {
            server_id,
            server_name,
            action,
            message,
        } => {
            let server = server_name.as_deref().unwrap_or(server_id);
            format!(
                "{}: {} — {}",
                server,
                mcp_server_action_label(action),
                truncate(message, 80)
            )
        }

        MonitorEventData::OAuthEvent {
            action,
            client_id_hint,
            status_code,
            ..
        } => {
            if let Some(cid) = client_id_hint {
                format!("HTTP {} {} ({})", status_code, action, truncate(cid, 16))
            } else {
                format!("HTTP {} {}", status_code, action)
            }
        }

        MonitorEventData::InternalError {
            error_type,
            status_code,
            message,
        } => {
            format!(
                "HTTP {} {}: {}",
                status_code,
                error_type,
                truncate(message, 50)
            )
        }

        MonitorEventData::ModerationEvent {
            reason,
            status_code,
            ..
        } => {
            format!("HTTP {} — {}", status_code, reason)
        }

        MonitorEventData::ConnectionError {
            transport,
            action,
            message,
        } => {
            format!("{} {} — {}", transport, action, truncate(message, 50))
        }

        MonitorEventData::PromptCompression {
            reduction_percent, ..
        } => {
            format!("compression: {:.1}% reduction", reduction_percent)
        }
        MonitorEventData::JsonRepair { model, repairs, .. } => {
            let fixes = if repairs.len() == 1 { "fix" } else { "fixes" };
            format!("json repair: {} {} — {}", repairs.len(), fixes, model)
        }
        MonitorEventData::MemoryCompaction {
            session_id,
            model,
            transcript_bytes,
            summary_bytes,
            compression_ratio,
            error,
            ..
        } => match event.status {
            EventStatus::Pending => {
                format!("compacting session {} via {}", session_id, model)
            }
            EventStatus::Complete => {
                let summary_b = summary_bytes.unwrap_or(0);
                let ratio = compression_ratio.unwrap_or(0.0);
                format!(
                    "compacted {}: {}B \u{2192} {}B ({:.0}% reduction)",
                    session_id, transcript_bytes, summary_b, ratio
                )
            }
            EventStatus::Error => {
                let err = error.as_deref().unwrap_or("unknown error");
                format!(
                    "compaction failed for {}: {}",
                    session_id,
                    truncate(err, 40)
                )
            }
        },
        MonitorEventData::FirewallDecision {
            firewall_type,
            item_name,
            action,
            ..
        } => {
            format!("{} firewall: {} ({})", firewall_type, item_name, action)
        }
        MonitorEventData::SseConnection { action, session_id } => {
            format!("SSE {}: {}", action, truncate(session_id, 16))
        }
        MonitorEventData::ProxyPassthrough {
            mode,
            host,
            port,
            method,
            path,
            ..
        } => {
            // Destination first — that's what identifies the stray client
            // ("github.com" → git). Never any body or query content.
            let dest = if *port == 443 || *port == 80 {
                host.clone()
            } else {
                format!("{host}:{port}")
            };
            match (method, path) {
                (Some(m), Some(p)) => {
                    format!("passthrough: {} {}{}", m, dest, truncate(p, 48))
                }
                _ => format!("passthrough: {} ({})", dest, mode.label()),
            }
        }
    }
}

/// Create a summary from a full event.
pub fn to_summary(event: &MonitorEvent) -> MonitorEventSummary {
    let (question, answer) = crate::preview::question_and_answer(&event.data);
    MonitorEventSummary {
        secret_action: secret_action(&event.data).map(str::to_owned),
        payload_redacted: event.payload_redacted,
        payload_trimmed: event.payload_trimmed,
        id: event.id.clone(),
        sequence: event.sequence,
        timestamp: event.timestamp,
        event_type: event.event_type,
        client_id: event.client_id.clone(),
        client_name: event.client_name.clone(),
        status: event.status,
        duration_ms: event.duration_ms,
        summary: generate_summary(event),
        question,
        answer,
        session_id: event.session_id.clone(),
        conversation: event.conversation.clone(),
        source: match &event.data {
            MonitorEventData::LlmCall { source, .. } => Some(*source),
            _ => None,
        },
        duplicate_hop: match &event.data {
            MonitorEventData::LlmCall { duplicate_hop, .. } => *duplicate_hop,
            _ => None,
        },
        trace_id: match &event.data {
            MonitorEventData::LlmCall { trace_id, .. } => trace_id.clone(),
            _ => None,
        },
        client_api: match &event.data {
            MonitorEventData::LlmCall { client_api, .. } => *client_api,
            _ => None,
        },
        upstream_api: match &event.data {
            MonitorEventData::LlmCall { upstream_api, .. } => *upstream_api,
            _ => None,
        },
    }
}

/// Plain-language label for an MCP server event action
pub fn mcp_server_action_label(action: &str) -> &str {
    match action {
        "connection_failed" => "failed to start",
        "disconnected" => "stopped responding",
        "health_check_failed" => "health check failed",
        "health_changed" => "health changed",
        "stop_failed" => "failed to stop",
        "path_resolution_failed" => "could not find command",
        "gateway_error" => "gateway error",
        other => other,
    }
}

fn truncate(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        s
    } else {
        let mut end = max_len;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }
}

#[cfg(test)]
mod source_tests {
    use crate::store::MonitorEventStore;
    use crate::types::{
        EventStatus, LlmCallSource, LlmProtocol, MonitorEventData, MonitorEventType,
    };

    fn llm_call(source: LlmCallSource) -> MonitorEventData {
        MonitorEventData::LlmCall {
            client_api: None,
            upstream_api: None,
            requested_model: None,
            cached_input_tokens: None,
            endpoint: "/v1/messages".into(),
            model: "claude".into(),
            stream: false,
            message_count: 1,
            has_tools: false,
            tool_count: 0,
            request_body: serde_json::json!({}),
            source,
            protocol: LlmProtocol::Anthropic,
            raw_request: None,
            raw_response: None,
            transformed_body: None,
            transformations_applied: None,
            provider: None,
            status_code: Some(200),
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
        }
    }

    #[test]
    fn summary_carries_llm_call_source() {
        let store = MonitorEventStore::new(8);
        store.push(
            MonitorEventType::LlmCall,
            Some("c".into()),
            None,
            None,
            llm_call(LlmCallSource::Proxy),
            EventStatus::Complete,
            None,
        );
        let listed = store.list(0, 10, None);
        assert_eq!(listed.events[0].source, Some(LlmCallSource::Proxy));
    }

    #[test]
    fn summary_carries_client_and_upstream_api() {
        use lr_types::LlmApi;
        let store = MonitorEventStore::new(8);
        let mut data = llm_call(LlmCallSource::Api);
        if let MonitorEventData::LlmCall {
            client_api,
            upstream_api,
            ..
        } = &mut data
        {
            *client_api = Some(LlmApi::Responses);
            *upstream_api = Some(LlmApi::AnthropicMessages);
        }
        store.push(
            MonitorEventType::LlmCall,
            None,
            None,
            None,
            data,
            EventStatus::Complete,
            None,
        );
        let listed = store.list(0, 10, None);
        assert_eq!(listed.events[0].client_api, Some(LlmApi::Responses));
        assert_eq!(
            listed.events[0].upstream_api,
            Some(LlmApi::AnthropicMessages)
        );
        let json = serde_json::to_value(&listed.events[0]).unwrap();
        assert_eq!(json["client_api"], "responses");
        assert_eq!(json["upstream_api"], "anthropic_messages");
    }

    #[test]
    fn list_and_updates_expose_searchable_question_and_answer() {
        use crate::types::MonitorEventFilter;
        let store = MonitorEventStore::new(8);
        let mut data = llm_call(LlmCallSource::Api);
        if let MonitorEventData::LlmCall { request_body, .. } = &mut data {
            *request_body =
                serde_json::json!({"messages":[{"role":"user","content":"How\nshould I retry?"}]});
        }
        let id = store.push(
            MonitorEventType::LlmCall,
            None,
            None,
            None,
            data,
            EventStatus::Pending,
            None,
        );
        let filter = MonitorEventFilter {
            search: Some("RETRY".into()),
            ..Default::default()
        };
        let pending = store.list(0, 10, Some(&filter));
        assert_eq!(pending.events[0].question, "How should I retry?");
        assert_eq!(pending.events[0].answer, "");
        store.update(&id, |event| {
            event.status = EventStatus::Complete;
            if let MonitorEventData::LlmCall {
                content_preview, ..
            } = &mut event.data
            {
                *content_preview = Some("Use\nbackoff.".into());
            }
        });
        let filter = MonitorEventFilter {
            search: Some("BACKOFF".into()),
            ..Default::default()
        };
        let complete = store.list(0, 10, Some(&filter));
        assert_eq!(complete.events[0].question, "How should I retry?");
        assert_eq!(complete.events[0].answer, "Use backoff.");
        let filter = MonitorEventFilter {
            event_types: Some(vec![]),
            ..Default::default()
        };
        assert!(store.list(0, 10, Some(&filter)).events.is_empty());
    }

    #[test]
    fn non_llm_events_have_no_source() {
        let store = MonitorEventStore::new(8);
        store.push(
            MonitorEventType::AuthError,
            None,
            None,
            None,
            MonitorEventData::AuthError {
                error_type: "invalid_key".into(),
                endpoint: "/v1/messages".into(),
                message: "nope".into(),
                status_code: 401,
            },
            EventStatus::Error,
            None,
        );
        let listed = store.list(0, 10, None);
        assert_eq!(listed.events[0].source, None);
    }
}
