//! Signing in with `keeper login`. It asks for the approval of the device, for
//! codes and for the password in a terminal only, so it gets one. It stays
//! there between the steps.

use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::{Keeper, Stored};
use crate::program::take;
use crate::terminal::Terminal;
use crate::{stored, Error, Field, Form, FormValues, Result, SignInStep};

pub(super) const PASSWORD_FORM: &str = "password";
const APPROVE_FORM: &str = "approve";
const APPROVED_FORM: &str = "approved";
const METHOD_FORM: &str = "method";
const CODE_FORM: &str = "code";

/// Until its next question or its end.
const LIMIT: Duration = Duration::from_secs(120);
/// Until the user has to have found the code, or approved the device.
const ANSWER_LIMIT: Duration = Duration::from_secs(10 * 60);

/// It asks that before every command, and a "no" cancels the request.
pub(super) const SHARE_REQUEST: &str = "Do you want to accept these request?";
pub(super) const ANSWER_SHARE_REQUEST: &str =
    "Somebody wants to share records with you. Accept or decline that in Keeper, then try again here";

/// A `keeper login` that waits for an answer.
pub(super) struct Running {
    terminal: Terminal,
    email: String,
    password: Zeroizing<String>,
    /// Stored once it has signed in, if this is a new account.
    new_account: bool,
    /// How much of what it has shown was dealt with.
    seen: usize,
    asked_password: bool,
    skipped_fingerprint: bool,
    /// Keeper does not want the code again for some time.
    remembered: bool,
    /// How the device is approved.
    approval: Option<Approval>,
    /// It was sent, so that is not chosen any more.
    approval_sent: bool,
    /// The two-step method that was chosen, by its number.
    method: Option<String>,
    since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Approval {
    Email,
    Push,
    TwoStep,
}

impl Approval {
    const ALL: [(Self, &'static str, &'static str); 3] = [
        (Self::Email, "1", "Email with a link and a code"),
        (
            Self::Push,
            "2",
            "Notification on another device with Keeper",
        ),
        (Self::TwoStep, "3", "Two-step code"),
    ];
}

/// What Commander waits for, by the text at the end of what it shows.
#[derive(Debug, PartialEq, Eq)]
enum Question {
    Device,
    /// Numbers and names; empty when it asks again.
    Method(Vec<(String, String)>),
    /// The longest time for which it can remember the code.
    Remember(String),
    Code,
    Password,
    Company,
}

fn question(shown: &str) -> Option<Question> {
    let last = shown.lines().last()?.trim();
    if last.starts_with("Selection (") && last.ends_with("to check approval status):") {
        Some(Question::Device)
    } else if last.starts_with("Selection (or paste SSO Token") && last.ends_with(':') {
        Some(Question::Company)
    } else if last.starts_with("Selection (") && last.ends_with("to cancel):") {
        Some(Question::Method(methods(shown)))
    } else if last.starts_with("Change 2FA duration?") && last.ends_with("):") {
        let (_, options) = last.split_once("Options are:")?;
        let (options, _) = options.split_once('(')?;
        let longest = options.split(',').next_back()?.trim();
        Some(Question::Remember(longest.into()))
    } else if last.ends_with("Enter 2FA Code:") {
        Some(Question::Code)
    } else if last.ends_with("Password:") {
        Some(Question::Password)
    } else {
        None
    }
}

/// The list of two-step methods, such as `  1. Send SMS Code ****12`.
fn methods(shown: &str) -> Vec<(String, String)> {
    let Some(list) = shown.find("Select your 2FA method:") else {
        return Vec::new();
    };
    let lines = shown[list..].lines().filter_map(|line| {
        let (number, name) = line.trim().split_once(". ")?;
        number.parse::<u32>().ok()?;
        // It would want the key in this computer, and a touch at the right time.
        let usable = !name.starts_with("WebAuthN");
        usable.then(|| (number.to_string(), friendly(name)))
    });
    lines.collect()
}

fn friendly(name: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        (
            "TOTP (Google and Microsoft Authenticator)",
            "Authenticator app",
        ),
        ("Send SMS Code", "Text message"),
        ("DUO", "Duo"),
        ("Backup Codes", "Backup code"),
    ];
    for (theirs, ours) in NAMES {
        if let Some(rest) = name.strip_prefix(theirs) {
            return format!("{ours}{rest}");
        }
    }
    name.into()
}

