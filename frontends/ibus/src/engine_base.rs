//! Hands libibus's `IBusEngine` to glib-rs's subclassing machinery: a wrapper type, virtual function forwarding, and the methods the engine uses to send things to the input context.
//!
//! Every virtual function entry catches panics: a Rust panic must not unwind through C frames back into libibus (that is undefined behavior), so a caught panic returns "not handled".
//! The engine is only called on the GLib main thread, so `RefCell` is enough for the subclass state.

use std::ffi::{c_char, c_int, c_uint, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

use glib::subclass::prelude::*;
use glib::translate::*;

use crate::ffi;

glib::wrapper! {
    pub struct IBusEngine(Object<ffi::IBusEngine, ffi::IBusEngineClass>);
    match fn {
        type_ => || ffi::ibus_engine_get_type(),
    }
}

/// Virtual functions implemented by the subclass. The defaults do nothing (keys are not handled).
pub trait IBusEngineImpl: ObjectImpl {
    fn process_key_event(&self, _keyval: u32, _keycode: u32, _state: u32) -> bool {
        false
    }
    fn focus_in(&self) {}
    fn focus_out(&self) {}
    fn reset(&self) {}
    fn enable(&self) {}
    fn disable(&self) {}
    fn set_cursor_location(&self, _x: i32, _y: i32, _width: i32, _height: i32) {}
    fn property_activate(&self, _name: &str, _state: u32) {}
    fn set_content_type(&self, _purpose: u32, _hints: u32) {}
    fn candidate_clicked(&self, _index: u32, _button: u32, _state: u32) {}
}

unsafe impl<T: IBusEngineImpl> IsSubclassable<T> for IBusEngine {
    fn class_init(class: &mut glib::Class<Self>) {
        Self::parent_class_init::<T>(class);
        let k = class.as_mut();
        k.process_key_event = Some(process_key_event::<T>);
        k.focus_in = Some(focus_in::<T>);
        k.focus_out = Some(focus_out::<T>);
        k.reset = Some(reset::<T>);
        k.enable = Some(enable::<T>);
        k.disable = Some(disable::<T>);
        k.set_cursor_location = Some(set_cursor_location::<T>);
        k.property_activate = Some(property_activate::<T>);
        k.candidate_clicked = Some(candidate_clicked::<T>);
        k.set_content_type = Some(set_content_type::<T>);
    }
}

/// Callbacks receive a C object pointer; the subclass instance starts with it, so it can be cast directly to `T::Instance` to get `imp()`.
unsafe fn imp<'a, T: IBusEngineImpl>(ptr: *mut ffi::IBusEngine) -> &'a T {
    let instance = &*(ptr as *mut T::Instance);
    instance.imp()
}

unsafe extern "C" fn process_key_event<T: IBusEngineImpl>(p: *mut ffi::IBusEngine, keyval: c_uint, keycode: c_uint, state: c_uint) -> glib::ffi::gboolean {
    catch_unwind(AssertUnwindSafe(|| imp::<T>(p).process_key_event(keyval, keycode, state))).unwrap_or(false).into_glib()
}
unsafe extern "C" fn focus_in<T: IBusEngineImpl>(p: *mut ffi::IBusEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).focus_in()));
}
unsafe extern "C" fn focus_out<T: IBusEngineImpl>(p: *mut ffi::IBusEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).focus_out()));
}
unsafe extern "C" fn reset<T: IBusEngineImpl>(p: *mut ffi::IBusEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).reset()));
}
unsafe extern "C" fn enable<T: IBusEngineImpl>(p: *mut ffi::IBusEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).enable()));
}
unsafe extern "C" fn disable<T: IBusEngineImpl>(p: *mut ffi::IBusEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).disable()));
}
unsafe extern "C" fn set_cursor_location<T: IBusEngineImpl>(p: *mut ffi::IBusEngine, x: c_int, y: c_int, w: c_int, h: c_int) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).set_cursor_location(x, y, w, h)));
}
unsafe extern "C" fn property_activate<T: IBusEngineImpl>(p: *mut ffi::IBusEngine, name: *const c_char, state: c_uint) {
    if name.is_null() {
        return;
    }
    let name = CStr::from_ptr(name).to_string_lossy().into_owned();
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).property_activate(&name, state)));
}
unsafe extern "C" fn candidate_clicked<T: IBusEngineImpl>(p: *mut ffi::IBusEngine, index: c_uint, button: c_uint, state: c_uint) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).candidate_clicked(index, button, state)));
}

