//! Safety model implementations
//!
//! Each model handles its own prompt template and output parsing.

pub mod custom;
pub mod granite_guardian;
pub mod llama_guard;
pub mod mistral_moderation;
pub mod nemotron;
pub mod openai_moderation;
pub mod shield_gemma;

use crate::safety_model::FlaggedCategory;

/// Error for an answer that says neither safe nor unsafe. It does not quote
/// the answer, which may repeat the checked text.
const UNPARSEABLE_ANSWER: &str = "unparseable guard answer";

/// Combine the checks of a model that is asked about one category at a time
/// into the flagged categories and a summary of all answers.
///
/// Fails if a check failed and no other one flagged the content: it is not
/// cleared then.
fn combine_category_checks<'a>(
    results: impl IntoIterator<Item = (&'a str, Result<Option<FlaggedCategory>, String>)>,
) -> Result<(Vec<FlaggedCategory>, String), String> {
    let mut flagged = Vec::new();
    let mut summary = Vec::new();
    let mut errors = Vec::new();
    for (label, result) in results {
        match result {
            Ok(Some(category)) => {
                let confidence = category.confidence.unwrap_or(0.0);
                summary.push(format!("{label}: UNSAFE ({confidence:.2})"));
                flagged.push(category);
            }
            Ok(None) => summary.push(format!("{label}: safe")),
            Err(e) => {
                summary.push(format!("{label}: error ({e})"));
                errors.push(e);
            }
        }
    }
    match errors.first() {
        Some(first) if flagged.is_empty() => Err(format!(
            "{} of {} category checks failed: {first}",
            errors.len(),
            summary.len()
        )),
        _ => Ok((flagged, summary.join("\n"))),
    }
}
