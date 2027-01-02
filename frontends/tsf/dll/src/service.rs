//! Pinshuo text service (TIP): keys → proxy → preedit, candidate window, commit. The logic maps one-to-one to the C++ version's text-service.cpp.
//!
//! Threading model: ThreadingModel=Apartment, all callbacks run on the thread that created it, so Rc/RefCell is used.
//! Borrowing rule: do not call COM while holding a RefCell borrow (edit sessions and proxy requests synchronously come back into this object).
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

use pinshuo_tsf_ipc::{RenderState, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use windows::core::{implement, Interface, IUnknownImpl, Ref, Result, BOOL, GUID};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::TextServices::*;
use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, KillTimer, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN};

use crate::client::{Effect, ProxyClient};
use crate::keys::{is_modifier_keysym, keysym_from_key_with_shift};
use pinshuo_symbols::is_symbol_keysym;
use crate::text::{utf16_offset, widen};
use crate::voice::{Action, Hold, VoiceKey, VK_MASK};
use crate::window::CandidateWindow;

/// Interval for polling frames the proxy pushes unprompted during composition. Background merging updates are not latency-sensitive; 80 ms is enough and does not use much CPU.
const PUSH_POLL_MS: u32 = 80;

/// Keysyms of the two Shift keys, and how long one may be held and still count as a tap (same as `frontends/core/src/ascii_mode.rs`).
const SHIFT_L: u32 = 0xffe1;
const SHIFT_R: u32 = 0xffe2;
const TAP_MAX_HOLD: std::time::Duration = std::time::Duration::from_millis(500);
/// How long the proxy is still polled after voice input last said anything: a short hint clears itself after 1.5 s.
const VOICE_LINGER: std::time::Duration = std::time::Duration::from_millis(3000);

thread_local! {
    /// Timer id → text service. The timer procedure is a bare function with no closure to carry state, so Core can only be found by id. STA: only used on the thread that created it.
    static PUSH_POLLERS: RefCell<Vec<(usize, Weak<Core>)>> = const { RefCell::new(Vec::new()) };
    /// The thread's keyboard hook and the text service it reports to; a hook procedure carries no state either.
    static KEY_HOOK: RefCell<Option<(HHOOK, Weak<Core>)>> = const { RefCell::new(None) };
    /// The low-level hook that catches Esc while a modifier voice key is held.
    static ESC_HOOK: RefCell<Option<(HHOOK, Weak<Core>)>> = const { RefCell::new(None) };
}

