//! The background service: this program as a server that outlives the app.
//!
//! It runs with `--server` and uses the same configuration directory as the
//! built-in server, so only one of the two can run. While it is installed the
//! app never starts its own.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lr_control::{probe_certificate, Client, EndpointFile, ServerInfo};
use lr_core::control::commands_monitor::GatewayActivity;
use lr_core::lock::{self, DirLock};
use lr_service::{log, Service};
use lr_utils::install_source::{self, InstallSource};
use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;
use tracing::{error, info, warn};

use super::{
    enter, local_endpoint, target, Backend, ConnectionState, ConnectionStatus, Route, ServerEntry,
    ServerKind, Session,
};

pub(super) const NAME: &str = "Background service";
pub const ARGUMENT: &str = "--server";
/// Starts the last line a service that cannot run writes to its log.
pub const START_FAILED: &str = "The server did not start: ";

/// How long a new service may take to answer.
const START_WAIT: Duration = Duration::from_secs(45);
/// How long a server may take to stop its MCP servers and agents.
const STOP_WAIT: Duration = Duration::from_secs(75);
/// At login the service and the app start together.
const LOGIN_WAIT: Duration = Duration::from_secs(60);
/// How long the service may take to begin starting.
const START_GRACE: Duration = Duration::from_secs(5);
/// How long the service may take to say how busy it is.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// How often to look whether a service that is to restart became idle.
const IDLE_POLL: Duration = Duration::from_secs(10);

/// As shown in the UI.
#[derive(Debug, Clone, Serialize)]
pub struct BackgroundService {
    /// Why it cannot be installed from this app; `None` when it can.
    pub unavailable: Option<String>,
    pub installed: bool,
    pub running: bool,
    /// Of the running server.
    pub version: Option<String>,
}

/// The service for this app and configuration directory.
struct Definition {
    service: Service,
    unavailable: Option<String>,
}

fn definition() -> Result<Definition, String> {
    let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("This program has no path: {e}"))?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let program = program(install_source::current(), &exe, appimage);
    let unavailable = lr_service::unsupported()
        .map(String::from)
        .or_else(|| program.as_ref().err().cloned());
    let given = |name: &str| Some((name.to_string(), std::env::var(name).ok()?));
    // What leads the service to the same directory and credentials.
    let env = ["HOME", "LOCALROUTER_ENV", "LOCALROUTER_KEYCHAIN"];
    let mut env: Vec<_> = env.into_iter().filter_map(given).collect();
    let mut args = vec![ARGUMENT.to_string()];
    if cfg!(windows) {
        // `HOME` means nothing there.
        env.retain(|(name, _)| name != "HOME");
        for (name, value) in env.drain(..) {
            args.extend(["--env".into(), format!("{name}={value}")]);
        }
    }
    Ok(Definition {
        service: Service {
            suffix: suffix(&dir),
            program: program.unwrap_or(exe),
            args,
            env,
            stop_file: stop_file(&dir),
        },
        unavailable,
    })
}

pub fn stop_file(config_dir: &Path) -> PathBuf {
    config_dir.join("server.stop")
}

pub fn log_file(config_dir: &Path) -> PathBuf {
    config_dir.join("logs/server.log")
}

/// What tells the services of several configuration directories apart.
fn suffix(config_dir: &Path) -> String {
    let name = config_dir.file_name().unwrap_or_default().to_string_lossy();
    let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    let environment = name.strip_prefix(".localrouter").unwrap_or(&name);
    environment.chars().map(safe).collect()
}

/// The path under which this app can still be started after a restart or an
/// update, or why there is none.
fn program(
    source: InstallSource,
    exe: &Path,
    appimage: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let label = source.label();
    let path = exe.to_string_lossy();
    match source {
        InstallSource::Flatpak | InstallSource::Snap | InstallSource::Docker => Err(format!(
            "The {label} package of LocalRouter cannot install a service on this system. \
             Use localrouterd instead."
        )),
        InstallSource::Nix => {
            Err("Nix manages services itself. Use the localrouterd package of the flake.".into())
        }
        InstallSource::AppImage => appimage.ok_or_else(|| "The AppImage has no path.".into()),
        _ if path.contains("/AppTranslocation/") || path.starts_with("/Volumes/") => {
            Err("Move LocalRouter to the Applications folder and open it again.".into())
        }
        // The kernel's note after an update replaced the running program.
        _ => Ok(path
            .strip_suffix(" (deleted)")
            .map_or_else(|| exe.to_path_buf(), PathBuf::from)),
    }
}

