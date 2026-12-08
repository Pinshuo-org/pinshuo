//! 应用一侧:连真实的 `ibus-daemon`,创建输入上下文、设当前引擎、发按键,记录引擎经输入上下文发回的信号。
//! 客户端用的 libibus 函数在这里手写声明(与引擎一侧的 `pinshuo_ibus::ffi` 同一套做法)。

use std::cell::RefCell;
use std::ffi::{c_char, c_uint, CStr, CString};
use std::rc::Rc;
use std::time::{Duration, Instant};

use glib::ffi::gboolean;
use glib::prelude::*;
use glib::translate::*;
use pinshuo_ibus::ffi::{self, IBusBus, IBusLookupTable, IBusText};

pub enum IBusInputContext {}

#[link(name = "ibus-1.0")]
extern "C" {
    fn ibus_bus_create_input_context(bus: *mut IBusBus, client_name: *const c_char) -> *mut IBusInputContext;
    fn ibus_bus_set_global_engine(bus: *mut IBusBus, name: *const c_char) -> gboolean;
    fn ibus_input_context_set_capabilities(ic: *mut IBusInputContext, capabilities: c_uint);
    fn ibus_input_context_focus_in(ic: *mut IBusInputContext);
    fn ibus_input_context_focus_out(ic: *mut IBusInputContext);
    fn ibus_input_context_reset(ic: *mut IBusInputContext);
    fn ibus_input_context_process_key_event(ic: *mut IBusInputContext, keyval: c_uint, keycode: c_uint, state: c_uint) -> gboolean;
    fn ibus_input_context_property_activate(ic: *mut IBusInputContext, prop_name: *const c_char, state: c_uint);
    fn ibus_lookup_table_get_number_of_candidates(table: *mut IBusLookupTable) -> c_uint;
    fn ibus_lookup_table_get_candidate(table: *mut IBusLookupTable, index: c_uint) -> *mut IBusText;
}

/// 引擎发回的信号。
#[derive(Default)]
pub struct Seen {
    pub commits: Vec<String>,
    /// 当前预编辑,隐藏时为空。
    pub preedit: String,
    /// 历史上显示过的所有非空预编辑。
    pub shown_preedits: Vec<String>,
    /// 当前候选表,隐藏时为空。
    pub lookup: Vec<String>,
}

pub type SharedSeen = Rc<RefCell<Seen>>;

pub struct App {
    bus: *mut IBusBus,
    ic: *mut IBusInputContext,
    pub seen: SharedSeen,
}

fn text_of(value: &glib::Value) -> String {
    let object = value.get::<glib::Object>().expect("signal argument is an IBusText");
    // SAFETY: 信号参数是 IBusText;ibus_text_get_text 返回内部字符串,马上拷贝。
    unsafe { CStr::from_ptr(ffi::ibus_text_get_text(object.as_ptr() as *mut IBusText)).to_string_lossy().into_owned() }
}

fn lookup_of(value: &glib::Value) -> Vec<String> {
    let object = value.get::<glib::Object>().expect("signal argument is an IBusLookupTable");
    let table = object.as_ptr() as *mut IBusLookupTable;
    // SAFETY: 同上。
    unsafe {
        (0..ibus_lookup_table_get_number_of_candidates(table))
            .map(|i| CStr::from_ptr(ffi::ibus_text_get_text(ibus_lookup_table_get_candidate(table, i))).to_string_lossy().into_owned())
            .collect()
    }
}

