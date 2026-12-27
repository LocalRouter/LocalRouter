//! Local Embedded providers: LocalRouter launches and supervises the inference engine
//! itself (llama.cpp, stable-diffusion.cpp, Ollaya, and the older Laya, Kev, Von and
//! Decider providers), with models managed in-app. Engines are installed by the user
//! through their package manager or downloaded by LocalRouter (`lr_engines`).

pub mod decider;
pub mod kev;
pub mod laya;
pub mod llamacpp;
pub mod ollaya;
pub mod ollaya_registry;
pub mod sdcpp;
pub mod von;

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;

use lr_engines::EngineError;
use lr_types::AppError;

pub use decider::{DeciderEmbeddedProvider, DeciderEmbeddedProviderFactory};
pub use kev::{KevEmbeddedProvider, KevEmbeddedProviderFactory};
pub use laya::{LayaEmbeddedProvider, LayaEmbeddedProviderFactory};
pub use llamacpp::{LlamaCppEmbeddedProvider, LlamaCppEmbeddedProviderFactory};
pub use ollaya::{OllayaEmbeddedProvider, OllayaEmbeddedProviderFactory};
pub use sdcpp::{
    set_image_model_backend, ImageModelBackend, ImageModelStatus, SdCppEmbeddedProvider,
    SdCppEmbeddedProviderFactory,
};
pub use von::{VonEmbeddedProvider, VonEmbeddedProviderFactory};

/// State of one model served by a Local Embedded provider.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EmbeddedModelState {
    /// Model id as clients use it (without the provider prefix).
    pub model: String,
    /// The state of the model's process; models without one are omitted
    /// (unloaded).
    pub state: lr_engines::EngineState,
    pub port: Option<u16>,
    pub idle_secs: Option<u64>,
    pub last_error: Option<String>,
}

/// Controls a Local Embedded provider exposes to the app (Load/Unload buttons).
#[async_trait::async_trait]
pub trait EmbeddedControl: Send + Sync {
    /// Start the engine for `model` and wait until it is ready.
    async fn load(&self, model: &str) -> Result<(), AppError>;
    /// Stop the engine serving `model` (it starts again on the next request).
    async fn unload(&self, model: &str) -> Result<(), AppError>;
    /// Models that currently have (or recently had) an engine process.
    fn model_states(&self) -> Vec<EmbeddedModelState>;
    /// Models the engine can serve once downloaded, with their download
    /// state. Empty for engines whose models live in the in-app library
    /// (llama.cpp).
    fn catalog(&self) -> Vec<EmbeddedCatalogModel> {
        Vec::new()
    }
    /// Start downloading `model` in the background (the engine fetches it
    /// from Hugging Face). Requests never download on demand.
    async fn download(&self, model: &str) -> Result<(), AppError> {
        Err(AppError::InvalidParams(format!(
            "'{model}' is managed in the model library, not downloaded by the engine"
        )))
    }
    /// Stop a running download.
    async fn cancel_download(&self, _model: &str) -> Result<(), AppError> {
        Ok(())
    }
    /// Delete a downloaded model (only where [`EmbeddedCatalogModel::removable`]).
    async fn remove_download(&self, model: &str) -> Result<(), AppError> {
        Err(AppError::InvalidParams(format!(
            "'{model}' cannot be removed here"
        )))
    }
}

/// A model a Local Embedded engine downloads itself, with its state.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EmbeddedCatalogModel {
    pub id: String,
    pub name: String,
    /// Approximate download, e.g. "3.8 GB".
    pub download_size: String,
    pub guidance: Option<String>,
    pub downloaded: bool,
    pub downloading: bool,
    /// Why the last download failed, if it did.
    pub download_error: Option<String>,
    /// Download progress 0.0–1.0 while downloading, when known.
    pub progress: Option<f64>,
    /// A downloaded model can be deleted from the Models tab.
    pub removable: bool,
    /// Why the model cannot be downloaded here (e.g. it needs a newer
    /// engine); the Models tab shows this instead of a Download button.
    pub unavailable: Option<String>,
}