/// TSF does not give the Alt keys to the key event sink (seen in Notepad), so the voice key is also watched with a keyboard hook on this thread only:
/// it sees the keys of this program's own input thread, nothing system-wide. Every key passes on unchanged.
unsafe extern "system" fn voice_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let core = KEY_HOOK.with(|h| h.borrow().as_ref().and_then(|(_, w)| w.upgrade()));
        if let Some(core) = core {
            guard((), || core.hooked_key(wparam.0 as u32, lparam.0));
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn push_poll_proc(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    let core = PUSH_POLLERS.with(|p| p.borrow().iter().find(|(i, _)| *i == id).and_then(|(_, w)| w.upgrade()));
    match core {
        Some(core) => guard((), || core.poll_proxy()),
        None => {
            let _ = KillTimer(None, id); // The text service is already gone: the timer stops itself
            PUSH_POLLERS.with(|p| p.borrow_mut().retain(|(i, _)| *i != id));
        }
    }
}

/// Windows takes Alt+Esc (next window) and Ctrl+Esc (Start menu) before a thread hook or the key sink sees them, so while a modifier
/// voice key is held a low-level hook turns Esc into "cancel". Installed on press and removed on release; every other key passes on.
unsafe extern "system" fn esc_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a KBDLLHOOKSTRUCT for the duration of the call.
        let vk = (*(lparam.0 as *const KBDLLHOOKSTRUCT)).vkCode;
        if vk == VK_ESCAPE.0 as u32 {
            let core = ESC_HOOK.with(|h| h.borrow().as_ref().and_then(|(_, w)| w.upgrade()));
            if core.is_some_and(|core| guard(false, || core.hooked_escape(wparam.0 as u32))) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// A panic must not cross the COM boundary into the host application: wrap every entry point.
fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}
fn guard_result<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

fn current_mods() -> u32 {
    let down = |vk: VIRTUAL_KEY| (unsafe { GetKeyState(vk.0 as i32) } as u16) & 0x8000 != 0;
    let mut m = 0;
    if down(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if down(VK_CONTROL) {
        m |= MOD_CTRL;
    }
    if down(VK_MENU) {
        m |= MOD_ALT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= MOD_SUPER;
    }
    m
}

// ---- Edit session: run a function inside DoEditSession ----

type SessionFn = Box<dyn FnOnce(u32) -> Result<()>>;

/// `#[implement]` requires the object to be Send + Sync, and for an object living in a single-threaded apartment (STA), Rc/RefCell is natural.
/// This wrapper only holds under one precondition: the object is only called on the thread that created it. The registry has ThreadingModel=Apartment,
/// so COM guarantees interface calls land on that thread; edit sessions (sync and async) are also called back by TSF on the same thread.
/// If the object is handed to another thread via a pointer (e.g. marshalled out via CoMarshal), this assumption breaks, so do not do that.
struct Sta<T>(T);
// SAFETY: see above.
unsafe impl<T> Send for Sta<T> {}
unsafe impl<T> Sync for Sta<T> {}
impl<T> std::ops::Deref for Sta<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

#[implement(ITfEditSession)]
struct EditSession {
    f: Sta<RefCell<Option<SessionFn>>>,
}

impl EditSession {
    fn new(f: impl FnOnce(u32) -> Result<()> + 'static) -> ITfEditSession {
        EditSession { f: Sta(RefCell::new(Some(Box::new(f)))) }.into()
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        guard_result(|| {
            let f = self.f.borrow_mut().take();
            match f {
                Some(f) => f(ec),
                None => Ok(()),
            }
        })
    }
}

// ---- Text service state and logic ----

struct Core {
    thread_mgr: RefCell<Option<ITfThreadMgr>>,
    client_id: Cell<u32>,
    thread_sink_cookie: Cell<u32>,
    key_sink_advised: Cell<bool>,
    /// The composition sink is the text service itself: stored on Activate, released on Deactivate (breaks the reference cycle).
    comp_sink: RefCell<Option<ITfCompositionSink>>,
    focus_doc: RefCell<Option<ITfDocumentMgr>>,
    last_context: RefCell<Option<ITfContext>>,
    composition: RefCell<Option<ITfComposition>>,
    composition_ctx: RefCell<Option<ITfContext>>,
    window: RefCell<Option<Rc<CandidateWindow>>>,
    proxy: RefCell<ProxyClient>,
    /// Timer id for polling proxy-pushed frames; 0 means none. Only running during composition.
    push_timer: Cell<usize>,
    /// Polling in progress; prevents re-entry.
    polling: Cell<bool>,
    /// Key swallowed on press; also swallowed on release, so the application does not see half a keypress.
    eaten_keys: RefCell<HashSet<usize>>,
    /// A Shift pressed with no other key since: its virtual key scan code as a keysym, and when. Released soon after, it is a lone tap.
    shift_armed: Cell<Option<(u32, std::time::Instant)>>,
    /// Last caret rectangle sent to the proxy (screen physical pixels: left, top, width, height); not resent if unchanged.
    last_caret: Cell<Option<(i32, i32, i32, i32)>>,
    /// The voice key as held down (decision 0094). Recording and recognition happen in the proxy.
    hold: RefCell<Hold>,
    /// The input box voice input started in; `None` for a password field, which receives nothing.
    voice_ctx: RefCell<Option<ITfContext>>,
    voice_active: Cell<bool>,
    /// The composition belongs to voice (its status line), not to pinyin.
    voice_preedit: Cell<bool>,
    voice_until: Cell<Option<std::time::Instant>>,
}

impl Core {
    fn new() -> Rc<Core> {
        Rc::new_cyclic(|weak: &Weak<Core>| Core {
            thread_mgr: RefCell::new(None),
            client_id: Cell::new(0),
            thread_sink_cookie: Cell::new(TF_INVALID_COOKIE),
            key_sink_advised: Cell::new(false),
            comp_sink: RefCell::new(None),
            focus_doc: RefCell::new(None),
            last_context: RefCell::new(None),
            composition: RefCell::new(None),
            composition_ctx: RefCell::new(None),
            window: RefCell::new(None),
            proxy: RefCell::new(ProxyClient::new(weak.as_ptr() as usize as u64)),
            push_timer: Cell::new(0),
            polling: Cell::new(false),
            eaten_keys: RefCell::new(HashSet::new()),
            shift_armed: Cell::new(None),
            last_caret: Cell::new(None),
            hold: RefCell::new(Hold::default()),
            voice_ctx: RefCell::new(None),
            voice_active: Cell::new(false),
            voice_preedit: Cell::new(false),
            voice_until: Cell::new(None),
        })
    }

    fn window(&self) -> Option<Rc<CandidateWindow>> {
        self.window.borrow().clone()
    }

    /// Starts polling the proxy's pushes (does nothing if already running). Called when composition starts.
    fn start_poll(self: &Rc<Self>) {
        if self.push_timer.get() != 0 {
            return;
        }
        let id = unsafe { SetTimer(None, 0, PUSH_POLL_MS, Some(push_poll_proc)) };
        if id != 0 {
            self.push_timer.set(id);
            PUSH_POLLERS.with(|p| p.borrow_mut().push((id, Rc::downgrade(self))));
        }
    }

    fn stop_poll(&self) {
        if self.voice_busy() {
            return; // Voice results arrive by polling too
        }
        let id = self.push_timer.replace(0);
        if id != 0 {
            unsafe {
                let _ = KillTimer(None, id);
            }
            PUSH_POLLERS.with(|p| p.borrow_mut().retain(|(i, _)| *i != id));
        }
    }

    /// Timer fired: takes frames the proxy pushed unprompted (background merging updates to candidates, composition drops) and applies them asynchronously to the input box where the current composition is.
    /// If there is no composition, stops the timer. If the proxy is busy (a request is in progress on the same thread), skips this time.
    fn poll_proxy(self: &Rc<Self>) {
        let voice = self.voice_busy();
        if !voice && self.composition.borrow().is_none() && self.composition_ctx.borrow().is_none() {
            self.stop_poll();
            return;
        }
        if self.polling.replace(true) {
            return;
        }
        self.check_voice_release();
        let (effects, connected) = match self.proxy.try_borrow_mut() {
            Ok(mut proxy) => (proxy.poll(), proxy.connected()),
            Err(_) => (None, true),
        };
        self.polling.set(false);
        if let Some(effects) = effects {
            let ctx = self.composition_ctx.borrow().clone().or_else(|| self.voice_ctx.borrow().clone());
            if let Some(ctx) = ctx {
                self.apply_effects(&ctx, effects, false);
            }
        }
        // The proxy went away in the middle of voice input: remove the status line; the next key starts a new proxy.
        if voice && !connected {
            self.cancel_composition();
            self.voice_reset();
        }
    }

    // ---- Voice input ----

    fn voice_busy(&self) -> bool {
        self.hold.borrow().held().is_some()
            || self.voice_active.get()
            || self.voice_preedit.get()
            || self.voice_until.get().is_some_and(|until| std::time::Instant::now() < until)
    }

    /// Forgets the voice input without telling the proxy (it is told by the focus or reset message, or is gone).
    fn voice_reset(&self) {
        self.unhook_escape();
        self.hold.borrow_mut().reset();
        self.voice_active.set(false);
        self.voice_preedit.set(false);
        self.voice_until.set(None);
        *self.voice_ctx.borrow_mut() = None;
        if self.composition.borrow().is_none() && self.composition_ctx.borrow().is_none() {
            self.stop_poll();
        }
    }

    fn voice_key(&self) -> VoiceKey {
        match self.proxy.try_borrow() {
            Ok(proxy) => VoiceKey::from_name(proxy.voice_key_name()),
            Err(_) => crate::voice::RIGHT_ALT,
        }
    }

    /// Every key-down passes through here first. Returns whether the key is consumed (only a voice key that is not a modifier).
    fn voice_key_down(self: &Rc<Self>, context: &ITfContext, vk: u32, lp: isize, mods: u32) -> bool {
        let key = self.voice_key();
        let action = self.hold.borrow_mut().key_down(key, vk, lp, mods);
        match action {
            Action::Press => {
                let sensitive = self.is_password(context);
                *self.voice_ctx.borrow_mut() = (!sensitive).then(|| context.clone());
                if key.is_alt() {
                    send_menu_mask();
                }
                let sent = self.proxy.borrow_mut().voice_key(true, sensitive);
                if !sent {
                    // No proxy, or one without voice: the key is an ordinary key.
                    self.hold.borrow_mut().reset();
                    return false;
                }
                self.voice_active.set(true);
                self.voice_until.set(Some(std::time::Instant::now() + VOICE_LINGER));
                self.start_poll();
                if key.is_modifier() {
                    self.hook_escape();
                }
            }
            Action::Cancel => self.proxy.borrow_mut().voice_cancel(),
            Action::Release | Action::None => {}
        }
        !key.is_modifier() && key.matches(vk, lp) && self.hold.borrow().held().is_some()
    }

    /// A key seen by the thread's keyboard hook. The key event sink may report the same key too; [`Hold`] takes the first.
    fn hooked_key(self: &Rc<Self>, vk: u32, lp: isize) {
        if lp as u32 & (1 << 31) != 0 {
            self.voice_key_up(vk, lp);
            return;
        }
        if vk == VK_MASK || (self.hold.borrow().held().is_none() && !self.voice_key().matches(vk, lp)) {
            return;
        }
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else { return };
        let Ok(context) = (unsafe { thread_mgr.GetFocus().and_then(|doc| doc.GetTop()) }) else { return };
        self.voice_key_down(&context, vk, lp, current_mods());
    }

    fn voice_key_up(&self, vk: u32, lp: isize) {
        if self.hold.borrow_mut().key_up(vk, lp) == Action::Release {
            self.voice_released();
        }
    }

    fn check_voice_release(&self) {
        let Some(key) = self.hold.borrow().held() else { return };
        let down = (unsafe { GetAsyncKeyState(key.state_vk as i32) } as u16) & 0x8000 != 0;
        if self.hold.borrow_mut().check(down) == Action::Release {
            self.voice_released();
        }
    }

    fn hook_escape(self: &Rc<Self>) {
        self.unhook_escape();
        // SAFETY: the procedure is in this DLL, which stays loaded while the hook is installed (released with the hold or on deactivation).
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(esc_hook_proc), Some(HINSTANCE(crate::com::module_handle().0)), 0) };
        if let Ok(hook) = hook {
            ESC_HOOK.with(|h| *h.borrow_mut() = Some((hook, Rc::downgrade(self))));
        }
    }

    fn unhook_escape(&self) {
        if let Some((hook, _)) = ESC_HOOK.with(|h| h.borrow_mut().take()) {
            // SAFETY: a hook this thread installed and has not removed yet.
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }

    /// Esc while the voice key is held. Returns whether to swallow it.
    fn hooked_escape(&self, message: u32) -> bool {
        if self.hold.borrow().held().is_none() {
            return false;
        }
        if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
            let action = self.hold.borrow_mut().key_down(self.voice_key(), VK_ESCAPE.0 as u32, 0, 0);
            if action == Action::Cancel {
                if let Ok(mut proxy) = self.proxy.try_borrow_mut() {
                    proxy.voice_cancel();
                }
            }
        }
        true
    }

    fn voice_released(&self) {
        self.unhook_escape();
        self.voice_until.set(Some(std::time::Instant::now() + VOICE_LINGER));
        if let Ok(mut proxy) = self.proxy.try_borrow_mut() {
            proxy.voice_key(false, false);
        }
    }

    /// Shows, updates or removes the voice status line in the application.
    fn show_voice(self: &Rc<Self>, ec: u32, context: &ITfContext, preedit: &str) -> Result<()> {
        // Nothing is drawn into a password field, and a pinyin composition is never overwritten.
        let pinyin = self.composition.borrow().is_some() && !self.voice_preedit.get();
        if self.voice_ctx.borrow().is_none() || pinyin {
            return Ok(());
        }
        if preedit.is_empty() {
            if self.voice_preedit.replace(false) {
                let _ = self.end_composition(ec, true);
            }
            return Ok(());
        }
        let state = RenderState { composing: true, preedit: preedit.to_string(), cursor: preedit.len() as u32, ..Default::default() };
        self.voice_preedit.set(true);
        self.show_composition(ec, context, &state)?;
        self.hide_window(); // The candidate window has no candidates to show
        Ok(())
    }

    fn hide_window(&self) {
        if let Some(w) = self.window() {
            w.hide();
        }
    }

    fn activate(
        self: &Rc<Self>,
        thread_mgr: &ITfThreadMgr,
        client_id: u32,
        thread_sink: ITfThreadMgrEventSink,
        key_sink: ITfKeyEventSink,
        comp_sink: ITfCompositionSink,
    ) {
        *self.thread_mgr.borrow_mut() = Some(thread_mgr.clone());
        self.client_id.set(client_id);
        *self.comp_sink.borrow_mut() = Some(comp_sink);
        unsafe {
            if let Ok(source) = thread_mgr.cast::<ITfSource>() {
                if let Ok(cookie) = source.AdviseSink(&ITfThreadMgrEventSink::IID, &thread_sink) {
                    self.thread_sink_cookie.set(cookie);
                }
            }
            if let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>() {
                if keystroke.AdviseKeyEventSink(client_id, &key_sink, true).is_ok() {
                    self.key_sink_advised.set(true);
                }
            }
        }
        let weak = Rc::downgrade(self);
        let window = CandidateWindow::new(Box::new(move |row| {
            if let Some(core) = weak.upgrade() {
                guard((), || core.pick_row(row));
            }
        }));
        *self.window.borrow_mut() = Some(Rc::new(window));
        if let Ok(hook) = unsafe { SetWindowsHookExW(WH_KEYBOARD, Some(voice_hook_proc), None, GetCurrentThreadId()) } {
            KEY_HOOK.with(|h| *h.borrow_mut() = Some((hook, Rc::downgrade(self))));
        }
        if let Ok(doc) = unsafe { thread_mgr.GetFocus() } {
            *self.focus_doc.borrow_mut() = Some(doc);
            // On activation the input box already has focus (IME switch): same as when focus moves in, Pinshuo becomes the current IME and the floating toolbar shows.
            let _ = self.proxy.borrow_mut().focus(true);
        }
    }

    fn deactivate(self: &Rc<Self>) {
        if let Some((hook, _)) = KEY_HOOK.with(|h| h.borrow_mut().take()) {
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
        self.stop_poll();
        self.cancel_composition();
        self.release_focus();
        self.proxy.borrow_mut().close();
        let window = self.window.borrow_mut().take();
        drop(window);
        let tm = self.thread_mgr.borrow_mut().take();
        if let Some(tm) = tm {
            unsafe {
                if self.key_sink_advised.get() {
                    if let Ok(keystroke) = tm.cast::<ITfKeystrokeMgr>() {
                        let _ = keystroke.UnadviseKeyEventSink(self.client_id.get());
                    }
                    self.key_sink_advised.set(false);
                }
                if self.thread_sink_cookie.get() != TF_INVALID_COOKIE {
                    if let Ok(source) = tm.cast::<ITfSource>() {
                        let _ = source.UnadviseSink(self.thread_sink_cookie.get());
                    }
                    self.thread_sink_cookie.set(TF_INVALID_COOKIE);
                }
            }
        }
        *self.focus_doc.borrow_mut() = None;
        *self.last_context.borrow_mut() = None;
        *self.comp_sink.borrow_mut() = None;
        self.client_id.set(0);
    }

    /// Document focus changed (switched window or input box): drop the current composition and release the session.
    fn on_doc_focus(self: &Rc<Self>, focus: Option<&ITfDocumentMgr>) {
        let same = {
            let cur = self.focus_doc.borrow();
            match (cur.as_ref(), focus) {
                (Some(a), Some(b)) => a.as_raw() == b.as_raw(),
                (None, None) => true,
                _ => false,
            }
        };
        if !same {
            self.cancel_composition();
            self.release_focus();
            *self.focus_doc.borrow_mut() = focus.cloned();
            self.last_caret.set(None);
            // Focus moved into an input box: Pinshuo becomes the current IME and the floating toolbar shows (release_focus hides it on focus loss).
            if focus.is_some() {
                let _ = self.proxy.borrow_mut().focus(true);
            }
        }
    }

    fn on_composition_terminated(self: &Rc<Self>, composition: Option<&ITfComposition>) {
        // The application itself ended the composition (e.g. clicked elsewhere): local state is discarded, and the proxy's composition is also reset.
        let same = match (self.composition.borrow().as_ref(), composition) {
            (Some(a), Some(b)) => a.as_raw() == b.as_raw(),
            _ => false,
        };
        if same {
            *self.composition.borrow_mut() = None;
            *self.composition_ctx.borrow_mut() = None;
            self.voice_reset(); // The reset below cancels voice input in the proxy too
        }
        self.hide_window();
        let _ = self.proxy.borrow_mut().reset();
    }

    fn release_focus(&self) {
        self.voice_reset(); // The proxy drops the recording on the focus message below
        self.hide_window();
        let _ = self.proxy.borrow_mut().focus(false); // Resets the composition and releases the session; if it fails (proxy not running), ignore it
    }

    fn process_key(self: &Rc<Self>, context: &ITfContext, wp: usize, lp: isize, probe: bool) -> bool {
        let mods = current_mods();
        let keysym = keysym_from_key_with_shift(wp as u32, lp, mods & MOD_SHIFT != 0);
        if wp as u32 == VK_MASK {
            return false;
        }
        if self.voice_key_down(context, wp as u32, lp, mods) {
            return true;
        }
        // The voice key is not a Shift tap.
        if self.hold.borrow().held().is_some_and(|key| key.matches(wp as u32, lp)) {
            return false;
        }
        self.arm_shift(keysym, mods);
        // A password field gets every key untouched: no composition, no candidates, nothing sent to the proxy or learned.
        if self.is_password(context) {
            self.drop_for_password();
            return false;
        }
        if self.voice_busy() {
            // Take in what is already waiting (the choice card may just have opened), then let the proxy decide: during voice input it owns
            // Esc and, while the choice card is open, the whole keyboard.
            let waiting = self.proxy.try_borrow_mut().ok().and_then(|mut proxy| proxy.poll());
            if let Some(effects) = waiting {
                self.apply_effects(context, effects, false);
            }
            let voice_active = self.voice_active.get();
            if voice_active && keysym != 0 && !is_modifier_keysym(keysym) {
                let reply = self.proxy.borrow_mut().key(keysym, mods, false, probe);
                let Some(reply) = reply else { return false };
                if !reply.effects.is_empty() {
                    self.apply_effects(context, reply.effects, !probe);
                }
                return reply.eaten;
            }
        }
        if keysym == 0 || is_modifier_keysym(keysym) {
            return false; // Unknown keys and standalone modifier keys (voice key to be decided once voice is wired up)
        }
        // The proxy also hands these back to the application (see Connection::on_key); they are filtered out here to save one pipe round trip:
        // keys with Ctrl, Alt or Super; non-symbol keys with Shift (Shift+symbol must reach the proxy so full-width/half-width and Chinese punctuation can convert it);
        // without a composition, keys other than letters and symbols (a letter starts a composition, a symbol may be converted).
        if mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 || (mods & MOD_SHIFT != 0 && !is_symbol_keysym(keysym)) {
            return false;
        }
        // A virtual composition (the candidate card is drawing and there is no TSF composition in the application) also counts as composing
        let composing = self.composition.borrow().is_some() || self.composition_ctx.borrow().is_some();
        if !composing && !(b'a' as u32..=b'z' as u32).contains(&keysym) && !is_symbol_keysym(keysym) {
            return false;
        }
        *self.last_context.borrow_mut() = Some(context.clone());
        let reply = self.proxy.borrow_mut().key(keysym, mods, false, probe);
        let Some(reply) = reply else { return false };
        // A probe draws nothing, but a voice result that happened to arrive with its reply must not be lost.
        let voice = reply.effects.iter().any(|e| matches!(e, Effect::Voice { .. }));
        if (!probe || voice) && !reply.effects.is_empty() {
            self.apply_effects(context, reply.effects, !probe);
        }
        reply.eaten
    }

    /// Every key press passes through here: a Shift alone arms the tap, any other key disarms it. Auto-repeat keeps the first press time.
    fn arm_shift(&self, keysym: u32, mods: u32) {
        let armed = self.shift_armed.take();
        if matches!(keysym, SHIFT_L | SHIFT_R) && mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) == 0 {
            match armed {
                None => self.shift_armed.set(Some((keysym, std::time::Instant::now()))),
                Some(a) if a.0 == keysym => self.shift_armed.set(Some(a)),
                Some(_) => {} // Both Shift keys together are not a tap
            }
        }
    }

    /// A key release: if it completes a lone Shift tap, tells the proxy (which switches Chinese / English).
    fn shift_released(self: &Rc<Self>, context: &ITfContext, wp: usize, lp: isize) {
        if wp != VK_SHIFT.0 as usize {
            return;
        }
        let Some((armed, since)) = self.shift_armed.take() else { return };
        if armed != keysym_from_key_with_shift(wp as u32, lp, false) || since.elapsed() > TAP_MAX_HOLD || self.is_password(context) {
            return;
        }
        let reply = self.proxy.borrow_mut().key(armed, 0, true, false);
        if let Some(reply) = reply {
            if !reply.effects.is_empty() {
                self.apply_effects(context, reply.effects, true);
            }
        }
    }

    /// Whether the input box declares itself a password or PIN field (TSF input scope). If it cannot be asked, it is not one.
    fn is_password(&self, context: &ITfContext) -> bool {
        // Chromium gives a password field a keyboard-disabled context rather than an input scope.
        if unsafe { keyboard_disabled(context) } {
            return true;
        }
        let found = Rc::new(Cell::new(false));
        let (out, ctx) = (found.clone(), context.clone());
        let session = EditSession::new(move |ec| {
            out.set(unsafe { password_scope(ec, &ctx) }.unwrap_or(false));
            Ok(())
        });
        let _ = unsafe { context.RequestEditSession(self.client_id.get(), &session, TF_ES_READ | TF_ES_SYNC) };
        found.get()
    }

    /// Focus moved into a password field while something was still composing in this document: throw it away.
    fn drop_for_password(self: &Rc<Self>) {
        if self.composition.borrow().is_none() && self.composition_ctx.borrow().is_none() {
            return;
        }
        self.cancel_composition();
        self.hide_window();
        let _ = self.proxy.borrow_mut().reset();
    }

    fn pick_row(self: &Rc<Self>, row: u32) {
        let Some(ctx) = self.last_context.borrow().clone() else { return };
        let reply = self.proxy.borrow_mut().pick_row(row);
        let Some(reply) = reply else { return };
        if !reply.effects.is_empty() {
            self.apply_effects(&ctx, reply.effects, false);
        }
    }

    fn apply_effects(self: &Rc<Self>, context: &ITfContext, effects: Vec<Effect>, synchronous: bool) -> bool {
        let core = self.clone(); // The service may have been released by the application when the async session arrives: the closure holds Core
        let ctx = context.clone();
        let session = EditSession::new(move |ec| core.apply_in_session(ec, &ctx, effects));
        let flags = TF_ES_READWRITE | if synchronous { TF_ES_SYNC } else { TF_ES_ASYNCDONTCARE };
        match unsafe { context.RequestEditSession(self.client_id.get(), &session, flags) } {
            Ok(inner) => !synchronous || inner.is_ok(),
            Err(_) => false,
        }
    }

    fn apply_in_session(self: &Rc<Self>, ec: u32, context: &ITfContext, effects: Vec<Effect>) -> Result<()> {
        for e in effects {
            match e {
                Effect::Render(state) => self.show_composition(ec, context, &state)?,
                // A voice result arrives later than the key press: never into a field that is a password field by now.
                Effect::Commit(text) if unsafe { keyboard_disabled(context) || password_scope(ec, context).unwrap_or(false) } => drop(text),
                Effect::Commit(text) => self.commit_text(ec, context, &widen(&text))?,
                Effect::Voice { active, preedit } => {
                    self.voice_active.set(active);
                    self.voice_until.set(Some(std::time::Instant::now() + VOICE_LINGER));
                    self.show_voice(ec, context, &preedit)?;
                }
            }
        }
        Ok(())
    }

    /// Commit: if composing, replace the preedit with the text and end the composition; if not, insert at the selection. The caret falls after the text.
    fn commit_text(self: &Rc<Self>, ec: u32, context: &ITfContext, text: &[u16]) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let composition = self.composition.borrow().clone();
        let range = unsafe {
            if let Some(comp) = &composition {
                let range = comp.GetRange()?;
                range.SetText(ec, 0, text)?;
                range
            } else {
                let insert: ITfInsertAtSelection = context.cast()?;
                insert.InsertTextAtSelection(ec, INSERT_TEXT_AT_SELECTION_FLAGS(0), text)?
            }
        };
        unsafe {
            let _ = range.Collapse(ec, TF_ANCHOR_END);
            set_caret(ec, context, &range);
        }
        if composition.is_some() {
            let _ = self.end_composition(ec, false);
        }
        Ok(())
    }

    /// Shows or updates the composition (preedit) and candidate window; if composing is false, hides them.
    fn show_composition(self: &Rc<Self>, ec: u32, context: &ITfContext, state: &RenderState) -> Result<()> {
        if !state.composing {
            if self.composition.borrow().is_some() {
                let _ = self.end_composition(ec, true);
            }
            // A virtual composition (card mode below) has no TSF composition; it only keeps the context and polling
            *self.composition_ctx.borrow_mut() = None;
            self.stop_poll();
            self.hide_window();
            return Ok(());
        }
        if state.card {
            // The UI helper's candidate card is drawing: no composition text is placed in the application (the Win32 edit box would immediately end an empty composition,
            // which would also reset the proxy's composition). The composition exists only in the proxy: here we only record the input box and keep polling the proxy's pushes,
            // on commit with no composition, insert at the insertion point. When the card falls back to the system UI (card becomes false), start a real composition from the insertion point.
            if self.composition.borrow().is_some() {
                let _ = self.end_composition(ec, true);
            }
            *self.composition_ctx.borrow_mut() = Some(context.clone());
            self.start_poll();
            if let Some(window) = self.window() {
                window.hide();
            }
            unsafe { self.report_selection_caret(ec, context) };
            return Ok(());
        }
        let preedit = widen(&state.preedit);
        unsafe {
            if self.composition.borrow().is_none() {
                let insert: ITfInsertAtSelection = context.cast()?;
                let at = insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[])?;
                let cc: ITfContextComposition = context.cast()?;
                let sink = self.comp_sink.borrow().clone().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                let comp = cc.StartComposition(ec, &at, &sink)?;
                *self.composition.borrow_mut() = Some(comp);
                *self.composition_ctx.borrow_mut() = Some(context.clone());
                self.start_poll(); // Poll the proxy's pushed candidate updates and composition drops during composition
            }
            let comp = self.composition.borrow().clone().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let range = comp.GetRange()?;
            range.SetText(ec, 0, &preedit)?;

            // The edit caret is placed at the position of cursor within the preedit.
            if let Ok(caret) = range.Clone() {
                let mut moved = 0i32;
                let _ = caret.Collapse(ec, TF_ANCHOR_START);
                let _ = caret.ShiftStart(ec, utf16_offset(&state.preedit, state.cursor), &mut moved, std::ptr::null());
                let _ = caret.Collapse(ec, TF_ANCHOR_START);
                set_caret(ec, context, &caret);
            }

            // Screen position of the composition text. If unavailable (app does not support it), there is no candidate window; the pinyin is still in the preedit.
            let mut rc = windows::Win32::Foundation::RECT::default();
            let mut clipped = BOOL(0);
            let located = context.GetActiveView().and_then(|view| {
                let r = view.GetTextExt(ec, &range, &mut rc, &mut clipped);
                if r.is_err() {
                    return r; // Some apps cannot report a position for an empty range: fall back to the selection below
                }
                self.report_caret(&view, &rc);
                Ok(())
            });
            if located.is_err() {
                self.report_selection_caret(ec, context);
            }
            if let Some(window) = self.window() {
                if located.is_ok() {
                    window.show(&state.candidates, state.highlight, rc.left, rc.bottom + 2);
                } else {
                    window.hide();
                }
            }
        }
        Ok(())
    }

    /// Converts the caret rectangle (screen coordinates) to physical pixels and sends it to the proxy for placing the candidate card. Not resent if unchanged.
    /// When the application is not DPI-aware, TSF gives virtualized coordinates, which must be converted back to physical pixels first.
    unsafe fn report_caret(&self, view: &ITfContextView, rc: &RECT) {
        let hwnd = view.GetWnd().ok();
        let mut top_left = POINT { x: rc.left, y: rc.top };
        let mut bottom_right = POINT { x: rc.right, y: rc.bottom };
        if let Some(h) = hwnd {
            let _ = windows::Win32::UI::HiDpi::LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut top_left);
            let _ = windows::Win32::UI::HiDpi::LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut bottom_right);
        }
        let sent = (top_left.x, top_left.y, (bottom_right.x - top_left.x).max(1), (bottom_right.y - top_left.y).max(1));
        if self.last_caret.get() == Some(sent) {
            return;
        }
        self.last_caret.set(Some(sent));
        if let Ok(mut proxy) = self.proxy.try_borrow_mut() {
            proxy.caret(sent.0, sent.1, sent.2, sent.3);
        }
    }

    /// If the composition range cannot report a position, use the selection (insertion point) position.
    unsafe fn report_selection_caret(&self, ec: u32, context: &ITfContext) {
        let mut sel = [TF_SELECTION::default()];
        let mut fetched = 0u32;
        if context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched).is_err() || fetched == 0 {
            return;
        }
        let Some(range) = sel[0].range.take() else { return };
        let Ok(view) = context.GetActiveView() else { return };
        let mut rc = RECT::default();
        let mut clipped = BOOL(0);
        if view.GetTextExt(ec, &range, &mut rc, &mut clipped).is_ok() {
            self.report_caret(&view, &rc);
        }
    }

    fn end_composition(&self, ec: u32, remove_text: bool) -> Result<()> {
        let comp = self.composition.borrow_mut().take();
        *self.composition_ctx.borrow_mut() = None;
        self.voice_preedit.set(false);
        self.stop_poll();
        let Some(comp) = comp else { return Ok(()) };
        unsafe {
            if remove_text {
                if let Ok(range) = comp.GetRange() {
                    let _ = range.SetText(ec, 0, &[]);
                }
            }
            comp.EndComposition(ec)
        }
    }

    /// On focus loss or deactivation, discards any remaining composition: deletes the preedit text. We may not be able to synchronously request a session inside the callback at this point, so use async.
    fn cancel_composition(&self) {
        let comp = self.composition.borrow_mut().take();
        let ctx = self.composition_ctx.borrow_mut().take();
        self.voice_preedit.set(false);
        self.stop_poll();
        let (Some(comp), Some(ctx)) = (comp, ctx) else { return };
        let session = EditSession::new(move |ec| unsafe {
            if let Ok(range) = comp.GetRange() {
                let _ = range.SetText(ec, 0, &[]);
            }
            comp.EndComposition(ec)
        });
        let _ = unsafe { ctx.RequestEditSession(self.client_id.get(), &session, TF_ES_READWRITE | TF_ES_ASYNCDONTCARE) };
    }
}