impl App {
    /// 连守护进程,创建输入上下文,接好五个信号,聚焦。
    pub fn connect() -> Result<App, String> {
        let seen: SharedSeen = Rc::new(RefCell::new(Seen::default()));
        // SAFETY: libibus 的初始化和对象创建,主线程。
        let (bus, ic) = unsafe {
            ffi::ibus_init();
            let bus = ffi::ibus_bus_new();
            if ffi::ibus_bus_is_connected(bus) == 0 {
                return Err("not connected to ibus-daemon".into());
            }
            let ic = ibus_bus_create_input_context(bus, c"harness".as_ptr());
            ibus_input_context_set_capabilities(ic, ffi::IBUS_CAP_PREEDIT_TEXT | ffi::IBUS_CAP_LOOKUP_TABLE | ffi::IBUS_CAP_FOCUS);
            (bus, ic)
        };
        let object: glib::Object = unsafe { from_glib_none(ic as *mut glib::gobject_ffi::GObject) };
        // 信号的参数个数随 IBus 版本不同(update-preedit-text 多一个 mode),所以按下标取参数。
        let s = seen.clone();
        object.connect_local("commit-text", false, move |args| {
            s.borrow_mut().commits.push(text_of(&args[1]));
            None
        });
        let s = seen.clone();
        object.connect_local("update-preedit-text", false, move |args| {
            let visible = args[3].get::<bool>().unwrap_or(false);
            let mut seen = s.borrow_mut();
            seen.preedit = if visible { text_of(&args[1]) } else { String::new() };
            if !seen.preedit.is_empty() {
                let shown = seen.preedit.clone();
                seen.shown_preedits.push(shown);
            }
            None
        });
        let s = seen.clone();
        object.connect_local("hide-preedit-text", false, move |_| {
            s.borrow_mut().preedit.clear();
            None
        });
        let s = seen.clone();
        object.connect_local("update-lookup-table", false, move |args| {
            let visible = args[2].get::<bool>().unwrap_or(false);
            s.borrow_mut().lookup = if visible { lookup_of(&args[1]) } else { Vec::new() };
            None
        });
        let s = seen.clone();
        object.connect_local("hide-lookup-table", false, move |_| {
            s.borrow_mut().lookup.clear();
            None
        });
        std::mem::forget(object); // 输入上下文和进程同寿命
        let app = App { bus, ic, seen };
        // SAFETY: ic 有效。
        unsafe { ibus_input_context_focus_in(ic) };
        app.pump(200);
        Ok(app)
    }

    /// 让主循环处理 `ms` 毫秒内到达的 D-Bus 消息。
    pub fn pump(&self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        let ctx = glib::MainContext::default();
        while Instant::now() < until {
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn pump_until(&self, mut pred: impl FnMut() -> bool, timeout_ms: u64) -> bool {
        let until = Instant::now() + Duration::from_millis(timeout_ms);
        let ctx = glib::MainContext::default();
        while Instant::now() < until {
            ctx.iteration(false);
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        pred()
    }

    /// 按一个键(不带抬起),返回引擎是否消费。keycode 对引擎无意义。
    pub fn press(&self, keyval: u32, state: u32) -> bool {
        // SAFETY: ic 有效。
        let handled = unsafe { ibus_input_context_process_key_event(self.ic, keyval, 0, state) } != 0;
        self.pump(60);
        handled
    }

    pub fn release(&self, keyval: u32, state: u32) -> bool {
        self.press(keyval, state | ffi::IBUS_RELEASE_MASK)
    }

    pub fn set_engine(&self, engine: &str) {
        let name = CString::new(engine).unwrap();
        // SAFETY: bus 有效。
        if unsafe { ibus_bus_set_global_engine(self.bus, name.as_ptr()) } == 0 {
            eprintln!("set_global_engine({engine}) failed");
        }
        self.pump(800); // 守护进程拉起引擎进程要一会儿
    }

    pub fn focus_out(&self) {
        // SAFETY: ic 有效。
        unsafe { ibus_input_context_focus_out(self.ic) }
    }

    pub fn reset(&self) {
        // SAFETY: ic 有效。
        unsafe { ibus_input_context_reset(self.ic) }
    }

    pub fn property_activate(&self, name: &str) {
        let name = CString::new(name).unwrap();
        // SAFETY: ic 有效。
        unsafe { ibus_input_context_property_activate(self.ic, name.as_ptr(), ffi::PROP_STATE_UNCHECKED) }
    }
}
