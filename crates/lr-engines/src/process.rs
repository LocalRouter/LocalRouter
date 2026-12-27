//! Child processes: building commands that see the user's tools, reading
//! their output, and stopping them with everything they started.

use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// A `tokio` command for `program` that runs with the user's login-shell
/// PATH and, inside a Flatpak sandbox, on the host (where the user's tools
/// live). Environment variables must be passed here rather than set on the
/// returned command, because under Flatpak they have to be forwarded to the
/// host process explicitly.
pub fn host_command(
    program: &Path,
    args: impl IntoIterator<Item = String>,
    env: Vec<(String, String)>,
) -> tokio::process::Command {
    let mut all_env: Vec<(String, String)> = lr_utils::binary::shell_env().into_iter().collect();
    all_env.extend(env);
    let invocation = lr_utils::sandbox::host_invocation(&program.to_string_lossy(), all_env, None);
    let mut cmd = tokio::process::Command::new(&invocation.program);
    cmd.args(&invocation.leading_args).args(args);
    for (k, v) in &invocation.envs {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        // Don't flash a console window for background engines.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Call `on_line` for each line of `reader`, without its line ending, until
/// the end of the output. Bytes that are not UTF-8 are replaced: closing the
/// pipe over them would end the program that is still writing to it.
pub(crate) async fn for_each_line(reader: impl AsyncRead + Unpin, mut on_line: impl FnMut(&str)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    while matches!(reader.read_until(b'\n', &mut buf).await, Ok(n) if n > 0) {
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        on_line(&String::from_utf8_lossy(line));
        buf.clear();
    }
}

/// Send `signal` to the process group led by `pid`. Returns whether it
/// reached a process.
#[cfg(unix)]
pub(crate) fn signal_group(pid: u32, signal: libc::c_int) -> bool {
    // 0 and 1 would address our own group and every process.
    pid > 1 && unsafe { libc::killpg(pid as libc::pid_t, signal) } == 0
}

/// Whether the process group led by `pid` still has members.
#[cfg(unix)]
pub(crate) fn group_alive(pid: u32) -> bool {
    signal_group(pid, 0)
}

/// End `pid` and its descendants at once (Windows has no graceful signal
/// for programs without a window).
#[cfg(windows)]
pub(crate) fn kill_tree_now(pid: u32) -> bool {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Stop what is left of the process group led by `pid`: ask it to
/// terminate, then kill what is still there after `grace`. The leader must
/// have been reaped, or be reaped meanwhile.
#[cfg(unix)]
pub(crate) async fn stop_group(pid: u32, grace: Duration) {
    signal_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while group_alive(pid) {
        if Instant::now() >= deadline {
            signal_group(pid, libc::SIGKILL);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Stop `child` and everything it started: programs run through a launcher
/// (`uv`, a shell) live in processes below it. On Unix the child must lead
/// its own process group.
pub(crate) async fn stop_tree(child: &mut tokio::process::Child, grace: Duration) {
    // `None` once the child was reaped.
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            let _ = tokio::join!(stop_group(pid, grace), child.wait());
        }
        #[cfg(windows)]
        {
            let _ = grace;
            let _ = tokio::task::spawn_blocking(move || kill_tree_now(pid)).await;
        }
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_survive_bytes_that_are_not_utf8() {
        let mut lines = Vec::new();
        let input: &[u8] = b"a\xffb\nwindows\r\n\nlast";
        for_each_line(input, |l| lines.push(l.to_string())).await;
        assert_eq!(lines, ["a\u{fffd}b", "windows", "", "last"]);
    }
}
