//! Running a core as a process of its own: `localrouterd`, and the desktop
//! app's background service.

use std::path::PathBuf;
use std::time::Duration;

use lr_api_keys::handover;

use crate::api::ControlOptions;
use crate::lock::{self, DirLock};
use crate::Core;

/// On Linux the system keychain is the kernel's keyring, which is emptied when
/// the user logs out or the machine restarts. A service must outlive both, so
/// credentials go to a file only its user can read, with those the desktop app
/// already has. Call this before anything else runs.
pub fn use_file_keychain() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let taken = match std::env::var("LOCALROUTER_KEYCHAIN").as_deref() {
        Err(std::env::VarError::NotPresent) => take_over_credentials(handover::to_file),
        Ok("file") => take_over_credentials(handover::stay_in_file),
        _ => return,
    };
    if let Err(e) = taken {
        // Nothing logs yet.
        eprintln!("The desktop app's credentials are not available here: {e}");
    }
    std::env::set_var("LOCALROUTER_KEYCHAIN", "file");
}

/// Not while a core uses them, which would go on writing to the keyring.
fn take_over_credentials(take_over: fn() -> lr_types::AppResult<()>) -> lr_types::AppResult<()> {
    let dir = lr_utils::paths::config_dir()?;
    match DirLock::acquire(&dir, lock::CORE, Duration::ZERO) {
        Ok(_unused) => take_over(),
        Err(_) => Ok(()),
    }
}

/// Run a core until the process is asked to stop: by a signal, or with
/// [`lr_service::stop`] when given a `stop_file`. `started` is called once
/// the core runs.
///
/// Blocks; must not be called from async code.
pub fn run(
    options: ControlOptions,
    stop_file: Option<PathBuf>,
    started: impl FnOnce(&Core),
) -> anyhow::Result<()> {
    // Listen first: a request may arrive while the core starts.
    let signals = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let stop = signals.block_on(async { stop_signal() })?;
    let stop = signals.spawn(stop);
    let (asked, request) = tokio::sync::oneshot::channel();
    // Kept until the end: dropping it would count as a request.
    let mut asked = Some(asked);
    if let Some(file) = stop_file {
        let asked = asked.take();
        std::thread::spawn(move || {
            lr_service::stop::wait(&file);
            asked.map(|asked| asked.send(()))
        });
    }
    // As in the desktop app: runs alongside the start.
    lr_utils::binary::warm_shell_env();

    let core = Core::start(options)?;
    started(&core);
    signals.block_on(async {
        tokio::select! {
            stopped = stop => stopped,
            _ = request => Ok(()),
        }
    })?;
    core.shutdown();
    Ok(())
}

/// Resolves when the process is asked to stop.
fn stop_signal() -> std::io::Result<impl std::future::Future<Output = ()> + Send + 'static> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        })
    }
    #[cfg(not(unix))]
    Ok(async {
        // Without a console there is nothing to listen to.
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    })
}
