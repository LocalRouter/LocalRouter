//! Error types and conversions

use thiserror::Error;

#[derive(Error, Debug)]
pub enum AppError {
    #[error("Request denied by your Secret Scan decision")]
    SecretScanDenied,
    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Provider error: {0}")]
    Provider(String),

    /// Upstream provider returned a client (4xx) error whose real HTTP
    /// status must survive to the API response, so callers can distinguish a
    /// permanent request error (e.g. an unsupported `max_tokens`/`temperature`
    /// param → 400) from a transient upstream failure (which stays a 502).
    /// Carries the numeric upstream status alongside the message. Emitted by
    /// `classify_openai_error` for 4xx bodies it can't map to a more specific
    /// typed variant.
    #[error("Provider error ({status}): {message}")]
    ProviderStatus { status: u16, message: String },

    #[error("Router error: {0}")]
    Router(String),

    /// Safe routing facts, without prompts, credentials or raw upstream errors.
    #[error("Router error: {message}")]
    RoutingExhausted {
        message: String,
        explanation: Box<serde_json::Value>,
    },

    #[error("Routing {scope} deadline exceeded")]
    RoutingDeadlineExceeded { scope: &'static str },

    /// Preserve the original error/status while adding safe routing facts.
    #[error("{error}")]
    RoutingFailure {
        error: Box<AppError>,
        explanation: Box<serde_json::Value>,
    },

    #[error("API key error: {0}")]
    ApiKey(String),

    #[error("MCP error: {0}")]
    Mcp(String),

    /// A legacy MCP server explicitly rejected the session before executing
    /// the operation. This is safe to re-handshake and retry once, unlike a
    /// dropped response whose operation may already have completed.
    #[error("MCP upstream session expired; reconnect required")]
    McpSessionExpired,

    /// An MCP server did not answer in time. Unlike a broken connection this
    /// says nothing about its other requests, which may still be running.
    #[error("MCP error: {0}")]
    McpRequestTimeout(String),

    #[error("OAuth browser flow error: {0}")]
    OAuthBrowser(String),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Invalid parameters: {0}")]
    InvalidParams(String),

    /// The request is valid, but this provider or model cannot take a part
    /// of it (an image by URL where only image data is accepted). Another
    /// model may, so routing moves on.
    #[error("{0}")]
    UnsupportedInput(String),

    #[error("Authentication failed")]
    Unauthorized,

    #[error("Rate limit exceeded (retry after {retry_after_secs}s)")]
    RateLimitWithRetryAfter { retry_after_secs: u64 },

    #[error("Provider error: {message}")]
    ProviderUnavailable {
        status: u16,
        message: String,
        retry_after_secs: Option<u64>,
    },

    #[error("Rate limit exceeded")]
    RateLimitExceeded,

    /// A strategy rate limit refused the request: `limit` is what is limited
    /// (`requests`, `tokens`, `input tokens`, `output tokens`, `cost`),
    /// `window` its period (`minute`, `hour`, `day`), and
    /// `retry_after_secs` when enough recorded usage will have left the
    /// window for the request to fit.
    #[error(
        "Strategy rate limit exceeded ({limit} per {window}; retry after {retry_after_secs}s)"
    )]
    StrategyRateLimited {
        limit: String,
        window: String,
        retry_after_secs: u64,
    },

    /// Structured context-length error emitted by providers that can parse
    /// their own error bodies (e.g. OpenAI's `context_length_exceeded` code).
    /// The router matches on this variant directly instead of scraping the
    /// error text, so the real `max` is preserved all the way through.
    #[error("Context length exceeded{}{}",
        .max.map(|m| format!(" (max: {})", m)).unwrap_or_default(),
        .requested.map(|r| format!(" (requested: {})", r)).unwrap_or_default())]
    ContextLengthExceeded {
        max: Option<u64>,
        requested: Option<u64>,
    },

    /// Provider returned a structured "model not found" (e.g. HTTP 404 /
    /// OpenAI `model_not_found`). Router routes past it instead of
    /// misclassifying as ContextLengthExceeded.
    #[error("Model not found: {model}")]
    ModelNotFound { model: String },

    #[error("Free tier exhausted (retry after {retry_after_secs}s)")]
    FreeTierExhausted { retry_after_secs: u64 },

    #[error("Free tier exhausted, paid fallback available")]
    FreeTierFallbackAvailable {
        retry_after_secs: u64,
        exhausted_models: Vec<(String, String)>,
    },

    /// A failure whose HTTP status, OpenAI error `type` and `code` were
    /// decided where it happened, for paths that can carry only an
    /// `AppError` to the endpoint that reports it (a stream's error item).
    #[error("{message}")]
    Classified {
        status: u16,
        error_type: String,
        code: Option<String>,
        message: String,
    },

    #[error("Internal server error: {0}")]
    Internal(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Cryptography error: {0}")]
    Crypto(#[from] anyhow::Error),
}

pub type AppResult<T> = Result<T, AppError>;

impl From<AppError> for String {
    fn from(err: AppError) -> String {
        err.to_string()
    }
}

/// What was wrong with a JSON text and where. For the log: the error itself
/// can quote the text, which may hold conversations or credentials.
pub fn json_error_place(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let kind = match error.classify() {
        Category::Io => "read error",
        Category::Syntax => "invalid JSON",
        Category::Data => "unexpected data",
        Category::Eof => "incomplete JSON",
    };
    format!("{kind} at line {}, column {}", error.line(), error.column())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_json_error_is_described_without_the_text_it_quotes() {
        let error = serde_json::from_str::<u32>("\"secret text\"").unwrap_err();
        assert!(error.to_string().contains("secret text"));
        assert_eq!(
            json_error_place(&error),
            "unexpected data at line 1, column 13"
        );
    }
}
