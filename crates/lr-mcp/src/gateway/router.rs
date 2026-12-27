use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

use crate::protocol::JsonRpcRequest;
use crate::transport::SessionTransportSet;
use lr_types::errors::AppError;
use serde_json::Value;

use super::types::ServerFailure;

type AppResult<T> = Result<T, AppError>;

/// Broadcast request to multiple servers in parallel with retry logic.
///
/// Routes through a per-session `SessionTransportSet`.
pub async fn broadcast_request(
    server_ids: &[String],
    request: JsonRpcRequest,
    transports: &Arc<SessionTransportSet>,
    request_timeout: Duration,
    max_retries: u8,
) -> Vec<(String, AppResult<Value>)> {
    let method = request.method.clone();
    tracing::debug!(
        "broadcast_request: method={}, servers={}, timeout={}s",
        method,
        server_ids.len(),
        request_timeout.as_secs(),
    );
    let broadcast_start = std::time::Instant::now();

    let futures =
        server_ids.iter().map(|server_id| {
            let request = request.clone();
            let server_id = server_id.clone();
            let transports = transports.clone();
            let method = method.clone();

            async move {
                let mut retries = 0;
                // The configured timeout is the whole discovery budget. Three
                // full-length attempts otherwise outlive the downstream deadline
                // and hide healthy built-in tools behind a stalled upstream.
                let deadline = tokio::time::Instant::now() + request_timeout;
                loop {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        transports.record_failure(
                            &server_id,
                            &method,
                            "MCP request timed out, including retries",
                        );
                        return (
                            server_id,
                            Err(AppError::Mcp(format!(
                                "Request timeout after {}ms (including retries)",
                                request_timeout.as_millis()
                            ))),
                        );
                    }
                    tracing::debug!(
                        "broadcast: sending {} to server {}, attempt={}",
                        method,
                        &server_id[..8.min(server_id.len())],
                        retries
                    );
                    let attempt_start = std::time::Instant::now();

                    let result = timeout(
                        remaining,
                        transports.send_request(&server_id, request.clone()),
                    )
                    .await;

                    match result {
                        // Success
                        Ok(Ok(resp)) => {
                            if let Some(error) = resp.error {
                                return (
                                    server_id,
                                    Err(AppError::Mcp(format!(
                                        "JSON-RPC error {}: {}",
                                        error.code, error.message
                                    ))),
                                );
                            }
                            tracing::debug!(
                                "broadcast: {} success from server {} in {:?}",
                                method,
                                &server_id[..8.min(server_id.len())],
                                attempt_start.elapsed()
                            );
                            return (server_id, Ok(resp.result.unwrap_or(Value::Null)));
                        }

                        // Request failed but we can retry
                        Ok(Err(e)) if retries < max_retries && is_retryable(&e) => {
                            tracing::warn!(
                                "broadcast: {} error (retryable) from server {} in {:?}: {}",
                                method,
                                &server_id[..8.min(server_id.len())],
                                attempt_start.elapsed(),
                                e
                            );
                            retries += 1;
                            let backoff_ms = (100 * (1u64 << retries.min(7))).min(10_000);
                            let backoff = Duration::from_millis(backoff_ms);
                            tokio::time::sleep(backoff.min(
                                deadline.saturating_duration_since(tokio::time::Instant::now()),
                            ))
                            .await;
                            continue;
                        }

                        // Request failed and we can't retry
                        Ok(Err(e)) => {
                            tracing::warn!(
                                "broadcast: {} error (final) from server {} in {:?}: {}",
                                method,
                                &server_id[..8.min(server_id.len())],
                                attempt_start.elapsed(),
                                e
                            );
                            return (server_id, Err(e));
                        }

                        // Timeout but we can retry
                        Err(_) if retries < max_retries => {
                            tracing::warn!(
                                "broadcast: {} TIMEOUT (retrying) from server {} after {:?}",
                                method,
                                &server_id[..8.min(server_id.len())],
                                attempt_start.elapsed()
                            );
                            retries += 1;
                            let backoff_ms = (100 * (1u64 << retries.min(7))).min(10_000);
                            let backoff = Duration::from_millis(backoff_ms);
                            tokio::time::sleep(backoff.min(
                                deadline.saturating_duration_since(tokio::time::Instant::now()),
                            ))
                            .await;
                            continue;
                        }

                        // Timeout and no more retries
                        Err(_) => {
                            transports.record_failure(&server_id, &method, "MCP request timed out");
                            tracing::warn!(
                                "broadcast: {} TIMEOUT (final) from server {} after {:?}",
                                method,
                                &server_id[..8.min(server_id.len())],
                                attempt_start.elapsed()
                            );
                            return (
                                server_id,
                                Err(AppError::Mcp(format!(
                                    "Request timeout after {}ms",
                                    request_timeout.as_millis()
                                ))),
                            );
                        }
                    }
                }
            }
        });

    let results = futures::future::join_all(futures).await;
    tracing::debug!(
        "broadcast_request done: method={}, elapsed={:?}, results={}",
        method,
        broadcast_start.elapsed(),
        results.len()
    );
    results
}

