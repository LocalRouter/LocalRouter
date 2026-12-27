//! OS-specific path resolution for configuration files

use lr_types::{AppError, AppResult};
use std::path::{Path, PathBuf};

/// Get the configuration directory
///
/// Priority:
/// 1. Runtime override via `LOCALROUTER_ENV` environment variable: `~/.localrouter-{env}/`
/// 2. Development mode (debug builds): `~/.localrouter-dev/`
/// 3. Production mode (release builds): `~/.localrouter/`
pub fn config_dir() -> AppResult<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| AppError::Config("Could not determine home directory".to_string()))?;

    // Runtime override via environment variable (for testing)
    if let Ok(env_suffix) = std::env::var("LOCALROUTER_ENV") {
        return Ok(home.join(format!(".localrouter-{}", env_suffix)));
    }

    // Use separate directory for development/debug builds
    #[cfg(debug_assertions)]
    let dir = home.join(".localrouter-dev");

    #[cfg(not(debug_assertions))]
    let dir = home.join(".localrouter");

    Ok(dir)
}

/// Get the configuration file path
pub fn config_file() -> AppResult<PathBuf> {
    Ok(config_dir()?.join("settings.yaml"))
}

/// Get the API keys storage file path
pub fn api_keys_file() -> AppResult<PathBuf> {
    Ok(config_dir()?.join("api_keys.json"))
}

/// Get the logs directory
///
/// All platforms: `~/.localrouter/logs/`
pub fn logs_dir() -> AppResult<PathBuf> {
    Ok(config_dir()?.join("logs"))
}

/// Get the cache directory
///
/// All platforms: `~/.localrouter/cache/`
pub fn cache_dir() -> AppResult<PathBuf> {
    Ok(config_dir()?.join("cache"))
}

/// Get the secrets file path (for file-based keychain storage in development)
///
/// All platforms: `~/.localrouter/secrets.json`
pub fn secrets_file() -> AppResult<PathBuf> {
    Ok(config_dir()?.join("secrets.json"))
}

/// Ensure a directory exists. If necessary it is created for this user only;
/// one that exists is left as it is.
pub fn ensure_dir_exists(path: &Path) -> AppResult<()> {
    create_private_dir(path).map_err(|e| {
        AppError::Config(format!(
            "Failed to create directory {}: {}",
            path.display(),
            e
        ))
    })
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Ensure the configuration directory exists and only this user can enter it.
/// Conversations, logs and databases in it have no protection of their own.
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    create_private_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o7777;
        if mode & 0o077 != 0 {
            // A mounted directory can belong to someone else, or its file
            // system may have no permissions.
            if let Err(e) =
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & !0o077))
            {
                tracing::warn!(
                    "Other users of this machine may be able to read {}: {e}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use std::env;

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_enter_the_configuration_directory() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |dir: &Path| std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        let root = tempfile::tempdir().unwrap();

        for (name, create) in [
            ("a", ensure_private_dir as fn(&Path) -> std::io::Result<()>),
            ("b", |dir| {
                ensure_dir_exists(dir).map_err(std::io::Error::other)
            }),
        ] {
            let dir = root.path().join(name);
            create(&dir).unwrap();
            assert_eq!(mode(&dir), 0o700, "{name}");
        }

        let existing = root.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(existing.join("file"), "kept").unwrap();
        // Not necessarily ours.
        ensure_dir_exists(&existing).unwrap();
        assert_eq!(mode(&existing), 0o755);
        ensure_private_dir(&existing).unwrap();
        assert_eq!(mode(&existing), 0o700);
        assert_eq!(std::fs::read(existing.join("file")).unwrap(), b"kept");
    }

    #[test]
    fn test_config_dir() {
        let _lock = env_lock();
        env::remove_var("LOCALROUTER_ENV");

        let dir = config_dir().unwrap();
        assert!(!dir.as_os_str().is_empty());

        #[cfg(debug_assertions)]
        assert!(dir.to_string_lossy().ends_with(".localrouter-dev"));

        #[cfg(not(debug_assertions))]
        assert!(dir.to_string_lossy().ends_with(".localrouter"));
    }

    #[test]
    fn test_config_dir_with_env_override() {
        let _lock = env_lock();
        env::set_var("LOCALROUTER_ENV", "test");

        let dir = config_dir().unwrap();
        assert!(
            dir.to_string_lossy().ends_with(".localrouter-test"),
            "Expected path to end with .localrouter-test, got: {}",
            dir.display()
        );

        env::remove_var("LOCALROUTER_ENV");
    }

    #[test]
    fn test_config_dir_env_override_custom_suffix() {
        let _lock = env_lock();
        env::set_var("LOCALROUTER_ENV", "e2e-testing");

        let dir = config_dir().unwrap();
        assert!(
            dir.to_string_lossy().ends_with(".localrouter-e2e-testing"),
            "Expected path to end with .localrouter-e2e-testing, got: {}",
            dir.display()
        );

        env::remove_var("LOCALROUTER_ENV");
    }

    #[test]
    fn test_config_file() {
        let _lock = env_lock();
        env::remove_var("LOCALROUTER_ENV");
        let file = config_file().unwrap();
        assert!(file.to_string_lossy().ends_with("settings.yaml"));
    }

    #[test]
    fn test_api_keys_file() {
        let _lock = env_lock();
        env::remove_var("LOCALROUTER_ENV");
        let file = api_keys_file().unwrap();
        assert!(file.to_string_lossy().ends_with("api_keys.json"));
    }

    #[test]
    fn test_logs_dir() {
        let _lock = env_lock();
        env::remove_var("LOCALROUTER_ENV");
        let dir = logs_dir().unwrap();
        assert!(!dir.as_os_str().is_empty());

        #[cfg(debug_assertions)]
        assert!(dir.to_string_lossy().contains(".localrouter-dev"));

        #[cfg(not(debug_assertions))]
        assert!(dir.to_string_lossy().contains(".localrouter"));

        assert!(dir.to_string_lossy().ends_with("logs"));
    }

    #[test]
    fn test_cache_dir() {
        let _lock = env_lock();
        env::remove_var("LOCALROUTER_ENV");
        let dir = cache_dir().unwrap();
        assert!(!dir.as_os_str().is_empty());

        #[cfg(debug_assertions)]
        assert!(dir.to_string_lossy().contains(".localrouter-dev"));

        #[cfg(not(debug_assertions))]
        assert!(dir.to_string_lossy().contains(".localrouter"));

        assert!(dir.to_string_lossy().ends_with("cache"));
    }
}
