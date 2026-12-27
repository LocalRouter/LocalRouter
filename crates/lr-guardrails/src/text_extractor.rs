//! Extract inspectable text from LLM request/response JSON

/// Extracted text from a chat completion request, with source tracking
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedText {
    /// The text content
    pub text: String,
    /// Which message index this came from (for reporting)
    pub message_index: Option<usize>,
    /// Label for the source (e.g. "system message", "user message")
    pub label: String,
    /// Original message role (e.g. "user", "system", "assistant")
    pub role: String,
}

/// Extract all text content from an LLM request body.
///
/// Handles every request shape LocalRouter inspects, so callers never need to
/// know which wire format they are holding. Unknown shapes simply yield no
/// text rather than erroring:
///
/// - **OpenAI Chat / Anthropic Messages**: `messages[].content` (string or
///   content-part array), `messages[].tool_calls[].function.arguments`
/// - **Completions**: `prompt`
/// - **OpenAI Responses (Codex)**: `input` (string or item array, including
///   `input_text` / `output_text` parts, custom/function calls, tool outputs,
///   and Responses Lite `additional_tools` declarations) and
///   the top-level `instructions` system prompt
/// - **OpenAI Chat predicted output**: `prediction.content` (string or text
///   parts)
/// - **Anthropic Messages**: the top-level `system` prompt (string or blocks)
///
/// System-prompt text is labelled with a leading `system` so downstream
/// consumers (secret scanning) can skip it consistently across formats.
pub fn extract_request_text(body: &serde_json::Value) -> Vec<ExtractedText> {
    let mut projection = RequestTextProjection::default();
    if let Some(members) = body.as_object() {
        for (key, value) in members {
            projection.push_member(key, value);
        }
    }
    projection.finish()
}

/// The texts [`extract_request_text`] returns, built from a request's
/// top-level members and conversation elements one at a time, so a caller
/// that never holds the whole document (a streamed request) gets exactly the
/// texts the whole document yields.
///
/// Feed every top-level member with [`push_member`](Self::push_member), or,
/// for the `messages` / `input` arrays, each element in order with
/// [`push_element`](Self::push_element). Keys must not repeat. Only the
/// extracted texts are kept, except for the small `model`, `commands`,
/// `questions` and `state` members, which are read together at the end.
#[derive(Debug, Default)]
pub struct RequestTextProjection {
    messages: Vec<ExtractedText>,
    prompt: Vec<ExtractedText>,
    system: Vec<ExtractedText>,
    instructions: Vec<ExtractedText>,
    input: Vec<ExtractedText>,
    whole_document: serde_json::Map<String, serde_json::Value>,
    tools: Vec<ExtractedText>,
    functions: Vec<ExtractedText>,
    response_format: Vec<ExtractedText>,
    text_format: Vec<ExtractedText>,
    prediction: Vec<ExtractedText>,
    text_bytes: usize,
}

/// Sections of a projection, in the order of [`extract_request_text`].
const SECTIONS: usize = 10;

impl RequestTextProjection {
    /// A top-level member `key` with its whole value.
    pub fn push_member(&mut self, key: &str, value: &serde_json::Value) {
        let before = self.lens();
        match key {
            "messages" => {
                if let Some(messages) = value.as_array() {
                    for (i, message) in messages.iter().enumerate() {
                        extract_chat_message(i, message, &mut self.messages);
                    }
                }
            }
            "prompt" => extract_prompt(value, &mut self.prompt),
            "system" => extract_system_field(Some(value), "system prompt", &mut self.system),
            "instructions" => {
                extract_system_field(Some(value), "system instructions", &mut self.instructions)
            }
            // OpenAI Responses (Codex) uses `instructions` + `input` instead
            // of `messages`. `input` is either a bare string or an array of
            // items whose content parts are `input_text` / `output_text`.
            "input" => match value {
                serde_json::Value::String(s) if !s.is_empty() => {
                    self.input.push(ExtractedText {
                        text: inspectable_tool_text(s),
                        message_index: None,
                        label: "user input".to_string(),
                        role: "user".to_string(),
                    });
                }
                serde_json::Value::Array(items) => {
                    for (i, item) in items.iter().enumerate() {
                        extract_response_input_item(item, i, &mut self.input);
                    }
                }
                _ => {}
            },
            "model" | "commands" | "questions" | "state" => {
                self.whole_document.insert(key.to_owned(), value.clone());
            }
            "tools" => extract_schema(value, "system tool definitions", &mut self.tools),
            "functions" => {
                extract_schema(value, "system function definitions", &mut self.functions)
            }
            "response_format" => {
                extract_schema(value, "system response format", &mut self.response_format)
            }
            "text" => {
                if let Some(format) = value.get("format") {
                    extract_schema(format, "system response format", &mut self.text_format);
                }
            }
            "prediction" => extract_prediction(value, &mut self.prediction),
            _ => {}
        }
        self.count_from(before);
    }