unsafe extern "C" fn set_content_type<T: IBusEngineImpl>(p: *mut ffi::IBusEngine, purpose: c_uint, hints: c_uint) {
    let _ = catch_unwind(AssertUnwindSafe(|| imp::<T>(p).set_content_type(purpose, hints)));
}

/// A NUL in the text cannot be represented in a C string, so it is stripped (it should not appear in recognized text or pinyin; this is defensive and must not panic).
fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// Creates a new `IBusText` (a floating reference; libibus takes ownership once it is passed to its functions).
unsafe fn new_text(text: &str) -> *mut ffi::IBusText {
    ffi::ibus_text_new_from_string(c_string(text).as_ptr())
}

/// Things the engine sends to the input context. `IBusText`, `IBusLookupTable` and `IBusPropList` are floating-reference objects:
/// after they are passed to `ibus_engine_*`, libibus takes ownership and frees them, so nothing is freed here (as in the C++ version).
impl IBusEngine {
    fn raw(&self) -> *mut ffi::IBusEngine {
        self.to_glib_none().0
    }

    pub fn commit_text(&self, text: &str) {
        // SAFETY: called on the main thread; the text object is handed to libibus.
        unsafe { ffi::ibus_engine_commit_text(self.raw(), new_text(text)) }
    }

    /// Preedit, the whole text with a single underline. `cursor` is a character (not byte) index.
    pub fn update_preedit(&self, text: &str, cursor: u32) {
        unsafe {
            let t = new_text(text);
            ffi::ibus_text_append_attribute(t, ffi::IBUS_ATTR_TYPE_UNDERLINE, ffi::IBUS_ATTR_UNDERLINE_SINGLE, 0, text.chars().count() as u32);
            ffi::ibus_engine_update_preedit_text(self.raw(), t, cursor, true.into_glib());
        }
    }

    pub fn hide_preedit(&self) {
        unsafe { ffi::ibus_engine_hide_preedit_text(self.raw()) }
    }

    /// The candidate table holds only this page (paging and highlighting are decided by the Gateway); `highlight` is the index within the page.
    pub fn update_lookup(&self, page: &[String], highlight: u32) {
        if page.is_empty() {
            self.hide_lookup();
            return;
        }
        let size = page.len() as u32;
        unsafe {
            let table = ffi::ibus_lookup_table_new(size, 0, true.into_glib(), false.into_glib());
            for text in page {
                ffi::ibus_lookup_table_append_candidate(table, new_text(text));
            }
            ffi::ibus_lookup_table_set_cursor_pos(table, highlight.min(size - 1));
            ffi::ibus_engine_update_lookup_table(self.raw(), table, true.into_glib());
        }
    }

    pub fn hide_lookup(&self) {
        unsafe { ffi::ibus_engine_hide_lookup_table(self.raw()) }
    }

    /// A plain button in the engine properties (the menu next to the engine name in the IBus panel). Clicking triggers `property_activate(key)`.
    pub fn register_button(&self, key: &str, label: &str, icon: &str, tooltip: &str) {
        unsafe {
            let list = ffi::ibus_prop_list_new();
            let prop = ffi::ibus_property_new(
                c_string(key).as_ptr(),
                ffi::PROP_TYPE_NORMAL,
                new_text(label),
                c_string(icon).as_ptr(),
                new_text(tooltip),
                true.into_glib(),
                true.into_glib(),
                ffi::PROP_STATE_UNCHECKED,
                std::ptr::null_mut(),
            );
            ffi::ibus_prop_list_append(list, prop);
            ffi::ibus_engine_register_properties(self.raw(), list);
        }
    }
}
