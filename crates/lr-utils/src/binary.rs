//! Locating executables the way the user's terminal does.
//!
//! GUI processes do not inherit the PATH the user sees in a terminal:
//!
//! - a macOS `.app` launched from Finder/Dock starts with roughly
//!   `/usr/bin:/bin:/usr/sbin:/sbin`;
//! - a Linux `.desktop` launch inherits the session manager's PATH, which is
//!   set before the login shell sources `~/.zshrc` / `~/.profile`.
//!
//! Either way the directories where modern dev tooling actually installs —
//! `~/.local/bin`, `~/.opencode/bin`, fnm/nvm/volta node dirs, `~/.cargo/bin`,
//! `~/.bun/bin`, `/opt/homebrew/bin` — are missing, so a bare
//! [`which::which`] reports tools as "not installed" that run fine in the
//! user's terminal.
//!
//! [`find_binary`] resolves against the login-shell PATH (cached) and then a
//! small set of well-known user-local install directories.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

/// How long to wait for the login shell to print its PATH before giving up.
///
/// A misconfigured profile can block forever (e.g. one that prompts for
/// input); detection must not hang the app because of it. The limit is
/// generous because a real profile (nvm, sdkman, asdf, …) can take several
/// seconds on a cold start, and the app commonly starts right after login,
/// when the disk cache is cold and every login item is starting at once.
#[cfg(unix)]
const SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a fallback PATH (the login shell did not answer) is used before
/// the login shell is asked again.
const FALLBACK_RETRY_AFTER: Duration = Duration::from_secs(30);

struct CachedEnv {
    env: HashMap<String, String>,
    /// The PATH is the user's real one: from the login shell on Unix, the
    /// registry on Windows. A fallback PATH is only a stopgap.
    authoritative: bool,
    built_at: Instant,
}

impl CachedEnv {
    fn is_fresh(&self) -> bool {
        self.authoritative || self.built_at.elapsed() < FALLBACK_RETRY_AFTER
    }
}

static SHELL_ENV: RwLock<Option<CachedEnv>> = RwLock::new(None);

/// Serializes rebuilds, so callers that arrive together (every MCP server
/// starting at launch) share one login-shell probe instead of each spawning
/// their own.
static REBUILD: Mutex<()> = Mutex::new(());

/// Cached environment (currently just `PATH`) for locating and spawning
/// user-installed tools.
///
/// When the login shell could not be asked, the result is a fallback that is
/// used for [`FALLBACK_RETRY_AFTER`] and then probed again, so a slow first
/// probe does not leave the app with a bare PATH until it restarts.
pub fn shell_env() -> HashMap<String, String> {
    if let Some(env) = fresh_cached_env() {
        return env;
    }
    let _rebuild = REBUILD.lock().unwrap_or_else(|e| e.into_inner());
    // Another caller may have finished a rebuild while this one waited.
    if let Some(env) = fresh_cached_env() {
        return env;
    }
    rebuild_cache()
}

/// Rebuild the cached environment, e.g. after the user installed a tool
/// while the app was running (a "Refresh" button). On Windows this re-reads
/// PATH from the registry, which is where installers such as WinGet write it;
/// the running process never sees those changes otherwise.
pub fn refresh_shell_env() -> HashMap<String, String> {
    let _rebuild = REBUILD.lock().unwrap_or_else(|e| e.into_inner());
    rebuild_cache()
}

/// Build the cache on a background thread, so the login-shell probe (which
/// can take seconds) is under way before the first caller needs it.
pub fn warm_shell_env() {
    let spawned = std::thread::Builder::new()
        .name("shell-env-probe".to_string())
        .spawn(|| {
            shell_env();
        });
    if let Err(e) = spawned {
        tracing::debug!("Could not start the shell PATH probe thread: {e}");
    }
}

/// The user's login-shell `PATH`, falling back to the process `PATH`.
pub fn shell_path() -> Option<String> {
    shell_env().get("PATH").cloned()
}

