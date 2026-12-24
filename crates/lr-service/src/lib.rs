//! Runs a program as a background service of the current user: a launchd
//! agent on macOS, a systemd user unit on Linux, a program started at login
//! on Windows. None of them needs administrator rights.
//!
//! The calls block, some of them for as long as the program takes to stop.

#[cfg(any(target_os = "macos", test))]
mod launchd;
pub mod log;
pub mod stop;
#[cfg(any(target_os = "linux", test))]
mod systemd;
#[cfg(any(windows, test))]
mod windows;

use std::path::PathBuf;

/// What to run, and under which name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Tells installations for different configuration folders apart, e.g.
    /// `-dev`. Empty for the usual one.
    pub suffix: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Set for the program. Not on Windows, where the system keeps only a
    /// command line.
    pub env: Vec<(String, String)>,
    /// How to ask the program to stop where there are no signals; see
    /// [`stop`].
    pub stop_file: PathBuf,
}

/// Why this system cannot run a service, if it cannot.
pub fn unsupported() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if !std::path::Path::new("/run/systemd/system").is_dir() {
        return Some("The background service needs systemd, which this system does not use.");
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    return Some("This system is not supported.");
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    None
}

#[cfg(target_os = "macos")]
use launchd::Launchd as System;
#[cfg(target_os = "linux")]
use systemd::Systemd as System;
#[cfg(windows)]
use windows::RunKey as System;

/// What each system implements.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
trait Manager {
    /// The registration on this machine, if there is one.
    fn registered(service: &Service) -> Option<String>;
    /// The registration [`Self::register`] would write.
    fn registration(service: &Service) -> String;
    fn register(service: &Service) -> Result<(), String>;
    fn unregister(service: &Service) -> Result<(), String>;
    fn start(service: &Service) -> Result<(), String>;
    /// Also succeeds when it does not run.
    fn stop(service: &Service) -> Result<(), String>;
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
impl Service {
    pub fn is_installed(&self) -> bool {
        System::registered(self).is_some()
    }

    /// Whether what is installed is this service, unchanged.
    pub fn is_current(&self) -> bool {
        System::registered(self).is_some_and(|text| text == System::registration(self))
    }

    /// Register the service, to be started at login. Does not start it.
    pub fn install(&self) -> Result<(), String> {
        System::register(self)
    }

    pub fn start(&self) -> Result<(), String> {
        System::start(self)
    }

    /// Ask the program to stop. It may take a while to end after this.
    pub fn stop(&self) -> Result<(), String> {
        System::stop(self)
    }

    /// Unregister the service. Stop it first.
    pub fn remove(&self) -> Result<(), String> {
        System::unregister(self)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl Service {
    pub fn is_installed(&self) -> bool {
        false
    }
    pub fn is_current(&self) -> bool {
        false
    }
    pub fn install(&self) -> Result<(), String> {
        Err("This system is not supported.".into())
    }
    pub fn start(&self) -> Result<(), String> {
        self.install()
    }
    pub fn stop(&self) -> Result<(), String> {
        Ok(())
    }
    pub fn remove(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Run a program of the system and return what it prints.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let mut command = std::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null());
    // An AppImage points these at its own libraries, which break the
    // system's programs.
    for name in ["LD_LIBRARY_PATH", "LD_PRELOAD"] {
        command.env_remove(name);
    }
    let failed = |reason: String| format!("{program} {} failed: {reason}", args.join(" "));
    let output = command.output().map_err(|e| failed(e.to_string()))?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() {
        return Ok(text(&output.stdout));
    }
    Err(failed(match text(&output.stderr) {
        reason if reason.is_empty() => output.status.to_string(),
        reason => reason,
    }))
}

/// Write a file of the user, making its folder if needed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write(path: &std::path::Path, text: &str) -> Result<(), String> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, text))
        .map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn remove_file(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Cannot remove {}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "The home folder is unknown".into())
}

#[cfg(test)]
fn example() -> Service {
    Service {
        suffix: "-dev".into(),
        program: "/Applications/Local & Router.app/Contents/MacOS/localrouter".into(),
        args: vec!["--server".into()],
        env: vec![("LOCALROUTER_ENV".into(), "de\"v 100%".into())],
        stop_file: "/tmp/server.stop".into(),
    }
}