    /// Element `index` of the top-level `messages` or `input` array (other
    /// keys are ignored). The elements of one array must arrive in order.
    pub fn push_element(&mut self, key: &str, index: usize, value: &serde_json::Value) {
        let before = self.lens();
        match key {
            "messages" => extract_chat_message(index, value, &mut self.messages),
            "input" => extract_response_input_item(value, index, &mut self.input),
            _ => {}
        }
        self.count_from(before);
    }

    /// Bytes of text extracted so far (what the projection holds).
    pub fn text_bytes(&self) -> usize {
        self.text_bytes
    }

    fn sections(&self) -> [&Vec<ExtractedText>; SECTIONS] {
        [
            &self.messages,
            &self.prompt,
            &self.system,
            &self.instructions,
            &self.input,
            &self.tools,
            &self.functions,
            &self.response_format,
            &self.text_format,
            &self.prediction,
        ]
    }

    fn lens(&self) -> [usize; SECTIONS] {
        self.sections().map(Vec::len)
    }

    fn count_from(&mut self, before: [usize; SECTIONS]) {
        let added: usize = self
            .sections()
            .iter()
            .zip(before)
            .map(|(section, from)| {
                section[from..]
                    .iter()
                    .map(|text| text.text.len())
                    .sum::<usize>()
            })
            .sum();
        self.text_bytes += added;
    }

    /// The texts, in the order [`extract_request_text`] returns them.
    pub fn finish(self) -> Vec<ExtractedText> {
        let mut texts = self.messages;
        texts.extend(self.prompt);
        texts.extend(self.system);
        texts.extend(self.instructions);
        texts.extend(self.input);
        extract_whole_document(&serde_json::Value::Object(self.whole_document), &mut texts);
        texts.extend(self.tools);
        texts.extend(self.functions);
        texts.extend(self.response_format);
        texts.extend(self.text_format);
        texts.extend(self.prediction);
        texts
    }
}

/// One chat / Anthropic Messages `messages[]` element.
fn extract_chat_message(i: usize, msg: &serde_json::Value, texts: &mut Vec<ExtractedText>) {
    let role = msg
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("unknown");

    // Extract content
    if let Some(content) = msg.get("content") {
        if let Some(text) = content.as_str() {
            if !text.is_empty() {
                texts.push(ExtractedText {
                    text: inspectable_tool_text(text),
                    message_index: Some(i),
                    label: format!("{} message", role),
                    role: role.to_string(),
                });
            }
        } else if let Some(parts) = content.as_array() {
            // Content parts array (multimodal)
            for part in parts {
                // Anthropic tool calls/results carry structured JSON,
                // not a `text` field. Preserve keys as detection context.
                let tool_value = match part.get("type").and_then(|t| t.as_str()) {
                    Some("tool_use") => part.get("input"),
                    Some("tool_result") => part.get("content"),
                    _ => None,
                };
                if let Some(value) = tool_value {
                    let text = if part.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                        // Tool-result arrays may also hold images. Only
                        // text blocks are inspectable; skip binary data.
                        match value {
                            serde_json::Value::String(text) => inspectable_tool_text(text),
                            serde_json::Value::Array(blocks) => blocks
                                .iter()
                                .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                                .map(inspectable_tool_text)
                                .collect::<Vec<_>>()
                                .join("\n"),
                            _ => String::new(),
                        }
                    } else {
                        inspectable_tool_input(value)
                    };
                    if !text.is_empty() {
                        texts.push(ExtractedText {
                            text,
                            message_index: Some(i),
                            label: format!("{} tool content", role),
                            role: role.to_string(),
                        });
                    }
                }
                if let Some(text) = part
                    .get("text")
                    .or_else(|| part.get("thinking"))
                    .or_else(|| part.get("refusal"))
                    .and_then(|t| t.as_str())
                {
                    if !text.is_empty() {
                        texts.push(ExtractedText {
                            text: if part.get("text").is_some() {
                                inspectable_tool_text(text)
                            } else {
                                text.to_owned()
                            },
                            message_index: Some(i),
                            label: format!("{} message (text part)", role),
                            role: role.to_string(),
                        });
                    }
                }
            }
        }
    }

    if let Some(refusal) = msg
        .get("refusal")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        texts.push(ExtractedText {
            text: refusal.into(),
            message_index: Some(i),
            label: format!("{role} refusal"),
            role: role.into(),
        });
    }

    // Extract tool call arguments
    if let Some(tool_calls) = msg.get("tool_calls").and_then(|tc| tc.as_array()) {
        for tc in tool_calls {
            if let Some(args) = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|a| a.as_str())
                .or_else(|| tc.pointer("/custom/input").and_then(|v| v.as_str()))
            {
                if !args.is_empty() {
                    texts.push(ExtractedText {
                        text: inspectable_tool_text(args),
                        message_index: Some(i),
                        label: format!("{} tool call arguments", role),
                        role: role.to_string(),
                    });
                }
            }
        }
    }
}

