//! Incremental Server-Sent Events decoder for the HTTP streams of the bridge
//! and of the MCP transports.
//!
//! Fed raw body chunks as they arrive; yields complete events. Follows the
//! WHATWG event-stream rules MCP needs: `\n`, `\r\n` or `\r` line
//! endings, `:` comments, `event:` names, multi-line `data:` joined by `\n`,
//! one optional space after the colon, and dispatch on a blank line. Lines are
//! split on bytes, so a UTF-8 character cut across chunks is never corrupted.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` field; `None` means the default type (`message`).
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug)]
pub struct SseDecoder {
    /// The line being received.
    buffer: Vec<u8>,
    /// A `\r` ended the previous chunk; a leading `\n` in the next belongs to it.
    pending_cr: bool,
    event: Option<String>,
    data: Option<String>,
    max_event_bytes: usize,
}

impl SseDecoder {
    /// `max_event_bytes` bounds what is held of an unfinished event, so a
    /// peer that never ends one cannot grow memory without limit.
    pub fn new(max_event_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            pending_cr: false,
            event: None,
            data: None,
            max_event_bytes,
        }
    }

    /// Feed a chunk; returns every event it completed. After an error the
    /// stream cannot be read any further.
    pub fn feed(&mut self, mut chunk: &[u8]) -> Result<Vec<SseEvent>, String> {
        let mut events = Vec::new();
        if chunk.is_empty() {
            return Ok(events);
        }
        if self.pending_cr {
            self.pending_cr = false;
            if chunk.first() == Some(&b'\n') {
                chunk = &chunk[1..];
            }
        }
        let mut start = 0;
        let mut i = 0;
        while i < chunk.len() {
            let b = chunk[i];
            if b == b'\n' || b == b'\r' {
                self.buffer.extend_from_slice(&chunk[start..i]);
                self.check_size()?;
                let line = std::mem::take(&mut self.buffer);
                self.process_line(&line, &mut events);
                if b == b'\r' {
                    if i + 1 < chunk.len() {
                        if chunk[i + 1] == b'\n' {
                            i += 1;
                        }
                    } else {
                        self.pending_cr = true;
                    }
                }
                start = i + 1;
            }
            i += 1;
        }
        self.buffer.extend_from_slice(&chunk[start..]);
        self.check_size()?;
        Ok(events)
    }

    fn check_size(&self) -> Result<(), String> {
        let held = self.buffer.len() + self.data.as_ref().map_or(0, String::len);
        if held > self.max_event_bytes {
            return Err(format!("SSE event exceeds {} bytes", self.max_event_bytes));
        }
        Ok(())
    }

    fn process_line(&mut self, line: &[u8], events: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if let Some(data) = self.data.take() {
                events.push(SseEvent {
                    event: self.event.take(),
                    data,
                });
            }
            self.event = None;
            return;
        }
        if line[0] == b':' {
            return;
        }
        let text = String::from_utf8_lossy(line);
        let (field, value) = match text.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (text.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match self.data.as_mut() {
                Some(d) => {
                    d.push('\n');
                    d.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_events_split_across_chunks() {
        let mut d = SseDecoder::new(1024);
        let mut out = d
            .feed(b"event: endpoint\ndata: /?s=1\n\n: keep-alive\n\nda")
            .unwrap();
        out.extend(d.feed(b"ta: {\"a\":\r").unwrap());
        out.extend(d.feed(b"\ndata: 1}\r\n\r\n").unwrap());
        assert_eq!(
            out,
            vec![
                SseEvent {
                    event: Some("endpoint".into()),
                    data: "/?s=1".into()
                },
                SseEvent {
                    event: None,
                    data: "{\"a\":\n1}".into()
                },
            ]
        );
    }

    #[test]
    fn utf8_cut_across_chunks_survives() {
        let mut d = SseDecoder::new(1024);
        let bytes = "data: ž\n\n".as_bytes();
        let mut out = d.feed(&bytes[..7]).unwrap();
        out.extend(d.feed(&bytes[7..]).unwrap());
        assert_eq!(out[0].data, "ž");
    }

    #[test]
    fn every_line_ending_ends_an_event() {
        for separator in ["\n", "\r\n", "\r"] {
            let text = ["event: endpoint", "data: /m", "", "data: one", "", ""].join(separator);
            // Whole, and cut at every byte, also inside a separator
            for size in [text.len(), 1] {
                let mut d = SseDecoder::new(1024);
                let mut out = Vec::new();
                for chunk in text.as_bytes().chunks(size) {
                    out.extend(d.feed(chunk).unwrap());
                    out.extend(d.feed(b"").unwrap());
                }
                let out: Vec<_> = out
                    .iter()
                    .map(|e| (e.event.as_deref(), e.data.as_str()))
                    .collect();
                assert_eq!(
                    out,
                    vec![(Some("endpoint"), "/m"), (None, "one")],
                    "{separator:?} in chunks of {size}"
                );
            }
        }
    }

    #[test]
    fn an_event_is_bounded_whole_and_the_bound_starts_anew_with_each() {
        let mut d = SseDecoder::new(10);
        for _ in 0..5 {
            assert_eq!(d.feed(b"data: 1234\n\n").unwrap().len(), 1);
        }
        assert!(d.feed(b"data: 1234").is_ok());
        assert!(d.feed(b"567890").is_err(), "one endless line");
        let mut d = SseDecoder::new(10);
        assert!(d.feed(b"data: 1\ndata: 2\n").is_ok());
        assert!(
            d.feed(b"data: 3\ndata: 4\ndata: 5\n").is_err(),
            "endless data lines"
        );
    }
}
