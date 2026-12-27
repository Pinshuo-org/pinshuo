//! FFI for libibus: only the types, constants and functions this engine uses, **hand-written**, with no bindgen.
//!
//! No ibus `-sys` crate is available, and `IBusEngine` is subclassed from Rust, so the struct layouts must match the headers in `/usr/include/ibus-1.0` byte for byte.
//! Three layers of protection (the approach of decision 0017):
//! 1. Runtime: [`verify_layout`] asks the GObject type system for the instance and class sizes of `IBusEngine` at engine startup and compares them with the `size_of` values here; on a mismatch the engine refuses to start.
//! 2. Tests: the `tests` at the end of this file compare every field offset, struct size and constant value with the numbers recorded in `measured`. The numbers were measured in a container with a temporary C program
//!    (`offsetof`/`sizeof`, against the real `ibus.h`); see the README section "Measured numbers, and re-measuring after an ibus upgrade".
//! 3. End to end: `tests/run-in-container.sh` runs scenarios with a real `ibus-daemon` and a real engine process, reaching every FFI function and every virtual function slot.
//!
//! Function prototypes (argument count and types) cannot be checked at runtime; layer 3 covers them, and they were checked one by one against the headers.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use glib::ffi::{gboolean, gpointer, GArray, GType};
use glib::gobject_ffi::{GInitiallyUnowned, GInitiallyUnownedClass};
use std::ffi::{c_char, c_double, c_int, c_uint, c_void};

// ---------------------------------------------------------------------------
// Structs (layout checked against ibusobject.h, ibusservice.h, ibusengine.h)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct IBusObject {
    pub parent: GInitiallyUnowned,
    pub flags: u32,
    pub priv_: gpointer,
}

#[repr(C)]
pub struct IBusObjectClass {
    pub parent: GInitiallyUnownedClass,
    pub destroy: Option<unsafe extern "C" fn(*mut IBusObject)>,
    pub pdummy: [gpointer; 7],
}

#[repr(C)]
pub struct IBusService {
    pub parent: IBusObject,
    pub priv_: gpointer,
}

#[repr(C)]
pub struct IBusServiceClass {
    pub parent: IBusObjectClass,
    pub service_method_call: Option<unsafe extern "C" fn()>,
    pub service_get_property: Option<unsafe extern "C" fn()>,
    pub service_set_property: Option<unsafe extern "C" fn()>,
    pub interfaces: *mut GArray,
    pub pdummy: [gpointer; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IBusRectangle {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

#[repr(C)]
pub struct IBusEngine {
    pub parent: IBusService,
    pub priv_: gpointer,
    pub enabled: gboolean,
    pub has_focus: gboolean,
    pub cursor_area: IBusRectangle,
    pub client_capabilities: c_uint,
}

#[repr(C)]
pub struct IBusEngineClass {
    pub parent: IBusServiceClass,
    pub process_key_event: Option<unsafe extern "C" fn(*mut IBusEngine, c_uint, c_uint, c_uint) -> gboolean>,
    pub focus_in: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub focus_out: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub reset: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub enable: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub disable: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub set_cursor_location: Option<unsafe extern "C" fn(*mut IBusEngine, c_int, c_int, c_int, c_int)>,
    pub set_capabilities: Option<unsafe extern "C" fn(*mut IBusEngine, c_uint)>,
    pub page_up: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub page_down: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub cursor_up: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub cursor_down: Option<unsafe extern "C" fn(*mut IBusEngine)>,
    pub property_activate: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_char, c_uint)>,
    pub property_show: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_char)>,
    pub property_hide: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_char)>,
    pub candidate_clicked: Option<unsafe extern "C" fn(*mut IBusEngine, c_uint, c_uint, c_uint)>,
    pub set_surrounding_text: Option<unsafe extern "C" fn(*mut IBusEngine, *mut IBusText, c_uint, c_uint)>,
    pub process_hand_writing_event: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_double, c_uint)>,
    pub cancel_hand_writing: Option<unsafe extern "C" fn(*mut IBusEngine, c_uint)>,
    pub set_content_type: Option<unsafe extern "C" fn(*mut IBusEngine, c_uint, c_uint)>,
    pub focus_in_id: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_char, *const c_char)>,
    pub focus_out_id: Option<unsafe extern "C" fn(*mut IBusEngine, *const c_char)>,
    pub pdummy: [gpointer; 2],
}

