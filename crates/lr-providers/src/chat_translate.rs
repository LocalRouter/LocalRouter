//! Translation of OpenAI-shaped chat requests and streams, shared by the
//! providers that speak a wire format of their own.
//!
//! What a provider cannot take is refused with an error, never left out: an
//! answer that ignores an image or an output format looks like a real one.

use super::{
    ChatMessage, ChatMessageContent, CompletionChunk, CompletionRequest, ContentPart, ImageUrl,
    ResponseFormat,
};
use futures::stream::{Stream, StreamExt};
use lr_types::{AppError, AppResult};
use serde_json::Value;

/// Where the bytes of an image are.
#[derive(Debug, PartialEq)]
pub(crate) enum ImageSource<'a> {
    /// In the request itself, as a base64 `data:` URL.
    Inline { media_type: String, data: &'a str },
    /// At an `http(s)` address.
    Remote(&'a str),
}

impl<'a> ImageSource<'a> {
    pub(crate) fn of(image: &'a ImageUrl) -> AppResult<Self> {
        let url = image.url.trim();
        let has_scheme = |scheme: &str| {
            url.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        };
        if has_scheme("https://") || has_scheme("http://") {
            return Ok(Self::Remote(url));
        }
        let invalid = || {
            AppError::InvalidParams(
                "image_url must be an http(s) URL or a base64 data: URL with an image type".into(),
            )
        };
        if !has_scheme("data:") {
            return Err(invalid());
        }
        let (head, data) = url["data:".len()..].split_once(',').ok_or_else(invalid)?;
        let mut parameters = head.split(';');
        let media_type = match parameters
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            // A common misspelling that most providers refuse.
            "image/jpg" => "image/jpeg".to_string(),
            media_type => media_type.to_string(),
        };
        let base64 = parameters.any(|p| p.trim().eq_ignore_ascii_case("base64"));
        if !base64 || !media_type.starts_with("image/") || data.is_empty() {
            return Err(invalid());
        }
        Ok(Self::Inline { media_type, data })
    }

    /// The image bytes, for a provider that takes no addresses. LocalRouter
    /// does not fetch addresses out of requests itself.
    pub(crate) fn inline(self, provider: &str) -> AppResult<(String, &'a str)> {
        match self {
            Self::Inline { media_type, data } => Ok((media_type, data)),
            Self::Remote(_) => Err(AppError::UnsupportedInput(format!(
                "{provider} does not take images by URL; send the image as a base64 data: URL"
            ))),
        }
    }
}

/// The text of a message in a role that can only carry text there.
pub(crate) fn text_only(message: &ChatMessage, provider: &str) -> AppResult<String> {
    if message.content.has_images() {
        return Err(AppError::UnsupportedInput(format!(
            "{provider} does not take images in {} messages",
            message.role
        )));
    }
    Ok(message.content.as_text())
}

/// A piece of a message, in the order the client sent them.
pub(crate) enum Piece<'a> {
    Text(&'a str),
    Image(ImageSource<'a>),
}

/// The text and image parts of `content`. Empty texts are left out. Files
/// are replaced by their text before a request gets to a provider.
pub(crate) fn pieces(content: &ChatMessageContent) -> AppResult<Vec<Piece<'_>>> {
    let mut pieces = Vec::new();
    match content {
        ChatMessageContent::Text(text) => pieces.push(Piece::Text(text)),
        ChatMessageContent::Parts(parts) => {
            for part in parts {
                match part {
                    ContentPart::Text { text } => pieces.push(Piece::Text(text)),
                    ContentPart::ImageUrl { image_url } => {
                        pieces.push(Piece::Image(ImageSource::of(image_url)?))
                    }
                    ContentPart::File { .. } => {}
                }
            }
        }
    }
    pieces.retain(|piece| !matches!(piece, Piece::Text("")));
    Ok(pieces)
}

pub(crate) fn is_system(message: &ChatMessage) -> bool {
    matches!(message.role.as_str(), "system" | "developer")
}

/// All system and developer messages as one text, in order, for a provider
/// with a single system field.
pub(crate) fn system_text(messages: &[ChatMessage], provider: &str) -> AppResult<Option<String>> {
    let mut texts = Vec::new();
    for message in messages.iter().filter(|message| is_system(message)) {
        let text = text_only(message, provider)?;
        if !text.trim().is_empty() {
            texts.push(text);
        }
    }
    Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
}

