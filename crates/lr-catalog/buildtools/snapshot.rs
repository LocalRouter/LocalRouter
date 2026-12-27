// The committed snapshot of the models.dev catalog.
//
// It is what a build falls back to when models.dev does not answer usefully,
// so only a response that yields models may replace it.

use super::models::{flatten_models, FlattenedModel, ModelsDevResponse};
use std::fs;
use std::path::Path;

/// The models in a models.dev response. One without any is an error.
pub fn parse(body: &str) -> Result<Vec<FlattenedModel>, Box<dyn std::error::Error>> {
    let models = flatten_models(serde_json::from_str::<ModelsDevResponse>(body)?);
    if models.is_empty() {
        return Err("The catalog contains no models".into());
    }
    Ok(models)
}

/// Make `body` the snapshot at `path` and return its models. If the build
/// could not use it, the snapshot stays as it is.
pub fn store_response(
    path: &Path,
    body: &str,
) -> Result<Vec<FlattenedModel>, Box<dyn std::error::Error>> {
    let models = parse(body)?;
    // Never a half-written snapshot, whatever interrupts the build.
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, body)?;
    fs::rename(&temporary, path)?;
    Ok(models)
}
