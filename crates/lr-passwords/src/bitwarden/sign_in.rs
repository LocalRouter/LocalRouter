//! Signing in with `bw login`. It asks for codes on the way: it keeps running
//! between the steps, and gets each answer through its input.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use super::{answer, Bitwarden, LIMIT};
use crate::program::{take, Input, Output};
use crate::{Error, Field, Form, FormValues, PasswordManager, Result, SignInStep, Unlock};

const PASSWORD_FORM: &str = "password";
const API_KEY_FORM: &str = "api_key";
const CODE_FORM: &str = "code";
const METHOD_FORM: &str = "method";

const PASSWORD: &str = "LOCALROUTER_BW_PASSWORD";
/// Until the user has to have found the code.
const CODE_LIMIT: Duration = Duration::from_secs(10 * 60);

pub fn forms() -> Vec<Form> {
    let server = || {
        Field::text("server", "Server")
            .optional()
            .placeholder("https://vault.bitwarden.com")
            .help("For EU accounts https://vault.bitwarden.eu, or the address of your own server.")
    };
    vec![
        Form {
            id: PASSWORD_FORM,
            title: "Master password".into(),
            description: String::new(),
            fields: vec![
                server(),
                Field::text("email", "Email").placeholder("you@example.com"),
                Field::secret("password", "Master password"),
            ],
            url: None,
        },
        Form {
            id: API_KEY_FORM,
            title: "API key".into(),
            description: "For accounts that sign in with a passkey, a security key or Duo. The key is in the web vault under Settings, Security, Keys.".into(),
            fields: vec![
                server(),
                Field::text("client_id", "client_id").placeholder("user.…"),
                Field::secret("client_secret", "client_secret"),
                Field::secret("password", "Master password"),
            ],
            url: None,
        },
    ]
}

/// A `bw login` that waits for an answer.
pub struct Running {
    child: Child,
    stdin: ChildStdin,
    stdout: JoinHandle<Zeroizing<String>>,
    stderr: JoinHandle<()>,
    /// What it asked so far.
    asked: Arc<Mutex<String>>,
    /// Its questions stay on the screen, and each comes only once.
    answered: Vec<Question>,
    since: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    Method,
    Code,
    NewDevice,
}

/// What `bw` asks for and was not answered yet, by the text it shows.
fn question(shown: &str, answered: &[Question]) -> Option<(Question, Form)> {
    let open = |question, text: &str| (!answered.contains(&question)).then(|| shown.find(text))?;
    let code = |title: &str, description: &str| Form {
        id: CODE_FORM,
        title: title.into(),
        description: description.into(),
        fields: vec![Field::text("code", "Code")],
        url: None,
    };
    if open(Question::NewDevice, "New device verification required").is_some() {
        let form = code(
            "New device",
            "Bitwarden sent a code to the email address of the account.",
        );
        Some((Question::NewDevice, form))
    } else if open(Question::Code, "Two-step login code:").is_some() {
        let form = code(
            "Two-step login",
            "Enter the code of your authenticator app, or the one Bitwarden sent by email.",
        );
        Some((Question::Code, form))
    } else if let Some(at) = open(Question::Method, "Two-step login method:") {
        let methods = methods(&shown[at..]);
        let choices: Vec<_> = methods
            .iter()
            .enumerate()
            .map(|(index, name)| ((index + 1).to_string(), name.clone()))
            .collect();
        (!choices.is_empty()).then(|| {
            let form = Form {
                id: METHOD_FORM,
                title: "Two-step login".into(),
                description: String::new(),
                fields: vec![Field {
                    choices,
                    ..Field::text("method", "Method")
                }],
                url: None,
            };
            (Question::Method, form)
        })
    } else {
        None
    }
}

/// The list under the question; the chosen line has an arrow in front. It is
/// complete once "Cancel" was shown.
fn methods(shown: &str) -> Vec<String> {
    let plain = without_escapes(shown);
    let mut methods = Vec::new();
    for line in plain.lines().skip(1) {
        let name = line.trim_start_matches(['❯', '>', ' ']).trim();
        if name == "Cancel" {
            return methods;
        }
        if !name.is_empty() && !name.starts_with(['─', '-', '(']) {
            methods.push(name.to_string());
        }
    }
    Vec::new()
}

/// Terminal control sequences, such as `ESC [ 2 K`.
fn without_escapes(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
        } else if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        }
    }
    plain
}

