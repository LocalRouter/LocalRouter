//! What LocalRouter itself has to remember about a sign-in, next to the files
//! of the program.

use std::path::Path;

use serde::{de::DeserializeOwned, Serialize};

use crate::program::create_private;
use crate::{Error, Result};

const FILE: &str = "account.json";

pub(crate) fn read<T: DeserializeOwned>(dir: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()
}

pub(crate) fn write(dir: &Path, account: &impl Serialize) -> Result<()> {
    create_private(dir)?;
    let text = serde_json::to_vec(account).map_err(|e| Error::Failed(e.to_string()))?;
    std::fs::write(dir.join(FILE), text).map_err(|e| Error::Failed(e.to_string()))
}

pub(crate) fn remove(dir: &Path) -> Result<()> {
    match std::fs::remove_file(dir.join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(Error::Failed(error.to_string()))
        }
        _ => Ok(()),
    }
}