/// What it says about the last answer if that did not work; `text` starts
/// with that answer.
fn complaint(text: &str) -> Option<String> {
    if text.contains("Invalid code") || text.contains("Invalid 2FA code") {
        return Some("The code is not correct.".into());
    }
    if text.contains("Was unable to send SMS") {
        return Some("Keeper could not send the text message.".into());
    }
    // A reason of the server, above the question that comes again.
    let (before, _) = text.split_once("Waiting for device approval.")?;
    let said = before.lines().skip(1).map(str::trim);
    let said = said.filter(|line| !line.is_empty()).last()?;
    Some(said.chars().take(300).collect())
}

/// Whether it did send what the device is approved with.
fn sent(text: &str) -> bool {
    const SENT: [&str; 3] = ["Email sent to", "Push notification sent.", "2FA code sent."];
    SENT.iter().any(|sent| text.contains(sent))
}

fn with_complaint(complaint: Option<String>, text: &str) -> String {
    match complaint {
        Some(complaint) => format!("{complaint} {text}"),
        None => text.into(),
    }
}

fn approve_form(problem: Option<String>) -> Form {
    let choices = Approval::ALL.map(|(_, key, name)| (key.to_string(), name.to_string()));
    let text = "Keeper does not know this computer yet, or wants it approved again. Choose how to approve it.";
    Form {
        id: APPROVE_FORM,
        title: "Approve this computer".into(),
        description: with_complaint(problem, text),
        fields: vec![Field {
            choices: choices.into(),
            ..Field::text("method", "Approve it with")
        }],
        url: None,
    }
}

fn approved_form(how: Approval, email: &str, problem: Option<String>) -> Form {
    let code = Field::text("code", "Code");
    let (text, code) = match how {
        Approval::Email => (
            format!("Keeper sent an email to {email}. Open the link in it, or enter its code here. Then continue."),
            Some(code.optional()),
        ),
        Approval::Push => (
            "Approve this computer in Keeper on your other device. Then continue.".into(),
            None,
        ),
        Approval::TwoStep => (
            "Enter the code of your authenticator app, or the one Keeper sent you.".into(),
            Some(code),
        ),
    };
    Form {
        id: APPROVED_FORM,
        title: "Approve this computer".into(),
        description: with_complaint(problem, &text),
        fields: code.into_iter().collect(),
        url: None,
    }
}

fn method_form(methods: Vec<(String, String)>) -> Form {
    Form {
        id: METHOD_FORM,
        title: "Two-step login".into(),
        description: String::new(),
        fields: vec![Field {
            choices: methods,
            ..Field::text("method", "Method")
        }],
        url: None,
    }
}

fn code_form(problem: Option<String>) -> Form {
    Form {
        id: CODE_FORM,
        title: "Two-step login".into(),
        description: with_complaint(problem, "Enter the code of your two-step login."),
        fields: vec![Field::text("code", "Code")],
        url: None,
    }
}

/// Why it ended without signing in.
fn failure(shown: &str) -> Error {
    let text = shown.to_lowercase();
    let has = |part: &str| text.contains(part);
    let known = if has("is locked") {
        "Keeper locked this account or this device"
    } else if has("license has expired") || has("account has expired") {
        "Your Keeper subscription has expired"
    } else if has("needs to be created") {
        "There is no Keeper account with this email address"
    } else {
        // Its last line, which is no answer of the user's.
        let last = shown.lines().rev().map(str::trim).find(|line| {
            let question = line.starts_with("Selection (") || line.contains("Code:");
            line.contains(' ') && !line.ends_with(':') && !question
        });
        let last: String = last.unwrap_or("It ended").chars().take(300).collect();
        return Error::Failed(format!("Keeper did not sign in: {last}"));
    };
    Error::Failed(known.into())
}