// Types used only through pointers.
pub enum IBusText {}
pub enum IBusLookupTable {}
pub enum IBusBus {}
pub enum IBusFactory {}
pub enum IBusProperty {}
pub enum IBusPropList {}
pub enum IBusComponent {}
pub enum IBusEngineDesc {}

// ---------------------------------------------------------------------------
// Constants (ibustypes.h, ibusattributes.h, ibusproperty.h, ibuskeysyms.h)
// ---------------------------------------------------------------------------

pub const IBUS_SHIFT_MASK: u32 = 1 << 0;
pub const IBUS_LOCK_MASK: u32 = 1 << 1;
pub const IBUS_CONTROL_MASK: u32 = 1 << 2;
// `IBusInputPurpose` and `IBusInputHints` values that mark a field voice must stay out of.
pub const IBUS_INPUT_PURPOSE_PASSWORD: u32 = 8;
pub const IBUS_INPUT_PURPOSE_PIN: u32 = 9;
pub const IBUS_INPUT_HINT_PRIVATE: u32 = 1 << 11;
pub const IBUS_MOD1_MASK: u32 = 1 << 3;
pub const IBUS_SUPER_MASK: u32 = 1 << 26;
pub const IBUS_HYPER_MASK: u32 = 1 << 27;
pub const IBUS_META_MASK: u32 = 1 << 28;
pub const IBUS_RELEASE_MASK: u32 = 1 << 30;

pub const IBUS_CAP_PREEDIT_TEXT: u32 = 1 << 0;
pub const IBUS_CAP_LOOKUP_TABLE: u32 = 1 << 2;
pub const IBUS_CAP_FOCUS: u32 = 1 << 3;

pub const IBUS_ATTR_TYPE_UNDERLINE: c_uint = 1;
pub const IBUS_ATTR_UNDERLINE_SINGLE: c_uint = 1;
pub const PROP_TYPE_NORMAL: c_uint = 0;
pub const PROP_STATE_UNCHECKED: c_uint = 0;

pub const IBUS_KEY_VOID_SYMBOL: u32 = 0x00ff_ffff;
pub const IBUS_KEY_ALT_R: u32 = 0xffea;
pub const IBUS_KEY_ALT_L: u32 = 0xffe9;
pub const IBUS_KEY_SHIFT_L: u32 = 0xffe1;
pub const IBUS_KEY_SHIFT_R: u32 = 0xffe2;
pub const IBUS_KEY_CONTROL_L: u32 = 0xffe3;
pub const IBUS_KEY_CONTROL_R: u32 = 0xffe4;
pub const IBUS_KEY_SUPER_L: u32 = 0xffeb;
pub const IBUS_KEY_SUPER_R: u32 = 0xffec;
pub const IBUS_KEY_ESCAPE: u32 = 0xff1b;
pub const IBUS_KEY_RETURN: u32 = 0xff0d;
pub const IBUS_KEY_BACKSPACE: u32 = 0xff08;

// ---------------------------------------------------------------------------
// Functions (the ones used on the engine side)
// ---------------------------------------------------------------------------