/// Health of a Local Embedded provider without starting anything: the
/// engine must be installed and its last serving process must not have
/// failed. Having no model downloaded yet is not a fault.
pub(crate) fn engine_health(
    missing: Option<String>,
    supervisor: &lr_engines::Supervisor,
    key_prefix: &str,
) -> crate::ProviderHealth {
    use crate::HealthStatus;
    let (status, error_message) = if let Some(missing) = missing {
        (HealthStatus::Unhealthy, Some(missing))
    } else if let Some(failed) = supervisor.processes().into_iter().find(|p| {
        p.key.starts_with(key_prefix)
            && !p.key.contains(":download:")
            && p.state == lr_engines::EngineState::Failed
    }) {
        let detail = failed
            .last_error
            .unwrap_or_else(|| "it exited unexpectedly".to_string());
        (
            HealthStatus::Unhealthy,
            Some(format!("The engine failed to run: {detail}")),
        )
    } else {
        (HealthStatus::Healthy, None)
    };
    crate::ProviderHealth {
        status,
        latency_ms: None,
        last_checked: chrono::Utc::now(),
        error_message,
    }
}

/// How long a serving engine may take to answer its warm-up decision.
pub(crate) const WARMUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Send one small decision covering every question type. System One engines
/// load lazily or compile kernels on their first decision (Decider's first
/// answer takes seconds, the next ones about one), so a started engine is
/// warmed up before it counts as loaded.
pub(crate) async fn warm_up(
    handle: &lr_engines::EngineHandle,
    provider: &str,
    timeout: std::time::Duration,
) -> Result<(), AppError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|e| AppError::Internal(format!("http client: {e}")))?;
    let resp = client
        .post(format!("{}/v1/systemone", handle.base_url()))
        .bearer_auth(handle.api_key())
        .json(&serde_json::json!({
            "state": "LocalRouter warm-up",
            "questions": {
                "ready": {"type": "noul", "instructions": "Is this a warm-up request?"},
                "kind": {"type": "choice", "instructions": "What kind of request is this?",
                         "criteria": {"warm_up": "a warm-up", "other": "anything else"}},
                "level": {"type": "score", "instructions": "How ready is the engine?",
                          "criteria": ["not ready", "ready"]}
            }
        }))
        .send()
        .await
        .map_err(|e| {
            AppError::Provider(format!(
                "Provider '{provider}' is unreachable: model warm-up failed: {e}"
            ))
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(AppError::Provider(format!(
            "Provider '{provider}' is unreachable: model warm-up returned {status}: {}",
            body.chars().take(300).collect::<String>()
        )));
    }
    Ok(())
}

/// Engine processes (by key and port) that finished their warm-up. The lock
/// is held during a warm-up so concurrent first requests wait for one.
#[derive(Default)]
pub(crate) struct Warmups {
    warmed: tokio::sync::Mutex<HashMap<String, u16>>,
}

