//! Memory compaction through the router.

use std::sync::Arc;

/// CompactionLlm implementation that uses the Router to call an LLM for summarization.
pub struct RouterCompactionLlm {
    pub router: Arc<lr_router::Router>,
}

#[async_trait::async_trait]
impl lr_memory::CompactionLlm for RouterCompactionLlm {
    async fn summarize(
        &self,
        model: &str,
        transcript: &str,
        thinking: bool,
    ) -> Result<lr_memory::compaction::CompactionResult, String> {
        use lr_providers::{ChatMessage, ChatMessageContent, CompletionRequest};

        let request = CompletionRequest {
            model: model.to_string(),
            messages: vec![
                ChatMessage {
                    annotations: None,
                    role: "system".to_string(),
                    content: ChatMessageContent::Text(
                        lr_memory::compaction::system_prompt().to_string(),
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
                ChatMessage {
                    annotations: None,
                    role: "user".to_string(),
                    content: ChatMessageContent::Text(transcript.to_string()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
            ],
            temperature: Some(0.0),
            max_tokens: Some(4096),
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
            reasoning_effort: if thinking {
                None
            } else {
                Some("none".to_string())
            },
            pre_computed_routing: None,
            native_messages: None,
            server_tools: None,
            documents: None,
        };

        // Serialize request for monitor event observability
        let request_body = serde_json::to_value(&request).ok();

        let (response, _) = self
            .router
            .complete("memory-service", request)
            .await
            .map_err(|e| format!("LLM compaction failed: {}", e))?;

        // Serialize response for monitor event observability
        let response_body = serde_json::to_value(&response).ok();

        let choice = response
            .choices
            .first()
            .ok_or_else(|| "Empty LLM response: no choices".to_string())?;

        let summary = choice.message.content.as_text();
        let reasoning_tokens = response
            .usage
            .completion_tokens_details
            .as_ref()
            .and_then(|d| d.reasoning_tokens.or(d.thinking_tokens));

        Ok(lr_memory::compaction::CompactionResult {
            summary,
            input_tokens: response.usage.prompt_tokens,
            output_tokens: response.usage.completion_tokens,
            reasoning_tokens,
            finish_reason: choice.finish_reason.clone(),
            request_body,
            response_body,
        })
    }
}