fn fresh_cached_env() -> Option<HashMap<String, String>> {
    let guard = SHELL_ENV.read().ok()?;
    let cached = guard.as_ref()?;
    cached.is_fresh().then(|| cached.env.clone())
}

/// Callers must hold [`REBUILD`].
fn rebuild_cache() -> HashMap<String, String> {
    let (env, authoritative) = build_shell_env();
    if !authoritative {
        tracing::warn!(
            "Login shell PATH unavailable; using a fallback PATH and retrying in {}s",
            FALLBACK_RETRY_AFTER.as_secs()
        );
    }
    if let Ok(mut guard) = SHELL_ENV.write() {
        *guard = Some(CachedEnv {
            env: env.clone(),
            authoritative,
            built_at: Instant::now(),
        });
    }
    env
}

/// The environment, and whether its PATH is authoritative (see [`CachedEnv`]).
fn build_shell_env() -> (HashMap<String, String>, bool) {
    let mut env = HashMap::new();

    let (path, authoritative) = match login_shell_path().or_else(windows_registry_path) {
        Some(path) => (Some(path), true),
        None => (
            fallback_path(std::env::var("PATH").ok(), &existing_fallback_dirs()),
            false,
        ),
    };

    if let Some(path) = path {
        env.insert("PATH".to_string(), path);
    }

    (env, authoritative)
}

/// `process_path` followed by each of `extra_dirs` it does not already list.
///
/// A GUI launch's process PATH (`/usr/bin:/bin:/usr/sbin:/sbin` on macOS)
/// misses where package managers install, so a bare `npx` or a script whose
/// `#!/usr/bin/env node` needs `node` would fail. Appending keeps the system
/// directories first, as a login shell would.
fn fallback_path(process_path: Option<String>, extra_dirs: &[PathBuf]) -> Option<String> {
    let mut entries: Vec<PathBuf> = process_path
        .as_deref()
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    for dir in extra_dirs {
        if !entries.contains(dir) {
            entries.push(dir.clone());
        }
    }
    if entries.is_empty() {
        return None;
    }
    std::env::join_paths(entries)
        .ok()
        .and_then(|p| p.into_string().ok())
}

/// The [`fallback_bin_dirs`] that exist here. Inside a Flatpak sandbox the
/// PATH describes the host, whose directories we cannot check, so none are
/// added there.
fn existing_fallback_dirs() -> Vec<PathBuf> {
    if crate::sandbox::current().needs_host_proxy() {
        return Vec::new();
    }
    fallback_bin_dirs()
        .into_iter()
        .filter(|d| d.is_dir())
        .collect()
}