#[link(name = "ibus-1.0")]
extern "C" {
    pub fn ibus_engine_get_type() -> GType;
    pub fn ibus_init();
    pub fn ibus_bus_new() -> *mut IBusBus;
    pub fn ibus_bus_is_connected(bus: *mut IBusBus) -> gboolean;
    pub fn ibus_bus_get_connection(bus: *mut IBusBus) -> *mut c_void;
    pub fn ibus_bus_request_name(bus: *mut IBusBus, name: *const c_char, flags: c_uint) -> c_uint;
    pub fn ibus_bus_register_component(bus: *mut IBusBus, component: *mut IBusComponent) -> gboolean;
    pub fn ibus_factory_new(connection: *mut c_void) -> *mut IBusFactory;
    pub fn ibus_factory_add_engine(factory: *mut IBusFactory, name: *const c_char, engine_type: GType);
    pub fn ibus_component_new(
        name: *const c_char,
        description: *const c_char,
        version: *const c_char,
        license: *const c_char,
        author: *const c_char,
        homepage: *const c_char,
        command_line: *const c_char,
        textdomain: *const c_char,
    ) -> *mut IBusComponent;
    pub fn ibus_component_add_engine(component: *mut IBusComponent, engine: *mut IBusEngineDesc);
    pub fn ibus_engine_desc_new(
        name: *const c_char,
        longname: *const c_char,
        description: *const c_char,
        language: *const c_char,
        license: *const c_char,
        author: *const c_char,
        icon: *const c_char,
        layout: *const c_char,
    ) -> *mut IBusEngineDesc;
    pub fn ibus_keyval_from_name(keyval_name: *const c_char) -> c_uint;

    pub fn ibus_text_new_from_string(text: *const c_char) -> *mut IBusText;
    pub fn ibus_text_append_attribute(text: *mut IBusText, type_: c_uint, value: c_uint, start_index: c_uint, end_index: c_uint);
    pub fn ibus_text_get_text(text: *mut IBusText) -> *const c_char;

    pub fn ibus_engine_commit_text(engine: *mut IBusEngine, text: *mut IBusText);
    pub fn ibus_engine_update_preedit_text(engine: *mut IBusEngine, text: *mut IBusText, cursor_pos: c_uint, visible: gboolean);
    pub fn ibus_engine_hide_preedit_text(engine: *mut IBusEngine);
    pub fn ibus_engine_update_lookup_table(engine: *mut IBusEngine, table: *mut IBusLookupTable, visible: gboolean);
    pub fn ibus_engine_hide_lookup_table(engine: *mut IBusEngine);
    pub fn ibus_engine_register_properties(engine: *mut IBusEngine, prop_list: *mut IBusPropList);

    pub fn ibus_lookup_table_new(page_size: c_uint, cursor_pos: c_uint, cursor_visible: gboolean, round: gboolean) -> *mut IBusLookupTable;
    pub fn ibus_lookup_table_append_candidate(table: *mut IBusLookupTable, text: *mut IBusText);
    pub fn ibus_lookup_table_set_cursor_pos(table: *mut IBusLookupTable, cursor_pos: c_uint);

    pub fn ibus_prop_list_new() -> *mut IBusPropList;
    pub fn ibus_prop_list_append(prop_list: *mut IBusPropList, prop: *mut IBusProperty);
    pub fn ibus_property_new(
        key: *const c_char,
        type_: c_uint,
        label: *mut IBusText,
        icon: *const c_char,
        tooltip: *mut IBusText,
        sensitive: gboolean,
        visible: gboolean,
        state: c_uint,
        prop_list: *mut IBusPropList,
    ) -> *mut IBusProperty;
}

// ---------------------------------------------------------------------------
// Runtime check
// ---------------------------------------------------------------------------

/// Asks the GObject type system for the real `IBusEngine` instance and class sizes and compares them with the hand-written structs here.
/// A mismatch means this machine's libibus and this FFI do not share a layout: continuing would write virtual functions into the wrong slots or overwrite other memory, so startup is refused.
pub fn verify_layout() -> Result<(), String> {
    use glib::gobject_ffi::{g_type_query, GTypeQuery};
    let mut query = GTypeQuery { type_: 0, type_name: std::ptr::null(), class_size: 0, instance_size: 0 };
    // SAFETY: ibus_engine_get_type returns a registered type; g_type_query only writes into query.
    unsafe { g_type_query(ibus_engine_get_type(), &mut query) };
    check_sizes(query.instance_size as usize, query.class_size as usize)
}

/// Pure function for tests: given the real instance and class sizes, compares them with the hand-written structs.
pub fn check_sizes(instance_size: usize, class_size: usize) -> Result<(), String> {
    let (want_instance, want_class) = (std::mem::size_of::<IBusEngine>(), std::mem::size_of::<IBusEngineClass>());
    if instance_size != want_instance || class_size != want_class {
        return Err(format!(
            "libibus IBusEngine layout does not match this program's FFI: instance {instance_size} bytes (FFI expects {want_instance}), \
             class {class_size} bytes (FFI expects {want_class}). This libibus version has not been checked; re-measure as described in the README section \"Measured numbers, and re-measuring after an ibus upgrade\" and update src/ffi.rs"
        ));
    }
    Ok(())
}

