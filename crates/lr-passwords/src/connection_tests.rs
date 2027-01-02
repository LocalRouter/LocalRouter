use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64};

use lr_config::PasswordLockConfig;

use super::*;
const PASSWORD: &str = "right";

/// A vault in memory.
#[derive(Default)]
struct Fake {
    session: Mutex<Option<Zeroizing<String>>>,
    signed_out: AtomicBool,
    /// The password is not enough.
    wants_code: AtomicBool,
    /// The app says yes.
    app: AtomicBool,
    app_asked: AtomicUsize,
    /// The session ends without us, once.
    ended: AtomicBool,
    reads: AtomicUsize,
    locks: AtomicUsize,
    /// How long reading takes.
    slow: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

impl Fake {
    fn open(&self) -> Result<()> {
        *self.session.lock() = Some(Zeroizing::new("session".into()));
        Ok(())
    }
}

fn summary(id: &str) -> ItemSummary {
    ItemSummary {
        id: id.into(),
        name: format!("Item {id}"),
        kind: ItemKind::Login,
        username: Some("me".into()),
        urls: vec![],
        folder: None,
    }
}

#[async_trait]
impl PasswordManager for Fake {
    async fn account(&self) -> Result<Account> {
        if self.signed_out.load(Ordering::SeqCst) {
            return Err(Error::SignedOut);
        }
        Ok(Account {
            name: Some("me@example.com".into()),
            server: None,
        })
    }
    fn unlocks_with_app(&self) -> bool {
        true
    }
    async fn unlock(&self, how: Unlock) -> Result<()> {
        match how {
            Unlock::App => {
                self.app_asked.fetch_add(1, Ordering::SeqCst);
                if !self.app.load(Ordering::SeqCst) {
                    return Err(Error::Failed("the app did not answer".into()));
                }
            }
            Unlock::Password(password) if password.as_str() != PASSWORD => {
                return Err(Error::WrongPassword)
            }
            Unlock::Password(_) => {}
        }
        self.open()
    }
    async fn lock(&self) -> Result<()> {
        self.locks.fetch_add(1, Ordering::SeqCst);
        *self.session.lock() = None;
        Ok(())
    }
    fn session(&self) -> Option<Zeroizing<String>> {
        self.session.lock().clone()
    }
    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        if session.as_str() != "session" {
            return Err(Error::Locked);
        }
        self.open()
    }
    async fn start_unlock(&self, how: Unlock) -> Result<SignInStep> {
        if self.wants_code.load(Ordering::SeqCst) {
            return Ok(SignInStep::Form(code_form()));
        }
        self.unlock(how).await.map(|()| SignInStep::Done)
    }
    async fn sign_in(&self, _: &str, _: FormValues) -> Result<SignInStep> {
        self.signed_out.store(false, Ordering::SeqCst);
        self.open()?;
        Ok(SignInStep::Done)
    }
    async fn sign_out(&self) -> Result<()> {
        self.signed_out.store(true, Ordering::SeqCst);
        *self.session.lock() = None;
        Ok(())
    }
    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let slow = self.slow.lock().clone();
        if let Some(slow) = slow {
            slow.notified().await;
        }
        if self.ended.swap(false, Ordering::SeqCst) || !self.is_unlocked() {
            *self.session.lock() = None;
            return Err(Error::Locked);
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![summary("1"), summary("2")])
    }
    async fn item(&self, id: &str) -> Result<Item> {
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        let mut item = Item::new(summary(id));
        item.secret("password", Some("hunter2hunter2"));
        if id == "1" {
            item.set_totp(Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"));
        }
        Ok(item)
    }
    async fn create(&self, _: ItemKind, _: &Draft) -> Result<String> {
        self.session.lock().as_ref().ok_or(Error::Locked)?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok("new".into())
    }
    async fn update(&self, _: &str, _: &Draft) -> Result<()> {
        self.session.lock().as_ref().ok_or(Error::Locked)?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn is_unlocked(&self) -> bool {
        self.session.lock().is_some()
    }
}

#[derive(Default)]
struct World {
    now: AtomicU64,
    screen_locked: AtomicBool,
    idle: AtomicU64,
    answers: Mutex<VecDeque<Answer>>,
    asked: Mutex<Vec<UnlockRequest>>,
    stored: Mutex<Option<String>>,
}

#[async_trait]
impl System for World {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
    async fn screen_locked(&self) -> Option<bool> {
        Some(self.screen_locked.load(Ordering::SeqCst))
    }
    async fn idle_ms(&self) -> Option<u64> {
        Some(self.idle.load(Ordering::SeqCst))
    }
}

#[async_trait]
impl Host for World {
    async fn ask_unlock(&self, request: UnlockRequest) -> Answer {
        self.asked.lock().push(request);
        let answer = self.answers.lock().pop_front();
        match answer {
            Some(answer) => answer,
            None => std::future::pending().await,
        }
    }
    fn load_session(&self, _: &str) -> std::result::Result<Option<Zeroizing<String>>, String> {
        Ok(self.stored.lock().clone().map(Zeroizing::new))
    }
    fn store_session(&self, _: &str, session: Option<&str>) -> std::result::Result<(), String> {
        *self.stored.lock() = session.map(Into::into);
        Ok(())
    }
    fn changed(&self, _: &str) {}
}

struct Setup {
    fake: Arc<Fake>,
    world: Arc<World>,
    connection: Arc<Connection>,
}

fn config(after: PasswordLockAfter) -> PasswordManagerConfig {
    PasswordManagerConfig {
        id: "a".into(),
        name: "Work".into(),
        enabled: true,
        kind: "fake".into(),
        options: Default::default(),
        lock: PasswordLockConfig {
            after,
            ..Default::default()
        },
    }
}

fn setup(after: PasswordLockAfter) -> Setup {
    let (fake, world) = (Arc::new(Fake::default()), Arc::new(World::default()));
    world.now.store(1_000_000, Ordering::SeqCst);
    let connection = Connection::new(config(after), fake.clone(), world.clone(), world.clone());
    Setup {
        fake,
        world,
        connection: Arc::new(connection),
    }
}

fn code_form() -> crate::Form {
    crate::Form {
        id: "code",
        title: "Code".into(),
        description: String::new(),
        fields: Vec::new(),
        url: None,
    }
}

fn me() -> Requester {
    Requester {
        client_id: "c".into(),
        client_name: "Client".into(),
        tool: "search".into(),
    }
}

impl Setup {
    async fn unlock(&self) {
        let password = Zeroizing::new(PASSWORD.to_string());
        self.connection
            .unlock(Unlock::Password(password))
            .await
            .unwrap();
    }
    /// Let time pass, second by second.
    async fn pass(&self, seconds: u64) {
        for _ in 0..seconds {
            self.world.now.fetch_add(1000, Ordering::SeqCst);
            self.connection.tick().await;
        }
    }
    async fn jump(&self, seconds: u64) {
        self.world.now.fetch_add(seconds * 1000, Ordering::SeqCst);
        self.connection.tick().await;
    }
    fn open(&self) -> bool {
        self.connection.is_unlocked()
    }
}

#[tokio::test]
async fn the_app_is_asked_first_and_then_the_user() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.fake.app.store(true, Ordering::SeqCst);
    let found = s.connection.search(&me(), "item", 1).await.unwrap();
    assert_eq!((found.items.len(), found.total), (1, 2));
    assert!(s.world.asked.lock().is_empty());

    s.connection.lock("test").await.unwrap();
    s.fake.app.store(false, Ordering::SeqCst);
    let waiting = {
        let connection = s.connection.clone();
        tokio::spawn(async move { connection.item(&me(), "1").await })
    };
    while s.world.asked.lock().is_empty() {
        tokio::task::yield_now().await;
    }
    {
        let asked = s.world.asked.lock();
        assert_eq!(asked[0].requester.client_name, "Client");
        assert_eq!(asked[0].account.name.as_deref(), Some("me@example.com"));
        assert_eq!(asked[0].note.as_deref(), Some("the app did not answer"));
        assert!(asked[0].app && asked[0].password.is_some());
    }
    let wrong = Unlock::Password(Zeroizing::new("wrong".into()));
    assert_eq!(s.connection.unlock(wrong).await, Err(Error::WrongPassword));
    assert!(!waiting.is_finished());
    s.unlock().await;
    assert!(waiting.await.unwrap().is_ok());
}

