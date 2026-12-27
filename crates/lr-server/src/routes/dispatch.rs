//! From a prepared turn to the client: the provider call (with the paid
//! fallback and the record of a call that failed), the guardrail verdict that
//! may still be pending beside it, and the event stream.
//!
//! `/v1/chat/completions` and `/v1/completions` differ only in how they write
//! their answer ([`StreamFormat`]); `/v1/responses` and `/v1/messages` write
//! their own streams and share the calls.

use std::convert::Infallible;
use std::time::Instant;

use axum::response::{
    sse::{Event, KeepAlive, Sse},
    IntoResponse, Response,
};
use axum::Extension;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use lr_providers::{
    CompletionChunk, CompletionRequest as ProviderCompletionRequest, CompletionResponse,
};
use lr_types::{AppError, AppResult};
use serde_json::Value;
use tokio::task::JoinHandle;

use super::finalize::{CallFailure, FinalizeInputs};
use super::monitor_helpers::LlmCallGuard;
use super::stream_usage::{finalize_stream, ClientChunks, StreamTracker};
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::{ApiErrorResponse, ApiResult};
use crate::state::{AppState, AuthContext};
use crate::types::ChatCompletionRequest;

/// A guardrail scan running beside the LLM call.
pub(crate) type GuardrailScan = JoinHandle<ApiResult<Option<lr_guardrails::SafetyCheckResult>>>;

/// Chat-completions chunks from the router or the MCP-via-LLM orchestrator.
pub(crate) type ChunkStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = AppResult<CompletionChunk>> + Send>>;

/// A provider's answer and the routing decision that led to it.
pub(crate) type Routed<T> = (T, Option<Value>);

/// Aborts a task when dropped (a task's `JoinHandle` only detaches it).
pub(crate) struct AbortTaskOnDrop(pub tokio::task::AbortHandle);

impl Drop for AbortTaskOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A turn on its way through the provider: who asked for what, as the
/// pipeline left it, and since when.
pub(crate) struct Turn {
    pub state: AppState,
    pub auth: AuthContext,
    pub client_auth: Option<Extension<ClientAuthContext>>,
    pub chat_req: ChatCompletionRequest,
    pub compression_tokens_saved: u64,
    pub generation_id: String,
    pub started_at: Instant,
    pub created_at: DateTime<Utc>,
}

impl Turn {
    pub fn new(
        state: AppState,
        auth: AuthContext,
        client_auth: Option<Extension<ClientAuthContext>>,
        chat_req: ChatCompletionRequest,
        compression_tokens_saved: u64,
    ) -> Self {
        Self {
            state,
            auth,
            client_auth,
            chat_req,
            compression_tokens_saved,
            generation_id: format!("gen-{}", uuid::Uuid::new_v4()),
            started_at: Instant::now(),
            created_at: Utc::now(),
        }
    }

