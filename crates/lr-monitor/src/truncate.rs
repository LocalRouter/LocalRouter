//! Size caps for bodies captured into monitor events.
//!
//! Every capture site has to answer the same question — how much of a body is
//! worth keeping in memory so it can be inspected later — so the cap lives here
//! rather than being re-derived per call site.

use serde_json::Value;

/// Serialized byte length of a JSON value, measured without building the string.
///
/// The common case is a body that fits its cap, and a body that fits should not
/// pay for a full second copy of itself just to be measured.
pub fn serialized_len(value: &Value) -> usize {
    struct Counter(usize);

    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = Counter(0);
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => 0,
    }
}

/// Cap an owned JSON body at `max_bytes` of serialized JSON.
///
/// A body over the cap is replaced by a marker object carrying its real size
/// and a leading slice, so the monitor still shows that a body was captured and
/// how big it was instead of silently holding megabytes of it.
pub fn truncate_json_owned(value: Value, max_bytes: usize) -> Value {
    if serialized_len(&value) <= max_bytes {
        return value;
    }
    marker(&value, max_bytes)
}

/// Borrowing form of [`truncate_json_owned`]; clones when the body fits.
pub fn truncate_json(value: &Value, max_bytes: usize) -> Value {
    if serialized_len(value) <= max_bytes {
        return value.clone();
    }
    marker(value, max_bytes)
}

/// Most serialized JSON kept as a parsed tree for one body of an event.
///
/// A `serde_json::Value` costs several times its serialized length in heap, so
/// bodies larger than this are kept as compact text instead (see
/// [`capture_body`]).
pub const PARSED_BODY_CAP: usize = 64 * 1024;

/// Most serialized JSON kept as text for one body of an event.
///
/// Long-context calls (a coding agent's system prompt, tool schemas and
/// history) run to hundreds of kilobytes, and that context is the part worth
/// inspecting. The store's memory budget trims the payloads of old events, so
/// keeping recent bodies whole does not grow memory without bound.
pub const RAW_BODY_CAP: usize = 1024 * 1024;

/// Capture a body for a monitor event as `(parsed, raw)`.
///
/// A body within [`PARSED_BODY_CAP`] is kept whole as a tree and needs no raw
/// copy. A larger body is kept as compact JSON text up to [`RAW_BODY_CAP`],
/// alongside a truncation marker carrying list excerpts, so the monitor can
/// still show every message instead of only the excerpt.
pub fn capture_body(value: &Value) -> (Value, Option<String>) {
    if serialized_len(value) <= PARSED_BODY_CAP {
        return (value.clone(), None);
    }
    let text = serde_json::to_string(value).unwrap_or_default();
    (
        marker(value, PARSED_BODY_CAP),
        Some(cap_text(text, RAW_BODY_CAP)),
    )
}

/// Shorten text to `max_bytes` on a character boundary, noting what was cut.
pub fn cap_text(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text.len() - end;
    text.truncate(end);
    text.push_str(&format!("\n… [truncated {cut} bytes]"));
    text
}

