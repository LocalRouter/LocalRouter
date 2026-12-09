# Monitor: full LLM context and Request / Response tabs

## Problem

LLM calls through the gateway API (for example Chat Completions translated to
Ollama) showed only "Captured excerpt: hi" in the Monitor. The API path capped
each request and response body at 10 KB and kept no raw copy, so any
long-context call (system prompt, tool schemas, history) was reduced to a
truncation marker holding only the latest user message.

The detail view also split one call across "Request & response", "Details" and
"Parameters & tools", and showed context only as the latest user message plus a
collapsed list that understood Chat Completions text and little else.

## Changes

1. `lr-monitor::capture_body` keeps a body up to `PARSED_BODY_CAP` (64 KB) as a
   tree. A larger body is kept as compact JSON text up to `RAW_BODY_CAP`
   (1 MB) alongside the existing truncation marker and list excerpts. The
   store's memory budget trims old payloads, so memory stays bounded.
2. The API path (`monitor_helpers.rs`) uses it for requests (`raw_request`)
   and response bodies (`raw_response`, unless the transport already recorded
   one). Transformed bodies use the shared 64 KB cap.
3. `src/views/monitor/llm-messages.ts` normalizes Chat Completions, Responses,
   Anthropic Messages, Gemini, Ollama and Cohere requests and responses into
   ordered message cards with typed blocks: text, refusal, reasoning, image,
   file, tool call, tool result and structured data.
4. `src/views/monitor/llm-conversation.tsx` renders each message as a
   collapsible card; text auto-renders as Markdown or a JSON tree with a raw
   toggle. Long messages start collapsed; expand/collapse all.
5. LLM events get **Request** (API, messages, parameters, tools, path,
   identifiers) and **Response** (output, cache/gateway notes, model, usage,
   timing) tabs, replacing "Request & response", "Details" and "Parameters &
   tools". Routing, Transformations and Raw are unchanged.
6. A body too large even for the raw cap shows its size, the excerpt and the
   start of the body, with an explanation.

## Tests

- `lr-monitor` truncate tests for `capture_body`.
- `tests/e2e/unit/llm-messages.spec.ts` covers every API shape.
- `tests/e2e/monitor/monitor.spec.ts` updated for the new tabs, plus a
  long-context raw capture case.

## Final steps

- [x] Plan review
- [x] Test coverage review
- [x] Bug hunt (raw parse cached per capture; duplicate Anthropic tool calls deduplicated)
- [x] Commit and push
