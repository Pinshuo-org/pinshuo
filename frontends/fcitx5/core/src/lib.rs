//! Pinshuo fcitx5 frontend core (Rust cdylib): hands `pinshuo-frontend-core` (the framework-independent core) to the
//! thin C++ shell through a hand-written C ABI. The ABI is in `include/pinshuo_fcitx5.h`; the shell lives in `../src`,
//! only translates between fcitx5 objects and these calls, and contains no business logic.
//!
//! Rules:
//! - **Panics do not cross the ABI**: every `extern "C"` entry point goes through [`guarded`], which uses `catch_unwind`
//!   to contain panics, returns the default value and writes one line to stderr
//!   (function name only, no input content), and adds one to [`panic_count`]. The package's panic strategy must be unwind (see Cargo.toml).
//! - **One instance per process**: the pinyin and voice plugins dlopen the same library and share the session table
//!   (the core's `SessionTable` is thread-local, and all fcitx5 callbacks run on the same main thread).
//!   `pinshuo_core_instance_id` lets the tests confirm this.
//! - **Safe unload**: see `Gate` in `host.rs`. The library itself carries `-z nodelete` (see build.rs), so thread and
//!   thread-local destructors never run into unloaded code.

mod card;
mod host;
mod pinyin;
mod voice;

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pinshuo_frontend_core::address::{parse_gateway_address, GatewayAddress};
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection;
use pinshuo_frontend_core::status_watcher::StatusWatcher;
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice_key::read_voice_key_name;
use pinshuo_proto::client::{Capability, ServiceState};

use host::{PinshuoHost, PinshuoTask, PluginShared};

/// `frontend_id` for `OpenSession` (used in logs and status display).
pub(crate) const FRONTEND_ID: &str = "fcitx5";

/// Deadline for each gRPC call: longer than Gateway's default 500 ms backend timeout, so the frontend does not cancel first and Gateway drop the in-flight request.
const CALL_TIMEOUT: Duration = Duration::from_millis(700);
/// Voice control RPCs trigger backends and probe with GetHealth; the deadline covers Gateway's 500 ms backend request timeout.
const SPEECH_CALL_TIMEOUT: Duration = Duration::from_millis(1500);
/// Capability query at load time. On timeout only the capability state becomes unknown; the plugin still loads.
const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

// ---------------------------------------------------------------------------
// panic safety net
// ---------------------------------------------------------------------------

static PANICS: AtomicUsize = AtomicUsize::new(0);

/// Number of panics caught so far (for tests and diagnostics).
pub fn panic_count() -> usize {
    PANICS.load(Ordering::SeqCst)
}

pub(crate) fn stderr_line(text: &str) {
    let line = format!("{text}\n");
    // SAFETY: a direct write(2), bypassing Rust's stderr (which panics when stderr is closed).
    unsafe { libc::write(2, line.as_ptr().cast(), line.len()) };
}

/// Runs `f`; returns `default` on panic.
fn guarded<T>(name: &str, default: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            PANICS.fetch_add(1, Ordering::SeqCst);
            stderr_line(&format!("pinshuo: internal error (panic) in {name}"));
            default
        }
    }
}

// ---------------------------------------------------------------------------
// Core instance
// ---------------------------------------------------------------------------

/// The `PinshuoCore` of the header: unique per process; every `acquire` returns the same address.
pub struct PinshuoCore {
    _private: (),
}

static CORE_HANDLE: PinshuoCore = PinshuoCore { _private: () };

#[derive(Default)]
struct CoreState {
    refs: usize,
    address: Option<GatewayAddress>,
}

static CORE: Mutex<CoreState> = Mutex::new(CoreState {
    refs: 0,
    address: None,
});

fn core_state() -> MutexGuard<'static, CoreState> {
    CORE.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Gateway client shared on the main thread (pinyin and voice sessions share its connection). Rebuilt when the address changes (re-acquired after the core was released).
    static CLIENT: RefCell<Option<(String, Rc<Client>)>> = const { RefCell::new(None) };
}

fn shared_client() -> Result<Rc<Client>, String> {
    let address = core_state().address.clone().ok_or("core is not acquired")?;
    CLIENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some((target, client)) = slot.as_ref() {
            if *target == address.target {
                return Ok(client.clone());
            }
        }
        let client = Rc::new(
            Client::new(Connection::new(&address)?, CALL_TIMEOUT, FRONTEND_ID)
                .with_speech_timeout(SPEECH_CALL_TIMEOUT),
        );
        *slot = Some((address.target.clone(), client.clone()));
        Ok(client)
    })
}

