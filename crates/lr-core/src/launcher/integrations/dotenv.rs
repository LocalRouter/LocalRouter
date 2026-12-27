//! Shared dotenv (`.env`) merging for tools that read env vars from a file.
//!
//! Several tools we integrate with load a dotenv file at startup and export its
//! keys into their own process environment — Codex (`~/.codex/.env`), OpenClaw
//! (`~/.openclaw/.env`), and Aider (`~/.env`). Writing those files is how the
//! HTTPS inspection proxy gets configured permanently for them.
//!
//! The merge is deliberately line-based rather than parse-and-reserialize:
//! these files are hand-edited and routinely hold API keys and comments, so we
//! only touch the lines we own.

use crate::launcher::proxy_values::Settings;
use serde_json::Value;

/// `value` as it has to stand after `KEY=` for every dotenv parser to read
/// exactly this value. Unquoted, the one Codex uses rejects a space and most
/// backslashes, and skips such a line; it, Python's and Node's take what is in
/// single quotes literally.
pub fn env_value(value: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_./:@%+,=~-".contains(c);
    if value.chars().all(is_plain) {
        value.to_string()
    } else if !value.contains('\'') {
        format!("'{value}'")
    } else {
        let mut quoted = String::from("\"");
        for c in value.chars() {
            if matches!(c, '\\' | '"' | '$') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }
}

/// The value of what stands after `KEY=`, for text of [`env_value`] and for
/// values written without quotes.
fn unquote(text: &str) -> String {
    let text = text.trim();
    let inner = |quote| text.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(literal) = inner('\'') {
        return literal.to_string();
    }
    let Some(escaped) = inner('"') else {
        return text.to_string();
    };
    let mut value = String::new();
    let mut chars = escaped.chars();
    while let Some(c) = chars.next() {
        value.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    value
}

/// Whether `value` stands in `content` without the quotes it needs.
pub fn lacks_quotes(content: &str, value: &str) -> bool {
    env_value(value) != value
        && content
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.split_once('=').is_some_and(|(_, text)| text == value))
}

/// What follows `KEY=` in a line that assigns `key`, with optional leading
/// whitespace and `export `.
fn assigned<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim_start();
    let line = line.strip_prefix("export ").unwrap_or(line);
    line.strip_prefix(key)?.strip_prefix('=')
}

/// The body of an `.env` file, in which every line and comment that is not
/// changed stays verbatim.
///
/// The file's existing line ending style is preserved: a CRLF file stays CRLF,
/// so a version-controlled `~/.env` shows a two-line diff rather than a
/// whole-file rewrite.
pub struct EnvFile {
    lines: Vec<String>,
    newline: &'static str,
}

impl EnvFile {
    pub fn parse(body: &str) -> Self {
        Self {
            lines: body.lines().map(str::to_string).collect(),
            // CRLF only if it actually appears, otherwise LF (which is also
            // the right default for a new file).
            newline: if body.contains("\r\n") { "\r\n" } else { "\n" },
        }
    }

    /// The body, always with a trailing newline.
    pub fn into_body(self) -> String {
        let mut body = self.lines.join(self.newline);
        body.push_str(self.newline);
        body
    }

    /// The assignment that counts: dotenv gives the last one precedence.
    fn line(&self, key: &str) -> Option<&str> {
        let mut lines = self.lines.iter().rev();
        lines
            .find(|line| assigned(line, key).is_some())
            .map(String::as_str)
    }

    /// Make `line` the only assignment of `key`: in place of the first one,
    /// or at the end.
    fn set_line(&mut self, key: &str, line: String) {
        let mut line = Some(line);
        self.lines.retain_mut(|existing| {
            if assigned(existing, key).is_none() {
                return true;
            }
            match line.take() {
                Some(line) => {
                    *existing = line;
                    true
                }
                // A later one would win over the line just written.
                None => false,
            }
        });
        self.lines.extend(line);
    }
}

impl Settings for EnvFile {
    fn text(&self, key: &str) -> Option<String> {
        assigned(self.line(key)?, key).map(unquote)
    }

    /// The whole line: its quotes and its `export ` matter to other programs
    /// that read the file.
    fn keep(&self, key: &str) -> Option<Value> {
        self.line(key).map(Value::from)
    }

    fn set(&mut self, key: &str, value: &Value) {
        let value = value.as_str().unwrap_or_default();
        self.set_line(key, format!("{key}={}", env_value(value)));
    }

    fn put_back(&mut self, key: &str, kept: &Value) {
        self.set_line(key, kept.as_str().unwrap_or_default().to_string());
    }

