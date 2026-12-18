//! Where the config directory and vocabulary directory are. The rules match the frontend and the Gateway; if you change them here, update them too (see each function's notes).

use std::path::{Path, PathBuf};

/// Computes the config directory from the given environment variable values (for tests; does not touch the process environment).
/// Windows: `%APPDATA%\pinshuo` (roaming directory; matches where the TSF proxy and the UI helper process read).
/// Other platforms: `$XDG_CONFIG_HOME/pinshuo`, or `~/.config/pinshuo` if that is unset. Returns `None` when the required variables are all missing (or empty).
#[cfg(not(windows))]
pub fn config_dir_from(
    xdg_config_home: Option<&str>,
    home: Option<&str>,
    _app_data: Option<&str>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("pinshuo"));
    }
    home.filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".config").join("pinshuo"))
}

#[cfg(windows)]
pub fn config_dir_from(
    _xdg_config_home: Option<&str>,
    _home: Option<&str>,
    app_data: Option<&str>,
) -> Option<PathBuf> {
    app_data
        .filter(|v| !v.is_empty())
        .map(|dir| PathBuf::from(dir).join("pinshuo"))
}

/// The config directory; returns `None` when no usable directory exists in the environment.
pub fn config_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    config_dir_from(
        var("XDG_CONFIG_HOME").as_deref(),
        var("HOME").as_deref(),
        var("APPDATA").as_deref(),
    )
}

/// Computes the vocabulary directory from the given values (for tests).
///
/// 1. If `override_dir` (the command-line argument or the environment variable `PINSHUO_VOCABULARY_DIR`, which `deploy/pinshuo.sh` uses too) is non-empty, use it;
/// 2. Otherwise, the same default as the Gateway (`default_directory` in `gateway/src/vocabulary.rs`): `$XDG_DATA_HOME/pinshuo/vocabulary`,
///    or `~/.local/share/pinshuo/vocabulary` if that is unset; if it does not exist but the Taijie IME's `…/taijie-ime/vocabulary` does, use Taijie's
///    (the two IMEs share the vocabulary, so changing it also affects Taijie).
///
/// Windows has no default location (the Gateway only runs in a container), so it must be specified explicitly.
pub fn vocabulary_dir_from(
    override_dir: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
    is_dir: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return None;
    }
    let base = match xdg_data_home.filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.filter(|v| !v.is_empty())?).join(".local/share"),
    };
    let own = base.join("pinshuo/vocabulary");
    let taijie = base.join("taijie-ime/vocabulary");
    if !is_dir(&own) && is_dir(&taijie) {
        Some(taijie)
    } else {
        Some(own)
    }
}

/// The vocabulary directory, reading the process environment (`PINSHUO_VOCABULARY_DIR`, `XDG_DATA_HOME`, `HOME`).
pub fn vocabulary_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    vocabulary_dir_from(
        var("PINSHUO_VOCABULARY_DIR").as_deref(),
        var("XDG_DATA_HOME").as_deref(),
        var("HOME").as_deref(),
        &|p: &Path| p.is_dir(),
    )
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn config_dir_prefers_xdg_then_home() {
        assert_eq!(
            config_dir_from(Some("/x/cfg"), Some("/home/u"), None),
            Some(PathBuf::from("/x/cfg/pinshuo"))
        );
        assert_eq!(
            config_dir_from(None, Some("/home/u"), None),
            Some(PathBuf::from("/home/u/.config/pinshuo"))
        );
        assert_eq!(
            config_dir_from(Some(""), Some("/home/u"), None),
            Some(PathBuf::from("/home/u/.config/pinshuo"))
        );
        assert_eq!(config_dir_from(None, None, None), None);
        assert_eq!(config_dir_from(Some(""), Some(""), None), None);
    }

    #[test]
    fn vocabulary_dir_override_wins() {
        let none = |_: &Path| false;
        assert_eq!(
            vocabulary_dir_from(Some("/v"), Some("/d"), Some("/h"), &none),
            Some(PathBuf::from("/v"))
        );
        assert_eq!(
            vocabulary_dir_from(Some(""), Some("/d"), Some("/h"), &none),
            Some(PathBuf::from("/d/pinshuo/vocabulary"))
        );
    }

    #[test]
    fn vocabulary_dir_falls_back_to_home_and_to_taijie_like_the_gateway() {
        let none = |_: &Path| false;
        assert_eq!(
            vocabulary_dir_from(None, None, Some("/h"), &none),
            Some(PathBuf::from("/h/.local/share/pinshuo/vocabulary"))
        );
        assert_eq!(vocabulary_dir_from(None, None, None, &none), None);
        // Ours does not exist, Taijie's does: use Taijie's.
        let only_taijie = |p: &Path| p == Path::new("/d/taijie-ime/vocabulary");
        assert_eq!(
            vocabulary_dir_from(None, Some("/d"), None, &only_taijie),
            Some(PathBuf::from("/d/taijie-ime/vocabulary"))
        );
        // Ours exists: ignore Taijie's.
        let both = |_: &Path| true;
        assert_eq!(
            vocabulary_dir_from(None, Some("/d"), None, &both),
            Some(PathBuf::from("/d/pinshuo/vocabulary"))
        );
    }
}