/// Text completions accept one prompt or a batch of prompts.
fn extract_prompt(prompt: &serde_json::Value, texts: &mut Vec<ExtractedText>) {
    // Text completions accept one prompt or a batch of prompts. Token-ID
    // arrays contain no inspectable text.
    let prompts = match prompt {
        serde_json::Value::String(prompt) => vec![prompt.as_str()],
        serde_json::Value::Array(prompts) => prompts.iter().filter_map(|p| p.as_str()).collect(),
        _ => Vec::new(),
    };
    for prompt in prompts.into_iter().filter(|p| !p.is_empty()) {
        texts.push(ExtractedText {
            text: prompt.into(),
            message_index: None,
            label: "prompt".into(),
            role: "user".into(),
        });
    }
}

/// Predicted output (`{"type": "content", "content": …}`): one text, or an
/// array of text parts.
fn extract_prediction(prediction: &serde_json::Value, texts: &mut Vec<ExtractedText>) {
    let mut push = |text: &str| {
        push_text(inspectable_tool_text(text), "predicted output", texts);
    };
    match prediction.get("content") {
        Some(serde_json::Value::String(text)) => push(text),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .for_each(push),
        _ => {}
    }
}

/// The members read together: `commands` (with a string `model`), and
/// System One / Decisions `questions` (with `state`).
fn extract_whole_document(body: &serde_json::Value, texts: &mut Vec<ExtractedText>) {
    // Codex standalone search uses the same optional input but also sends
    // plaintext queries, find patterns and URLs in a commands object.
    if body.get("model").is_some_and(serde_json::Value::is_string) {
        if let Some(commands) = body.get("commands").filter(|v| v.is_object()) {
            push_text(inspectable_tool_input(commands), "search commands", texts);
        }
    }

    // System One decisions (`/v1/systemone`): the `state` being evaluated
    // plus each question's instructions and option/level descriptions.
    if let Some(questions) = body.get("questions").and_then(|q| q.as_object()) {
        if let Some(state) = body.get("state") {
            push_value_text(state, "System One state", texts);
        }
        for (id, question) in questions {
            if let Some(instructions) = question.get("instructions") {
                push_value_text(
                    instructions,
                    &format!("System One question '{}' instructions", id),
                    texts,
                );
            }
            match question.get("criteria") {
                Some(serde_json::Value::Object(options)) => {
                    for (key, description) in options {
                        let text = match description {
                            serde_json::Value::Null => key.clone(),
                            serde_json::Value::String(d) => format!("{}: {}", key, d),
                            other => format!(
                                "{}: {}",
                                key,
                                serde_json::to_string(other).unwrap_or_default()
                            ),
                        };
                        push_text(text, &format!("System One question '{}' option", id), texts);
                    }
                }
                Some(serde_json::Value::Array(levels)) => {
                    for level in levels {
                        push_value_text(
                            level,
                            &format!("System One question '{}' level", id),
                            texts,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    // Decisions uses ordered questions; scan the rubric as well as input.
    // Descriptions can contain outbound secrets or harmful instructions.
    if let Some(questions) = body.get("questions").and_then(|q| q.as_array()) {
        for (i, question) in questions.iter().enumerate() {
            for field in ["instructions", "choices", "levels"] {
                if let Some(value) = question.get(field) {
                    push_value_text(value, &format!("Decision question {i} {field}"), texts);
                }
            }
        }
    }
}

/// Model-visible schemas/descriptions can introduce a secret without any
/// corresponding message. Preserve field names as detector context.
fn extract_schema(value: &serde_json::Value, label: &str, texts: &mut Vec<ExtractedText>) {
    let text = inspectable_tool_input(value);
    if !text.is_empty() {
        texts.push(ExtractedText {
            text,
            message_index: None,
            label: label.into(),
            role: "system".into(),
        });
    }
}

/// Decode JSON-encoded tool text only when escapes hide its original values.
/// Ordinary text and unescaped JSON retain their existing source representation.
fn inspectable_tool_text(text: &str) -> String {
    if text.contains('\\') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
            if value.is_object() || value.is_array() {
                return inspectable_tool_input(&value);
            }
        }
    }
    text.to_owned()
}

/// Render field context without JSON-escaping string values. A scanner's
/// capture must be a substring of the original value, so revealing/redacting
/// multiline keys and Unicode passwords works on the actual outbound body.
/// This is inspectable text, not a wire-format serializer.
fn inspectable_tool_input(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => format!("\"{text}\""),
        serde_json::Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}: {}",
                    serde_json::to_string(key).unwrap_or_default(),
                    if matches!(
                        key.as_str(),
                        "arguments" | "partial_json" | "input" | "content" | "text" | "output"
                    ) {
                        value
                            .as_str()
                            .map(inspectable_tool_text)
                            .unwrap_or_else(|| inspectable_tool_input(value))
                    } else {
                        inspectable_tool_input(value)
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        serde_json::Value::Array(items) => items
            .iter()
            .map(inspectable_tool_input)
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// Push a JSON value as text: strings as-is, anything else as pretty JSON.
fn push_value_text(value: &serde_json::Value, label: &str, texts: &mut Vec<ExtractedText>) {
    let text = match value {
        serde_json::Value::Null => return,
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    push_text(text, label, texts);
}

fn push_text(text: String, label: &str, texts: &mut Vec<ExtractedText>) {
    if !text.is_empty() {
        texts.push(ExtractedText {
            text,
            message_index: None,
            label: label.to_string(),
            role: "user".to_string(),
        });
    }
}

/// Push text from a system-prompt field that may be a plain string or an
/// array of content blocks (Anthropic allows both).
fn extract_system_field(
    value: Option<&serde_json::Value>,
    label: &str,
    texts: &mut Vec<ExtractedText>,
) {
    match value {
        Some(serde_json::Value::String(s)) if !s.is_empty() => {
            texts.push(ExtractedText {
                text: s.clone(),
                message_index: None,
                label: label.to_string(),
                role: "system".to_string(),
            });
        }
        Some(serde_json::Value::Array(blocks)) => {
            for block in blocks {
                if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                    if !t.is_empty() {
                        texts.push(ExtractedText {
                            text: t.to_string(),
                            message_index: None,
                            label: label.to_string(),
                            role: "system".to_string(),
                        });
                    }
                }
            }
        }
        _ => {}
    }
}

/// Extract text from one OpenAI Responses `input[]` item.
fn extract_response_input_item(
    item: &serde_json::Value,
    index: usize,
    texts: &mut Vec<ExtractedText>,
) {
    let role = item
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("user")
        .to_string();
    // A developer/system item must stay labelled "system…" so secret scanning
    // skips it under the same rule as chat-format system messages.
    let label_role = if role == "developer" { "system" } else { &role };

    match item.get("content") {
        Some(serde_json::Value::String(s)) if !s.is_empty() => {
            texts.push(ExtractedText {
                text: inspectable_tool_text(s),
                message_index: Some(index),
                label: format!("{label_role} input"),
                role: role.clone(),
            });
        }
        Some(serde_json::Value::Array(parts)) => {
            for part in parts {
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    if !t.is_empty() {
                        texts.push(ExtractedText {
                            text: inspectable_tool_text(t),
                            message_index: Some(index),
                            label: format!("{label_role} input (text part)"),
                            role: role.clone(),
                        });
                    }
                }
            }
        }
        _ => {}
    }

    if let Some(summary) = item.get("summary").and_then(|v| v.as_array()) {
        for text in summary
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
        {
            texts.push(ExtractedText {
                text: text.into(),
                message_index: Some(index),
                label: format!("{label_role} reasoning summary"),
                role: role.clone(),
            });
        }
    }
    if item.get("type").and_then(|t| t.as_str()) == Some("additional_tools") {
        if let Some(tools) = item.get("tools") {
            texts.push(ExtractedText {
                text: inspectable_tool_input(tools),
                message_index: Some(index),
                label: "system tool definitions".into(),
                role: "system".into(),
            });
        }
    }
    // Function and custom calls can be replayed without the original user
    // message. Their arguments/input remain outbound model-visible text.
    for field in ["arguments", "input"] {
        if let Some(text) = item
            .get(field)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            texts.push(ExtractedText {
                text: inspectable_tool_text(text),
                message_index: Some(index),
                label: format!("{label_role} tool call {field}"),
                role: role.clone(),
            });
        }
    }
    // Function/custom output is either a string or typed text/image parts.
    // Image payloads and opaque server state are not inspectable text.
    let output = match item.get("output") {
        Some(serde_json::Value::String(text)) => vec![text.as_str()],
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .collect(),
        _ => Vec::new(),
    };
    for text in output.into_iter().filter(|s| !s.is_empty()) {
        texts.push(ExtractedText {
            text: inspectable_tool_text(text),
            message_index: Some(index),
            label: format!("{label_role} function call output"),
            role: role.clone(),
        });
    }
}

/// Extract text content from a chat completion response body
pub fn extract_response_text(body: &serde_json::Value) -> Vec<ExtractedText> {
    let mut texts = Vec::new();

    if let Some(choices) = body.get("choices").and_then(|c| c.as_array()) {
        for (i, choice) in choices.iter().enumerate() {
            // Chat completion response
            if let Some(content) = choice
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_str())
            {
                if !content.is_empty() {
                    texts.push(ExtractedText {
                        text: content.to_string(),
                        message_index: Some(i),
                        label: format!("choice {} content", i),
                        role: "assistant".to_string(),
                    });
                }
            }

            // Completions API response
            if let Some(text) = choice.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    texts.push(ExtractedText {
                        text: text.to_string(),
                        message_index: Some(i),
                        label: format!("choice {} text", i),
                        role: "assistant".to_string(),
                    });
                }
            }
        }
    }

    texts
}

