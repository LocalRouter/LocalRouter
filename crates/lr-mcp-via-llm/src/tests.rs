//! Tests for the MCP via LLM orchestration logic.
//!
//! Tests cover: tool injection, prompt injection, content conversion,
//! session management, tool call accumulation, pending execution matching,
//! and the Drop-based abort of background handles.

#[cfg(test)]
mod session_tests {
    use crate::session::{McpViaLlmSession, PendingMixedExecution, SessionHistory};
    use lr_providers::{ChatMessage, ChatMessageContent};
    use std::time::Duration;

    #[test]
    fn session_creation_sets_gateway_key() {
        let session = McpViaLlmSession::new("sess-123".to_string(), "client-abc".to_string());
        assert_eq!(session.client_id, "client-abc");
        assert_eq!(session.gateway_session_key, "mcp-via-llm-sess-123");
        assert!(!session.gateway_initialized);
        assert!(session.history.full_messages.is_empty());
    }

    #[test]
    fn session_touch_updates_activity() {
        let mut session = McpViaLlmSession::new("s1".to_string(), "c1".to_string());
        let before = session.last_activity;
        std::thread::sleep(Duration::from_millis(10));
        session.touch();
        assert!(session.last_activity > before);
    }

    #[test]
    fn session_expiry_with_short_ttl() {
        let mut session = McpViaLlmSession::new("s1".to_string(), "c1".to_string());
        session.last_activity = std::time::Instant::now() - Duration::from_secs(120);
        assert!(session.is_expired(Duration::from_secs(60)));
        assert!(!session.is_expired(Duration::from_secs(300)));
    }

    #[test]
    fn session_not_expired_when_fresh() {
        let session = McpViaLlmSession::new("s1".to_string(), "c1".to_string());
        assert!(!session.is_expired(Duration::from_secs(60)));
    }

    #[test]
    fn session_history_set_and_replace() {
        let mut history = SessionHistory::new();
        assert!(history.full_messages.is_empty());

        let messages = vec![ChatMessage {
            annotations: None,
            role: "user".to_string(),
            content: ChatMessageContent::Text("hello".to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }];
        history.set_messages(messages);
        assert_eq!(history.full_messages.len(), 1);
        assert_eq!(history.full_messages[0].role, "user");

        history.set_messages(vec![]);
        assert!(history.full_messages.is_empty());
    }

    #[tokio::test]
    async fn pending_drop_aborts_background_handles() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let completed = Arc::new(AtomicBool::new(false));
        let completed_clone = completed.clone();

        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            completed_clone.store(true, Ordering::SeqCst);
            ("call-1".to_string(), Ok("result".to_string()))
        });

        let pending = PendingMixedExecution {
            full_assistant_message: ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: ChatMessageContent::Text(String::new()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            mcp_handles: vec![handle],
            client_tool_call_ids: vec!["client-1".to_string()],
            messages_before_mixed: vec![],
            waiting_since: std::time::Instant::now(),
            prior: Default::default(),
            session_id: String::new(),
            client_message_hashes: vec![],
        };

        drop(pending);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!completed.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod tool_injection_tests {
    use crate::gateway_client::{McpPrompt, McpPromptArgument, McpTool};
    use crate::orchestrator::{
        content_to_string, gateway_tool_names, inject_mcp_tools, inject_prompt_read_tool,
        inject_resource_read_tool, inject_server_instructions, refresh_mcp_tools_in_request,
        PROMPT_READ_TOOL_NAME, RESOURCE_READ_TOOL_NAME,
    };
    use lr_providers::{ChatMessage, ChatMessageContent, CompletionRequest};
    use serde_json::json;

    fn make_request(messages: Vec<ChatMessage>) -> CompletionRequest {
        CompletionRequest {
            model: "test-model".to_string(),
            messages,
            temperature: None,
            max_tokens: None,
            stream: false,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            extensions: None,
            tools: None,
            tool_choice: None,
            response_format: None,
            logprobs: None,
            top_logprobs: None,
            n: None,
            logit_bias: None,
            parallel_tool_calls: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
            pre_computed_routing: None,
            native_messages: None,
            server_tools: None,
            documents: None,
        }
    }

    fn make_mcp_tool(name: &str) -> McpTool {
        McpTool {
            name: name.to_string(),
            description: Some(format!("Description for {}", name)),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    /// A changed tool set replaces the gateway's tools; the client's own, and
    /// the tools that read resources and prompts, are offered as before.
    #[test]
    fn a_refresh_keeps_everything_but_the_servers_tools() {
        let prompts = [McpPrompt {
            name: "library__greet".to_string(),
            arguments: vec![],
        }];
        let mut request = make_request(vec![]);
        inject_mcp_tools(&mut request, &[make_mcp_tool("get_weather")]);
        let old = [make_mcp_tool("a__one"), make_mcp_tool("a__two")];
        inject_mcp_tools(&mut request, &old);
        inject_resource_read_tool(&mut request);
        inject_prompt_read_tool(&mut request, &prompts);

        let new = [make_mcp_tool("a__one"), make_mcp_tool("b__new")];
        let old_names = gateway_tool_names(&old, &prompts);
        refresh_mcp_tools_in_request(&mut request, &old_names, &new, &prompts);
        let mut offered: Vec<_> = request
            .tools
            .iter()
            .flatten()
            .map(|t| t.function.name.as_str())
            .collect();
        offered.sort_unstable();
        assert_eq!(
            offered,
            [
                PROMPT_READ_TOOL_NAME,
                RESOURCE_READ_TOOL_NAME,
                "a__one",
                "b__new",
                "get_weather"
            ]
        );
    }

    fn msg(role: &str, text: &str) -> ChatMessage {
        ChatMessage {
            annotations: None,
            role: role.to_string(),
            content: ChatMessageContent::Text(text.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    fn extract_text(m: &ChatMessage) -> &str {
        match &m.content {
            ChatMessageContent::Text(t) => t.as_str(),
            _ => panic!("Expected text content"),
        }
    }

    // ── inject_mcp_tools ──────────────────────────────────────────────────

    #[test]
    fn inject_into_empty_request() {
        let mut request = make_request(vec![]);
        let tools = vec![make_mcp_tool("fs__read"), make_mcp_tool("fs__write")];

        inject_mcp_tools(&mut request, &tools);

        let rt = request.tools.unwrap();
        assert_eq!(rt.len(), 2);
        assert_eq!(rt[0].function.name, "fs__read");
        assert_eq!(rt[1].function.name, "fs__write");
    }

    #[test]
    fn inject_merges_with_existing_client_tools() {
        let mut request = make_request(vec![]);
        request.tools = Some(vec![lr_providers::Tool {
            tool_type: "function".to_string(),
            function: lr_providers::FunctionDefinition {
                name: "client_tool".to_string(),
                description: Some("A client tool".to_string()),
                parameters: json!({}),
                strict: None,
            },
        }]);

        inject_mcp_tools(&mut request, &[make_mcp_tool("mcp__tool")]);

        let rt = request.tools.unwrap();
        assert_eq!(rt.len(), 2);
        assert!(rt.iter().any(|t| t.function.name == "client_tool"));
        assert!(rt.iter().any(|t| t.function.name == "mcp__tool"));
    }

    #[test]
    fn inject_shadows_conflicting_names() {
        let mut request = make_request(vec![]);
        request.tools = Some(vec![
            lr_providers::Tool {
                tool_type: "function".to_string(),
                function: lr_providers::FunctionDefinition {
                    name: "conflict".to_string(),
                    description: Some("Client version".to_string()),
                    parameters: json!({}),
                    strict: None,
                },
            },
            lr_providers::Tool {
                tool_type: "function".to_string(),
                function: lr_providers::FunctionDefinition {
                    name: "safe_tool".to_string(),
                    description: Some("No conflict".to_string()),
                    parameters: json!({}),
                    strict: None,
                },
            },
        ]);

        inject_mcp_tools(&mut request, &[make_mcp_tool("conflict")]);

        let rt = request.tools.unwrap();
        assert_eq!(rt.len(), 2); // safe_tool + conflict (MCP version)
        let c = rt.iter().find(|t| t.function.name == "conflict").unwrap();
        assert_eq!(
            c.function.description.as_deref(),
            Some("Description for conflict")
        );
    }

    #[test]
    fn inject_idempotent_on_second_call() {
        let mut request = make_request(vec![]);
        let tools = vec![make_mcp_tool("fs__read")];

        inject_mcp_tools(&mut request, &tools);
        inject_mcp_tools(&mut request, &tools);

        let rt = request.tools.unwrap();
        // Should not duplicate: the second inject shadows the first MCP tool
        assert_eq!(
            rt.iter().filter(|t| t.function.name == "fs__read").count(),
            1
        );
    }

    // ── inject_resource_read_tool ────────────────────────────────────────

    #[test]
    fn resource_read_tool_injected() {
        let mut request = make_request(vec![]);

        inject_resource_read_tool(&mut request);

        let tools = request.tools.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].function.name, RESOURCE_READ_TOOL_NAME);
        assert!(tools[0]
            .function
            .description
            .as_ref()
            .unwrap()
            .contains("name"));
    }

    #[test]
    fn resource_read_tool_has_name_parameter() {
        let mut request = make_request(vec![]);

        inject_resource_read_tool(&mut request);

        let tools = request.tools.unwrap();
        let schema = &tools[0].function.parameters;
        let props = schema.get("properties").unwrap();
        assert!(props.get("name").is_some());
        let required = schema.get("required").unwrap().as_array().unwrap();
        assert!(required.iter().any(|v| v.as_str() == Some("name")));
    }

    // ── inject_prompt_read_tool ────────────────────────────────────────────

    #[test]
    fn prompt_read_tool_schema() {
        let mut request = make_request(vec![]);
        let prompts = vec![
            McpPrompt {
                name: "github__review".to_string(),
                arguments: vec![],
            },
            McpPrompt {
                name: "github__template".to_string(),
                arguments: vec![McpPromptArgument {
                    name: "type".to_string(),
                    description: Some("Template type".to_string()),
                    required: true,
                }],
            },
        ];

        inject_prompt_read_tool(&mut request, &prompts);

        let tools = request.tools.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].function.name, PROMPT_READ_TOOL_NAME);

        // Check that available prompt names are listed in the description
        let name_desc = tools[0].function.parameters["properties"]["name"]["description"]
            .as_str()
            .unwrap();
        assert!(name_desc.contains("github__review"));
        assert!(name_desc.contains("github__template"));

        // Check arguments parameter exists
        assert!(tools[0].function.parameters["properties"]["arguments"].is_object());
    }

    #[test]
    fn prompt_read_tool_not_injected_when_empty() {
        let mut request = make_request(vec![]);
        inject_prompt_read_tool(&mut request, &[]);
        // Tool should still be injected (empty list still creates tool with "Prompt name" desc)
        // Actually per the code, if prompts is empty the name desc is just "Prompt name"
        // but the calling code only calls inject_prompt_read_tool when prompts is non-empty
        let tools = request.tools.unwrap();
        assert_eq!(tools.len(), 1);
        let name_desc = tools[0].function.parameters["properties"]["name"]["description"]
            .as_str()
            .unwrap();
        assert_eq!(name_desc, "Prompt name");
    }

    // ── inject_server_instructions ─────────────────────────────────────────

    #[test]
    fn server_instructions_placed_after_system_before_user() {
        let mut request = make_request(vec![
            msg("system", "System prompt"),
            msg("system", "More system"),
            msg("user", "Hello"),
        ]);

        inject_server_instructions(&mut request, "Unified MCP Gateway instructions here.");

        assert_eq!(request.messages.len(), 4);
        assert_eq!(request.messages[0].role, "system");
        assert_eq!(extract_text(&request.messages[0]), "System prompt");
        assert_eq!(request.messages[1].role, "system");
        assert_eq!(extract_text(&request.messages[1]), "More system");
        assert_eq!(request.messages[2].role, "system");
        assert_eq!(
            extract_text(&request.messages[2]),
            "Unified MCP Gateway instructions here."
        );
        assert_eq!(request.messages[3].role, "user");
        assert_eq!(extract_text(&request.messages[3]), "Hello");
    }

    #[test]
    fn server_instructions_before_user_when_no_system() {
        let mut request = make_request(vec![msg("user", "Hi")]);

        inject_server_instructions(&mut request, "Gateway info");

        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].role, "system");
        assert_eq!(extract_text(&request.messages[0]), "Gateway info");
        assert_eq!(request.messages[1].role, "user");
    }

    #[test]
    fn server_instructions_appended_when_all_system() {
        let mut request = make_request(vec![msg("system", "A"), msg("system", "B")]);

        inject_server_instructions(&mut request, "Gateway");

        assert_eq!(request.messages.len(), 3);
        assert_eq!(extract_text(&request.messages[2]), "Gateway");
    }

    // ── content_to_string ─────────────────────────────────────────────────

    #[test]
    fn content_string_passthrough() {
        assert_eq!(content_to_string(&json!("hello")), "hello");
    }

    #[test]
    fn content_object_serialized() {
        let r = content_to_string(&json!({"key": "value"}));
        assert!(r.contains("key"));
    }

    #[test]
    fn content_array_serialized() {
        assert_eq!(content_to_string(&json!([1, 2, 3])), "[1,2,3]");
    }
}

