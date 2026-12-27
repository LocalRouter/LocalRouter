//! Memory virtual MCP server implementation.
//!
//! Exposes `MemorySearch` and `MemoryRead` tools (IndexSearch/IndexRead format)
//! for searching and reading past conversation memories via native FTS5
//! (with optional vector search). Enabled per-client.

use std::any::Any;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Datelike, Utc};
use serde_json::Value;

use super::gateway_tools::FirewallDecisionResult;
use super::virtual_server::*;
use crate::protocol::McpTool;

const DEFAULT_SEARCH_TOOL: &str = "MemorySearch";
const DEFAULT_READ_TOOL: &str = "MemoryRead";

/// Virtual MCP server for persistent conversation memory.
pub struct MemoryVirtualServer {
    memory_service: Arc<lr_memory::MemoryService>,
}

impl MemoryVirtualServer {
    pub fn new(memory_service: Arc<lr_memory::MemoryService>) -> Self {
        Self { memory_service }
    }
}

/// Per-session state for memory.
#[derive(Clone)]
pub struct MemorySessionState {
    pub enabled: bool,
    pub search_tool_name: String,
    pub read_tool_name: String,
    /// Memory folder slug (for resolving client dir)
    pub memory_folder: String,
}

impl VirtualSessionState for MemorySessionState {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn clone_box(&self) -> Box<dyn VirtualSessionState> {
        Box::new(self.clone())
    }
}

#[async_trait]
impl VirtualMcpServer for MemoryVirtualServer {
    fn id(&self) -> &str {
        "_memory"
    }

    fn display_name(&self) -> &str {
        "Memory"
    }

    fn owns_tool(&self, tool_name: &str) -> bool {
        let config = self.memory_service.config();
        // We own both the search and read tool names
        tool_name == config.recall_tool_name
            || tool_name == format!("{}Read", config.recall_tool_name.trim_end_matches("Search"))
            // Also match the defaults
            || tool_name == DEFAULT_SEARCH_TOOL
            || tool_name == DEFAULT_READ_TOOL
    }

    fn is_enabled(&self, client: &lr_config::Client) -> bool {
        client.memory_enabled.unwrap_or(false)
    }

