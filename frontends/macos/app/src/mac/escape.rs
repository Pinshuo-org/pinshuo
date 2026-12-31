//! Esc held as a system hot key while the voice choice card is open. Consuming the key in `handleEvent:client:` is not enough: with no marked
//! text (the helper draws the card), Chromium-based applications and some terminals still act on it. A Carbon hot key is taken before any
//! application sees the key and needs no Accessibility permission. Main thread only.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::rc::Rc;

use pinshuo_macos_logic::engine::LogLevel;
use pinshuo_macos_logic::keys::key_code;

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(target: *mut c_void, handler: Handler, count: usize, types: *const EventTypeSpec, data: *mut c_void, out: *mut *mut c_void) -> i32;
    fn RegisterEventHotKey(code: u32, modifiers: u32, id: EventHotKeyId, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
    fn UnregisterEventHotKey(hot_key: *mut c_void) -> i32;
}

const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const HOT_KEY_PRESSED: u32 = 5;

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    static HOT_KEY: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static ON_PRESS: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

extern "C" fn pressed(_next: *mut c_void, _event: *mut c_void, _data: *mut c_void) -> i32 {
    // Cloned out first: the callback closes the card, which calls `hold(None)`.
    let on_press = ON_PRESS.with(|f| f.borrow().clone());
    if let Some(on_press) = on_press {
        super::guard("escape hot key", (), || on_press());
    }
    0
}

/// `Some`: Esc calls `on_press` and reaches no application. `None`: Esc works as usual again.
pub fn hold(on_press: Option<Box<dyn Fn()>>) {
    let wanted = on_press.is_some();
    ON_PRESS.with(|f| *f.borrow_mut() = on_press.map(Rc::from));
    let held = HOT_KEY.get();
    if wanted == !held.is_null() {
        return;
    }
    if !wanted {
        // SAFETY: the reference `RegisterEventHotKey` returned, released once.
        unsafe { UnregisterEventHotKey(held) };
        HOT_KEY.set(ptr::null_mut());
        return;
    }
    // SAFETY: plain Carbon calls on the main thread; `pressed` is a static function and the type list is read during the call.
    let status = unsafe {
        let target = GetApplicationEventTarget();
        if !INSTALLED.get() {
            let spec = EventTypeSpec { class: KEYBOARD, kind: HOT_KEY_PRESSED };
            INSTALLED.set(InstallEventHandler(target, pressed, 1, &spec, ptr::null_mut(), ptr::null_mut()) == 0);
        }
        let mut hot_key = ptr::null_mut();
        let id = EventHotKeyId { signature: u32::from_be_bytes(*b"PnSh"), id: 1 };
        let status = RegisterEventHotKey(u32::from(key_code::ESCAPE), 0, id, target, 0, &mut hot_key);
        if status == 0 {
            HOT_KEY.set(hot_key);
        }
        status
    };
    if status != 0 {
        super::log(LogLevel::Warn, &format!("escape hot key: OSStatus {status}"));
    }
}