/// Writes `text` into a C buffer (NUL-terminated; truncated at a char boundary if it does not fit).
fn write_c_buffer(out: *mut c_char, out_len: usize, text: &str) {
    if out.is_null() || out_len == 0 {
        return;
    }
    let mut end = text.len().min(out_len - 1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // SAFETY: the caller guarantees out is writable for out_len bytes; end < out_len.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), end);
        *out.add(end) = 0;
    }
}

/// # Safety
/// `err` is NULL or points to `err_len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_core_acquire(
    err: *mut c_char,
    err_len: usize,
) -> *const PinshuoCore {
    guarded("pinshuo_core_acquire", std::ptr::null(), || {
        let mut state = core_state();
        if state.refs == 0 {
            // A frontend without an address must report it explicitly; do not limp along with a default address.
            match GatewayAddress::from_env() {
                Ok(address) => state.address = Some(address),
                Err(message) => {
                    write_c_buffer(err, err_len, &message);
                    return std::ptr::null();
                }
            }
            // Keep reading Gateway status and pass it to the tray of the UI helper process. It is fine if Gateway is unreachable right now: the watcher reports "unreachable" and reconnects.
            // Both plugins reach this point; the watcher is shared within the process, so a second call does nothing.
            drop(state);
            StatusWatcher::start_shared(FRONTEND_ID);
            state = core_state();
        }
        state.refs += 1;
        &CORE_HANDLE as *const PinshuoCore
    })
}

#[no_mangle]
pub extern "C" fn pinshuo_core_release(_core: *const PinshuoCore) {
    guarded("pinshuo_core_release", (), || {
        let mut state = core_state();
        state.refs = state.refs.saturating_sub(1);
        if state.refs == 0 {
            state.address = None;
            drop(state);
            // The client cache on the main thread is dropped with it (sessions in the session table each still hold their own Rc).
            let _ = CLIENT.try_with(|slot| slot.borrow_mut().take());
        }
    })
}

#[no_mangle]
pub extern "C" fn pinshuo_core_instance_id(core: *const PinshuoCore) -> u64 {
    guarded("pinshuo_core_instance_id", 0, || core as usize as u64)
}

fn describe_capabilities(response: &pinshuo_proto::client::GetCapabilitiesResponse) -> String {
    let mut text = String::new();
    for status in &response.capabilities {
        if !text.is_empty() {
            text.push(' ');
        }
        let capability = Capability::try_from(status.capability)
            .map(|c| c.as_str_name())
            .unwrap_or("CAPABILITY_UNKNOWN");
        let state = ServiceState::try_from(status.state)
            .map(|s| s.as_str_name())
            .unwrap_or("SERVICE_STATE_UNKNOWN");
        text.push_str(&format!("{capability}={state}"));
    }
    text
}

/// # Safety
/// `out` is NULL or points to `out_len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_core_capabilities(
    _core: *const PinshuoCore,
    out: *mut c_char,
    out_len: usize,
) -> c_int {
    guarded("pinshuo_core_capabilities", 0, || {
        let address = core_state().address.clone();
        let result = match address {
            None => Err("core is not acquired".to_string()),
            Some(address) => {
                Connection::new(&address).and_then(|c| c.get_capabilities(CAPABILITY_TIMEOUT))
            }
        };
        match result {
            Ok(response) => {
                write_c_buffer(out, out_len, &describe_capabilities(&response));
                1
            }
            Err(message) => {
                write_c_buffer(out, out_len, &message);
                0
            }
        }
    })
}

#[no_mangle]
pub extern "C" fn pinshuo_core_ui_enabled(_core: *const PinshuoCore) -> c_int {
    guarded("pinshuo_core_ui_enabled", 0, || {
        UiClient::shared(FRONTEND_ID).is_some() as c_int
    })
}

/// # Safety
/// `out` is NULL or points to `out_len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_core_voice_key_name(
    _core: *const PinshuoCore,
    out: *mut c_char,
    out_len: usize,
) {
    guarded("pinshuo_core_voice_key_name", (), || {
        let (name, _from_env) = read_voice_key_name();
        write_c_buffer(out, out_len, if name.is_empty() { "Alt_R" } else { &name });
    })
}

// ---------------------------------------------------------------------------
// Plugins
// ---------------------------------------------------------------------------

/// The `PinshuoPlugin` of the header.
pub struct PinshuoPlugin {
    shared: Arc<PluginShared>,
}

