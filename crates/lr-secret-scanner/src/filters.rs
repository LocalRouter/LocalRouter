//! Post-match filters that separate real secrets from look-alikes.
//!
//! A regex match only says "this has the shape of a secret". Most of what
//! coding agents send that has that shape is not one: documentation examples
//! (`ghp_your_token_here`), test fixtures (`password = "secret-123"`), template
//! references (`${POSTGRES_PASSWORD}`), or prose that a loose pattern ran into.
//! These filters run on the captured secret value only — never on the
//! surrounding text — and reject the obvious non-secrets.
//!
//! Two strengths, chosen per rule:
//!
//! - [`PlaceholderPolicy::Strict`] for rules anchored on a vendor prefix
//!   (`ghp_`, `sk-ant-`). The prefix already makes a match high
//!   confidence, so only values that are unmistakably fake are dropped.
//! - [`PlaceholderPolicy::Generic`] for keyword and URI rules, where the value
//!   itself is the only evidence. Adds checks for human-readable words,
//!   whitespace, environment-variable names and short counting sequences.

use base64::Engine as _;

/// How aggressively a rule discards placeholder-looking values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderPolicy {
    /// No placeholder heuristics. For structured material (PEM bodies) where
    /// long runs such as `AAAAA` are normal; the rule's validator and entropy
    /// gate do the work instead.
    Off,
    /// Contextual opaque credentials (e.g. STS tokens) can contain repeated
    /// encoded runs. Reject explicit stand-ins, not their internal structure.
    Contextual,
    /// Drop only values that are unmistakably fake.
    Strict,
    /// Also drop values that read as words, identifiers, or test fixtures.
    Generic,
}

/// Words that never appear in a real credential with a vendor prefix but are
/// the stock filler of documentation and examples.
const STRICT_WORDS: &[&str] = &[
    "example",
    "sample",
    "placeholder",
    "your",
    "dummy",
    "redacted",
    "changeme",
    "replaceme",
    "replace_me",
    "insert",
];

/// Filler typical of test fixtures and docs. Only checked for keyword/URI
/// rules, where nothing but the value distinguishes a secret from prose.
const GENERIC_WORDS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "test",
    "demo",
    "fake",
    "mock",
    "default",
    "admin",
    "letmein",
    "qwerty",
    "hunter2",
    "foobar",
    "lorem",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "xxx",
    "todo",
    "here",
    "null",
    "none",
    "undefined",
    "process.env",
    "environ",
    "getenv",
];

