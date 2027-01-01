//! Request-bound secret capabilities. Never accepted from wire extensions.
use crate::AppResult;
use serde_json::Value;
use std::{future::Future, sync::Arc};

pub trait SecretContext: Send + Sync {
    fn register(&self, secret: &str) -> AppResult<()>;
    /// Register every value of one finding pass. A value that cannot be
    /// stored does not keep the others out; it is reported as an error.
    fn register_all(&self, secrets: &[&str]) -> AppResult<()> {
        let mut outcome = Ok(());
        for secret in secrets {
            if let Err(error) = self.register(secret) {
                outcome = Err(error);
            }
        }
        outcome
    }
    /// A reference for each of these values, to show in its place. Unlike
    /// masking, this fails if one of them cannot be stored: without a
    /// reference there is nothing that may be shown.
    fn references(&self, _secrets: &[&str]) -> AppResult<Vec<String>> {
        Err(crate::AppError::Internal(
            "References are not available here".into(),
        ))
    }
    fn protect(&self, value: &mut Value) -> AppResult<()>;
    /// Mask already-protected originals in diagnostic data without detecting
    /// new secrets or changing the outbound request's authorization.
    /// A diagnostic-only handle must not keep request retention pins alive.
    fn monitor_context(&self) -> Option<Arc<dyn SecretContext>> {
        None
    }
    fn redact_monitor(&self, _value: &mut Value) -> AppResult<()> {
        Ok(())
    }
    /// Scan content whose known originals are already masked for new ones,
    /// allowing asynchronous user decisions. See [`prepare`].
    fn detect<'a>(
        &'a self,
        _value: &'a mut Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
    fn restore(&self, value: &mut Value, strict: bool) -> AppResult<()>;
    /// As [`restore`](Self::restore) for the arguments of `tool`, after asking
    /// the user about what they want to be asked about.
    fn restore_for_tool<'a>(
        &'a self,
        value: &'a mut Value,
        _tool: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'a>> {
        Box::pin(async move { self.restore(value, true) })
    }
    fn restore_text(&self, text: &str, strict: bool) -> AppResult<String>;
    fn restore_text_at(&self, text: &str, strict: bool, _location: &str) -> AppResult<String> {
        self.restore_text(text, strict)
    }
    /// Metadata-only local diagnostic. Must never include original secret bytes.
    fn diagnostic(&self, _message: &str) {}
    fn protection_diagnostic(&self, message: &str) {
        self.diagnostic(message);
    }
    fn active(&self) -> bool;
    /// Whether the arguments of a tool call have to match the tool's schema.
    fn validates_arguments(&self) -> bool {
        true
    }
    fn validate_tool(&self, _name: Option<&str>, _arguments: &Value) -> AppResult<()> {
        Ok(())
    }
    fn validate_output(&self, _text: &str) -> AppResult<()> {
        Ok(())
    }
    fn validate_response(&self, _value: &Value) -> AppResult<()> {
        Ok(())
    }
    fn structured_output(&self) -> bool {
        false
    }
    fn scanned(&self) -> bool {
        false
    }
    fn mark_scanned(&self) {}
}

tokio::task_local! {
    static CONTEXT: Option<Arc<dyn SecretContext>>;
}
pub fn current() -> Option<Arc<dyn SecretContext>> {
    CONTEXT.try_with(Clone::clone).ok().flatten()
}
pub async fn scope<F: Future>(context: Option<Arc<dyn SecretContext>>, future: F) -> F::Output {
    CONTEXT.scope(context, future).await
}
/// [`scope`] for synchronous work, such as one step of a streamed request.
pub fn sync_scope<R>(context: Option<Arc<dyn SecretContext>>, f: impl FnOnce() -> R) -> R {
    CONTEXT.sync_scope(context, f)
}

/// Whether scanning or masking `value` takes long enough (some milliseconds
/// for each 100 KB of text) to hold up the other requests of an async worker
/// thread; such work belongs in [`crate::spawn_blocking_traced`].
pub fn is_large(value: &Value) -> bool {
    const INLINE_BYTES: usize = 64 * 1024;
    fn exceeds(value: &Value, left: &mut usize) -> bool {
        match value {
            Value::String(text) => match left.checked_sub(text.len()) {
                Some(rest) => {
                    *left = rest;
                    false
                }
                None => true,
            },
            Value::Array(items) => items.iter().any(|item| exceeds(item, left)),
            Value::Object(map) => map.values().any(|item| exceeds(item, left)),
            _ => false,
        }
    }
    exceeds(value, &mut { INLINE_BYTES })
}

/// `value` as [`SecretContext::protect`] leaves it.
async fn protected(context: &Arc<dyn SecretContext>, mut value: Value) -> AppResult<Value> {
    if !is_large(&value) {
        return context.protect(&mut value).map(|()| value);
    }
    let context = context.clone();
    crate::spawn_blocking_traced(move || context.protect(&mut value).map(|()| value))
        .await
        .map_err(|e| crate::AppError::Internal(format!("Secret masking failed: {e}")))?
}

/// Transactional request adapter. Only an explicit human denial is fatal.
pub async fn protect(context: &Arc<dyn SecretContext>, value: &mut Value) -> AppResult<()> {
    match protected(context, value.clone()).await {
        Ok(candidate) => *value = candidate,
        Err(crate::AppError::SecretScanDenied) => return Err(crate::AppError::SecretScanDenied),
        Err(_) => context
            .protection_diagnostic("Secret masking could not complete; original content forwarded"),
    }
    Ok(())
}
/// [`protect`] for content that may introduce new secrets: known originals
/// are masked first, so that only new ones need a decision, and what the
/// decision registered is masked after it.
pub async fn prepare(context: &Arc<dyn SecretContext>, value: &mut Value) -> AppResult<()> {
    let outcome = async {
        let mut candidate = protected(context, value.clone()).await?;
        context.detect(&mut candidate).await?;
        protected(context, candidate).await
    };
    match outcome.await {
        Ok(candidate) => *value = candidate,
        Err(crate::AppError::SecretScanDenied) => return Err(crate::AppError::SecretScanDenied),
        Err(_) => context.protection_diagnostic(
            "Secret Scan could not complete for follow-up content; original content forwarded",
        ),
    }
    Ok(())
}

#[cfg(test)]
mod nonblocking_tests {
    use super::*;
    struct Failure(bool);
    impl SecretContext for Failure {
        fn register(&self, _: &str) -> AppResult<()> {
            Ok(())
        }
        fn protect(&self, value: &mut Value) -> AppResult<()> {
            *value = serde_json::json!({"partial":"must not leak"});
            if self.0 {
                Err(crate::AppError::SecretScanDenied)
            } else {
                Err(crate::AppError::Internal("fixture".into()))
            }
        }
        fn restore(&self, _: &mut Value, _: bool) -> AppResult<()> {
            Ok(())
        }
        fn restore_text(&self, s: &str, _: bool) -> AppResult<String> {
            Ok(s.into())
        }
        fn active(&self) -> bool {
            true
        }
    }
    #[tokio::test]
    async fn adapters_rollback_partial_mutations_and_only_propagate_human_denial() {
        for deny in [false, true] {
            let context: Arc<dyn SecretContext> = Arc::new(Failure(deny));
            let mut request = serde_json::json!({"original":true});
            let original = request.clone();
            assert_eq!(protect(&context, &mut request).await.is_err(), deny);
            assert_eq!(request, original);
            assert_eq!(prepare(&context, &mut request).await.is_err(), deny);
            assert_eq!(request, original);
        }
    }
}