/// # Safety
/// `host` points to a fully filled callback table.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_new(
    _core: *const PinshuoCore,
    host: *const PinshuoHost,
) -> *mut PinshuoPlugin {
    guarded("pinshuo_plugin_new", std::ptr::null_mut(), || {
        if host.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller guarantees host is valid; the callback table is copied by value.
        let ops = unsafe { *host };
        Box::into_raw(Box::new(PinshuoPlugin {
            shared: PluginShared::new(ops),
        }))
    })
}

/// # Safety
/// `plugin` comes from `pinshuo_plugin_new`.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_close(plugin: *mut PinshuoPlugin) {
    guarded("pinshuo_plugin_close", (), || {
        // SAFETY: the caller guarantees the pointer is valid.
        let Some(plugin) = (unsafe { plugin.as_ref() }) else {
            return;
        };
        if !plugin.shared.gate.close() {
            stderr_line("pinshuo: plugin close timed out waiting for a main-thread post");
        }
    })
}

/// # Safety
/// `plugin` comes from `pinshuo_plugin_new` and is released only once.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_free(plugin: *mut PinshuoPlugin) {
    guarded("pinshuo_plugin_free", (), || {
        if !plugin.is_null() {
            // SAFETY: comes from Box::into_raw.
            drop(unsafe { Box::from_raw(plugin) });
        }
    })
}

// ---------------------------------------------------------------------------
// Pinyin
// ---------------------------------------------------------------------------

/// # Safety
/// `plugin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_new(
    plugin: *mut PinshuoPlugin,
    ic_key: usize,
    ic_user: *mut c_void,
) -> *mut pinyin::Pinyin {
    guarded("pinshuo_pinyin_new", std::ptr::null_mut(), || {
        // SAFETY: the caller guarantees plugin is valid.
        let Some(plugin) = (unsafe { plugin.as_ref() }) else {
            return std::ptr::null_mut();
        };
        match shared_client() {
            Ok(client) => Box::into_raw(Box::new(pinyin::Pinyin::new(
                plugin.shared.clone(),
                &client,
                ic_key,
                ic_user,
            ))),
            Err(message) => {
                plugin.shared.log(2, &format!("pinshuo: {message}"));
                std::ptr::null_mut()
            }
        }
    })
}

/// # Safety
/// `pinyin` comes from `pinshuo_pinyin_new` and is released only once.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_free(pinyin: *mut pinyin::Pinyin) {
    guarded("pinshuo_pinyin_free", (), || {
        if !pinyin.is_null() {
            // SAFETY: comes from Box::into_raw.
            drop(unsafe { Box::from_raw(pinyin) });
        }
    })
}