/// Public credential identifiers and validation keys do not authenticate alone.
/// Apply this to generic assignments too, so an API-key label cannot reclassify them.
pub fn is_public_credential_identifier(value: &str) -> bool {
    (value.len() == 20
        && ["AKIA", "ASIA", "ABIA", "ACCA"]
            .iter()
            .any(|p| value.starts_with(p))
        && value[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        || value
            .strip_prefix("SK")
            .is_some_and(|tail| tail.len() == 32 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
        || value
            .strip_prefix("pubkey-")
            .is_some_and(|tail| tail.len() == 32 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether `value` is a placeholder rather than a real secret.
pub fn is_placeholder(value: &str, policy: PlaceholderPolicy) -> bool {
    match policy {
        PlaceholderPolicy::Off => false,
        PlaceholderPolicy::Contextual => is_explicit_placeholder(value),
        PlaceholderPolicy::Strict => is_strict_placeholder(value),
        PlaceholderPolicy::Generic => is_strict_placeholder(value) || is_generic_placeholder(value),
    }
}

// A random credential can contain "test", "here", or "your" by chance.
// Match whole components instead of silently allowing such credentials.
fn contains_placeholder_word(value: &str, words: &[&str]) -> bool {
    words.iter().any(|word| {
        value.match_indices(word).any(|(start, matched)| {
            let end = start + matched.len();
            (start == 0 || !value.as_bytes()[start - 1].is_ascii_alphanumeric())
                && (end == value.len() || !value.as_bytes()[end].is_ascii_alphanumeric())
        })
    })
}

fn is_explicit_placeholder(value: &str) -> bool {
    // Template and variable references: ${VAR}, {{var}}, $VAR, <password>, %s.
    if value.starts_with('$')
        || value.contains("${")
        || value.contains("{{")
        || value.contains("%s")
        || (value.starts_with('<') && value.ends_with('>'))
    {
        return true;
    }
    // Masked or elided values.
    if value.contains("***") || value.contains("...") || value.contains('\u{2022}') {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "akiaiosfodnn7example" | "wjalrxutnfemi/k7mdeng/bpxrficyexamplekey"
    ) || contains_placeholder_word(&lower, STRICT_WORDS)
}

fn is_strict_placeholder(value: &str) -> bool {
    if is_explicit_placeholder(value) {
        return true;
    }
    // Filler dominates a stand-in. A short repeated run inside an otherwise
    // random credential is insufficient evidence to discard it.
    let size = value.chars().count();
    let repeated = longest_repeat_run(value);
    if repeated >= 5 && repeated * 2 >= size {
        return true;
    }
    // abcdef / 123456, or a whole value built from counting sequences such as
    // A1b2C3d4E5f6 (the letters and the digits each count upward).
    let sequential = longest_sequential_run(value);
    (sequential >= 6 && sequential * 2 >= size) || is_counting_pattern(value)
}

fn is_generic_placeholder(value: &str) -> bool {
    // Credentials don't contain whitespace; descriptions and prose do.
    if value.chars().any(char::is_whitespace) {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if contains_placeholder_word(&lower, GENERIC_WORDS) {
        return true;
    }
    // URLs and filesystem paths, not secrets.
    if value.contains("://") || value.starts_with('/') || value.starts_with("~/") {
        return true;
    }
    // Only digits: ids, timestamps, counters.
    if value.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    // Only lowercase words (warehouse, jazyk_ci, local-dev-research) or only an
    // upper-case identifier (OPENAI_API_KEY): names, not random material. A
    // random token of this length essentially never lacks digits and mixed case.
    let wordy = |upper: bool| {
        value.chars().all(|c| {
            (if upper {
                c.is_ascii_uppercase()
            } else {
                c.is_ascii_lowercase()
            }) || matches!(c, '-' | '_' | '.')
        })
    };
    if wordy(false) || wordy(true) || is_descriptive_identifier(value) {
        return true;
    }
    // References to an environment variable: sk-...-API_KEY, MY_SERVICE_TOKEN.
    if ends_with_env_suffix(value) || has_upper_snake_identifier(value) {
        return true;
    }
    // Counting sequences dominate short fixture values. Long random values
    // can contain a brief sequence without becoming documentation placeholders.
    let digit_run = longest_digit_sequence(value);
    if value.chars().count() <= 16 {
        digit_run >= 3
    } else {
        let sequence = digit_run.max(longest_sequential_run(value));
        sequence >= 5 && sequence * 3 >= value.chars().count()
    }
}

/// Several ordinary camel/Pascal-case words form a descriptive code identifier.
/// This deliberately applies only to generic rules, never vendor-prefixed keys.
fn is_descriptive_identifier(value: &str) -> bool {
    if !value.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let mut words = Vec::new();
    let mut start = 0;
    for (at, byte) in value.bytes().enumerate().skip(1) {
        if byte.is_ascii_uppercase() {
            words.push(&value[start..at]);
            start = at;
        }
    }
    words.push(&value[start..]);
    words.len() >= 4
        && words.iter().all(|word| word.len() >= 2)
        && words.iter().filter(|word| word.len() >= 4).count() >= 3
}

/// Longest run of one repeated character.
fn longest_repeat_run(value: &str) -> usize {
    let mut best = 0;
    let mut run = 0;
    let mut prev = None;
    for c in value.chars() {
        if Some(c) == prev {
            run += 1;
        } else {
            run = 1;
            prev = Some(c);
        }
        best = best.max(run);
    }
    best
}

/// Longest run of adjacent ascending characters within one class
/// (`abcdef`, `ABCD`, `12345`).
fn longest_sequential_run(value: &str) -> usize {
    let bytes = value.as_bytes();
    let mut best = usize::from(!bytes.is_empty());
    let mut run = 1;
    for pair in bytes.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let same_class = (a.is_ascii_digit() && b.is_ascii_digit())
            || (a.is_ascii_lowercase() && b.is_ascii_lowercase())
            || (a.is_ascii_uppercase() && b.is_ascii_uppercase());
        if same_class && b == a + 1 {
            run += 1;
            best = best.max(run);
        } else {
            run = 1;
        }
    }
    best
}

/// Longest run of adjacent digits counting up or down by one (`123`, `9876`).
fn longest_digit_sequence(value: &str) -> usize {
    let bytes = value.as_bytes();
    let mut best = 0;
    let mut run = 0;
    let mut dir: i16 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if !b.is_ascii_digit() {
            run = 0;
            dir = 0;
            continue;
        }
        let prev = i.checked_sub(1).map(|j| bytes[j]);
        match prev {
            Some(p) if p.is_ascii_digit() => {
                let step = i16::from(b) - i16::from(p);
                if (step == 1 || step == -1) && (dir == 0 || dir == step) {
                    run += 1;
                    dir = step;
                } else if step == 1 || step == -1 {
                    run = 2;
                    dir = step;
                } else {
                    run = 1;
                    dir = 0;
                }
            }
            _ => {
                run = 1;
                dir = 0;
            }
        }
        best = best.max(run);
    }
    best
}

/// Whether the letters and the digits of `value` each mostly count upward,
/// e.g. `ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8`. Random tokens advance by
/// exactly one only ~1/26 (letters) or ~1/10 (digits) of the time.
fn is_counting_pattern(value: &str) -> bool {
    let letters: Vec<u8> = value
        .bytes()
        .filter(u8::is_ascii_alphabetic)
        .map(|b| b.to_ascii_lowercase())
        .collect();
    let digits: Vec<u8> = value.bytes().filter(u8::is_ascii_digit).collect();

    let fraction = |seq: &[u8], wraps: bool| -> f32 {
        if seq.len() < 2 {
            return 0.0;
        }
        let steps = seq
            .windows(2)
            .filter(|w| w[1] == w[0] + 1 || (wraps && w[0] == b'9' && w[1] == b'0'))
            .count();
        steps as f32 / (seq.len() - 1) as f32
    };

    (letters.len() >= 8 && fraction(&letters, false) >= 0.6)
        || (digits.len() >= 6 && fraction(&digits, true) >= 0.6)
}

/// `..._KEY`, `..._TOKEN`, … — the value names a variable instead of holding one.
fn ends_with_env_suffix(value: &str) -> bool {
    ["_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_PASS", "_PWD"]
        .iter()
        .any(|s| value.ends_with(s))
}

/// Three or more upper-case words joined by underscores (`YOUR_API_KEY`).
fn has_upper_snake_identifier(value: &str) -> bool {
    value
        .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
        .any(|segment| segment.split('_').filter(|word| word.len() >= 2).count() >= 3)
}

/// Passwords in a connection URI that are defaults or mirror another part of
/// the URI (`postgres://app:app@…`, `…/warehouse` with password `warehouse`).
const URI_DEFAULT_PASSWORDS: &[&str] = &[
    "postgres",
    "postgresql",
    "mysql",
    "mariadb",
    "mongo",
    "mongodb",
    "redis",
    "rabbitmq",
    "root",
    "guest",
    "pass",
    "user",
    "username",
    "pwd",
];

/// Validator for URI rules. Capture groups: 1 = user, 2 = password, 3 = host,
/// 4 = path (database name), when present.
pub fn uri_password_is_real(caps: &regex::Captures<'_>) -> bool {
    let Some(password) = caps.get(2).map(|m| m.as_str()) else {
        return false;
    };
    let user = caps.get(1).map_or("", |m| m.as_str());
    let host = caps.get(3).map_or("", |m| m.as_str());
    let database = caps.get(4).map_or("", |m| m.as_str());

    let lower = password.to_ascii_lowercase();
    if URI_DEFAULT_PASSWORDS.contains(&lower.as_str()) {
        return false;
    }
    if lower == user.to_ascii_lowercase() || (!database.is_empty() && password == database) {
        return false;
    }
    // Documentation hosts.
    let host = host.to_ascii_lowercase();
    !(host.contains("example") || host.contains("your") || host == "host" || host == "hostname")
}

/// RFC 7617 encodes user:password, not encrypted material. Check the decoded
/// password so base64-encoded documentation examples do not become findings.
pub fn basic_auth_has_secret_password(caps: &regex::Captures<'_>) -> bool {
    let Some(encoded) = caps.get(1).map(|m| m.as_str()) else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
    else {
        return false;
    };
    let Ok(decoded) = std::str::from_utf8(&bytes) else {
        return false;
    };
    decoded.split_once(':').is_some_and(|(_, password)| {
        password.chars().count() >= 8
            && crate::entropy::shannon_entropy(password) >= 3.0
            && !is_placeholder(password, PlaceholderPolicy::Generic)
    })
}

/// Validator for the JWT rule: the header segment must decode to a JSON
/// object naming an algorithm. Rejects `eyJ`-prefixed strings that are not
/// tokens. Capture group 1 = header segment.
pub fn jwt_header_is_valid(caps: &regex::Captures<'_>) -> bool {
    let Some(header) = caps.get(1).map(|m| m.as_str()) else {
        return false;
    };
    let Ok(decoded) =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(header.trim_end_matches('='))
    else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&decoded).is_ok_and(|v| v.get("alg").is_some())
}

/// Armor plus at least 64 base64 characters distinguishes private material
/// from a header or a prose example. Encoded zero runs are valid key structure;
/// entropy and generic placeholder heuristics must not reject them.
pub fn pem_body_has_key_material(caps: &regex::Captures<'_>) -> bool {
    let Some(body) = caps.name("pem_body").map(|m| m.as_str()) else {
        return false;
    };
    let mut material = 0;
    let mut alphabet = [false; 128];
    let tail = caps.name("pem_tail").map_or("", |m| m.as_str());
    let mut bytes = body.bytes().chain(tail.bytes()).peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                while bytes.peek() == Some(&b'\\') {
                    bytes.next();
                }
                match bytes.next() {
                    Some(b'n' | b'r') => {}
                    Some(b'/') => {
                        material += 1;
                        alphabet[b'/' as usize] = true;
                    }
                    _ => return false,
                }
            }
            b if b.is_ascii_whitespace() => {}
            b if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') => {
                material += 1;
                alphabet[b as usize] = true;
            }
            _ => return false,
        }
    }
    material >= 64 && alphabet.into_iter().filter(|used| *used).count() >= 4
}

