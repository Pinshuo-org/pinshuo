//! Temporary override of the voice suffix.
//!
//! The floating toolbar (UI helper process) has a "tail" button that temporarily turns the voice commit suffix on or off, without changing the default in settings
//! (`voice-suffix-enabled`). The toolbar and the frontend are two processes that do not share memory, so the override value lives in a small file in the runtime directory:
//! `$XDG_RUNTIME_DIR/pinshuo/voice-suffix-override`, containing `on` or `off`. The runtime directory is a memory filesystem, cleared on logout or reboot, which is what makes it "temporary".
//! No file (or unrecognized contents) means no override; the default in settings applies.
//!
//! The frontend reads it before every final voice commit; a click on the toolbar writes it. If the result equals the default, the file is deleted directly, returning to "follow settings".
//! Windows has no such runtime directory and no voice frontend, so there is no path here, and the toolbar button writes nothing there.

use std::path::{Path, PathBuf};

use crate::ConfigError;

/// The name of the override file.
pub const OVERRIDE_FILE: &str = "voice-suffix-override";

/// Computes the override file path from the given `XDG_RUNTIME_DIR` (for tests). Returns `None` if the variable is empty or on Windows.
pub fn override_path_from(xdg_runtime_dir: Option<&str>) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    xdg_runtime_dir
        .filter(|v| !v.is_empty())
        .map(|dir| PathBuf::from(dir).join("pinshuo").join(OVERRIDE_FILE))
}

/// The override file path, reading the process environment (`XDG_RUNTIME_DIR`).
pub fn override_path() -> Option<PathBuf> {
    override_path_from(std::env::var("XDG_RUNTIME_DIR").ok().as_deref())
}

/// Reads the override value: `on` is `Some(true)`, `off` is `Some(false)` (case and whitespace ignored),
/// anything else (no file, unreadable, unrecognized) is `None`, meaning no override. Reading is lenient, matching the frontend's rules for reading settings.
pub fn read_override(path: Option<&Path>) -> Option<bool> {
    let text = std::fs::read_to_string(path?).ok()?;
    match text.trim().to_ascii_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Whether the suffix is on right now: uses the override value if there is one, otherwise the default in settings.
pub fn effective(setting_on: bool, overridden: Option<bool>) -> bool {
    overridden.unwrap_or(setting_on)
}

/// Whether the current program is on the suffix blocklist. `list` is the value of the setting `voice-suffix-blacklist` (comma-separated),
/// `program` is the program identifier reported by the input method framework (Wayland's app_id, X11's WM_CLASS); entries are compared whole, case-insensitively.
/// GTK programs connected through the ibus frontend carry a prefix such as `gtk3-im:` or `gtk4-im:` (e.g. `gtk3-im:qq`); it is stripped before comparing,
/// so an entry of `qq` matches both forms. An empty blocklist or an unavailable program identifier returns `false` (the suffix is appended as usual).
pub fn blacklisted(list: &str, program: Option<&str>) -> bool {
    let Some(program) = program.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    let program = strip_im_prefix(program);
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .any(|item| strip_im_prefix(item).eq_ignore_ascii_case(program))
}

/// Strips a prefix of the form "client-module-name-im:", such as `gtk3-im:`; if the input is not of that shape it is returned unchanged.
fn strip_im_prefix(program: &str) -> &str {
    match program.split_once(':') {
        Some((head, rest)) if !rest.is_empty() && head.strip_suffix("-im").is_some_and(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric())) => rest,
        _ => program,
    }
}

/// Click on the toolbar: flips the current effective state and returns the state after flipping.
/// If the flipped state equals the default in settings, the override file is deleted (back to following settings); it is written only if it differs.
pub fn toggle(path: &Path, setting_on: bool) -> Result<bool, ConfigError> {
    let next = !effective(setting_on, read_override(Some(path)));
    set(path, setting_on, next)?;
    Ok(next)
}

