//! The Gateway address on macOS.
//!
//! The IMK server is started by the system, not from a shell, so it sees no `PINSHUO_GATEWAY_ADDR` unless it was set with `launchctl setenv`.
//! The setup script writes the address to `gateway-addr` in the config directory (`$XDG_CONFIG_HOME/pinshuo`, or `~/.config/pinshuo`, decision 0074 item 8),
//! as the Windows setup script does for the TSF proxy. When neither is there, the frontend uses the address the setup script publishes by default.

use pinshuo_frontend_core::address::{parse_gateway_address, GatewayAddress, GATEWAY_ADDR_ENV};

/// The address `deploy/pinshuo-install.sh` publishes on macOS, as on Windows (decision 0055): loopback only.
pub const DEFAULT_GATEWAY_ADDR: &str = "127.0.0.1:50151";

/// Name of the file in the config directory that holds the address on its first line.
pub const ADDRESS_FILE: &str = "gateway-addr";

/// Where the address came from, for the startup log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressSource {
    Environment,
    File,
    Default,
}

/// Picks the raw address: the environment variable, then the file's first line, then the default. Empty values do not count.
/// `env` is the value of `PINSHUO_GATEWAY_ADDR`, `file` the whole content of `gateway-addr` (both `None` when absent).
pub fn pick_raw_address(env: Option<&str>, file: Option<&str>) -> (String, AddressSource) {
    if let Some(value) = env.map(str::trim).filter(|v| !v.is_empty()) {
        return (value.to_string(), AddressSource::Environment);
    }
    if let Some(line) = file
        .and_then(|text| text.lines().next())
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        return (line.to_string(), AddressSource::File);
    }
    (DEFAULT_GATEWAY_ADDR.to_string(), AddressSource::Default)
}

/// Resolves the address from the process environment and the config directory. An invalid value is an error and never falls back silently (ADR 0002).
pub fn resolve() -> Result<(GatewayAddress, AddressSource), String> {
    let env = std::env::var(GATEWAY_ADDR_ENV).ok();
    let file = pinshuo_frontend_core::config_files::read_config_file(ADDRESS_FILE);
    let (raw, source) = pick_raw_address(env.as_deref(), file.as_deref());
    parse_gateway_address(Some(&raw)).map(|address| (address, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_wins() {
        assert_eq!(
            pick_raw_address(Some("127.0.0.1:7001"), Some("127.0.0.1:7002\n")),
            ("127.0.0.1:7001".into(), AddressSource::Environment)
        );
    }

    #[test]
    fn file_first_line_when_no_environment() {
        assert_eq!(
            pick_raw_address(None, Some("127.0.0.1:7002\r\nignored\n")),
            ("127.0.0.1:7002".into(), AddressSource::File)
        );
        assert_eq!(
            pick_raw_address(Some("  "), Some("unix:/tmp/g.sock")),
            ("unix:/tmp/g.sock".into(), AddressSource::File)
        );
    }

    #[test]
    fn default_when_nothing_usable() {
        assert_eq!(
            pick_raw_address(None, None),
            (DEFAULT_GATEWAY_ADDR.into(), AddressSource::Default)
        );
        assert_eq!(
            pick_raw_address(Some(""), Some("\nsecond line")),
            (DEFAULT_GATEWAY_ADDR.into(), AddressSource::Default)
        );
    }

    #[test]
    fn default_is_a_valid_address() {
        assert!(parse_gateway_address(Some(DEFAULT_GATEWAY_ADDR)).is_ok());
    }
}
