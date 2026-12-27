//! Error handling middleware for OpenAI-compatible error responses

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::types::ErrorResponse;
use lr_types::errors::AppError;

/// Application error that can be converted to HTTP response
#[derive(Debug)]
pub struct ApiErrorResponse {
    pub status: StatusCode,
    pub error: Box<ErrorResponse>,
    /// Optional retry-after header value (seconds)
    pub retry_after_secs: Option<u64>,
    no_retry: bool,
}

impl ApiErrorResponse {
    pub fn new(
        status: StatusCode,
        error_type: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            error: Box::new(ErrorResponse::new(error_type, message)),
            retry_after_secs: None,
            no_retry: false,
        }
    }

    pub fn without_retry_if(mut self, condition: bool) -> Self {
        self.no_retry |= condition;
        self
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "permission_error", message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", message)
    }

    pub fn rate_limited_with_retry(message: impl Into<String>, retry_after_secs: u64) -> Self {
        let mut resp = Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", message);
        resp.retry_after_secs = Some(retry_after_secs);
        resp
    }

    pub fn payment_required(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYMENT_REQUIRED, "free_tier_error", message)
    }

    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }

    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "provider_error", message)
    }

    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            message,
        )
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found_error", message)
    }

    pub fn with_param(mut self, param: impl Into<String>) -> Self {
        self.error.error.param = Some(param.into());
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.error.error.code = Some(code.into());
        self
    }
}

impl IntoResponse for ApiErrorResponse {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(self.error)).into_response();
        if self.no_retry {
            response.headers_mut().insert(
                "x-should-retry",
                axum::http::HeaderValue::from_static("false"),
            );
        } else if let Some(retry_after) = self.retry_after_secs {
            response.headers_mut().insert(
                "retry-after",
                axum::http::HeaderValue::from_str(&retry_after.to_string())
                    .unwrap_or_else(|_| axum::http::HeaderValue::from_static("60")),
            );
        }
        response
    }
}

impl From<lr_mcp_via_llm::McpViaLlmError> for ApiErrorResponse {
    fn from(error: lr_mcp_via_llm::McpViaLlmError) -> Self {
        error.into_app_error().into()
    }
}