    pub fn finalize_inputs<'a>(
        &'a self,
        llm_event_id: &'a str,
        prompt_tokens: u32,
        streamed: bool,
    ) -> FinalizeInputs<'a> {
        FinalizeInputs {
            state: &self.state,
            auth: &self.auth,
            llm_event_id,
            generation_id: &self.generation_id,
            started_at: self.started_at,
            created_at: self.created_at,
            prompt_tokens,
            compression_tokens_saved: self.compression_tokens_saved,
            routing_metadata: None,
            user: self.chat_req.user.clone(),
            streamed,
            skip_monitor_completion: false,
            failure: None,
        }
    }

    fn call(&self) -> Call<'_> {
        Call {
            state: &self.state,
            client_id: &self.auth.api_key_id,
            generation_id: &self.generation_id,
            started_at: self.started_at,
            model: &self.chat_req.model,
            native_files: crate::documents::has_native_files(&self.chat_req),
        }
    }

    /// Runs the turn's LLM call, beside its guardrail scan if one is in
    /// flight; the answer is returned only if the guardrails (and the user,
    /// where they ask) let it through. An error is recorded on `guard`.
    pub async fn complete(
        &self,
        request: ProviderCompletionRequest,
        scan: Option<GuardrailScan>,
        guard: &mut LlmCallGuard,
    ) -> ApiResult<Routed<CompletionResponse>> {
        let call = self.call();
        let retry = request.clone();
        // The LLM call runs inside the handler, not on a task of its own: if
        // the request is aborted (client disconnect or server Stop), it is
        // dropped with it, which closes the upstream connection and cancels
        // generation (local providers like Ollama otherwise keep generating).
        let llm_call = self.state.router.complete(&self.auth.api_key_id, request);
        let outcome = match scan {
            None => llm_call.await,
            Some(scan) => {
                let (scanned, outcome) = tokio::join!(scan, llm_call);
                let verdict = self.verdict(scanned, guard.event_id()).await;
                if let Err(refusal) = verdict {
                    let Ok((answer, routing)) = &outcome else {
                        return Err(call.failed(guard, refusal));
                    };
                    self.record_withheld(guard.event_id(), answer, routing.as_ref(), &refusal)
                        .await;
                    return Err(guard.capture_err(refusal));
                }
                outcome
            }
        };
        with_paid_fallback(&self.state, &self.auth.api_key_id, outcome, || {
            self.state
                .router
                .complete_with_paid_fallback(&self.auth.api_key_id, retry)
        })
        .await
        .map_err(|error| call.failed(guard, error))
    }

    /// Opens the turn's LLM stream. An error is recorded on `guard`.
    pub async fn open_stream(
        &self,
        request: ProviderCompletionRequest,
        guard: &mut LlmCallGuard,
    ) -> ApiResult<Routed<ChunkStream>> {
        let routed = route_stream(&self.state, &self.auth.api_key_id, request)
            .await
            .map_err(|error| self.call().failed(guard, error))?;
        if let Some(metadata) = &routed.1 {
            super::monitor_helpers::update_llm_call_routing(
                &self.state,
                guard.event_id(),
                metadata,
            );
        }
        Ok(routed)
    }

    /// What a finished guardrail scan means for the turn: refuse it, or let
    /// it pass (raising the approval popup where a category asks for one).
    async fn verdict(
        &self,
        scanned: Result<
            ApiResult<Option<lr_guardrails::SafetyCheckResult>>,
            tokio::task::JoinError,
        >,
        llm_event_id: &str,
    ) -> ApiResult<()> {
        guardrail_verdict(
            &self.state,
            self.client_auth.as_ref(),
            &self.chat_req,
            scanned,
            llm_event_id,
        )
        .await
    }

    /// The provider answered, but the client does not get to see it. The
    /// provider charges for it, so its usage counts.
    async fn record_withheld(
        &self,
        llm_event_id: &str,
        answer: &CompletionResponse,
        routing: Option<&Value>,
        refusal: &ApiErrorResponse,
    ) {
        let failure = CallFailure::from(refusal);
        let inputs = FinalizeInputs {
            routing_metadata: routing,
            failure: Some(&failure),
            ..self.finalize_inputs(
                llm_event_id,
                prompt_tokens(answer, &self.chat_req.messages),
                false,
            )
        };
        super::finalize::finalize_metrics_and_monitor(&inputs, answer).await;
    }
}

/// The prompt tokens a turn is recorded with: the upstream's count of the
/// whole prompt, which is what it bills; estimated when it reports none.
pub(crate) fn prompt_tokens(
    response: &CompletionResponse,
    messages: &[crate::types::ChatMessage],
) -> u32 {
    if response.usage.prompt_tokens > 0 {
        response.usage.prompt_tokens
    } else {
        super::finalize::estimate_token_count(messages) as u32
    }
}

/// [`Turn::verdict`] for a turn in parts (MCP via LLM hands the verdict to
/// the orchestrator).
pub(crate) async fn guardrail_verdict(
    state: &AppState,
    client_auth: Option<&Extension<ClientAuthContext>>,
    request: &ChatCompletionRequest,
    scanned: Result<ApiResult<Option<lr_guardrails::SafetyCheckResult>>, tokio::task::JoinError>,
    llm_event_id: &str,
) -> ApiResult<()> {
    let flagged = scanned.map_err(|e| {
        ApiErrorResponse::internal_error(format!("Guardrail check failed: {}", e))
    })??;
    let Some(result) = flagged else {
        return Ok(());
    };
    super::pipeline::handle_guardrail_approval(
        state,
        client_auth.map(|e| &e.0),
        request,
        result,
        "request",
        llm_event_id,
    )
    .await
}

/// A provider call, as the record of its failure describes it.
pub(crate) struct Call<'a> {
    pub state: &'a AppState,
    pub client_id: &'a str,
    pub generation_id: &'a str,
    pub started_at: Instant,
    /// The requested model
    pub model: &'a str,
    /// The request carries documents, which a client must not resend on its
    /// own
    pub native_files: bool,
}

