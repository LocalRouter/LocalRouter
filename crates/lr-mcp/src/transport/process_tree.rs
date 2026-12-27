//! The process of a stdio server together with everything it started.
//!
//! Most servers are started through a wrapper (`npx`, `uvx`, a shell) that
//! runs the real server as its child. Stopping only the wrapper would leave
//! that one behind, so on Unix the process leads a group of its own that is
//! signalled as a whole, and on Windows its process tree is ended.

use std::io;
use std::time::Duration;
use tokio::process::{Child, Command};

/// How long a server may take to exit by itself once its stdin is closed.
const EXIT_GRACE: Duration = Duration::from_secs(1);
/// How long it may take to exit after SIGTERM before it is killed.
#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
#[cfg(unix)]
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Ends the whole tree when dropped.
pub(super) struct ProcessTree {
    child: Child,
    /// The id of the process, which on Unix is also its group's. `None` once
    /// the tree has ended and the id may belong to something else.
    id: Option<u32>,
}

impl ProcessTree {
    /// Start `command` as the root of a new tree.
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        command.kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let child = command.spawn()?;
        let id = child.id();
        Ok(Self { child, id })
    }

    pub(super) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Whether the started process itself has exited. After that, only
    /// [`Self::stop`] may be used: it takes care of what it left behind.
    pub(super) fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    /// End the tree: let it exit by itself (its stdin has been closed), then
    /// ask it to terminate, then kill what is left.
    #[cfg(unix)]
    pub(super) async fn stop(mut self) {
        if self.wait_for_exit(EXIT_GRACE).await {
            return;
        }
        self.signal(libc::SIGTERM);
        if self.wait_for_exit(TERMINATE_GRACE).await {
            return;
        }
        tracing::debug!("MCP server ignored SIGTERM; killing it");
        self.signal(libc::SIGKILL);
        self.id = None;
        let _ = self.child.wait().await;
    }

    #[cfg(windows)]
    pub(super) async fn stop(mut self) {
        if tokio::time::timeout(EXIT_GRACE, self.child.wait())
            .await
            .is_ok()
        {
            self.id = None;
            return;
        }
        if let Some(id) = self.id.take() {
            let mut taskkill = Command::from(taskkill(id));
            let _ = taskkill.output().await;
        }
        let _ = self.child.kill().await;
    }

    #[cfg(not(any(unix, windows)))]
    pub(super) async fn stop(mut self) {
        self.id = None;
        let _ = self.child.kill().await;
    }

    /// Wait until no process of the group is left. The wrapper exiting is
    /// not enough: the server it started may outlive it.
    #[cfg(unix)]
    async fn wait_for_exit(&mut self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            // Reaps the process, which otherwise stays in its group
            let _ = self.child.try_wait();
            // Signal 0 only checks whether the group has members
            if !self.signal(0) {
                self.id = None;
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Signal the whole group; `false` if there is none any more.
    #[cfg(unix)]
    fn signal(&self, signal: libc::c_int) -> bool {
        let Some(id) = self.id else {
            return false;
        };
        // SAFETY: `killpg` has no memory effects. The id is the group this
        // process was spawned to lead, and it is forgotten as soon as the
        // group was seen empty.
        unsafe { libc::killpg(id as libc::pid_t, signal) == 0 }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal(libc::SIGKILL);
        #[cfg(windows)]
        if let Some(id) = self.id.take() {
            // Before the process itself is killed: its children can only be
            // found through it.
            let _ = taskkill(id).output();
        }
        // Killing the started process is left to `kill_on_drop`
    }
}

/// Keeps a background console program from opening a window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn taskkill(id: u32) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/T", "/F", "/PID", &id.to_string()])
        .creation_flags(CREATE_NO_WINDOW);
    command
}
