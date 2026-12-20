//! The Rust-side wrapper of the shell's callback table (`PinshuoHost`): `ShellHost` implements the `UiHost` and `PinyinHost` the core requires.
//!
//! Two lifetime rules (they keep plugin unload from crashing):
//! 1. The shell's function pointers live in the shell's .so, which fcitx5 may unload. So the core passes **every** call to the shell through [`Gate`] first:
//!    after `plugin_close` no more calls are made; calls already in progress (a `poster_post` on another thread) are waited for by `close`.
//! 2. Background threads (the event-stream tasks in tokio) return to the main thread only through [`PosterHandle`]. The shell objects it holds are released with `poster_free`,
//!    which also goes through `Gate`: after the plugin is closed the release is skipped (a very small shell-object structure leaks, in exchange for not calling unloaded code).

use std::cell::OnceCell;
use std::ffi::{c_char, c_int, c_void, CString};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::commit_ledger::MAX_CODE_POINTS;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::PinyinHost;
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_proto::client::InputFieldKind;

#[repr(C)]
pub struct PinshuoTask {
    pub(crate) run: Option<Box<dyn FnOnce()>>,
}

impl PinshuoTask {
    pub fn new(f: Box<dyn FnOnce()>) -> *mut PinshuoTask {
        Box::into_raw(Box::new(PinshuoTask { run: Some(f) }))
    }
}

#[repr(C)]
pub struct PinshuoView {
    pub show: c_int,
    pub preedit: *const c_char,
    pub cursor: c_int,
    pub n_candidates: u32,
    pub candidates: *const *const c_char,
    pub highlight: c_int,
    pub n_labels: c_int,
}

#[repr(C)]
#[derive(Default)]
pub struct PinshuoRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PinshuoHost {
    pub render: unsafe extern "C" fn(ic: *mut c_void, view: *const PinshuoView),
    pub commit: unsafe extern "C" fn(ic: *mut c_void, text: *const c_char),
    pub caret_rect: unsafe extern "C" fn(ic: *mut c_void, out: *mut PinshuoRect) -> c_int,
    pub start_timer:
        unsafe extern "C" fn(ic: *mut c_void, delay_us: u64, task: *mut PinshuoTask) -> *mut c_void,
    pub cancel_timer: unsafe extern "C" fn(timer: *mut c_void),
    pub poster_new: unsafe extern "C" fn(ic: *mut c_void) -> *mut c_void,
    pub poster_post: unsafe extern "C" fn(poster: *mut c_void, task: *mut PinshuoTask),
    pub poster_free: unsafe extern "C" fn(poster: *mut c_void),
    pub log: unsafe extern "C" fn(level: c_int, msg: *const c_char),
    pub keysym_from_name: unsafe extern "C" fn(name: *const c_char) -> u32,
    pub program: unsafe extern "C" fn(ic: *mut c_void, out: *mut c_char, cap: usize) -> c_int,
    pub field_kind: unsafe extern "C" fn(ic: *mut c_void) -> c_int,
    pub text_before_cursor: unsafe extern "C" fn(
        ic: *mut c_void,
        max_chars: u32,
        out: *mut c_char,
        cap: usize,
    ) -> c_int,
}

// ---------------------------------------------------------------------------
// Gate
// ---------------------------------------------------------------------------

/// Upper limit for waiting on calls in progress to return. When it is reached, waiting is abandoned and a note is written to stderr (fixed text only).
const CLOSE_WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct GateState {
    closed: bool,
    active: usize,
}

#[derive(Default)]
pub struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

pub struct GateGuard<'a>(&'a Gate);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gate {
    /// Enter: returns `None` if already closed. The guard is held for the duration of the call.
    pub fn enter(&self) -> Option<GateGuard<'_>> {
        let mut state = lock(&self.state);
        if state.closed {
            return None;
        }
        state.active += 1;
        Some(GateGuard(self))
    }

    /// Closes, and waits for all calls in progress to return. Returns whether they all finished within the deadline.
    pub fn close(&self) -> bool {
        let deadline = Instant::now() + CLOSE_WAIT;
        let mut state = lock(&self.state);
        state.closed = true;
        while state.active > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.active -= 1;
        if state.active == 0 {
            self.0.changed.notify_all();
        }
    }
}

// ---------------------------------------------------------------------------
// Shared part of the plugin
// ---------------------------------------------------------------------------

pub struct PluginShared {
    pub ops: PinshuoHost,
    pub gate: Gate,
}

impl PluginShared {
    pub fn new(ops: PinshuoHost) -> Arc<Self> {
        Arc::new(Self {
            ops,
            gate: Gate::default(),
        })
    }

    /// Writes to the shell's log. Falls back to stderr when the plugin is closed.
    pub fn log(&self, level: c_int, message: &str) {
        let text = c_string(message);
        if let Some(_guard) = self.gate.enter() {
            // SAFETY: the callback table is provided by the shell; while the plugin is not closed, the code it points to is still loaded.
            unsafe { (self.ops.log)(level, text.as_ptr()) };
        } else {
            crate::stderr_line(&format!("pinshuo: {message}"));
        }
    }
}

