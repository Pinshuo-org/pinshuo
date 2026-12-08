//! `PINSHUO_GATEWAY_ADDR`:前端连接 Gateway 的唯一配置入口。对应 C++ 的 `gateway-address.*`。
//!
//! 只接受两种写法:`unix:/绝对路径`(Unix socket)和 `127.0.0.1:端口`(回环 TCP)。其他写法一律报错,
//! 不静默回退到别的地址或传输(决策 0002 的阻塞条件)。

pub const GATEWAY_ADDR_ENV: &str = "PINSHUO_GATEWAY_ADDR";

const UNIX_PREFIX: &str = "unix:";
const LOOPBACK_PREFIX: &str = "127.0.0.1:";
/// `sockaddr_un.sun_path` 为 108 字节,含结尾的 NUL。
const MAX_UNIX_PATH_LENGTH: usize = 107;

const EXPECTED: &str = "expected unix:/absolute/socket/path or 127.0.0.1:port";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayAddress {
    /// gRPC 目标,和环境变量同形:`unix:/path` 或 `127.0.0.1:port`。
    pub target: String,
}

impl GatewayAddress {
    /// 读环境变量 `PINSHUO_GATEWAY_ADDR` 并解析。不是合法 UTF-8 的值按无效处理。
    pub fn from_env() -> Result<Self, String> {
        match std::env::var(GATEWAY_ADDR_ENV) {
            Ok(value) => parse_gateway_address(Some(&value)),
            Err(std::env::VarError::NotPresent) => parse_gateway_address(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(format!("{GATEWAY_ADDR_ENV} is not valid UTF-8; {EXPECTED}"))
            }
        }
    }
}

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u32 = text.parse().ok()?;
    if (1..=65535).contains(&value) {
        Some(value as u16)
    } else {
        None
    }
}

/// `raw` 是 `PINSHUO_GATEWAY_ADDR` 的值,未设置时为 `None`。合法返回地址;
/// 否则返回一句说明(只含配置内容,不含识别文字)。
pub fn parse_gateway_address(raw: Option<&str>) -> Result<GatewayAddress, String> {
    let value = match raw {
        Some(v) if !v.is_empty() => v,
        _ => {
            return Err(format!(
                "{GATEWAY_ADDR_ENV} is not set or empty; {EXPECTED}"
            ))
        }
    };
    let invalid = || format!("{GATEWAY_ADDR_ENV}='{value}' is invalid; {EXPECTED}");

    if let Some(path) = value.strip_prefix(UNIX_PREFIX) {
        if !path.starts_with('/') || path.len() > MAX_UNIX_PATH_LENGTH {
            return Err(invalid());
        }
        return Ok(GatewayAddress {
            target: value.to_string(),
        });
    }
    if let Some(port) = value.strip_prefix(LOOPBACK_PREFIX) {
        if parse_port(port).is_none() {
            return Err(invalid());
        }
        return Ok(GatewayAddress {
            target: value.to_string(),
        });
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(raw: &str) -> String {
        parse_gateway_address(Some(raw)).unwrap().target
    }

    fn err(raw: Option<&str>) -> String {
        parse_gateway_address(raw).unwrap_err()
    }

    #[test]
    fn accepts_an_absolute_unix_socket_path() {
        assert_eq!(
            ok("unix:/run/user/1000/pinshuo.sock"),
            "unix:/run/user/1000/pinshuo.sock"
        );
    }

    #[test]
    fn accepts_the_loopback_with_a_port_in_range() {
        assert_eq!(ok("127.0.0.1:50051"), "127.0.0.1:50051");
        assert_eq!(ok("127.0.0.1:1"), "127.0.0.1:1");
        assert_eq!(ok("127.0.0.1:65535"), "127.0.0.1:65535");
    }

    #[test]
    fn unix_path_length_is_limited_to_what_sockaddr_un_holds() {
        let longest = format!("unix:/{}", "a".repeat(106)); // 路径 107 字节
        assert_eq!(ok(&longest), longest);
        let too_long = format!("unix:/{}", "a".repeat(107)); // 路径 108 字节
        assert!(err(Some(&too_long)).contains("is invalid"));
    }

    #[test]
    fn rejects_relative_and_empty_unix_paths() {
        for bad in ["unix:", "unix:relative/path", "unix:./x.sock"] {
            assert!(err(Some(bad)).contains("is invalid"), "{bad}");
        }
    }

    #[test]
    fn rejects_every_other_form_without_falling_back() {
        for bad in [
            "localhost:50051",
            "0.0.0.0:50051",
            "127.0.0.1",
            "127.0.0.1:",
            "127.0.0.1:0",
            "127.0.0.1:65536",
            "127.0.0.1:99999",
            "127.0.0.1:123456",
            "127.0.0.1:80a",
            "127.0.0.1:-1",
            "127.0.0.1: 80",
            "http://127.0.0.1:50051",
            "[::1]:50051",
            "UNIX:/x",
        ] {
            let message = err(Some(bad));
            assert!(
                message.contains(&format!("{GATEWAY_ADDR_ENV}='{bad}' is invalid")),
                "{bad}: {message}"
            );
        }
    }

    #[test]
    fn unset_and_empty_have_their_own_message() {
        for raw in [None, Some("")] {
            assert_eq!(
                err(raw),
                "PINSHUO_GATEWAY_ADDR is not set or empty; expected unix:/absolute/socket/path or 127.0.0.1:port"
            );
        }
    }

    #[test]
    fn the_invalid_message_quotes_the_value_and_the_expectation() {
        assert_eq!(
            err(Some("localhost:50051")),
            "PINSHUO_GATEWAY_ADDR='localhost:50051' is invalid; expected unix:/absolute/socket/path or 127.0.0.1:port"
        );
    }
}
