//! Application side: connects to a real `ibus-daemon`, creates an input context, sets the current engine, sends keys, and records the signals the engine sends back through the input context.
//! The libibus functions the client uses are declared by hand here (the same approach as `pinshuo_ibus::ffi` on the engine side).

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

/// Signals sent back by the engine.
#[derive(Default)]
pub struct Seen {
    pub commits: Vec<String>,
    /// Current preedit; empty when hidden.
    pub preedit: String,
    /// Every non-empty preedit shown so far.
    pub shown_preedits: Vec<String>,
    /// Current candidate table; empty when hidden.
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
    // SAFETY: the signal argument is an IBusText; ibus_text_get_text returns an internal string, which is copied at once.
    unsafe { CStr::from_ptr(ffi::ibus_text_get_text(object.as_ptr() as *mut IBusText)).to_string_lossy().into_owned() }
}

fn lookup_of(value: &glib::Value) -> Vec<String> {
    let object = value.get::<glib::Object>().expect("signal argument is an IBusLookupTable");
    let table = object.as_ptr() as *mut IBusLookupTable;
    // SAFETY: same as above.
    unsafe {
        (0..ibus_lookup_table_get_number_of_candidates(table))
            .map(|i| CStr::from_ptr(ffi::ibus_text_get_text(ibus_lookup_table_get_candidate(table, i))).to_string_lossy().into_owned())
            .collect()
    }
}

impl App {
    /// Connects to the daemon, creates the input context, connects the five signals, and focuses it.
    pub fn connect() -> Result<App, String> {
        let seen: SharedSeen = Rc::new(RefCell::new(Seen::default()));
        // SAFETY: libibus initialization and object creation, on the main thread.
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
        // The number of signal arguments varies by IBus version (update-preedit-text has an extra mode), so arguments are read by index.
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
        std::mem::forget(object); // the input context lives as long as the process
        let app = App { bus, ic, seen };
        // SAFETY: ic is valid.
        unsafe { ibus_input_context_focus_in(ic) };
        app.pump(200);
        Ok(app)
    }

    /// Lets the main loop handle D-Bus messages that arrive within `ms` milliseconds.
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

    /// Sends one key press (no release) and returns whether the engine consumed it. The keycode is meaningless to the engine.
    pub fn press(&self, keyval: u32, state: u32) -> bool {
        // SAFETY: ic is valid.
        let handled = unsafe { ibus_input_context_process_key_event(self.ic, keyval, 0, state) } != 0;
        self.pump(60);
        handled
    }

    pub fn release(&self, keyval: u32, state: u32) -> bool {
        self.press(keyval, state | ffi::IBUS_RELEASE_MASK)
    }

    pub fn set_engine(&self, engine: &str) {
        let name = CString::new(engine).unwrap();
        // SAFETY: bus is valid.
        if unsafe { ibus_bus_set_global_engine(self.bus, name.as_ptr()) } == 0 {
            eprintln!("set_global_engine({engine}) failed");
        }
        self.pump(800); // the daemon takes a moment to start the engine process
    }

    pub fn focus_out(&self) {
        // SAFETY: ic is valid.
        unsafe { ibus_input_context_focus_out(self.ic) }
    }

    pub fn reset(&self) {
        // SAFETY: ic is valid.
        unsafe { ibus_input_context_reset(self.ic) }
    }

    pub fn property_activate(&self, name: &str) {
        let name = CString::new(name).unwrap();
        // SAFETY: ic is valid.
        unsafe { ibus_input_context_property_activate(self.ic, name.as_ptr(), ffi::PROP_STATE_UNCHECKED) }
    }
}
