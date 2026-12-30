//! `PINSHUO_GATEWAY_ADDR`: the single configuration entry point for the frontend's Gateway connection. Corresponds to the C++ `gateway-address.*`.
//!
//! Only two forms are accepted: `unix:/absolute/path` (Unix socket) and `ip:port`, where `ip` is `127.0.0.1` or a private IPv4 address
//! (decision 0086). Anything else, including host names and public addresses, is an error,
//! and never silently falls back to another address or transport (blocking condition of decision 0002 / ADR 0002).

use std::net::Ipv4Addr;

pub const GATEWAY_ADDR_ENV: &str = "PINSHUO_GATEWAY_ADDR";

const UNIX_PREFIX: &str = "unix:";
/// `sockaddr_un.sun_path` is 108 bytes, including the trailing NUL.
const MAX_UNIX_PATH_LENGTH: usize = 107;

const EXPECTED: &str = "expected unix:/absolute/socket/path, 127.0.0.1:port or a private IPv4 address:port";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayAddress {
    /// gRPC target, same form as the environment variable: `unix:/path` or `127.0.0.1:port`.
    pub target: String,
}

impl GatewayAddress {
    /// Reads the environment variable `PINSHUO_GATEWAY_ADDR` and parses it. A value that is not valid UTF-8 is treated as invalid.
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

/// `raw` is the value of `PINSHUO_GATEWAY_ADDR`, `None` when unset. Returns the address if valid;
/// otherwise returns a one-line explanation (contains only configuration content, no recognized text).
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
    if let Some((host, port)) = value.split_once(':') {
        let allowed = host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip == Ipv4Addr::LOCALHOST || ip.is_private());
        if !allowed || parse_port(port).is_none() {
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
    fn accepts_private_ipv4_and_rejects_public_or_named_hosts() {
        assert_eq!(ok("192.168.50.100:50151"), "192.168.50.100:50151");
        assert_eq!(ok("10.0.0.2:50151"), "10.0.0.2:50151");
        for bad in ["8.8.8.8:50151", "linux01:50151", "127.0.0.2:50151", "192.168.1.2:0", "192.168.1.2"] {
            assert!(err(Some(bad)).contains("is invalid"), "{bad}");
        }
    }

    #[test]
    fn unix_path_length_is_limited_to_what_sockaddr_un_holds() {
        let longest = format!("unix:/{}", "a".repeat(106)); // path is 107 bytes
        assert_eq!(ok(&longest), longest);
        let too_long = format!("unix:/{}", "a".repeat(107)); // path is 108 bytes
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
                "PINSHUO_GATEWAY_ADDR is not set or empty; expected unix:/absolute/socket/path, 127.0.0.1:port or a private IPv4 address:port"
            );
        }
    }

    #[test]
    fn the_invalid_message_quotes_the_value_and_the_expectation() {
        assert_eq!(
            err(Some("localhost:50051")),
            "PINSHUO_GATEWAY_ADDR='localhost:50051' is invalid; expected unix:/absolute/socket/path, 127.0.0.1:port or a private IPv4 address:port"
        );
    }
}