#[tokio::test]
async fn unlocking_takes_a_code() {
    let s = setup(PasswordLockAfter::Minutes(15));
    let mut config = s.connection.config();
    config.kind = "keeper".into();
    s.connection.set_config(config);
    s.fake.wants_code.store(true, Ordering::SeqCst);
    let connection = s.connection.clone();
    let waiting = tokio::spawn(async move { connection.item(&me(), "1").await });
    let password = || Unlock::Password(Zeroizing::new(PASSWORD.into()));
    let step = s.connection.start_unlock(password()).await.unwrap();
    assert_eq!(step, SignInStep::Form(code_form()));
    assert!(!s.open());
    // Who may unlock it may not sign in to another account.
    let other = s.connection.continue_unlock("password", FormValues::new());
    assert!(other.await.is_err() && !s.open());
    let step = s.connection.continue_unlock("code", FormValues::new());
    assert_eq!(step.await, Ok(SignInStep::Done));
    assert!(waiting.await.unwrap().is_ok());
    let step = s.connection.start_unlock(password()).await;
    assert_eq!(step, Ok(SignInStep::Done));
}

#[tokio::test(start_paused = true)]
async fn waits_longer_for_a_user_who_has_begun() {
    let s = setup(PasswordLockAfter::Minutes(15));
    let wait = || {
        let connection = s.connection.clone();
        tokio::spawn(async move { connection.item(&me(), "1").await })
    };
    let minutes = |minutes: u64| tokio::time::sleep(Duration::from_secs(minutes * 60));
    let password = || Unlock::Password(Zeroizing::new(PASSWORD.into()));
    let refused = |result: Result<Item>| matches!(result.err(), Some(Error::Refused(_)));

    // Nobody is there.
    let waiting = wait();
    minutes(1).await;
    assert!(!waiting.is_finished());
    minutes(2).await;
    assert!(refused(waiting.await.unwrap()));
    s.jump(61).await;

    // An email takes a while, and so does the next step.
    s.fake.wants_code.store(true, Ordering::SeqCst);
    let waiting = wait();
    minutes(1).await;
    s.connection.start_unlock(password()).await.unwrap();
    minutes(9).await;
    s.connection.start_unlock(password()).await.unwrap();
    minutes(9).await;
    assert!(!waiting.is_finished());
    let step = s.connection.continue_unlock("code", FormValues::new());
    assert_eq!(step.await, Ok(SignInStep::Done));
    assert!(waiting.await.unwrap().is_ok());

    // They stop in the middle of it.
    s.connection.lock("test").await.unwrap();
    let waiting = wait();
    minutes(1).await;
    s.connection.start_unlock(password()).await.unwrap();
    minutes(5).await;
    s.connection.cancel_sign_in().await;
    minutes(1).await;
    assert!(!waiting.is_finished());
    minutes(2).await;
    assert!(refused(waiting.await.unwrap()));
}