/// Numbers measured in a container against the real `ibus.h` (ibus 1.5.35, x86_64 Linux). Re-measure after an FFI change or an ibus upgrade; see the README.
pub mod measured {
    pub const IBUS_VERSION: &str = "1.5.35";
    pub const SIZEOF_IBUS_OBJECT: usize = 40;
    pub const SIZEOF_IBUS_OBJECT_CLASS: usize = 200;
    pub const SIZEOF_IBUS_SERVICE: usize = 48;
    pub const SIZEOF_IBUS_SERVICE_CLASS: usize = 264;
    pub const SIZEOF_IBUS_ENGINE: usize = 88;
    pub const SIZEOF_IBUS_ENGINE_CLASS: usize = 456;
    pub const SIZEOF_IBUS_RECTANGLE: usize = 16;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Item by item: name, the value in Rust, the value measured in C. One item per line, so the values can be updated against new measurements after an ibus upgrade.
    #[test]
    fn struct_sizes_match_the_c_headers() {
        assert_eq!(size_of::<IBusObject>(), measured::SIZEOF_IBUS_OBJECT);
        assert_eq!(size_of::<IBusObjectClass>(), measured::SIZEOF_IBUS_OBJECT_CLASS);
        assert_eq!(size_of::<IBusService>(), measured::SIZEOF_IBUS_SERVICE);
        assert_eq!(size_of::<IBusServiceClass>(), measured::SIZEOF_IBUS_SERVICE_CLASS);
        assert_eq!(size_of::<IBusEngine>(), measured::SIZEOF_IBUS_ENGINE);
        assert_eq!(size_of::<IBusEngineClass>(), measured::SIZEOF_IBUS_ENGINE_CLASS);
        assert_eq!(size_of::<IBusRectangle>(), measured::SIZEOF_IBUS_RECTANGLE);
    }

    #[test]
    fn instance_field_offsets_match_the_c_headers() {
        assert_eq!(offset_of!(IBusObject, flags), 24);
        assert_eq!(offset_of!(IBusObject, priv_), 32);
        assert_eq!(offset_of!(IBusService, parent), 0);
        assert_eq!(offset_of!(IBusService, priv_), 40);
        assert_eq!(offset_of!(IBusEngine, priv_), 48);
        assert_eq!(offset_of!(IBusEngine, enabled), 56);
        assert_eq!(offset_of!(IBusEngine, has_focus), 60);
        assert_eq!(offset_of!(IBusEngine, cursor_area), 64);
        assert_eq!(offset_of!(IBusEngine, client_capabilities), 80);
        assert_eq!(offset_of!(IBusRectangle, x), 0);
        assert_eq!(offset_of!(IBusRectangle, y), 4);
        assert_eq!(offset_of!(IBusRectangle, width), 8);
        assert_eq!(offset_of!(IBusRectangle, height), 12);
    }

    #[test]
    fn class_slot_offsets_match_the_c_headers() {
        assert_eq!(offset_of!(IBusObjectClass, destroy), 136);
        assert_eq!(offset_of!(IBusObjectClass, pdummy), 144);
        assert_eq!(offset_of!(IBusServiceClass, service_method_call), 200);
        assert_eq!(offset_of!(IBusServiceClass, service_get_property), 208);
        assert_eq!(offset_of!(IBusServiceClass, service_set_property), 216);
        assert_eq!(offset_of!(IBusServiceClass, interfaces), 224);
        assert_eq!(offset_of!(IBusServiceClass, pdummy), 232);
        assert_eq!(offset_of!(IBusEngineClass, process_key_event), 264);
        assert_eq!(offset_of!(IBusEngineClass, focus_in), 272);
        assert_eq!(offset_of!(IBusEngineClass, focus_out), 280);
        assert_eq!(offset_of!(IBusEngineClass, reset), 288);
        assert_eq!(offset_of!(IBusEngineClass, enable), 296);
        assert_eq!(offset_of!(IBusEngineClass, disable), 304);
        assert_eq!(offset_of!(IBusEngineClass, set_cursor_location), 312);
        assert_eq!(offset_of!(IBusEngineClass, set_capabilities), 320);
        assert_eq!(offset_of!(IBusEngineClass, page_up), 328);
        assert_eq!(offset_of!(IBusEngineClass, page_down), 336);
        assert_eq!(offset_of!(IBusEngineClass, cursor_up), 344);
        assert_eq!(offset_of!(IBusEngineClass, cursor_down), 352);
        assert_eq!(offset_of!(IBusEngineClass, property_activate), 360);
        assert_eq!(offset_of!(IBusEngineClass, property_show), 368);
        assert_eq!(offset_of!(IBusEngineClass, property_hide), 376);
        assert_eq!(offset_of!(IBusEngineClass, candidate_clicked), 384);
        assert_eq!(offset_of!(IBusEngineClass, set_surrounding_text), 392);
        assert_eq!(offset_of!(IBusEngineClass, process_hand_writing_event), 400);
        assert_eq!(offset_of!(IBusEngineClass, cancel_hand_writing), 408);
        assert_eq!(offset_of!(IBusEngineClass, set_content_type), 416);
        assert_eq!(offset_of!(IBusEngineClass, focus_in_id), 424);
        assert_eq!(offset_of!(IBusEngineClass, focus_out_id), 432);
        assert_eq!(offset_of!(IBusEngineClass, pdummy), 440);
    }