impl PluginShared {
    /// Converts a key name to a keysym, through the shell (fcitx5's key-name table). Returns 0 if the plugin is closed or the name is unknown.
    pub fn keysym_from_name(&self, name: &str) -> u32 {
        let text = c_string(name);
        let Some(_guard) = self.gate.enter() else {
            return 0;
        };
        // SAFETY: the string is valid for the duration of the call.
        unsafe { (self.ops.keysym_from_name)(text.as_ptr()) }
    }
}

/// Converts to a C string after removing NULs (text such as the preedit from Gateway should in theory contain no NUL, but this must not panic because of it).
pub fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Return to the main thread
// ---------------------------------------------------------------------------

/// The shell's poster. Can be used on any thread (`poster_post` and `poster_free` are thread-safe by themselves; the shell guarantees this).
pub struct PosterHandle {
    plugin: Arc<PluginShared>,
    raw: *mut c_void,
}

// SAFETY: the shell's contract is that poster_post/poster_free may be called on any thread (see the header); the raw pointer is used only in those two calls.
unsafe impl Send for PosterHandle {}
unsafe impl Sync for PosterHandle {}

impl PosterHandle {
    fn post(&self, f: Box<dyn FnOnce() + Send>) {
        // Drop the task once the plugin is closed; close() waits for calls here to return.
        let Some(_guard) = self.plugin.gate.enter() else {
            return;
        };
        let task = PinshuoTask::new(f);
        // SAFETY: raw comes from poster_new; ownership of task is handed to the shell.
        unsafe { (self.plugin.ops.poster_post)(self.raw, task) };
    }
}

impl Drop for PosterHandle {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        if let Some(_guard) = self.plugin.gate.enter() {
            // SAFETY: raw comes from poster_new and is released only once.
            unsafe { (self.plugin.ops.poster_free)(self.raw) };
        }
    }
}

// ---------------------------------------------------------------------------
// ShellHost
// ---------------------------------------------------------------------------

/// The shell adapter for one input context. One each for pinyin and voice (each has its own `ic_user`).
pub struct ShellHost {
    plugin: Arc<PluginShared>,
    ic: *mut c_void,
    poster: OnceCell<MainPoster>,
}

impl ShellHost {
    pub fn new(plugin: Arc<PluginShared>, ic: *mut c_void) -> Rc<Self> {
        Rc::new(Self {
            plugin,
            ic,
            poster: OnceCell::new(),
        })
    }

    /// Voice preedit (no candidates): an empty `text` means clear.
    pub fn render_preedit(&self, text: &str) {
        let preedit = c_string(text);
        let view = PinshuoView {
            show: (!text.is_empty()) as c_int,
            preedit: preedit.as_ptr(),
            cursor: text.len().min(c_int::MAX as usize) as c_int,
            n_candidates: 0,
            candidates: std::ptr::null(),
            highlight: 0,
            n_labels: 0,
        };
        self.call_render(&view);
    }

    fn call_render(&self, view: &PinshuoView) {
        let Some(_guard) = self.plugin.gate.enter() else {
            return;
        };
        // SAFETY: the strings view points to are valid for the duration of the call.
        unsafe { (self.plugin.ops.render)(self.ic, view) };
    }