    fn list_tools(&self, state: &dyn VirtualSessionState) -> Vec<McpTool> {
        let state = state
            .as_any()
            .downcast_ref::<MemorySessionState>()
            .expect("wrong state type for MemoryVirtualServer");

        if !state.enabled {
            return Vec::new();
        }

        let search_limit = self.default_search_limit();
        vec![
            // MemorySearch — like IndexSearch
            McpTool {
                name: state.search_tool_name.clone(),
                description: Some(format!(
                    "Search past conversation memories. Returns results with source labels \
                     and line numbers. Use {}(label, offset) to read full context around hits. \
                     Pass ALL search questions as queries array in ONE call.",
                    state.read_tool_name
                )),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Single search query"
                        },
                        "queries": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Multiple search queries to batch"
                        },
                        "source": {
                            "type": "string",
                            "description": "Filter to a specific source (e.g., \"session/abc123\")"
                        },
                        "after": {
                            "type": "string",
                            "description": "Only include memories after this time. \
                                Accepts ISO 8601 date (\"2026-03-20\"), \
                                datetime (\"2026-03-20T14:00:00Z\"), \
                                or relative offset from now \
                                (\"2d\" = 2 days ago, \"6h\" = 6 hours ago, \
                                \"1w\" = 1 week ago, \"30m\" = 30 minutes ago)."
                        },
                        "before": {
                            "type": "string",
                            "description": "Only include memories before this time. \
                                Same formats as 'after'. \
                                Example: to search yesterday, \
                                use after=\"2026-03-20\" before=\"2026-03-21\"."
                        },
                        "limit": {
                            "type": "number",
                            "description": format!(
                                "Max results per query (default: {}, max: {})",
                                search_limit,
                                lr_context::SEARCH_MAX_LIMIT
                            )
                        }
                    }
                }),
            },
            // MemoryRead — like IndexRead
            McpTool {
                name: state.read_tool_name.clone(),
                description: Some(format!(
                    "Read the full content of a memory source. Use after {} to get complete \
                     context around a search hit. Supports offset and limit for pagination.",
                    state.search_tool_name
                )),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "label": {
                            "type": "string",
                            "description": "Source label from search results (e.g., \"session/abc123\")"
                        },
                        "offset": {
                            "type": "string",
                            "description": "Line offset to start reading from (e.g., \"5\" or \"5-2\")"
                        },
                        "limit": {
                            "type": "number",
                            "description": format!(
                                "Number of lines to return (default: {}). Output stops at ~64KB and reports the offset to continue from.",
                                lr_context::READ_DEFAULT_LIMIT
                            )
                        }
                    },
                    "required": ["label"]
                }),
            },
        ]
    }

    fn check_permissions(
        &self,
        _state: &dyn VirtualSessionState,
        _tool_name: &str,
        _arguments: Option<&Value>,
        _session_approved: bool,
        _session_denied: bool,
    ) -> VirtualFirewallResult {
        // Memory tools are always allowed when enabled — no firewall popup.
        // `handle_tool_call` refuses them while memory is off.
        VirtualFirewallResult::Handled(FirewallDecisionResult::Proceed)
    }

    async fn handle_tool_call(
        &self,
        state: Box<dyn VirtualSessionState>,
        tool_name: &str,
        arguments: Value,
        _client_id: &str,
        _client_name: &str,
    ) -> VirtualToolCallResult {
        // The tools are listed only while memory is on, but a client can call
        // them by name at any time
        let memory_folder = match state.as_any().downcast_ref::<MemorySessionState>() {
            Some(state) if state.enabled => state.memory_folder.as_str(),
            _ => {
                return VirtualToolCallResult::ToolError(
                    "Memory is not enabled for this client".to_string(),
                );
            }
        };

        // Ensure client directory exists
        if let Err(e) = self.memory_service.ensure_client_dir(memory_folder) {
            return VirtualToolCallResult::ToolError(format!(
                "Failed to initialize memory directory: {}",
                e
            ));
        }

        let config = self.memory_service.config();
        let read_tool_name = derive_read_tool_name(&config.recall_tool_name);

        if tool_name == read_tool_name || tool_name == DEFAULT_READ_TOOL {
            self.handle_memory_read(arguments, memory_folder)
        } else {
            self.handle_memory_search(arguments, memory_folder, &read_tool_name)
        }
    }

    fn build_instructions(&self, state: &dyn VirtualSessionState) -> Option<VirtualInstructions> {
        let state = state
            .as_any()
            .downcast_ref::<MemorySessionState>()
            .expect("wrong state type for MemoryVirtualServer");

        if !state.enabled {
            return None;
        }

        Some(VirtualInstructions {
            section_title: "memory".to_string(),
            content: format!(
                "You have access to persistent memory from past conversations.\n\
                 Use {}(queries: [...]) to search memories. Results include source labels and line numbers.\n\
                 Use {}(label, offset, limit) to read full context around search hits.\n\
                 Use after/before to filter by time: ISO dates (\"2026-03-20\"), \
                 datetimes (\"2026-03-20T14:00:00Z\"), or relative offsets (\"2d\", \"6h\", \"1w\").\n\
                 If you have access to a subagent or forked context, prefer using {} \
                 within a subagent to avoid polluting the main conversation with search results.",
                state.search_tool_name, state.read_tool_name, state.search_tool_name
            ),
            tool_names: vec![
                state.search_tool_name.clone(),
                state.read_tool_name.clone(),
            ],
            priority: 40,
        })
    }

    fn create_session_state(&self, client: &lr_config::Client) -> Box<dyn VirtualSessionState> {
        let config = self.memory_service.config();
        let search_name = config.recall_tool_name.clone();
        let read_name = derive_read_tool_name(&search_name);
        Box::new(MemorySessionState {
            enabled: client.memory_enabled.unwrap_or(false),
            search_tool_name: search_name,
            read_tool_name: read_name,
            memory_folder: client.memory_folder_name().to_string(),
        })
    }

    fn update_session_state(
        &self,
        state: &mut dyn VirtualSessionState,
        client: &lr_config::Client,
    ) {
        if let Some(state) = state.as_any_mut().downcast_mut::<MemorySessionState>() {
            state.enabled = client.memory_enabled.unwrap_or(false);
            state.memory_folder = client.memory_folder_name().to_string();
            let config = self.memory_service.config();
            state.search_tool_name = config.recall_tool_name.clone();
            state.read_tool_name = derive_read_tool_name(&state.search_tool_name);
        }
    }

    fn all_tool_names(&self) -> Vec<String> {
        let config = self.memory_service.config();
        let search_name = config.recall_tool_name.clone();
        let read_name = derive_read_tool_name(&search_name);
        vec![search_name, read_name]
    }
}

