//! Logging: writes only short descriptions such as method names, status codes and error codes; no pinyin or candidates.

pub fn line(level: &str, message: &str) {
    let text = format!("pinshuo-proxy: {level}: {message}\n");
    eprint!("{text}");
    // The proxy is started by the DLL in the background and has no console: if PINSHUO_PROXY_LOG is set, logs are appended to this file (for troubleshooting).
    if let Some(path) = std::env::var_os("PINSHUO_PROXY_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(text.as_bytes());
        }
    }
    #[cfg(windows)]
    {
        use windows::core::PCSTR;
        use windows::Win32::System::Diagnostics::Debug::OutputDebugStringA;
        let mut bytes = text.into_bytes();
        bytes.push(0);
        // SAFETY: bytes ends with NUL, valid during the call.
        unsafe { OutputDebugStringA(PCSTR(bytes.as_ptr())) };
    }
}

pub fn info(message: &str) {
    line("info", message);
}

pub fn warn(message: &str) {
    line("warn", message);
}