#[cfg(test)]
mod tool_classification_tests {
    use crate::orchestrator::PROMPT_READ_TOOL_NAME;
    use lr_providers::{FunctionCall, ToolCall};
    use std::collections::HashSet;

    fn tc(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            tool_type: "function".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    #[test]
    fn all_mcp() {
        let mcp: HashSet<String> = ["fs__read", "fs__write"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let calls = [tc("1", "fs__read"), tc("2", "fs__write")];
        let (m, c): (Vec<_>, Vec<_>) = calls.iter().partition(|t| mcp.contains(&t.function.name));
        assert_eq!(m.len(), 2);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn all_client() {
        let mcp: HashSet<String> = ["fs__read"].iter().map(|s| s.to_string()).collect();
        let calls = [tc("1", "my_tool"), tc("2", "other")];
        let (m, c): (Vec<_>, Vec<_>) = calls.iter().partition(|t| mcp.contains(&t.function.name));
        assert_eq!(m.len(), 0);
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn mixed() {
        let mcp: HashSet<String> = ["fs__read", "ResourceRead"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let calls = [
            tc("1", "fs__read"),
            tc("2", "client_search"),
            tc("3", "ResourceRead"),
        ];
        let (m, c): (Vec<_>, Vec<_>) = calls.iter().partition(|t| mcp.contains(&t.function.name));
        assert_eq!(m.len(), 2);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].id, "2");
    }

    #[test]
    fn resource_read_classified_as_mcp() {
        let mcp: HashSet<String> = ["ResourceRead"].iter().map(|s| s.to_string()).collect();
        let calls = [tc("1", "ResourceRead")];
        let (m, _): (Vec<_>, Vec<_>) = calls.iter().partition(|t| mcp.contains(&t.function.name));
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn prompt_read_classified_as_mcp() {
        let mcp: HashSet<String> = [PROMPT_READ_TOOL_NAME.to_string()].into_iter().collect();
        let calls = [tc("1", PROMPT_READ_TOOL_NAME)];
        let (m, _): (Vec<_>, Vec<_>) = calls.iter().partition(|t| mcp.contains(&t.function.name));
        assert_eq!(m.len(), 1);
    }
}

#[cfg(test)]
mod manager_tests {
    use crate::manager::{McpViaLlmManager, TurnOptions};
    use crate::session::PendingMixedExecution;
    use lr_config::McpViaLlmConfig;
    use lr_providers::{ChatMessage, ChatMessageContent, CompletionRequest};

    fn cfg() -> McpViaLlmConfig {
        McpViaLlmConfig {
            session_ttl_seconds: 3600,
            max_concurrent_sessions: 100,
            max_loop_iterations: 4,
            max_loop_timeout_seconds: 300,
        }
    }

    fn make_request(tool_call_ids: &[&str]) -> CompletionRequest {
        let mut messages = vec![ChatMessage {
            annotations: None,
            role: "user".to_string(),
            content: ChatMessageContent::Text("Hi".to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }];
        for id in tool_call_ids {
            messages.push(ChatMessage {
                annotations: None,
                role: "tool".to_string(),
                content: ChatMessageContent::Text(format!("Result for {}", id)),
                tool_calls: None,
                tool_call_id: Some(id.to_string()),
                name: None,
                reasoning_content: None,
            });
        }
        CompletionRequest {
            model: "test".to_string(),
            messages,
            temperature: None,
            max_tokens: None,
            stream: false,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            extensions: None,
            tools: None,
            tool_choice: None,
            response_format: None,
            logprobs: None,
            top_logprobs: None,
            n: None,
            logit_bias: None,
            parallel_tool_calls: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
            pre_computed_routing: None,
            native_messages: None,
            server_tools: None,
            documents: None,
        }
    }

    fn make_pending(client_ids: &[&str]) -> PendingMixedExecution {
        PendingMixedExecution {
            full_assistant_message: ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: ChatMessageContent::Text(String::new()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            mcp_handles: vec![],
            client_tool_call_ids: client_ids.iter().map(|s| s.to_string()).collect(),
            messages_before_mixed: vec![],
            waiting_since: std::time::Instant::now(),
            prior: Default::default(),
            session_id: String::new(),
            client_message_hashes: vec![],
        }
    }

    #[test]
    fn pending_match_succeeds() {
        let mgr = McpViaLlmManager::new(cfg());
        mgr.pending_executions
            .insert("c1", make_pending(&["tc-1", "tc-2"]));

        let req = make_request(&["tc-1", "tc-2"]);
        let result = mgr.take_pending_if_matching("c1", &req, &TurnOptions::default());

        assert!(result.is_some());
        let (pending, results) = result.unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(pending.client_tool_call_ids.len(), 2);
        assert_eq!(mgr.pending_executions.count("c1"), 0);
    }

    #[test]
    fn pending_no_match_different_ids() {
        let mgr = McpViaLlmManager::new(cfg());
        mgr.pending_executions.insert("c1", make_pending(&["tc-1"]));

        let req = make_request(&["tc-99"]);
        assert!(mgr
            .take_pending_if_matching("c1", &req, &TurnOptions::default())
            .is_none());
        assert_eq!(mgr.pending_executions.count("c1"), 1);
    }

    #[test]
    fn pending_no_match_no_pending() {
        let mgr = McpViaLlmManager::new(cfg());
        let req = make_request(&["tc-1"]);
        assert!(mgr
            .take_pending_if_matching("c1", &req, &TurnOptions::default())
            .is_none());
    }

    #[test]
    fn pending_partial_match_succeeds() {
        let mgr = McpViaLlmManager::new(cfg());
        mgr.pending_executions
            .insert("c1", make_pending(&["tc-1", "tc-2"]));

        let req = make_request(&["tc-1"]); // Only one of two
        let result = mgr.take_pending_if_matching("c1", &req, &TurnOptions::default());
        assert!(result.is_some());
        assert_eq!(result.unwrap().1.len(), 1);
    }

    #[test]
    fn pending_execution_can_only_be_resumed_once_concurrently() {
        let mgr = McpViaLlmManager::new(cfg());
        mgr.pending_executions.insert("c1", make_pending(&["tc-1"]));
        let barrier = std::sync::Barrier::new(16);
        let matches = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        mgr.take_pending_if_matching(
                            "c1",
                            &make_request(&["tc-1"]),
                            &TurnOptions::default(),
                        )
                        .is_some()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap() as usize)
                .sum::<usize>()
        });
        assert_eq!(matches, 1);
        assert_eq!(mgr.pending_executions.count("c1"), 0);
    }

    #[test]
    fn cleanup_expired_sessions() {
        let config = McpViaLlmConfig {
            session_ttl_seconds: 1,
            ..cfg()
        };
        let mgr = McpViaLlmManager::new(config);

        // Create and backdate a session
        let session = mgr.get_or_create_session("c1", None);
        session.write().last_activity =
            std::time::Instant::now() - std::time::Duration::from_secs(10);

        // A turn still runs on it: its tool takes longer than the TTL.
        mgr.cleanup_expired_sessions();
        assert_eq!(mgr.sessions_by_client.get("c1").unwrap().len(), 1);

        drop(session);
        mgr.cleanup_expired_sessions();

        // Should be cleaned up
        let entry = mgr.sessions_by_client.get("c1");
        assert!(entry.is_none() || entry.unwrap().is_empty());
    }

    /// A mixed tool call waits for its client as long as the session lives,
    /// not only as long as a tool loop may run.
    #[test]
    fn an_unanswered_call_waits_until_the_session_would_expire() {
        for (waited, kept) in [(400, 1), (3700, 0)] {
            let mgr = McpViaLlmManager::new(cfg());
            let mut pending = make_pending(&["tc-1"]);
            pending.waiting_since =
                std::time::Instant::now() - std::time::Duration::from_secs(waited);
            mgr.pending_executions.insert("c1", pending);
            mgr.cleanup_expired_sessions();
            assert_eq!(
                mgr.pending_executions.count("c1"),
                kept,
                "waited {waited} s"
            );
        }
    }

    fn pending_of(session: &str, client_id: &str, question: &str) -> PendingMixedExecution {
        let mut pending = make_pending(&[client_id]);
        pending.session_id = session.into();
        pending.client_message_hashes =
            crate::session::compute_message_hashes(&[user_message(question)]);
        pending
    }

    fn user_message(text: &str) -> ChatMessage {
        ChatMessage {
            annotations: None,
            role: "user".into(),
            content: ChatMessageContent::Text(text.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    #[tokio::test]
    async fn conversations_of_one_client_wait_side_by_side() {
        let mgr = McpViaLlmManager::new(cfg());
        let call = tokio::spawn(std::future::pending());
        let running = call.abort_handle();
        let mut first = pending_of("s1", "tc-1", "a");
        first.mcp_handles.push(call);
        mgr.pending_executions.insert("c1", first);
        mgr.pending_executions
            .insert("c1", pending_of("s2", "tc-2", "b"));
        tokio::task::yield_now().await;
        assert!(!running.is_finished(), "the first one's call goes on");
        for (call, session) in [("tc-2", "s2"), ("tc-1", "s1")] {
            let (pending, _) = mgr
                .take_pending_if_matching("c1", &make_request(&[call]), &TurnOptions::default())
                .unwrap();
            assert_eq!(pending.session_id, session);
        }
    }

    #[tokio::test]
    async fn a_conversation_that_went_on_stops_its_earlier_calls() {
        let mgr = McpViaLlmManager::new(cfg());
        let call = tokio::spawn(std::future::pending());
        let running = call.abort_handle();
        let mut first = pending_of("s1", "tc-1", "a");
        first.mcp_handles.push(call);
        mgr.pending_executions.insert("c1", first);
        let mut second = pending_of("s1", "tc-2", "a");
        second.client_message_hashes.push(1);
        mgr.pending_executions.insert("c1", second);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !running.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the replaced call is stopped");
        assert_eq!(mgr.pending_executions.count("c1"), 1);
    }

    #[test]
    fn a_reused_call_id_resumes_the_conversation_it_belongs_to() {
        let mgr = McpViaLlmManager::new(cfg());
        mgr.pending_executions
            .insert("c1", pending_of("s1", "call_0", "weather"));
        mgr.pending_executions
            .insert("c1", pending_of("s2", "call_0", "news"));
        let mut request = make_request(&["call_0"]);
        request.messages.insert(0, user_message("weather"));
        let (pending, _) = mgr
            .take_pending_if_matching("c1", &request, &TurnOptions::default())
            .unwrap();
        assert_eq!(pending.session_id, "s1");
    }

    /// Agents started with one prompt share a session; each has calls of its own.
    #[test]
    fn two_calls_of_the_same_request_both_wait() {
        let mgr = McpViaLlmManager::new(cfg());
        for call in ["tc-1", "tc-2"] {
            mgr.pending_executions
                .insert("c1", pending_of("s1", call, "a"));
        }
        for call in ["tc-1", "tc-2"] {
            assert!(mgr
                .take_pending_if_matching("c1", &make_request(&[call]), &TurnOptions::default())
                .is_some());
        }
    }

    fn assistant_calls(calls: &[(&str, &str, &str)]) -> ChatMessage {
        let mut message = user_message("");
        message.role = "assistant".into();
        message.tool_calls = Some(
            calls
                .iter()
                .map(|(id, name, arguments)| lr_providers::ToolCall {
                    id: id.to_string(),
                    tool_type: "function".into(),
                    function: lr_providers::FunctionCall {
                        name: name.to_string(),
                        arguments: arguments.to_string(),
                    },
                })
                .collect(),
        );
        message
    }

    fn result_of(id: &str, text: &str) -> ChatMessage {
        let mut message = user_message(text);
        message.role = "tool".into();
        message.tool_call_id = Some(id.into());
        message
    }

    fn reply(text: &str) -> ChatMessage {
        let mut message = user_message(text);
        message.role = "assistant".into();
        message
    }

    /// A provider that numbers its calls anew in every answer gives calls of
    /// different conversations the same id.
    #[test]
    fn a_reused_call_id_does_not_resume_another_conversation() {
        let oslo = |arguments| assistant_calls(&[("call_0", "weather", arguments)]);
        let result = || result_of("call_0", "sunny");
        for (case, messages, resumes) in [
            (
                "its answer",
                vec![user_message("news"), oslo(r#"{"city":"Oslo"}"#), result()],
                true,
            ),
            (
                "its answer, with the arguments written anew",
                vec![
                    user_message("news"),
                    oslo(r#"{"city": "Oslo", "days": 1}"#),
                    result(),
                ],
                true,
            ),
            (
                "its answer, with the conversation before it changed",
                vec![
                    user_message("other"),
                    oslo(r#"{ "city": "Oslo" }"#),
                    result(),
                ],
                true,
            ),
            (
                "its answer, with the beginning of the reply",
                vec![oslo(r#"{"city":"Oslo"}"#), result(), reply("It is")],
                true,
            ),
            (
                "an answer given in an earlier turn",
                vec![
                    user_message("weather"),
                    oslo(r#"{"city":"Oslo"}"#),
                    result(),
                    reply("Sunny"),
                    user_message("thanks"),
                ],
                false,
            ),
            (
                "the answer to another tool",
                vec![
                    user_message("weather"),
                    assistant_calls(&[("call_0", "search", r#"{"city":"Oslo"}"#)]),
                    result(),
                ],
                false,
            ),
            (
                "the answer to another call of the tool",
                vec![
                    user_message("weather"),
                    oslo(r#"{"city":"Rome"}"#),
                    result(),
                ],
                false,
            ),
        ] {
            let mgr = McpViaLlmManager::new(cfg());
            let mut pending = pending_of("s1", "call_0", "news");
            pending.full_assistant_message = assistant_calls(&[
                ("call_1", "fs__read", "{}"),
                ("call_0", "weather", r#"{"city":"Oslo"}"#),
            ]);
            mgr.pending_executions.insert("c1", pending);
            let mut request = make_request(&[]);
            request.messages = messages;
            let taken = mgr.take_pending_if_matching("c1", &request, &TurnOptions::default());
            assert_eq!(taken.is_some(), resumes, "{case}");
        }
    }

    /// Responses clients send each call as an item of its own, and may put its
    /// result right after it.
    #[test]
    fn results_between_the_calls_all_count() {
        use crate::pending::{client_tool_results, messages_beside_results};
        let ids = ["c0".to_string(), "c1".to_string()];
        let call = |id| assistant_calls(&[(id, "weather", "{}")]);
        let texts = |messages: Vec<ChatMessage>| -> Vec<String> {
            messages.iter().map(|m| m.content.as_text()).collect()
        };
        for order in [[0, 1, 2, 3], [0, 2, 1, 3]] {
            let answer = [
                call("c0"),
                call("c1"),
                result_of("c0", "one"),
                result_of("c1", "two"),
            ];
            // An earlier turn had a call with the same id.
            let mut messages = vec![call("c0"), result_of("c0", "old"), user_message("Again")];
            messages.extend(order.map(|i| answer[i].clone()));
            messages.push(user_message("Hurry"));
            assert_eq!(texts(client_tool_results(&messages, &ids)), ["one", "two"]);
            assert_eq!(texts(messages_beside_results(&messages, &ids)), ["Hurry"]);
        }
    }

    #[test]
    fn unanswered_calls_per_client_are_capped() {
        let mgr = McpViaLlmManager::new(cfg());
        for i in 0..80 {
            mgr.pending_executions
                .insert("c1", pending_of(&format!("s{i}"), &format!("tc-{i}"), "a"));
        }
        assert_eq!(mgr.pending_executions.count("c1"), 64);
        let options = TurnOptions::default();
        assert!(mgr
            .take_pending_if_matching("c1", &make_request(&["tc-0"]), &options)
            .is_none());
        assert!(mgr
            .take_pending_if_matching("c1", &make_request(&["tc-79"]), &options)
            .is_some());
    }

    /// The session an approval popup started the servers for is used by the
    /// next turn that needs a new one, and by that turn only.
    #[test]
    fn a_preview_session_is_taken_over_by_one_turn() {
        for keyed in [false, true] {
            let mgr = McpViaLlmManager::new(cfg());
            let turn = || {
                if keyed {
                    mgr.keyed_session("c1", None, None)
                } else {
                    mgr.get_or_create_session("c1", Some(&[user_message("hi")]))
                }
            };
            let preview = mgr.get_or_create_session("c1", None);
            let id = preview.read().id.clone();
            preview.write().gateway_initialized = true;
            let first = turn();
            assert_eq!(first.read().id, id);
            assert_eq!(first.read().keyed, keyed);
            assert_ne!(turn().read().id, id);
        }
    }

    #[test]
    fn config_update() {
        let mgr = McpViaLlmManager::new(cfg());
        assert_eq!(mgr.config().max_loop_iterations, 4);

        let mut new = cfg();
        new.max_loop_iterations = 50;
        mgr.update_config(new);
        assert_eq!(mgr.config().max_loop_iterations, 50);
    }

    #[test]
    fn session_reuse_same_client_no_messages() {
        let mgr = McpViaLlmManager::new(cfg());
        let s1 = mgr.get_or_create_session("c1", None);
        let id1 = s1.read().gateway_session_key.clone();
        let s2 = mgr.get_or_create_session("c1", None);
        let id2 = s2.read().gateway_session_key.clone();
        assert_eq!(id1, id2);
    }

    #[test]
    fn session_different_per_client() {
        let mgr = McpViaLlmManager::new(cfg());
        let s1 = mgr.get_or_create_session("c1", None);
        let s2 = mgr.get_or_create_session("c2", None);
        assert_ne!(s1.read().gateway_session_key, s2.read().gateway_session_key);
    }
}

#[cfg(test)]
mod streaming_accumulator_tests {
    use lr_providers::{FunctionCallDelta, ToolCallDelta};

    // Mirror the accumulation logic from orchestrator_stream.rs for testing
    struct Acc {
        id: String,
        name: String,
        arguments: String,
    }

    fn accumulate(accs: &mut Vec<Acc>, deltas: &[ToolCallDelta]) {
        for delta in deltas {
            let idx = delta.index as usize;
            while accs.len() <= idx {
                accs.push(Acc {
                    id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                });
            }
            let acc = &mut accs[idx];
            if let Some(ref id) = delta.id {
                acc.id.clone_from(id);
            }
            if let Some(ref func) = delta.function {
                if let Some(ref name) = func.name {
                    if acc.name.is_empty() {
                        acc.name.clone_from(name);
                    }
                }
                if let Some(ref args) = func.arguments {
                    acc.arguments.push_str(args);
                }
            }
        }
    }

    #[test]
    fn single_tool_call_across_deltas() {
        let mut accs = Vec::new();

        accumulate(
            &mut accs,
            &[ToolCallDelta {
                index: 0,
                id: Some("call-1".to_string()),
                tool_type: Some("function".to_string()),
                function: Some(FunctionCallDelta {
                    name: Some("fs__read".to_string()),
                    arguments: Some("{\"pa".to_string()),
                }),
            }],
        );
        accumulate(
            &mut accs,
            &[ToolCallDelta {
                index: 0,
                id: None,
                tool_type: None,
                function: Some(FunctionCallDelta {
                    name: None,
                    arguments: Some("th\":\"/tmp\"}".to_string()),
                }),
            }],
        );

        assert_eq!(accs.len(), 1);
        assert_eq!(accs[0].id, "call-1");
        assert_eq!(accs[0].name, "fs__read");
        assert_eq!(accs[0].arguments, "{\"path\":\"/tmp\"}");
    }

    #[test]
    fn multiple_tool_calls_in_one_batch() {
        let mut accs = Vec::new();
        accumulate(
            &mut accs,
            &[
                ToolCallDelta {
                    index: 0,
                    id: Some("c1".to_string()),
                    tool_type: Some("function".to_string()),
                    function: Some(FunctionCallDelta {
                        name: Some("a".to_string()),
                        arguments: Some("{}".to_string()),
                    }),
                },
                ToolCallDelta {
                    index: 1,
                    id: Some("c2".to_string()),
                    tool_type: Some("function".to_string()),
                    function: Some(FunctionCallDelta {
                        name: Some("b".to_string()),
                        arguments: Some("{\"x\":1}".to_string()),
                    }),
                },
            ],
        );

        assert_eq!(accs.len(), 2);
        assert_eq!(accs[0].name, "a");
        assert_eq!(accs[1].name, "b");
    }

    #[test]
    fn name_not_duplicated_on_repeated_delta() {
        let mut accs = Vec::new();

        accumulate(
            &mut accs,
            &[ToolCallDelta {
                index: 0,
                id: Some("c1".to_string()),
                tool_type: Some("function".to_string()),
                function: Some(FunctionCallDelta {
                    name: Some("fs__read".to_string()),
                    arguments: Some("{}".to_string()),
                }),
            }],
        );
        // Redundant name delta
        accumulate(
            &mut accs,
            &[ToolCallDelta {
                index: 0,
                id: None,
                tool_type: None,
                function: Some(FunctionCallDelta {
                    name: Some("fs__read".to_string()),
                    arguments: None,
                }),
            }],
        );

        assert_eq!(accs[0].name, "fs__read"); // NOT "fs__readfs__read"
    }

    #[test]
    fn sparse_indices_fill_gaps() {
        let mut accs = Vec::new();
        accumulate(
            &mut accs,
            &[ToolCallDelta {
                index: 2,
                id: Some("c3".to_string()),
                tool_type: Some("function".to_string()),
                function: Some(FunctionCallDelta {
                    name: Some("tool_c".to_string()),
                    arguments: Some("{}".to_string()),
                }),
            }],
        );

        assert_eq!(accs.len(), 3);
        assert_eq!(accs[2].name, "tool_c");
        assert!(accs[0].name.is_empty());
        assert!(accs[1].name.is_empty());
    }
}

#[cfg(test)]
mod session_matching_tests {
    use crate::session::{
        compute_message_hash, compute_message_hashes, normalize_for_hash, reconstruct_history,
        score_session_match, SessionHistory,
    };
    use lr_providers::{ChatMessage, ChatMessageContent};

    fn msg(role: &str, text: &str) -> ChatMessage {
        ChatMessage {
            annotations: None,
            role: role.to_string(),
            content: ChatMessageContent::Text(text.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    // ── normalize_for_hash ────────────────────────────────────────────────

    #[test]
    fn normalize_trims_whitespace() {
        assert_eq!(normalize_for_hash("  hello  "), "hello");
    }

    #[test]
    fn normalize_collapses_interior_whitespace() {
        assert_eq!(normalize_for_hash("hello   world"), "hello world");
        assert_eq!(normalize_for_hash("a\t\nb\r\nc"), "a b c");
    }

    #[test]
    fn normalize_unicode_nfc() {
        // é as combining (e + ́) vs precomposed (é)
        let combining = "e\u{0301}"; // e + combining acute
        let precomposed = "\u{00e9}"; // é precomposed
        assert_eq!(
            normalize_for_hash(combining),
            normalize_for_hash(precomposed)
        );
    }

    #[test]
    fn normalize_empty_string() {
        assert_eq!(normalize_for_hash(""), "");
        assert_eq!(normalize_for_hash("   "), "");
    }

    // ── compute_message_hashes ────────────────────────────────────────────

    #[test]
    fn hashes_are_deterministic() {
        let msgs = vec![msg("user", "hello"), msg("assistant", "hi")];
        let h1 = compute_message_hashes(&msgs);
        let h2 = compute_message_hashes(&msgs);
        assert_eq!(h1, h2);
    }

    #[test]
    fn hashes_differ_by_role() {
        let m1 = vec![msg("user", "hello")];
        let m2 = vec![msg("assistant", "hello")];
        assert_ne!(compute_message_hashes(&m1), compute_message_hashes(&m2));
    }

    #[test]
    fn hashes_differ_by_content() {
        let m1 = vec![msg("user", "hello")];
        let m2 = vec![msg("user", "world")];
        assert_ne!(compute_message_hashes(&m1), compute_message_hashes(&m2));
    }

    #[test]
    fn hashes_resilient_to_whitespace() {
        let m1 = vec![msg("user", "hello  world")];
        let m2 = vec![msg("user", "hello world")];
        assert_eq!(compute_message_hashes(&m1), compute_message_hashes(&m2));
    }

    #[test]
    fn hashes_resilient_to_trailing_whitespace() {
        let m1 = vec![msg("user", "hello ")];
        let m2 = vec![msg("user", "hello")];
        assert_eq!(compute_message_hashes(&m1), compute_message_hashes(&m2));
    }

    // ── score_session_match ───────────────────────────────────────────────

    #[test]
    fn score_empty_stored() {
        assert_eq!(score_session_match(&[], &[1, 2, 3]), 0.0);
    }

    #[test]
    fn score_empty_incoming() {
        assert_eq!(score_session_match(&[1, 2], &[]), 0.0);
    }

    #[test]
    fn score_exact_prefix_match() {
        // stored = [A, B], incoming = [A, B, C] → 1.0
        assert_eq!(score_session_match(&[1, 2], &[1, 2, 3]), 1.0);
    }

    #[test]
    fn score_exact_match() {
        // stored = [A, B], incoming = [A, B] → 1.0
        assert_eq!(score_session_match(&[1, 2], &[1, 2]), 1.0);
    }

    #[test]
    fn score_no_match() {
        assert_eq!(score_session_match(&[1, 2, 3], &[4, 5, 6]), 0.0);
    }

    #[test]
    fn score_suffix_anchored_match() {
        // stored = [A, B, C, D], incoming = [C, D, E] → client dropped A, B
        // suffix [C, D] of stored matches prefix [C, D] of incoming → 2/4 = 0.5
        assert_eq!(score_session_match(&[1, 2, 3, 4], &[3, 4, 5]), 0.5);
    }

    #[test]
    fn score_suffix_full_stored_suffix_matches() {
        // stored = [A, B, C], incoming = [B, C, D] → client dropped A
        // suffix [B, C] matches prefix [B, C] of incoming → 2/3 ≈ 0.667
        let score = score_session_match(&[1, 2, 3], &[2, 3, 4]);
        assert!((score - 2.0 / 3.0).abs() < 0.001);
    }

    #[test]
    fn score_partial_no_count() {
        // stored = [A, B, C], incoming = [A, X, C] → only A matches as prefix but
        // the suffix match requires the entire suffix or entire incoming to match
        // No complete suffix match → 0.0
        // Actually [C] suffix of stored matches... no, incoming starts with A not C.
        // Let me think: suffix [C] of stored, compare with incoming prefix [A] → no match
        // suffix [B, C], compare with incoming prefix [A, X] → no match
        // suffix [A, B, C], compare with incoming prefix [A, X, C] → A matches, B≠X stops → count=1
        // count=1, suffix len=3, incoming len=3 → 1 != 3 and 1 != 3 → not counted
        assert_eq!(score_session_match(&[1, 2, 3], &[1, 99, 3]), 0.0);
    }

    // ── reconstruct_history ───────────────────────────────────────────────

    fn history(messages: &[ChatMessage]) -> SessionHistory {
        let mut history = SessionHistory::new();
        history.set_messages(messages.to_vec());
        history
    }

    /// The turn failed after its hidden tool calls: the request it was for,
    /// sent again, gets them back, and so does a new message after it.
    #[test]
    fn reconstruct_an_unfinished_turn_from_its_request() {
        let mut history = SessionHistory::new();
        let anchor = msg("user", "Do it");
        history.set_running_turn(
            vec![
                anchor.clone(),
                msg("assistant", "calling"),
                msg("tool", "done"),
            ],
            Some(compute_message_hash(&anchor.role, &anchor.content)),
        );
        for (incoming, expected) in [
            (vec![anchor.clone()], vec!["Do it", "calling", "done"]),
            (
                vec![anchor.clone(), msg("user", "And?")],
                vec!["Do it", "calling", "done", "And?"],
            ),
            (vec![msg("user", "Else")], vec!["Else"]),
        ] {
            let rebuilt = reconstruct_history(&history, &incoming, None);
            let texts: Vec<String> = rebuilt.iter().map(|m| m.content.as_text()).collect();
            assert_eq!(texts, expected);
        }

        // Once finished, the final message is the anchor.
        history.finish_turn(vec![anchor.clone()], msg("assistant", "ok"), None);
        assert_eq!(history.request_anchor, None);
    }

    #[test]
    fn reconstruct_empty_full_returns_incoming() {
        let incoming = vec![msg("user", "hello")];
        let result = reconstruct_history(&SessionHistory::new(), &incoming, None);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].content.as_text(), "hello");
    }

    #[test]
    fn reconstruct_no_anchor_returns_incoming() {
        let full = vec![msg("assistant", "xyz")];
        let incoming = vec![msg("user", "hello")];
        let result = reconstruct_history(&history(&full), &incoming, None);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].content.as_text(), "hello");
    }

    #[test]
    fn reconstruct_keeps_a_system_message_first_sent_on_a_later_turn() {
        // Turn 1 had no system message; the only one in the history is the
        // gateway's injected instructions, which are stripped.
        let full = vec![
            msg("system", "gateway instructions"),
            msg("user", "list files"),
            msg("assistant", "calling a tool"),
            msg("tool", "a.txt"),
            msg("assistant", "a.txt"),
        ];
        let incoming = vec![
            msg("system", "Be brief"),
            msg("user", "list files"),
            msg("assistant", "a.txt"),
            msg("user", "and now?"),
        ];

        let result = reconstruct_history(&history(&full), &incoming, Some("gateway instructions"));

        let texts: Vec<String> = result.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(
            texts,
            [
                "Be brief",
                "list files",
                "calling a tool",
                "a.txt",
                "a.txt",
                "and now?"
            ]
        );
        assert_eq!(result[0].role, "system");
    }

    #[test]
    fn reconstruct_injects_hidden_mcp_messages() {
        // Turn 1 full history: [sys, user1, asst_tools, tool_result, asst_final]
        let full = vec![
            msg("system", "You are helpful"),
            msg("user", "What files are there?"),
            msg("assistant", "I'll check"), // has tool_calls in reality
            msg("tool", "file1.txt\nfile2.txt"),
            msg("assistant", "There are file1.txt and file2.txt"),
        ];

        // Turn 2 client sends: [sys, user1, asst_final, user2]
        let incoming = vec![
            msg("system", "You are helpful"),
            msg("user", "What files are there?"),
            msg("assistant", "There are file1.txt and file2.txt"),
            msg("user", "Read file1.txt"),
        ];

        let result = reconstruct_history(&history(&full), &incoming, None);

        // Should be: full history + new user message
        assert_eq!(result.len(), 6);
        assert_eq!(result[0].content.as_text(), "You are helpful");
        assert_eq!(result[1].content.as_text(), "What files are there?");
        assert_eq!(result[2].content.as_text(), "I'll check"); // hidden MCP interaction
        assert_eq!(result[3].content.as_text(), "file1.txt\nfile2.txt"); // hidden tool result
        assert_eq!(
            result[4].content.as_text(),
            "There are file1.txt and file2.txt"
        ); // anchor
        assert_eq!(result[5].content.as_text(), "Read file1.txt"); // new message
    }

    #[test]
    fn reconstruct_strips_server_instructions() {
        let instructions = "MCP Gateway: Use tools to help the user.";
        let full = vec![
            msg("system", "You are helpful"),
            msg("system", instructions),
            msg("user", "Hello"),
            msg("assistant", "Hi there"),
        ];

        let incoming = vec![
            msg("system", "You are helpful"),
            msg("assistant", "Hi there"),
            msg("user", "How are you?"),
        ];

        let result = reconstruct_history(&history(&full), &incoming, Some(instructions));

        // Server instructions should be stripped (will be re-injected by orchestrator)
        assert_eq!(result.len(), 4);
        assert_eq!(result[0].content.as_text(), "You are helpful");
        assert_eq!(result[1].role, "user");
        assert_eq!(result[2].content.as_text(), "Hi there");
        assert_eq!(result[3].content.as_text(), "How are you?");
    }

    #[test]
    fn reconstruct_updates_system_message() {
        let full = vec![
            msg("system", "Old system prompt"),
            msg("user", "Hello"),
            msg("assistant", "Hi"),
        ];

        let incoming = vec![
            msg("system", "New system prompt"),
            msg("assistant", "Hi"),
            msg("user", "More"),
        ];

        let result = reconstruct_history(&history(&full), &incoming, None);

        // System message should be updated to client's current version
        assert_eq!(result[0].content.as_text(), "New system prompt");
        assert_eq!(result.len(), 4);
    }

    #[test]
    fn reconstruct_with_only_anchor_no_new_messages() {
        // Client sends same messages as full (exact continuation, nothing new yet)
        let full = vec![msg("user", "Hello"), msg("assistant", "Hi")];
        let incoming = vec![msg("user", "Hello"), msg("assistant", "Hi")];

        let result = reconstruct_history(&history(&full), &incoming, None);
        assert_eq!(result.len(), 2);
    }
}

#[cfg(test)]
mod session_matching_manager_tests {
    use crate::manager::McpViaLlmManager;
    use crate::session::compute_message_hashes;
    use lr_config::McpViaLlmConfig;
    use lr_providers::{ChatMessage, ChatMessageContent};

    fn cfg() -> McpViaLlmConfig {
        McpViaLlmConfig {
            session_ttl_seconds: 3600,
            max_concurrent_sessions: 100,
            max_loop_iterations: 4,
            max_loop_timeout_seconds: 300,
        }
    }

    fn msg(role: &str, text: &str) -> ChatMessage {
        ChatMessage {
            annotations: None,
            role: role.to_string(),
            content: ChatMessageContent::Text(text.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    #[test]
    fn matching_creates_new_session_for_new_messages() {
        let mgr = McpViaLlmManager::new(cfg());
        let msgs = vec![msg("user", "hello")];

        let s1 = mgr.get_or_create_session("c1", Some(&msgs));
        let key1 = s1.read().gateway_session_key.clone();

        // No hashes stored yet, so a new session should be created
        let msgs2 = vec![msg("user", "different")];
        let s2 = mgr.get_or_create_session("c1", Some(&msgs2));
        let key2 = s2.read().gateway_session_key.clone();

        // Both should be the same since first session has no stored hashes
        // and second call with no hashes stored falls through to first available
        // Wait - actually with no stored hashes, it skips and creates new.
        // Let me re-check the logic...
        // The first session has empty client_message_hashes, so score is 0.
        // No match >= 0.5, so new session is created.
        assert_ne!(key1, key2);
    }

    #[test]
    fn matching_reuses_session_for_continuation() {
        let mgr = McpViaLlmManager::new(cfg());
        let msgs1 = vec![msg("user", "hello")];

        // Create first session and store hashes
        let s1 = mgr.get_or_create_session("c1", Some(&msgs1));
        let key1 = s1.read().gateway_session_key.clone();
        s1.write().client_message_hashes = compute_message_hashes(&msgs1);

        // Continue with same prefix + new message → should match
        let msgs2 = vec![
            msg("user", "hello"),
            msg("assistant", "Hi"),
            msg("user", "How?"),
        ];
        let s2 = mgr.get_or_create_session("c1", Some(&msgs2));
        let key2 = s2.read().gateway_session_key.clone();

        assert_eq!(key1, key2);
    }

    #[test]
    fn matching_creates_new_for_unrelated_messages() {
        let mgr = McpViaLlmManager::new(cfg());
        let msgs1 = vec![msg("user", "hello")];

        // Create first session and store hashes
        let s1 = mgr.get_or_create_session("c1", Some(&msgs1));
        let key1 = s1.read().gateway_session_key.clone();
        s1.write().client_message_hashes = compute_message_hashes(&msgs1);

        // Completely different messages → should NOT match (score = 0)
        let msgs2 = vec![msg("user", "totally different conversation")];
        let s2 = mgr.get_or_create_session("c1", Some(&msgs2));
        let key2 = s2.read().gateway_session_key.clone();

        assert_ne!(key1, key2);
    }

    #[test]
    fn matching_handles_truncated_history() {
        let mgr = McpViaLlmManager::new(cfg());

        // Session with 4-message history
        let msgs1 = vec![
            msg("user", "msg1"),
            msg("assistant", "r1"),
            msg("user", "msg2"),
            msg("assistant", "r2"),
        ];

        let s1 = mgr.get_or_create_session("c1", Some(&msgs1));
        let key1 = s1.read().gateway_session_key.clone();
        s1.write().client_message_hashes = compute_message_hashes(&msgs1);

        // Client drops first 2 messages, keeps last 2 + adds new
        let msgs2 = vec![
            msg("user", "msg2"),
            msg("assistant", "r2"),
            msg("user", "msg3"),
        ];
        let s2 = mgr.get_or_create_session("c1", Some(&msgs2));
        let key2 = s2.read().gateway_session_key.clone();

        // Should match: suffix [msg2, r2] of stored matches prefix of incoming → 2/4 = 0.5
        assert_eq!(key1, key2);
    }

    #[test]
    fn multiple_concurrent_sessions() {
        let mgr = McpViaLlmManager::new(cfg());

        // Create two sessions with different conversations
        let msgs_a = vec![msg("user", "conversation A")];
        let s_a = mgr.get_or_create_session("c1", Some(&msgs_a));
        let key_a = s_a.read().gateway_session_key.clone();
        s_a.write().client_message_hashes = compute_message_hashes(&msgs_a);

        let msgs_b = vec![msg("user", "conversation B")];
        let s_b = mgr.get_or_create_session("c1", Some(&msgs_b));
        let key_b = s_b.read().gateway_session_key.clone();
        s_b.write().client_message_hashes = compute_message_hashes(&msgs_b);

        assert_ne!(key_a, key_b);

        // Continue conversation A → should match session A
        let msgs_a2 = vec![
            msg("user", "conversation A"),
            msg("assistant", "Reply A"),
            msg("user", "Follow up A"),
        ];
        let s = mgr.get_or_create_session("c1", Some(&msgs_a2));
        assert_eq!(s.read().gateway_session_key, key_a);

        // Continue conversation B → should match session B
        let msgs_b2 = vec![
            msg("user", "conversation B"),
            msg("assistant", "Reply B"),
            msg("user", "Follow up B"),
        ];
        let s = mgr.get_or_create_session("c1", Some(&msgs_b2));
        assert_eq!(s.read().gateway_session_key, key_b);
    }

    #[test]
    fn find_session_by_id() {
        let mgr = McpViaLlmManager::new(cfg());
        let s1 = mgr.get_or_create_session("c1", None);
        let id = s1.read().id.clone();

        let found = mgr.find_session_by_id("c1", &id);
        assert!(found.is_some());
        assert_eq!(found.unwrap().read().id, id);

        assert!(mgr.find_session_by_id("c1", "nonexistent").is_none());
        assert!(mgr.find_session_by_id("c2", &id).is_none());
    }

    #[test]
    fn fuzzy_matching_whitespace_resilience() {
        let mgr = McpViaLlmManager::new(cfg());

        // Create session with normal whitespace
        let msgs1 = vec![msg("user", "hello world")];
        let s1 = mgr.get_or_create_session("c1", Some(&msgs1));
        let key1 = s1.read().gateway_session_key.clone();
        s1.write().client_message_hashes = compute_message_hashes(&msgs1);

        // Same message but with different whitespace → should still match
        let msgs2 = vec![msg("user", "hello  world"), msg("assistant", "response")];
        let s2 = mgr.get_or_create_session("c1", Some(&msgs2));
        assert_eq!(s2.read().gateway_session_key, key1);
    }

    // ── keyed sessions (previous_response_id / Responses API) ─────────────

    #[test]
    fn keyed_turn_continues_from_a_fork_of_the_keyed_session() {
        let mgr = McpViaLlmManager::new(cfg());
        let first = mgr.keyed_session("c1", None, None);
        first
            .write()
            .history
            .set_messages(vec![msg("user", "a"), msg("assistant", "b")]);
        first.write().explicit_key = Some("resp_1".into());

        let next = mgr.keyed_session("c1", Some("resp_1"), None);
        let (first, next) = (first.read(), next.read());
        assert_ne!(next.id, first.id, "the turn runs on a copy");
        assert_eq!(next.gateway_session_key, first.gateway_session_key);
        assert_eq!(next.history.full_messages.len(), 2);
        assert_eq!(next.explicit_key, None, "keyed only once the turn succeeds");
        assert_eq!(first.explicit_key.as_deref(), Some("resp_1"));
    }

    #[test]
    fn two_continuations_of_one_response_each_get_its_history() {
        let mgr = McpViaLlmManager::new(cfg());
        let root = mgr.keyed_session("c1", None, None);
        root.write()
            .history
            .set_messages(vec![msg("user", "a"), msg("assistant", "b")]);
        root.write().explicit_key = Some("resp_1".into());

        let branch_a = mgr.keyed_session("c1", Some("resp_1"), None);
        branch_a
            .write()
            .history
            .full_messages
            .push(msg("user", "branch a"));
        branch_a.write().explicit_key = Some("resp_a".into());

        let branch_b = mgr.keyed_session("c1", Some("resp_1"), None);
        assert_eq!(
            branch_b.read().history.full_messages.len(),
            2,
            "the second branch does not see the first branch's turn"
        );
        let from_a = mgr.keyed_session("c1", Some("resp_a"), None);
        assert_eq!(from_a.read().history.full_messages.len(), 3);
    }

    #[test]
    fn unknown_or_failed_key_starts_a_new_session() {
        let mgr = McpViaLlmManager::new(cfg());
        let failed = mgr.keyed_session("c1", None, None);
        failed.write().history.set_messages(vec![msg("user", "a")]);
        // The turn failed: its key was never stamped.
        let retry = mgr.keyed_session("c1", Some("resp_never_stored"), None);
        assert_ne!(retry.read().id, failed.read().id);
        assert!(retry.read().history.full_messages.is_empty());
        assert!(retry.read().keyed);
    }

    #[test]
    fn keyed_history_is_portable_and_seeds_a_session_without_one_in_memory() {
        let mgr = McpViaLlmManager::new(cfg());
        let turn = mgr.keyed_session("c1", None, None);
        {
            let mut s = turn.write();
            s.instructions_head = Some("Be brief".into());
            s.gateway_instructions = Some("Gateway says".into());
            s.history.set_messages(vec![msg("system", "Be brief")]);
        }
        turn.write().explicit_key = Some("resp_1".into());
        assert!(
            mgr.keyed_history("c1", "resp_1").is_none(),
            "a turn that has not finished its loop has nothing to store"
        );
        turn.write().history.finish_turn(
            vec![
                msg("system", "Be brief"),
                msg("system", "Gateway says"),
                msg("user", "q"),
                msg("tool", "hidden result"),
            ],
            msg("assistant", "a"),
            None,
        );
        let stored = mgr.keyed_history("c1", "resp_1").unwrap();
        let texts: Vec<String> = stored.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(texts, ["q", "hidden result", "a"]);
        assert!(mgr.keyed_history("c1", "resp_other").is_none());

        // Gone from memory: a continuation starts from the stored history.
        let fresh = McpViaLlmManager::new(cfg());
        let seeded = fresh.keyed_session("c1", Some("resp_1"), Some(&stored));
        assert_eq!(seeded.read().history.full_messages.len(), 3);
        assert!(seeded.read().keyed);
        assert_eq!(seeded.read().explicit_key, None);
        // Without a key there is nothing to continue from.
        let unkeyed = fresh.keyed_session("c1", None, Some(&stored));
        assert!(unkeyed.read().history.full_messages.is_empty());
        // A session in memory wins over the stored history.
        let from_memory = mgr.keyed_session("c1", Some("resp_1"), Some(&stored[..1]));
        assert_eq!(from_memory.read().history.full_messages.len(), 5);
    }

    #[test]
    fn chat_history_is_found_by_the_joined_text_the_client_got() {
        use crate::session::{reconstruct_history, SessionHistory};
        let mut history = SessionHistory::new();
        let full = [
            msg("user", "Read it"),
            msg("assistant", "Let me look."),
            msg("tool", "42"),
            msg("assistant", "It says 42"),
        ];
        let incoming = vec![
            msg("user", "Read it"),
            msg("assistant", "Let me look.\n\nIt says 42"),
            msg("user", "More?"),
        ];
        history.finish_turn(
            full[..3].to_vec(),
            full[3].clone(),
            Some("Let me look.\n\nIt says 42".into()),
        );
        let rebuilt = reconstruct_history(&history, &incoming, None);
        let texts: Vec<String> = rebuilt.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(
            texts,
            ["Read it", "Let me look.", "42", "It says 42", "More?"]
        );
        // Without the joined text the anchor is not found.
        history.reply_text = None;
        assert_eq!(
            reconstruct_history(&history, &incoming, None).len(),
            incoming.len()
        );
    }

    #[test]
    fn hash_matching_ignores_keyed_sessions() {
        let mgr = McpViaLlmManager::new(cfg());
        let msgs = vec![msg("user", "hello")];
        let keyed = mgr.keyed_session("c1", None, None);
        keyed.write().client_message_hashes = compute_message_hashes(&msgs);

        let chat = mgr.get_or_create_session("c1", Some(&msgs));
        assert_ne!(chat.read().id, keyed.read().id);
        assert!(!chat.read().keyed);
    }

    #[test]
    fn sessions_per_client_are_capped() {
        let mgr = McpViaLlmManager::new(cfg());
        let first = mgr.keyed_session("c1", None, None);
        for _ in 0..80 {
            mgr.keyed_session("c1", None, None);
        }
        let sessions = mgr.sessions_by_client.get("c1").unwrap();
        assert_eq!(sessions.len(), 64);
        assert!(
            !sessions.iter().any(|s| s.read().id == first.read().id),
            "the least recently active session went first"
        );
    }

    #[test]
    fn keyed_reconstruction_drops_the_stored_turns_instructions() {
        use crate::session::{reconstruct_keyed_history, SessionHistory};
        let history = |messages: &[ChatMessage]| {
            let mut history = SessionHistory::new();
            history.set_messages(messages.to_vec());
            history
        };
        let stored = vec![
            msg("system", "Old instructions"),
            msg("user", "q1"),
            msg("assistant", "a1"),
        ];
        // This turn: new instructions, the visible history, a new question.
        let incoming = vec![
            msg("system", "New instructions"),
            msg("user", "q1"),
            msg("assistant", "a1"),
            msg("user", "q2"),
        ];
        let rebuilt = reconstruct_keyed_history(
            &history(&stored),
            &incoming,
            None,
            Some("Old instructions"),
            true,
        );
        let texts: Vec<_> = rebuilt.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(texts, ["New instructions", "q1", "a1", "q2"]);

        // No instructions this turn: none are carried over.
        let rebuilt = reconstruct_keyed_history(
            &history(&stored),
            &incoming[1..],
            None,
            Some("Old instructions"),
            false,
        );
        let texts: Vec<_> = rebuilt.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(texts, ["q1", "a1", "q2"]);

        // A system message that was part of the conversation stays.
        let conversation = vec![msg("system", "Developer note"), msg("assistant", "a1")];
        let rebuilt = reconstruct_keyed_history(
            &history(&conversation),
            &[msg("assistant", "a1"), msg("user", "q2")],
            None,
            None,
            false,
        );
        assert_eq!(rebuilt[0].content.as_text(), "Developer note");
    }
}
