//! A core on its own config directory and free ports.
#![allow(dead_code)]

use std::net::TcpListener;
use std::path::PathBuf;

use lr_core::{dispatch, Core};
use serde_json::Value;

pub struct Home {
    _root: tempfile::TempDir,
    pub dir: PathBuf,
    pub gateway: u16,
}

pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Point this process at a new home. Affects the whole test binary, so a
/// binary holds one test that starts cores.
pub fn new_home(edit: impl FnOnce(&mut lr_config::AppConfig)) -> Home {
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", root.path());
    std::env::set_var("USERPROFILE", root.path());
    std::env::set_var("LOCALROUTER_ENV", "test");
    std::env::set_var("LOCALROUTER_KEYCHAIN", "file");
    let dir = root.path().join(".localrouter-test");
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = lr_config::AppConfig::default();
    config.server.port = free_port();
    config.proxy.port = free_port();
    config.setup_wizard_shown = true;
    edit(&mut config);
    std::fs::write(
        dir.join("settings.yaml"),
        serde_yaml::to_string(&config).unwrap(),
    )
    .unwrap();
    Home {
        gateway: config.server.port,
        dir,
        _root: root,
    }
}

pub fn call(core: &Core, name: &str, args: Value) -> Value {
    let app = core.handle();
    let result = app.runtime().block_on(dispatch::dispatch(app, name, args));
    serde_json::from_str(&result.unwrap_or_else(|e| panic!("{name}: {e}"))).unwrap()
}
