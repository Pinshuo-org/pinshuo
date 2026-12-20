use std::path::PathBuf;

/// Error when reading or writing settings and vocabularies.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The setting name is not in the table.
    #[error("no such setting: {0}")]
    UnknownKey(String),
    /// The value is invalid; `expected` describes a valid form.
    #[error("value {value:?} for setting {key} is invalid: {expected}")]
    InvalidValue {
        key: &'static str,
        value: String,
        expected: String,
    },
    /// A word in the vocabulary cannot be written this way (it would break the line format).
    #[error("{what} is invalid: {reason}")]
    InvalidEntry { what: &'static str, reason: String },
    /// The directory cannot be found in the environment; it must be specified explicitly.
    #[error("cannot find {what}: {hint}")]
    NoDirectory {
        what: &'static str,
        hint: &'static str,
    },
    /// The Gateway is holding the lock on the lexicon file. It periodically writes its in-memory lexicon back to the file, so changing the file now would be overwritten.
    #[error("lexicon file {} is in use by the Gateway; stop the Gateway before changing it", .0.display())]
    InUse(PathBuf),
    /// Another process holds the lock on the sync state file (`lexicon.sync.json`). Writing it is refused, as for the lexicon file.
    #[error("sync state file {} is in use by another process; try again later", .0.display())]
    SyncInUse(PathBuf),
    /// The lexicon file exists but its format is wrong. The command line does not change it (the Gateway renames it to .bak at startup and starts from empty).
    #[error("lexicon file {} cannot be parsed; it was left untouched", path.display())]
    Unreadable { path: PathBuf },
    #[error("failed to read or write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}