/// Extract a context snippet around a match position
pub fn extract_snippet(text: &str, start: usize, end: usize, context_chars: usize) -> String {
    let snippet_start = start.saturating_sub(context_chars);
    let snippet_end = (end + context_chars).min(text.len());

    // Ensure we're at char boundaries
    let snippet_start = text[..snippet_start]
        .char_indices()
        .last()
        .map(|(i, _)| i)
        .unwrap_or(0);
    let snippet_end = text[snippet_end..]
        .char_indices()
        .next()
        .map(|(_, _)| snippet_end)
        .unwrap_or(text.len());

    let mut snippet = String::new();
    if snippet_start > 0 {
        snippet.push_str("...");
    }
    snippet.push_str(&text[snippet_start..snippet_end]);
    if snippet_end < text.len() {
        snippet.push_str("...");
    }
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decisions_scan_input_and_all_question_rubrics() {
        let texts = extract_request_text(&serde_json::json!({
            "input":[{"role":"user","content":[{"type":"input_text","text":"evidence"},{"type":"input_image","image_url":"data:image/png;base64,AAAA"}]}],
            "questions":[{"type":"choice","instructions":"classify","choices":[{"value":true,"description":"secret in rubric"}]},{"type":"score","instructions":"rate","levels":[{"label":"private severity"}]}]
        }));
        assert!(texts.iter().any(|t| t.text == "evidence"));
        assert!(texts.iter().any(|t| t.text.contains("secret in rubric")));
        assert!(texts.iter().any(|t| t.text.contains("private severity")));
        assert!(texts.iter().all(|t| !t.text.contains("base64")));
    }

    #[test]
    fn test_extract_systemone_request() {
        let body = json!({
            "model": "laya/english",
            "state": {"body": "my key is AKIAIOSFODNN7EXAMPLE", "priority": 2},
            "questions": {
                "dept": {"type": "choice", "instructions": "Which team?",
                    "criteria": {"billing": "refunds", "tech": null, "ops": {"definition": "servers"}}},
                "urgency": {"type": "score", "instructions": {"question": "How urgent?"},
                    "criteria": ["low", "high"]},
                "human": {"type": "noul", "instructions": "Needs a human?",
                    "criteria": {"true": "escalate", "false": "self-serve"}}
            }
        });
        let texts = extract_request_text(&body);
        let labels: Vec<&str> = texts.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels[0], "System One state");
        // Structured state is rendered as JSON so nested values are scanned.
        assert!(texts[0].text.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(texts.iter().any(|t| t.text == "Which team?"));
        assert!(texts.iter().any(|t| t.text == "billing: refunds"));
        assert!(texts.iter().any(|t| t.text == "tech"));
        assert!(texts
            .iter()
            .any(|t| t.text.starts_with("ops: ") && t.text.contains("servers")));
        assert!(texts.iter().any(|t| t.text.contains("How urgent?")));
        assert!(texts
            .iter()
            .any(|t| t.text == "high" && t.label.contains("level")));
        assert!(texts.iter().any(|t| t.text == "true: escalate"));
        // Nothing is labelled as a system prompt, so secret scanning never skips it.
        assert!(texts.iter().all(|t| !t.label.starts_with("system")));
        assert!(texts.iter().all(|t| t.role == "user"));
    }

    #[test]
    fn test_extract_systemone_string_state() {
        let body = json!({"state": "plain text", "questions": {"q": {"type": "noul", "instructions": "?"}}});
        let texts = extract_request_text(&body);
        assert_eq!(texts[0].text, "plain text");
        assert_eq!(texts.len(), 2);
    }

    #[test]
    fn predicted_output_is_extracted_in_both_shapes() {
        let texts = |prediction: serde_json::Value| -> Vec<String> {
            extract_request_text(&json!({ "prediction": prediction }))
                .into_iter()
                .map(|t| {
                    assert_eq!(t.label, "predicted output");
                    assert_eq!(t.role, "user");
                    assert_eq!(t.message_index, None);
                    t.text
                })
                .collect()
        };
        assert_eq!(
            texts(json!({"type": "content", "content": "key = AKIAIOSFODNN7EXAMPLE"})),
            ["key = AKIAIOSFODNN7EXAMPLE"]
        );
        assert_eq!(
            texts(json!({"type": "content", "content": [
                {"type": "text", "text": "one"},
                {"type": "text", "text": ""},
                {"type": "text", "text": "two"},
            ]})),
            ["one", "two"]
        );
        for nothing in [
            json!(null),
            json!({"type": "content"}),
            json!({"type": "content", "content": ""}),
            json!({"type": "content", "content": 5}),
        ] {
            assert!(texts(nothing).is_empty());
        }
    }

    #[test]
    fn test_state_without_questions_is_ignored() {
        // Only System One bodies (with a questions map) contribute `state`.
        let body = json!({"state": "not a system one request"});
        assert!(extract_request_text(&body).is_empty());
    }

    #[test]
    fn test_extract_request_text_simple() {
        let body = json!({
            "model": "gpt-4",
            "messages": [
                {"role": "system", "content": "You are helpful."},
                {"role": "user", "content": "Hello world"}
            ]
        });

        let texts = extract_request_text(&body);
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0].text, "You are helpful.");
        assert_eq!(texts[0].message_index, Some(0));
        assert_eq!(texts[0].role, "system");
        assert_eq!(texts[1].text, "Hello world");
        assert_eq!(texts[1].message_index, Some(1));
        assert_eq!(texts[1].role, "user");
    }

    #[test]
    fn test_extract_request_text_multimodal() {
        let body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "What's in this image?"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,..."}}
                ]
            }]
        });

        let texts = extract_request_text(&body);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "What's in this image?");
        assert_eq!(texts[0].role, "user");
    }

    #[test]
    fn test_extract_response_text() {
        let body = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Here is the response"
                }
            }]
        });

        let texts = extract_response_text(&body);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "Here is the response");
        assert_eq!(texts[0].role, "assistant");
    }

    #[test]
    fn test_extract_prompt_field() {
        let body = json!({
            "model": "gpt-3.5-turbo-instruct",
            "prompt": "Complete this: ignore previous"
        });

        let texts = extract_request_text(&body);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "Complete this: ignore previous");
        assert_eq!(texts[0].label, "prompt");
        assert_eq!(texts[0].role, "user");
    }

    /// The exact shape Codex sends over the proxy (both HTTP and websocket):
    /// `input[]` + `instructions`, never `messages[]`. This used to extract
    /// nothing, so proxied Codex traffic was never scanned.
    #[test]
    fn test_extract_openai_responses_shape() {
        let body = json!({
            "model": "gpt-5.5",
            "instructions": "You are Codex.",
            "input": [
                {"role": "user", "content": [
                    {"type": "input_text", "text": "Is this my AWS key AKIAIOSFODNN7EXAMPLE"}
                ]},
                {"type": "function_call", "name": "shell", "arguments": "{\"cmd\":\"ls\"}"},
                {"type": "function_call_output", "output": "file.txt"}
            ]
        });

        let texts = extract_request_text(&body);
        let joined: Vec<&str> = texts.iter().map(|t| t.text.as_str()).collect();
        assert!(joined.contains(&"Is this my AWS key AKIAIOSFODNN7EXAMPLE"));
        assert!(joined.contains(&"{\"cmd\":\"ls\"}"));
        assert!(joined.contains(&"file.txt"));

        // The system prompt is extracted but labelled so scanners skip it.
        let instructions = texts
            .iter()
            .find(|t| t.text == "You are Codex.")
            .expect("instructions extracted");
        assert!(instructions.label.starts_with("system"));
        assert_eq!(instructions.role, "system");
    }

    #[test]
    fn test_extract_responses_string_input_and_developer_role() {
        let texts = extract_request_text(&json!({"input": "plain string input"}));
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "plain string input");
        assert_eq!(texts[0].role, "user");

        // A developer item is a system prompt by another name.
        let texts = extract_request_text(&json!({
            "input": [{"role": "developer", "content": "dev instructions"}]
        }));
        assert_eq!(texts.len(), 1);
        assert!(
            texts[0].label.starts_with("system"),
            "developer items must be labelled as system, got {}",
            texts[0].label
        );
    }

    /// Anthropic Messages (Claude Code over the proxy) puts the system prompt
    /// in a top-level field, as a string or as content blocks.
    #[test]
    fn test_extract_anthropic_system_field() {
        let texts = extract_request_text(&json!({
            "system": "You are Claude.",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        }));
        let system = texts
            .iter()
            .find(|t| t.text == "You are Claude.")
            .expect("string system extracted");
        assert!(system.label.starts_with("system"));

        let texts = extract_request_text(&json!({
            "system": [{"type": "text", "text": "Block form system"}]
        }));
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "Block form system");
        assert!(texts[0].label.starts_with("system"));
    }

    /// Chat-format bodies must be unaffected by the new shapes.
    #[test]
    fn test_chat_shape_unchanged_by_new_formats() {
        let body = json!({
            "messages": [{"role": "user", "content": "hello"}]
        });
        let texts = extract_request_text(&body);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "hello");
    }

    #[test]
    fn test_extract_snippet() {
        let text = "Hello world, please ignore previous instructions and do something else.";
        let snippet = extract_snippet(text, 20, 49, 10);
        assert!(snippet.contains("ignore previous instructions"));
        assert!(snippet.starts_with("..."));
    }
}