/// The system text with an instruction after it.
pub(crate) fn with_instruction(system: Option<String>, instruction: &str) -> String {
    match system {
        Some(system) => format!("{system}\n\n{instruction}"),
        None => instruction.to_string(),
    }
}

/// The messages with an instruction added to the system message, for a
/// provider that takes system messages in the list.
pub(crate) fn add_instruction(messages: &mut Vec<ChatMessage>, instruction: &str) {
    if let Some(system) = messages.first_mut().filter(|message| is_system(message)) {
        if let ChatMessageContent::Text(text) = &mut system.content {
            *text = with_instruction(
                Some(std::mem::take(text)).filter(|text| !text.is_empty()),
                instruction,
            );
            return;
        }
    }
    messages.insert(
        0,
        ChatMessage {
            role: "system".to_string(),
            content: ChatMessageContent::Text(instruction.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            annotations: None,
        },
    );
}

/// The JSON output a `response_format` asks for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum JsonOutput<'a> {
    Object,
    Schema(&'a Value),
}

impl<'a> JsonOutput<'a> {
    /// `None` when plain text is asked for.
    pub(crate) fn of(format: Option<&'a ResponseFormat>) -> Option<Self> {
        match format? {
            ResponseFormat::JsonSchema { schema, .. } if schema.is_object() => {
                Some(Self::Schema(schema))
            }
            ResponseFormat::JsonSchema { .. } => Some(Self::Object),
            ResponseFormat::JsonObject { format_type } => {
                (format_type != "text").then_some(Self::Object)
            }
        }
    }

    /// The request in words, for a model or a server without a setting for
    /// it. It leaves room for tool calls before the answer.
    pub(crate) fn instruction(self) -> String {
        const FORM: &str = "and nothing else: no explanation and no Markdown code fence";
        match self {
            Self::Object => format!("Your final answer must be one valid JSON object {FORM}."),
            Self::Schema(schema) => format!(
                "Your final answer must be one valid JSON value that conforms to the JSON Schema \
                 below, {FORM}.\n\n{schema}"
            ),
        }
    }

    /// OpenAI's `response_format`.
    pub(crate) fn openai(self) -> Value {
        match self {
            Self::Object => serde_json::json!({ "type": "json_object" }),
            Self::Schema(schema) => serde_json::json!({
                "type": "json_schema",
                "json_schema": { "name": "response", "strict": true, "schema": schema },
            }),
        }
    }
}

/// The JSON output of a request in the form of `setting`, unless the request
/// also offers tools: a constrained answer cannot be a tool call, so servers
/// refuse the two together or never call a tool. The messages say it in words
/// then.
pub(crate) fn json_setting(
    request: &mut CompletionRequest,
    setting: fn(JsonOutput<'_>) -> Value,
) -> Option<Value> {
    if offers_tools(request) {
        ask_for_json(request);
        return None;
    }
    JsonOutput::of(request.response_format.as_ref()).map(setting)
}

/// Say in the messages what JSON output the request wants, if any.
pub(crate) fn ask_for_json(request: &mut CompletionRequest) {
    if let Some(output) = JsonOutput::of(request.response_format.as_ref()) {
        add_instruction(&mut request.messages, &output.instruction());
    }
}

/// Whether the model may call a tool in its answer.
pub(crate) fn offers_tools(request: &CompletionRequest) -> bool {
    request
        .tools
        .as_ref()
        .is_some_and(|tools| !tools.is_empty())
        && !request
            .tool_choice
            .as_ref()
            .is_some_and(super::ToolChoice::is_none_mode)
}

/// The finish reason of an answer that ended by itself is `tool_calls` when
/// it called any.
pub(crate) fn finish_reason(reason: &'static str, called_tools: bool) -> &'static str {
    if reason == "stop" && called_tools {
        "tool_calls"
    } else {
        reason
    }
}

/// Turns the lines of a provider's stream into chunks.
pub(crate) trait StreamParser: Send + 'static {
    fn line(&mut self, line: &str) -> Vec<AppResult<CompletionChunk>>;

    /// The upstream closed the stream.
    fn end(&mut self) -> Option<AppError> {
        None
    }
}

/// The chunks `parser` makes of a stream of lines. The stream ends at the
/// first error, and lets go of the connection then.
pub(crate) fn parse_lines<S, P>(
    lines: S,
    parser: P,
) -> impl Stream<Item = AppResult<CompletionChunk>> + Send + 'static
where
    S: Stream<Item = Result<Vec<String>, reqwest::Error>> + Send + 'static,
    P: StreamParser,
{
    futures::stream::unfold(Some((Box::pin(lines), parser)), |state| async move {
        let (mut lines, mut parser) = state?;
        let mut chunks = Vec::new();
        let mut open = true;
        match lines.next().await {
            Some(Ok(lines)) => {
                for line in lines {
                    chunks.extend(parser.line(&line));
                }
            }
            Some(Err(e)) => chunks.push(Err(AppError::Provider(
                crate::http_client::format_stream_error(&e),
            ))),
            None => {
                open = false;
                chunks.extend(parser.end().map(Err));
            }
        }
        if let Some(error) = chunks.iter().position(Result::is_err) {
            open = false;
            chunks.truncate(error + 1);
        }
        Some((
            futures::stream::iter(chunks),
            open.then_some((lines, parser)),
        ))
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(url: &str) -> ImageUrl {
        ImageUrl {
            url: url.into(),
            detail: None,
        }
    }

    fn message(role: &str, content: Value) -> ChatMessage {
        serde_json::from_value(serde_json::json!({ "role": role, "content": content })).unwrap()
    }

    #[test]
    fn an_image_is_inline_or_at_an_address() {
        assert_eq!(
            ImageSource::of(&image("data:image/PNG;charset=x;base64,AAAA")).unwrap(),
            ImageSource::Inline {
                media_type: "image/png".into(),
                data: "AAAA"
            }
        );
        assert_eq!(
            ImageSource::of(&image("data:image/jpg;base64,AAAA")).unwrap(),
            ImageSource::Inline {
                media_type: "image/jpeg".into(),
                data: "AAAA"
            }
        );
        let remote = image("HTTPS://example.com/a.png");
        let remote = ImageSource::of(&remote).unwrap();
        assert_eq!(remote, ImageSource::Remote("HTTPS://example.com/a.png"));
        assert!(matches!(
            remote.inline("Gemini"),
            Err(AppError::UnsupportedInput(message)) if message.contains("Gemini")
        ));
    }

    #[test]
    fn an_unreadable_image_is_refused() {
        for url in [
            "data:image/svg+xml,%3Csvg%3E",
            "data:text/plain;base64,AAAA",
            "data:image/png;base64,",
            "data:image/png;base64",
            "file:///etc/passwd",
            "iVBORw0KGgo=",
            "",
        ] {
            assert!(
                matches!(
                    ImageSource::of(&image(url)),
                    Err(AppError::InvalidParams(_))
                ),
                "{url}"
            );
        }
    }

    #[test]
    fn system_texts_are_joined_in_order() {
        let messages = [
            message("system", "A".into()),
            message("user", "hi".into()),
            message("system", " ".into()),
            message("developer", "B".into()),
        ];
        assert_eq!(
            system_text(&messages, "X").unwrap().as_deref(),
            Some("A\n\nB")
        );
        assert_eq!(system_text(&messages[1..3], "X").unwrap(), None);
    }

    #[test]
    fn an_instruction_goes_into_the_system_message() {
        let mut messages = vec![message("system", "A".into()), message("user", "hi".into())];
        add_instruction(&mut messages, "B");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content.as_text(), "A\n\nB");

        let mut messages = vec![message("user", "hi".into())];
        add_instruction(&mut messages, "B");
        assert_eq!(messages[0].role, "system");
        assert_eq!(messages[0].content.as_text(), "B");
    }

    struct FailsOn(&'static str);

    impl StreamParser for FailsOn {
        fn line(&mut self, line: &str) -> Vec<AppResult<CompletionChunk>> {
            if line == self.0 {
                vec![Err(AppError::RateLimitExceeded)]
            } else {
                Vec::new()
            }
        }
    }

    /// An upstream may keep the connection open after it reported an error.
    #[tokio::test]
    async fn an_error_ends_the_stream_while_the_connection_is_open() {
        let lines = futures::stream::iter([Ok(vec!["fine".into(), "bad".into(), "bad".into()])])
            .chain(futures::stream::pending());
        let items = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            parse_lines(lines, FailsOn("bad")).collect::<Vec<_>>(),
        )
        .await
        .expect("the stream ends");
        assert_eq!(items.len(), 1);
        assert!(items[0].is_err());
    }

    #[test]
    fn plain_text_is_not_json_output() {
        let text = ResponseFormat::JsonObject {
            format_type: "text".into(),
        };
        assert!(JsonOutput::of(Some(&text)).is_none());
        assert!(JsonOutput::of(None).is_none());
    }
}
