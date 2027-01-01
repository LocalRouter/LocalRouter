//! A value that must not reach a log, a file or a model by accident.

use std::fmt;

use zeroize::Zeroizing;

/// A secret of a vault. There is no `Display` and no `Serialize`, and `Debug`
/// hides it: whoever needs the value has to ask for it by name.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretField(Zeroizing<String>);

impl SecretField {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// The value itself, for putting a reference in its place.
    pub fn expose_to_redact(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretField(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_does_not_show_it() {
        let text = format!("{:?}", SecretField::new("correct horse"));
        assert!(!text.contains("horse"));
    }
}