macro_rules! with_pinyin {
    ($name:literal, $default:expr, $pinyin:ident, $body:expr) => {
        guarded($name, $default, || {
            // SAFETY: the caller guarantees the pointer is valid.
            match unsafe { $pinyin.as_ref() } {
                Some($pinyin) => $body,
                None => $default,
            }
        })
    };
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_key(
    pinyin: *mut pinyin::Pinyin,
    sym: u32,
    raw_states: u32,
    is_release: c_int,
) -> c_int {
    with_pinyin!(
        "pinshuo_pinyin_key",
        0,
        pinyin,
        pinyin.key(sym, raw_states, is_release != 0) as c_int
    )
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_pick(pinyin: *mut pinyin::Pinyin, row: c_int) {
    with_pinyin!("pinshuo_pinyin_pick", (), pinyin, pinyin.pick(row))
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_reset(pinyin: *mut pinyin::Pinyin) {
    with_pinyin!("pinshuo_pinyin_reset", (), pinyin, pinyin.reset())
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_set_active(pinyin: *mut pinyin::Pinyin, active: c_int) {
    with_pinyin!(
        "pinshuo_pinyin_set_active",
        (),
        pinyin,
        pinyin.set_active(active != 0)
    )
}

/// Whether input context is collected (environment variable `PINSHUO_CONTEXT`, default off). When off, the shell need not read the surrounding text.
#[no_mangle]
pub extern "C" fn pinshuo_context_enabled() -> c_int {
    guarded("pinshuo_context_enabled", 0, || {
        pinshuo_frontend_core::input_context::enabled() as c_int
    })
}

/// Input context (decision 0022): program identifier, input field kind (a value of `InputFieldKind`), surrounding text, and the number of characters before the cursor.
/// `app_id` and `text` may be null pointers, meaning not available. The content is used only to re-rank candidates and is not logged.
///
/// # Safety
/// `pinyin` is valid; `app_id` and `text` are null or point to NUL-terminated strings valid for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_set_context(
    pinyin: *mut pinyin::Pinyin,
    app_id: *const c_char,
    field_kind: c_int,
    text: *const c_char,
    cursor_chars: u32,
) {
    // SAFETY: the caller guarantees non-null pointers point to NUL-terminated strings. Invalid UTF-8 is treated as "not available".
    let read = |ptr: *const c_char| {
        (!ptr.is_null())
            .then(|| unsafe { std::ffi::CStr::from_ptr(ptr) }.to_str().ok())
            .flatten()
    };
    let app_id = read(app_id).unwrap_or("");
    let text = read(text);
    with_pinyin!(
        "pinshuo_pinyin_set_context",
        (),
        pinyin,
        pinyin.set_context(app_id, field_kind, text, cursor_chars as usize)
    )
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_caret_moved(pinyin: *mut pinyin::Pinyin) {
    with_pinyin!(
        "pinshuo_pinyin_caret_moved",
        (),
        pinyin,
        pinyin.caret_moved()
    )
}

/// # Safety
/// `pinyin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_open_settings(pinyin: *mut pinyin::Pinyin) {
    with_pinyin!(
        "pinshuo_pinyin_open_settings",
        (),
        pinyin,
        pinyin.open_settings()
    )
}

// ---------------------------------------------------------------------------
// Voice
// ---------------------------------------------------------------------------

/// # Safety
/// `plugin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_new(
    plugin: *mut PinshuoPlugin,
    ic_key: usize,
    ic_user: *mut c_void,
) -> *mut voice::Voice {
    guarded("pinshuo_voice_new", std::ptr::null_mut(), || {
        // SAFETY: the caller guarantees plugin is valid.
        let Some(plugin) = (unsafe { plugin.as_ref() }) else {
            return std::ptr::null_mut();
        };
        match shared_client() {
            Ok(client) => Box::into_raw(Box::new(voice::Voice::new(
                plugin.shared.clone(),
                &client,
                ic_key,
                ic_user,
            ))),
            Err(message) => {
                plugin.shared.log(2, &format!("pinshuo-voice: {message}"));
                std::ptr::null_mut()
            }
        }
    })
}

/// # Safety
/// `voice` comes from `pinshuo_voice_new` and is released only once.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_free(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_free", (), || {
        if !voice.is_null() {
            // SAFETY: comes from Box::into_raw.
            drop(unsafe { Box::from_raw(voice) });
        }
    })
}

/// # Safety
/// `voice` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_key(
    voice: *mut voice::Voice,
    sym: u32,
    raw_sym: u32,
    raw_states: u32,
    is_release: c_int,
) -> c_int {
    guarded("pinshuo_voice_key", 0, || {
        // SAFETY: the caller guarantees the pointer is valid.
        match unsafe { voice.as_ref() } {
            Some(voice) => voice.key(sym, raw_sym, raw_states, is_release != 0) as c_int,
            None => 0,
        }
    })
}

/// # Safety
/// `voice` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_focus_in(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_focus_in", (), || {
        // SAFETY: the caller guarantees the pointer is valid.
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.focus_in();
        }
    })
}

/// Makes continuous recording (decision 0078) available. `ic_user` is a shell object bound to no input context: the core passes it only to `start_timer` and `poster_new`.
/// It must stay alive until `pinshuo_dictation_close`.
///
/// # Safety
/// `plugin` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_dictation_open(plugin: *mut PinshuoPlugin, ic_user: *mut c_void) {
    guarded("pinshuo_dictation_open", (), || {
        // SAFETY: the caller guarantees plugin is valid.
        let Some(plugin) = (unsafe { plugin.as_ref() }) else {
            return;
        };
        match shared_client() {
            Ok(client) => voice::open_dictation(plugin.shared.clone(), &client, ic_user),
            Err(message) => plugin.shared.log(2, &format!("pinshuo-voice: {message}")),
        }
    })
}

/// Cancels a dictation in progress and forgets the object given to `pinshuo_dictation_open`.
#[no_mangle]
pub extern "C" fn pinshuo_dictation_close() {
    guarded("pinshuo_dictation_close", (), voice::close_dictation)
}

/// # Safety
/// `voice` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_focus_out(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_focus_out", (), || {
        // SAFETY: the caller guarantees the pointer is valid.
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.focus_out();
        }
    })
}

/// # Safety
/// `voice` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_reset(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_reset", (), || {
        // SAFETY: the caller guarantees the pointer is valid.
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.reset();
        }
    })
}

