//! Presses Ctrl+V for the person through the xdg-desktop-portal RemoteDesktop interface (ADR 0067 item 5.2 (a)). Linux only.
//!
//! Measured on KDE Plasma 6.8 Wayland (ADR 0067, "What was measured"): with a keyboard grant, `NotifyKeyboardKeycode` for Ctrl (29) and V (47) pasted a picture into Qt, Chrome
//! (Wayland and X11 modes) and Firefox. A grant needs a person to answer a dialog, and without a grant nothing can be pressed, so every outcome other than "pressed" falls back to
//! the notice of [`crate::image_paste`].
//!
//! How it behaves:
//! - the portal session lives in one worker thread that owns a D-Bus connection; the session lasts as long as that connection (`persist_mode` 0), so the dialog comes up once per
//!   process, not once per picture;
//! - the grant is asked to persist (`persist_mode` 2) and the restore token the portal returns is kept in `$XDG_STATE_HOME/pinshuo/portal-restore-token` (mode 0600, replaced
//!   after every `Start` because a token is single-use), so a later process can be granted without a dialog. A missing, stale or refused token is not an error: the portal then
//!   simply asks again. The token is never logged;
//! - the first call to [`press_paste`] only starts the worker and returns `false`: the dialog is the person's to answer, and the first picture goes by the notice;
//! - a refused dialog, no portal, no keyboard device or a dialog left unanswered for [`CONSENT_TIMEOUT`] ends in [`State::Unavailable`] for the rest of the process: the person is not
//!   asked again and again;
//! - a failure while pressing (the session was closed from the desktop's settings, the portal restarted) puts the state back to [`State::Idle`], so the next picture asks anew;
//! - the key handler is never blocked: this runs in the background thread of the offer, and waits at most [`PRESS_TIMEOUT`];
//! - nothing about the picture, and nothing from the clipboard, is known here, so nothing of it can be logged.
//!
//! The trigger key is still held when the picture is offered (Ctrl+Alt+I). A key sent through the portal cannot cancel a modifier that is physically held (measured: a synthetic
//! Alt release was ignored and Chrome and Firefox saw Ctrl+Alt+V, which does not paste), so [`press_paste`] first waits until the key handler has seen every modifier released,
//! for at most [`MODIFIER_TIMEOUT`]; if the person is still holding them it returns `false` and the notice is shown.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

/// How long the person has to answer the permission dialog.
pub const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
/// How long [`press_paste`] waits for the person to let go of the modifiers of the trigger.
pub const MODIFIER_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long [`press_paste`] waits for a saved restore token to reconnect without a dialog (measured ~0.1 s on KDE).
pub const RESTORE_CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long [`press_paste`] waits for the worker to press the keys.
pub const PRESS_TIMEOUT: Duration = Duration::from_secs(2);

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const DEVICE_KEYBOARD: u32 = 1;
/// `persist_mode` 2: the grant stays until the person revokes it in the desktop's settings.
const PERSIST_UNTIL_REVOKED: u32 = 2;

/// Linux evdev key codes (what `NotifyKeyboardKeycode` takes).
const KEY_LEFTCTRL: i32 = 29;
const KEY_V: i32 = 47;

/// Where the process is with the portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing started, or the last session was lost: the next call starts the dialog.
    Idle,
    /// The worker is connecting or the dialog is open.
    Connecting,
    /// A keyboard grant is held.
    Ready,
    /// No portal, no keyboard, refused or unanswered: the notice is the only way, and the person is not asked again.
    Unavailable,
}

const IDLE: u8 = 0;
const CONNECTING: u8 = 1;
const READY: u8 = 2;
const UNAVAILABLE: u8 = 3;

fn state_of(value: u8) -> State {
    match value {
        CONNECTING => State::Connecting,
        READY => State::Ready,
        UNAVAILABLE => State::Unavailable,
        _ => State::Idle,
    }
}

/// The keys of one paste as `(evdev code, state)`, state 1 = pressed and 0 = released: Ctrl down, V down, V up, Ctrl up. Everything pressed is released again.
pub fn paste_sequence() -> [(i32, u32); 4] {
    [
        (KEY_LEFTCTRL, 1),
        (KEY_V, 1),
        (KEY_V, 0),
        (KEY_LEFTCTRL, 0),
    ]
}

