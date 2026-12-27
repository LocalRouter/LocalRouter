//! Supervisor tests against the `lr-fake-engine` binary.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lr_engines::{EngineError, EngineState, LaunchSpec, PortArg, Supervisor};

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lr-fake-engine"))
}

fn spec(key: &str, env: &[(&str, &str)]) -> LaunchSpec {
    let mut env: Vec<(String, String)> = env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    env.push(("FAKE_KEY_VAR".into(), "ENGINE_KEY".into()));
    LaunchSpec {
        key: key.to_string(),
        label: format!("fake {key}"),
        program: fake(),
        args: vec![],
        env,
        port: PortArg::Flag("--port".into()),
        api_key_env: "ENGINE_KEY".into(),
        ready_path: "/health".into(),
        start_timeout: Duration::from_secs(10),
        idle_timeout: None,
    }
}

fn supervisor() -> (Arc<Supervisor>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Supervisor::new(dir.path()), dir)
}

async fn chat(handle: &lr_engines::EngineHandle, key: Option<&str>) -> reqwest::StatusCode {
    let mut req = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", handle.base_url()))
        .json(&serde_json::json!({"model": "m", "messages": []}));
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    req.send().await.unwrap().status()
}

#[tokio::test]
async fn starts_waits_for_loading_and_requires_the_key() {
    let (sup, _dir) = supervisor();
    let handle = sup
        .ensure(spec("a", &[("FAKE_LOADING_MS", "600")]))
        .await
        .unwrap();
    assert_eq!(chat(&handle, Some(handle.api_key())).await, 200);
    assert_eq!(
        chat(&handle, None).await,
        401,
        "engine must require the key"
    );
    assert!(sup.is_running("a"));
    // The same spec returns the same process.
    let again = sup
        .ensure(spec("a", &[("FAKE_LOADING_MS", "600")]))
        .await
        .unwrap();
    assert_eq!(again.port, handle.port);
    // Logs never contain the key.
    assert!(sup.logs("a").iter().all(|l| !l.contains(handle.api_key())));
    sup.stop_all().await;
    assert!(!sup.is_running("a"));
}

#[tokio::test]
async fn late_binding_and_env_port() {
    let (sup, _dir) = supervisor();
    let mut s = spec(
        "late",
        &[("FAKE_START_DELAY_MS", "700"), ("FAKE_PORT_VAR", "MY_PORT")],
    );
    s.port = PortArg::Env("MY_PORT".into());
    let handle = sup.ensure(s).await.unwrap();
    assert_eq!(chat(&handle, Some(handle.api_key())).await, 200);
    sup.stop_all().await;
}

#[tokio::test]
async fn host_and_port_in_one_variable() {
    let (sup, _dir) = supervisor();
    let mut s = spec("addr", &[("FAKE_ADDR_VAR", "MY_HOST")]);
    s.port = PortArg::Addr {
        var: "MY_HOST".into(),
        host: "127.0.0.1".into(),
    };
    let handle = sup.ensure(s).await.unwrap();
    assert_eq!(chat(&handle, Some(handle.api_key())).await, 200);
    sup.stop_all().await;
}

#[tokio::test]
async fn concurrent_starts_share_one_process() {
    let (sup, _dir) = supervisor();
    let s = spec("shared", &[("FAKE_LOADING_MS", "300")]);
    let (a, b) = tokio::join!(sup.ensure(s.clone()), sup.ensure(s));
    assert_eq!(a.unwrap().port, b.unwrap().port);
    assert_eq!(sup.processes().len(), 1);
    sup.stop_all().await;
}

#[tokio::test]
async fn changed_configuration_restarts() {
    let (sup, _dir) = supervisor();
    let first = sup.ensure(spec("cfg", &[])).await.unwrap();
    let mut changed = spec("cfg", &[]);
    changed.args.push("--unused-flag".into());
    let second = sup.ensure(changed).await.unwrap();
    assert_ne!(first.port, second.port);
    assert_eq!(sup.processes().len(), 1);
    sup.stop_all().await;
}

