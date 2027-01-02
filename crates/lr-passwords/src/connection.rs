//! One password manager as clients see it: unlocked for all of them at once,
//! and locked again as its settings say.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use lr_config::{PasswordLockAfter, PasswordManagerConfig};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::search::search;
use crate::{
    Account, Draft, Error, FormValues, Item, ItemKind, ItemSummary, PasswordManager, Result,
    SecretField, SignInStep, System, Unlock,
};

/// After the user said no, calls do not ask again for this long.
const REFUSED_MS: u64 = 60_000;
/// Nobody used the computer for this long: it counts as idle, as in
/// Bitwarden's apps.
const IDLE_MS: u64 = 5 * 60_000;
/// [`Connection::tick`] is called every second. Such a gap is a sleep.
const SLEEP_GAP_MS: u64 = 15_000;
/// How often the screen lock and idle time are looked at.
const SYSTEM_EVERY_MS: u64 = 5_000;
/// Searches in a row do not read the whole vault again.
const ITEMS_FOR_MS: u64 = 60_000;
/// A vault that locks after each call, left open by a call that was dropped.
const IMMEDIATE_MS: u64 = 5_000;

/// Who needs the vault.
#[derive(Debug, Clone)]
pub struct Requester {
    pub client_id: String,
    pub client_name: String,
    /// The tool that was called.
    pub tool: String,
}

/// What a person is asked for a locked vault.
#[derive(Debug, Clone)]
pub struct UnlockRequest {
    pub connection: PasswordManagerConfig,
    pub account: Account,
    pub requester: Requester,
    /// The app of the password manager can be asked (again).
    pub app: bool,
    /// What can be typed in, such as a password.
    pub password: Option<&'static str>,
    /// Why it is not unlocked yet.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Refused,
    /// Ask the app of the password manager.
    UseApp,
}

