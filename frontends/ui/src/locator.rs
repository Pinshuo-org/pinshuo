//! On Wayland, find the caret: get the position of the system candidate window (the popup the input method framework shows) through a KWin script; cards are placed there.
//!
//! Why: on Wayland the input method framework gives the frontend a caret rectangle relative to the app window, which cannot be converted to a global position; but the compositor (KWin) itself
//! places the input method's popup beside the caret and moves it with the caret. `kwin/pinshuo-caret.js` watches that window and reports its geometry over D-Bus
//! to this process (service `org.pinshuo.Ui`, path `/caret`, method `Locate`). This process returns true to mean "the card is already drawn there",
//! and only then does the script make the system candidate window transparent (see the safety rules in the script).
//!
//! This file has two layers: `State` is pure logic that does not depend on D-Bus or Qt (the latest position, whether a card is waiting, timeout when it does not arrive),
//! `start` is the D-Bus side (claims the service name, exports the method, loads the script into KWin). Contract: `locates_system_popup` in `protocol/ui/ui.proto`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;

/// Script source, shipped with the binary; written to the runtime directory at startup and then handed to KWin to load.
const SCRIPT: &str = include_str!("../kwin/pinshuo-caret.js");
const BUS_NAME: &str = "org.pinshuo.Ui";
const SCRIPT_NAME: &str = "pinshuo-caret";
/// One-shot script: reports the mouse position at this moment (used by the tray panel, see `State::cursor`).
const CURSOR_SCRIPT: &str = include_str!("../kwin/pinshuo-cursor.js");
const CURSOR_SCRIPT_NAME: &str = "pinshuo-cursor";

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Output {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Geometry of the system candidate window (global logical coordinates) and the screen it is on.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Located {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default)]
    pub out: Option<Output>,
}

impl Located {
    /// Parses the JSON the script reports. Missing numbers, non-finite numbers, or non-positive width or height are all treated as no report.
    pub fn parse(json: &str) -> Option<Located> {
        let l: Located = serde_json::from_str(json).ok()?;
        let finite = [l.x, l.y, l.w, l.h].iter().all(|v| v.is_finite());
        (finite && l.w > 0.0 && l.h > 0.0).then_some(l)
    }
}

/// Global logical coordinates of the mouse pointer.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CursorAt {
    pub x: f64,
    pub y: f64,
}

impl CursorAt {
    /// Parses the JSON reported by `pinshuo-cursor.js`. Non-finite numbers are all treated as no report.
    pub fn parse(json: &str) -> Option<CursorAt> {
        let c: CursorAt = serde_json::from_str(json).ok()?;
        (c.x.is_finite() && c.y.is_finite()).then_some(c)
    }
}

type Waiter = Box<dyn FnOnce(Option<Located>) + Send>;
type Listener = Box<dyn Fn(Located) + Send + Sync>;
type Rescan = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    last: Option<Located>,
    /// A card is currently shown at this position: Locate returns true (so the script hides the system candidate window).
    wanted: bool,
    waiting: Option<(u64, Waiter)>,
    ticket: u64,
}

/// Shared state of the position. Both the D-Bus thread (reports) and the service thread of the interface protocol (asks for the position) use it.
#[derive(Default)]
pub struct State {
    inner: Mutex<Inner>,
    listener: OnceLock<Listener>,
    rescan: OnceLock<Rescan>,
    /// Callback that makes KWin run the mouse-position script once; set only once.
    cursor_probe: OnceLock<Rescan>,
    /// Someone is currently waiting for the mouse position: the script's report is delivered to them.
    cursor_wait: Mutex<Option<std::sync::mpsc::Sender<CursorAt>>>,
}

impl State {
    pub fn new() -> Arc<State> {
        Arc::new(State::default())
    }

