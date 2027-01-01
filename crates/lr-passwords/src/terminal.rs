//! Programs that ask their questions only in a terminal.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use zeroize::Zeroizing;

use crate::program::without_escapes;
use crate::{Error, Result};

/// More than any dialog; what comes after it is not kept.
const MAX_SHOWN: usize = 1024 * 1024;
/// Wide enough that no line of a dialog is broken.
const SIZE: PtySize = PtySize {
    rows: 200,
    cols: 1000,
    pixel_width: 0,
    pixel_height: 0,
};

/// A program in a terminal of its own, which nobody sees. It ends with this.
pub(crate) struct Terminal {
    child: Option<Box<dyn Child + Send + Sync>>,
    keys: Box<dyn Write + Send>,
    shown: Arc<Mutex<Zeroizing<Vec<u8>>>>,
    reading: std::thread::JoinHandle<()>,
    /// The program is hung up on once this is gone.
    _terminal: Mutex<Box<dyn MasterPty + Send>>,
}

impl Terminal {
    /// Blocks for a moment.
    pub(crate) fn start(command: &std::process::Command) -> Result<Self> {
        let failed = |e: &dyn std::fmt::Display| Error::Failed(format!("No terminal: {e}"));
        let pair = native_pty_system().openpty(SIZE).map_err(|e| failed(&e))?;
        let mut builder = CommandBuilder::new(command.get_program());
        builder.args(command.get_args());
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => builder.env(name, value),
                None => builder.env_remove(name),
            }
        }
        // Without it, the home directory would be used.
        if let Ok(dir) = std::env::current_dir() {
            builder.cwd(dir);
        }
        let mut output = pair.master.try_clone_reader().map_err(|e| failed(&e))?;
        let keys = pair.master.take_writer().map_err(|e| failed(&e))?;
        let child = pair.slave.spawn_command(builder);
        let child = child.map_err(|e| Error::Failed(format!("Could not start it: {e}")))?;
        drop(pair.slave);
        let shown = Arc::new(Mutex::new(Zeroizing::new(Vec::new())));
        let all = shown.clone();
        Ok(Self {
            child: Some(child),
            keys,
            shown,
            reading: std::thread::spawn(move || {
                let mut buffer = Zeroizing::new([0u8; 4096]);
                while let Ok(read @ 1..) = output.read(&mut buffer[..]) {
                    let mut all = all.lock();
                    if all.len() < MAX_SHOWN {
                        all.extend_from_slice(&buffer[..read]);
                    }
                }
            }),
            _terminal: Mutex::new(pair.master),
        })
    }

    /// Everything it has shown, and what was typed and is visible.
    pub(crate) fn shown(&self) -> Zeroizing<String> {
        let shown = self.shown.lock();
        Zeroizing::new(without_escapes(&String::from_utf8_lossy(&shown)))
    }

    /// Type a line, and press Enter.
    pub(crate) fn enter(&mut self, line: &str) -> Result<()> {
        let keys = Zeroizing::new(format!("{line}\r"));
        self.press(&keys)
    }

    pub(crate) fn press(&mut self, keys: &str) -> Result<()> {
        let typed = self.keys.write_all(keys.as_bytes());
        typed
            .and_then(|()| self.keys.flush())
            .map_err(|_| Error::Failed("The sign-in has ended. Start again".into()))
    }

    /// Whether it has ended, and everything it showed can be read.
    pub(crate) async fn ended(&mut self) -> bool {
        let Some(child) = &mut self.child else {
            return true;
        };
        if matches!(child.try_wait(), Ok(None)) {
            return false;
        }
        self.child = None;
        // On Windows, and if it left a program behind, there is no end to read.
        for _ in 0..50 {
            if self.reading.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // It may take a moment to end.
            std::thread::spawn(move || {
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_program_in_a_terminal() {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", "test -t 0 && test -t 1 && printf 'Name: '; read name; echo \"Hello $name$LR_TEST\""])
            .env("LR_TEST", "!");
        let mut terminal = Terminal::start(&command).unwrap();
        while !terminal.shown().ends_with("Name: ") {
            assert!(!terminal.ended().await, "{}", *terminal.shown());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        terminal.enter("me").unwrap();
        while !terminal.ended().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(terminal.shown().contains("Hello me!"));
        assert!(terminal.ended().await);
    }

    #[tokio::test]
    async fn it_ends_when_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "echo $$ > \"$0\"; read x"]).arg(&file);
        let terminal = Terminal::start(&command).unwrap();
        let pid = loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text.ends_with('\n') {
                break text.trim().to_string();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let alive = || {
            let found = std::process::Command::new("kill")
                .args(["-0", &pid])
                .output();
            found.unwrap().status.success()
        };
        assert!(alive());
        drop(terminal);
        for _ in 0..400 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it goes on");
    }
}