impl Call<'_> {
    /// Record a call that ended without an answer: failure metrics, access
    /// log, and the monitor event with the error and any routing explanation.
    /// Returns the error for the client.
    pub fn failed(&self, guard: &mut LlmCallGuard, error: ApiErrorResponse) -> ApiErrorResponse {
        let error = guard.capture_err(error.without_retry_if(self.native_files));
        let status = error.status.as_u16();
        let latency = self.started_at.elapsed().as_millis() as u64;
        let strategy_id = self
            .state
            .client_manager
            .get_client(self.client_id)
            .map(|c| c.strategy_id.clone())
            .unwrap_or_else(|| "default".to_string());
        self.state.metrics_collector.record_failure(
            self.client_id,
            "unknown",
            self.model,
            &strategy_id,
            latency,
        );
        if let Err(e) = self.state.access_logger.log_failure(
            self.client_id,
            "unknown",
            self.model,
            latency,
            self.generation_id,
            status,
        ) {
            tracing::warn!("Failed to write access log: {}", e);
        }
        super::monitor_helpers::complete_llm_call_error(
            self.state,
            guard.event_id(),
            "unknown",
            self.model,
            status,
            &error.error.error.message,
        );
        error
    }
}

/// Non-streaming router dispatch. When the free tier is exhausted and the
/// strategy offers a paid fallback, the chat route's approval decides
/// (`check_free_tier_fallback`: allow, deny, or ask the user) before the
/// request is retried on paid models.
pub(crate) async fn route_complete(
    state: &AppState,
    client_id: &str,
    request: ProviderCompletionRequest,
) -> ApiResult<Routed<CompletionResponse>> {
    let retry = request.clone();
    let outcome = state.router.complete(client_id, request).await;
    with_paid_fallback(state, client_id, outcome, || {
        state.router.complete_with_paid_fallback(client_id, retry)
    })
    .await
}

/// Streaming counterpart of [`route_complete`].
pub(crate) async fn route_stream(
    state: &AppState,
    client_id: &str,
    request: ProviderCompletionRequest,
) -> ApiResult<Routed<ChunkStream>> {
    let retry = request.clone();
    let outcome = state.router.stream_complete(client_id, request).await;
    with_paid_fallback(state, client_id, outcome, || {
        state
            .router
            .stream_complete_with_paid_fallback(client_id, retry)
    })
    .await
}

async fn with_paid_fallback<T, F>(
    state: &AppState,
    client_id: &str,
    outcome: AppResult<T>,
    retry: impl FnOnce() -> F,
) -> ApiResult<T>
where
    F: std::future::Future<Output = AppResult<T>>,
{
    match outcome {
        Err(AppError::FreeTierFallbackAvailable {
            retry_after_secs,
            exhausted_models,
        }) => {
            super::chat::check_free_tier_fallback(
                state,
                client_id,
                &exhausted_models,
                retry_after_secs,
            )
            .await?;
            retry().await.map_err(ApiErrorResponse::from)
        }
        other => other.map_err(ApiErrorResponse::from),
    }
}

/// How an endpoint writes the events of its stream.
pub(crate) trait StreamFormat: Send + 'static {
    /// A chunk of the answer.
    fn chunk(&mut self, chunk: CompletionChunk) -> Event;
    /// The final chunk of a client that asked for usage: no choices.
    fn usage(&mut self, tracked: &StreamTracker, prompt_estimate: u64) -> Event;
}

/// The client's side of a stream: events go out at once, or are kept back
/// until the guardrails have decided.
struct Outlet {
    events: tokio::sync::mpsc::Sender<Result<Event, Infallible>>,
    kept_back: Option<Vec<Event>>,
}

impl Outlet {
    /// A client that went away ends the stream through `events.closed()`.
    async fn send(&mut self, event: Event) {
        match &mut self.kept_back {
            Some(kept_back) => kept_back.push(event),
            None => {
                let _ = self.events.send(Ok(event)).await;
            }
        }
    }

    /// The guardrails let the answer through.
    async fn open(&mut self) {
        for event in self.kept_back.take().into_iter().flatten() {
            let _ = self.events.send(Ok(event)).await;
        }
    }

    /// The guardrails refused it: the client gets `event` instead.
    async fn replace(&mut self, event: Event) {
        self.kept_back = None;
        let _ = self.events.send(Ok(event)).await;
    }
}

/// The error event of a refused stream.
fn refusal_body(refusal: &ApiErrorResponse) -> Value {
    if refusal.status == axum::http::StatusCode::FORBIDDEN {
        return serde_json::json!({
            "error": {
                "message": "Request blocked by safety guardrails",
                "type": "permission_error",
                "code": "guardrails_denied"
            }
        });
    }
    serde_json::to_value(refusal.error.as_ref()).unwrap_or_default()
}