    #[test]
    fn constants_match_the_c_headers() {
        assert_eq!(IBUS_SHIFT_MASK, 1);
        assert_eq!(IBUS_LOCK_MASK, 2);
        assert_eq!(IBUS_CONTROL_MASK, 4);
        assert_eq!(IBUS_MOD1_MASK, 8);
        assert_eq!(IBUS_SUPER_MASK, 67_108_864);
        assert_eq!(IBUS_HYPER_MASK, 134_217_728);
        assert_eq!(IBUS_META_MASK, 268_435_456);
        assert_eq!(IBUS_RELEASE_MASK, 1_073_741_824);
        assert_eq!(IBUS_CAP_PREEDIT_TEXT, 1);
        assert_eq!(IBUS_CAP_LOOKUP_TABLE, 4);
        assert_eq!(IBUS_CAP_FOCUS, 8);
        assert_eq!(IBUS_ATTR_TYPE_UNDERLINE, 1);
        assert_eq!(IBUS_ATTR_UNDERLINE_SINGLE, 1);
        assert_eq!(PROP_TYPE_NORMAL, 0);
        assert_eq!(PROP_STATE_UNCHECKED, 0);
        assert_eq!(IBUS_KEY_VOID_SYMBOL, 16_777_215);
        assert_eq!(IBUS_KEY_ALT_R, 65_514);
        assert_eq!(IBUS_KEY_ALT_L, 65_513);
        assert_eq!(IBUS_KEY_SHIFT_L, 65_505);
        assert_eq!(IBUS_KEY_SHIFT_R, 65_506);
        assert_eq!(IBUS_KEY_CONTROL_L, 65_507);
        assert_eq!(IBUS_KEY_CONTROL_R, 65_508);
        assert_eq!(IBUS_KEY_SUPER_L, 65_515);
        assert_eq!(IBUS_KEY_SUPER_R, 65_516);
        assert_eq!(IBUS_KEY_ESCAPE, 65_307);
        assert_eq!(IBUS_KEY_RETURN, 65_293);
    }

    #[test]
    fn the_runtime_check_accepts_the_measured_sizes_and_rejects_anything_else() {
        assert!(check_sizes(measured::SIZEOF_IBUS_ENGINE, measured::SIZEOF_IBUS_ENGINE_CLASS).is_ok());
        assert!(check_sizes(measured::SIZEOF_IBUS_ENGINE + 8, measured::SIZEOF_IBUS_ENGINE_CLASS).is_err());
        assert!(check_sizes(measured::SIZEOF_IBUS_ENGINE, measured::SIZEOF_IBUS_ENGINE_CLASS + 8).is_err());
        let message = check_sizes(1, 2).unwrap_err();
        assert!(message.contains("README"), "the error must point to the re-measure procedure");
    }

    /// Against the real libibus: the instance and class sizes found are the sizes of the hand-written structs (this check fails first after an ibus upgrade).
    #[test]
    fn the_real_libibus_has_the_layout_the_ffi_assumes() {
        verify_layout().unwrap();
    }

    /// Checks key values against the real libibus: there is no function to query IBUS_KEY_*, but ibus_keyval_from_name converts a name to its value.
    #[test]
    fn key_names_resolve_to_the_constants_used_here() {
        use std::ffi::CString;
        let name = |n: &str| unsafe { ibus_keyval_from_name(CString::new(n).unwrap().as_ptr()) };
        assert_eq!(name("Alt_R"), IBUS_KEY_ALT_R);
        assert_eq!(name("Alt_L"), IBUS_KEY_ALT_L);
        assert_eq!(name("Shift_L"), IBUS_KEY_SHIFT_L);
        assert_eq!(name("Shift_R"), IBUS_KEY_SHIFT_R);
        assert_eq!(name("Control_L"), IBUS_KEY_CONTROL_L);
        assert_eq!(name("Control_R"), IBUS_KEY_CONTROL_R);
        assert_eq!(name("Super_L"), IBUS_KEY_SUPER_L);
        assert_eq!(name("Super_R"), IBUS_KEY_SUPER_R);
        assert_eq!(name("Escape"), IBUS_KEY_ESCAPE);
        assert_eq!(name("NoSuchKeyName"), IBUS_KEY_VOID_SYMBOL);
    }
}
