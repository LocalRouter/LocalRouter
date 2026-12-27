//! Supervising engine processes: start on demand, wait until ready, route
//! requests, stop when idle, clean up after crashes and app restarts.
//!
//! A start runs in its own task and callers only wait for it, so a caller
//! that gives up does not throw away a model that is still loading. Only
//! stopping the engine ends a start early.
//!
//! Every engine binds `127.0.0.1` on a port we pick and requires a random API
//! key generated per launch and passed through the environment (never argv,
//! never logged).

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::process::{for_each_line, host_command, stop_tree};

/// Lines of engine output kept in memory per process.
const LOG_RING_LINES: usize = 500;
/// Engine log files rotate at this size.
const LOG_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Unexpected exits allowed within [`FAILURE_WINDOW`] before giving up.
const MAX_FAILURES: usize = 3;
const FAILURE_WINDOW: Duration = Duration::from_secs(300);
/// Grace period between asking an engine to stop and killing it.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long to wait for an engine to be gone, killing included.
const STOP_TIMEOUT: Duration = Duration::from_secs(7);

/// How the engine learns its port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PortArg {
    /// A command-line flag, e.g. `--port`.
    Flag(String),
    /// An environment variable, e.g. `LAYA_PORT`.
    Env(String),
    /// An environment variable holding `host:port`, e.g.
    /// `OLLAYA_HOST=127.0.0.1:<port>`.
    Addr { var: String, host: String },
}

/// Everything needed to launch one engine process.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Unique key for this process, e.g. `llamacpp_embedded:qwen3-8b`.
    pub key: String,
    /// Human-readable name for logs and the UI.
    pub label: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub port: PortArg,
    /// Environment variable that receives the per-launch API key.
    pub api_key_env: String,
    /// Path polled with GET until it answers 2xx. Connection refused and
    /// 503 mean "still starting".
    pub ready_path: String,
    pub start_timeout: Duration,
    /// Stop after this long without requests. `None` keeps it running.
    pub idle_timeout: Option<Duration>,
}

impl LaunchSpec {
    /// Identity of the launch configuration (not of the running instance):
    /// a different fingerprint means the process must be restarted.
    fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.program.hash(&mut h);
        self.args.hash(&mut h);
        self.env.hash(&mut h);
        self.port.hash(&mut h);
        self.api_key_env.hash(&mut h);
        h.finish()
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum EngineError {
    #[error("could not start {label}: {message}")]
    Spawn { label: String, message: String },
    #[error("{label} exited while starting (exit code {code:?}). Last output:\n{tail}")]
    ExitedDuringStart {
        label: String,
        code: Option<i32>,
        tail: String,
    },
    #[error("{label} did not become ready within {secs}s. Last output:\n{tail}")]
    StartTimeout {
        label: String,
        secs: u64,
        tail: String,
    },
    #[error("{label} failed {count} times in the last 5 minutes and was not restarted. Last error: {last}")]
    TooManyFailures {
        label: String,
        count: usize,
        last: String,
    },
    /// Somebody stopped the engine before it was ready; not a failure.
    #[error("{label} was stopped while starting")]
    Stopped { label: String },
}

/// A ready engine. Cheap to clone.
#[derive(Clone)]
pub struct EngineHandle {
    pub key: String,
    pub port: u16,
    api_key: String,
    in_flight: Arc<AtomicUsize>,
    last_used: Arc<Mutex<Instant>>,
}

impl std::fmt::Debug for EngineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the API key.
        f.debug_struct("EngineHandle")
            .field("key", &self.key)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl EngineHandle {
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Mark a request in flight until the lease is dropped, so idle stopping
    /// never kills an engine mid-request.
    pub fn lease(&self) -> Lease {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        *self.last_used.lock() = Instant::now();
        Lease {
            in_flight: self.in_flight.clone(),
            last_used: self.last_used.clone(),
        }
    }
}

pub struct Lease {
    in_flight: Arc<AtomicUsize>,
    last_used: Arc<Mutex<Instant>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        *self.last_used.lock() = Instant::now();
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Starting,
    Running,
    Exited,
    Failed,
}

/// A process as shown in the UI.
#[derive(Debug, Clone, Serialize)]
pub struct EngineProcessInfo {
    pub key: String,
    pub label: String,
    pub state: EngineState,
    pub port: Option<u16>,
    pub pid: Option<u32>,
    pub uptime_secs: Option<u64>,
    pub idle_secs: Option<u64>,
    /// Requests being answered or, while starting, waiting for the engine.
    pub in_flight: usize,
    pub restarts: usize,
    pub last_error: Option<String>,
}

/// What a stop has to wait for.
enum Stopping {
    Running(Running),
    Starting(Starting),
}

struct Running {
    handle: EngineHandle,
    pid: Option<u32>,
    started_at: Instant,
    fingerprint: u64,
    kill: Option<oneshot::Sender<()>>,
    exited: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    idle_timeout: Option<Duration>,
}

type StartResult = Result<EngineHandle, EngineError>;

/// A start in progress. At most one per key; the task running it clears it.
#[derive(Clone)]
struct Starting {
    fingerprint: u64,
    cancel: CancellationToken,
    /// Set once the process exists. Locked while spawning, so whoever
    /// cancels finds either the process or a start that will not spawn one.
    pid: Arc<Mutex<Option<u32>>>,
    /// Callers waiting for the result.
    waiting: Arc<AtomicUsize>,
    result: watch::Receiver<Option<StartResult>>,
}

/// A caller waiting for a start, counted until it is dropped.
struct Waiter(Starting);

impl Waiter {
    /// Call with the slot locked, so that the start is not taken for idle
    /// before it is counted.
    fn new(starting: &Starting) -> Self {
        starting.waiting.fetch_add(1, Ordering::SeqCst);
        Self(starting.clone())
    }

