//! 语音后缀的临时覆盖。
//!
//! 悬浮工具栏(界面辅助进程)上有一个"尾"钮,临时开或关语音上屏后缀,不改设置里的默认值
//! (`voice-suffix-enabled`)。工具栏和前端是两个进程,不共用内存,所以覆盖值放在运行时目录里的一个小文件:
//! `$XDG_RUNTIME_DIR/pinshuo/voice-suffix-override`,内容 `on` 或 `off`。运行时目录是内存盘,登出或重启就清空,
//! 这就是"临时"。没有文件(或认不出内容)表示不覆盖,按设置里的默认值。
//!
//! 前端在每次最终语音上屏前读它;工具栏点一下写它。点的结果和默认值相同时直接删文件,回到"跟随设置"。
//! Windows 没有这样的运行时目录,也没有语音前端,这里没有路径,工具栏的钮在那里什么也不写。

use std::path::{Path, PathBuf};

use crate::ConfigError;

/// 覆盖文件的名字。
pub const OVERRIDE_FILE: &str = "voice-suffix-override";

/// 按给定的 `XDG_RUNTIME_DIR` 算覆盖文件的路径(测试用)。变量为空或在 Windows 上返回 `None`。
pub fn override_path_from(xdg_runtime_dir: Option<&str>) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    xdg_runtime_dir
        .filter(|v| !v.is_empty())
        .map(|dir| PathBuf::from(dir).join("pinshuo").join(OVERRIDE_FILE))
}

/// 覆盖文件的路径,读进程环境(`XDG_RUNTIME_DIR`)。
pub fn override_path() -> Option<PathBuf> {
    override_path_from(std::env::var("XDG_RUNTIME_DIR").ok().as_deref())
}

/// 读覆盖值:`on` 是 `Some(true)`,`off` 是 `Some(false)`(忽略大小写和空白),
/// 其余(没有文件、读不了、认不出)都是 `None`,即不覆盖。读宽松,与前端读设置的规则一致。
pub fn read_override(path: Option<&Path>) -> Option<bool> {
    let text = std::fs::read_to_string(path?).ok()?;
    match text.trim().to_ascii_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// 后缀此刻开不开:有覆盖值用覆盖值,否则用设置里的默认值。
pub fn effective(setting_on: bool, overridden: Option<bool>) -> bool {
    overridden.unwrap_or(setting_on)
}

/// 当前程序在不在后缀黑名单里。`list` 是设置 `voice-suffix-blacklist` 的值(逗号分隔),
/// `program` 是输入法框架报的程序标识(Wayland 的 app_id、X11 的 WM_CLASS);逐项整串比较,不分大小写。
/// 经 ibus 前端连上来的 GTK 程序会带 `gtk3-im:`、`gtk4-im:` 这样的前缀(如 `gtk3-im:qq`),比较前去掉,
/// 所以名单里写 `qq` 两种都命中。黑名单为空或拿不到程序标识时返回 `false`(照常追加后缀)。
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

/// 去掉 `gtk3-im:` 这类"客户端模块名-im:"前缀;不是这个形状就原样返回。
fn strip_im_prefix(program: &str) -> &str {
    match program.split_once(':') {
        Some((head, rest)) if !rest.is_empty() && head.strip_suffix("-im").is_some_and(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric())) => rest,
        _ => program,
    }
}

/// 工具栏点一下:把此刻的有效状态翻过来,返回翻过之后的有效状态。
/// 翻过之后和设置里的默认值相同就删掉覆盖文件(回到跟随设置),不同才写。
pub fn toggle(path: &Path, setting_on: bool) -> Result<bool, ConfigError> {
    let next = !effective(setting_on, read_override(Some(path)));
    set(path, setting_on, next)?;
    Ok(next)
}

/// 把有效状态定成 `want`:和默认值相同就清掉覆盖,不同就写下覆盖。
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
        assert_eq!(read_override(Some(&p)), None, "没有文件");
        crate::write_atomic(&p, " ON \n").unwrap();
        assert_eq!(read_override(Some(&p)), Some(true));
        crate::write_atomic(&p, "off").unwrap();
        assert_eq!(read_override(Some(&p)), Some(false));
        crate::write_atomic(&p, "maybe\n").unwrap();
        assert_eq!(read_override(Some(&p)), None, "认不出就不覆盖");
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
        // 默认关:点一下临时开,再点一下回到跟随设置(文件删掉)。
        assert!(toggle(&p, false).unwrap());
        assert_eq!(read_override(Some(&p)), Some(true));
        assert!(!toggle(&p, false).unwrap());
        assert!(!p.exists(), "和默认值相同就不留文件");
        // 默认开:点一下临时关,再点一下回来。
        assert!(!toggle(&p, true).unwrap());
        assert_eq!(read_override(Some(&p)), Some(false));
        assert!(toggle(&p, true).unwrap());
        assert!(!p.exists());
    }

    #[test]
    fn setting_changed_underneath_does_not_leave_a_stale_override() {
        let (_d, p) = file();
        // 默认关时临时开,然后用户在设置里把默认改成开:有效状态仍是开,再点一下是关(写 off)。
        assert!(toggle(&p, false).unwrap());
        assert!(!toggle(&p, true).unwrap());
        assert_eq!(read_override(Some(&p)), Some(false));
    }

    #[test]
    fn blacklist_matches_whole_program_ids_ignoring_case() {
        assert!(blacklisted("qq", Some("QQ")));
        assert!(blacklisted(" Telegram , qq ", Some("qq")));
        assert!(!blacklisted("qq", Some("qqmusic")), "整串相等,不是子串");
        assert!(!blacklisted("", Some("qq")), "黑名单为空");
        assert!(!blacklisted("qq", None), "拿不到程序标识就照常追加");
        assert!(!blacklisted("qq", Some("  ")));
        assert!(blacklisted("qq", Some("gtk3-im:qq")), "ibus 前端的 GTK 程序带前缀");
        assert!(blacklisted("gtk3-im:qq", Some("qq")), "名单里写带前缀的也行");
        assert!(!blacklisted("qq", Some("gtk3-im:qqmusic")));
        assert!(!blacklisted("qq", Some("foo:qq")), "只认 -im: 前缀");
        assert!(!blacklisted(",,", Some("")));
    }

    #[test]
    fn clearing_a_missing_override_is_fine() {
        let (_d, p) = file();
        set(&p, true, true).unwrap();
        assert!(!p.exists());
    }
}