/// The server process of this user on this machine, if it answers.
pub async fn running_local_server() -> Option<EndpointFile> {
    let endpoint = local_endpoint()?;
    // The file outlives a server that was killed.
    probe_certificate(&endpoint.url, endpoint.fingerprint.as_deref())
        .await
        .ok()?;
    Some(endpoint)
}

/// Run what blocks on the system's service manager.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|e| e.to_string())?
}

/// Stop the service and return once its directory is free.
fn stop(service: &Service) -> Result<(), String> {
    service.stop()?;
    let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
    DirLock::acquire(&dir, lock::CORE, STOP_WAIT)
        .map(drop)
        .map_err(|_| "The server on this computer does not stop".into())
}

/// Install the service as defined now and start it anew.
async fn renew(
    backend: &Backend,
    service: &Service,
    entry: &ServerEntry,
) -> Result<(Client, ServerInfo), String> {
    let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
    let log_file = log_file(&dir);
    let service = service.clone();
    let log_start = {
        let log_file = log_file.clone();
        blocking(move || {
            stop(&service)?;
            service.install()?;
            let log_start = log::position(&log_file);
            service.start().map(|()| log_start)
        })
        .await?
    };
    answered(backend, entry, &log_file, log_start).await
}

/// Wait until a server that was just started answers, or says in its log,
/// from `log_start` on, why it does not.
pub(super) async fn answered(
    backend: &Backend,
    entry: &ServerEntry,
    log_file: &Path,
    log_start: u64,
) -> Result<(Client, ServerInfo), String> {
    let failed = async {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let error = log::last_error_since(log_file, log_start).unwrap_or_default();
            if let Some(reason) = error.strip_prefix(START_FAILED) {
                return reason.to_string();
            }
        }
    };
    tokio::select! {
        answer = wait_for_answer(backend, entry, START_WAIT) => answer.map_err(|e| {
            log::last_error_since(log_file, log_start).unwrap_or(e)
        }),
        reason = failed => Err(reason),
    }
}

/// Whether a server uses the configuration directory, or is about to.
fn is_directory_used() -> bool {
    lr_utils::paths::config_dir()
        .is_ok_and(|dir| DirLock::acquire(&dir, lock::CORE, Duration::ZERO).is_err())
}