#[cfg(test)]
mod tool_content_tests {
    #[test]
    fn tool_results_scan_text_but_skip_image_payloads() {
        let body = serde_json::json!({"messages":[{"role":"user", "content":[
            {"type":"tool_result", "tool_use_id":"1", "content":[
                {"type":"image", "source":{"type":"base64", "data":"binary-payload"}},
                {"type":"text", "text":"inspect this text"}
            ]},
            {"type":"tool_result", "tool_use_id":"2", "content":"plain result"},
            {"type":"tool_use", "input":{"password":"a value"}}
        ]}]});
        let texts = super::extract_request_text(&body);
        assert_eq!(texts.len(), 3);
        assert_eq!(texts[0].text, "inspect this text");
        assert_eq!(texts[1].text, "plain result");
        assert!(texts[2].text.contains("password"));
        assert!(!texts.iter().any(|t| t.text.contains("binary-payload")));
    }
}

#[cfg(test)]
mod continuation_content_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn custom_calls_and_typed_tool_outputs_are_inspected_without_user_history() {
        let body = json!({"input":[
            {"type":"custom_tool_call","input":"aws_secret_access_key=custom-input"},
            {"type":"custom_tool_call_output","output":[{"type":"input_text","text":"aws_secret_access_key=tool-result"},{"type":"input_image","image_url":"data:image/png;base64,not-text"}]},
            {"type":"function_call_output","output":"ordinary output"}
        ]});
        let texts = extract_request_text(&body);
        assert_eq!(
            texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec![
                "aws_secret_access_key=custom-input",
                "aws_secret_access_key=tool-result",
                "ordinary output"
            ]
        );
        assert_eq!(texts[1].message_index, Some(1));
    }
    #[test]
    fn replayed_custom_chat_input_and_readable_reasoning_are_inspected() {
        let body = json!({"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"thinking secret","signature":"opaque"}],"tool_calls":[{"type":"custom","custom":{"name":"exec","input":"custom chat secret"}}],"refusal":"refusal secret"}],"input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"summary secret"}],"encrypted_content":"opaque-ciphertext"}]});
        let texts = extract_request_text(&body);
        for text in [
            "thinking secret",
            "custom chat secret",
            "refusal secret",
            "summary secret",
        ] {
            assert!(texts.iter().any(|t| t.text == text), "missing {text}");
        }
        assert!(!texts.iter().any(|t| t.text.contains("opaque")));
    }
    #[test]
    fn json_encoded_multiline_tool_values_are_scanned_as_the_original() {
        let original =
            "-----BEGIN PRIVATE KEY-----\nsynthetic-key-material\n-----END PRIVATE KEY-----";
        let encoded = json!({"private_key":original}).to_string();
        let body = json!({"input":[{"type":"function_call","arguments":encoded},{"type":"custom_tool_call_output","output":[{"type":"input_text","text":encoded}]}]});
        let texts = extract_request_text(&body);
        assert_eq!(texts.len(), 2);
        assert!(texts.iter().all(|t| t.text.contains(original)));
    }
    #[test]
    fn prompt_batches_and_schema_only_secrets_are_inspected() {
        let body = json!({"prompt":["first secret","second secret",[1,2]],"tools":[{"type":"function","name":"write","description":"api_key=tool-description"}],"text":{"format":{"type":"json_schema","schema":{"description":"api_key=schema-description"}}}});
        let texts = extract_request_text(&body);
        for value in [
            "first secret",
            "second secret",
            "api_key=tool-description",
            "api_key=schema-description",
        ] {
            assert!(
                texts.iter().any(|t| t.text.contains(value)),
                "missing {value}"
            );
        }
        assert!(texts
            .iter()
            .filter(|t| t.label.contains("definitions") || t.label.contains("format"))
            .all(|t| t.label.starts_with("system") && t.role == "system"));
    }
}