/// Whether the host asks input methods to stay out of this context.
unsafe fn keyboard_disabled(context: &ITfContext) -> bool {
    let Ok(manager) = context.cast::<ITfCompartmentMgr>() else { return false };
    [GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_EMPTYCONTEXT].iter().any(|guid| {
        manager.GetCompartment(guid).and_then(|c| c.GetValue()).ok().and_then(|v| i32::try_from(&v).ok()).is_some_and(|v| v != 0)
    })
}

unsafe fn password_scope(ec: u32, context: &ITfContext) -> Result<bool> {
    let property = context.GetAppProperty(&GUID_PROP_INPUTSCOPE)?;
    let mut selection = [TF_SELECTION::default()];
    let mut fetched = 0u32;
    context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selection, &mut fetched)?;
    let Some(range) = std::mem::ManuallyDrop::into_inner(std::mem::take(&mut selection[0].range)) else { return Ok(false) };
    let value = property.GetValue(ec, &range)?;
    let scope: ITfInputScope = windows::core::IUnknown::try_from(&value)?.cast()?;
    let mut scopes = std::ptr::null_mut::<InputScope>();
    let mut count = 0u32;
    scope.GetInputScopes(&mut scopes, &mut count)?;
    if scopes.is_null() {
        return Ok(false);
    }
    let secret = [IS_PASSWORD, IS_NUMERIC_PASSWORD, IS_NUMERIC_PIN, IS_ALPHANUMERIC_PIN, IS_ALPHANUMERIC_PIN_SET];
    let found = std::slice::from_raw_parts(scopes, count as usize).iter().any(|s| secret.contains(s));
    CoTaskMemFree(Some(scopes as *const _));
    Ok(found)
}

