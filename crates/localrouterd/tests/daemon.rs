//! The program as a service manager and a user run it.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lr_control::{Client, EndpointFile, Grant, Target};
use serde_json::json;

struct Home {
    root: tempfile::TempDir,
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

impl Home {
    fn new() -> Self {
        let home = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let mut config = lr_config::AppConfig::default();
        config.server.port = free_port();
        config.proxy.port = free_port();
        std::fs::create_dir_all(home.dir()).unwrap();
        std::fs::write(
            home.dir().join("settings.yaml"),
            serde_json::to_string(&config).unwrap(),
        )
        .unwrap();
        home
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join(".localrouter-test")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_localrouterd"));
        command
            .args(args)
            .env("HOME", self.root.path())
            .env("LOCALROUTER_ENV", "test")
            .env("LOCALROUTER_KEYCHAIN", "file");
        command
    }

    fn output(&self, args: &[&str]) -> (bool, String) {
        let output = self.command(args).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.success(), text.trim().to_string())
    }
}

/// Ends the process also when the test fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn it_runs_is_controlled_with_a_token_and_stops_when_asked() {
    let home = Home::new();
    let port = free_port().to_string();
    assert!(!home.output(&["info"]).0);

    let args = ["--control-host", "0.0.0.0", "--control-port", &port];
    let child = home.command(&args).stderr(Stdio::null()).spawn().unwrap();
    let mut running = Running(child);
    let endpoint = until("it did not start", || EndpointFile::read(&home.dir()));
    let fingerprint = endpoint.fingerprint.clone().unwrap();
    let (_, info) = home.output(&["info"]);
    assert!(info.contains(&fingerprint), "{info}");

    // A second one leaves the first alone.
    assert!(!home.output(&["run", "--control-port", &port]).0);

    let (created, token) = home.output(&["token", "create", "laptop", "--grant", "read"]);
    assert!(created && token.starts_with("lrc-"), "{token}");
    let client = Client::new(&Target {
        url: format!("https://127.0.0.1:{port}"),
        token,
        fingerprint: Some(fingerprint),
    })
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let info = until("the new token was not noticed", || {
        runtime.block_on(client.info()).ok()
    });
    assert_eq!(info.grants, [Grant::Read]);
    let config = runtime.block_on(client.invoke("get_server_config", &json!({})));
    assert!(config.unwrap().contains("actual_port"));

    assert!(home.output(&["token", "list"]).1.contains("laptop"));
    assert!(home.output(&["token", "revoke", "laptop"]).0);
    until("the revoked token still works", || {
        runtime.block_on(client.info()).err()
    });

    let pid = running.0.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().unwrap().success());
    let status = until("it did not stop", || running.0.try_wait().unwrap());
    assert!(status.success(), "{status}");
    assert!(EndpointFile::read(&home.dir()).is_none());
}
