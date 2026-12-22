//! Locks on a config directory: one for its core, one for its desktop app.
//!
//! Two cores on the same directory would overwrite each other's settings,
//! metrics and usage state. A lock is held on an open file, so it goes
//! away with the process however that ends.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

/// Held by the core that uses the directory.
pub(crate) const CORE: &str = "core.lock";

pub struct DirLock {
    /// `None` where the file system has no locks.
    _file: Option<File>,
}

/// Another process holds the lock.
#[derive(Debug)]
pub struct InUse;

impl DirLock {
    /// Take the lock `name` of `dir`, waiting up to `patience` for a process
    /// that is shutting down.
    pub fn acquire(dir: &Path, name: &str, patience: Duration) -> Result<Self, InUse> {
        let path = dir.join(name);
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
        let first = DirLock::acquire(dir.path(), CORE, Duration::ZERO).unwrap();
        assert!(DirLock::acquire(dir.path(), CORE, Duration::ZERO).is_err());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        assert!(DirLock::acquire(dir.path(), CORE, Duration::from_secs(5)).is_ok());
        release.join().unwrap();
    }
}
