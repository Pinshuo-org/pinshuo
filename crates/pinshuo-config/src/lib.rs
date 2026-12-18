//! 拼说的设置文件和词表文件的读写规则(决策 0038)。
//!
//! 拼说没有统一的设置服务:设置是配置目录里的单词文件,词表是词表目录里的文本文件,前端和 Gateway 各自按时重读。
//! 这个库把"怎么读、怎么写、写什么算合法"收在一处,给命令行 `pinshuo`(`tools/pinshuo-cli`)用;
//! 前端核心复用其中的配置目录规则。
//!
//! - 模块 `paths`:配置目录和词表目录在哪。
//! - 模块 `settings`:设置项表和 `settings::Store`,读时宽松(认不出按默认,与前端一致),写时严格(不合法的值拒绝)。
//! - 模块 `lexicon`:个人拼音词库 `lexicon.jsonl`(Gateway 学到的词)的列出、添加、调整、删除。
//! - 模块 `vocabulary`:热词(`hotwords/*.txt`)和语音术语(`voice-terms/*.txt`)的列出、添加、删除。
//! - 模块 `suffix_override`:语音后缀的临时覆盖(运行时目录里的一个文件,工具栏的"尾"钮写,前端上屏前读)。
//!
//! 界面辅助进程 `frontends/ui`(独立工作区)也用这个库(决策 0043):配置目录的规则只在这里写一份,设置面板的"词表"页
//! 读写词表走 `vocabulary` 模块。面板自己的取值表(`frontends/ui/src/settings.rs`、`settings_panel.rs`)还留着,
//! 因为面板读设置比这里宽松、还带显示用的文案;它们是否一致由面板的测试
//! `panel_choices_and_defaults_agree_with_the_shared_settings_table` 对照本库的 `settings::SETTINGS` 盯住,改了一边测试会失败。

pub mod error;
pub mod lexicon;
pub mod paths;
pub mod settings;
pub mod suffix_override;
pub mod vocabulary;

pub use error::ConfigError;

use std::io::Write;
use std::path::Path;

/// 写一个文本文件:先写同目录下的临时文件再改名,读的一方(前端、Gateway)不会读到写了一半的文件。
/// 目录不存在就建(类 Unix 上权限 0700 只用于新建的那一层)。临时文件不以 `.txt` 结尾,不会被词表误读。
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            create_dir_private(dir).map_err(io)?;
        }
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(source) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(source));
    }
    Ok(())
}

#[cfg(unix)]
fn create_dir_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_dir_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}
