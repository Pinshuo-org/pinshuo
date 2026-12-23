//! Read/write rules for Pinshuo's settings file and vocabulary files (decision 0038).
//!
//! Pinshuo has no unified settings service: settings are one-word files in the config directory, vocabularies are text files in the vocabulary directory, and the frontend and the Gateway each reread them periodically.
//! This library keeps "how to read, how to write, and what counts as valid" in one place, for the command line `pinshuo` (`tools/pinshuo-cli`);
//! the frontend core reuses its config directory rules.
//!
//! - Module `paths`: where the config directory and vocabulary directory are.
//! - Module `settings`: the settings table and `settings::Store`; reading is lenient (unrecognized values fall back to the default, matching the frontend), writing is strict (invalid values are rejected).
//! - Module `lexicon`: listing, adding, adjusting and deleting the personal pinyin lexicon `lexicon.jsonl` (words learned by the Gateway).
//! - Module `lexicon_merge`: the pure merge of the personal lexicon between devices (ADR 0061, phase 1): per-device slots with their origin (learn or import), tombstones, admission per row, capacity, the reconciliation of a view with its sidecar, and the dry-run counts. No I/O.
//! - Module `lexicon_sync`: the files of that merge (ADR 0061, phase 2): the sidecar `lexicon.sync.json` with this device's id and state, the export document, the dry run over other devices' exports. It never writes `lexicon.jsonl`.
//! - Module `vocabulary`: listing, adding and deleting hotwords (`hotwords/*.txt`) and voice terms (`voice-terms/*.txt`).
//! - Module `audio_store`: the retained speech audio store written by the Gateway (decision 0056): where it is, listing it, copying files out, clearing it.
//! - Module `translate`: the table of languages a voice translation direction may name (`zh`, `en`), and reading and writing of a direction and of the list of directions (decision 0066).
//! - Modules `gallery`, `gallery_image`, `gallery_keyword`: the picture gallery of decision 0067: a directory of pictures with fixed numbers, titles and keywords (with their pinyin derived on save), the checks and thumbnails of imported pictures. Used by `pinshuo image` and the settings page. Behind the cargo features `gallery-read` (read the index and match keywords by the forms stored with them, no dependency: `gallery_read`; the Gateway), `gallery` (also derive the pinyin of a keyword: the `pinyin` crate) and `gallery-import` (add pictures); off by default so the Gateway and the frontends do not carry the image decoders.
//! - Module `themes`: the colour themes (decision 0073): the five built-in ones (JSON files in `themes/`, compiled in) and the custom `<id>.json` files of `<config dir>/themes/`, rescanned on demand by `themes::Catalog`. The setting `candidate-theme` names one of them; the UI helper derives the colours.
//! - Modules `theme_index`, `theme_fetch`: the theme library of decision 0075: the theme site's index of Pinshuo themes (parsing and searching, pure) and its download
//!   (behind the cargo feature `theme-fetch`, so only the command line and the UI helper carry an HTTP client). `themes::install` and `themes::remove` write and delete the custom files.
//! - Module `suffix_override`: temporary override of the voice suffix (a file in the runtime directory; written by the "tail" button on the toolbar and read by the frontend before committing text).
//!
//! The UI helper process `frontends/ui` (a separate workspace) also uses this library (decision 0043): the config directory rules are written only here, and the settings panel's vocabulary page
//! reads and writes vocabularies through the `vocabulary` module. The panel's own value tables (`frontends/ui/src/settings.rs`, `settings_panel.rs`) still exist,
//! because the panel reads settings more leniently than here and also carries display text; whether they agree is watched by the panel's test
//! `panel_choices_and_defaults_agree_with_the_shared_settings_table`, which checks against this library's `settings::SETTINGS`; changing one side makes the test fail.

pub mod audio_store;
pub mod error;
#[cfg(feature = "gallery")]
pub mod gallery;
#[cfg(feature = "gallery-read")]
pub mod gallery_image;
#[cfg(feature = "gallery-read")]
pub mod gallery_keyword;
#[cfg(feature = "gallery-read")]
pub mod gallery_read;
pub mod lexicon;
pub mod lexicon_merge;
pub mod lexicon_sync;
pub mod paths;
pub mod settings;
pub mod suffix_override;
pub mod theme_index;
#[cfg(feature = "theme-fetch")]
pub mod theme_fetch;
pub mod themes;
pub mod translate;
pub mod vocabulary;

pub use error::ConfigError;

use std::io::Write;
use std::path::Path;

/// Writes a text file: first writes a temporary file in the same directory and then renames it, so the reading side (frontend, Gateway) never reads a half-written file.
/// Creates the directory if it does not exist (on Unix-like systems, permissions 0700 apply only to the newly created level). The temporary file does not end in `.txt`, so the vocabulary will not read it by mistake.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), ConfigError> {
    write_atomic_with(path, text, false)
}

/// Like [`write_atomic`], for a secret: on Unix-like systems the file is created readable by its owner only (0600) before anything is written to it.
pub(crate) fn write_atomic_private(path: &Path, text: &str) -> Result<(), ConfigError> {
    write_atomic_with(path, text, true)
}

fn write_atomic_with(path: &Path, text: &str, private: bool) -> Result<(), ConfigError> {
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
        let mut file = create_file(&tmp, private)?;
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
fn create_file(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if private {
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(not(unix))]
fn create_file(path: &Path, _private: bool) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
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