impl MemoryVirtualServer {
    /// Handle MemorySearch tool call.
    /// Results per query when the caller gives no limit: the configured
    /// "Search results limit", within the shared maximum.
    fn default_search_limit(&self) -> usize {
        self.memory_service
            .config()
            .search_top_k
            .clamp(1, lr_context::SEARCH_MAX_LIMIT)
    }

    fn handle_memory_search(
        &self,
        arguments: Value,
        client_id: &str,
        read_tool_name: &str,
    ) -> VirtualToolCallResult {
        let query = arguments
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let queries: Option<Vec<String>> =
            arguments
                .get("queries")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                });
        let source = arguments
            .get("source")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let limit = arguments
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).clamp(1, lr_context::SEARCH_MAX_LIMIT))
            .unwrap_or_else(|| self.default_search_limit());

        // Resolve optional date range filters
        let after = match arguments.get("after").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => match resolve_time(s) {
                Ok(resolved) => Some(resolved),
                Err(e) => return VirtualToolCallResult::ToolError(e),
            },
            _ => None,
        };
        let before = match arguments.get("before").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => match resolve_time(s) {
                Ok(resolved) => Some(resolved),
                Err(e) => return VirtualToolCallResult::ToolError(e),
            },
            _ => None,
        };

        // Need at least one query
        if query.as_ref().is_none_or(|q| q.is_empty())
            && queries.as_ref().is_none_or(|qs| qs.is_empty())
        {
            return VirtualToolCallResult::ToolError(
                "At least one 'query' or 'queries' parameter is required".to_string(),
            );
        }

        let results = match self.memory_service.search_combined(
            client_id,
            query.as_deref(),
            queries.as_deref(),
            limit,
            source.as_deref(),
            after.as_deref(),
            before.as_deref(),
        ) {
            Ok(r) => r,
            Err(e) => {
                return VirtualToolCallResult::ToolError(format!("Memory search failed: {}", e));
            }
        };

        // Check if we got any hits
        let has_hits = results.iter().any(|r| !r.hits.is_empty());

        if has_hits {
            // Format using lr_context's Display (includes line numbers, source labels)
            let formatted = lr_context::format_search_results(
                &results,
                lr_context::SEARCH_OUTPUT_CAP,
                read_tool_name,
            );
            VirtualToolCallResult::Success(serde_json::json!({
                "content": [{ "type": "text", "text": formatted }]
            }))
        } else {
            // Fallback: return a summary of available memory sources
            self.build_summary_fallback(client_id, &results, after.as_deref(), before.as_deref())
        }
    }

    /// Handle MemoryRead tool call.
    fn handle_memory_read(&self, arguments: Value, client_id: &str) -> VirtualToolCallResult {
        let label = match arguments.get("label").and_then(|v| v.as_str()) {
            Some(l) if !l.is_empty() => l,
            _ => {
                return VirtualToolCallResult::ToolError(
                    "Missing or empty 'label' parameter".to_string(),
                );
            }
        };

        let offset = arguments
            .get("offset")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let limit = arguments
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);

        match self
            .memory_service
            .read(client_id, label, offset.as_deref(), limit)
        {
            Ok(result) => {
                let formatted = result.to_string();
                VirtualToolCallResult::Success(serde_json::json!({
                    "content": [{ "type": "text", "text": formatted }]
                }))
            }
            Err(e) => VirtualToolCallResult::ToolError(format!("Read failed: {}", e)),
        }
    }

    /// Build a summary of available memory sources when search finds nothing.
    fn build_summary_fallback(
        &self,
        client_id: &str,
        results: &[lr_context::SearchResult],
        after: Option<&str>,
        before: Option<&str>,
    ) -> VirtualToolCallResult {
        // Show "no results" for the queries
        let mut output = String::new();
        for result in results {
            output.push_str(&format!("### No results for {:?}\n\n", result.query));
        }

        // List available sources as a summary
        match self.memory_service.list_sources(client_id, after, before) {
            Ok(sources) if !sources.is_empty() => {
                output.push_str("## Available memory sources\n\n");
                let mut total_lines = 0usize;
                let mut total_chunks = 0usize;
                for src in &sources {
                    output.push_str(&format!(
                        "- **{}** — {} lines, {} chunks\n",
                        src.label, src.total_lines, src.chunk_count,
                    ));
                    total_lines += src.total_lines;
                    total_chunks += src.chunk_count;
                }
                output.push_str(&format!(
                    "\n{} sources, {} total lines, {} total chunks.\n\
                     Try different search terms, or use read(label) to browse a source directly.",
                    sources.len(),
                    total_lines,
                    total_chunks,
                ));
            }
            Ok(_) => {
                output.push_str(
                    "No memories have been recorded yet for this client.\n\
                     Memories are captured automatically during conversations when memory is enabled.",
                );
            }
            Err(e) => {
                tracing::warn!("Failed to list memory sources for fallback: {}", e);
                output.push_str("No relevant memories found.");
            }
        }

        VirtualToolCallResult::Success(serde_json::json!({
            "content": [{ "type": "text", "text": output }]
        }))
    }
}

