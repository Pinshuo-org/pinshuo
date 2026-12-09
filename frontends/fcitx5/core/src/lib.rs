//! 拼说 fcitx5 前端核心(Rust cdylib):把 `pinshuo-frontend-core`(框架无关的核心)经手写的 C ABI 交给最薄的 C++ 壳。
//! ABI 见 `include/pinshuo_fcitx5.h`;壳在 `../src`,只做 fcitx5 对象和这些调用之间的翻译,没有业务逻辑。
//!
//! 规矩:
//! - **panic 不越过 ABI**:每个 `extern "C"` 入口都经 [`guarded`] 用 `catch_unwind` 兜住,出错返回默认值并往 stderr 写一行
//!   (只有函数名,不含任何输入内容),同时给 [`panic_count`] 加一。包的 panic 策略必须是 unwind(见 Cargo.toml)。
//! - **进程里一个实例**:拼音和语音两个插件 dlopen 到同一个库,共用会话表(核心的 `SessionTable` 是线程局部的,
//!   fcitx5 的所有回调在同一个主线程上)。`pinshuo_core_instance_id` 让测试能确认这一点。
//! - **卸载安全**:见 `host.rs` 的 `Gate`。库本身带 `-z nodelete`(见 build.rs),线程和线程局部析构不会跑进已卸载的代码。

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

/// `OpenSession` 的 frontend_id(日志和状态展示)。
pub(crate) const FRONTEND_ID: &str = "fcitx5";

/// 每次 gRPC 调用的截止时间:覆盖 Gateway 默认 500 ms 的后端超时,免得前端先取消、Gateway 丢弃在途请求。
const CALL_TIMEOUT: Duration = Duration::from_millis(700);
/// 语音控制 RPC 涉及后端触发和 GetHealth 探测,截止时间覆盖 Gateway 500 ms 的后端请求超时。
const SPEECH_CALL_TIMEOUT: Duration = Duration::from_millis(1500);
/// 加载时的能力查询。超时只让能力状态未知,插件照常加载。
const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

// ---------------------------------------------------------------------------
// panic 兜底
// ---------------------------------------------------------------------------

static PANICS: AtomicUsize = AtomicUsize::new(0);

/// 兜住过的 panic 次数(测试和诊断用)。
pub fn panic_count() -> usize {
    PANICS.load(Ordering::SeqCst)
}

pub(crate) fn stderr_line(text: &str) {
    let line = format!("{text}\n");
    // SAFETY: 直接 write(2),不经 Rust 的 stderr(它在 stderr 关闭时会 panic)。
    unsafe { libc::write(2, line.as_ptr().cast(), line.len()) };
}

/// 执行 `f`;panic 时返回 `default`。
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
// 核心实例
// ---------------------------------------------------------------------------

/// 头文件里的 `PinshuoCore`:进程里唯一,所有 `acquire` 返回同一个地址。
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
    /// 主线程上共用的 Gateway 客户端(拼音和语音的会话共用它的连接)。地址变了(核心释放后重新获取)就重建。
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

/// 把 `text` 写进 C 缓冲(NUL 结尾,放不下就在字符边界截断)。
fn write_c_buffer(out: *mut c_char, out_len: usize, text: &str) {
    if out.is_null() || out_len == 0 {
        return;
    }
    let mut end = text.len().min(out_len - 1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // SAFETY: 调用方保证 out 可写 out_len 字节;end < out_len。
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), end);
        *out.add(end) = 0;
    }
}

