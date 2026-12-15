use std::path::PathBuf;

/// 读写设置和词表时的错误。
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// 设置项的名字不在表里。
    #[error("没有这个设置项:{0}")]
    UnknownKey(String),
    /// 值不合法,`expected` 说明合法的写法。
    #[error("设置项 {key} 的值 {value:?} 不合法:{expected}")]
    InvalidValue {
        key: &'static str,
        value: String,
        expected: String,
    },
    /// 词表里的词不能这样写(会破坏行格式)。
    #[error("{what}不合法:{reason}")]
    InvalidEntry { what: &'static str, reason: String },
    /// 环境里找不到目录,需要明确指定。
    #[error("找不到{what}:{hint}")]
    NoDirectory {
        what: &'static str,
        hint: &'static str,
    },
    /// Gateway 正拿着词库文件的锁。它会定时把内存里的词库写回文件,这时改文件会被覆盖。
    #[error("词库文件 {} 正被 Gateway 使用,请先停掉 Gateway 再改", .0.display())]
    InUse(PathBuf),
    /// 词库文件存在但格式不对。命令行不改它(Gateway 启动时会把它改名成 .bak 再从空开始)。
    #[error("词库文件 {} 无法解析,没有动它", path.display())]
    Unreadable { path: PathBuf },
    #[error("读写 {} 失败:{source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}