#[tokio::test]
async fn failing_start_reports_output_and_gives_up_after_three_tries() {
    let (sup, _dir) = supervisor();
    for _ in 0..3 {
        match sup.ensure(spec("bad", &[("FAKE_FAIL_START", "1")])).await {
            Err(EngineError::ExitedDuringStart { tail, code, .. }) => {
                assert_eq!(code, Some(2));
                assert!(tail.contains("failing on purpose"), "{tail}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(matches!(
        sup.ensure(spec("bad", &[("FAKE_FAIL_START", "1")])).await,
        Err(EngineError::TooManyFailures { .. })
    ));
    let info = sup.processes();
    assert_eq!(info[0].state, EngineState::Failed);
    // An explicit stop clears the failure history.
    sup.stop("bad").await;
    assert!(matches!(
        sup.ensure(spec("bad", &[("FAKE_FAIL_START", "1")])).await,
        Err(EngineError::ExitedDuringStart { .. })
    ));
}

#[tokio::test]
async fn crash_is_detected_and_restarted_on_next_use() {
    let (sup, _dir) = supervisor();
    let s = spec("crashy", &[("FAKE_EXIT_AFTER_MS", "400")]);
    let first = sup.ensure(s.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(!sup.is_running("crashy"));
    let second = sup.ensure(s).await.unwrap();
    assert_ne!(first.port, second.port);
    assert_eq!(sup.processes()[0].restarts, 1);
    sup.stop_all().await;
}

#[tokio::test]
async fn start_timeout_kills_the_process() {
    let (sup, _dir) = supervisor();
    let mut s = spec("slow", &[("FAKE_LOADING_MS", "60000")]);
    s.start_timeout = Duration::from_millis(800);
    assert!(matches!(
        sup.ensure(s).await,
        Err(EngineError::StartTimeout { .. })
    ));
    assert!(!sup.is_running("slow"));
}

#[tokio::test]
async fn idle_engines_stop_but_busy_ones_do_not() {
    let (sup, _dir) = supervisor();
    let mut s = spec("idle", &[]);
    s.idle_timeout = Some(Duration::from_millis(200));
    let handle = sup.ensure(s.clone()).await.unwrap();

    let lease = handle.lease();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        sup.reap_idle().await.is_empty(),
        "busy engine must not stop"
    );
    drop(lease);

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sup.reap_idle().await, vec!["idle".to_string()]);
    assert!(!sup.is_running("idle"));
}

#[tokio::test]
async fn orphans_from_a_previous_session_are_killed() {
    let dir = tempfile::tempdir().unwrap();
    let port = {
        let sup = Supervisor::new(dir.path());
        let handle = sup.ensure(spec("orphan", &[])).await.unwrap();
        // Simulate an app crash: forget the supervisor without stopping.
        std::mem::forget(sup);
        handle.port
    };
    // A new session cleans up the leftover process.
    let _sup = Supervisor::new(dir.path());
    wait_until_gone(port).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_stop_all_works_inside_the_runtime() {
    // App exit calls this from inside the async runtime, where blocking on
    // the runtime would panic.
    let (sup, _dir) = supervisor();
    let a = sup.ensure(spec("a", &[])).await.unwrap();
    let b = sup.ensure(spec("b", &[])).await.unwrap();
    let urls = [a.base_url(), b.base_url()];
    sup.stop_all_blocking();
    assert!(!sup.is_running("a") && !sup.is_running("b"));
    for url in urls {
        let reachable = reqwest::Client::new()
            .get(format!("{url}/health"))
            .timeout(Duration::from_secs(1))
            .send()
            .await
            .is_ok();
        assert!(!reachable, "{url} still answers after stop_all_blocking");
    }
}

async fn listening(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

async fn wait_until_gone(port: u16) {
    for _ in 0..80 {
        if !listening(port).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the engine on port {port} is still there");
}

/// The pid of `key` once its process exists.
async fn pid_of(sup: &Supervisor, key: &str) -> u32 {
    for _ in 0..200 {
        let info = sup.processes().into_iter().find(|p| p.key == key);
        if let Some(pid) = info.and_then(|p| p.pid) {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{key} has no process");
}

fn process_exists(pid: u32) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid)
        .is_some_and(|p| p.status() != sysinfo::ProcessStatus::Zombie)
}

/// `spec` run through a launcher that stays its parent, like `uv`.
#[cfg(unix)]
fn launched_by_script(dir: &std::path::Path, key: &str, env: &[(&str, &str)]) -> LaunchSpec {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("launcher");
    std::fs::write(
        &script,
        format!("#!/bin/sh\n'{}' \"$@\" &\nwait\n", fake().display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut s = spec(key, env);
    s.program = script;
    s
}

#[tokio::test]
async fn stopping_an_engine_that_is_still_starting_ends_it() {
    let (sup, _dir) = supervisor();
    let s = spec("loading", &[("FAKE_LOADING_MS", "60000")]);
    let start = tokio::spawn({
        let (sup, s) = (sup.clone(), s.clone());
        async move { sup.ensure(s).await }
    });
    let pid = pid_of(&sup, "loading").await;
    assert_eq!(sup.processes()[0].state, EngineState::Starting);
    assert_eq!(sup.processes()[0].in_flight, 1);

    // A start asked for while the engine is being stopped is a new one.
    let mut again = s.clone();
    again.env.retain(|(k, _)| k != "FAKE_LOADING_MS");
    let (_, restarted) = tokio::join!(sup.stop("loading"), sup.ensure(again));
    assert!(matches!(
        start.await.unwrap(),
        Err(EngineError::Stopped { .. })
    ));
    assert!(!process_exists(pid));
    let handle = restarted.unwrap();
    assert!(listening(handle.port).await);
    let info = &sup.processes()[0];
    assert_eq!(info.restarts, 0, "stopping is not a failure");
    assert_eq!(info.last_error, None);
    sup.stop_all().await;
    assert!(!listening(handle.port).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_stop_all_ends_starting_engines() {
    let (sup, _dir) = supervisor();
    let start = tokio::spawn({
        let sup = sup.clone();
        async move {
            sup.ensure(spec("loading", &[("FAKE_LOADING_MS", "60000")]))
                .await
        }
    });
    let pid = pid_of(&sup, "loading").await;
    sup.stop_all_blocking();
    assert!(!process_exists(pid));
    assert!(matches!(
        start.await.unwrap(),
        Err(EngineError::Stopped { .. })
    ));
}

#[tokio::test]
async fn a_start_goes_on_when_the_caller_gives_up() {
    let (sup, _dir) = supervisor();
    let s = spec("patient", &[("FAKE_LOADING_MS", "1000")]);
    let gave_up = tokio::time::timeout(Duration::from_millis(200), sup.ensure(s.clone())).await;
    assert!(gave_up.is_err());
    let pid = pid_of(&sup, "patient").await;
    let handle = sup.ensure(s).await.unwrap();
    assert_eq!(pid_of(&sup, "patient").await, pid);
    assert!(listening(handle.port).await);
    sup.stop_all().await;
}

#[tokio::test]
async fn an_engine_that_becomes_busy_is_not_reaped() {
    let (sup, _dir) = supervisor();
    let mut specs = Vec::new();
    let mut handles = Vec::new();
    for key in ["one", "two"] {
        // Slow to stop, so the second is judged seconds after the first.
        let mut s = spec(key, &[("FAKE_IGNORE_TERM", "1")]);
        s.idle_timeout = Some(Duration::from_millis(200));
        handles.push(sup.ensure(s.clone()).await.unwrap());
        specs.push(s);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let reaping = tokio::spawn({
        let sup = sup.clone();
        async move { sup.reap_idle().await }
    });
    // The one being stopped is out of the list at once.
    let kept = loop {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let running: Vec<_> = handles.iter().filter(|h| sup.is_running(&h.key)).collect();
        if let [kept] = running[..] {
            break kept;
        }
    };
    let _lease = kept.lease();
    let stopped = reaping.await.unwrap();
    assert_eq!(stopped.len(), 1);
    assert_ne!(stopped[0], kept.key);
    assert!(listening(kept.port).await);

    // Handing an engine out counts as using it.
    drop(_lease);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = specs.into_iter().find(|s| s.key == kept.key).unwrap();
    sup.ensure(s).await.unwrap();
    assert!(sup.reap_idle().await.is_empty());
    sup.stop_all().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_reaches_what_a_launcher_started() {
    let (sup, dir) = supervisor();
    let s = launched_by_script(dir.path(), "launched", &[("FAKE_IGNORE_TERM", "1")]);
    let handle = sup.ensure(s).await.unwrap();
    sup.stop("launched").await;
    assert!(!listening(handle.port).await);
}

#[cfg(unix)]
#[tokio::test]
async fn orphans_behind_a_launcher_are_killed() {
    let dir = tempfile::tempdir().unwrap();
    let sup = Supervisor::new(dir.path());
    let s = launched_by_script(dir.path(), "orphan", &[]);
    let port = sup.ensure(s).await.unwrap().port;
    let pid = pid_of(&sup, "orphan").await;
    std::mem::forget(sup);

    // The pid belongs to another program by now: its start time differs.
    let records = dir.path().join("run").join("engines.json");
    let original = std::fs::read_to_string(&records).unwrap();
    let mut reused: serde_json::Value = serde_json::from_str(&original).unwrap();
    let start_time = reused[0]["start_time"].as_u64().unwrap();
    reused[0]["start_time"] = (start_time - 100).into();
    std::fs::write(&records, reused.to_string()).unwrap();
    let _sup = Supervisor::new(dir.path());
    assert!(process_exists(pid) && listening(port).await);

    std::fs::write(&records, original).unwrap();
    let _sup = Supervisor::new(dir.path());
    wait_until_gone(port).await;
    assert!(!process_exists(pid));
}