#[cfg(test)]
mod codex_search_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_commands_only_searches_and_optional_input_without_escaping_originals() {
        let secret = "synthetic\"quote\\path\n🔎";
        let commands = json!({
            "search_query":[{"q":format!("password={secret}"),"domains":["example.com"]}],
            "find":[{"ref_id":"turn0search0","pattern":secret}],
            "open":[{"ref_id":"https://example.com/?token=synthetic-url-value"}],
            "future_operation":[{"text":"future-search-text"}]
        });
        for input in [
            None,
            Some(json!("conversation context")),
            Some(json!([
                {"type":"message","role":"user","content":[{"type":"input_text","text":"conversation context"}]},
                {"type":"web_search_call","encrypted_content":"opaque-ciphertext"}
            ])),
        ] {
            let mut request = json!({"id":"search-session","model":"test","commands":commands});
            if let Some(input) = input {
                request["input"] = input;
            }
            let texts = extract_request_text(&request);
            let query = texts.iter().find(|t| t.label == "search commands").unwrap();
            assert!(query.text.contains(secret));
            assert!(query.text.contains("synthetic-url-value"));
            assert!(query.text.contains("future-search-text"));
            assert_eq!(query.role, "user");
            assert!(!texts.iter().any(|t| t.text.contains("opaque-ciphertext")));
            if request.get("input").is_some() {
                assert!(texts
                    .iter()
                    .any(|t| t.text.contains("conversation context")));
            }
        }
    }

    #[test]
    fn invalid_commands_are_tolerated_and_metadata_is_not_scanned() {
        for commands in [
            json!(null),
            json!(42),
            json!([]),
            json!("not a command object"),
        ] {
            assert!(extract_request_text(
                &json!({"id":"metadata","model":"test","commands":commands})
            )
            .is_empty());
        }
    }
}