/// # Safety
/// `err` 为 NULL 或指向 `err_len` 字节可写内存。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_core_acquire(
    err: *mut c_char,
    err_len: usize,
) -> *const PinshuoCore {
    guarded("pinshuo_core_acquire", std::ptr::null(), || {
        let mut state = core_state();
        if state.refs == 0 {
            // 没有地址的前端要明确报错,不用默认地址凑合运行。
            match GatewayAddress::from_env() {
                Ok(address) => state.address = Some(address),
                Err(message) => {
                    write_c_buffer(err, err_len, &message);
                    return std::ptr::null();
                }
            }
            // 常驻读 Gateway 状态,转给界面辅助进程的托盘。Gateway 此刻连不上也没关系:监视会报"连不上"并重连。
            // 两个插件都会走到这里;监视是进程内共用的,第二次调用什么也不做。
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
            // 主线程上的客户端缓存随之丢弃(会话表里的会话各自还握着自己的 Rc)。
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
/// `out` 为 NULL 或指向 `out_len` 字节可写内存。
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
/// `out` 为 NULL 或指向 `out_len` 字节可写内存。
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
// 插件
// ---------------------------------------------------------------------------

/// 头文件里的 `PinshuoPlugin`。
pub struct PinshuoPlugin {
    shared: Arc<PluginShared>,
}

/// # Safety
/// `host` 指向一个完整填好的回调表。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_new(
    _core: *const PinshuoCore,
    host: *const PinshuoHost,
) -> *mut PinshuoPlugin {
    guarded("pinshuo_plugin_new", std::ptr::null_mut(), || {
        if host.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: 调用方保证 host 有效;回调表按值复制。
        let ops = unsafe { *host };
        Box::into_raw(Box::new(PinshuoPlugin {
            shared: PluginShared::new(ops),
        }))
    })
}

/// # Safety
/// `plugin` 来自 `pinshuo_plugin_new`。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_close(plugin: *mut PinshuoPlugin) {
    guarded("pinshuo_plugin_close", (), || {
        // SAFETY: 调用方保证指针有效。
        let Some(plugin) = (unsafe { plugin.as_ref() }) else {
            return;
        };
        if !plugin.shared.gate.close() {
            stderr_line("pinshuo: plugin close timed out waiting for a main-thread post");
        }
    })
}

/// # Safety
/// `plugin` 来自 `pinshuo_plugin_new`,只释放一次。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_plugin_free(plugin: *mut PinshuoPlugin) {
    guarded("pinshuo_plugin_free", (), || {
        if !plugin.is_null() {
            // SAFETY: 来自 Box::into_raw。
            drop(unsafe { Box::from_raw(plugin) });
        }
    })
}

// ---------------------------------------------------------------------------
// 拼音
// ---------------------------------------------------------------------------

/// # Safety
/// `plugin` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_new(
    plugin: *mut PinshuoPlugin,
    ic_key: usize,
    ic_user: *mut c_void,
) -> *mut pinyin::Pinyin {
    guarded("pinshuo_pinyin_new", std::ptr::null_mut(), || {
        // SAFETY: 调用方保证 plugin 有效。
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
/// `pinyin` 来自 `pinshuo_pinyin_new`,只释放一次。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_free(pinyin: *mut pinyin::Pinyin) {
    guarded("pinshuo_pinyin_free", (), || {
        if !pinyin.is_null() {
            // SAFETY: 来自 Box::into_raw。
            drop(unsafe { Box::from_raw(pinyin) });
        }
    })
}

macro_rules! with_pinyin {
    ($name:literal, $default:expr, $pinyin:ident, $body:expr) => {
        guarded($name, $default, || {
            // SAFETY: 调用方保证指针有效。
            match unsafe { $pinyin.as_ref() } {
                Some($pinyin) => $body,
                None => $default,
            }
        })
    };
}

/// # Safety
/// `pinyin` 有效。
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
/// `pinyin` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_pick(pinyin: *mut pinyin::Pinyin, row: c_int) {
    with_pinyin!("pinshuo_pinyin_pick", (), pinyin, pinyin.pick(row))
}

/// # Safety
/// `pinyin` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_reset(pinyin: *mut pinyin::Pinyin) {
    with_pinyin!("pinshuo_pinyin_reset", (), pinyin, pinyin.reset())
}

/// # Safety
/// `pinyin` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_set_active(pinyin: *mut pinyin::Pinyin, active: c_int) {
    with_pinyin!(
        "pinshuo_pinyin_set_active",
        (),
        pinyin,
        pinyin.set_active(active != 0)
    )
}

/// 是否采集输入上下文(环境变量 `PINSHUO_CONTEXT`,默认关闭)。壳在关闭时不必读周围文字。
#[no_mangle]
pub extern "C" fn pinshuo_context_enabled() -> c_int {
    guarded("pinshuo_context_enabled", 0, || {
        pinshuo_frontend_core::input_context::enabled() as c_int
    })
}

