//! 配置目录和词表目录在哪。规则与前端、Gateway 一致,改了这里要同步它们(见各函数的说明)。

use std::path::{Path, PathBuf};

/// 按给定的环境变量值算配置目录(测试用,不碰进程环境)。
/// Windows:`%APPDATA%\pinshuo`(漫游目录,与 TSF 代理、界面辅助进程读的位置一致)。
/// 其他平台:`$XDG_CONFIG_HOME/pinshuo`,没有就 `~/.config/pinshuo`。需要的变量都没有(或为空)时返回 `None`。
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

/// 配置目录;环境里没有可用的目录时返回 `None`。
pub fn config_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    config_dir_from(
        var("XDG_CONFIG_HOME").as_deref(),
        var("HOME").as_deref(),
        var("APPDATA").as_deref(),
    )
}

/// 按给定的值算词表目录(测试用)。
///
/// 1. `override_dir`(命令行参数或环境变量 `PINSHUO_VOCABULARY_DIR`,`deploy/pinshuo.sh` 用同一个变量)非空就用它;
/// 2. 否则和 Gateway 的默认一样(`gateway/src/vocabulary.rs` 的 `default_directory`):`$XDG_DATA_HOME/pinshuo/vocabulary`,
///    没有就 `~/.local/share/pinshuo/vocabulary`;它不存在、但台阶输入法的 `…/taijie-ime/vocabulary` 存在时用台阶的
///    (两个输入法共用词表,所以改它也会影响台阶)。
///
/// Windows 没有默认位置(Gateway 只在容器里跑),必须明确指定。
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

/// 词表目录,读进程环境(`PINSHUO_VOCABULARY_DIR`、`XDG_DATA_HOME`、`HOME`)。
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
        // 自己的不存在、台阶的存在:用台阶的。
        let only_taijie = |p: &Path| p == Path::new("/d/taijie-ime/vocabulary");
        assert_eq!(
            vocabulary_dir_from(None, Some("/d"), None, &only_taijie),
            Some(PathBuf::from("/d/taijie-ime/vocabulary"))
        );
        // 自己的存在:不管台阶的。
        let both = |_: &Path| true;
        assert_eq!(
            vocabulary_dir_from(None, Some("/d"), None, &both),
            Some(PathBuf::from("/d/pinshuo/vocabulary"))
        );
    }
}