fn marker(value: &Value, max_bytes: usize) -> Value {
    let serialized = serde_json::to_string(value).unwrap_or_default();
    // Extract content before metadata/tool schemas consume the raw prefix. These
    // excerpts share the existing capture budget rather than increasing it.
    let mut preview = serde_json::json!({
        "question": crate::preview::request(value),
        "answer": crate::preview::response(value),
    });
    while serialized_len(&preview) > max_bytes / 2 {
        let mut shortened = false;
        for key in ["question", "answer"] {
            if let Some(text) = preview[key].as_str().filter(|s| !s.is_empty()) {
                preview[key] = Value::String(text.chars().take(text.chars().count() / 2).collect());
                shortened = true;
            }
        }
        if !shortened {
            break;
        }
    }
    let preview_size = serialized_len(&preview);
    let keep_preview = preview_size <= max_bytes / 2;
    let prefix_budget = if keep_preview {
        max_bytes - preview_size
    } else {
        max_bytes
    };
    // `max_bytes` can land inside a multi-byte character, which would panic a
    // plain range slice — bodies routinely carry non-ASCII prose.
    let mut end = prefix_budget.min(serialized.len());
    while end > 0 && !serialized.is_char_boundary(end) {
        end -= 1;
    }
    let mut marker = serde_json::json!({
        "_truncated": true,
        "_original_size": serialized.len(),
        "_preview": &serialized[..end],
    });
    if keep_preview {
        marker["_monitor_preview"] = preview;
    }
    marker
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialized_len_matches_to_string() {
        for value in [
            serde_json::json!(null),
            serde_json::json!({"a": 1, "b": [1, 2, 3]}),
            serde_json::json!({"text": "héllo wörld ✨"}),
        ] {
            assert_eq!(
                serialized_len(&value),
                serde_json::to_string(&value).unwrap().len()
            );
        }
    }

    #[test]
    fn captured_small_bodies_need_no_raw_copy() {
        let value =
            serde_json::json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(capture_body(&value), (value, None));
    }

    #[test]
    fn captured_long_context_keeps_every_message_as_text() {
        let value = serde_json::json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "s".repeat(120_000)},
                {"role": "user", "content": "hi"},
            ],
        });
        let (parsed, raw) = capture_body(&value);
        assert_eq!(parsed["_truncated"], true);
        assert_eq!(crate::preview::request(&parsed), "hi");
        let raw: Value = serde_json::from_str(&raw.unwrap()).unwrap();
        assert_eq!(raw, value);
    }

    #[test]
    fn captured_raw_text_is_capped_on_a_char_boundary() {
        let value = serde_json::json!({"prompt": "é".repeat(RAW_BODY_CAP)});
        let (_, raw) = capture_body(&value);
        let raw = raw.unwrap();
        assert!(raw.len() <= RAW_BODY_CAP + 64);
        assert!(raw.ends_with(" bytes]"));
    }

    #[test]
    fn small_bodies_pass_through_unchanged() {
        let value = serde_json::json!({"model": "gpt-4", "messages": []});
        assert_eq!(truncate_json(&value, 10_000), value);
        assert_eq!(truncate_json_owned(value.clone(), 10_000), value);
    }

    #[test]
    fn large_bodies_become_a_marker() {
        let value = serde_json::json!({"prompt": "x".repeat(50_000)});
        let out = truncate_json(&value, 1_000);

        assert_eq!(out["_truncated"], serde_json::json!(true));
        assert!(out["_original_size"].as_u64().unwrap() > 50_000);
        assert!(out["_preview"].as_str().unwrap().len() <= 1_000);
    }

    #[test]
    fn truncation_never_splits_a_multibyte_character() {
        // A cap that lands mid-character in the serialized form: slicing by
        // bytes alone would panic here.
        let value = serde_json::json!({ "t": "é".repeat(5_000) });
        for cap in 1..64 {
            let out = truncate_json(&value, cap);
            let preview = out["_preview"].as_str().unwrap();
            assert!(preview.len() <= cap);
        }
    }

    #[test]
    fn truncation_shrinks_the_stored_body() {
        let value = serde_json::json!({"prompt": "x".repeat(1_000_000)});
        let out = truncate_json(&value, 4_096);
        assert!(crate::size::json_size(&out) < crate::size::json_size(&value) / 100);
    }
    #[test]
    fn unicode_excerpts_shrink_instead_of_disappearing() {
        let body = serde_json::json!({"prompt":"界".repeat(10_000), "text":"🦀".repeat(10_000)});
        for cap in [1000, 10_000] {
            let out = truncate_json(&body, cap);
            assert!(!crate::preview::request(&out).is_empty());
            assert!(!crate::preview::response(&out).is_empty());
            assert!(
                out["_preview"].as_str().unwrap().len() + serialized_len(&out["_monitor_preview"])
                    <= cap
            );
        }
    }

    #[test]
    fn excerpts_survive_large_metadata_before_user_input_and_output() {
        let request = serde_json::json!({
            "metadata":{"large":"m".repeat(80_000)},
            "input":[{"type":"message", "role":"user", "content":[{"type":"input_text", "text":"Synthetic question"}]}]
        });
        let response = serde_json::json!({
            "metadata":{"large":"m".repeat(80_000)}, "error":null,
            "output":[{"type":"message", "role":"assistant", "content":[{"type":"output_text", "text":"Synthetic answer"}]}]
        });
        let req = truncate_json(&request, 65_536);
        let resp = truncate_json_owned(response, 65_536);
        assert_eq!(crate::preview::request(&req), "Synthetic question");
        assert_eq!(crate::preview::response(&resp), "Synthetic answer");
        for body in [req, resp] {
            let excerpt = serialized_len(&body["_monitor_preview"]);
            assert!(body["_preview"].as_str().unwrap().len() + excerpt <= 65_536);
            assert_eq!(body["_truncated"], true);
        }
    }
}