/// Presses an unassigned key while the Alt voice key is down: Alt released after another key does not open the menu bar.
fn send_menu_mask() {
    let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(VK_MASK as u16), dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe fn set_caret(ec: u32, context: &ITfContext, range: &ITfRange) {
    let sel = TF_SELECTION {
        range: std::mem::ManuallyDrop::new(Some(range.clone())),
        style: TF_SELECTIONSTYLE { ase: TF_AE_NONE, fInterimChar: BOOL(0) },
    };
    let _ = context.SetSelection(ec, &[sel.clone()]);
    drop(std::mem::ManuallyDrop::into_inner(sel.range));
}

// ---- COM objects ----

#[implement(ITfTextInputProcessorEx, ITfThreadMgrEventSink, ITfKeyEventSink, ITfCompositionSink)]
pub struct TextService {
    core: Sta<Rc<Core>>,
}

impl TextService {
    pub fn new() -> Self {
        crate::com::OBJECTS.fetch_add(1, Ordering::SeqCst);
        TextService { core: Sta(Core::new()) }
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        crate::com::OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<ITfThreadMgr>, tid: u32) -> Result<()> {
        self.ActivateEx(ptim, tid, 0)
    }
    fn Deactivate(&self) -> Result<()> {
        guard_result(|| {
            self.core.deactivate();
            Ok(())
        })
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: Ref<ITfThreadMgr>, tid: u32, _flags: u32) -> Result<()> {
        guard_result(|| {
            let tm = ptim.ok()?;
            let obj = self.to_object();
            self.core.activate(tm, tid, obj.to_interface(), obj.to_interface(), obj.to_interface());
            Ok(())
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }
    fn OnUninitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }
    fn OnSetFocus(&self, pdimfocus: Ref<ITfDocumentMgr>, _pdimprevfocus: Ref<ITfDocumentMgr>) -> Result<()> {
        guard_result(|| {
            self.core.on_doc_focus(pdimfocus.as_ref());
            Ok(())
        })
    }
    fn OnPushContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }
    fn OnPopContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: BOOL) -> Result<()> {
        guard_result(|| {
            if !foreground.as_bool() {
                self.core.cancel_composition();
                self.core.release_focus();
            }
            Ok(())
        })
    }
    fn OnTestKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard_result(|| {
            let ate = match pic.as_ref() {
                Some(ctx) => self.core.process_key(ctx, wparam.0, lparam.0, true),
                None => false,
            };
            Ok(BOOL(ate as i32))
        })
        .or(Ok(BOOL(0)))
    }
    fn OnKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard_result(|| {
            let ate = match pic.as_ref() {
                Some(ctx) => self.core.process_key(ctx, wparam.0, lparam.0, false),
                None => false,
            };
            if ate {
                self.core.eaten_keys.borrow_mut().insert(wparam.0);
            }
            Ok(BOOL(ate as i32))
        })
        .or(Ok(BOOL(0)))
    }
    // Release: the key swallowed on press is also swallowed on release, so the application does not see half a keypress.
    fn OnTestKeyUp(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard((), || {
            if let Some(ctx) = pic.as_ref() {
                self.core.shift_released(ctx, wparam.0, lparam.0);
            }
            self.core.voice_key_up(wparam.0 as u32, lparam.0);
        });
        Ok(BOOL(guard(false, || self.core.eaten_keys.borrow().contains(&wparam.0)) as i32))
    }
    // Some hosts (Edge among them) call OnKeyUp without OnTestKeyUp, so the tap is checked in both; the first one takes it.
    fn OnKeyUp(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard((), || {
            if let Some(ctx) = pic.as_ref() {
                self.core.shift_released(ctx, wparam.0, lparam.0);
            }
            self.core.voice_key_up(wparam.0 as u32, lparam.0);
        });
        Ok(BOOL(guard(false, || self.core.eaten_keys.borrow_mut().remove(&wparam.0)) as i32))
    }
    fn OnPreservedKey(&self, _pic: Ref<ITfContext>, _rguid: *const GUID) -> Result<BOOL> {
        Ok(BOOL(0))
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(&self, _ecwrite: u32, pcomposition: Ref<ITfComposition>) -> Result<()> {
        guard_result(|| {
            self.core.on_composition_terminated(pcomposition.as_ref());
            Ok(())
        })
    }
}