/// Ask the user's login shell for its `PATH`.
///
/// Runs `$SHELL -lic 'echo "$PATH"'`: `-l` sources the login profile, `-i` the
/// interactive rc file. Both are needed because tool installers write their
/// PATH export to either one depending on the shell. The quotes are for fish,
/// where PATH is a list: quoted it is joined with colons, else with spaces.
///
/// Returns `None` on Windows, where GUI processes already inherit the user's
/// full environment from the registry.
#[cfg(unix)]
fn login_shell_path() -> Option<String> {
    use std::process::Stdio;

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());

    // Inside a Flatpak sandbox the login shell we can reach is the runtime's,
    // whose PATH describes the runtime rather than the user's machine. Ask the
    // host's shell instead — that is the PATH every tool we spawn will see.
    let invocation = crate::sandbox::host_invocation(&shell, [], None);

    // Discard stdin so an interactive profile that tries to read from the
    // terminal gets EOF instead of blocking, and drop stderr so shell noise
    // ("you have mail", instrumentation banners) never reaches the parser.
    let mut child = invocation
        .into_command()
        .args(["-lic", "echo \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .inspect_err(|e| tracing::debug!("Could not run login shell {shell}: {e}"))
        .ok()?;

    let output = match wait_with_timeout(&mut child, SHELL_PATH_TIMEOUT) {
        Some(output) => output,
        None => {
            tracing::warn!("Login shell {shell} did not return a PATH in time; killing it");
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };

    if !output.status.success() {
        tracing::debug!("Login shell {shell} exited with {}", output.status);
        return None;
    }

    // The directories of a host PATH cannot be checked from inside a sandbox.
    let on_this_filesystem = !crate::sandbox::current().needs_host_proxy();
    let path = parse_login_path(&String::from_utf8_lossy(&output.stdout), on_this_filesystem);
    match &path {
        Some(_) => tracing::info!("Resolved login-shell PATH from {shell}"),
        None => tracing::warn!("Login shell {shell} did not print a usable PATH"),
    }
    path
}

/// The PATH in the output of the login shell: its last non-empty line, as an
/// interactive shell may print banners first.
///
/// `None` if the line is no colon-separated list of directories: with
/// `check_dirs`, at least one of them has to exist.
#[cfg(unix)]
fn parse_login_path(stdout: &str, check_dirs: bool) -> Option<String> {
    let path = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    std::env::split_paths(path)
        .any(|dir| dir.is_absolute() && (!check_dirs || dir.is_dir()))
        .then(|| path.to_string())
}

#[cfg(not(unix))]
fn login_shell_path() -> Option<String> {
    None
}

#[cfg(unix)]
fn windows_registry_path() -> Option<String> {
    None
}

/// Current machine + user PATH from the registry, followed by any entries of
/// the process PATH not already present.
#[cfg(windows)]
fn windows_registry_path() -> Option<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let read = |root, key: &str| -> Option<String> {
        RegKey::predef(root)
            .open_subkey(key)
            .ok()?
            .get_value::<String, _>("Path")
            .ok()
    };
    let machine = read(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    );
    let user = read(HKEY_CURRENT_USER, "Environment");
    if machine.is_none() && user.is_none() {
        return None;
    }
    let mut entries: Vec<String> = Vec::new();
    let process = std::env::var("PATH").unwrap_or_default();
    for part in [
        machine.unwrap_or_default(),
        user.unwrap_or_default(),
        process,
    ]
    .iter()
    .flat_map(|p| p.split(';'))
    .map(|p| expand_windows_env(p.trim()))
    .filter(|p| !p.is_empty())
    {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(&part)) {
            entries.push(part);
        }
    }
    Some(entries.join(";"))
}