/// What a connection needs from the program it is part of.
#[async_trait]
pub trait Host: Send + Sync {
    /// Ask a person. Unlocking with a password goes to
    /// [`Connection::unlock`] meanwhile, which ends this call.
    async fn ask_unlock(&self, request: UnlockRequest) -> Answer;
    /// The session of a vault that never locks, in the OS credential store.
    fn load_session(&self, id: &str) -> std::result::Result<Option<Zeroizing<String>>, String>;
    fn store_session(&self, id: &str, session: Option<&str>) -> std::result::Result<(), String>;
    /// It was locked, unlocked, signed in or out.
    fn changed(&self, id: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NotInstalled,
    SignedOut,
    Locked,
    Unlocked,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    pub account: Account,
    /// Why it failed.
    pub problem: Option<String>,
    /// Seconds until it locks if nobody uses it.
    pub locks_in: Option<u64>,
    /// The app of the password manager can unlock it.
    pub app: bool,
    /// What can be typed in to unlock it, such as a password.
    pub password: Option<&'static str>,
}

pub struct SearchResult {
    pub items: Vec<ItemSummary>,
    /// How many there are altogether.
    pub total: usize,
}

struct Lock {
    unlocked: bool,
    /// Changes with every lock and unlock.
    generation: u64,
    last_used: u64,
    last_tick: u64,
    last_system: u64,
    refused_until: u64,
}

pub struct Connection {
    config: RwLock<PasswordManagerConfig>,
    manager: Arc<dyn PasswordManager>,
    host: Arc<dyn Host>,
    system: Arc<dyn System>,
    lock: Mutex<Lock>,
    running: AtomicUsize,
    /// One prompt for everyone who waits.
    prompt: tokio::sync::Mutex<()>,
    /// Locking and unlocking, one after the other.
    changing: tokio::sync::Mutex<()>,
    unlocked: watch::Sender<bool>,
    /// How long the user may take, once they have begun to unlock it.
    answer_by: watch::Sender<Option<Instant>>,
    /// The session may be in the credential store.
    stored: AtomicBool,
    items: Mutex<Option<(u64, Arc<Vec<ItemSummary>>)>>,
}

/// A call that is using the vault. Until it ends, the vault does not lock for
/// not being used.
pub struct InUse<'a>(&'a Connection);

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        self.0.lock.lock().last_used = self.0.system.now_ms();
        self.0.running.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Connection {
    pub fn new(
        config: PasswordManagerConfig,
        manager: Arc<dyn PasswordManager>,
        host: Arc<dyn Host>,
        system: Arc<dyn System>,
    ) -> Self {
        let now = system.now_ms();
        Self {
            stored: AtomicBool::new(config.lock.after == PasswordLockAfter::Never),
            config: RwLock::new(config),
            manager,
            host,
            lock: Mutex::new(Lock {
                unlocked: false,
                generation: 0,
                last_used: now,
                last_tick: now,
                last_system: now,
                refused_until: 0,
            }),
            system,
            running: AtomicUsize::new(0),
            prompt: tokio::sync::Mutex::new(()),
            changing: tokio::sync::Mutex::new(()),
            unlocked: watch::Sender::new(false),
            answer_by: watch::Sender::new(None),
            items: Mutex::new(None),
        }
    }

    pub fn config(&self) -> PasswordManagerConfig {
        self.config.read().clone()
    }

    pub fn is_unlocked(&self) -> bool {
        self.lock.lock().unlocked
    }

    /// Use other settings from now on.
    pub fn set_config(&self, config: PasswordManagerConfig) {
        let before = std::mem::replace(&mut *self.config.write(), config.clone());
        if before.lock != config.lock {
            self.keep_session();
        }
    }

    /// Store the session if the vault never locks, and only then.
    fn keep_session(&self) {
        let config = self.config();
        let keep = config.lock.after == PasswordLockAfter::Never;
        let session = keep
            .then(|| self.manager.session())
            .flatten()
            .filter(|_| self.is_unlocked());
        let stored = session.as_ref().map(|session| session.as_str());
        if stored.is_none() && !self.stored.load(Ordering::Acquire) {
            return;
        }
        match self.host.store_session(&config.id, stored) {
            Ok(()) => self.stored.store(stored.is_some(), Ordering::Release),
            Err(error) => tracing::warn!(
                "The session of {} could not be changed in the credential store: {error}",
                config.name
            ),
        }
    }

    /// Delete a stored session, as the connection is removed.
    pub fn forget_session(&self) {
        let config = self.config();
        if let Err(error) = self.host.store_session(&config.id, None) {
            tracing::warn!(
                "The session of {} could not be deleted: {error}",
                config.name
            );
        }
    }

    /// Go on with the session of a vault that never locks, after a restart.
    pub async fn resume(&self) {
        let config = self.config();
        if config.lock.after != PasswordLockAfter::Never || !config.enabled {
            return;
        }
        let session = match self.host.load_session(&config.id) {
            Ok(Some(session)) => session,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!("The session of {} could not be read: {error}", config.name);
                return;
            }
        };
        let _changing = self.changing.lock().await;
        if self.is_unlocked() {
            return;
        }
        match self.manager.resume(session).await {
            Ok(()) => self.set_unlocked(),
            Err(error) => tracing::info!("{} has to be unlocked again: {error}", config.name),
        }
    }

    pub async fn status(&self) -> Status {
        let (state, account, problem) = match self.manager.account().await {
            Ok(account) if self.is_unlocked() => (State::Unlocked, account, None),
            Ok(account) => (State::Locked, account, None),
            Err(Error::NotInstalled(_)) => (State::NotInstalled, Account::default(), None),
            Err(Error::SignedOut) => (State::SignedOut, Account::default(), None),
            Err(error) => (State::Failed, Account::default(), Some(error.to_string())),
        };
        if state == State::SignedOut && self.is_unlocked() {
            // Another program signed it out.
            self.set_locked("it was signed out");
        }
        let locks_in = match self.config.read().lock.after {
            PasswordLockAfter::Minutes(minutes) if state == State::Unlocked => {
                let end = self.lock.lock().last_used + u64::from(minutes) * 60_000;
                Some(end.saturating_sub(self.system.now_ms()) / 1000)
            }
            _ => None,
        };
        Status {
            state,
            account,
            problem,
            locks_in,
            app: self.manager.unlocks_with_app(),
            password: self.manager.asks_for(),
        }
    }

    pub async fn sign_in(&self, form: &str, values: FormValues) -> Result<SignInStep> {
        let _changing = self.changing.lock().await;
        let step = self.manager.sign_in(form, values).await?;
        self.wait_for_answer(&step);
        if step == SignInStep::Done {
            if self.manager.is_unlocked() {
                self.set_unlocked();
                self.keep_session();
            } else {
                self.host.changed(&self.config.read().id);
            }
        }
        Ok(step)
    }

    /// Unlock on the user's own account, whoever else waits for it. More may be
    /// needed, for [`continue_unlock`](Self::continue_unlock).
    pub async fn start_unlock(&self, how: Unlock) -> Result<SignInStep> {
        let _changing = self.changing.lock().await;
        if self.is_unlocked() {
            return Ok(SignInStep::Done);
        }
        let step = self.manager.start_unlock(how).await?;
        self.wait_for_answer(&step);
        if step == SignInStep::Done {
            self.set_unlocked();
            self.keep_session();
        }
        Ok(step)
    }

    /// The next step of an unlock. It cannot sign in to another account.
    pub async fn continue_unlock(&self, form: &str, values: FormValues) -> Result<SignInStep> {
        let kind = crate::kind(&self.config.read().kind);
        let first = |kind: crate::Kind| kind.sign_in.iter().any(|first| first.id == form);
        if kind.is_some_and(first) {
            return Err(Error::Failed("There is no such step".into()));
        }
        self.sign_in(form, values).await
    }

    pub async fn cancel_sign_in(&self) {
        self.manager.cancel_sign_in().await;
        // Time to begin again.
        let answer_by = Instant::now() + Self::ASK_FOR;
        self.answer_by.send_replace(Some(answer_by));
    }

    /// Whoever waits for the vault waits while the user answers a step.
    fn wait_for_answer(&self, step: &SignInStep) {
        let answer_by =
            matches!(step, SignInStep::Form(_)).then(|| Instant::now() + Self::ANSWER_FOR);
        self.answer_by.send_replace(answer_by);
    }

    /// Ends when the user took too long to unlock it.
    async fn gave_up(&self) {
        let mut answer_by = self.answer_by.subscribe();
        let ask_until = Instant::now() + Self::ASK_FOR;
        loop {
            let until = answer_by.borrow_and_update().unwrap_or(ask_until);
            tokio::select! {
                _ = tokio::time::sleep_until(until.max(ask_until)) => return,
                _ = answer_by.changed() => {}
            }
        }
    }

    pub async fn sign_out(&self) -> Result<()> {
        let _changing = self.changing.lock().await;
        self.set_locked("signed out");
        self.keep_session();
        let result = self.manager.sign_out().await;
        self.host.changed(&self.config.read().id);
        result
    }

    /// Unlock it without asking for more than that.
    async fn unlock(&self, how: Unlock) -> Result<()> {
        let _changing = self.changing.lock().await;
        if self.is_unlocked() {
            return Ok(());
        }
        self.manager.unlock(how).await?;
        self.set_unlocked();
        self.keep_session();
        Ok(())
    }

    pub async fn lock(&self, reason: &str) -> Result<()> {
        // At once, whatever is still going on.
        self.set_locked(reason);
        let _changing = self.changing.lock().await;
        // It may have been unlocked while this waited.
        self.set_locked(reason);
        self.keep_session();
        self.manager.lock().await
    }

    fn set_unlocked(&self) {
        let now = self.system.now_ms();
        {
            let mut lock = self.lock.lock();
            lock.unlocked = true;
            lock.generation += 1;
            lock.last_used = now;
            lock.last_tick = now;
            lock.last_system = now;
            lock.refused_until = 0;
        }
        self.unlocked.send_replace(true);
        let config = self.config();
        tracing::info!("{} is unlocked", config.name);
        self.host.changed(&config.id);
    }

    fn set_locked(&self, reason: &str) {
        *self.items.lock() = None;
        {
            let mut lock = self.lock.lock();
            if !lock.unlocked {
                return;
            }
            lock.unlocked = false;
            lock.generation += 1;
        }
        self.unlocked.send_replace(false);
        let config = self.config();
        tracing::info!("{} is locked: {reason}", config.name);
        self.host.changed(&config.id);
    }

    /// Lock if it is time to. Called every second.
    pub async fn tick(&self) {
        let now = self.system.now_ms();
        let (slept, unused_for, look, generation) = {
            let mut lock = self.lock.lock();
            let slept = now.saturating_sub(lock.last_tick) > SLEEP_GAP_MS;
            lock.last_tick = now;
            if !lock.unlocked {
                return;
            }
            let look = now.saturating_sub(lock.last_system) >= SYSTEM_EVERY_MS;
            if look {
                lock.last_system = now;
            }
            let unused_for = now.saturating_sub(lock.last_used);
            (slept, unused_for, look, lock.generation)
        };
        let settings = self.config.read().lock.clone();
        let idle = self.running.load(Ordering::Acquire) == 0;
        let reason = match settings.after {
            PasswordLockAfter::Never | PasswordLockAfter::Restart => return,
            _ if settings.on_sleep && slept => Some("the computer slept"),
            PasswordLockAfter::Minutes(minutes)
                if idle && unused_for >= u64::from(minutes) * 60_000 =>
            {
                Some("it was not used")
            }
            PasswordLockAfter::Immediately if idle && unused_for >= IMMEDIATE_MS => {
                Some("the call has ended")
            }
            _ if look => {
                if settings.on_screen_lock && self.system.screen_locked().await == Some(true) {
                    Some("the screen is locked")
                } else if settings.on_idle
                    && self.system.idle_ms().await.is_some_and(|ms| ms >= IDLE_MS)
                {
                    Some("nobody used the computer")
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(reason) = reason {
            // It may have been locked and unlocked again meanwhile.
            if self.lock.lock().generation == generation {
                self.lock_and_log(reason).await;
            }
        }
    }

    async fn lock_and_log(&self, reason: &str) {
        if let Err(error) = self.lock(reason).await {
            tracing::warn!("{} could not be locked: {error}", self.config.read().name);
        }
    }

    /// Ask for an unlocked vault, if it is not.
    async fn open(&self, requester: &Requester) -> Result<()> {
        if self.is_unlocked() {
            return Ok(());
        }
        let _prompt = self.prompt.lock().await;
        if self.is_unlocked() {
            return Ok(());
        }
        if self.system.now_ms() < self.lock.lock().refused_until {
            return Err(Error::Refused(
                "The vault is locked, and the user just chose not to unlock it. Ask them before trying again"
                    .into(),
            ));
        }
        let account = self.manager.account().await?;
        let app = self.manager.unlocks_with_app();
        let mut note = None;
        let mut use_app = app;
        loop {
            if std::mem::take(&mut use_app) {
                match self.unlock(Unlock::App).await {
                    Ok(()) => return Ok(()),
                    Err(error) => note = Some(error.to_string()),
                }
            }
            let request = UnlockRequest {
                connection: self.config(),
                account: account.clone(),
                requester: requester.clone(),
                app,
                password: self.manager.asks_for(),
                note: note.take(),
            };
            let mut unlocked = self.unlocked.subscribe();
            let answer = tokio::select! {
                // A password was given to `unlock` meanwhile.
                biased;
                _ = unlocked.wait_for(|unlocked| *unlocked) => return Ok(()),
                answer = self.host.ask_unlock(request) => answer,
                _ = self.gave_up() => Answer::Refused,
            };
            match answer {
                Answer::UseApp if app => use_app = true,
                _ => {
                    self.lock.lock().refused_until = self.system.now_ms() + REFUSED_MS;
                    return Err(Error::Refused(
                        "The vault is locked, and it was not unlocked. The user can unlock it in LocalRouter, under Password managers"
                            .into(),
                    ));
                }
            }
        }
    }

    /// For what takes several calls.
    pub fn keep_open(&self) -> InUse<'_> {
        self.running.fetch_add(1, Ordering::AcqRel);
        InUse(self)
    }

    /// Do something with an unlocked vault.
    async fn with_vault<T, F>(
        &self,
        requester: &Requester,
        work: impl Fn(Arc<dyn PasswordManager>) -> F,
    ) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        for attempt in 0.. {
            self.open(requester).await?;
            let in_use = self.keep_open();
            self.lock.lock().last_used = self.system.now_ms();
            let generation = self.lock.lock().generation;
            let result = work(self.manager.clone()).await;
            drop(in_use);
            match result {
                Err(Error::Locked) if attempt == 0 => {
                    // Another program locked it, or it locked during the call.
                    if self.lock.lock().generation == generation {
                        self.set_locked("another program ended the session");
                    }
                }
                result => {
                    let immediately =
                        self.config.read().lock.after == PasswordLockAfter::Immediately;
                    if immediately && self.running.load(Ordering::Acquire) == 0 {
                        self.lock_and_log("the call has ended").await;
                    }
                    return result;
                }
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn all_items(&self, requester: &Requester) -> Result<Arc<Vec<ItemSummary>>> {
        if self.is_unlocked() {
            let now = self.system.now_ms();
            let items = self.items.lock().clone();
            if let Some((at, items)) = items {
                if now.saturating_sub(at) < ITEMS_FOR_MS {
                    self.lock.lock().last_used = now;
                    return Ok(items);
                }
            }
        }
        let items = self
            .with_vault(requester, |manager| async move { manager.items().await })
            .await?;
        let items = Arc::new(items);
        if self.is_unlocked() {
            *self.items.lock() = Some((self.system.now_ms(), items.clone()));
        }
        Ok(items)
    }

    /// Look for items by what is not secret about them.
    pub async fn search(
        &self,
        requester: &Requester,
        query: &str,
        limit: usize,
    ) -> Result<SearchResult> {
        let items = self.all_items(requester).await?;
        let mut items = search(&items, query);
        let total = items.len();
        items.truncate(limit);
        Ok(SearchResult { items, total })
    }

    /// What an item is called, if that was seen since it was unlocked.
    pub fn name_of(&self, id: &str) -> Option<String> {
        let items = self.items.lock().clone()?.1;
        let item = items.iter().find(|item| item.id == id)?;
        Some(match &item.username {
            Some(username) => format!("{} ({username})", item.name),
            None => item.name.clone(),
        })
    }

    /// What an item is called, if the vault is unlocked. Nobody is asked.
    pub async fn find_name(&self, id: &str) -> Option<String> {
        if let Some(name) = self.name_of(id) {
            return Some(name);
        }
        if !self.is_unlocked() {
            return None;
        }
        let in_use = self.keep_open();
        let items = self.manager.items().await;
        drop(in_use);
        let items = Arc::new(items.ok()?);
        if !self.is_unlocked() {
            return None;
        }
        *self.items.lock() = Some((self.system.now_ms(), items));
        self.name_of(id)
    }

    pub async fn item(&self, requester: &Requester, id: &str) -> Result<Item> {
        self.with_vault(requester, |manager| async move { manager.item(id).await })
            .await
    }

    /// The current one-time code of an item, and how many seconds are left.
    pub async fn totp(&self, requester: &Requester, id: &str) -> Result<(SecretField, u64)> {
        let item = self.item(requester, id).await?;
        let seed = item.totp.as_ref().ok_or_else(|| {
            Error::NotFound(format!("\"{}\" has no one-time codes", item.summary.name))
        })?;
        let code = crate::totp::code(seed, self.system.now_ms() / 1000)?;
        Ok((code.code, code.valid_for))
    }

    /// Add an item, and give its id.
    pub async fn create(
        &self,
        requester: &Requester,
        kind: ItemKind,
        draft: &Draft,
    ) -> Result<String> {
        let created = self
            .with_vault(requester, |manager| async move {
                manager.create(kind, draft).await
            })
            .await;
        *self.items.lock() = None;
        created
    }

    /// Change what the draft has about an item.
    pub async fn update(&self, requester: &Requester, id: &str, draft: &Draft) -> Result<()> {
        let updated = self
            .with_vault(requester, |manager| async move {
                manager.update(id, draft).await
            })
            .await;
        *self.items.lock() = None;
        updated
    }

    pub async fn delete(&self, requester: &Requester, id: &str) -> Result<()> {
        let deleted = self
            .with_vault(requester, |manager| async move { manager.delete(id).await })
            .await;
        *self.items.lock() = None;
        deleted
    }

    /// How long a person may take to answer.
    pub const ASK_FOR: Duration = Duration::from_secs(120);

    /// How long they may take for one step of unlocking, such as a code or an
    /// email that has to arrive first.
    pub const ANSWER_FOR: Duration = Duration::from_secs(600);
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