/// Words in an assignment key that mark its value as opaque but not secret:
/// pagination cursors, CSRF nonces, counters, names and references.
const NON_SECRET_KEY_WORDS: &[&str] = &[
    "page",
    "next",
    "cursor",
    "continuation",
    "csrf",
    "xsrf",
    "count",
    "limit",
    "max",
    "type",
    "name",
    "path",
    "file",
    "url",
    "uri",
    "id",
    "arn",
    "ref",
    "hash",
    "length",
    "expiry",
    "expires",
    "expiration",
    "ttl",
    "public",
    "publishable",
];

/// Split an identifier into lowercase words on `_`, `-`, `.` and camelCase
/// boundaries: `nextPageToken` -> next, page, token.
fn key_words(key: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        current.push(c.to_ascii_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Type names that appear after `password:` / `token:` in code signatures,
/// e.g. TypeScript `(password: string): Promise<…>` or Rust
/// `secret: Option<String>,`.
const TYPE_WORDS: &[&str] = &[
    "string",
    "str",
    "number",
    "int",
    "integer",
    "float",
    "double",
    "bool",
    "boolean",
    "any",
    "unknown",
    "object",
    "null",
    "undefined",
    "void",
    "never",
    "bytes",
    "byte",
    "char",
    "option",
    "optional",
    "secretstring",
    "secretbox",
    "vec",
    "array",
    "list",
    "u8",
    "promise",
    "readonly",
    "nullable",
];

/// Whether an assigned value is a type annotation rather than data: every
/// word in it is a type name and the rest is code punctuation.
fn is_type_annotation(value: &str) -> bool {
    let mut words = value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .peekable();
    words.peek().is_some()
        && words.all(|word| TYPE_WORDS.contains(&word.to_ascii_lowercase().as_str()))
}

/// Real randomness a value found only by a generic keyword (`password=`,
/// `secret:`, `token=`, `api_key=`) must have, in bits, estimated by zxcvbn
/// as log2 of the guesses an attacker needs: a random 16-character token
/// (~53 bits) clears it; words, `Summer2024!` (~25), `#!/usr/bin/env` (~47)
/// and random passwords under ~15 characters do not. Weak human passwords
/// after a generic keyword pass unredacted by design; strong contexts such as
/// an `Authorization` header or a connection URI do not use this check.
const MIN_GUESS_BITS: f64 = 50.0;

/// zxcvbn's matching is superlinear in length; longer prefixes add nothing
/// once a value is clearly random.
const GUESS_SAMPLE_CHARS: usize = 64;

/// Sequences that only occur in code, never in a generated credential.
const CODE_MARKERS: &[&str] = &[
    "()", "):", ");", "),", ")=", "=>", "->", "::", "${", "{{", "}}", "](", ").", "?.",
];

/// Whether a value found only by a generic keyword is random enough to be a
/// credential. Values with a recognizable credential format, and values in a
/// context that itself identifies a credential (an `Authorization` header, a
/// connection URI), are matched by their own rules and never reach this check.
///
/// Code fragments, type annotations, identifiers and paths are rejected
/// outright; everything else needs [`MIN_GUESS_BITS`] of estimated
/// guessability. Shannon entropy is not used here: it measures character
/// variety, so `#!/usr/bin/env` scores like random noise of the same length.
pub fn value_looks_random(value: &str) -> bool {
    if is_type_annotation(value) || CODE_MARKERS.iter().any(|marker| value.contains(marker)) {
        return false;
    }
    if is_identifier_like(value) || is_versioned_identifier(value) || is_path_like(value) {
        return false;
    }
    guess_bits(value) >= MIN_GUESS_BITS
}

/// Estimated bits of guessing work for `value` (zxcvbn), capped at 64.
pub fn guess_bits(value: &str) -> f64 {
    let sample: String = value.chars().take(GUESS_SAMPLE_CHARS).collect();
    zxcvbn::zxcvbn(&sample, &[]).guesses_log10() * std::f64::consts::LOG2_10
}

/// Lowercase names made of at least three delimited words, with optional
/// version suffixes such as `service-android178-main`.
fn is_versioned_identifier(value: &str) -> bool {
    let mut parts = value.split(['-', '_']);
    parts.clone().nth(2).is_some()
        && parts.all(|part| {
            let word = part.trim_end_matches(|c: char| c.is_ascii_digit());
            word.len() >= 3 && word.bytes().all(|b| b.is_ascii_lowercase())
        })
}

/// Recognize rooted paths and shebangs, and relative paths backed by
/// directory depth or a filename extension.
fn is_path_like(value: &str) -> bool {
    let rest = value.strip_prefix("#!").unwrap_or(value);
    let anchored = ["/", "./", "../", "~/"]
        .iter()
        .any(|prefix| rest.starts_with(prefix));
    let segments: Vec<&str> = rest
        .split(['/', '\\'])
        .map(|segment| segment.trim_start_matches(['~', '.']))
        .filter(|segment| !segment.is_empty())
        .collect();
    let Some((filename, directories)) = segments.split_last() else {
        return false;
    };
    let basename = filename.rsplit_once('.').and_then(|(name, extension)| {
        ((1..=8).contains(&extension.len()) && extension.bytes().all(|b| b.is_ascii_lowercase()))
            .then_some(name)
    });
    (anchored || segments.len() >= 3 || (!directories.is_empty() && basename.is_some()))
        && directories
            .iter()
            .all(|directory| is_path_segment(directory))
        && is_path_segment(basename.unwrap_or(filename))
}

/// A path segment can contain words with numeric suffixes, or numeric
/// components such as dates and version directories.
fn is_path_segment(segment: &str) -> bool {
    if is_identifier_like(segment.trim_end_matches(|c: char| c.is_ascii_digit())) {
        return true;
    }
    segment.split(['-', '_', '.']).all(|part| {
        let word = part.trim_end_matches(|c: char| c.is_ascii_digit());
        is_identifier_like(word) || (word.is_empty() && (1..=4).contains(&part.len()))
    })
}

/// Names rather than data: letters joined by `_`, `.`, `-` or camelCase,
/// with every word at least three letters and no digits, such as
/// `process.env.DB_PASSWORD`, `getUserToken` or `my-secret-value`.
fn is_identifier_like(value: &str) -> bool {
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'.' | b'-'))
    {
        return false;
    }
    let words = key_words(value);
    !words.is_empty() && words.iter().all(|word| word.len() >= 3)
}

