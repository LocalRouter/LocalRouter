//! Running the program of a password manager.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use zeroize::Zeroizing;

use crate::{Error, Result};

/// More than any vault; a program that goes on without end is stopped.
const MAX_OUTPUT: u64 = 256 * 1024 * 1024;

pub struct Program {
    /// What to tell the user if it is missing.
    label: &'static str,
    name: &'static str,
    /// Set by the user if it is somewhere unusual.
    path: Option<String>,
}

pub struct Output {
    pub success: bool,
    pub stdout: Zeroizing<String>,
    pub stderr: Zeroizing<String>,
}

impl Output {
    /// Something to show about a failure: one line, and never of `stdout`,
    /// which may hold items.
    pub fn problem(&self) -> String {
        let line = self
            .stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("The program failed without saying why");
        line.chars().take(300).collect()
    }
}

/// What a program is started with.
#[derive(Default)]
pub struct Input<'a> {
    pub args: &'a [&'a str],
    pub env: Vec<(&'a str, Zeroizing<String>)>,
    pub stdin: Option<&'a str>,
}

impl Program {
    pub fn new(label: &'static str, name: &'static str, path: Option<String>) -> Self {
        let path = path.filter(|path| !path.trim().is_empty());
        Self { label, name, path }
    }

    pub async fn find(&self) -> Result<PathBuf> {
        let missing = || Error::NotInstalled(self.label.into());
        if let Some(path) = &self.path {
            let path = PathBuf::from(path.trim());
            return if path.is_file() {
                Ok(path)
            } else {
                Err(missing())
            };
        }
        let name = self.name;
        // The first search asks the login shell for its PATH.
        tokio::task::spawn_blocking(move || lr_utils::binary::find_binary(name))
            .await
            .ok()
            .flatten()
            .ok_or_else(missing)
    }

    async fn command(&self, input: &Input<'_>) -> Result<Command> {
        let path = self.find().await?;
        let mut env: HashMap<String, String> =
            tokio::task::spawn_blocking(lr_utils::binary::shell_env)
                .await
                .unwrap_or_default();
        for (name, value) in &input.env {
            env.insert((*name).into(), value.to_string());
        }
        let invocation = lr_utils::sandbox::host_invocation(&path.to_string_lossy(), env, None);
        let mut command = invocation.into_command();
        command.args(input.args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut command = Command::from(command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(command)
    }

    pub async fn spawn(&self, input: &Input<'_>) -> Result<Child> {
        self.command(input)
            .await?
            .spawn()
            .map_err(|e| Error::Failed(format!("Could not start {}: {e}", self.label)))
    }

    /// Run it to its end. It is killed if it takes longer than `limit`.
    pub async fn run(&self, input: Input<'_>, limit: Duration) -> Result<Output> {
        let mut child = self.spawn(&input).await?;
        let mut stdin = child.stdin.take().expect("piped");
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let given = input.stdin.map(|text| Zeroizing::new(text.to_string()));
        let work = async {
            let write = async {
                if let Some(text) = &given {
                    // It may end without reading all of it.
                    let _ = stdin.write_all(text.as_bytes()).await;
                }
                drop(stdin);
            };
            let ((), stdout, stderr, ended) = tokio::join!(
                write,
                read(stdout.expect("piped")),
                read(stderr.expect("piped")),
                child.wait()
            );
            let ended = ended.map_err(|e| Error::Failed(e.to_string()))?;
            Ok(Output {
                success: ended.success(),
                stdout: stdout?,
                stderr: stderr?,
            })
        };
        tokio::time::timeout(limit, work)
            .await
            .map_err(|_| Error::Failed(format!("{} did not answer in time", self.label)))?
    }
}

async fn read(from: impl tokio::io::AsyncRead + Unpin) -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new(Vec::new());
    from.take(MAX_OUTPUT)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| Error::Failed(e.to_string()))?;
    if bytes.len() as u64 == MAX_OUTPUT {
        return Err(Error::Failed("The answer is too large".into()));
    }
    Ok(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    fn sh() -> Program {
        Program::new("A shell", "sh", None)
    }

    #[tokio::test]
    async fn input_environment_and_output() {
        let input = Input {
            args: &[
                "-c",
                "read line; echo \"$line $LR_TEST\"; echo problem >&2; exit 3",
            ],
            env: vec![("LR_TEST", Zeroizing::new("there".into()))],
            stdin: Some("hello\n"),
        };
        let output = sh().run(input, LIMIT).await.unwrap();
        assert_eq!(output.stdout.trim(), "hello there");
        assert_eq!(output.problem(), "problem");
        assert!(!output.success);
    }

    #[tokio::test]
    async fn a_program_that_hangs_is_stopped() {
        let input = Input {
            args: &["-c", "sleep 60"],
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let limit = Duration::from_millis(200);
        assert!(sh().run(input, limit).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_missing_program_is_told_apart() {
        for program in [
            Program::new("It", "no-such-program-lr", None),
            Program::new("It", "sh", Some("/no/such/file".into())),
        ] {
            assert_eq!(
                program.find().await.unwrap_err(),
                Error::NotInstalled("It".into())
            );
        }
    }
}