    /// The start's result, or `None` when its task ended without one.
    async fn wait(mut self) -> Option<StartResult> {
        let result = self.0.result.wait_for(Option::is_some).await.ok()?;
        result.clone()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `running` and `starting` are never both set.
#[derive(Default)]
struct Slot {
    label: String,
    running: Option<Running>,
    starting: Option<Starting>,
    failures: Vec<Instant>,
    restarts: usize,
    last_error: Option<String>,
    logs: Arc<Mutex<VecDeque<String>>>,
}

impl Slot {
    /// How long the engine has been without requests, or `None` when it has
    /// some or does not run. A start nobody waits for any more is idle.
    fn idle_for(&self) -> Option<Duration> {
        if let Some(starting) = &self.starting {
            return (starting.waiting.load(Ordering::SeqCst) == 0).then_some(Duration::ZERO);
        }
        let running = self.running.as_ref()?;
        let idle = running.handle.in_flight.load(Ordering::SeqCst) == 0
            && !running.exited.load(Ordering::SeqCst);
        idle.then(|| running.handle.last_used.lock().elapsed())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PidRecord {
    key: String,
    pid: u32,
    exe: String,
    /// Seconds since the Unix epoch. A record that has it also has a process
    /// that leads its own process group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_time: Option<u64>,
}

pub struct Supervisor {
    /// For the tasks that run starts.
    this: Weak<Self>,
    slots: Mutex<HashMap<String, Slot>>,
    state_dir: PathBuf,
    log_dir: PathBuf,
    pid_file: PathBuf,
    http: reqwest::Client,
}

impl Supervisor {
    /// `state_dir` holds `logs/engines/` and `run/engines.json`. Engines left
    /// running by a previous session (crash, force quit) are killed here.
    pub fn new(state_dir: &Path) -> Arc<Self> {
        let log_dir = state_dir.join("logs").join("engines");
        let pid_file = state_dir.join("run").join("engines.json");
        let _ = std::fs::create_dir_all(&log_dir);
        if let Some(parent) = pid_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        kill_orphans(&pid_file);
        Arc::new_cyclic(|this| Self {
            this: this.clone(),
            slots: Mutex::new(HashMap::new()),
            state_dir: state_dir.to_path_buf(),
            log_dir,
            pid_file,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .no_proxy()
                .build()
                .unwrap_or_default(),
        })
    }

    /// The directory given to [`Supervisor::new`].
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the running engine for `spec.key`, starting (or restarting on a
    /// changed configuration or after a crash) as needed. Concurrent callers
    /// for the same key share one start, which goes on when they give up.
    pub async fn ensure(&self, spec: LaunchSpec) -> StartResult {
        let fingerprint = spec.fingerprint();
        loop {
            let waiter = match self.running_or_start(&spec, fingerprint)? {
                Ok(handle) => return Ok(handle),
                Err(waiter) => waiter,
            };
            // A start being stopped, or with another configuration, has to
            // be over before ours begins.
            let ours = waiter.0.fingerprint == fingerprint && !waiter.0.cancel.is_cancelled();
            match waiter.wait().await {
                Some(result) if ours => return result,
                Some(_) => {}
                None => {
                    return Err(EngineError::Spawn {
                        label: spec.label,
                        message: "the start was interrupted".to_string(),
                    })
                }
            }
        }
    }

    /// The running engine, or the start to wait for (begun here if there is
    /// none).
    fn running_or_start(
        &self,
        spec: &LaunchSpec,
        fingerprint: u64,
    ) -> Result<Result<EngineHandle, Waiter>, EngineError> {
        let mut slots = self.slots.lock();
        let slot = slots.entry(spec.key.clone()).or_default();
        slot.label = spec.label.clone();
        if let Some(starting) = &slot.starting {
            // Its task is gone without a result once the channel is closed.
            if starting.result.has_changed().is_ok() {
                return Ok(Err(Waiter::new(starting)));
            }
            slot.starting = None;
        }
        let stale = match &slot.running {
            Some(r) if r.exited.load(Ordering::SeqCst) => {
                // Crashed since the last request.
                let code = *r.exit_code.lock();
                slot.failures.push(Instant::now());
                slot.last_error = Some(format!("exited with code {code:?}"));
                slot.running = None;
                None
            }
            Some(r) if r.fingerprint == fingerprint => {
                // Counts as used, so it is not taken for idle before the
                // caller has a lease.
                *r.handle.last_used.lock() = Instant::now();
                return Ok(Ok(r.handle.clone()));
            }
            _ => slot.running.take(), // configuration changed
        };
        slot.failures.retain(|t| t.elapsed() < FAILURE_WINDOW);
        if slot.failures.len() >= MAX_FAILURES {
            return Err(EngineError::TooManyFailures {
                label: spec.label.clone(),
                count: slot.failures.len(),
                last: slot.last_error.clone().unwrap_or_default(),
            });
        }
        let Some(this) = self.this.upgrade() else {
            return Err(EngineError::Stopped {
                label: spec.label.clone(),
            });
        };
        let (done, result) = watch::channel(None);
        let starting = Starting {
            fingerprint,
            cancel: CancellationToken::new(),
            pid: Arc::default(),
            waiting: Arc::default(),
            result,
        };
        let waiter = Waiter::new(&starting);
        slot.starting = Some(starting.clone());
        let logs = slot.logs.clone();
        let spec = spec.clone();
        tokio::spawn(async move {
            if let Some(old) = stale {
                this.terminate(old).await;
            }
            let started = this.start(&spec, &starting, logs).await;
            let result = this.finish_start(&spec, &starting, started).await;
            let _ = done.send(Some(result));
        });
        Ok(Err(waiter))
    }

    /// Put the outcome of a start into its slot.
    async fn finish_start(
        &self,
        spec: &LaunchSpec,
        starting: &Starting,
        started: Result<Running, EngineError>,
    ) -> StartResult {
        let stopped = {
            let mut slots = self.slots.lock();
            let slot = slots.entry(spec.key.clone()).or_default();
            // Checked under the lock: a later stop finds `running` instead.
            let stopped = starting.cancel.is_cancelled();
            match started {
                Ok(running) if stopped => Some(running),
                Ok(running) => {
                    let handle = running.handle.clone();
                    if slot.last_error.is_some() || !slot.failures.is_empty() {
                        slot.restarts += 1;
                    }
                    slot.running = Some(running);
                    slot.starting = None;
                    return Ok(handle);
                }
                Err(_) if stopped => None,
                Err(e) => {
                    slot.failures.push(Instant::now());
                    slot.last_error = Some(e.to_string());
                    slot.starting = None;
                    return Err(e);
                }
            }
        };
        if let Some(running) = stopped {
            self.terminate(running).await;
        }
        if let Some(slot) = self.slots.lock().get_mut(&spec.key) {
            slot.starting = None;
        }
        Err(EngineError::Stopped {
            label: spec.label.clone(),
        })
    }

    async fn start(
        &self,
        spec: &LaunchSpec,
        starting: &Starting,
        logs: Arc<Mutex<VecDeque<String>>>,
    ) -> Result<Running, EngineError> {
        let spawn_err = |message: String| EngineError::Spawn {
            label: spec.label.clone(),
            message,
        };
        let port = free_port().map_err(|e| spawn_err(format!("no free port: {e}")))?;
        let api_key = random_key();

        let mut args = spec.args.clone();
        let mut env = spec.env.clone();
        env.push((spec.api_key_env.clone(), api_key.clone()));
        match &spec.port {
            PortArg::Flag(flag) => {
                args.push(flag.clone());
                args.push(port.to_string());
            }
            PortArg::Env(var) => env.push((var.clone(), port.to_string())),
            PortArg::Addr { var, host } => env.push((var.clone(), format!("{host}:{port}"))),
        }

        let mut cmd = host_command(&spec.program, args, env);
        // stdin stays open: engines that watch it can exit with us.
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // A group of its own, so that stopping also reaches what a launcher
        // (uv, a script) started.
        #[cfg(unix)]
        cmd.process_group(0);
        let stopped = || EngineError::Stopped {
            label: spec.label.clone(),
        };
        let mut child = {
            let mut pid = starting.pid.lock();
            if starting.cancel.is_cancelled() {
                return Err(stopped());
            }
            let child = cmd.spawn().map_err(|e| spawn_err(e.to_string()))?;
            *pid = child.id();
            child
        };
        let pid = child.id();
        push_log(
            &logs,
            format!(
                "[localrouter] started {} (pid {:?}, port {port})",
                spec.label, pid
            ),
        );

        let log_path = self.log_dir.join(format!("{}.log", sanitize(&spec.key)));
        for reader in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        ]
        .into_iter()
        .flatten()
        {
            let logs = logs.clone();
            let log_path = log_path.clone();
            tokio::spawn(async move {
                for_each_line(reader, |line| {
                    append_log_file(&log_path, line);
                    push_log(&logs, line.to_string());
                })
                .await;
            });
        }

        let exited = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(Mutex::new(None));
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        {
            let exited = exited.clone();
            let exit_code = exit_code.clone();
            let logs = logs.clone();
            let label = spec.label.clone();
            let pid_file = self.pid_file.clone();
            let key = spec.key.clone();
            let stdin = child.stdin.take();
            tokio::spawn(async move {
                let _stdin = stdin; // dropped when the process ends
                let status = tokio::select! {
                    status = child.wait() => status.ok(),
                    _ = kill_rx => {
                        stop_tree(&mut child, STOP_GRACE).await;
                        child.wait().await.ok()
                    }
                };
                let code = status.and_then(|s| s.code());
                *exit_code.lock() = code;
                exited.store(true, Ordering::SeqCst);
                push_log(
                    &logs,
                    format!("[localrouter] {label} exited (code {code:?})"),
                );
                // A launcher that ended by itself can leave the engine behind.
                #[cfg(unix)]
                if let Some(pid) = pid {
                    crate::process::stop_group(pid, STOP_GRACE).await;
                }
                if let Some(pid) = pid {
                    remove_pid_record(&pid_file, &key, pid);
                }
            });
        }
        if let Some(pid) = pid {
            add_pid_record(
                &self.pid_file,
                PidRecord {
                    key: spec.key.clone(),
                    pid,
                    exe: spec.program.display().to_string(),
                    start_time: process_start_time(pid),
                },
            );
        }

        let running = Running {
            handle: EngineHandle {
                key: spec.key.clone(),
                port,
                api_key,
                in_flight: Arc::new(AtomicUsize::new(0)),
                last_used: Arc::new(Mutex::new(Instant::now())),
            },
            pid,
            started_at: Instant::now(),
            fingerprint: starting.fingerprint,
            kill: Some(kill_tx),
            exited: exited.clone(),
            exit_code: exit_code.clone(),
            idle_timeout: spec.idle_timeout,
        };

        // Wait until ready, the process exits, or we time out.
        let url = format!("http://127.0.0.1:{port}{}", spec.ready_path);
        let deadline = Instant::now() + spec.start_timeout;
        loop {
            if exited.load(Ordering::SeqCst) {
                return Err(EngineError::ExitedDuringStart {
                    label: spec.label.clone(),
                    code: *exit_code.lock(),
                    tail: tail(&logs, 20),
                });
            }
            let ready = async {
                let resp = self.http.get(&url).send().await;
                resp.is_ok_and(|r| r.status().is_success())
            };
            let ready = tokio::select! {
                _ = starting.cancel.cancelled() => {
                    self.terminate(running).await;
                    return Err(stopped());
                }
                ready = ready => ready,
            };
            if ready {
                push_log(&logs, format!("[localrouter] {} is ready", spec.label));
                // Idle time counts from here, not from the launch.
                *running.handle.last_used.lock() = Instant::now();
                return Ok(running);
            }
            if Instant::now() >= deadline {
                let tail = tail(&logs, 20);
                self.terminate(running).await;
                return Err(EngineError::StartTimeout {
                    label: spec.label.clone(),
                    secs: spec.start_timeout.as_secs(),
                    tail,
                });
            }
            tokio::select! {
                _ = starting.cancel.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    async fn terminate(&self, mut running: Running) {
        if let Some(kill) = running.kill.take() {
            let _ = kill.send(());
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !running.exited.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Stop one engine (e.g. the user clicked Stop or unloaded a model),
    /// also while it is still starting. Also clears its failure history so it
    /// may start again.
    pub async fn stop(&self, key: &str) {
        self.begin_stop(key).await;
    }

    /// [`Self::stop`] for callers that must not let anything in between: the
    /// engine counts as stopped when this returns, and the returned future
    /// waits for its process to be gone.
    pub fn begin_stop(&self, key: &str) -> impl std::future::Future<Output = ()> + Send + '_ {
        let stopping = self.take_if(key, |_| true);
        async move {
            if let Some(stopping) = stopping {
                self.finish_stop(stopping).await;
            }
        }
    }

    /// Stop `key` only if nothing uses it and nothing did for `idle_for`.
    /// Returns whether it was stopped.
    pub async fn stop_if_idle(&self, key: &str, idle_for: Duration) -> bool {
        match self.take_if(key, |slot| slot.idle_for().is_some_and(|t| t >= idle_for)) {
            Some(stopping) => {
                self.finish_stop(stopping).await;
                true
            }
            None => false,
        }
    }

    /// Stop the process behind `handle`, unless another one has taken its
    /// place.
    pub async fn stop_process(&self, handle: &EngineHandle) {
        let same = |slot: &Slot| {
            slot.running
                .as_ref()
                .is_some_and(|r| r.handle.api_key == handle.api_key)
        };
        if let Some(stopping) = self.take_if(&handle.key, same) {
            self.finish_stop(stopping).await;
        }
    }

    /// Take the process of `key` out of its slot, or cancel its start, if
    /// `wanted` says so.
    fn take_if(&self, key: &str, wanted: impl FnOnce(&Slot) -> bool) -> Option<Stopping> {
        let mut slots = self.slots.lock();
        let slot = slots.get_mut(key).filter(|slot| wanted(slot))?;
        slot.failures.clear();
        slot.last_error = None;
        if let Some(starting) = &slot.starting {
            starting.cancel.cancel();
            return Some(Stopping::Starting(starting.clone()));
        }
        slot.running.take().map(Stopping::Running)
    }

    async fn finish_stop(&self, stopping: Stopping) {
        match stopping {
            Stopping::Running(running) => self.terminate(running).await,
            Stopping::Starting(mut starting) => {
                let done = starting.result.wait_for(Option::is_some);
                let _ = tokio::time::timeout(STOP_TIMEOUT, done).await;
            }
        }
    }

    /// Stop every engine whose key starts with `prefix` (a provider's engines).
    pub async fn stop_prefix(&self, prefix: &str) {
        let keys: Vec<String> = self
            .slots
            .lock()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for key in keys {
            self.stop(&key).await;
        }
    }

    /// Stop everything from async code.
    pub async fn stop_all(&self) {
        self.stop_prefix("").await;
    }

    /// Stop everything without an async runtime: at app exit the event loop
    /// may already be inside the runtime, where blocking on it panics. Asks
    /// each engine to terminate, waits up to the grace period, then kills
    /// what is left.
    pub fn stop_all_blocking(&self) {
        let targets: Vec<(String, u32)> = {
            let mut slots = self.slots.lock();
            slots
                .iter_mut()
                .filter_map(|(key, slot)| {
                    if let Some(starting) = &slot.starting {
                        starting.cancel.cancel();
                        return starting.pid.lock().map(|pid| (key.clone(), pid));
                    }
                    let running = slot.running.take()?;
                    if running.exited.swap(true, Ordering::SeqCst) {
                        return None; // its pid may belong to another program
                    }
                    running.pid.map(|pid| (key.clone(), pid))
                })
                .collect()
        };
        #[cfg(unix)]
        {
            use crate::process::{group_alive, signal_group};
            for (_, pid) in &targets {
                signal_group(*pid, libc::SIGTERM);
            }
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline && targets.iter().any(|(_, pid)| group_alive(*pid)) {
                std::thread::sleep(Duration::from_millis(100));
            }
            for (_, pid) in &targets {
                signal_group(*pid, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        for (_, pid) in &targets {
            crate::process::kill_tree_now(*pid);
        }
        for (key, pid) in &targets {
            remove_pid_record(&self.pid_file, key, *pid);
        }
    }

    pub fn is_running(&self, key: &str) -> bool {
        self.slots
            .lock()
            .get(key)
            .and_then(|s| s.running.as_ref())
            .is_some_and(|r| !r.exited.load(Ordering::SeqCst))
    }

    pub fn processes(&self) -> Vec<EngineProcessInfo> {
        let slots = self.slots.lock();
        let mut out: Vec<EngineProcessInfo> = slots
            .iter()
            .filter(|(_, s)| s.running.is_some() || s.starting.is_some() || s.last_error.is_some())
            .map(|(key, s)| {
                let running = s.running.as_ref();
                let alive = running.is_some_and(|r| !r.exited.load(Ordering::SeqCst));
                let state = if s.starting.is_some() {
                    EngineState::Starting
                } else if alive {
                    EngineState::Running
                } else if s.failures.len() >= MAX_FAILURES {
                    EngineState::Failed
                } else {
                    EngineState::Exited
                };
                EngineProcessInfo {
                    key: key.clone(),
                    label: s.label.clone(),
                    state,
                    port: running.filter(|_| alive).map(|r| r.handle.port),
                    pid: match &s.starting {
                        Some(starting) => *starting.pid.lock(),
                        None => running.filter(|_| alive).and_then(|r| r.pid),
                    },
                    uptime_secs: running
                        .filter(|_| alive)
                        .map(|r| r.started_at.elapsed().as_secs()),
                    idle_secs: running
                        .filter(|_| alive)
                        .map(|r| r.handle.last_used.lock().elapsed().as_secs()),
                    in_flight: match (&s.starting, running) {
                        (Some(starting), _) => starting.waiting.load(Ordering::SeqCst),
                        (None, Some(r)) => r.handle.in_flight.load(Ordering::SeqCst),
                        (None, None) => 0,
                    },
                    restarts: s.restarts,
                    last_error: s.last_error.clone(),
                }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    /// Recent output of an engine (ring buffer; the full log is on disk).
    pub fn logs(&self, key: &str) -> Vec<String> {
        self.slots
            .lock()
            .get(key)
            .map(|s| s.logs.lock().iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Stop engines idle longer than their `idle_timeout` with no requests in
    /// flight. Returns the keys stopped.
    pub async fn reap_idle(&self) -> Vec<String> {
        let candidates: Vec<(String, Duration)> = self
            .slots
            .lock()
            .iter()
            .filter_map(|(key, s)| Some((key.clone(), s.running.as_ref()?.idle_timeout?)))
            .collect();
        let mut stopped = Vec::new();
        for (key, timeout) in candidates {
            // Stopping takes seconds, so each engine is judged when its turn
            // comes.
            if self.stop_if_idle(&key, timeout).await {
                tracing::info!("Stopped idle engine {key}");
                stopped.push(key);
            }
        }
        stopped
    }

    /// Run [`Self::reap_idle`] periodically until the supervisor is dropped.
    pub fn spawn_idle_reaper(self: &Arc<Self>, every: Duration) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                let Some(sup) = weak.upgrade() else { break };
                sup.reap_idle().await;
            }
        })
    }
}

fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn random_key() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sanitize(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn push_log(logs: &Arc<Mutex<VecDeque<String>>>, line: String) {
    let mut logs = logs.lock();
    if logs.len() >= LOG_RING_LINES {
        logs.pop_front();
    }
    logs.push_back(line);
}

fn tail(logs: &Arc<Mutex<VecDeque<String>>>, n: usize) -> String {
    let logs = logs.lock();
    let skip = logs.len().saturating_sub(n);
    logs.iter()
        .skip(skip)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

fn append_log_file(path: &Path, line: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_FILE_MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// When the process started, in seconds since the Unix epoch.
fn process_start_time(pid: u32) -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.start_time())
}

fn read_pid_records(path: &Path) -> Vec<PidRecord> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Replaces the file in one rename, so a crash mid-write never leaves a torn
/// file (which would read as "no records" and leave orphans running).
fn write_pid_records(path: &Path, records: &[PidRecord]) {
    if let Ok(json) = serde_json::to_string_pretty(records) {
        if let Err(e) = lr_utils::fs::write_atomically(path, json.as_bytes()) {
            tracing::warn!("Failed to write engine pid records {:?}: {}", path, e);
        }
    }
}

static PID_FILE_LOCK: Mutex<()> = Mutex::new(());

fn add_pid_record(path: &Path, record: PidRecord) {
    let _g = PID_FILE_LOCK.lock();
    let mut records = read_pid_records(path);
    records.retain(|r| r.key != record.key);
    records.push(record);
    write_pid_records(path, &records);
}

/// Remove the record of `key`, unless it is about another process by now.
fn remove_pid_record(path: &Path, key: &str, pid: u32) {
    let _g = PID_FILE_LOCK.lock();
    let mut records = read_pid_records(path);
    records.retain(|r| r.key != key || r.pid != pid);
    write_pid_records(path, &records);
}

/// Kill engines recorded by a previous session that are still running. A
/// process is only killed when its pid and start time match the record (its
/// executable, for records without a start time), so a reused pid never takes
/// down an unrelated program.
fn kill_orphans(path: &Path) {
    let _g = PID_FILE_LOCK.lock();
    let mut records = read_pid_records(path);
    if records.is_empty() {
        return;
    }
    let mut sys = sysinfo::System::new();
    // Keeps the records of processes that could not be killed.
    records.retain(|record| {
        let pid = sysinfo::Pid::from_u32(record.pid);
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        let Some(process) = sys.process(pid) else {
            return false;
        };
        let matches = match record.start_time {
            // The system derives the time from its boot time, which moves
            // when the clock is adjusted.
            Some(start_time) => process.start_time().abs_diff(start_time) <= 2,
            None => process
                .exe()
                .is_some_and(|exe| same_executable(exe, Path::new(&record.exe))),
        };
        if !matches {
            return false;
        }
        tracing::warn!(
            "Killing orphaned engine {} (pid {})",
            record.key,
            record.pid
        );
        #[cfg(unix)]
        let killed =
            record.start_time.is_some() && crate::process::signal_group(record.pid, libc::SIGKILL);
        #[cfg(windows)]
        let killed = crate::process::kill_tree_now(record.pid);
        !killed && !process.kill()
    });
    write_pid_records(path, &records);
}

fn same_executable(running: &Path, recorded: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(running) == canon(recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_nothing_that_matters() {
        let base = LaunchSpec {
            key: "k".into(),
            label: "l".into(),
            program: "/bin/x".into(),
            args: vec!["-m".into(), "a".into()],
            env: vec![],
            port: PortArg::Flag("--port".into()),
            api_key_env: "KEY".into(),
            ready_path: "/health".into(),
            start_timeout: Duration::from_secs(1),
            idle_timeout: None,
        };
        let mut other = base.clone();
        assert_eq!(base.fingerprint(), other.fingerprint());
        other.args.push("-c".into());
        assert_ne!(base.fingerprint(), other.fingerprint());
    }

    #[test]
    fn keys_are_random_hex() {
        let a = random_key();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, random_key());
    }

    #[test]
    fn log_ring_is_bounded() {
        let logs = Arc::new(Mutex::new(VecDeque::new()));
        for i in 0..(LOG_RING_LINES + 10) {
            push_log(&logs, i.to_string());
        }
        assert_eq!(logs.lock().len(), LOG_RING_LINES);
        assert_eq!(
            tail(&logs, 2),
            format!("{}\n{}", LOG_RING_LINES + 8, LOG_RING_LINES + 9)
        );
    }

    #[test]
    fn pid_records_are_replaced_whole_and_leave_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engines.json");
        std::fs::write(&path, b"[]").unwrap();
        let record = |key: &str| PidRecord {
            key: key.into(),
            pid: 7,
            exe: "/x".into(),
            start_time: None,
        };
        add_pid_record(&path, record("a"));
        remove_pid_record(&path, "a", 7);
        add_pid_record(&path, record("b"));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("engines.json")]);
        let records = read_pid_records(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].key, "b");
    }

    #[test]
    fn pid_records_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engines.json");
        add_pid_record(
            &path,
            PidRecord {
                key: "a".into(),
                pid: 1,
                exe: "/x".into(),
                start_time: Some(1),
            },
        );
        add_pid_record(
            &path,
            PidRecord {
                key: "b".into(),
                pid: 2,
                exe: "/y".into(),
                start_time: None,
            },
        );
        add_pid_record(
            &path,
            PidRecord {
                key: "a".into(),
                pid: 3,
                exe: "/x".into(),
                start_time: Some(1),
            },
        );
        let records = read_pid_records(&path);
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|r| r.key == "a" && r.pid == 3));
        // The process that ended was already replaced.
        remove_pid_record(&path, "a", 1);
        assert_eq!(read_pid_records(&path).len(), 2);
        remove_pid_record(&path, "a", 3);
        assert_eq!(read_pid_records(&path).len(), 1);
        // Records written without a start time are still read.
        std::fs::write(&path, r#"[{"key":"a","pid":1,"exe":"/x"}]"#).unwrap();
        assert_eq!(read_pid_records(&path)[0].start_time, None);
    }
}