/// Check if an error is retryable
fn is_retryable(error: &AppError) -> bool {
    match error {
        // Network errors are typically retryable
        AppError::McpRequestTimeout(_) => true,
        AppError::Mcp(msg) if msg.contains("timeout") => true,
        AppError::Mcp(msg) if msg.contains("connection") => true,

        // Auth errors, method not found, etc. are not retryable
        AppError::Mcp(msg) if msg.contains("auth") => false,
        AppError::Mcp(msg) if msg.contains("not found") => false,

        // Default to not retryable
        _ => false,
    }
}

/// Determine if a method should be broadcast to all servers
pub fn should_broadcast(method: &str) -> bool {
    matches!(
        method,
        "initialize"
            | "tools/list"
            | "resources/list"
            | "resources/templates/list"
            | "prompts/list"
            | "logging/setLevel"
            | "ping"
    )
}

/// Separate successful and failed results
pub fn separate_results<T>(
    results: Vec<(String, AppResult<T>)>,
) -> (Vec<(String, T)>, Vec<ServerFailure>) {
    let mut successes = Vec::new();
    let mut failures = Vec::new();

    for (server_id, result) in results {
        match result {
            Ok(value) => successes.push((server_id, value)),
            Err(error) => failures.push(ServerFailure {
                server_id,
                error: error.to_string(),
            }),
        }
    }

    (successes, failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn broadcast_timeout_is_one_budget_including_retries() {
        struct Stalled;
        #[async_trait::async_trait]
        impl crate::transport::Transport for Stalled {
            async fn send_request(
                &self,
                _: JsonRpcRequest,
            ) -> AppResult<crate::protocol::JsonRpcResponse> {
                std::future::pending().await
            }
            async fn is_healthy(&self) -> bool {
                true
            }
            async fn close(&self) -> AppResult<()> {
                Ok(())
            }
        }
        let transports = Arc::new(SessionTransportSet::new());
        transports.insert("stalled".into(), Arc::new(Stalled));
        let request = JsonRpcRequest::with_id(1, "tools/list".into(), None);
        let results = tokio::time::timeout(
            Duration::from_millis(400),
            broadcast_request(
                &["stalled".into()],
                request,
                &transports,
                Duration::from_millis(50),
                2,
            ),
        )
        .await
        .expect("retries must not multiply the discovery deadline");
        assert!(results[0].1.is_err());
        assert!(transports.failures.read().contains_key("stalled"));
    }

    #[tokio::test]
    async fn broadcast_reports_backend_json_rpc_errors_as_failures() {
        struct ErrorTransport;
        #[async_trait::async_trait]
        impl crate::transport::Transport for ErrorTransport {
            async fn send_request(
                &self,
                request: JsonRpcRequest,
            ) -> AppResult<crate::protocol::JsonRpcResponse> {
                Ok(crate::protocol::JsonRpcResponse::error(
                    request.id.unwrap_or(Value::Null),
                    crate::protocol::JsonRpcError {
                        code: -32601,
                        message: "Unsupported method".to_string(),
                        data: None,
                    },
                ))
            }
            async fn is_healthy(&self) -> bool {
                true
            }
            async fn close(&self) -> AppResult<()> {
                Ok(())
            }
        }
        let transports = Arc::new(SessionTransportSet::new());
        transports.insert("server".to_string(), Arc::new(ErrorTransport));
        let results = broadcast_request(
            &["server".to_string()],
            JsonRpcRequest::new(Some(Value::from(1)), "tools/list".to_string(), None),
            &transports,
            Duration::from_secs(1),
            0,
        )
        .await;
        let (successes, failures) = separate_results(results);
        assert!(successes.is_empty());
        assert_eq!(failures.len(), 1);
        assert!(failures[0].error.contains("Unsupported method"));
    }

    #[test]
    fn test_should_broadcast() {
        assert!(should_broadcast("initialize"));
        assert!(should_broadcast("tools/list"));
        assert!(should_broadcast("resources/list"));
        assert!(should_broadcast("prompts/list"));
        assert!(should_broadcast("logging/setLevel"));
        assert!(should_broadcast("ping"));

        assert!(!should_broadcast("tools/call"));
        assert!(!should_broadcast("resources/read"));
        assert!(!should_broadcast("prompts/get"));
    }

    #[test]
    fn test_is_retryable() {
        assert!(is_retryable(&AppError::Mcp("timeout error".to_string())));
        assert!(is_retryable(&AppError::Mcp(
            "connection failed".to_string()
        )));

        assert!(!is_retryable(&AppError::Mcp("auth failed".to_string())));
        assert!(!is_retryable(&AppError::Mcp(
            "method not found".to_string()
        )));
    }

    #[test]
    fn test_separate_results() {
        let results: Vec<(String, AppResult<String>)> = vec![
            ("server1".to_string(), Ok("success".to_string())),
            (
                "server2".to_string(),
                Err(AppError::Mcp("failed".to_string())),
            ),
            ("server3".to_string(), Ok("another success".to_string())),
        ];

        let (successes, failures) = separate_results(results);

        assert_eq!(successes.len(), 2);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].server_id, "server2");
    }
}
