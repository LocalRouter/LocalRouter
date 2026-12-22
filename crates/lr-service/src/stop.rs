//! Stopping a program without signals, for Windows: a file asks it to, and
//! the program removes the file to say that it does.

use std::path::Path;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(250);
/// The program looks for the file far more often.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// Ask the program that waits at `file` to stop. When none does, there is
/// nothing to stop.
pub fn request(file: &Path) -> Result<(), String> {
    std::fs::write(file, []).map_err(|e| format!("Cannot write {}: {e}", file.display()))?;
    let deadline = Instant::now() + ANSWER_WAIT;
    while file.exists() && Instant::now() < deadline {
        std::thread::sleep(POLL);
    }
    // Must not stop the next one.
    let _ = std::fs::remove_file(file);
    Ok(())
}

/// Return once the program is asked to stop. An earlier request does not
/// count.
pub fn wait(file: &Path) {
    let _ = std::fs::remove_file(file);
    while !(file.exists() && std::fs::remove_file(file).is_ok()) {
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_the_program_that_waits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.stop");
        // Left behind by someone else.
        std::fs::write(&file, []).unwrap();
        let waiting = std::thread::spawn({
            let file = file.clone();
            move || wait(&file)
        });
        std::thread::sleep(POLL * 2);
        assert!(!waiting.is_finished());
        let asked = Instant::now();
        request(&file).unwrap();
        assert!(asked.elapsed() < ANSWER_WAIT);
        waiting.join().unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn without_a_program_nothing_is_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.stop");
        request(&file).unwrap();
        assert!(!file.exists());
    }
}