/// Convert AppError to ApiErrorResponse
impl From<AppError> for ApiErrorResponse {
    fn from(err: AppError) -> Self {
        match err {
            AppError::SecretScanDenied => {
                ApiErrorResponse::forbidden("Request denied by your Secret Scan decision")
                    .with_code("secret_scan_denied_by_user")
            }
            AppError::McpSessionExpired => {
                ApiErrorResponse::bad_gateway("Upstream MCP session expired; reconnect and retry")
            }
            AppError::Config(msg) => {
                ApiErrorResponse::bad_request(format!("Configuration error: {}", msg))
            }
            AppError::Provider(msg) => {
                ApiErrorResponse::bad_gateway(format!("Provider error: {}", msg))
            }
            // Upstream 4xx passes through with its real status so clients can
            // tell a permanent request error from a transient upstream one.
            // A non-4xx (or malformed) status falls back to 502.
            AppError::ProviderStatus { status, message } => match StatusCode::from_u16(status) {
                Ok(code) if code.is_client_error() => ApiErrorResponse::new(
                    code,
                    "provider_error",
                    format!("Provider error: {}", message),
                ),
                _ => ApiErrorResponse::bad_gateway(format!("Provider error: {}", message)),
            },
            AppError::RateLimitWithRetryAfter { retry_after_secs } => {
                Self::rate_limited_with_retry("Rate limit exceeded", retry_after_secs)
            }
            AppError::ProviderUnavailable {
                message,
                retry_after_secs,
                ..
            } => {
                let mut response = Self::bad_gateway(format!("Provider error: {message}"));
                response.retry_after_secs = retry_after_secs;
                response
            }
            AppError::RateLimitExceeded => ApiErrorResponse::rate_limited("Rate limit exceeded"),
            AppError::StrategyRateLimited {
                limit,
                window,
                retry_after_secs,
            } => {
                let mut response = Self::rate_limited_with_retry(
                    format!(
                        "Strategy rate limit exceeded ({limit} per {window}); retry after {retry_after_secs}s"
                    ),
                    retry_after_secs,
                )
                .with_code("strategy_rate_limit_exceeded");
                response
                    .error
                    .extensions
                    .get_or_insert_with(Default::default)
                    .insert(
                        "localrouter.rate_limit".into(),
                        serde_json::json!({
                            "scope": "strategy",
                            "limit": limit,
                            "window": window,
                            "retry_after_secs": retry_after_secs,
                        }),
                    );
                response
            }
            AppError::FreeTierExhausted { .. } => ApiErrorResponse::payment_required(
                "Free tier exhausted. All free-tier providers are at capacity.",
            ),
            AppError::FreeTierFallbackAvailable { .. } => {
                // This should be caught by the chat handler before reaching here,
                // but if it leaks through, treat it as exhausted
                ApiErrorResponse::payment_required(
                    "Free tier exhausted. All free-tier providers are at capacity.",
                )
            }
            AppError::Unauthorized => ApiErrorResponse::unauthorized("Unauthorized"),
            AppError::ApiKey(msg) => {
                ApiErrorResponse::unauthorized(format!("API key error: {}", msg))
            }
            AppError::Mcp(msg) | AppError::McpRequestTimeout(msg) => {
                ApiErrorResponse::bad_gateway(format!("MCP error: {}", msg))
            }
            AppError::Storage(msg) => {
                ApiErrorResponse::internal_error(format!("Storage error: {}", msg))
            }
            AppError::RoutingDeadlineExceeded { scope } => Self::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout_error",
                format!("Routing {scope} deadline exceeded"),
            )
            .with_code("deadline_exceeded"),
            AppError::RoutingFailure { error, explanation } => {
                let mut response = Self::from(*error);
                response
                    .error
                    .extensions
                    .get_or_insert_with(Default::default)
                    .insert("localrouter.routing".into(), *explanation);
                response
            }
            AppError::RoutingExhausted {
                message,
                explanation,
            } => {
                let mut response =
                    ApiErrorResponse::bad_gateway(format!("Router error: {message}"))
                        .with_code("no_route");
                response.error.extensions = Some(
                    [("localrouter.routing".into(), *explanation)]
                        .into_iter()
                        .collect(),
                );
                response
            }
            AppError::Router(msg) => {
                ApiErrorResponse::bad_gateway(format!("Router error: {}", msg))
            }
            AppError::Classified {
                status,
                error_type,
                code,
                message,
            } => {
                let status = StatusCode::from_u16(status)
                    .ok()
                    .filter(|s| s.is_client_error() || s.is_server_error())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                let mut response = ApiErrorResponse::new(status, error_type, message);
                response.error.error.code = code;
                response
            }
            AppError::Internal(msg) => ApiErrorResponse::internal_error(msg),
            AppError::Io(err) => ApiErrorResponse::internal_error(format!("IO error: {}", err)),
            AppError::Serialization(err) => {
                ApiErrorResponse::internal_error(format!("Serialization error: {}", err))
            }
            AppError::Crypto(err) => {
                ApiErrorResponse::internal_error(format!("Crypto error: {}", err))
            }
            AppError::OAuthBrowser(msg) => {
                ApiErrorResponse::internal_error(format!("OAuth browser error: {}", msg))
            }
            AppError::InvalidParams(msg) => {
                ApiErrorResponse::bad_request(format!("Invalid parameters: {}", msg))
            }
            AppError::UnsupportedInput(msg) => ApiErrorResponse::bad_request(msg),
            // Typed provider errors surface as 400/404 so clients can react
            // to them distinctly from generic upstream failures.
            AppError::ContextLengthExceeded { .. } => {
                ApiErrorResponse::bad_request(err.to_string())
            }
            AppError::ModelNotFound { .. } => ApiErrorResponse::bad_request(err.to_string()),
        }
    }
}