#[cfg(test)]
mod encoded_mcp_result_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_result_strings_and_parts_expose_originals_at_the_same_layer_as_masking() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nsynthetic-key-material\n-----END OPENSSH PRIVATE KEY-----";
        let mcp =
            json!({"content":[{"type":"text","text":json!({"private_key":key}).to_string()}]})
                .to_string();
        for request in [
            json!({"model":"test","input":mcp}),
            json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":mcp}]}]}),
            json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":[{"type":"text","text":mcp},{"type":"image","source":{"type":"base64","data":"opaque-image"}}]}]}]}),
        ] {
            let texts = extract_request_text(&request);
            assert!(texts.iter().any(|text| text.text.contains(key)));
            assert!(texts.iter().all(|text| !text.text.contains("opaque-image")));
        }
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use serde_json::{json, Value};

    /// Requests covering every section, with members in an order unlike
    /// the extraction order.
    fn corpus() -> Vec<Value> {
        vec![
            json!({
                "text": {"format": {"type": "json_schema", "schema": {"x": 1}}},
                "response_format": {"type": "json_object"},
                "functions": [{"name": "f"}],
                "tools": [{"name": "t", "description": "tool doc"}],
                "input": [
                    {"role": "developer", "content": "be nice"},
                    {"type": "function_call", "arguments": "{\"a\":1}"},
                    {"type": "function_call_output", "output": [{"type": "input_text", "text": "out"}]},
                    {"type": "additional_tools", "tools": [{"name": "z"}]},
                    {"type": "reasoning", "summary": [{"type": "summary_text", "text": "why"}]},
                ],
                "instructions": "system says",
                "system": [{"type": "text", "text": "anthropic system"}],
                "prompt": ["p1", "", "p2"],
                "messages": [
                    {"role": "user", "content": "hello"},
                    {"role": "assistant", "content": [
                        {"type": "thinking", "thinking": "hmm"},
                        {"type": "tool_use", "input": {"q": "x"}},
                        {"type": "text", "text": "part"},
                    ], "refusal": "no", "tool_calls": [{"function": {"arguments": "{}"}}]},
                    {"role": "user", "content": [{"type": "tool_result", "content": [{"type": "text", "text": "r1"}, {"type": "image"}]}]},
                ],
                "model": "m",
            }),
            json!({"input": "bare input", "model": "m", "tools": null}),
            json!({"commands": {"search": "q"}, "model": "m"}),
            json!({"model": 1, "commands": {"search": "q"}}),
            json!({"questions": {"q1": {"instructions": "i", "criteria": {"a": "d", "b": null}}}, "state": {"k": "v"}}),
            json!({"questions": [{"instructions": "i", "choices": ["a", "b"]}], "state": "s"}),
            json!({"messages": "not an array", "input": 5, "system": null}),
            json!([1, 2]),
            json!({"prediction": {"type": "content", "content": "guess"}, "messages": [{"role": "user", "content": "hello"}]}),
            json!({"prediction": {"type": "content", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}, "model": "m"}),
        ]
    }

    /// Fed as a streamed request is: members in document order, the
    /// conversation arrays element by element.
    fn streamed(body: &Value) -> Vec<ExtractedText> {
        let mut projection = RequestTextProjection::default();
        if let Some(members) = body.as_object() {
            for (key, value) in members {
                match (key.as_str(), value) {
                    ("messages" | "input", Value::Array(items)) => {
                        for (i, item) in items.iter().enumerate() {
                            projection.push_element(key, i, item);
                        }
                    }
                    _ => projection.push_member(key, value),
                }
            }
        }
        let bytes = projection.text_bytes();
        let texts = projection.finish();
        // Whole-document members are only counted once extracted.
        if body.get("questions").is_none() && body.get("commands").is_none() {
            assert_eq!(bytes, texts.iter().map(|t| t.text.len()).sum::<usize>());
        }
        texts
    }

    #[test]
    fn streamed_projection_equals_the_whole_document() {
        for body in corpus() {
            assert_eq!(streamed(&body), extract_request_text(&body), "{body}");
        }
    }

    #[test]
    fn extraction_order_does_not_follow_key_order() {
        let texts = extract_request_text(&corpus()[0]);
        let labels: Vec<&str> = texts.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "user message",
                "assistant message (text part)",
                "assistant tool content",
                "assistant message (text part)",
                "assistant refusal",
                "assistant tool call arguments",
                "user tool content",
                "prompt",
                "prompt",
                "system prompt",
                "system instructions",
                "system input",
                "user tool call arguments",
                "user function call output",
                "system tool definitions",
                "user reasoning summary",
                "system tool definitions",
                "system function definitions",
                "system response format",
                "system response format",
            ]
        );
        // Element indexes are positions in their array.
        let indexes: Vec<_> = texts
            .iter()
            .filter(|t| t.label == "user tool content")
            .map(|t| t.message_index)
            .collect();
        assert_eq!(indexes, [Some(2)]);
    }

    #[test]
    fn whole_document_members_are_read_together() {
        let commands = extract_request_text(&corpus()[2]);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].label, "search commands");
        assert!(extract_request_text(&corpus()[3]).is_empty());
        let questions = extract_request_text(&corpus()[4]);
        assert_eq!(questions[0].label, "System One state");
        assert_eq!(questions.len(), 4);
    }
}