#[tokio::test]
async fn one_prompt_for_everyone_who_waits() {
    let s = setup(PasswordLockAfter::Minutes(15));
    let calls: Vec<_> = (0..5)
        .map(|_| {
            let connection = s.connection.clone();
            tokio::spawn(async move { connection.search(&me(), "", 10).await.map(|r| r.total) })
        })
        .collect();
    while s.world.asked.lock().is_empty() {
        tokio::task::yield_now().await;
    }
    s.unlock().await;
    for call in calls {
        assert_eq!(call.await.unwrap().unwrap(), 2);
    }
    assert_eq!(s.world.asked.lock().len(), 1);
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refusal_counts_for_a_while_but_not_for_the_user() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.world.answers.lock().push_back(Answer::Refused);
    let refused = |result: Result<SearchResult>| matches!(result.err(), Some(Error::Refused(_)));
    assert!(refused(s.connection.search(&me(), "", 10).await));
    assert!(refused(s.connection.search(&me(), "", 10).await));
    assert_eq!(s.world.asked.lock().len(), 1);

    s.jump(61).await;
    s.world.answers.lock().push_back(Answer::Refused);
    assert!(refused(s.connection.search(&me(), "", 10).await));
    assert_eq!(s.world.asked.lock().len(), 2);

    s.unlock().await;
    assert!(s.connection.search(&me(), "", 10).await.is_ok());
}

