//! 配置目录和里面的单个设置文件(`$XDG_CONFIG_HOME/pinshuo/`,没有 `XDG_CONFIG_HOME` 时用 `~/.config/pinshuo/`)。
//! 与界面辅助进程的 `frontends/ui/src/settings.rs` 读写同一个目录。对应 C++ 的 `config-files.*`。

use std::path::PathBuf;

/// 按给定的环境变量值算配置目录(测试用,不碰进程环境)。
/// Windows:`%APPDATA%\pinshuo`(漫游目录,与其他输入法的用户设置同处)。其他平台:见模块说明。
/// 需要的变量都没有(或为空)时返回 `None`。
#[cfg(not(windows))]
pub fn config_directory_from(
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
pub fn config_directory_from(
    _xdg_config_home: Option<&str>,
    _home: Option<&str>,
    app_data: Option<&str>,
) -> Option<PathBuf> {
    app_data
        .filter(|v| !v.is_empty())
        .map(|dir| PathBuf::from(dir).join("pinshuo"))
}

/// 配置目录;环境里没有可用的目录时返回 `None`。
pub fn config_directory() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    config_directory_from(
        var("XDG_CONFIG_HOME").as_deref(),
        var("HOME").as_deref(),
        var("APPDATA").as_deref(),
    )
}

/// 读配置目录里的一个文件的全部内容;没有配置目录、没有文件或读不了返回 `None`。
/// 内容不是合法 UTF-8 时,非法字节按 U+FFFD 替换(设置文件是文本,不会因此失败)。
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