    /// Identifier of the program that owns the input context; `None` when the shell cannot get it or the plugin is closed.
    pub fn program(&self) -> Option<String> {
        let _guard = self.plugin.gate.enter()?;
        let mut buf = [0u8; 256];
        // SAFETY: buf is valid for the duration of the call; the shell writes at most cap bytes (including the terminating NUL).
        let got = unsafe { (self.plugin.ops.program)(self.ic, buf.as_mut_ptr().cast(), buf.len()) };
        if got == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let text = String::from_utf8_lossy(&buf[..end]).into_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Kind of the focused input field (`InputFieldKind`); unknown when the plugin is closed.
    pub fn field_kind(&self) -> InputFieldKind {
        let Some(_guard) = self.plugin.gate.enter() else {
            return InputFieldKind::Unspecified;
        };
        // SAFETY: a plain call with the shell's own context pointer.
        let raw = unsafe { (self.plugin.ops.field_kind)(self.ic) };
        InputFieldKind::try_from(raw).unwrap_or(InputFieldKind::Unspecified)
    }

    /// The local read path: up to `max_chars` characters before the cursor, or `None` when the application gives no surrounding text. The text is returned to the caller only; nothing here logs it.
    pub fn text_before_cursor(&self, max_chars: usize) -> Option<String> {
        // A character is at most four UTF-8 bytes; the ledger never asks for more than its own cap.
        let max_chars = max_chars.min(MAX_CODE_POINTS);
        let mut buf = vec![0u8; max_chars * 4 + 1];
        let _guard = self.plugin.gate.enter()?;
        // SAFETY: buf is valid for the duration of the call; the shell writes at most cap bytes (including the terminating NUL).
        let got = unsafe {
            (self.plugin.ops.text_before_cursor)(
                self.ic,
                max_chars as u32,
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if got == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }

    pub fn commit_text(&self, text: &str) {
        let text = c_string(text);
        let Some(_guard) = self.plugin.gate.enter() else {
            return;
        };
        // SAFETY: the string is valid for the duration of the call.
        unsafe { (self.plugin.ops.commit)(self.ic, text.as_ptr()) };
    }
}

impl UiHost for ShellHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let Some(_guard) = self.plugin.gate.enter() else {
            return TimerHandle::inert();
        };
        let task = PinshuoTask::new(f);
        // At least 1 microsecond: 0 would make the shell treat more than the precision argument as "immediately".
        let micros = u64::try_from(delay.as_micros()).unwrap_or(u64::MAX).max(1);
        // SAFETY: ownership of task is handed to the shell (to run or to free).
        let timer = unsafe { (self.plugin.ops.start_timer)(self.ic, micros, task) };
        if timer.is_null() {
            return TimerHandle::inert();
        }
        let plugin = self.plugin.clone();
        TimerHandle::new(move || {
            if let Some(_guard) = plugin.gate.enter() {
                // SAFETY: timer comes from start_timer and is destroyed only once.
                unsafe { (plugin.ops.cancel_timer)(timer) };
            }
        })
    }

    fn main_thread_poster(&self) -> MainPoster {
        self.poster
            .get_or_init(|| {
                let raw = match self.plugin.gate.enter() {
                    // SAFETY: created on the main thread (the weak reference to the input context can only be taken on the main thread).
                    Some(_guard) => unsafe { (self.plugin.ops.poster_new)(self.ic) },
                    None => std::ptr::null_mut(),
                };
                let handle = Arc::new(PosterHandle {
                    plugin: self.plugin.clone(),
                    raw,
                });
                Arc::new(move |f: Box<dyn FnOnce() + Send>| {
                    if !handle.raw.is_null() {
                        handle.post(f);
                    }
                })
            })
            .clone()
    }

    fn log_info(&self, message: &str) {
        self.plugin.log(0, message);
    }

    fn log_warn(&self, message: &str) {
        self.plugin.log(1, message);
    }
}

impl PinyinHost for ShellHost {
    fn render(&self, view: &PinyinView) {
        let show = view.composing && view.system_ui;
        if !show {
            self.render_preedit("");
            return;
        }
        let preedit = c_string(&view.preedit);
        let texts: Vec<CString> = view.page.texts.iter().map(|t| c_string(t)).collect();
        let pointers: Vec<*const c_char> = texts.iter().map(|t| t.as_ptr()).collect();
        let count = pointers.len();
        let cursor = if (view.cursor as usize) <= view.preedit.len() {
            view.cursor as c_int
        } else {
            -1
        };
        let highlight =
            (view.page.highlight_in_page as usize).min(count.saturating_sub(1)) as c_int;
        let c_view = PinshuoView {
            show: 1,
            preedit: preedit.as_ptr(),
            cursor,
            n_candidates: count as u32,
            candidates: pointers.as_ptr(),
            highlight,
            n_labels: count.min(5) as c_int,
        };
        self.call_render(&c_view);
    }

    fn commit(&self, text: &str) {
        self.commit_text(text);
    }

    fn field_kind(&self) -> InputFieldKind {
        ShellHost::field_kind(self)
    }

    fn text_before_cursor(&self, max_chars: usize) -> Option<String> {
        ShellHost::text_before_cursor(self, max_chars)
    }

    fn caret_rect(&self) -> Option<CaretRect> {
        let _guard = self.plugin.gate.enter()?;
        let mut rect = PinshuoRect::default();
        // SAFETY: rect is valid for the duration of the call.
        let ok = unsafe { (self.plugin.ops.caret_rect)(self.ic, &mut rect) };
        (ok != 0).then_some(CaretRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_closed_gate_refuses_new_calls() {
        let gate = Gate::default();
        assert!(gate.enter().is_some());
        assert!(gate.close());
        assert!(gate.enter().is_none());
        assert!(gate.is_closed());
    }

    #[test]
    fn close_waits_for_a_call_in_progress() {
        let gate = Arc::new(Gate::default());
        let finished = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let worker = {
            let (gate, finished) = (gate.clone(), finished.clone());
            std::thread::spawn(move || {
                let guard = gate.enter().expect("open");
                entered_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(200));
                finished.store(true, Ordering::SeqCst);
                drop(guard);
            })
        };
        entered_rx.recv().unwrap();
        assert!(gate.close());
        // When close returns, calls in progress must already have completed.
        assert!(
            finished.load(Ordering::SeqCst),
            "close() returned while a call was still running"
        );
        worker.join().unwrap();
    }
}