#[tokio::test]
async fn the_app_can_be_tried_again() {
    let s = setup(PasswordLockAfter::Minutes(15));
    let mut answers = VecDeque::from([Answer::UseApp, Answer::Refused]);
    std::mem::swap(&mut *s.world.answers.lock(), &mut answers);
    assert!(s.connection.search(&me(), "", 10).await.is_err());
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn nobody_is_asked_when_signed_out() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.fake.signed_out.store(true, Ordering::SeqCst);
    assert_eq!(
        s.connection.item(&me(), "1").await.err(),
        Some(Error::SignedOut)
    );
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 0);
    assert_eq!(s.connection.status().await.state, State::SignedOut);
}

#[tokio::test]
async fn locks_when_it_was_not_used() {
    let s = setup(PasswordLockAfter::Minutes(1));
    s.unlock().await;
    s.pass(50).await;
    assert_eq!(s.connection.status().await.locks_in, Some(10));
    s.connection.item(&me(), "1").await.unwrap();
    s.pass(59).await;
    assert!(s.open());
    s.pass(1).await;
    assert!(!s.open());
    assert_eq!(s.fake.locks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn does_not_lock_during_a_call() {
    let s = setup(PasswordLockAfter::Minutes(1));
    s.unlock().await;
    let go = Arc::new(tokio::sync::Notify::new());
    *s.fake.slow.lock() = Some(go.clone());
    let call = {
        let connection = s.connection.clone();
        tokio::spawn(async move { connection.search(&me(), "", 10).await.map(|r| r.total) })
    };
    while s.connection.running.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    s.pass(90).await;
    assert!(s.open());
    go.notify_one();
    assert_eq!(call.await.unwrap().unwrap(), 2);
    s.pass(60).await;
    assert!(!s.open());
}

#[tokio::test]
async fn locks_with_the_screen_sleep_and_idle_time() {
    let s = setup(PasswordLockAfter::Minutes(60));
    s.unlock().await;
    s.world.idle.store(IDLE_MS, Ordering::SeqCst);
    s.pass(6).await;
    assert!(s.open(), "off unless turned on");
    s.world.screen_locked.store(true, Ordering::SeqCst);
    s.pass(6).await;
    assert!(!s.open());

    s.world.screen_locked.store(false, Ordering::SeqCst);
    s.unlock().await;
    s.jump(SLEEP_GAP_MS / 1000 + 1).await;
    assert!(!s.open());

    let mut idle = config(PasswordLockAfter::Minutes(60));
    idle.lock.on_idle = true;
    s.connection.set_config(idle);
    s.unlock().await;
    s.pass(6).await;
    assert!(!s.open());

    let mut nothing = config(PasswordLockAfter::Minutes(60));
    nothing.lock.on_sleep = false;
    nothing.lock.on_screen_lock = false;
    s.connection.set_config(nothing);
    s.unlock().await;
    s.world.screen_locked.store(true, Ordering::SeqCst);
    s.jump(600).await;
    s.pass(10).await;
    assert!(s.open());
    // The time counts while the computer sleeps.
    s.jump(3600).await;
    assert!(!s.open());
}

#[tokio::test]
async fn locks_after_each_call() {
    let s = setup(PasswordLockAfter::Immediately);
    s.fake.app.store(true, Ordering::SeqCst);
    s.connection.item(&me(), "1").await.unwrap();
    assert!(!s.open());
    s.connection.search(&me(), "", 10).await.unwrap();
    assert!(!s.open());
    assert!(s.connection.name_of("1").is_none());
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 2);
    // Unlocked by hand, and then nobody came.
    s.unlock().await;
    s.pass(6).await;
    assert!(!s.open());
}

#[tokio::test]
async fn only_a_vault_that_never_locks_survives_a_restart() {
    for (after, survives) in [
        (PasswordLockAfter::Never, true),
        (PasswordLockAfter::Restart, false),
        (PasswordLockAfter::Minutes(15), false),
    ] {
        let s = setup(after);
        s.unlock().await;
        s.world.screen_locked.store(true, Ordering::SeqCst);
        if !matches!(after, PasswordLockAfter::Minutes(_)) {
            s.jump(100_000).await;
            s.pass(10).await;
            assert!(s.open(), "{after:?}");
        }
        assert_eq!(s.world.stored.lock().is_some(), survives, "{after:?}");

        let fake = Arc::new(Fake::default());
        let restarted = Connection::new(config(after), fake, s.world.clone(), s.world.clone());
        restarted.resume().await;
        assert_eq!(restarted.is_unlocked(), survives, "{after:?}");
    }
}

#[tokio::test]
async fn the_stored_session_goes_with_the_setting_and_the_lock() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.unlock().await;
    assert!(s.world.stored.lock().is_none());
    s.connection.set_config(config(PasswordLockAfter::Never));
    assert!(s.world.stored.lock().is_some());
    s.connection.set_config(config(PasswordLockAfter::Restart));
    assert!(s.world.stored.lock().is_none());

    s.connection.set_config(config(PasswordLockAfter::Never));
    s.connection.lock("test").await.unwrap();
    assert!(s.world.stored.lock().is_none());
    s.unlock().await;
    assert!(s.world.stored.lock().is_some());
    s.connection.sign_out().await.unwrap();
    assert!(s.world.stored.lock().is_none());
    assert!(!s.open());
    // Signing in unlocks it, too.
    s.connection.sign_in("x", FormValues::new()).await.unwrap();
    assert!(s.open() && s.world.stored.lock().is_some());

    *s.world.stored.lock() = Some("an old one".into());
    let fake = Arc::new(Fake::default());
    let config = config(PasswordLockAfter::Never);
    let restarted = Connection::new(config, fake, s.world.clone(), s.world.clone());
    restarted.resume().await;
    assert!(!restarted.is_unlocked());
}