async fn wait_for_answer(
    backend: &Backend,
    entry: &ServerEntry,
    patience: Duration,
) -> Result<(Client, ServerInfo), String> {
    let deadline = Instant::now() + patience;
    loop {
        match enter(&backend.store, entry).await {
            Ok(entered) => return Ok(entered),
            Err(e) if Instant::now() >= deadline => return Err(e.to_string()),
            Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
}

impl Backend {
    pub async fn background_service(&self) -> Result<BackgroundService, String> {
        let Definition {
            service,
            unavailable,
        } = definition()?;
        let installed = service.is_installed();
        let running = if installed {
            running_local_server().await
        } else {
            None
        };
        Ok(BackgroundService {
            unavailable,
            installed,
            running: running.is_some(),
            version: running.map(|endpoint| endpoint.version),
        })
    }

    /// Whether the server of this computer is the background service.
    pub(super) fn has_service() -> bool {
        definition().is_ok_and(|definition| definition.service.is_installed())
    }

    /// Move the server of this computer into the background service and
    /// control it there. On failure everything is as before.
    pub async fn install_service(self: &Arc<Self>) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let Definition {
            service,
            unavailable,
        } = definition()?;
        if let Some(reason) = unavailable {
            return Err(reason);
        }
        // The window sends a command again when it reloads before the answer,
        // as it does here.
        let status = self.status();
        if service.is_current()
            && status.kind == ServerKind::Local
            && status.state == ConnectionState::Connected
        {
            return Ok(());
        }
        if !service.is_installed() && running_local_server().await.is_some() {
            return Err(
                "Another LocalRouter server runs on this computer with the same settings. \
                 Stop it first."
                    .into(),
            );
        }
        info!("Installing the background service");
        let current = self.store.active();
        let was_builtin = current.kind == ServerKind::Builtin;
        let known = self.store.local();
        let entry = self.store.add_local(NAME)?;
        if was_builtin {
            self.set_route(Route::Starting);
            self.set_status(ConnectionStatus::new(&current, ConnectionState::Connecting));
            self.end_session(Session::None).await;
        }
        let moved = blocking(|| lr_api_keys::handover::to_file().map_err(|e| e.to_string()));
        let started = match moved.await {
            Ok(()) => renew(self, &service, &entry).await,
            Err(e) => Err(e),
        };
        let entered = match started {
            Ok(entered) => entered,
            Err(e) => {
                error!("The background service was not installed: {e}");
                if let Err(e) = discard(service).await {
                    warn!("The background service was not removed cleanly: {e}");
                }
                if known.is_none() {
                    let _ = self.store.remove(&entry.id);
                }
                if was_builtin {
                    if let Err(e) = self.start_builtin(&current).await {
                        error!("The built-in server did not start again: {e}");
                        self.failed(&current, e);
                    }
                }
                return Err(e);
            }
        };
        self.set_route(Route::Starting);
        self.end_session(Session::None).await;
        self.follow(entry.clone(), Some(entered));
        self.switched(&entry);
        Ok(())
    }

    /// Remove the background service and use the built-in server, also when the
    /// app controlled a server elsewhere: this computer's gateway stays up.
    pub async fn remove_service(self: &Arc<Self>) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let service = definition()?.service;
        // Also when the window sends the command again; see `install_service`.
        if !service.is_installed() {
            return Ok(());
        }
        info!("Removing the background service");
        if let Err(e) = discard(service.clone()).await {
            if service.is_installed() {
                return Err(e);
            }
            // The built-in server waits for it a little longer.
            warn!("The background service was not removed cleanly: {e}");
        }
        let builtin = self.store.builtin();
        let started = self.switch_to(&builtin).await;
        if let Err(e) = &started {
            // The service is gone, so this is what is left to retry.
            self.end_session(Session::None).await;
            self.failed(&builtin, e.clone());
            self.switched(&builtin);
        }
        if let Some(local) = self.store.local() {
            self.store.remove(&local.id)?;
        }
        started
    }

    /// Start the background service, again if it runs.
    pub async fn restart_service(self: &Arc<Self>) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let Definition {
            service,
            unavailable,
        } = definition()?;
        if let Some(reason) = unavailable {
            return Err(reason);
        }
        if !service.is_installed() {
            return Err("The background service is not installed".into());
        }
        let entry = self.store.add_local(NAME)?;
        renew(self, &service, &entry).await?;
        if let Session::Remote { retry, .. } = &*self.session.lock() {
            retry.notify_one();
        }
        Ok(())
    }

    /// Bring the service in line with this app after an update or a move of
    /// the app, and start it if it does not run. Waits until no request is in
    /// progress.
    pub async fn repair_service(self: &Arc<Self>) {
        let Ok(Definition {
            service,
            unavailable: None,
        }) = definition()
        else {
            return;
        };
        if !service.is_installed() {
            return;
        }
        let entry = match self.store.add_local(NAME) {
            Ok(entry) => entry,
            Err(e) => return warn!("The background service was not checked: {e}"),
        };
        match self.starting_service(&entry).await {
            Some(version) => {
                if service.is_current() && version == lr_core::VERSION {
                    return;
                }
                info!("The background service runs {version} and restarts");
                while self
                    .service_activity()
                    .await
                    .is_some_and(|a| a.pending_requests > 0)
                {
                    tokio::time::sleep(IDLE_POLL).await;
                }
            }
            None => warn!("The background service does not answer and is started"),
        }
        // It may have been removed meanwhile.
        if service.is_installed() {
            if let Err(e) = self.restart_service().await {
                error!("The background service was not restarted: {e}");
            }
        }
    }

    /// The version of the service, once it answers. `None` when it does not
    /// run, or is not up after a while.
    async fn starting_service(&self, entry: &ServerEntry) -> Option<String> {
        let deadline = Instant::now() + LOGIN_WAIT;
        while Instant::now() < deadline {
            // Whatever version: it may speak another protocol.
            if let Some(endpoint) = running_local_server().await {
                return Some(endpoint.version);
            }
            if wait_for_answer(self, entry, START_GRACE).await.is_err() && !is_directory_used() {
                return None;
            }
        }
        None
    }

    /// How busy the service is, whichever server the app controls. `None`
    /// when it does not say.
    pub(super) async fn service_activity(&self) -> Option<GatewayActivity> {
        let entry = self.store.local()?;
        let client = Client::new(&target(&self.store, &entry).ok()?).ok()?;
        let answer = client.invoke("get_gateway_activity", &Value::Null);
        let json = tokio::time::timeout(ANSWER_WAIT, answer).await.ok()?.ok()?;
        serde_json::from_str(&json).ok()
    }

    /// Free the program for an installer that is about to replace it. Only
    /// Windows locks running programs. The new version starts the service
    /// again; without one, call [`Self::resume_after_failed_update`].
    pub async fn prepare_update(&self) -> Result<(), String> {
        if !cfg!(windows) {
            return Ok(());
        }
        let _switching = self.switching.lock().await;
        let service = definition()?.service;
        if !service.is_installed() {
            return Ok(());
        }
        blocking(move || stop(&service)).await
    }

    pub async fn resume_after_failed_update(self: &Arc<Self>) {
        if cfg!(windows) && Self::has_service() {
            if let Err(e) = self.restart_service().await {
                error!("The background service was not restarted: {e}");
            }
        }
    }
}