impl Running {
    fn new(mut child: Child) -> Self {
        let mut stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let asked = Arc::new(Mutex::new(String::new()));
        let shown = asked.clone();
        Self {
            stdin: child.stdin.take().expect("piped"),
            stdout: tokio::spawn(async move {
                let mut bytes = Zeroizing::new(Vec::new());
                let _ = stdout.read_to_end(&mut bytes).await;
                Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned())
            }),
            stderr: tokio::spawn(async move {
                let mut all = Vec::new();
                let mut buffer = [0u8; 4096];
                while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
                    all.extend_from_slice(&buffer[..read]);
                    // A character may be split between two reads.
                    *shown.lock() = String::from_utf8_lossy(&all).into_owned();
                }
            }),
            child,
            asked,
            answered: Vec::new(),
            since: std::time::Instant::now(),
        }
    }

    fn open_question(&self) -> Option<(Question, Form)> {
        question(&self.asked.lock(), &self.answered)
    }

    async fn reply(&mut self, text: &str) -> Result<()> {
        let asked = self.open_question();
        self.answered.extend(asked.map(|(question, _)| question));
        let text = Zeroizing::new(format!("{text}\n"));
        let sent = self.stdin.write_all(text.as_bytes()).await;
        sent.map_err(|_| Error::Failed("The sign-in has ended. Start again".into()))
    }

    /// Wait for its next question or its end.
    async fn advance(mut self) -> Result<(Option<Form>, Option<Self>, Option<Output>)> {
        let started = tokio::time::Instant::now();
        loop {
            if let Some((_, form)) = self.open_question() {
                return Ok((Some(form), Some(self), None));
            }
            if let Ok(ended) =
                tokio::time::timeout(Duration::from_millis(100), self.child.wait()).await
            {
                let ended = ended.map_err(|e| Error::Failed(e.to_string()))?;
                let _ = self.stderr.await;
                let stderr = Zeroizing::new(without_escapes(&self.asked.lock()));
                let output = Output {
                    success: ended.success(),
                    stdout: self.stdout.await.unwrap_or_default(),
                    stderr,
                };
                return Ok((None, None, Some(output)));
            }
            if started.elapsed() > LIMIT {
                return Err(Error::Failed("\"bw\" did not answer in time".into()));
            }
        }
    }
}

fn required(values: &mut FormValues, key: &str, label: &str) -> Result<Zeroizing<String>> {
    take(values, key).ok_or_else(|| Error::Failed(format!("{label} is missing")))
}

/// The address as `bw` takes it.
fn server_address(given: &str) -> Result<String> {
    let given = given.trim().trim_end_matches('/');
    let address = if given.contains("://") {
        given.to_string()
    } else {
        format!("https://{given}")
    };
    match url::Url::parse(&address) {
        Ok(url)
            if url.scheme() == "https"
                && url.host_str().is_some_and(|host| !host.starts_with('-')) =>
        {
            Ok(address)
        }
        _ => Err(Error::Failed(
            "The address of the server has to start with https://".into(),
        )),
    }
}

impl Bitwarden {
    pub(super) async fn sign_in_step(
        &self,
        form: &str,
        mut values: FormValues,
    ) -> Result<SignInStep> {
        let mut signing_in = self.signing_in.lock().await;
        let running = match form {
            PASSWORD_FORM | API_KEY_FORM => {
                *signing_in = None;
                self.choose_server(&mut values).await?;
                if form == API_KEY_FORM {
                    return self.sign_in_with_api_key(values).await;
                }
                let email = required(&mut values, "email", "The email address")?;
                let password = required(&mut values, "password", "The master password")?;
                let mut env = self.env()?;
                env.push((PASSWORD, password));
                let email = email.trim();
                if email.starts_with('-') || !email.contains('@') {
                    return Err(Error::Failed("The email address is not valid".into()));
                }
                let input = Input {
                    args: &["login", email, "--passwordenv", PASSWORD, "--response"],
                    env,
                    unset: &[],
                    stdin: None,
                };
                Running::new(self.program.spawn(&input).await?)
            }
            CODE_FORM | METHOD_FORM => {
                let mut running = signing_in
                    .take()
                    .filter(|running| running.since.elapsed() < CODE_LIMIT)
                    .ok_or_else(|| Error::Failed("The sign-in has ended. Start again".into()))?;
                let key = if form == CODE_FORM { "code" } else { "method" };
                let value = required(&mut values, key, "The answer")?;
                // One line, and nothing a terminal would take for a key.
                let value: String = value.trim().chars().filter(|c| !c.is_control()).collect();
                running.reply(&value).await?;
                running
            }
            _ => return Err(Error::Failed("There is no such way to sign in".into())),
        };
        match running.advance().await? {
            (Some(form), running, _) => {
                *signing_in = running;
                self.end_sign_in_later();
                Ok(SignInStep::Form(form))
            }
            (None, _, output) => {
                self.open(&answer(&output.expect("it has ended"))?)?;
                *self.synced.lock() = None;
                Ok(SignInStep::Done)
            }
        }
    }