impl Warmups {
    /// Warm up `handle`'s process unless it already was.
    pub(crate) async fn ensure(
        &self,
        handle: &lr_engines::EngineHandle,
        provider: &str,
    ) -> Result<(), AppError> {
        let mut warmed = self.warmed.lock().await;
        if warmed.get(&handle.key) == Some(&handle.port) {
            return Ok(());
        }
        let _lease = handle.lease();
        warm_up(handle, provider, WARMUP_TIMEOUT).await?;
        warmed.insert(handle.key.clone(), handle.port);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn is_warm(&self, key: &str, port: u16) -> bool {
        self.warmed.lock().await.get(key) == Some(&port)
    }
}

/// Environment that keeps a serving engine off the network: models must
/// already be in the Hugging Face cache, so a missing model fails at once
/// instead of downloading during a request.
pub(crate) fn offline_env() -> Vec<(String, String)> {
    [
        ("HF_HUB_OFFLINE", "1"),
        ("TRANSFORMERS_OFFLINE", "1"),
        ("HF_HUB_DISABLE_TELEMETRY", "1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// [`offline_env`] for an engine that runs through uv, which would otherwise
/// look for newer packages whenever its copy of the index is a few minutes
/// old. The download run has put everything needed in uv's cache.
pub(crate) fn uv_offline_env() -> Vec<(String, String)> {
    let mut env = offline_env();
    env.push(("UV_OFFLINE".to_string(), "1".to_string()));
    env
}

/// [`engine_error`] for a serving engine that runs through uv.
pub(crate) fn uv_engine_error(provider: &str, e: EngineError) -> AppError {
    let error = e.to_string();
    // uv: "Packages were unavailable because the network was disabled".
    if error.contains("network was disabled") || error.contains("onnectivity is disabled") {
        return AppError::Provider(format!(
            "Provider '{provider}' is unreachable: its Python packages are not in uv's cache. Run Prepare in the provider's Engine tab."
        ));
    }
    engine_error(provider, e)
}

/// Environment for a download run: the user's token, no telemetry.
pub(crate) fn download_env() -> Vec<(String, String)> {
    let mut env = hf_env();
    env.push(("HF_HUB_DISABLE_TELEMETRY".to_string(), "1".to_string()));
    env
}

/// The error for a request naming a model that has not been downloaded.
pub(crate) fn not_downloaded(provider: &str, model: &str) -> AppError {
    AppError::InvalidParams(format!(
        "Model '{model}' of provider '{provider}' is not downloaded. Download it in LocalRouter under Providers, {provider}, Models."
    ))
}

/// The Hugging Face hub cache the engines use: `HF_HUB_CACHE`, else
/// `HF_HOME/hub`, else `~/.cache/huggingface/hub` (from the user's shell
/// environment, which the engines inherit).
pub(crate) fn hf_hub_cache() -> Option<std::path::PathBuf> {
    let shell = lr_utils::binary::shell_env();
    let var = |k: &str| {
        shell
            .get(k)
            .cloned()
            .or_else(|| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty())
    };
    if let Some(dir) = var("HF_HUB_CACHE") {
        return Some(dir.into());
    }
    if let Some(home) = var("HF_HOME") {
        return Some(std::path::PathBuf::from(home).join("hub"));
    }
    let home = var("HOME").or_else(|| var("USERPROFILE"))?;
    Some(
        std::path::PathBuf::from(home)
            .join(".cache")
            .join("huggingface")
            .join("hub"),
    )
}

/// Whether the hub cache holds a snapshot of `repo` (`org/name`).
pub(crate) fn hf_repo_cached(cache: &std::path::Path, repo: &str) -> bool {
    let dir = cache
        .join(format!("models--{}", repo.replace('/', "--")))
        .join("snapshots");
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

struct ActiveDownload {
    id: uuid::Uuid,
    /// Key of the engine process that downloads.
    key: String,
}

/// Downloads run by Local Embedded engines: a download is a network-enabled
/// engine start whose readiness means the model is fetched and loaded; the
/// engine is stopped afterwards and a marker records the model as
/// downloaded. Markers live under `{state_dir}/engines/downloads/{type}/`.
pub(crate) struct EngineDownloads {
    provider_type: &'static str,
    supervisor: Arc<lr_engines::Supervisor>,
    marker_dir: std::path::PathBuf,
    /// Running downloads by model. One that was cancelled is gone from here
    /// (or replaced by the next download) while its task still winds down.
    active: parking_lot::Mutex<HashMap<String, ActiveDownload>>,
    errors: parking_lot::Mutex<HashMap<String, String>>,
    /// Tests point this at a scratch hub cache.
    hub_cache_override: parking_lot::Mutex<Option<std::path::PathBuf>>,
}

impl EngineDownloads {
    pub(crate) fn new(
        provider_type: &'static str,
        supervisor: Arc<lr_engines::Supervisor>,
    ) -> Arc<Self> {
        let marker_dir = supervisor
            .state_dir()
            .join("engines")
            .join("downloads")
            .join(provider_type);
        Arc::new(Self {
            provider_type,
            supervisor,
            marker_dir,
            active: parking_lot::Mutex::new(HashMap::new()),
            errors: parking_lot::Mutex::new(HashMap::new()),
            hub_cache_override: parking_lot::Mutex::new(None),
        })
    }

    fn marker(&self, model: &str) -> std::path::PathBuf {
        self.marker_dir.join(format!("{model}.done"))
    }

    /// Downloaded: the marker exists and, when the model's main repository
    /// is known, the Hugging Face cache still holds it.
    pub(crate) fn is_downloaded(&self, model: &str, repo: Option<&str>) -> bool {
        if !self.marker(model).is_file() {
            return false;
        }
        let cache = self.hub_cache_override.lock().clone().or_else(hf_hub_cache);
        match (repo, cache) {
            (Some(repo), Some(cache)) => hf_repo_cached(&cache, repo),
            _ => true,
        }
    }

    pub(crate) fn is_downloading(&self, model: &str) -> bool {
        self.active.lock().contains_key(model)
    }

    pub(crate) fn error(&self, model: &str) -> Option<String> {
        self.errors.lock().get(model).cloned()
    }

    /// Start downloading in the background. `spec` must not be offline;
    /// `after_ready` runs once the engine is up (e.g. a warm-up request for
    /// engines that load lazily).
    pub(crate) fn start<F, Fut>(
        self: &Arc<Self>,
        model: &str,
        spec: lr_engines::LaunchSpec,
        after_ready: F,
    ) -> Result<(), AppError>
    where
        F: FnOnce(lr_engines::EngineHandle) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), AppError>> + Send + 'static,
    {
        let id = uuid::Uuid::new_v4();
        {
            let mut active = self.active.lock();
            if active.contains_key(model) {
                return Ok(());
            }
            active.insert(
                model.to_string(),
                ActiveDownload {
                    id,
                    key: spec.key.clone(),
                },
            );
        }
        self.errors.lock().remove(model);
        let this = self.clone();
        let model = model.to_string();
        tokio::spawn(async move {
            if !this.is_active(&model, id) {
                return; // cancelled already
            }
            let result = match this.supervisor.ensure(spec).await {
                Ok(handle) => {
                    let lease = handle.lease();
                    let r = after_ready(handle.clone()).await;
                    drop(lease);
                    this.supervisor.stop_process(&handle).await;
                    r
                }
                // Cancelled, or the provider was removed.
                Err(EngineError::Stopped { .. }) => {
                    this.finish(&model, id);
                    return;
                }
                Err(e) => Err(engine_error(this.provider_type, e)),
            };
            let cancelled = !this.finish(&model, id);
            match result {
                Ok(()) if cancelled => {}
                Ok(()) => {
                    let marker = this.marker(&model);
                    let written = std::fs::create_dir_all(&this.marker_dir)
                        .and_then(|_| std::fs::write(&marker, chrono::Utc::now().to_rfc3339()));
                    match written {
                        Ok(()) => models_changed(this.provider_type),
                        Err(e) => {
                            this.errors
                                .lock()
                                .insert(model, format!("could not record the download: {e}"));
                        }
                    }
                }
                Err(_) if cancelled => {}
                Err(e) => {
                    tracing::warn!("{} download of {} failed: {}", this.provider_type, model, e);
                    this.errors.lock().insert(model, e.to_string());
                }
            }
        });
        Ok(())
    }

    /// Whether download `id` of `model` was neither cancelled nor finished.
    fn is_active(&self, model: &str, id: uuid::Uuid) -> bool {
        self.active.lock().get(model).is_some_and(|d| d.id == id)
    }

    /// Forget download `id` of `model`. Returns whether it was still active,
    /// i.e. not cancelled.
    fn finish(&self, model: &str, id: uuid::Uuid) -> bool {
        let mut active = self.active.lock();
        let ours = active.get(model).is_some_and(|d| d.id == id);
        if ours {
            active.remove(model);
        }
        ours
    }

    /// Test helper: record `model` as downloaded with `repo` present in a
    /// scratch hub cache under `dir`.
    #[cfg(test)]
    pub(crate) fn fake_downloaded(&self, dir: &std::path::Path, model: &str, repo: &str) {
        let snapshot = dir
            .join(format!("models--{}", repo.replace('/', "--")))
            .join("snapshots")
            .join("0");
        std::fs::create_dir_all(snapshot).unwrap();
        *self.hub_cache_override.lock() = Some(dir.to_path_buf());
        std::fs::create_dir_all(&self.marker_dir).unwrap();
        std::fs::write(self.marker(model), "test").unwrap();
    }

    /// Stop a running download (the partial files stay in the cache and the
    /// next download resumes them).
    pub(crate) async fn cancel(&self, model: &str) {
        let stopping = {
            // Held until the process is taken down, so that the next download
            // of the model cannot be the one that is stopped.
            let mut active = self.active.lock();
            active
                .remove(model)
                .map(|download| self.supervisor.begin_stop(&download.key))
        };
        if let Some(stopping) = stopping {
            stopping.await;
        }
    }
}

/// Model states from the supervisor's processes whose key starts with
/// `prefix`; `model_of` maps a process key to the model id.
pub(crate) fn states_from_supervisor(
    supervisor: &lr_engines::Supervisor,
    prefix: &str,
    model_of: impl Fn(&str) -> Vec<String>,
) -> Vec<EmbeddedModelState> {
    supervisor
        .processes()
        .into_iter()
        .filter(|p| p.key.starts_with(prefix))
        .flat_map(|p| {
            model_of(&p.key)
                .into_iter()
                .map(|model| EmbeddedModelState {
                    model,
                    state: p.state,
                    port: p.port,
                    idle_secs: p.idle_secs,
                    last_error: p.last_error.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

type TokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

type ModelsChangedHook = Arc<dyn Fn(&str) + Send + Sync>;

static MODELS_CHANGED_HOOK: RwLock<Option<ModelsChangedHook>> = RwLock::new(None);

/// Register what runs when a Local Embedded provider type's servable models
/// change (a download finished): the app refreshes its model lists.
pub fn set_models_changed_hook(hook: ModelsChangedHook) {
    *MODELS_CHANGED_HOOK.write() = Some(hook);
}

/// Tell the app that `provider_type`'s servable models changed (a download
/// finished), so it refreshes its model lists.
pub fn notify_models_changed(provider_type: &str) {
    models_changed(provider_type);
}

fn models_changed(provider_type: &str) {
    let hook = MODELS_CHANGED_HOOK.read().clone();
    if let Some(hook) = hook {
        hook(provider_type);
    }
}

static HF_TOKEN_SOURCE: RwLock<Option<TokenSource>> = RwLock::new(None);

/// Register where Local Embedded providers get the user's Hugging Face token (passed
/// to engines as `HF_TOKEN` for gated or private downloads).
pub fn set_hf_token_source(source: TokenSource) {
    *HF_TOKEN_SOURCE.write() = Some(source);
}

pub(crate) fn hf_token() -> Option<String> {
    HF_TOKEN_SOURCE.read().as_ref().and_then(|f| f())
}

/// Environment entries for the Hugging Face token, if the user signed in.
pub(crate) fn hf_env() -> Vec<(String, String)> {
    hf_token()
        .map(|t| vec![("HF_TOKEN".to_string(), t)])
        .unwrap_or_default()
}

/// Engine failures are reported as unreachable so auto-routing tries the
/// next model and the provider is marked unhealthy.
pub(crate) fn engine_error(provider: &str, e: EngineError) -> AppError {
    AppError::Provider(format!("Provider '{provider}' is unreachable: {e}"))
}

pub(crate) fn engine_missing(provider: &str, what: &str) -> AppError {
    AppError::Provider(format!(
        "Provider '{provider}' is unreachable: {what} was not found on PATH. Install it from the provider's Engine tab."
    ))
}

pub(crate) fn parse_minutes(
    config: &HashMap<String, String>,
    key: &str,
    default: u64,
) -> Result<Option<std::time::Duration>, AppError> {
    let minutes = match config.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(v) => v
            .parse::<u64>()
            .map_err(|_| AppError::Config(format!("{key} must be a whole number of minutes")))?,
        None => default,
    };
    Ok((minutes > 0).then(|| std::time::Duration::from_secs(minutes * 60)))
}

/// An HTTP client for one running System One engine, rebuilt when the engine
/// restarts on a new port or key.
#[derive(Default)]
pub(crate) struct SystemOneClientCache {
    inner: parking_lot::Mutex<HashMap<String, (u16, Arc<crate::systemone::SystemOneProvider>)>>,
}

impl SystemOneClientCache {
    pub(crate) fn get(
        &self,
        flavor: crate::systemone::SystemOneFlavor,
        handle: &lr_engines::EngineHandle,
    ) -> Result<Arc<crate::systemone::SystemOneProvider>, AppError> {
        let mut inner = self.inner.lock();
        if let Some((port, client)) = inner.get(&handle.key) {
            if *port == handle.port {
                return Ok(client.clone());
            }
        }
        let client = Arc::new(crate::systemone::SystemOneProvider::new(
            flavor,
            Some(handle.base_url()),
            Some(handle.api_key().to_string()),
        )?);
        inner.insert(handle.key.clone(), (handle.port, client.clone()));
        Ok(client)
    }
}

/// Look up an engine command off the async runtime (the first lookup may run
/// the user's login shell).
pub(crate) async fn resolve_engine(
    recipe: lr_engines::RecipeId,
    override_path: Option<std::path::PathBuf>,
) -> Option<lr_engines::EngineCommand> {
    tokio::task::spawn_blocking(move || lr_engines::resolve(recipe, override_path.as_deref()))
        .await
        .ok()
        .flatten()
}

/// The `lr-fake-engine` test binary from `lr-engines`, when it has been
/// built (it is during workspace test runs). Tests that need it skip
/// otherwise.
#[cfg(test)]
pub(crate) fn fake_engine_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "lr-fake-engine.exe"
    } else {
        "lr-fake-engine"
    };
    // The test binary is somewhere below the profile's folder
    // (target/debug), where cargo puts programs.
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn wait_until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out: {what}");
    }

    #[tokio::test]
    async fn cancelled_download_ends_its_process_and_is_not_recorded() {
        let Some(fake) = fake_engine_path() else {
            eprintln!("skipping: lr-fake-engine not built (run the workspace tests)");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let supervisor = lr_engines::Supervisor::new(dir.path());
        let downloads = EngineDownloads::new("kev", supervisor.clone());
        let spec = |loading_ms: &str| lr_engines::LaunchSpec {
            key: "kev:Kev:download:m".into(),
            label: "fake".into(),
            program: fake.clone(),
            args: vec![],
            env: vec![("FAKE_LOADING_MS".into(), loading_ms.into())],
            port: lr_engines::PortArg::Flag("--port".into()),
            api_key_env: "ENGINE_KEY".into(),
            ready_path: "/health".into(),
            start_timeout: Duration::from_secs(60),
            idle_timeout: None,
        };
        let start = |loading_ms: &str| {
            downloads
                .start("m", spec(loading_ms), |_| async { Ok(()) })
                .unwrap()
        };
        let has_process = || supervisor.processes().iter().any(|p| p.pid.is_some());

        start("60000");
        wait_until("the download starts", has_process).await;
        downloads.cancel("m").await;
        assert!(!downloads.is_downloading("m"));
        assert!(!has_process());
        assert!(!downloads.marker("m").is_file());
        assert_eq!(downloads.error("m"), None);

        // Cancelled before its engine was asked for: none is started.
        start("60000");
        downloads.cancel("m").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!has_process());

        // Downloading again at once is not undone by the one being stopped.
        start("60000");
        wait_until("the download starts", has_process).await;
        let (_, ()) = tokio::join!(downloads.cancel("m"), async { start("300") });
        assert!(downloads.is_downloading("m"));
        wait_until("the download ends", || !downloads.is_downloading("m")).await;
        assert_eq!(downloads.error("m"), None);
        assert!(downloads.marker("m").is_file());
        wait_until("the process ends", || !has_process()).await;
    }

    fn cfg(k: &str, v: &str) -> HashMap<String, String> {
        [(k.to_string(), v.to_string())].into_iter().collect()
    }

    #[test]
    fn minutes_parsing() {
        assert_eq!(
            parse_minutes(&HashMap::new(), "m", 15).unwrap(),
            Some(std::time::Duration::from_secs(900))
        );
        assert_eq!(parse_minutes(&cfg("m", "0"), "m", 15).unwrap(), None);
        assert!(parse_minutes(&cfg("m", "x"), "m", 15).is_err());
    }

    #[test]
    fn engine_errors_classify_as_unreachable() {
        let e = engine_missing("laya", "laya-serve");
        assert!(e.to_string().contains("unreachable"));
    }
}
