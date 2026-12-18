//! Gateway address: parsing of `PINSHUO_GATEWAY_ADDR` and reading of the config file `gateway-addr`.
//! Corresponds to the C++ gateway-address.cpp and config-files.cpp.

pub const GATEWAY_ADDR_ENV: &str = "PINSHUO_GATEWAY_ADDR";

/// A valid Gateway address: `unix:/absolute path` or `127.0.0.1:port`; any other form is an error, and it does not fall back to the default address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayAddress {
    pub target: String,
}

const UNIX_PREFIX: &str = "unix:";
const LOOPBACK_PREFIX: &str = "127.0.0.1:";
// sockaddr_un.sun_path is 108 bytes, including the trailing NUL.
const MAX_UNIX_PATH: usize = 107;

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u32 = text.parse().ok()?;
    if (1..=65535).contains(&v) {
        Some(v as u16)
    } else {
        None
    }
}

/// `raw` is the environment variable's value (or the config file's first line); `None` if absent.
pub fn parse_gateway_address(raw: Option<&str>) -> Result<GatewayAddress, String> {
    let expected = "expected unix:/absolute/socket/path or 127.0.0.1:port";
    let value = match raw {
        Some(v) if !v.is_empty() => v,
        _ => return Err(format!("{GATEWAY_ADDR_ENV} is not set or empty; {expected}")),
    };
    let invalid = || format!("{GATEWAY_ADDR_ENV}='{value}' is invalid; {expected}");
    if let Some(path) = value.strip_prefix(UNIX_PREFIX) {
        if path.is_empty() || !path.starts_with('/') || path.len() > MAX_UNIX_PATH {
            return Err(invalid());
        }
        return Ok(GatewayAddress { target: value.to_string() });
    }
    if let Some(port) = value.strip_prefix(LOOPBACK_PREFIX) {
        return match parse_port(port) {
            Some(_) => Ok(GatewayAddress { target: value.to_string() }),
            None => Err(invalid()),
        };
    }
    Err(invalid())
}

/// Config directory: on Windows `%APPDATA%\pinshuo`, on other platforms `$XDG_CONFIG_HOME/pinshuo` or `$HOME/.config/pinshuo`.
/// Returns `None` if it cannot be determined. `get` injects the environment variable reader, for testing.
pub fn config_directory(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let non_empty = |name: &str| get(name).filter(|v| !v.is_empty());
    if cfg!(windows) {
        return non_empty("APPDATA").map(|d| format!("{d}\\pinshuo"));
    }
    if let Some(xdg) = non_empty("XDG_CONFIG_HOME") {
        return Some(format!("{xdg}/pinshuo"));
    }
    non_empty("HOME").map(|h| format!("{h}/.config/pinshuo"))
}

/// The environment variable takes precedence; otherwise read the first line of the config file `gateway-addr`. `None` if neither is present.
pub fn raw_gateway_address(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(v) = get(GATEWAY_ADDR_ENV).filter(|v| !v.is_empty()) {
        return Some(v);
    }
    let dir = config_directory(get)?;
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let bytes = std::fs::read(format!("{dir}{sep}gateway-addr")).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.split(['\r', '\n']).next().unwrap_or("").to_string())
}

/// Resolves the final Gateway address: the environment variable, otherwise the config file; if neither is present or the value is invalid, return an error.
pub fn resolve_gateway_address(get: &dyn Fn(&str) -> Option<String>) -> Result<GatewayAddress, String> {
    let raw = raw_gateway_address(get);
    parse_gateway_address(raw.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn accepts_only_the_two_documented_forms() {
        assert_eq!(parse_gateway_address(Some("127.0.0.1:50051")).unwrap().target, "127.0.0.1:50051");
        assert_eq!(parse_gateway_address(Some("unix:/run/pinshuo.sock")).unwrap().target, "unix:/run/pinshuo.sock");
        for bad in ["", "localhost:50051", "127.0.0.1:0", "127.0.0.1:65536", "127.0.0.1:", "127.0.0.1:12a", "unix:relative", "unix:", "0.0.0.0:1"] {
            assert!(parse_gateway_address(Some(bad)).is_err(), "{bad:?} must be rejected");
        }
        assert!(parse_gateway_address(None).unwrap_err().contains("not set"));
        let long = format!("unix:/{}", "a".repeat(110));
        assert!(parse_gateway_address(Some(&long)).is_err());
    }

    #[test]
    fn environment_wins_and_missing_everywhere_is_an_error() {
        let dir = std::env::temp_dir().join(format!("pinshuo-proxy-addr-{}", std::process::id()));
        let cfg = dir.join("pinshuo");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("gateway-addr"), "127.0.0.1:7001\r\nignored\n").unwrap();
        let dir_s = dir.to_string_lossy().to_string();
        let key = if cfg!(windows) { "APPDATA" } else { "XDG_CONFIG_HOME" };

        // Environment variable takes precedence
        let g = env(&[(GATEWAY_ADDR_ENV, "127.0.0.1:7002"), (key, &dir_s)]);
        assert_eq!(resolve_gateway_address(&g).unwrap().target, "127.0.0.1:7002");
        // No environment variable: read the first line of the config file (strip the newline)
        let g = env(&[(key, &dir_s)]);
        assert_eq!(resolve_gateway_address(&g).unwrap().target, "127.0.0.1:7001");
        // Config file does not exist: report an error explicitly, do not use the default address
        let g = env(&[(key, &dir.join("nope").to_string_lossy())]);
        assert!(resolve_gateway_address(&g).is_err());
        // Nothing at all
        assert!(resolve_gateway_address(&env(&[])).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
