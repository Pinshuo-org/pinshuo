//! IBus 引擎进程 `ibus-engine-pinshuo`(决策 0004、0020)。
//!
//! 用法:`ibus-engine-pinshuo --engine pinshuo|pinshuo-voice [--ibus]`
//! - `--ibus`  由 `ibus-daemon` 按组件文件的 `<exec>` 启动(安装后的方式):只请求总线名,组件已由守护进程读过。
//! - 不带     自己向守护进程注册组件(开发时手动运行)。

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

    // 没有 Gateway 地址的前端要明确报错,不用默认地址凑合运行(与 fcitx5 插件一致)。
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
        // 能力未知不是启动失败:输入照常进行,按键时再经 Gateway 判断。
        log_warn(&format!("pinshuo: gateway capabilities unknown: {error}"));
    }
    // 常驻读 Gateway 状态,转给界面辅助进程的托盘。Gateway 此刻连不上也没关系:监视会报"连不上"并重连。
    StatusWatcher::start_shared("ibus");
    engine::configure(Config { with_pinyin, client });

    // SAFETY: 以下是 libibus 的初始化和注册,都在主线程上,参数是有效的 C 字符串。
    unsafe {
        ffi::ibus_init();
        // 手写 FFI 的运行时核对:libibus 的 IBusEngine 布局和这里不一致就不启动(见 ffi.rs)。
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
        // 守护进程断开(退出、重启)时引擎也退出,由守护进程按需重新拉起。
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
