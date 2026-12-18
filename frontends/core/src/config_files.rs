//! The configuration directory and the individual settings files in it (`$XDG_CONFIG_HOME/pinshuo/`, or `~/.config/pinshuo/` when `XDG_CONFIG_HOME` is not set).
//! Reads and writes the same directory as `frontends/ui/src/settings.rs` in the UI helper process. Corresponds to the C++ `config-files.*`.

use std::path::PathBuf;

/// Computes the configuration directory from the given environment variable values (for tests; does not touch the process environment). The rules live in `pinshuo-config` (decision 0038 / ADR 0038) and are shared with the command line.
/// Windows: `%APPDATA%\pinshuo` (roaming directory, alongside other input methods' user settings). Other platforms: see the module description.
/// If none of the needed variables is set (or they are empty), returns `None`.
pub fn config_directory_from(
    xdg_config_home: Option<&str>,
    home: Option<&str>,
    app_data: Option<&str>,
) -> Option<PathBuf> {
    pinshuo_config::paths::config_dir_from(xdg_config_home, home, app_data)
}

/// The configuration directory; returns `None` if the environment has no usable directory.
pub fn config_directory() -> Option<PathBuf> {
    pinshuo_config::paths::config_dir()
}

/// Reads the whole content of one file in the configuration directory; returns `None` if there is no configuration directory, no such file, or the file cannot be read.
/// If the content is not valid UTF-8, invalid bytes are replaced with U+FFFD (settings files are text, so this does not fail).
pub fn read_config_file(name: &str) -> Option<String> {
    let bytes = std::fs::read(config_directory()?.join(name)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn xdg_config_home_wins_over_home() {
        assert_eq!(
            config_directory_from(Some("/x/cfg"), Some("/home/u"), None),
            Some(PathBuf::from("/x/cfg/pinshuo"))
        );
    }

    #[test]
    fn falls_back_to_home_dot_config() {
        assert_eq!(
            config_directory_from(None, Some("/home/u"), None),
            Some(PathBuf::from("/home/u/.config/pinshuo"))
        );
        assert_eq!(
            config_directory_from(Some(""), Some("/home/u"), None),
            Some(PathBuf::from("/home/u/.config/pinshuo"))
        );
    }

    #[test]
    fn no_directory_without_either_variable() {
        assert_eq!(config_directory_from(None, None, None), None);
        assert_eq!(config_directory_from(Some(""), Some(""), None), None);
    }
}