/// Result type for API handlers
pub type ApiResult<T> = Result<T, ApiErrorResponse>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_failure_preserves_original_status_and_headers() {
        for (error, status, retry) in [
            (
                AppError::InvalidParams("bad input".into()),
                StatusCode::BAD_REQUEST,
                None,
            ),
            (
                AppError::ProviderStatus {
                    status: 403,
                    message: "forbidden".into(),
                },
                StatusCode::FORBIDDEN,
                None,
            ),
            (
                AppError::FreeTierExhausted {
                    retry_after_secs: 17,
                },
                StatusCode::PAYMENT_REQUIRED,
                None,
            ),
        ] {
            let response = ApiErrorResponse::from(AppError::RoutingFailure {
                error: Box::new(error),
                explanation: Box::new(serde_json::json!({"attempts":[{"outcome":"error"}]})),
            });
            assert_eq!(response.status, status);
            assert_eq!(response.retry_after_secs, retry);
            assert_eq!(
                response.error.extensions.unwrap()["localrouter.routing"]["attempts"][0]["outcome"],
                "error"
            );
        }
    }

    #[test]
    fn mcp_via_llm_failures_keep_their_status_type_and_code() {
        use lr_mcp_via_llm::McpViaLlmError;
        for (error, status, error_type, code) in [
            (
                McpViaLlmError::GuardrailDenied("no".into()),
                StatusCode::FORBIDDEN,
                "permission_error",
                Some("guardrail_denied"),
            ),
            (
                McpViaLlmError::Timeout(5),
                StatusCode::GATEWAY_TIMEOUT,
                "timeout_error",
                None,
            ),
            (
                McpViaLlmError::MaxIterations(3),
                StatusCode::BAD_GATEWAY,
                "provider_error",
                None,
            ),
            (
                McpViaLlmError::Router(AppError::RateLimitExceeded),
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                None,
            ),
        ] {
            let message = error.to_string();
            // Streaming carries the error as an `AppError`; it maps the same.
            let streamed: ApiErrorResponse = error.into_app_error().into();
            assert_eq!(streamed.status, status, "{message}");
            assert_eq!(streamed.error.error.error_type, error_type, "{message}");
            assert_eq!(streamed.error.error.code.as_deref(), code, "{message}");
        }
        // A classified error with a status that is not an error status
        let odd: ApiErrorResponse = AppError::Classified {
            status: 200,
            error_type: "x".into(),
            code: None,
            message: "m".into(),
        }
        .into();
        assert_eq!(odd.status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn upstream_mcp_session_expiry_does_not_expire_the_downstream_session() {
        let response: ApiErrorResponse = AppError::McpSessionExpired.into();
        assert_eq!(response.status, StatusCode::BAD_GATEWAY);
        assert!(response
            .error
            .error
            .message
            .contains("Upstream MCP session expired"));
    }

    #[test]
    fn provider_status_4xx_passes_through() {
        // An upstream 4xx must surface with its real status, not a 502, so
        // clients can tell a permanent request error from a transient one.
        let resp: ApiErrorResponse = AppError::ProviderStatus {
            status: 400,
            message: "API error (400 Bad Request): unsupported param".to_string(),
        }
        .into();
        assert_eq!(resp.status, StatusCode::BAD_REQUEST);

        let resp403: ApiErrorResponse = AppError::ProviderStatus {
            status: 403,
            message: "forbidden".to_string(),
        }
        .into();
        assert_eq!(resp403.status, StatusCode::FORBIDDEN);

        // An image form no provider of the request takes is the client's to
        // change.
        let image: ApiErrorResponse =
            AppError::UnsupportedInput("Ollama does not take images by URL".to_string()).into();
        assert_eq!(image.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn provider_status_non_4xx_falls_back_to_502() {
        // A 5xx (or otherwise non-client) upstream status is an upstream
        // failure and stays a 502.
        let resp: ApiErrorResponse = AppError::ProviderStatus {
            status: 503,
            message: "upstream down".to_string(),
        }
        .into();
        assert_eq!(resp.status, StatusCode::BAD_GATEWAY);

        // Plain Provider errors remain 502 as before.
        let resp2: ApiErrorResponse = AppError::Provider("boom".to_string()).into();
        assert_eq!(resp2.status, StatusCode::BAD_GATEWAY);
    }

    /// A strategy limit answers 429 with `Retry-After` and says in the body
    /// which limit refused and when to retry, also through a routing
    /// failure that wraps it.
    #[tokio::test]
    async fn strategy_rate_limits_carry_retry_after_in_the_header_and_the_body() {
        let limited = || AppError::StrategyRateLimited {
            limit: "requests".into(),
            window: "day".into(),
            retry_after_secs: 75_600,
        };
        for error in [
            limited(),
            AppError::RoutingFailure {
                error: Box::new(limited()),
                explanation: Box::new(serde_json::json!({"attempts": []})),
            },
        ] {
            let response = ApiErrorResponse::from(error).into_response();
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()["retry-after"], "75600");
            let body = axum::body::to_bytes(response.into_body(), 1 << 16)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"]["type"], "rate_limit_error");
            assert_eq!(body["error"]["code"], "strategy_rate_limit_exceeded");
            let limit = &body["extensions"]["localrouter.rate_limit"];
            assert_eq!(limit["scope"], "strategy");
            assert_eq!(limit["limit"], "requests");
            assert_eq!(limit["window"], "day");
            assert_eq!(limit["retry_after_secs"], 75_600);
        }
    }
}
