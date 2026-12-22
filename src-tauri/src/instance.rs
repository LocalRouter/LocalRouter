//! One running app per config directory: opening it again shows the window of
//! the one that runs.
//!
//! The later process leaves a request in the config directory and exits once
//! the running one has taken it. Without this, the later one would wait for a
//! server that cannot start and show a second tray icon.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lr_core::lock::DirLock;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tracing::{info, warn};

const LOCK: &str = "app.lock";
const REQUEST: &str = "app.show";
/// How long the running app may take to answer. One that hangs or is quitting
/// does not, and this one starts then.
const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// The right to be the one app of a config directory.
pub struct Instance {
    _lock: DirLock,
    dir: PathBuf,
    watcher: Option<RecommendedWatcher>,
}

pub enum Claim {
    /// `None` when the other app holds the right but does not answer.
    Run(Option<Instance>),
    /// The running app shows its window.
    HandedOver,
}

pub fn claim(dir: &Path) -> Claim {
    let first = |lock| {
        let _ = std::fs::remove_file(dir.join(REQUEST));
        Claim::Run(Some(Instance {
            _lock: lock,
            dir: dir.to_path_buf(),
            watcher: None,
        }))
    };
    if let Ok(lock) = DirLock::acquire(dir, LOCK, Duration::ZERO) {
        return first(lock);
    }
    if ask(dir) {
        return Claim::HandedOver;
    }
    match DirLock::acquire(dir, LOCK, Duration::ZERO) {
        Ok(lock) => first(lock),
        Err(_) => {
            warn!("Another LocalRouter app is running but does not answer");
            Claim::Run(None)
        }
    }
}

fn ask(dir: &Path) -> bool {
    let request = dir.join(REQUEST);
    if let Err(e) = std::fs::write(&request, []) {
        warn!("Cannot reach the running LocalRouter app: {e}");
        return false;
    }
    let deadline = Instant::now() + ANSWER_WAIT;
    while Instant::now() < deadline {
        if !request.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // If it is taken just now, that is an answer too.
    std::fs::remove_file(&request).is_err()
}

impl Instance {
    /// Call `show` whenever the app is opened again.
    pub fn on_opened_again(&mut self, show: impl Fn() + Send + 'static) {
        let request = self.dir.join(REQUEST);
        let changed = move |_: notify::Result<notify::Event>| {
            if std::fs::remove_file(&request).is_ok() {
                info!("LocalRouter was opened again");
                show();
            }
        };
        let watcher = notify::recommended_watcher(changed).and_then(|mut watcher| {
            watcher.watch(&self.dir, RecursiveMode::NonRecursive)?;
            Ok(watcher)
        });
        match watcher {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(e) => warn!("Opening LocalRouter again will not show this window: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn opening_again_shows_the_running_app_until_it_quits() {
        let dir = tempfile::tempdir().unwrap();
        // The watcher reports resolved paths.
        let dir = dir.path().canonicalize().unwrap();
        let Claim::Run(Some(mut running)) = claim(&dir) else {
            panic!("nothing else runs");
        };
        // Still starting, or hanging.
        assert!(matches!(claim(&dir), Claim::Run(None)));

        let (shown, times) = mpsc::channel();
        running.on_opened_again(move || shown.send(()).unwrap());
        assert!(matches!(claim(&dir), Claim::HandedOver));
        assert!(times.recv_timeout(Duration::from_secs(5)).is_ok());

        drop(running);
        assert!(matches!(claim(&dir), Claim::Run(Some(_))));
    }
}