#[tokio::test]
async fn a_session_ended_by_another_program_is_opened_again() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.unlock().await;
    s.fake.ended.store(true, Ordering::SeqCst);
    s.fake.app.store(true, Ordering::SeqCst);
    assert_eq!(s.connection.search(&me(), "", 10).await.unwrap().total, 2);
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 1);

    s.fake.signed_out.store(true, Ordering::SeqCst);
    assert_eq!(s.connection.status().await.state, State::SignedOut);
    assert!(!s.open());
}

#[tokio::test]
async fn what_was_read_is_kept_until_it_locks() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.unlock().await;
    for _ in 0..3 {
        s.connection.search(&me(), "item", 10).await.unwrap();
    }
    assert_eq!(s.fake.reads.load(Ordering::SeqCst), 1);
    assert_eq!(s.connection.name_of("2").as_deref(), Some("Item 2 (me)"));
    s.pass(61).await;
    s.connection.search(&me(), "item", 10).await.unwrap();
    assert_eq!(s.fake.reads.load(Ordering::SeqCst), 2);
    s.connection.lock("test").await.unwrap();
    assert!(s.connection.name_of("2").is_none());
}

#[tokio::test]
async fn one_time_codes() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.unlock().await;
    s.world.now.store(59_000, Ordering::SeqCst);
    let (code, valid_for) = s.connection.totp(&me(), "1").await.unwrap();
    assert_eq!((code.expose_to_redact(), valid_for), ("287082", 1));
    let none = s.connection.totp(&me(), "2").await;
    assert!(matches!(none, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn what_is_written_is_found_at_once() {
    let s = setup(PasswordLockAfter::Minutes(15));
    s.unlock().await;
    let (draft, reads) = (Draft::default(), || s.fake.reads.load(Ordering::SeqCst));
    s.connection.search(&me(), "", 10).await.unwrap();
    let id = s.connection.create(&me(), ItemKind::Note, &draft).await;
    assert_eq!(id.as_deref(), Ok("new"));
    let before = reads();
    s.connection.search(&me(), "", 10).await.unwrap();
    assert_eq!(reads(), before + 1);
    s.connection.update(&me(), "1", &draft).await.unwrap();
    assert!(s.connection.name_of("1").is_none());
}

#[tokio::test]
async fn stays_open_between_two_calls_of_one_task() {
    let s = setup(PasswordLockAfter::Immediately);
    s.fake.app.store(true, Ordering::SeqCst);
    let open = s.connection.keep_open();
    s.connection.item(&me(), "1").await.unwrap();
    s.pass(60).await;
    assert!(s.open());
    drop(open);
    let draft = Draft::default();
    s.connection.update(&me(), "1", &draft).await.unwrap();
    assert!(!s.open());
    assert_eq!(s.fake.app_asked.load(Ordering::SeqCst), 1);
}
