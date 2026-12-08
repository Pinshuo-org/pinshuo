//! 日志:只写方法名、状态码、错误码一类的短说明,不含拼音和候选。

pub fn line(level: &str, message: &str) {
    let text = format!("pinshuo-proxy: {level}: {message}\n");
    eprint!("{text}");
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
