//! The binary itself: with no Gateway address it exits with an explicit error and does not use the default address.
use std::process::Command;

fn proxy() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pinshuo-proxy"));
    c.env_remove("PINSHUO_GATEWAY_ADDR").env_remove("PINSHUO_TSF_PIPE");
    c
}

fn empty_config_dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pinshuo-proxy-bin-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn no_gateway_address_is_a_clear_error() {
    let dir = empty_config_dir();
    let out = proxy().env("XDG_CONFIG_HOME", &dir).env("APPDATA", &dir).env("HOME", &dir).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("not started") && err.contains("PINSHUO_GATEWAY_ADDR"), "stderr: {err}");
}

#[test]
fn an_invalid_address_is_rejected_not_defaulted() {
    let out = proxy().env("PINSHUO_GATEWAY_ADDR", "localhost:50051").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("is invalid"), "stderr: {err}");
}

#[test]
fn a_unix_address_is_refused_with_an_explanation() {
    let out = proxy().env("PINSHUO_GATEWAY_ADDR", "unix:/run/pinshuo.sock").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("not supported"), "stderr: {err}");
}