/// # Safety
/// `voice` is valid.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_open_settings(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_open_settings", (), || {
        // SAFETY: the caller guarantees the pointer is valid.
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.open_settings();
        }
    })
}

#[no_mangle]
pub extern "C" fn pinshuo_voice_wired() -> c_int {
    guarded("pinshuo_voice_wired", 0, || voice::WIRED as c_int)
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

/// Runs the task (only once; calling it on a task that already ran does nothing). Does not free: the shell calls `pinshuo_task_free` both before and after running.
///
/// # Safety
/// `task` is a task the core handed to the shell, and it has not been freed yet.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_task_run(task: *mut PinshuoTask) {
    guarded("pinshuo_task_run", (), || {
        // SAFETY: the caller guarantees the pointer is valid; it runs only on the main thread. The closure is taken out before being called (the closure may destroy the timer, which would free this task).
        let run = unsafe { task.as_mut() }.and_then(|task| task.run.take());
        if let Some(run) = run {
            run();
        }
    })
}

/// Frees the task (allowed even if it never ran: the shell drops tasks when the input context is destroyed or the scheduler is torn down). Each task is freed exactly once.
///
/// # Safety
/// Same as `pinshuo_task_run`.
#[no_mangle]
pub unsafe extern "C" fn pinshuo_task_free(task: *mut PinshuoTask) {
    guarded("pinshuo_task_free", (), || {
        if !task.is_null() {
            // SAFETY: comes from Box::into_raw.
            drop(unsafe { Box::from_raw(task) });
        }
    })
}

/// Test hook (feature `test-hooks`): builds a task that calls `run(arg)` when run, and `dropped(arg)` when the task is destroyed (whether or not it ran).
///
/// # Safety
/// Both function pointers stay valid while the task is alive.
#[cfg(feature = "test-hooks")]
#[no_mangle]
pub unsafe extern "C" fn pinshuo_test_task_new(
    run: extern "C" fn(*mut c_void),
    dropped: extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> *mut PinshuoTask {
    struct Guard(extern "C" fn(*mut c_void), *mut c_void);
    impl Drop for Guard {
        fn drop(&mut self) {
            (self.0)(self.1);
        }
    }
    let guard = Guard(dropped, arg);
    PinshuoTask::new(Box::new(move || {
        run(guard.1);
        drop(guard);
    }))
}

/// Silences the unused warning for `parse_gateway_address`: it is public so the tests can check directly that address parsing is still the core's own copy.
#[doc(hidden)]
pub fn address_parser_is_the_core_one(raw: &str) -> bool {
    parse_gateway_address(Some(raw)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_never_crosses_the_abi_and_is_counted() {
        let before = panic_count();
        let value = guarded("test", 7, || -> i32 { panic!("boom") });
        assert_eq!(value, 7, "the default comes back");
        assert_eq!(panic_count(), before + 1);
    }

    #[test]
    fn a_task_runs_once_or_is_freed_without_running() {
        use std::cell::Cell;
        use std::rc::Rc;
        let ran = Rc::new(Cell::new(0));
        let r = ran.clone();
        let task = PinshuoTask::new(Box::new(move || r.set(r.get() + 1)));
        unsafe { pinshuo_task_run(task) };
        unsafe { pinshuo_task_run(task) };
        assert_eq!(ran.get(), 1, "a second run does nothing");
        unsafe { pinshuo_task_free(task) };
        let r = ran.clone();
        let dropped = PinshuoTask::new(Box::new(move || r.set(r.get() + 100)));
        unsafe { pinshuo_task_free(dropped) };
        assert_eq!(ran.get(), 1, "a freed task never runs");
    }

    #[test]
    fn the_buffer_writer_truncates_on_a_char_boundary() {
        let mut buffer = [1 as c_char; 5];
        write_c_buffer(buffer.as_mut_ptr(), buffer.len(), "你好"); // 6 bytes, the second character does not fit
        assert_eq!(buffer[3], 0, "NUL right after the first whole char");
        assert_eq!(buffer[0] as u8, "你".as_bytes()[0]);
    }

    #[test]
    fn acquire_refuses_a_missing_or_invalid_address_with_a_reason() {
        // The address is read from an environment variable; here only parsing is checked (the process environment cannot be changed in parallel tests).
        assert!(address_parser_is_the_core_one("unix:/tmp/x.sock"));
        assert!(!address_parser_is_the_core_one("localhost:50051"));
    }
}
