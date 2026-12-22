//! How a UI finds and enters a server run by the same user on the same
//! machine: the server leaves its address and a token in its config
//! directory, readable by that user only.

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "control-endpoint.json";

/// Contents of the file. It exists while the server listens.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointFile {
    pub url: String,
    /// Full control, valid until the server stops.
    pub token: String,
    /// Of the certificate, for an `https` address.
    #[serde(default)]
    pub fingerprint: Option<String>,
    pub pid: u32,
    pub version: String,
}

impl std::fmt::Debug for EndpointFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointFile")
            .field("url", &self.url)
            .field("pid", &self.pid)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl EndpointFile {
    pub fn read(config_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(config_dir.join(FILE_NAME)).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn write(&self, config_dir: &Path) -> std::io::Result<()> {
        // Never reuse an existing file: its permissions may be wider.
        Self::remove(config_dir);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(config_dir.join(FILE_NAME))?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())
    }

    pub fn remove(config_dir: &Path) {
        let _ = std::fs::remove_file(config_dir.join(FILE_NAME));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_round_trips_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = EndpointFile {
            url: "http://127.0.0.1:3627".into(),
            token: "secret".into(),
            fingerprint: None,
            pid: 7,
            version: "1".into(),
        };
        std::fs::write(dir.path().join(FILE_NAME), "old").unwrap();
        endpoint.write(dir.path()).unwrap();
        assert_eq!(EndpointFile::read(dir.path()), Some(endpoint.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!format!("{endpoint:?}").contains("secret"));
        EndpointFile::remove(dir.path());
        assert_eq!(EndpointFile::read(dir.path()), None);
    }
}