    /// Callback for when the position changes (the window moved); set only once.
    pub fn on_moved(&self, f: impl Fn(Located) + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(f));
    }

    /// Callback that makes the script report all candidate windows again; set only once. The script reports only when the window geometry changes; when a card is shown at a known position right away,
    /// the candidate window may already have reported (when no card existed it answered false), and its geometry does not change afterwards, so it stays visible. Then the script must be asked to report again.
    pub fn on_rescan(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.rescan.set(Box::new(f));
    }

    /// Sets the callback that makes KWin report the mouse position once; set only once.
    pub fn on_cursor_probe(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.cursor_probe.set(Box::new(f));
    }

    /// Asks KWin for the current mouse position, waiting at most `timeout`. Blocks the calling thread, so call it only where you are not on the D-Bus thread (before the tray panel shows, on the Qt main thread).
    /// Returns `None` if there is no KWin script capability or on timeout.
    pub fn cursor(&self, timeout: Duration) -> Option<CursorAt> {
        let probe = self.cursor_probe.get()?;
        let (tx, rx) = std::sync::mpsc::channel();
        *self.cursor_wait.lock().unwrap() = Some(tx);
        probe();
        let got = rx.recv_timeout(timeout).ok();
        *self.cursor_wait.lock().unwrap() = None;
        got
    }

    /// The script reported the mouse position. If nobody is waiting (it arrived after the timeout), drop it.
    pub fn report_cursor(&self, cursor: CursorAt) -> bool {
        match self.cursor_wait.lock().unwrap().take() {
            Some(tx) => tx.send(cursor).is_ok(),
            None => false,
        }
    }

    /// Whether a card is currently shown at the system candidate window's position.
    pub fn set_wanted(&self, wanted: bool) {
        self.inner.lock().unwrap().wanted = wanted;
    }

    #[cfg(test)]
    pub fn wanted(&self) -> bool {
        self.inner.lock().unwrap().wanted
    }

    /// Asks for a position. If one is already known, calls `f(Some(..))` immediately; otherwise waits for the script's report, and if none arrives (`timeout`) calls `f(None)`.
    /// A new request replaces an older one still waiting (the old one ends with `None`: its Scene has expired).
    pub fn locate(self: &Arc<Self>, runtime: &tokio::runtime::Handle, timeout: Duration, f: impl FnOnce(Option<Located>) + Send + 'static) {
        let (superseded, ticket) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(l) = inner.last.clone() {
                // The card was never shown at this position (wanted is false): the script's last answer was false and the candidate window is still visible. After showing the card, ask the script to report again.
                let needs_rescan = !inner.wanted;
                drop(inner);
                f(Some(l));
                if needs_rescan {
                    if let Some(rescan) = self.rescan.get() {
                        rescan();
                    }
                }
                return;
            }
            inner.ticket += 1;
            let ticket = inner.ticket;
            let old = inner.waiting.replace((ticket, Box::new(f) as Waiter));
            (old.map(|(_, w)| w), ticket)
        };
        if let Some(old) = superseded {
            old(None);
        }
        let me = self.clone();
        runtime.spawn(async move {
            tokio::time::sleep(timeout).await;
            let expired = {
                let mut inner = me.inner.lock().unwrap();
                match inner.waiting.take() {
                    Some((t, w)) if t == ticket => Some(w),
                    other => {
                        inner.waiting = other; // already replaced by a newer request; leave it alone
                        None
                    }
                }
            };
            if let Some(w) = expired {
                w(None);
            }
        });
    }

    /// The script reported the system candidate window's position. Returns true to mean "the card is already shown at this position", so the script may hide the system candidate window.
    pub fn report(&self, located: Located) -> bool {
        let (waiter, wanted) = {
            let mut inner = self.inner.lock().unwrap();
            inner.last = Some(located.clone());
            (inner.waiting.take().map(|(_, w)| w), inner.wanted)
        };
        if let Some(w) = waiter {
            // The Scene waiting for this position is shown along with it; the candidate window should be hidden only after it shows, so this time it returns true.
            w(Some(located.clone()));
            self.inner.lock().unwrap().wanted = true;
            return true;
        }
        if wanted {
            if let Some(l) = self.listener.get() {
                l(located);
            }
        }
        wanted
    }
}

struct Endpoint {
    state: Arc<State>,
}

