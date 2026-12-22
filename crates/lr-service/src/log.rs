//! The log file of a program without a terminal.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Up to twice this much is kept: the file, and the one before it.
const LIMIT: u64 = 5 * 1024 * 1024;

/// Appends to a file, and starts a new one when it is full.
pub struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    limit: u64,
}

fn previous(path: &Path) -> PathBuf {
    path.with_extension("previous.log")
}

impl LogFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::with_limit(path, LIMIT)
    }

    fn with_limit(path: &Path, limit: u64) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path: path.to_path_buf(),
            file,
            size,
            limit,
        })
    }

    fn start_new(&mut self) -> io::Result<()> {
        std::fs::rename(&self.path, previous(&self.path))?;
        *self = Self::with_limit(&self.path, self.limit)?;
        Ok(())
    }
}

impl Write for LogFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size + bytes.len() as u64 > self.limit {
            // Better a large file than none.
            let _ = self.start_new();
        }
        let written = self.file.write(bytes)?;
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// How large the file is now, for [`last_error_since`].
pub fn position(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |file| file.len())
}

/// The last error logged after `position`.
pub fn last_error_since(path: &Path, position: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    // Smaller: a new file was started.
    if file.metadata().ok()?.len() >= position {
        file.seek(SeekFrom::Start(position)).ok()?;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let error = text.lines().rev().find_map(|line| {
        let (_, message) = line.split_once(" ERROR ")?;
        // After the module that logged it.
        Some(message.split_once(": ").map_or(message, |(_, m)| m))
    })?;
    Some(error.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_file_is_kept_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/server.log");
        let mut log = LogFile::with_limit(&path, 10).unwrap();
        for line in ["first\n", "second\n", "third\n"] {
            log.write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third\n");
        let kept = std::fs::read_to_string(previous(&path)).unwrap();
        assert_eq!(kept, "second\n");
        // Continues where another process left off.
        let mut log = LogFile::with_limit(&path, 10).unwrap();
        log.write_all(b"4th\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third\n4th\n");
    }

    #[test]
    fn the_last_error_of_this_start_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        assert_eq!(last_error_since(&path, position(&path)), None);
        std::fs::write(&path, "2026 ERROR lr_core: old\n").unwrap();
        let start = position(&path);
        assert_eq!(last_error_since(&path, start), None);
        let mut log = LogFile::open(&path).unwrap();
        log.write_all(
            b"2026  INFO lr_core: fine\n2026 ERROR lr_core::a: port 1: in use\n2026  WARN x: y\n",
        )
        .unwrap();
        assert_eq!(
            last_error_since(&path, start).as_deref(),
            Some("port 1: in use")
        );
        // The file was replaced by a shorter one.
        std::fs::write(&path, "1 ERROR a: b\n").unwrap();
        assert_eq!(last_error_since(&path, start).as_deref(), Some("b"));
    }
}