/// Expand `%NAME%` references using the process environment.
#[cfg(any(windows, test))]
fn expand_windows_env(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// How long to wait for the end of a shell's output after it exited. What it
/// wrote itself is in the pipe by then; only programs it left running can
/// keep the pipe open.
#[cfg(unix)]
const OUTPUT_GRACE: Duration = Duration::from_millis(500);

/// Wait for `child`, giving up after `timeout` and returning its output.
///
/// `std::process::Child` has no timed wait, so poll `try_wait`. The polling
/// interval is short enough to stay responsive and long enough not to spin.
///
/// The output is read on a thread of its own, so a child that writes more
/// than a pipe holds can finish, and a program it leaves running in the
/// background delays the answer by no more than [`OUTPUT_GRACE`]. The thread
/// ends when that program does.
#[cfg(unix)]
fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::Output> {
    use std::io::Read;
    use std::sync::{mpsc, Arc};

    /// Only the end of the output matters to the callers.
    const MAX_OUTPUT: usize = 1024 * 1024;

    let deadline = Instant::now() + timeout;
    let output = Arc::new(Mutex::new(Vec::new()));
    let (finished_tx, finished) = mpsc::channel();

    if let Some(mut pipe) = child.stdout.take() {
        let output = Arc::clone(&output);
        std::thread::Builder::new()
            .name("shell-output".to_string())
            .spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut output = output.lock().unwrap_or_else(|e| e.into_inner());
                            output.extend_from_slice(&chunk[..n]);
                            if output.len() > 2 * MAX_OUTPUT {
                                let excess = output.len() - MAX_OUTPUT;
                                output.drain(..excess);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = finished_tx.send(());
            })
            .ok()?;
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = finished.recv_timeout(OUTPUT_GRACE);
                let stdout = std::mem::take(&mut *output.lock().unwrap_or_else(|e| e.into_inner()));
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
}

/// Directories tools commonly install into that a GUI PATH usually misses.
///
/// A safety net for when the shell probe could not answer (locked-down
/// `$SHELL`, container, sandbox, a profile slower than the timeout): consulted
/// by [`find_binary`] after both PATHs, and appended to the fallback PATH that
/// [`shell_env`] hands to spawned processes.
fn fallback_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(home) = dirs::home_dir() {
        dirs.extend([
            home.join(".local/bin"),
            home.join("bin"),
            home.join(".opencode/bin"),
            home.join(".cargo/bin"),
            home.join(".bun/bin"),
            home.join(".deno/bin"),
            home.join(".volta/bin"),
            home.join(".npm-global/bin"),
            home.join(".yarn/bin"),
            home.join(".claude/local"),
        ]);
    }

    dirs.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/snap/bin"),
        // Homebrew on Linux, MacPorts, Nix profiles.
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin"),
        PathBuf::from("/opt/local/bin"),
        PathBuf::from("/nix/var/nix/profiles/default/bin"),
        PathBuf::from("/run/current-system/sw/bin"),
    ]);

    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".nix-profile/bin"));
    }
    if let Ok(user) = std::env::var("USER") {
        dirs.push(PathBuf::from(format!("/etc/profiles/per-user/{user}/bin")));
    }

    #[cfg(windows)]
    dirs.extend(windows_fallback_dirs());

    dirs
}

/// Where Windows package managers put executables: WinGet's alias links and
/// portable package folders, the Store app-alias folder, `~/.local/bin`
/// (uv, the llama.app installer) and Scoop shims.
#[cfg(windows)]
fn windows_fallback_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        dirs.push(local.join(r"Microsoft\WinGet\Links"));
        dirs.push(local.join(r"Microsoft\WindowsApps"));
        // Portable WinGet packages (e.g. ggml.llamacpp) live in per-package
        // folders that WinGet adds to the user PATH.
        if let Ok(entries) = std::fs::read_dir(local.join(r"Microsoft\WinGet\Packages")) {
            dirs.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let profile = PathBuf::from(profile);
        dirs.push(profile.join(r".local\bin"));
        dirs.push(profile.join(r"scoop\shims"));
    }
    dirs
}

/// Locate an executable by name the way the user's terminal would.
///
/// Tries, in order: the process `PATH`, the login-shell `PATH`, then
/// well-known user-local install directories. Returns the resolved absolute
/// path, or `None` if the tool genuinely is not installed.
pub fn find_binary(name: &str) -> Option<PathBuf> {
    // Inside a Flatpak sandbox none of the checks below mean anything: the
    // tool lives on the host filesystem, which we cannot stat. Ask the host to
    // resolve it and trust its answer.
    if crate::sandbox::current().needs_host_proxy() {
        return find_binary_on_host(name);
    }

    if let Ok(path) = which::which(name) {
        return Some(path);
    }

    // Relative PATH entries resolve against cwd; absolute ones (the ones we
    // care about) do not. Root is a harmless stand-in when cwd is unavailable,
    // which can happen in sandboxed GUI contexts.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));

    if let Some(shell_path) = shell_path() {
        if let Ok(path) = which::which_in(name, Some(&shell_path), &cwd) {
            return Some(path);
        }
    }

    for dir in fallback_bin_dirs() {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if is_executable_file(&exe) {
                return Some(exe);
            }
        }
    }

    None
}

/// Looks up its first argument on the PATH.
///
/// The name can come from user-authored MCP config, so it is a positional
/// argument rather than part of the script: `$1` is never re-parsed as shell
/// syntax. `--` stops `command` from reading a leading dash as a flag.
#[cfg(unix)]
const FIND_ON_PATH: &str = "command -v -- \"$1\"";