#[zbus::interface(name = "org.pinshuo.Ui")]
impl Endpoint {
    /// The KWin script reports the system candidate window's position (a JSON string).
    async fn locate(&self, json: String) -> bool {
        match Located::parse(&json) {
            Some(l) => self.state.report(l),
            None => false,
        }
    }

    /// The script reported the mouse position (a JSON string). Returns whether someone is waiting.
    async fn cursor(&self, json: String) -> bool {
        CursorAt::parse(&json).is_some_and(|c| self.state.report_cursor(c))
    }
}

/// Claims the service name on the session bus, exports `Locate`, and has KWin load the script. On success returns the connection (dropping it disconnects); on failure returns the reason
/// (not KDE, no KWin, no session bus, etc.), and the caller then does not declare `locates_system_popup`.
pub async fn start(state: Arc<State>) -> Result<zbus::Connection, String> {
    let script = write_script("pinshuo-ui-caret.js", SCRIPT)?;
    let cursor_script = write_script("pinshuo-ui-cursor.js", CURSOR_SCRIPT)?;
    let conn = zbus::connection::Builder::session()
        .map_err(|e| format!("no session bus: {e}"))?
        .name(BUS_NAME)
        .map_err(|e| format!("cannot claim {BUS_NAME}: {e}"))?
        .serve_at("/caret", Endpoint { state: state.clone() })
        .map_err(|e| format!("cannot export /caret: {e}"))?
        .build()
        .await
        .map_err(|e| format!("cannot connect to the session bus or claim {BUS_NAME}: {e}"))?;
    let kwin = zbus::Proxy::new(&conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")
        .await
        .map_err(|e| format!("no KWin: {e}"))?;
    // A previous process that did not exit cleanly may have left a script of the same name.
    let _: Result<bool, _> = kwin.call("unloadScript", &(SCRIPT_NAME,)).await;
    let id: i32 = kwin
        .call("loadScript", &(script.to_string_lossy().as_ref(), SCRIPT_NAME))
        .await
        .map_err(|e| format!("KWin refused to load the script: {e}"))?;
    if id < 0 {
        return Err("failed to load the KWin script".into());
    }
    kwin.call_noreply("start", &()).await.map_err(|e| format!("KWin cannot run the script: {e}"))?;
    install_rescan(&state, &conn, script);
    install_cursor_probe(&state, &conn, cursor_script);
    let _ = GLOBAL.set(state);
    Ok(conn)
}

/// This process's position state; the tray panel (on the Qt main thread) uses it to ask for the mouse position. Only present when the KWin script loaded successfully.
static GLOBAL: OnceLock<Arc<State>> = OnceLock::new();

/// Asks KWin for the current mouse position (when the tray icon is clicked, the pointer is on the icon). Returns `None` with no KWin script or on timeout. Blocks; do not call it on the D-Bus thread.
pub fn cursor_now(timeout: Duration) -> Option<CursorAt> {
    GLOBAL.get()?.cursor(timeout)
}

/// Reloads the one-shot script each time a mouse position is needed (it reports once on startup). Only loaded once at a time.
fn install_cursor_probe(state: &Arc<State>, conn: &zbus::Connection, script: std::path::PathBuf) {
    let busy = Arc::new(AtomicBool::new(false));
    let conn = conn.clone();
    let runtime = tokio::runtime::Handle::current();
    state.on_cursor_probe(move || {
        if busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (conn, busy, script) = (conn.clone(), busy.clone(), script.clone());
        runtime.spawn(async move {
            let _ = reload(&conn, &script, CURSOR_SCRIPT_NAME).await;
            busy.store(false, Ordering::SeqCst);
        });
    });
}

/// Reloads the script: on startup it reports once for every existing window; `wanted` is already true now, so the candidate window is hidden right away.
/// Only reloaded once at a time (requests arriving during a reload are merged in).
fn install_rescan(state: &Arc<State>, conn: &zbus::Connection, script: std::path::PathBuf) {
    let busy = Arc::new(AtomicBool::new(false));
    let conn = conn.clone();
    let runtime = tokio::runtime::Handle::current();
    state.on_rescan(move || {
        if busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (conn, busy, script) = (conn.clone(), busy.clone(), script.clone());
        runtime.spawn(async move {
            let _ = reload(&conn, &script, SCRIPT_NAME).await;
            busy.store(false, Ordering::SeqCst);
        });
    });
}

async fn reload(conn: &zbus::Connection, script: &std::path::Path, name: &str) -> Result<(), zbus::Error> {
    let kwin = zbus::Proxy::new(conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await?;
    let _: bool = kwin.call("unloadScript", &(name,)).await.unwrap_or(false);
    let id: i32 = kwin.call("loadScript", &(script.to_string_lossy().as_ref(), name)).await?;
    if id >= 0 {
        kwin.call_noreply("start", &()).await?;
    }
    Ok(())
}

/// Before exiting, have KWin unload the script (afterwards new system candidate windows are no longer hidden).
pub async fn stop(conn: &zbus::Connection) {
    if let Ok(kwin) = zbus::Proxy::new(conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await {
        let _: Result<bool, _> = kwin.call("unloadScript", &(SCRIPT_NAME,)).await;
        let _: Result<bool, _> = kwin.call("unloadScript", &(CURSOR_SCRIPT_NAME,)).await;
    }
}

fn write_script(file: &str, source: &str) -> Result<std::path::PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?;
    let path = std::path::PathBuf::from(dir).join(file);
    std::fs::write(&path, source).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn located(x: f64) -> Located {
        Located { x, y: 100.0, w: 200.0, h: 150.0, out: None }
    }

    #[test]
    fn parse_accepts_the_script_report() {
        let l = Located::parse(r#"{"x":10,"y":20.5,"w":300,"h":120,"out":{"name":"DP-1","x":0,"y":0,"w":1920,"h":1080}}"#).unwrap();
        assert_eq!((l.x, l.y, l.w, l.h), (10.0, 20.5, 300.0, 120.0));
        assert_eq!(l.out.unwrap().name, "DP-1");
        assert!(Located::parse(r#"{"x":1,"y":2,"w":3,"h":4,"out":null}"#).is_some());
    }

    #[test]
    fn parse_rejects_bad_reports() {
        for bad in ["", "not json", "{}", r#"{"x":1,"y":2,"w":0,"h":4}"#, r#"{"x":1,"y":2,"w":3,"h":-1}"#, r#"{"x":"a","y":2,"w":3,"h":4}"#] {
            assert!(Located::parse(bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn locate_waits_for_the_first_report_and_hides_the_popup_after_it() {
        let state = State::new();
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), move |l| *g.lock().unwrap() = Some(l));
        assert!(got.lock().unwrap().is_none(), "no report yet, must not show first");
        assert!(state.report(located(1.0)), "a Scene is waiting: show it, so the script can hide the system candidate window");
        assert_eq!(got.lock().unwrap().clone().unwrap().unwrap().x, 1.0);
        assert!(state.wanted());
    }

    #[tokio::test]
    async fn locate_answers_at_once_when_a_position_is_known() {
        let state = State::new();
        state.report(located(7.0)); // no card is waiting: do not hide
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), move |l| *g.lock().unwrap() = Some(l));
        assert_eq!(got.lock().unwrap().clone().unwrap().unwrap().x, 7.0);
    }

    #[tokio::test]
    async fn report_without_a_card_never_hides_the_popup() {
        let state = State::new();
        assert!(!state.report(located(1.0)));
        state.set_wanted(true);
        assert!(state.report(located(2.0)));
        state.set_wanted(false);
        assert!(!state.report(located(3.0)), "after the card collapses, the script must restore the system candidate window");
    }

    #[tokio::test]
    async fn moves_are_forwarded_only_while_a_card_is_wanted() {
        let state = State::new();
        let moved = Arc::new(AtomicUsize::new(0));
        let m = moved.clone();
        state.on_moved(move |_| {
            m.fetch_add(1, Ordering::SeqCst);
        });
        state.report(located(1.0));
        assert_eq!(moved.load(Ordering::SeqCst), 0);
        state.set_wanted(true);
        state.report(located(2.0));
        assert_eq!(moved.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn locate_gives_up_when_no_report_comes() {
        let state = State::new();
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *g.lock().unwrap() = Some(l));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(got.lock().unwrap().clone(), Some(None), "after timeout, end with None; the Scene becomes FAILED");
        // A late report does not trigger an already finished request.
        assert!(!state.report(located(1.0)));
    }

    #[tokio::test]
    async fn a_card_shown_from_a_known_position_asks_the_script_to_report_again() {
        let state = State::new();
        let rescans = Arc::new(AtomicUsize::new(0));
        let r = rescans.clone();
        state.on_rescan(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        state.report(located(7.0)); // the candidate window reported a position, but no card existed then: the script's answer was false
        let rt = tokio::runtime::Handle::current();
        let wanted = state.clone();
        state.locate(&rt, Duration::from_secs(5), move |l| {
            assert!(l.is_some());
            wanted.set_wanted(true);
        });
        assert_eq!(rescans.load(Ordering::SeqCst), 1, "the position is cached; the script will not report on its own, so it must be asked to report");
        state.locate(&rt, Duration::from_secs(5), |_| {});
        assert_eq!(rescans.load(Ordering::SeqCst), 1, "a card is already shown at this position: each script report returns true, no need to ask again");
    }

    #[tokio::test]
    async fn a_card_that_waited_for_the_report_needs_no_rescan() {
        let state = State::new();
        let rescans = Arc::new(AtomicUsize::new(0));
        let r = rescans.clone();
        state.on_rescan(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), |_| {});
        assert!(state.report(located(1.0)), "this report itself returns true");
        assert_eq!(rescans.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_request_supersedes_the_waiting_one() {
        let state = State::new();
        let first = Arc::new(Mutex::new(None));
        let second = Arc::new(Mutex::new(None));
        let (f, s) = (first.clone(), second.clone());
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *f.lock().unwrap() = Some(l));
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *s.lock().unwrap() = Some(l));
        assert_eq!(first.lock().unwrap().clone(), Some(None), "old request replaced");
        state.report(located(4.0));
        assert_eq!(second.lock().unwrap().clone().unwrap().unwrap().x, 4.0);
        // When the first request's timer fires, it must not touch the second request (it has already finished).
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    #[test]
    fn cursor_parse_accepts_a_position_and_rejects_junk() {
        assert_eq!(CursorAt::parse(r#"{"x":1920.5,"y":1060}"#), Some(CursorAt { x: 1920.5, y: 1060.0 }));
        for bad in ["", "not json", "{}", r#"{"x":"a","y":2}"#, r#"{"x":1}"#] {
            assert!(CursorAt::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cursor_is_unavailable_without_a_script_probe() {
        let state = State::new();
        assert_eq!(state.cursor(Duration::from_millis(20)), None);
        assert!(!state.report_cursor(CursorAt { x: 1.0, y: 2.0 }), "nobody is waiting");
    }

    #[test]
    fn cursor_returns_what_the_script_reports() {
        let state = State::new();
        let reporter = state.clone();
        // Acts as the KWin script: when called, reports the position from another thread.
        state.on_cursor_probe(move || {
            let reporter = reporter.clone();
            std::thread::spawn(move || {
                assert!(reporter.report_cursor(CursorAt { x: 1900.0, y: 1050.0 }));
            });
        });
        assert_eq!(state.cursor(Duration::from_secs(2)), Some(CursorAt { x: 1900.0, y: 1050.0 }));
    }

    #[test]
    fn cursor_gives_up_when_the_script_never_reports_and_ignores_a_late_report() {
        let state = State::new();
        state.on_cursor_probe(|| {});
        assert_eq!(state.cursor(Duration::from_millis(30)), None);
        assert!(!state.report_cursor(CursorAt { x: 1.0, y: 2.0 }), "a report arriving after the timeout is dropped");
    }
}
