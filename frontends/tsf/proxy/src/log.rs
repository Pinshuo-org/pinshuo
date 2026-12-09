//! 日志:只写方法名、状态码、错误码一类的短说明,不含拼音和候选。

pub fn line(level: &str, message: &str) {
    let text = format!("pinshuo-proxy: {level}: {message}\n");
    eprint!("{text}");
    // 代理由 DLL 在后台拉起,没有控制台:设了 PINSHUO_PROXY_LOG 就把日志追加到这个文件(排查用)。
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
        // SAFETY: bytes 以 NUL 结尾,调用期间有效。
        unsafe { OutputDebugStringA(PCSTR(bytes.as_ptr())) };
    }
}

pub fn info(message: &str) {
    line("info", message);
}

pub fn warn(message: &str) {
    line("warn", message);
}