/// Validator for keyword assignment rules whose key is capture group 1 and
/// value is capture group 2.
pub fn assignment_key_is_secret(caps: &regex::Captures<'_>) -> bool {
    if caps
        .get(2)
        .is_some_and(|value| !value_looks_random(value.as_str()))
    {
        return false;
    }
    let Some(key) = caps.get(1) else {
        return true;
    };
    !key_words(key.as_str())
        .iter()
        .any(|w| NON_SECRET_KEY_WORDS.contains(&w.as_str()))
}

/// Encoded JWT rules capture the entire credential, not header-classification groups.
pub fn base64_jwt_is_secret(caps: &regex::Captures<'_>) -> bool {
    let Some(encoded) = caps.get(0).map(|m| m.as_str()) else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
    else {
        return false;
    };
    let Ok(token) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let parts: Vec<_> = token.split('.').collect();
    if parts.len() != 3 || parts[2].len() < 16 || crate::entropy::shannon_entropy(parts[2]) < 3.5 {
        return false;
    }
    let Ok(header) =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[0].trim_end_matches('='))
    else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&header).is_ok_and(|header| {
        header
            .get("alg")
            .and_then(|a| a.as_str())
            .is_some_and(|alg| !alg.eq_ignore_ascii_case("none"))
    })
}

