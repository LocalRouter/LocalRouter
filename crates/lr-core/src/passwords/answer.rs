//! What a client gets to see of an item: a reference where a secret is.

use std::sync::Arc;

use lr_passwords::{FieldValue, Item, SecretField};
use lr_secret_scanner::known::{is_ordinary, Added, KnownSecrets, Origin};
use lr_types::secret_context::{self, SecretContext};
use serde_json::{json, Map, Value};

/// Where the references of a client are kept.
pub(super) type References = dyn Fn(&str) -> Option<Arc<dyn SecretContext>> + Send + Sync;

pub(super) struct Redactor {
    pub known: Arc<KnownSecrets>,
    pub references: Arc<References>,
}

/// Said instead of what went wrong in detail: nothing was shown.
const FAILED: &str =
    "The item was read, but its secrets could not be replaced by references, so it is not shown";

/// Redact these everywhere from now on, as far as ordinary text would not
/// have them too. Where the others came from is noted.
pub(super) fn remember_all<'a>(
    known: &KnownSecrets,
    source: &str,
    secrets: impl Iterator<Item = (&'a String, &'a String, &'a SecretField)>,
) -> Result<usize, String> {
    let (mut wanted, mut others) = (Vec::new(), Vec::new());
    for (item, field, secret) in secrets {
        let value = secret.expose_to_redact();
        let origin = Origin {
            source: source.into(),
            item: item.clone(),
            field: field.clone(),
        };
        // A password is one, whatever it looks like. Notes and hidden fields
        // often have an address or the name of an app.
        if !field.contains("password") && is_ordinary(value) {
            others.push((value, origin));
        } else {
            wanted.push((value, origin));
        }
    }
    let added = known.add(&wanted)?;
    let mut count = 0;
    for (entry, added) in std::iter::zip(wanted, added) {
        if added == Added::Unsuitable {
            others.push(entry);
        } else {
            count += 1;
        }
    }
    if !others.is_empty() {
        known.note_unsuitable(&others)?;
    }
    Ok(count)
}

impl Redactor {
    /// References for `secrets`, which are redacted everywhere from now on.
    /// If anything about that fails, there is no answer at all.
    async fn redact(
        &self,
        client: &str,
        source: &str,
        item: &str,
        secrets: Vec<(String, SecretField)>,
        remember: bool,
    ) -> Result<Vec<String>, String> {
        if secrets.is_empty() {
            return Ok(Vec::new());
        }
        let failed = |error: String| {
            tracing::warn!("Secrets of a password manager could not be redacted: {error}");
            format!("{FAILED}: {error}")
        };
        // The request this belongs to has to know them for its own answer.
        let context = match secret_context::current() {
            Some(context) => context,
            None => (self.references)(client).ok_or(FAILED)?,
        };
        let known = self.known.clone();
        let (source, item) = (source.to_string(), item.to_string());
        let work = move || {
            if remember {
                let fields = secrets.iter().map(|(field, secret)| (&item, field, secret));
                remember_all(&known, &source, fields)?;
            } else {
                for (_, secret) in &secrets {
                    known.note_code(secret.expose_to_redact(), &source);
                }
            }
            let values: Vec<_> = secrets
                .iter()
                .map(|(_, secret)| secret.expose_to_redact())
                .collect();
            let references = context.references(&values).map_err(|e| e.to_string())?;
            if references.len() != values.len() {
                return Err("a reference is missing".to_string());
            }
            Ok(references)
        };
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(failed)
    }

    pub async fn item(&self, client: &str, source: &str, item: &Item) -> Result<Value, String> {
        let secrets: Vec<_> = item
            .secrets()
            .map(|(name, secret)| (name.to_string(), secret.clone()))
            .collect();
        let references = self
            .redact(client, source, &item.summary.id, secrets, true)
            .await?;
        let mut references = references.into_iter();
        let mut fields = Map::new();
        for field in &item.fields {
            let value = match &field.value {
                FieldValue::Text(text) => text.clone(),
                FieldValue::Secret(_) => references.next().ok_or(FAILED)?,
            };
            fields.insert(field.name.clone(), Value::String(value));
        }
        let mut answer = serde_json::to_value(&item.summary).map_err(|e| e.to_string())?;
        answer["fields"] = Value::Object(fields);
        if !item.attachments.is_empty() {
            answer["attachments"] = json!(item.attachments);
        }
        Ok(answer)
    }

    /// A code that is of no use in a minute is not remembered: others with
    /// the same digits would be redacted for good.
    pub async fn code(
        &self,
        client: &str,
        source: &str,
        item: &str,
        code: SecretField,
    ) -> Result<String, String> {
        let secrets = vec![("code".to_string(), code)];
        let references = self.redact(client, source, item, secrets, false).await?;
        references.into_iter().next().ok_or_else(|| FAILED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A note with an address in it must not make LocalRouter redact the
    /// address everywhere for good.
    #[test]
    fn ordinary_text_is_not_redacted_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let known = KnownSecrets::open(dir.path().join("known.db"), storage);
        let item = "1".to_string();
        let fields = [
            ("notes", "me@example.com"),
            ("backup app", "Google Authenticator"),
            ("password", "quiet marble"),
            ("earlier password", "me@example.org"),
            ("PIN", "1234"),
            ("API key", "k3Jx-92hsQ-77aP"),
        ];
        let fields = fields.map(|(name, value)| (name.to_string(), SecretField::new(value)));
        let secrets = fields.iter().map(|(name, value)| (&item, name, value));
        assert_eq!(remember_all(&known, "bw", secrets), Ok(3));
        for (name, value) in &fields {
            let value = value.expose_to_redact();
            let redacted = ["password", "earlier password", "API key"].contains(&name.as_str());
            assert_eq!(known.found_in(value), redacted, "{name}");
            let origins = known.origins_of(value).unwrap();
            assert_eq!(origins[0].field, *name);
        }
    }
}