    fn remove(&mut self, key: &str) {
        self.lines.retain(|line| assigned(line, key).is_none());
    }
}

/// The lines that assign `values`, for the manual instructions.
pub fn env_fragment(values: &[(&str, &str)]) -> String {
    let line = |(key, value): &(&str, &str)| format!("{key}={}\n", env_value(value));
    values.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge_env(existing: &str, updates: &[(&str, &str)]) -> String {
        let mut file = EnvFile::parse(existing);
        for (key, value) in updates {
            file.set(key, &Value::from(*value));
        }
        file.into_body()
    }

    fn remove_env_keys(existing: &str, keys: &[&str]) -> String {
        let mut file = EnvFile::parse(existing);
        for key in keys {
            file.remove(key);
        }
        file.into_body()
    }

    #[test]
    fn written_values_are_read_back_exactly() {
        for value in [
            r"C:\Users\bob\.localrouter\proxy\combined-ca.pem",
            "/Users/Bob Smith/.localrouter/proxy/combined-ca.pem",
            "/home/bob/.localrouter/proxy/combined-ca.pem",
            r#"/home/o'neil "x" $HOME\/ca.pem"#,
            "http://cid:lr-secret@127.0.0.1:3626",
        ] {
            let body = merge_env("OTHER=1\nCA=old\n", &[("CA", value)]);
            let read: Vec<_> = dotenvy::from_read_iter(body.as_bytes())
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(read[1], ("CA".to_string(), value.to_string()), "{body}");
            assert_eq!(EnvFile::parse(&body).text("CA").as_deref(), Some(value));
            assert_eq!(merge_env(&body, &[("CA", value)]), body);
            assert!(!lacks_quotes(&body, value));
        }
        assert_eq!(env_value("/a/b.pem"), "/a/b.pem");
        assert!(lacks_quotes("CA=/a b/c.pem\n", "/a b/c.pem"));
        assert!(!lacks_quotes("# CA=/a b/c.pem\n", "/a b/c.pem"));
    }

    #[test]
    fn merges_into_empty() {
        let out = merge_env("", &[("A", "1"), ("B", "2")]);
        assert_eq!(out, "A=1\nB=2\n");
    }

    #[test]
    fn preserves_comments_and_other_keys_and_replaces_in_place() {
        let existing = "# header\nOPENAI_API_KEY=sk-123\n\nA=old\n";
        let out = merge_env(existing, &[("A", "new"), ("B", "2")]);
        assert_eq!(out, "# header\nOPENAI_API_KEY=sk-123\n\nA=new\nB=2\n");
    }

    #[test]
    fn replaces_export_prefixed_and_indented_assignments() {
        let out = merge_env("  export A=old\n", &[("A", "new")]);
        assert_eq!(out, "A=new\n");
    }

    #[test]
    fn drops_later_duplicates_because_dotenv_last_wins() {
        let existing = "A=first\nKEEP=yes\nA=second\n";
        let out = merge_env(existing, &[("A", "new")]);
        assert_eq!(out, "A=new\nKEEP=yes\n");
    }

    #[test]
    fn does_not_match_key_prefixes() {
        // `AB=` must not be treated as an assignment of `A`.
        let out = merge_env("AB=keep\n", &[("A", "1")]);
        assert_eq!(out, "AB=keep\nA=1\n");
    }

    #[test]
    fn handles_missing_trailing_newline() {
        let out = merge_env("A=1", &[("B", "2")]);
        assert_eq!(out, "A=1\nB=2\n");
    }

    #[test]
    fn crlf_files_stay_crlf() {
        // A Windows ~/.env rewritten with LF would show up as a whole-file
        // diff, contradicting the "only the proxy keys change" promise.
        let existing = "# c\r\nA=1\r\n";
        let out = merge_env(existing, &[("B", "2")]);
        assert_eq!(out, "# c\r\nA=1\r\nB=2\r\n");
        assert!(!out.contains("\n\n"));
    }

    #[test]
    fn crlf_preserved_on_removal_too() {
        let out = remove_env_keys("# c\r\nA=1\r\nKEEP=2\r\n", &["A"]);
        assert_eq!(out, "# c\r\nKEEP=2\r\n");
    }

    #[test]
    fn lf_files_stay_lf() {
        let out = merge_env("A=1\n", &[("B", "2")]);
        assert_eq!(out, "A=1\nB=2\n");
    }

    #[test]
    fn remove_strips_only_named_keys() {
        let existing = "# c\nA=1\nexport B=2\nKEEP=3\n";
        let out = remove_env_keys(existing, &["A", "B"]);
        assert_eq!(out, "# c\nKEEP=3\n");
    }
}