/// Sets the effective state to `want`: if it equals the default, clears the override; if it differs, writes the override.
pub fn set(path: &Path, setting_on: bool, want: bool) -> Result<(), ConfigError> {
    if want == setting_on {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            }),
        };
    }
    crate::write_atomic(path, if want { "on\n" } else { "off\n" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pinshuo").join(OVERRIDE_FILE);
        (dir, path)
    }

    #[test]
    fn path_follows_the_runtime_dir_and_is_absent_without_it() {
        #[cfg(not(windows))]
        assert_eq!(
            override_path_from(Some("/run/user/1000")),
            Some(PathBuf::from("/run/user/1000/pinshuo/voice-suffix-override"))
        );
        assert_eq!(override_path_from(Some("")), None);
        assert_eq!(override_path_from(None), None);
    }

    #[test]
    fn read_is_lenient_and_only_on_off_count() {
        let (_d, p) = file();
        assert_eq!(read_override(Some(&p)), None, "no file");
        crate::write_atomic(&p, " ON \n").unwrap();
        assert_eq!(read_override(Some(&p)), Some(true));
        crate::write_atomic(&p, "off").unwrap();
        assert_eq!(read_override(Some(&p)), Some(false));
        crate::write_atomic(&p, "maybe\n").unwrap();
        assert_eq!(read_override(Some(&p)), None, "unrecognized means no override");
        assert_eq!(read_override(None), None);
    }

    #[test]
    fn override_wins_over_the_setting() {
        assert!(effective(false, Some(true)));
        assert!(!effective(true, Some(false)));
        assert!(effective(true, None));
        assert!(!effective(false, None));
    }

    #[test]
    fn toggle_writes_only_when_it_differs_from_the_setting() {
        let (_d, p) = file();
        // Default off: a click temporarily turns it on, another click returns to following settings (file deleted).
        assert!(toggle(&p, false).unwrap());
        assert_eq!(read_override(Some(&p)), Some(true));
        assert!(!toggle(&p, false).unwrap());
        assert!(!p.exists(), "equal to the default leaves no file");
        // Default on: a click temporarily turns it off, another click turns it back on.
        assert!(!toggle(&p, true).unwrap());
        assert_eq!(read_override(Some(&p)), Some(false));
        assert!(toggle(&p, true).unwrap());
        assert!(!p.exists());
    }

    #[test]
    fn setting_changed_underneath_does_not_leave_a_stale_override() {
        let (_d, p) = file();
        // Default off, temporarily on, then the user changes the default to on in settings: the effective state is still on, and another click turns it off (writes off).
        assert!(toggle(&p, false).unwrap());
        assert!(!toggle(&p, true).unwrap());
        assert_eq!(read_override(Some(&p)), Some(false));
    }

    #[test]
    fn blacklist_matches_whole_program_ids_ignoring_case() {
        assert!(blacklisted("qq", Some("QQ")));
        assert!(blacklisted(" Telegram , qq ", Some("qq")));
        assert!(!blacklisted("qq", Some("qqmusic")), "whole-string equality, not substring");
        assert!(!blacklisted("", Some("qq")), "blocklist is empty");
        assert!(!blacklisted("qq", None), "no program identifier means the suffix is appended as usual");
        assert!(!blacklisted("qq", Some("  ")));
        assert!(blacklisted("qq", Some("gtk3-im:qq")), "GTK programs through the ibus frontend carry the prefix");
        assert!(blacklisted("gtk3-im:qq", Some("qq")), "an entry with the prefix also works");
        assert!(!blacklisted("qq", Some("gtk3-im:qqmusic")));
        assert!(!blacklisted("qq", Some("foo:qq")), "only the -im: prefix is recognized");
        assert!(!blacklisted(",,", Some("")));
    }

    #[test]
    fn clearing_a_missing_override_is_fine() {
        let (_d, p) = file();
        set(&p, true, true).unwrap();
        assert!(!p.exists());
    }
}