/// 输入上下文(决策 0022):程序标识、输入框类型(`InputFieldKind` 的取值)、周围文字和光标前的字符数。
/// `app_id`、`text` 可以为空指针,表示拿不到。内容只用于重排候选,不进日志。
///
/// # Safety
/// `pinyin` 有效;`app_id`、`text` 为空指针或指向以 NUL 结尾的字符串,调用期间有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_pinyin_set_context(
    pinyin: *mut pinyin::Pinyin,
    app_id: *const c_char,
    field_kind: c_int,
    text: *const c_char,
    cursor_chars: u32,
) {
    // SAFETY: 调用方保证非空指针指向以 NUL 结尾的字符串。无效 UTF-8 按"拿不到"处理。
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
/// `pinyin` 有效。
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
/// `pinyin` 有效。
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
// 语音
// ---------------------------------------------------------------------------

/// # Safety
/// `plugin` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_new(
    plugin: *mut PinshuoPlugin,
    ic_key: usize,
    ic_user: *mut c_void,
) -> *mut voice::Voice {
    guarded("pinshuo_voice_new", std::ptr::null_mut(), || {
        // SAFETY: 调用方保证 plugin 有效。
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
/// `voice` 来自 `pinshuo_voice_new`,只释放一次。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_free(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_free", (), || {
        if !voice.is_null() {
            // SAFETY: 来自 Box::into_raw。
            drop(unsafe { Box::from_raw(voice) });
        }
    })
}

/// # Safety
/// `voice` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_key(
    voice: *mut voice::Voice,
    sym: u32,
    raw_sym: u32,
    raw_states: u32,
    is_release: c_int,
) -> c_int {
    guarded("pinshuo_voice_key", 0, || {
        // SAFETY: 调用方保证指针有效。
        match unsafe { voice.as_ref() } {
            Some(voice) => voice.key(sym, raw_sym, raw_states, is_release != 0) as c_int,
            None => 0,
        }
    })
}

/// # Safety
/// `voice` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_focus_out(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_focus_out", (), || {
        // SAFETY: 调用方保证指针有效。
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.focus_out();
        }
    })
}

/// # Safety
/// `voice` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_reset(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_reset", (), || {
        // SAFETY: 调用方保证指针有效。
        if let Some(voice) = unsafe { voice.as_ref() } {
            voice.reset();
        }
    })
}

/// # Safety
/// `voice` 有效。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_voice_open_settings(voice: *mut voice::Voice) {
    guarded("pinshuo_voice_open_settings", (), || {
        // SAFETY: 调用方保证指针有效。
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
// 任务
// ---------------------------------------------------------------------------

/// 运行任务(只运行一次;已经运行过的任务再调什么也不做)。不释放:壳在运行前后都要调 `pinshuo_task_free`。
///
/// # Safety
/// `task` 来自核心交给壳的任务,且尚未释放。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_task_run(task: *mut PinshuoTask) {
    guarded("pinshuo_task_run", (), || {
        // SAFETY: 调用方保证指针有效;只在主线程上运行,闭包先取出再调用(闭包里可能销毁定时器,也就释放这个任务)。
        let run = unsafe { task.as_mut() }.and_then(|task| task.run.take());
        if let Some(run) = run {
            run();
        }
    })
}

/// 释放任务(没运行过也可以:输入上下文已销毁、调度器已拆除时壳丢弃任务)。每个任务恰好释放一次。
///
/// # Safety
/// 同 `pinshuo_task_run`。
#[no_mangle]
pub unsafe extern "C" fn pinshuo_task_free(task: *mut PinshuoTask) {
    guarded("pinshuo_task_free", (), || {
        if !task.is_null() {
            // SAFETY: 来自 Box::into_raw。
            drop(unsafe { Box::from_raw(task) });
        }
    })
}

/// 测试钩子(特性 `test-hooks`):造一个任务,运行时调 `run(arg)`;任务被销毁时(运行过或没运行过)调 `dropped(arg)`。
///
/// # Safety
/// 两个函数指针在任务存活期间有效。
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

/// 供 `parse_gateway_address` 的未使用警告压制:公开它是为了测试里直接验证地址解析仍是核心那一份。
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
        write_c_buffer(buffer.as_mut_ptr(), buffer.len(), "你好"); // 6 字节,放不下第二个字
        assert_eq!(buffer[3], 0, "NUL right after the first whole char");
        assert_eq!(buffer[0] as u8, "你".as_bytes()[0]);
    }

    #[test]
    fn acquire_refuses_a_missing_or_invalid_address_with_a_reason() {
        // 地址从环境变量读;这里只验证解析(进程环境在并行测试里不能改)。
        assert!(address_parser_is_the_core_one("unix:/tmp/x.sock"));
        assert!(!address_parser_is_the_core_one("localhost:50051"));
    }
}