type Reply = Sender<bool>;

struct Handle {
    state: Arc<AtomicU8>,
    /// The worker's inbox, present while a worker runs.
    inbox: Mutex<Option<UnboundedSender<Reply>>>,
}

fn handle() -> &'static Handle {
    static HANDLE: std::sync::OnceLock<Handle> = std::sync::OnceLock::new();
    HANDLE.get_or_init(|| Handle { state: Arc::new(AtomicU8::new(IDLE)), inbox: Mutex::new(None) })
}

/// The environment variable that turns the portal off (value `0`): the notice is then the only way. The test harness sets it so a test run never opens a permission dialog on the
/// developer's desktop.
pub const ENV_PORTAL: &str = "PINSHUO_IMAGE_PORTAL";

fn disabled_by_env() -> bool {
    std::env::var(ENV_PORTAL).is_ok_and(|v| v == "0")
}

/// The current state.
pub fn state() -> State {
    state_of(handle().state.load(Ordering::SeqCst))
}

/// Presses Ctrl+V if a keyboard grant is held. Returns whether the keys were pressed.
///
/// With no grant yet this starts the worker. When a saved restore token exists, waits up to [`RESTORE_CONNECT_TIMEOUT`] for a silent reconnect and presses Ctrl+V on the first call too;
/// otherwise (or if the reconnect times out because a dialog opened) returns `false` so the caller shows the notice. Blocks at most [`RESTORE_CONNECT_TIMEOUT`] + [`MODIFIER_TIMEOUT`] + [`PRESS_TIMEOUT`].
pub fn press_paste() -> bool {
    if disabled_by_env() {
        return false;
    }
    let h = handle();
    match state_of(h.state.load(Ordering::SeqCst)) {
        State::Unavailable => false,
        State::Idle => {
            start_worker(h);
            if has_restore_token() && wait_ready(&h.state, RESTORE_CONNECT_TIMEOUT) {
                send_press(h)
            } else {
                false
            }
        }
        State::Connecting => {
            if has_restore_token() && wait_ready(&h.state, RESTORE_CONNECT_TIMEOUT) {
                send_press(h)
            } else {
                false
            }
        }
        State::Ready => send_press(h),
    }
}

fn has_restore_token() -> bool {
    token_path().and_then(|path| read_token(&path)).is_some()
}

fn wait_ready(state: &AtomicU8, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        match state_of(state.load(Ordering::SeqCst)) {
            State::Ready => return true,
            State::Connecting if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(15)),
            _ => return false,
        }
    }
}

fn send_press(h: &'static Handle) -> bool {
    if !crate::image_paste::modifiers().wait_released(MODIFIER_TIMEOUT) {
        return false;
    }
    let (reply, answer) = channel();
    let sent = h.inbox.lock().ok().and_then(|inbox| inbox.as_ref().map(|tx| tx.send(reply).is_ok())).unwrap_or(false);
    sent && answer.recv_timeout(PRESS_TIMEOUT).unwrap_or(false)
}

