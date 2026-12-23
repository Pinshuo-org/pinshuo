//! Pinshuo for macOS: the InputMethodKit server (decision 0074). macOS starts it from `Pinshuo.app` when the user switches to Pinshuo.
//!
//! `pinshuo-macos` with no arguments runs the server. `--register [bundle]` registers and enables the input source for the current user (the
//! package's postinstall runs it in the user's session), `--disable` disables it, `--version` prints the version. On other systems the binary only
//! prints that it needs macOS, so `cargo build` of this workspace passes on Linux.

mod logger;

#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    mac::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    let _ = logger::FileLog::default_path;
    eprintln!("pinshuo-macos: this is the macOS input method; it runs on macOS only");
    std::process::ExitCode::from(2)
}