/// It says the first when it was started to run one command, and the other in
/// its own shell.
fn signed_in(shown: &str) -> bool {
    [
        "Keeper login successful.",
        "Successfully authenticated with",
    ]
    .iter()
    .any(|text| shown.contains(text))
}

/// Something it can ask in the middle that only Keeper's own apps can answer.
fn stuck(shown: &str) -> Option<&'static str> {
    if shown.contains("Master Password has expired") {
        Some("Your master password has expired. Change it in Keeper, then sign in here again")
    } else if shown.contains("Account transfer required") {
        Some("Keeper wants you to accept the transfer of your account. Do that in Keeper, then sign in here again")
    } else if shown.contains(SHARE_REQUEST) {
        Some(ANSWER_SHARE_REQUEST)
    } else {
        None
    }
}

impl Running {
    /// What it has shown since the last answer.
    fn new_text(&self) -> String {
        let shown = self.terminal.shown();
        shown.get(self.seen..).unwrap_or_default().to_string()
    }

    fn answer(&mut self, line: &str) -> Result<()> {
        self.seen = self.terminal.shown().len();
        self.terminal.enter(line)
    }

    /// Answer what needs no person, until it asks something else. `None` once
    /// it has signed in.
    async fn advance(&mut self) -> Result<Option<Form>> {
        let mut started = Instant::now();
        let mut problem = None;
        loop {
            let ended = self.terminal.ended().await;
            let text = self.new_text();
            if ended {
                let shown = self.terminal.shown();
                if !signed_in(&shown) {
                    return Err(failure(&shown));
                }
                // Otherwise it is not known whether the password is right.
                return if self.asked_password {
                    Ok(None)
                } else {
                    Err(Error::Failed(
                        "Keeper signed in without asking for the master password".into(),
                    ))
                };
            }
            if let Some(problem) = stuck(&text) {
                return Err(Error::Failed(problem.into()));
            }
            if !self.skipped_fingerprint && text.contains("Press Ctrl+C to skip biometric") {
                self.skipped_fingerprint = true;
                self.terminal.press("\u{3}")?;
            }
            let Some(question) = question(&text) else {
                if started.elapsed() > LIMIT {
                    return Err(Error::Failed("Keeper did not answer in time".into()));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            if !sent(&text) {
                problem = complaint(&text).or(problem);
            }
            started = Instant::now();
            match question {
                Question::Device => {
                    // An authenticator app has a code without being sent one.
                    let sent = sent(&text) || self.approval == Some(Approval::TwoStep);
                    return Ok(Some(match self.approval {
                        Some(how) if sent || self.approval_sent => {
                            if self.approval_sent {
                                let waiting = || "Keeper has not seen the approval yet.".into();
                                problem = problem.or_else(|| Some(waiting()));
                            }
                            self.approval_sent = true;
                            approved_form(how, &self.email, problem)
                        }
                        _ => approve_form(problem),
                    }));
                }
                Question::Method(methods) => {
                    let chosen = match (&self.method, methods.as_slice()) {
                        (Some(chosen), _) => chosen.clone(),
                        (None, [(only, _)]) => only.clone(),
                        (None, []) => {
                            return Err(Error::Failed("Your account uses a security key. Add another two-step method in Keeper, such as an authenticator app, to sign in here".into()))
                        }
                        (None, _) => return Ok(Some(method_form(methods))),
                    };
                    self.answer(&chosen)?;
                    self.method = Some(chosen);
                }
                // Every request signs in, and none of them can ask.
                Question::Remember(longest) => {
                    self.remembered = true;
                    self.answer(&longest)?;
                }
                Question::Code if !self.remembered => {
                    return Err(Error::Failed("With this two-step method Keeper wants a code every time, and LocalRouter has to sign in for each request. Choose another method, or ask the administrator of the account to let Keeper remember the code".into()))
                }
                Question::Code => return Ok(Some(code_form(problem))),
                Question::Password if self.asked_password => return Err(Error::WrongPassword),
                Question::Password => {
                    self.asked_password = true;
                    let password = self.password.clone();
                    self.answer(&password)?;
                }
                Question::Company => {
                    return Err(Error::Failed("Your account signs in through your company. Keeper's program wants that in a browser each time, so LocalRouter cannot use such accounts".into()))
                }
            }
        }
    }
}

impl Keeper {
    /// Ask Keeper whether the password is right. Nothing else would tell:
    /// Commander may be able to sign in without one.
    pub(super) async fn start(
        &self,
        email: &str,
        password: Zeroizing<String>,
        new_account: bool,
    ) -> Result<SignInStep> {
        let mut signing_in = self.signing_in.lock().await;
        *signing_in = None;
        if password.chars().any(char::is_control) {
            return Err(Error::WrongPassword);
        }
        let args = ["login", "--new-login", "--skip-scan", email];
        let running = Running {
            terminal: self.program.start_in_terminal(&args).await?,
            email: email.into(),
            password,
            new_account,
            seen: 0,
            asked_password: false,
            skipped_fingerprint: false,
            remembered: false,
            approval_sent: false,
            approval: None,
            method: None,
            since: Instant::now(),
        };
        self.go_on(&mut signing_in, running).await
    }

    pub(super) async fn answer(&self, form: &str, mut values: FormValues) -> Result<SignInStep> {
        let mut signing_in = self.signing_in.lock().await;
        let mut running = signing_in
            .take()
            .filter(|running| running.since.elapsed() < ANSWER_LIMIT)
            .ok_or_else(|| Error::Failed("The sign-in has ended. Start again".into()))?;
        let mut given = |key: &str| {
            // One line, and nothing a terminal would take for a key.
            let value = take(&mut values, key)?;
            let value: String = value.chars().filter(|c| !c.is_control()).collect();
            Some(value.trim().to_string())
        };
        let missing = || Error::Failed("The answer is missing".into());
        match form {
            APPROVE_FORM => {
                let chosen = given("method").ok_or_else(missing)?;
                let way = Approval::ALL.iter().find(|(_, key, _)| *key == chosen);
                let (way, key, _) = way.ok_or_else(missing)?;
                running.approval = Some(*way);
                running.answer(key)?;
            }
            APPROVED_FORM => match given("code") {
                Some(code) => running.answer(&format!("c {code}"))?,
                None => running.answer("")?,
            },
            METHOD_FORM => {
                let chosen = given("method").filter(|m| m.parse::<u32>().is_ok());
                let chosen = chosen.ok_or_else(missing)?;
                running.answer(&chosen)?;
                running.method = Some(chosen);
            }
            CODE_FORM => running.answer(&given("code").ok_or_else(missing)?)?,
            _ => return Err(Error::Failed("There is no such way to sign in".into())),
        }
        self.go_on(&mut signing_in, running).await
    }

    async fn go_on(
        &self,
        signing_in: &mut Option<Running>,
        mut running: Running,
    ) -> Result<SignInStep> {
        if let Some(form) = running.advance().await? {
            *signing_in = Some(running);
            self.end_sign_in_later();
            return Ok(SignInStep::Form(form));
        }
        if running.new_account {
            let email = running.email;
            stored::write(&self.dir, &Stored { email })?;
        }
        *self.password.lock() = Some(running.password);
        Ok(SignInStep::Done)
    }

    /// Nobody may come back with the answer.
    fn end_sign_in_later(&self) {
        let signing_in = std::sync::Arc::downgrade(&self.signing_in);
        tokio::spawn(async move {
            tokio::time::sleep(ANSWER_LIMIT).await;
            if let Some(signing_in) = signing_in.upgrade() {
                let mut running = signing_in.lock().await;
                let over = |running: &Running| running.since.elapsed() >= ANSWER_LIMIT;
                if running.as_ref().is_some_and(over) {
                    *running = None;
                }
            }
        });
    }
}