/// Derive the read tool name from the search tool name.
/// "MemorySearch" → "MemoryRead", "MemoryRecall" → "MemoryRead", etc.
fn derive_read_tool_name(search_name: &str) -> String {
    if let Some(prefix) = search_name.strip_suffix("Search") {
        format!("{}Read", prefix)
    } else if let Some(prefix) = search_name.strip_suffix("Recall") {
        format!("{}Read", prefix)
    } else {
        format!("{}Read", search_name)
    }
}

/// Resolve a user-supplied time string to a UTC datetime string for SQL comparison.
///
/// Accepts:
/// - Relative offset: `"30m"`, `"6h"`, `"2d"`, `"1w"` → UTC datetime N units ago
/// - ISO 8601 datetime: `"2026-03-20T14:00:00Z"` → `"2026-03-20 14:00:00"`
/// - ISO 8601 date: `"2026-03-20"` → `"2026-03-20"` (returned as-is)
fn resolve_time(input: &str) -> Result<String, String> {
    let trimmed = input.trim();

    // Try relative offset: "30m", "6h", "2d", "1w"
    if let Some(resolved) = parse_relative_offset(trimmed) {
        return Ok(resolved);
    }

    // Try ISO 8601 datetime: "2026-03-20T14:00:00Z" or "2026-03-20T14:00:00"
    if trimmed.len() > 10 {
        let normalized = trimmed.trim_end_matches('Z').replace('T', " ");
        if chrono::NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S").is_ok() {
            return Ok(normalized);
        }
    }

    // Try ISO 8601 date: "2026-03-20"
    if chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok() {
        return Ok(trimmed.to_string());
    }

    Err(format!(
        "Invalid time format \"{}\". Use ISO 8601 (\"2026-03-20\") or relative offset (\"2d\", \"6h\", \"30m\", \"1w\").",
        trimmed
    ))
}

