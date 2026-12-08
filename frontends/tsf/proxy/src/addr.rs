//! Gateway 地址:`PINSHUO_GATEWAY_ADDR` 的解析,和配置文件 `gateway-addr` 的读取。
//! 对应 C++ 的 gateway-address.cpp 与 config-files.cpp。

pub const GATEWAY_ADDR_ENV: &str = "PINSHUO_GATEWAY_ADDR";

/// 合法的 Gateway 地址:`unix:/绝对路径` 或 `127.0.0.1:端口`,其他写法一律报错,不回退到默认地址。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayAddress {
    pub target: String,
}

const UNIX_PREFIX: &str = "unix:";
const LOOPBACK_PREFIX: &str = "127.0.0.1:";
// sockaddr_un.sun_path 为 108 字节,含结尾的 NUL。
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

/// `raw` 是环境变量的值(或配置文件首行),没有时为 `None`。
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

/// 配置目录:Windows 是 `%APPDATA%\pinshuo`,其他平台是 `$XDG_CONFIG_HOME/pinshuo` 或 `$HOME/.config/pinshuo`。
/// 取不到时返回 `None`。`get` 注入环境变量读取,方便测试。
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

/// 环境变量优先;没有就读配置文件 `gateway-addr` 的第一行。两处都没有时是 `None`。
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

/// 解析最终的 Gateway 地址:环境变量,没有就配置文件;都没有或不合法则报错。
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

        // 环境变量优先
        let g = env(&[(GATEWAY_ADDR_ENV, "127.0.0.1:7002"), (key, &dir_s)]);
        assert_eq!(resolve_gateway_address(&g).unwrap().target, "127.0.0.1:7002");
        // 没有环境变量:读配置文件第一行(去掉换行)
        let g = env(&[(key, &dir_s)]);
        assert_eq!(resolve_gateway_address(&g).unwrap().target, "127.0.0.1:7001");
        // 配置文件不存在:明确报错,不用默认地址
        let g = env(&[(key, &dir.join("nope").to_string_lossy())]);
        assert!(resolve_gateway_address(&g).is_err());
        // 什么都没有
        assert!(resolve_gateway_address(&env(&[])).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