    /// Nobody may come back with the answer.
    fn end_sign_in_later(&self) {
        let signing_in = Arc::downgrade(&self.signing_in);
        tokio::spawn(async move {
            tokio::time::sleep(CODE_LIMIT).await;
            if let Some(signing_in) = signing_in.upgrade() {
                let mut running = signing_in.lock().await;
                if running
                    .as_ref()
                    .is_some_and(|running| running.since.elapsed() >= CODE_LIMIT)
                {
                    *running = None;
                }
            }
        });
    }

    async fn choose_server(&self, values: &mut FormValues) -> Result<()> {
        if self.account().await != Err(Error::SignedOut) {
            return Err(Error::Failed(
                "\"bw\" is signed in already. Sign out first".into(),
            ));
        }
        let server = match take(values, "server") {
            Some(server) => server_address(&server)?,
            None => "https://vault.bitwarden.com".into(),
        };
        self.bw(&["config", "server", &server]).await.map(|_| ())
    }

    async fn sign_in_with_api_key(&self, mut values: FormValues) -> Result<SignInStep> {
        let id = required(&mut values, "client_id", "The client_id")?;
        let secret = required(&mut values, "client_secret", "The client_secret")?;
        let password = required(&mut values, "password", "The master password")?;
        let mut env = self.env()?;
        let trimmed = |text: &str| Zeroizing::new(text.trim().to_string());
        env.push(("BW_CLIENTID", trimmed(&id)));
        env.push(("BW_CLIENTSECRET", trimmed(&secret)));
        let input = Input {
            args: &["login", "--apikey", "--response", "--nointeraction"],
            env,
            unset: &[],
            stdin: None,
        };
        answer(&self.program.run(input, LIMIT).await?)?;
        *self.synced.lock() = None;
        // That signs in, but leaves the vault locked.
        self.unlock(Unlock::Password(password)).await?;
        Ok(SignInStep::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_told_by_their_text() {
        let id = |shown: &str| question(shown, &[]).map(|(_, form)| form.id);
        assert_eq!(id("? Two-step login code: "), Some(CODE_FORM));
        assert_eq!(
            id("? New device verification required. Enter OTP sent to login email: "),
            Some(CODE_FORM)
        );
        assert_eq!(id("Could not find data file"), None);
        // Not yet complete.
        assert_eq!(id("? Two-step login method: \n❯ Authenticator App\n"), None);
        let list = "? Two-step login method: \u{1b}[2m(Use arrow keys)\u{1b}[22m\n\
                    \u{1b}[36m❯ Authenticator App\u{1b}[39m \n  Email \n  ──────────────\n  Cancel \n";
        let (asked, form) = question(list, &[]).unwrap();
        // Shown again with the answer.
        assert!(question(list, &[asked]).is_none());
        let next = format!("{list}? Two-step login method: Email\n? Two-step login code: ");
        assert_eq!(question(&next, &[asked]).unwrap().1.id, CODE_FORM);
        assert_eq!(form.id, METHOD_FORM);
        assert_eq!(
            form.fields[0].choices,
            [
                ("1".to_string(), "Authenticator App".to_string()),
                ("2".to_string(), "Email".to_string())
            ]
        );
    }

    #[test]
    fn addresses_of_servers() {
        let address = |text: &str| server_address(text).ok();
        assert_eq!(
            address("vault.example.com/").as_deref(),
            Some("https://vault.example.com")
        );
        assert_eq!(
            address(" https://example.com/bw ").as_deref(),
            Some("https://example.com/bw")
        );
        assert_eq!(address("http://example.com"), None);
        assert_eq!(address("--help"), None);
    }
}
