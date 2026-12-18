//! IBus engine process `ibus-engine-pinshuo` (decisions 0004, 0020).
//!
//! Usage: `ibus-engine-pinshuo --engine pinshuo|pinshuo-voice [--ibus]`
//! - `--ibus`  started by `ibus-daemon` from the component file's `<exec>` (the installed way): only requests the bus name; the daemon has already read the component.
//! - without it: registers the component with the daemon itself (manual run during development).

use std::ffi::CString;
use std::process::ExitCode;
use std::rc::Rc;

use glib::prelude::*;
use glib::translate::*;
use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection;
use pinshuo_frontend_core::status_watcher::StatusWatcher;
use pinshuo_ibus::engine::{self, Config, PinshuoEngine, CALL_TIMEOUT, CAPABILITY_TIMEOUT, SPEECH_CALL_TIMEOUT};
use pinshuo_ibus::ffi;
use pinshuo_ibus::host::log_warn;

fn cstr(s: &str) -> CString {
    CString::new(s).expect("no NUL in a literal")
}

fn main() -> ExitCode {
    let mut engine_name = "pinshuo".to_string();
    let mut launched_by_daemon = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ibus" => launched_by_daemon = true,
            "--engine" => {
                if let Some(name) = args.next() {
                    engine_name = name;
                }
            }
            _ => {}
        }
    }
    if engine_name != "pinshuo" && engine_name != "pinshuo-voice" {
        eprintln!("ibus-engine-pinshuo: unknown engine '{engine_name}'");
        return ExitCode::from(2);
    }
    let with_pinyin = engine_name == "pinshuo";

    // A frontend with no Gateway address must fail with a clear error rather than run on a default address (consistent with the fcitx5 plugin).
    let address = match GatewayAddress::from_env() {
        Ok(address) => address,
        Err(error) => {
            eprintln!("ibus-engine-pinshuo: not started: {error}");
            return ExitCode::from(1);
        }
    };
    let connection = match Connection::new(&address) {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("ibus-engine-pinshuo: not started: {error}");
            return ExitCode::from(1);
        }
    };
    let client = Rc::new(Client::new(connection, CALL_TIMEOUT, "ibus").with_speech_timeout(SPEECH_CALL_TIMEOUT));
    if let Err(error) = client.connection().get_capabilities(CAPABILITY_TIMEOUT) {
        // Unknown capabilities are not a startup failure: input continues, and the Gateway is asked when a key is pressed.
        log_warn(&format!("pinshuo: gateway capabilities unknown: {error}"));
    }
    // Keeps reading the Gateway status and forwards it to the UI helper's tray. It is fine if the Gateway is unreachable right now: the watcher reports "cannot connect" and reconnects.
    StatusWatcher::start_shared("ibus");
    engine::configure(Config { with_pinyin, client });

    // SAFETY: the following is libibus initialization and registration, all on the main thread; the arguments are valid C strings.
    unsafe {
        ffi::ibus_init();
        // Runtime check of the hand-written FFI: if libibus's IBusEngine layout does not match here, do not start (see ffi.rs).
        if let Err(message) = ffi::verify_layout() {
            eprintln!("ibus-engine-pinshuo: {message}");
            return ExitCode::from(1);
        }
        let bus = ffi::ibus_bus_new();
        if ffi::ibus_bus_is_connected(bus) == 0 {
            eprintln!("ibus-engine-pinshuo: not connected to the ibus daemon");
            return ExitCode::from(1);
        }
        let main_loop = glib::MainLoop::new(None, false);
        // When the daemon disconnects (exits or restarts), the engine exits too; the daemon starts it again when needed.
        let bus_object: glib::Object = from_glib_none(bus as *mut glib::gobject_ffi::GObject);
        let quit_loop = main_loop.clone();
        bus_object.connect_local("disconnected", false, move |_| {
            quit_loop.quit();
            None
        });
        let factory = ffi::ibus_factory_new(ffi::ibus_bus_get_connection(bus));
        ffi::ibus_factory_add_engine(factory, cstr(&engine_name).as_ptr(), PinshuoEngine::static_type().into_glib());
        let component_name = if with_pinyin { "org.pinshuo.IBus.Pinyin" } else { "org.pinshuo.IBus.Voice" };
        if launched_by_daemon {
            ffi::ibus_bus_request_name(bus, cstr(component_name).as_ptr(), 0);
        } else {
            let component = ffi::ibus_component_new(
                cstr(component_name).as_ptr(),
                cstr("Pinshuo").as_ptr(),
                cstr("0.1").as_ptr(),
                cstr("MIT").as_ptr(),
                cstr("pinshuo").as_ptr(),
                cstr("").as_ptr(),
                cstr("").as_ptr(),
                cstr("pinshuo").as_ptr(),
            );
            let desc = ffi::ibus_engine_desc_new(
                cstr(&engine_name).as_ptr(),
                cstr(if with_pinyin { "Pinshuo" } else { "Pinshuo Voice" }).as_ptr(),
                cstr(if with_pinyin { "Pinyin and voice input" } else { "Voice input only" }).as_ptr(),
                cstr("zh").as_ptr(),
                cstr("MIT").as_ptr(),
                cstr("pinshuo").as_ptr(),
                cstr("").as_ptr(),
                cstr("default").as_ptr(),
            );
            ffi::ibus_component_add_engine(component, desc);
            if ffi::ibus_bus_register_component(bus, component) == 0 {
                eprintln!("ibus-engine-pinshuo: register_component failed");
                return ExitCode::from(1);
            }
        }
        main_loop.run();
    }
    ExitCode::SUCCESS
}