/// Streams `upstream` to the client in `format`, ending with `[DONE]`.
///
/// While the guardrail `scan` is in flight, nothing reaches the client; a
/// refusal is all it gets then. The task that reads the upstream also
/// records the turn when the stream ends, however it ends: finished, broken
/// off, refused, or abandoned by the client.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_response(
    turn: Turn,
    model: String,
    prompt_estimate: u64,
    upstream: ChunkStream,
    scan: Option<GuardrailScan>,
    guard: LlmCallGuard,
    mut format: impl StreamFormat,
    include_usage: bool,
) -> Response {
    let (events, event_rx) = tokio::sync::mpsc::channel(256);
    // From here the task below completes the monitor event.
    let llm_event_id = guard.into_event_id();

    let turn = std::sync::Arc::new(turn);
    let mut verdict = scan.map(|scan| {
        let turn = turn.clone();
        let llm_event_id = llm_event_id.clone();
        lr_types::spawn_traced(async move {
            // The scan goes with the verdict.
            let _abort_scan = AbortTaskOnDrop(scan.abort_handle());
            let scanned = scan.await;
            turn.verdict(scanned, &llm_event_id).await
        })
    });
    // Withdraws an approval popup nobody waits for any more.
    let withdraw = verdict
        .as_ref()
        .map(|verdict| AbortTaskOnDrop(verdict.abort_handle()));

    // The request's admission handoff lives until the metrics row is in.
    lr_types::spawn_traced(lr_router::AdmissionHandoff::hold_current(async move {
        let _withdraw = withdraw;
        let mut upstream = upstream;
        let mut tracker = StreamTracker::for_messages(&turn.chat_req.messages);
        let mut chunks = ClientChunks::new(include_usage);
        let client = events.clone();
        let mut outlet = Outlet {
            events,
            kept_back: verdict.is_some().then(Vec::new),
        };
        let mut refusal = None;

        loop {
            tokio::select! {
                // The client is gone: disconnected, or server Stop dropped
                // the response body via the kill-switch. Stop reading, so
                // that the provider stream is dropped and the upstream
                // connection closes, cancelling generation (local providers
                // like Ollama otherwise keep generating).
                _ = client.closed() => break,
                decided = decision(&mut verdict), if verdict.is_some() => {
                    verdict = None;
                    match decided {
                        Ok(()) => outlet.open().await,
                        // No point letting the model go on with an answer
                        // nobody will see.
                        Err(refused) => {
                            refusal = Some(refused);
                            break;
                        }
                    }
                }
                // Read past the finish reason: the upstream's usage often
                // follows it.
                chunk = upstream.next() => match chunk {
                    Some(Ok(chunk)) => {
                        tracker.observe(&chunk);
                        for chunk in chunks.push(chunk) {
                            outlet.send(format.chunk(chunk)).await;
                        }
                    }
                    Some(Err(error)) => {
                        tracing::error!("Error in streaming: {}", error);
                        let (failure, body) = super::monitor_helpers::stream_failure(error);
                        tracker.fail(failure);
                        if let Some(chunk) = chunks.release() {
                            outlet.send(format.chunk(chunk)).await;
                        }
                        outlet.send(Event::default().data(body.to_string())).await;
                        break;
                    }
                    None => break,
                },
            }
        }
        drop(upstream);

        // A fast answer can be complete before the guardrails have decided.
        if verdict.is_some() && refusal.is_none() {
            tokio::select! {
                _ = client.closed() => {}
                decided = decision(&mut verdict) => {
                    verdict = None;
                    match decided {
                        Ok(()) => outlet.open().await,
                        Err(refused) => refusal = Some(refused),
                    }
                }
            }
        }

        if let Some(refusal) = refusal {
            tracker.fail(CallFailure::from(&refusal));
            outlet
                .replace(Event::default().data(refusal_body(&refusal).to_string()))
                .await;
        } else if verdict.is_none() && !client.is_closed() {
            if let Some(chunk) = chunks.finish(&tracker) {
                outlet.send(format.chunk(chunk)).await;
            }
            if include_usage {
                outlet.send(format.usage(&tracker, prompt_estimate)).await;
            }
            outlet.send(Event::default().data("[DONE]")).await;
        }
        finalize_stream(
            turn.finalize_inputs(&llm_event_id, 0, true),
            &model,
            &tracker,
            prompt_estimate,
        )
        .await;
    }));

    Sse::new(tokio_stream::wrappers::ReceiverStream::new(event_rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// The verdict of a pending guardrail task; pending forever without one.
async fn decision(verdict: &mut Option<JoinHandle<ApiResult<()>>>) -> ApiResult<()> {
    match verdict {
        Some(task) => task.await.unwrap_or_else(|e| {
            Err(ApiErrorResponse::internal_error(format!(
                "Guardrail check failed: {}",
                e
            )))
        }),
        None => std::future::pending().await,
    }
}