/// Parse a relative offset like "2d", "6h", "30m", "1w" into an absolute UTC datetime string.
/// `None` when it is not one, or when it lies outside the range of dates.
fn parse_relative_offset(s: &str) -> Option<String> {
    let (unit_at, unit) = s.char_indices().next_back()?;
    let num: i64 = s[..unit_at].parse().ok().filter(|num| *num >= 0)?;

    let duration = match unit {
        'm' => chrono::TimeDelta::try_minutes(num)?,
        'h' => chrono::TimeDelta::try_hours(num)?,
        'd' => chrono::TimeDelta::try_days(num)?,
        'w' => chrono::TimeDelta::try_weeks(num)?,
        _ => return None,
    };

    let resolved = Utc::now().checked_sub_signed(duration)?;
    // Times are compared as text, which needs a year of four digits
    if resolved.year() < 0 {
        return None;
    }
    Some(resolved.format("%Y-%m-%d %H:%M:%S").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_iso_date() {
        assert_eq!(resolve_time("2026-03-20").unwrap(), "2026-03-20");
    }

    #[test]
    fn resolve_iso_datetime() {
        assert_eq!(
            resolve_time("2026-03-20T14:30:00Z").unwrap(),
            "2026-03-20 14:30:00"
        );
    }

    #[test]
    fn resolve_iso_datetime_no_z() {
        assert_eq!(
            resolve_time("2026-03-20T14:30:00").unwrap(),
            "2026-03-20 14:30:00"
        );
    }

    #[test]
    fn resolve_relative_days() {
        let result = resolve_time("2d").unwrap();
        // Should be approximately 2 days ago in YYYY-MM-DD HH:MM:SS format
        assert_eq!(result.len(), 19);
        assert!(result.contains('-'));
        assert!(result.contains(':'));
    }

    #[test]
    fn resolve_relative_hours() {
        let result = resolve_time("6h").unwrap();
        assert_eq!(result.len(), 19);
    }

    #[test]
    fn resolve_relative_minutes() {
        let result = resolve_time("30m").unwrap();
        assert_eq!(result.len(), 19);
    }

    #[test]
    fn resolve_relative_weeks() {
        let result = resolve_time("1w").unwrap();
        assert_eq!(result.len(), 19);
    }

    #[test]
    fn resolve_zero_offset() {
        // "0d" means "now" — should succeed
        let result = resolve_time("0d").unwrap();
        assert_eq!(result.len(), 19);
    }

    #[test]
    fn resolve_invalid() {
        assert!(resolve_time("invalid").is_err());
        assert!(resolve_time("").is_err());
        assert!(resolve_time("abc123").is_err());
    }

    #[test]
    fn times_out_of_range_or_with_other_characters_are_invalid() {
        for input in [
            "2日",
            "2026年3月20日",
            "日",
            "99999999999999w",
            "9223372036854775807m",
            "-9223372036854775808m",
            "99999999d",
            "3000000d",
            "-999999999d",
            "-1d",
        ] {
            let error = resolve_time(input).unwrap_err();
            assert!(error.contains("Invalid time format"), "{input}: {error}");
        }
    }

    fn memory_server(root: &std::path::Path) -> MemoryVirtualServer {
        MemoryVirtualServer::new(Arc::new(lr_memory::MemoryService::new(
            lr_config::MemoryConfig::default(),
            root.to_path_buf(),
        )))
    }

    fn client(enabled: bool, folder: &str) -> lr_config::Client {
        let mut client = lr_config::Client::new_with_strategy("c".to_string(), "s".to_string());
        client.memory_enabled = Some(enabled);
        client.memory_folder = Some(folder.to_string());
        client
    }

    #[tokio::test]
    async fn memory_tools_are_refused_while_memory_is_off() {
        let root = tempfile::tempdir().unwrap();
        let server = memory_server(root.path());
        let call = |state: Box<dyn VirtualSessionState>, tool: &'static str| {
            let server = &server;
            async move {
                server
                    .handle_tool_call(
                        state,
                        tool,
                        serde_json::json!({ "query": "notes", "label": "session/a" }),
                        "c",
                        "c",
                    )
                    .await
            }
        };

        let mut state = server.create_session_state(&client(false, "first"));
        for tool in [DEFAULT_SEARCH_TOOL, DEFAULT_READ_TOOL] {
            assert!(matches!(
                call(state.clone_box(), tool).await,
                VirtualToolCallResult::ToolError(e) if e.contains("not enabled")
            ));
        }
        assert!(!root.path().join("first").exists());

        // Turned on with another folder, an open session uses that one
        server.update_session_state(state.as_mut(), &client(true, "second"));
        assert!(matches!(
            call(state.clone_box(), DEFAULT_SEARCH_TOOL).await,
            VirtualToolCallResult::Success(_)
        ));
        assert!(root.path().join("second").exists());
        assert!(!root.path().join("first").exists());
    }

    #[test]
    fn resolve_whitespace_trimmed() {
        assert_eq!(resolve_time(" 2026-03-20 ").unwrap(), "2026-03-20");
    }

    #[test]
    fn derive_read_name_from_search() {
        assert_eq!(derive_read_tool_name("MemorySearch"), "MemoryRead");
    }

    #[test]
    fn derive_read_name_from_recall() {
        assert_eq!(derive_read_tool_name("MemoryRecall"), "MemoryRead");
    }

    #[test]
    fn derive_read_name_custom() {
        assert_eq!(derive_read_tool_name("CustomTool"), "CustomToolRead");
    }
}
