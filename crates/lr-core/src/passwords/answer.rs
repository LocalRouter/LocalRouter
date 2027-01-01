//! What a client gets to see of an item: a reference where a secret is.

use std::sync::Arc;

use lr_passwords::{FieldValue, Item, SecretField};
use lr_secret_scanner::known::{Added, KnownSecrets, Origin};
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
                let origin = |field: &String| Origin {
                    source: source.clone(),
                    item: item.clone(),
                    field: field.clone(),
                };
                let entries: Vec<_> = secrets
                    .iter()
                    .map(|(field, secret)| (secret.expose_to_redact(), origin(field)))
                    .collect();
                let added = known.add(&entries)?;
                let unsuitable: Vec<_> = std::iter::zip(entries, added)
                    .filter(|(_, added)| *added == Added::Unsuitable)
                    .map(|(entry, _)| entry)
                    .collect();
                if !unsuitable.is_empty() {
                    known.note_unsuitable(&unsuitable)?;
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