pub fn curl_user_has_secret(caps: &regex::Captures<'_>) -> bool {
    let Some(value) = caps
        .iter()
        .skip(1)
        .flatten()
        .find(|m| !m.as_str().is_empty())
        .map(|m| m.as_str().trim_matches(['\'', '"']))
    else {
        return false;
    };
    value.split_once(':').is_some_and(|(_, password)| {
        password.len() >= 8
            && crate::entropy::shannon_entropy(password) >= 3.0
            && !is_placeholder(password, PlaceholderPolicy::Generic)
    })
}

pub fn curl_header_has_secret(caps: &regex::Captures<'_>) -> bool {
    // Basic alternatives are captures 1 and 5; apply the same decoded-value
    // check as standalone Authorization headers rather than flagging examples.
    for group in [1, 5] {
        if let Some(value) = caps.get(group).filter(|m| !m.as_str().is_empty()) {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD
                .decode(value.as_str())
                .or_else(|_| {
                    base64::engine::general_purpose::STANDARD_NO_PAD.decode(value.as_str())
                })
            else {
                return false;
            };
            let Ok(value) = std::str::from_utf8(&bytes) else {
                return false;
            };
            return value.split_once(':').is_some_and(|(_, password)| {
                password.len() >= 8
                    && crate::entropy::shannon_entropy(password) >= 3.0
                    && !is_placeholder(password, PlaceholderPolicy::Generic)
            });
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_rejects_unmistakable_placeholders() {
        for value in [
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_your_github_token_here_0000000000",
            "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
            "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghij",
            // Built at run time so the fixture is not a Stripe-shaped literal.
            format!("sk_{}_{}", "live", "x".repeat(24)).as_str(),
            "${POSTGRES_PASSWORD}",
            "$PGPASSWORD",
            "<password>",
            "sk-proj-****************",
            "{{ api_key }}",
        ] {
            assert!(
                is_placeholder(value, PlaceholderPolicy::Strict),
                "{value} should be a placeholder"
            );
        }
    }

    #[test]
    fn strict_keeps_random_tokens() {
        for value in [
            "ghp_q8Zr2LmX7vKp4NwT9sYb3HdJ6fGc1eRa0uVi",
            "AKIAZ7Q3VJ2M4XK9PLR6",
            "sk-ant-api03-Rk9vQ2mZpL7xT4wN8bY3jH6fC1dS0gUeKiOaMnBtVcXz",
            format!(
                "sk_{}_{}",
                "test", "51HqRsT2eZvKYlo2C8Nf3xQpL9mWdJ4bV7rTsYk"
            )
            .as_str(),
        ] {
            assert!(
                !is_placeholder(value, PlaceholderPolicy::Strict),
                "{value} should not be a placeholder"
            );
        }
    }

    #[test]
    fn generic_rejects_fixture_values_from_real_false_positives() {
        for value in [
            "your_mysql_password",
            "secret-123",
            "secret-456",
            "student123",
            "shots-123456",
            "login-password-123",
            "old-password-123",
            "correct horse battery staple",
            "md5 hash or null",
            "warehouse",
            "jazyk_ci",
            "local-token-for-research",
            "llmgtw_your_api_key_here",
            "sk-free-tier-API_KEY",
            "sk-demo-key-1234567890",
            "OPENAI_API_KEY",
            "12345678901234567890",
        ] {
            assert!(
                is_placeholder(value, PlaceholderPolicy::Generic),
                "{value} should be a placeholder"
            );
        }
    }

    #[test]
    fn generic_keeps_random_values() {
        for value in [
            "Xk9#mP2vQ7!zR4tL",
            "wJalrXUtnFEMIK7MDENGbPxRfiCYzQ8vT1aB3cD5",
            "f3a9c1d7e5b2408697a1c3e5f7092b4d",
            "q8Zr2LmX7vKp4NwT9sYb",
        ] {
            assert!(
                !is_placeholder(value, PlaceholderPolicy::Generic),
                "{value} should not be a placeholder"
            );
        }
    }

    #[test]
    fn digit_sequences_count_both_directions() {
        assert_eq!(longest_digit_sequence("a123b"), 3);
        assert_eq!(longest_digit_sequence("x9876"), 4);
        assert_eq!(longest_digit_sequence("2026"), 1);
        assert_eq!(longest_digit_sequence("1210"), 3);
        assert_eq!(longest_digit_sequence(""), 0);
    }

    #[test]
    fn key_words_split_on_separators_and_camel_case() {
        assert_eq!(key_words("nextPageToken"), ["next", "page", "token"]);
        assert_eq!(key_words("csrf_token"), ["csrf", "token"]);
        assert_eq!(key_words("security-token"), ["security", "token"]);
        assert_eq!(key_words("API_KEY"), ["api", "key"]);
    }

    #[test]
    fn placeholder_policy_off_never_rejects() {
        assert!(!is_placeholder("AAAAAAAA-----", PlaceholderPolicy::Off));
    }

    #[test]
    fn jwt_header_must_decode_to_an_algorithm() {
        let re = regex::Regex::new(r"(eyJ[A-Za-z0-9_-]+)\.").unwrap();
        // {"alg":"HS256","typ":"JWT"}
        let caps = re
            .captures("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.")
            .unwrap();
        assert!(jwt_header_is_valid(&caps));
        // {"foo":"bar"}
        let caps = re.captures("eyJmb28iOiJiYXIifQ.").unwrap();
        assert!(!jwt_header_is_valid(&caps));
    }
}
