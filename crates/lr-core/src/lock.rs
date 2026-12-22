//! One running core per config directory.
//!
//! Two cores on the same directory would overwrite each other's settings,
//! metrics and usage state. The lock is held on an open file, so it goes
//! away with the process however that ends.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

const LOCK_FILE: &str = "core.lock";

pub(crate) struct DirLock {
    /// `None` where the file system has no locks.
    _file: Option<File>,
}

/// Another core already uses the directory.
#[derive(Debug)]
pub(crate) struct InUse;

impl DirLock {
    /// Lock `dir`, waiting up to `patience` for a core that is shutting down
    /// (an app restarting itself starts before its predecessor has exited).
    pub fn acquire(dir: &Path, patience: Duration) -> Result<Self, InUse> {
        let path = dir.join(LOCK_FILE);
        let file = std::fs::create_dir_all(dir)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(&path));
        let file = match file {
            Ok(file) => file,
            Err(e) => {
                tracing::warn!("Cannot open {}: {e}", path.display());
                return Ok(Self { _file: None });
            }
        };
        let deadline = Instant::now() + patience;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: Some(file) }),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(TryLockError::WouldBlock) => return Err(InUse),
                Err(TryLockError::Error(e)) => {
                    tracing::warn!("Cannot lock {}: {e}", path.display());
                    return Ok(Self { _file: None });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_is_locked_once_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let first = DirLock::acquire(dir.path(), Duration::ZERO).unwrap();
        assert!(DirLock::acquire(dir.path(), Duration::ZERO).is_err());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        assert!(DirLock::acquire(dir.path(), Duration::from_secs(5)).is_ok());
        release.join().unwrap();
    }
}