fn start_worker(h: &'static Handle) {
    let Ok(mut inbox) = h.inbox.lock() else { return };
    // Only one worker: Idle -> Connecting is decided under the lock.
    if h.state.compare_exchange(IDLE, CONNECTING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    let (tx, rx) = unbounded_channel::<Reply>();
    *inbox = Some(tx);
    let state = h.state.clone();
    let spawned = std::thread::Builder::new().name("pinshuo-portal".into()).spawn(move || {
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map(|rt| rt.block_on(run_worker(state.clone(), rx)));
        // A worker that ends for any reason leaves no stale inbox and no stale `Ready`.
        if let Ok(mut inbox) = handle().inbox.lock() {
            *inbox = None;
        }
        let end = match outcome {
            Ok(End::Lost) => IDLE,
            _ => UNAVAILABLE,
        };
        state.store(end, Ordering::SeqCst);
    });
    if spawned.is_err() {
        *inbox = None;
        h.state.store(UNAVAILABLE, Ordering::SeqCst);
    }
}

enum End {
    /// A working session was lost: ask again next time.
    Lost,
    /// Never got a grant.
    Refused,
}

async fn run_worker(state: Arc<AtomicU8>, mut inbox: tokio::sync::mpsc::UnboundedReceiver<Reply>) -> End {
    let Ok(session) = establish().await else { return End::Refused };
    state.store(READY, Ordering::SeqCst);
    while let Some(reply) = inbox.recv().await {
        let pressed = session.press().await.is_ok();
        let _ = reply.send(pressed);
        if !pressed {
            session.close().await;
            return End::Lost;
        }
    }
    session.close().await;
    End::Lost
}

struct Session {
    connection: zbus::Connection,
    proxy: zbus::Proxy<'static>,
    handle: zbus::zvariant::OwnedObjectPath,
}

type Results = HashMap<String, OwnedValue>;

async fn proxy_for(connection: &zbus::Connection, path: &str, interface: &str) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::proxy::Builder::new(connection)
        .destination(DESTINATION)?
        .path(path.to_owned())?
        .interface(interface.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

/// Calls a portal method that answers through a `Response` signal and waits for that signal (at most `wait`). The signal is subscribed before the call, as the portal requires.
async fn request<F, Fut>(connection: &zbus::Connection, wait: Duration, call: F) -> Result<(u32, Results), ()>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = zbus::Result<()>>,
{
    use tokio_stream::StreamExt;
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let token = format!("pinshuo{}_{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    let sender = connection.unique_name().ok_or(())?.as_str().trim_start_matches(':').replace('.', "_");
    let path = format!("{PORTAL_PATH}/request/{sender}/{token}");
    let request = proxy_for(connection, &path, "org.freedesktop.portal.Request").await.map_err(|_| ())?;
    let mut responses = request.receive_signal("Response").await.map_err(|_| ())?;
    call(token).await.map_err(|_| ())?;
    let message = tokio::time::timeout(wait, responses.next()).await.map_err(|_| ())?.ok_or(())?;
    message.body().deserialize::<(u32, Results)>().map_err(|_| ())
}

async fn establish() -> Result<Session, ()> {
    let connection = zbus::Connection::session().await.map_err(|_| ())?;
    let proxy = proxy_for(&connection, PORTAL_PATH, REMOTE_DESKTOP).await.map_err(|_| ())?;

    let (code, results) = request(&connection, Duration::from_secs(10), |token| {
        let proxy = proxy.clone();
        async move {
            let mut options: HashMap<&str, Value<'_>> = HashMap::new();
            options.insert("handle_token", Value::from(token));
            options.insert("session_handle_token", Value::from("pinshuo_image".to_owned()));
            proxy.call_method("CreateSession", &(options,)).await.map(|_| ())
        }
    })
    .await?;
    if code != 0 {
        return Err(());
    }
    let session_path = results.get("session_handle").and_then(|v| match &**v {
        Value::Str(s) => Some(s.to_string()),
        Value::ObjectPath(p) => Some(p.to_string()),
        _ => None,
    });
    let handle = zbus::zvariant::OwnedObjectPath::try_from(session_path.ok_or(())?).map_err(|_| ())?;
    let session = Session { connection: connection.clone(), proxy: proxy.clone(), handle: handle.clone() };

    let restore = token_path().and_then(|path| read_token(&path));
    let selected = request(&connection, Duration::from_secs(10), |token| {
        let proxy = proxy.clone();
        let handle = handle.clone();
        let restore = restore.clone();
        async move {
            let mut options: HashMap<&str, Value<'_>> = HashMap::new();
            options.insert("handle_token", Value::from(token));
            options.insert("types", Value::from(DEVICE_KEYBOARD));
            options.insert("persist_mode", Value::from(PERSIST_UNTIL_REVOKED));
            if let Some(token) = &restore {
                options.insert("restore_token", Value::from(token.as_str()));
            }
            proxy.call_method("SelectDevices", &(&handle, options)).await.map(|_| ())
        }
    })
    .await;
    if !matches!(selected, Ok((0, _))) {
        session.close().await;
        return Err(());
    }

    let started = request(&connection, CONSENT_TIMEOUT, |token| {
        let proxy = proxy.clone();
        let handle = handle.clone();
        async move {
            let mut options: HashMap<&str, Value<'_>> = HashMap::new();
            options.insert("handle_token", Value::from(token));
            proxy.call_method("Start", &(&handle, "", options)).await.map(|_| ())
        }
    })
    .await;
    match started {
        Ok((0, results)) if granted_keyboard(&results) => {
            // Keep the new token (the old one is spent). Failing to store it only means the next process asks again.
            if let (Some(token), Some(path)) = (results.get("restore_token").and_then(|v| String::try_from(v.clone()).ok()), token_path()) {
                let _ = write_token(&path, &token);
            }
            Ok(session)
        }
        _ => {
            session.close().await;
            Err(())
        }
    }
}

/// Where the restore token is kept: `$XDG_STATE_HOME/pinshuo/portal-restore-token`, else `$HOME/.local/state/pinshuo/portal-restore-token`. Empty variables count as unset.
fn token_path() -> Option<std::path::PathBuf> {
    token_path_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

fn token_path_from(state_home: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    let non_empty = |v: Option<std::ffi::OsString>| v.filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let base = non_empty(state_home).filter(|p| p.is_absolute()).or_else(|| non_empty(home).map(|h| h.join(".local/state")))?;
    Some(base.join("pinshuo").join("portal-restore-token"))
}

/// The stored token, if there is a plausible one (one line, printable, short).
fn read_token(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let token = text.trim();
    (!token.is_empty() && token.len() <= 256 && token.chars().all(|c| c.is_ascii_graphic())).then(|| token.to_owned())
}

/// Replaces the token file (written beside it and renamed, mode 0600, directory 0700).
fn write_token(path: &std::path::Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = path.parent().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temp, path)
}

/// True when the `devices` bits of a `Start` response include the keyboard.
fn granted_keyboard(results: &Results) -> bool {
    results.get("devices").and_then(|v| u32::try_from(v).ok()).is_some_and(|bits| bits & DEVICE_KEYBOARD != 0)
}

impl Session {
    async fn press(&self) -> zbus::Result<()> {
        for (code, key_state) in paste_sequence() {
            let options: HashMap<&str, Value<'_>> = HashMap::new();
            let path: &ObjectPath<'_> = &self.handle;
            self.proxy.call_method("NotifyKeyboardKeycode", &(path, options, code, key_state)).await?;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    async fn close(&self) {
        if let Ok(session) = proxy_for_session(&self.connection, self.handle.as_str()).await {
            let _ = session.call_method("Close", &()).await;
        }
    }
}

async fn proxy_for_session(connection: &zbus::Connection, path: &str) -> zbus::Result<zbus::Proxy<'static>> {
    proxy_for(connection, path, "org.freedesktop.portal.Session").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_is_ctrl_v_and_everything_pressed_is_released() {
        let seq = paste_sequence();
        let pos = |code, st| seq.iter().position(|&e| e == (code, st));
        assert!(pos(KEY_LEFTCTRL, 1).unwrap() < pos(KEY_V, 1).unwrap());
        assert!(pos(KEY_V, 1).unwrap() < pos(KEY_V, 0).unwrap());
        assert!(pos(KEY_V, 0).unwrap() < pos(KEY_LEFTCTRL, 0).unwrap());
        assert!(seq.iter().all(|&(code, _)| code == KEY_LEFTCTRL || code == KEY_V), "no Alt, Shift or Super");
        for (code, _) in seq.iter().filter(|e| e.1 == 1) {
            assert_eq!(seq.iter().filter(|e| e.0 == *code && e.1 == 0).count(), 1);
        }
    }

    #[test]
    fn a_keyboard_grant_needs_the_keyboard_bit() {
        let mk = |bits: u32| -> Results { HashMap::from([("devices".to_owned(), OwnedValue::try_from(Value::from(bits)).unwrap())]) };
        assert!(granted_keyboard(&mk(1)));
        assert!(granted_keyboard(&mk(7)));
        assert!(!granted_keyboard(&mk(2)));
        assert!(!granted_keyboard(&mk(0)));
        assert!(!granted_keyboard(&HashMap::new()));
    }

    #[test]
    fn the_environment_can_turn_the_portal_off_without_starting_a_worker() {
        // Single test touching this variable; the other tests do not read it.
        std::env::set_var(ENV_PORTAL, "0");
        assert!(!press_paste());
        assert_eq!(state(), State::Idle, "no worker was started");
        std::env::remove_var(ENV_PORTAL);
    }

    #[test]
    fn the_token_lives_under_the_state_home_and_survives_a_round_trip_privately() {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;
        let os = |s: &str| Some(OsString::from(s));
        assert_eq!(token_path_from(os("/s"), os("/h")).unwrap(), std::path::Path::new("/s/pinshuo/portal-restore-token"));
        assert_eq!(token_path_from(None, os("/h")).unwrap(), std::path::Path::new("/h/.local/state/pinshuo/portal-restore-token"));
        assert_eq!(token_path_from(os(""), os("/h")).unwrap(), std::path::Path::new("/h/.local/state/pinshuo/portal-restore-token"));
        assert_eq!(token_path_from(os("relative"), os("/h")).unwrap(), std::path::Path::new("/h/.local/state/pinshuo/portal-restore-token"), "a relative state home is ignored");
        assert!(token_path_from(None, None).is_none());

        let dir = tempfile::tempdir().unwrap();
        let path = token_path_from(Some(dir.path().into()), None).unwrap();
        assert_eq!(read_token(&path), None, "no file");
        write_token(&path, "tok-1").unwrap();
        write_token(&path, "tok-2").unwrap();
        assert_eq!(read_token(&path).as_deref(), Some("tok-2"), "replaced, not appended");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn an_implausible_token_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t");
        for bad in ["", "   \n", "two words", "tab\there", &"x".repeat(300), "non-ascii-é"] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(read_token(&path), None, "{bad:?}");
        }
        std::fs::write(&path, "abc_123-XYZ\n").unwrap();
        assert_eq!(read_token(&path).as_deref(), Some("abc_123-XYZ"));
    }

    #[test]
    fn states_map_back_from_their_numbers() {
        assert_eq!(state_of(IDLE), State::Idle);
        assert_eq!(state_of(CONNECTING), State::Connecting);
        assert_eq!(state_of(READY), State::Ready);
        assert_eq!(state_of(UNAVAILABLE), State::Unavailable);
    }

    #[test]
    fn wait_ready_follows_connecting_to_ready_and_stops_on_timeout_or_failure() {
        let ready = AtomicU8::new(READY);
        assert!(wait_ready(&ready, Duration::from_millis(20)));
        assert!(!wait_ready(&AtomicU8::new(UNAVAILABLE), Duration::from_millis(20)));
        assert!(!wait_ready(&AtomicU8::new(IDLE), Duration::from_millis(20)));
        assert!(!wait_ready(&AtomicU8::new(CONNECTING), Duration::from_millis(40)));

        let state = Arc::new(AtomicU8::new(CONNECTING));
        let flip = state.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            flip.store(READY, Ordering::SeqCst);
        });
        assert!(wait_ready(&state, Duration::from_secs(2)));
        t.join().unwrap();
    }

    /// Live check against the real desktop, for a person to run: `cargo test -p pinshuo-frontend-core portal_paste::tests::live -- --ignored --nocapture`.
    /// It starts the worker (the dialog appears), waits until a grant is held, then for each line on stdin presses Ctrl+V and prints `RESULT true|false`; end of input quits.
    #[test]
    #[ignore = "needs a desktop with the RemoteDesktop portal and a person to answer its dialog"]
    fn live() {
        use std::io::BufRead;
        assert!(!press_paste(), "the first call only starts the worker");
        let start = std::time::Instant::now();
        while state() != State::Ready {
            assert!(state() != State::Unavailable, "no grant");
            assert!(start.elapsed() < CONSENT_TIMEOUT + Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("READY");
        for _line in std::io::stdin().lock().lines() {
            println!("RESULT {}", press_paste());
        }
    }
}