/// Resolve an executable on the *host*, for Flatpak: with the PATH of the
/// user's login shell, but in `sh`, whose syntax does not depend on which
/// shell that is.
///
/// Returns the host-side absolute path. It is deliberately not validated
/// against our own filesystem — the whole point is that the path exists out
/// there and not in here — so callers must spawn it through
/// [`crate::sandbox::host_invocation`] rather than executing it directly.
#[cfg(unix)]
fn find_binary_on_host(name: &str) -> Option<PathBuf> {
    use std::process::Stdio;

    let mut child = crate::sandbox::host_invocation("/bin/sh", shell_env(), None)
        .into_command()
        .args(["-c", FIND_ON_PATH, "lr-probe", name])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .inspect_err(|e| tracing::debug!("Could not probe host for {name}: {e}"))
        .ok()?;

    let output = match wait_with_timeout(&mut child, SHELL_PATH_TIMEOUT) {
        Some(output) => output,
        None => {
            tracing::warn!("Host probe for {name} timed out; killing it");
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };

    if !output.status.success() {
        // A non-zero exit is `command -v` reporting "not installed".
        return None;
    }

    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // `command -v` also succeeds for shell builtins, which print something
    // that is not a path. Only an absolute path is executable by us.
    if !resolved.starts_with('/') {
        tracing::debug!("Host resolved {name} to a non-path ({resolved}); ignoring");
        return None;
    }

    Some(PathBuf::from(resolved))
}

#[cfg(not(unix))]
fn find_binary_on_host(_name: &str) -> Option<PathBuf> {
    // Flatpak is Linux-only, so this branch is unreachable in practice.
    None
}

/// Whether `path` is something we can actually execute.
///
/// Symlinks are followed (`metadata`, not `symlink_metadata`) because these
/// install dirs are full of them — `~/.local/bin/agy` is typically a link into
/// a versioned directory.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }

    // No execute bit: any regular file is a candidate.
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_windows_env_references() {
        std::env::set_var("LR_TEST_EXPAND", "C:\\Users\\me");
        assert_eq!(
            expand_windows_env("%LR_TEST_EXPAND%\\bin"),
            "C:\\Users\\me\\bin"
        );
        // Unknown variables and stray percent signs are left as-is.
        assert_eq!(expand_windows_env("%LR_NOPE_X%\\a"), "%LR_NOPE_X%\\a");
        assert_eq!(expand_windows_env("50%"), "50%");
    }

    #[test]
    fn refresh_rebuilds_the_cache() {
        let before = shell_env();
        let after = refresh_shell_env();
        assert_eq!(before.contains_key("PATH"), after.contains_key("PATH"));
        assert_eq!(shell_env(), after);
    }

    #[test]
    fn shell_env_always_yields_a_path() {
        // Either the login shell answered or we fell back to the process
        // PATH; a completely absent PATH would break every lookup.
        let env = shell_env();
        assert!(env.contains_key("PATH"), "shell_env() produced no PATH");
    }

    #[test]
    fn fallback_path_appends_missing_dirs_after_process_path() {
        let process = std::env::join_paths(["/usr/bin", "/bin"])
            .unwrap()
            .into_string()
            .unwrap();
        let extra = [
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/home/me/bin"),
        ];
        let path = fallback_path(Some(process), &extra).unwrap();
        let entries: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(
            entries,
            [
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/home/me/bin"),
            ]
        );
    }

    #[test]
    fn fallback_path_without_process_path_uses_extra_dirs() {
        let path = fallback_path(None, &[PathBuf::from("/opt/homebrew/bin")]).unwrap();
        assert_eq!(path, "/opt/homebrew/bin");
        assert_eq!(fallback_path(None, &[]), None);
    }

    #[test]
    fn fallback_env_expires_but_authoritative_env_does_not() {
        let old = Instant::now()
            .checked_sub(FALLBACK_RETRY_AFTER + Duration::from_secs(1))
            .expect("clock too close to its epoch");
        let entry = |authoritative, built_at| CachedEnv {
            env: HashMap::new(),
            authoritative,
            built_at,
        };
        assert!(entry(false, Instant::now()).is_fresh());
        assert!(!entry(false, old).is_fresh());
        assert!(entry(true, old).is_fresh());
    }

    #[test]
    fn shell_path_is_cached_and_stable() {
        assert_eq!(shell_path(), shell_path());
    }

    #[cfg(unix)]
    #[test]
    fn resolved_path_contains_a_real_directory() {
        let path = shell_path().expect("a PATH should always resolve");
        assert!(
            path.split(':').any(|entry| Path::new(entry).is_dir()),
            "no entry in resolved PATH exists: {path}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn login_path_must_be_a_list_of_existing_directories() {
        // What fish prints for an unquoted $PATH.
        assert_eq!(
            parse_login_path("/usr/local/bin /usr/bin /bin\n", true),
            None
        );
        assert_eq!(
            parse_login_path("Welcome!\nYou have mail.\n/nope:/usr/bin:/bin\n\n", true),
            Some("/nope:/usr/bin:/bin".to_string())
        );
        assert_eq!(parse_login_path("/nope/a:/nope/b\n", true), None);
        assert_eq!(
            parse_login_path("/nope/a:/nope/b\n", false),
            Some("/nope/a:/nope/b".to_string())
        );
        assert_eq!(parse_login_path("see bin/setup\n", false), None);
        assert_eq!(parse_login_path("\n", false), None);
    }

    #[cfg(unix)]
    fn run_shell(script: &str, timeout: Duration) -> Option<std::process::Output> {
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = wait_with_timeout(&mut child, timeout);
        let _ = child.kill();
        let _ = child.wait();
        output
    }

    #[cfg(unix)]
    #[test]
    fn a_program_left_in_the_background_does_not_hold_up_the_output() {
        let start = Instant::now();
        let output = run_shell("sleep 8 & echo /usr/bin:/bin", Duration::from_secs(20)).unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(output.stdout, b"/usr/bin:/bin\n");
    }

    #[cfg(unix)]
    #[test]
    fn output_larger_than_a_pipe_is_read_whole() {
        let output = run_shell(
            "head -c 200000 /dev/zero | tr '\\0' x; echo; echo /usr/bin:/bin",
            Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(output.stdout.len(), 200_000 + 1 + 14);
        assert!(output.stdout.ends_with(b"\n/usr/bin:/bin\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_does_not_finish_is_given_up() {
        assert!(run_shell("echo /bin; sleep 8", Duration::from_millis(300)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn host_lookup_script_finds_programs() {
        let find = |name: &str| {
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", FIND_ON_PATH, "lr-probe", name])
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        assert!(find("env").starts_with('/'));
        assert_eq!(find("$(echo env)"), "");
        assert_eq!(find("-v"), "");
    }

    #[test]
    fn finds_a_binary_that_exists() {
        // `sh` is present on every unix; `cmd` on every Windows.
        let name = if cfg!(unix) { "sh" } else { "cmd" };
        let found = find_binary(name);
        assert!(found.is_some(), "{name} should be locatable");
    }

    #[test]
    fn missing_binary_resolves_to_none() {
        assert!(find_binary("lr-definitely-not-a-real-binary-xyz").is_none());
    }

    #[test]
    fn directories_are_not_mistaken_for_executables() {
        // Guards the is_file() check: /usr/bin is executable-by-mode but is
        // not something we can run.
        assert!(!is_executable_file(Path::new("/usr")));
    }

    #[test]
    fn fallback_dirs_are_absolute() {
        for dir in fallback_bin_dirs() {
            assert!(dir.is_absolute(), "{dir:?} should be absolute");
        }
    }
}