/// Stop and unregister the service.
async fn discard(service: Service) -> Result<(), String> {
    blocking(move || {
        let stopped = stop(&service);
        service.remove()?;
        stopped
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_environment_has_its_own_service() {
        let of = |name: &str| suffix(&Path::new("/home/me").join(name));
        assert_eq!(of(".localrouter"), "");
        assert_eq!(of(".localrouter-dev"), "-dev");
        assert_eq!(of(".localrouter-a b/../c"), "c");
        assert_eq!(of(".localrouter-a b"), "-a-b");
    }

    #[test]
    fn the_program_is_found_again_after_an_update() {
        let find = |source, exe: &str| program(source, Path::new(exe), None);
        let deb = find(InstallSource::Debian, "/usr/bin/localrouter (deleted)");
        assert_eq!(deb.unwrap(), Path::new("/usr/bin/localrouter"));
        let app = "/Applications/LocalRouter.app/Contents/MacOS/localrouter";
        assert_eq!(find(InstallSource::Homebrew, app).unwrap(), Path::new(app));
        let image = PathBuf::from("/home/me/LocalRouter.AppImage");
        let mounted = Path::new("/tmp/.mount_LocalRXX/usr/bin/localrouter");
        assert_eq!(
            program(InstallSource::AppImage, mounted, Some(image.clone())).unwrap(),
            image
        );
    }

    #[test]
    fn copies_that_cannot_be_started_later_are_refused() {
        let refused = |source, exe: &str| program(source, Path::new(exe), None).is_err();
        for source in [
            InstallSource::Flatpak,
            InstallSource::Snap,
            InstallSource::Docker,
            InstallSource::Nix,
        ] {
            assert!(refused(source, "/usr/bin/localrouter"), "{source:?}");
        }
        for exe in [
            "/Volumes/LocalRouter/LocalRouter.app/Contents/MacOS/localrouter",
            "/private/var/folders/x/T/AppTranslocation/1/d/LocalRouter.app/Contents/MacOS/localrouter",
        ] {
            assert!(refused(InstallSource::Direct, exe), "{exe}");
        }
    }
}
