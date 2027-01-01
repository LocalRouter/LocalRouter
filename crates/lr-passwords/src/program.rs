//! Running the program of a password manager.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use zeroize::Zeroizing;

use crate::terminal::Terminal;
use crate::{Error, FormValues, Result};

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
    /// Variables of the user's that would get in the way, unless given above.
    pub unset: &'a [&'a str],
    pub stdin: Option<&'a str>,
}

/// Where a program is: where the terminal finds it, or in an app that brings
/// it along.
pub(crate) fn find(name: &str) -> Option<PathBuf> {
    if let Some(path) = lr_utils::binary::find_binary(name) {
        return Some(path);
    }
    if name != crate::keepass::PROGRAM {
        return None;
    }
    #[cfg(target_os = "macos")]
    let apps = [
        Some("/Applications".into()),
        dirs::home_dir().map(|home| home.join("Applications")),
    ]
    .map(|dir| dir.map(|dir: PathBuf| dir.join("KeePassXC.app/Contents/MacOS")));
    #[cfg(not(target_os = "macos"))]
    let apps = ["ProgramFiles", "ProgramW6432"]
        .map(|name| std::env::var_os(name).map(|dir| PathBuf::from(dir).join("KeePassXC")));
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let found = apps.into_iter().flatten().map(|dir| dir.join(&file));
    found.into_iter().find(|path| path.is_file())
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
        tokio::task::spawn_blocking(move || find(name))
            .await
            .ok()
            .flatten()
            .ok_or_else(missing)
    }

    async fn command(&self, input: &Input<'_>) -> Result<std::process::Command> {
        let path = self.find().await?;
        let mut env: HashMap<String, String> =
            tokio::task::spawn_blocking(lr_utils::binary::shell_env)
                .await
                .unwrap_or_default();
        let given = |name: &str| input.env.iter().any(|(given, _)| *given == name);
        let unset = || input.unset.iter().filter(|name| !given(name));
        for name in unset() {
            env.remove(*name);
        }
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
        // It gets those of LocalRouter as well.
        for name in unset() {
            command.env_remove(name);
        }
        Ok(command)
    }

    /// Start it in a terminal, for questions it asks only there.
    pub(crate) async fn start_in_terminal(&self, args: &[&str]) -> Result<Terminal> {
        let input = Input {
            args,
            env: vec![("TERM", Zeroizing::new("dumb".into()))],
            ..Default::default()
        };
        let command = self.command(&input).await?;
        tokio::task::spawn_blocking(move || Terminal::start(&command))
            .await
            .map_err(|e| Error::Failed(e.to_string()))?
    }

    pub async fn spawn(&self, input: &Input<'_>) -> Result<Child> {
        Command::from(self.command(input).await?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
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

/// Text without the control sequences of a terminal, such as `ESC [ 2 K`.
pub(crate) fn without_escapes(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
            // A title, until a bell or `ESC \`.
            Some(']') => {
                let mut before = ' ';
                chars.by_ref().find(|c| {
                    let end = *c == '\u{7}' || (before == '\u{1b}' && *c == '\\');
                    before = *c;
                    end
                });
            }
            _ => {}
        }
    }
    plain
}

/// A directory only this user can look into.
pub(crate) fn create_private(dir: &std::path::Path) -> Result<()> {
    let failed = |e: std::io::Error| Error::Failed(format!("{}: {e}", dir.display()));
    std::fs::create_dir_all(dir).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(failed)?;
    }
    Ok(())
}

/// What was filled in for `key`, unless that is empty.
pub(crate) fn take(values: &mut FormValues, key: &str) -> Option<Zeroizing<String>> {
    values.remove(key).filter(|value| !value.trim().is_empty())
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
pub(crate) mod tests {
    use super::*;

    /// A script in place of the program of a password manager. What it does is
    /// told through files next to it.
    pub(crate) struct Fake {
        dir: tempfile::TempDir,
        name: &'static str,
    }

    impl Fake {
        pub(crate) fn new(name: &'static str, script: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join(name);
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { dir, name }
        }
        /// The options of a connection that uses it.
        pub(crate) fn options(
            &self,
            more: &[(&str, &str)],
        ) -> std::collections::BTreeMap<String, String> {
            let program = self.dir.path().join(self.name);
            let program = program.to_string_lossy().into_owned();
            let more = more.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            [("program".to_string(), program)]
                .into_iter()
                .chain(more)
                .collect()
        }
        pub(crate) fn own_dir(&self) -> PathBuf {
            self.dir.path().join("own")
        }
        pub(crate) fn path(&self, file: &str) -> String {
            self.dir.path().join(file).to_string_lossy().into_owned()
        }
        pub(crate) fn set(&self, file: &str, text: &str) {
            std::fs::write(self.path(file), text).unwrap();
        }
        pub(crate) fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
        }
        /// Until the program has removed it.
        pub(crate) async fn gone(&self, file: &str) {
            let file = self.dir.path().join(file);
            for _ in 0..1000 {
                if !file.exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("{} is still there", file.display());
        }
    }

    #[test]
    fn control_sequences_are_left_out() {
        let shown = "\u{1b}]0;title\u{7}\u{1b}[32mSelection\u{1b}[39m (1): \u{1b}[?25h\u{1b}=";
        assert_eq!(without_escapes(shown), "Selection (1): ");
        assert_eq!(without_escapes("a\u{1b}]8;;x\u{1b}\\b"), "ab");
    }

    const LIMIT: Duration = Duration::from_secs(10);

    fn sh() -> Program {
        Program::new("A shell", "sh", None)
    }

    #[tokio::test]
    async fn input_environment_and_output() {
        let input = Input {
            args: &[
                "-c",
                "read line; echo \"$line $LR_TEST${HOME+home}\"; echo problem >&2; exit 3",
            ],
            env: vec![("LR_TEST", Zeroizing::new("there".into()))],
            unset: &["HOME", "LR_TEST"],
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
