//! The read-only view of the gallery index, for the Gateway (decision 0067, item 7), plus [`record_use`] for frontends that stay free of the `pinyin` crate.
//!
//! The Gateway re-reads `index.json` by modification time and never writes it. It has no pinyin table and no image decoder: the pinyin forms of every keyword were derived when the keyword was saved and are stored in the
//! index (`p` and `i`), and [`Keyword::matches_text`] and [`Keyword::matches_letters`] are plain string compares on them. This module needs no cargo dependency beyond `serde_json`; the library that writes the full index is
//! `gallery` (feature `gallery`), which shares the directory rule, lock and file format with this module.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::gallery_image::Kind;
use crate::gallery_keyword::Keyword;

/// The environment variable that names the gallery directory.
pub const DIR_ENV: &str = "PINSHUO_IMAGES_DIR";
/// The largest picture number.
pub const MAX_NUMBER: u32 = 9999;
pub(crate) const INDEX_NAME: &str = "index.json";
pub(crate) const VERSION: u64 = 1;
pub(crate) const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

/// The gallery directory from the given values (for tests). Windows has no default.
pub fn images_dir_from(override_dir: Option<&str>, xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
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
    Some(base.join("pinshuo").join("images"))
}

/// The gallery directory from the process environment.
pub fn images_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    images_dir_from(var(DIR_ENV).as_deref(), var("XDG_DATA_HOME").as_deref(), var("HOME").as_deref())
}

/// A picture as the Gateway needs it: enough to offer it and to find its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// First 16 hex digits of the SHA-256 of the stored bytes; names the files.
    pub id: String,
    /// The fixed number, the one typed after the prefix.
    pub number: u32,
    /// What the person calls it; may be empty.
    pub title: String,
    pub kind: Kind,
    pub keywords: Vec<Keyword>,
}

/// Why the index could not be read. A missing index is not an error: the gallery is empty.
#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    /// Too big, not UTF-8, not JSON, or not the format of this version. The file is left as it is.
    Unreadable,
}

/// The index file of a gallery directory.
pub fn index_path(dir: &Path) -> PathBuf {
    dir.join(INDEX_NAME)
}

/// The modification time of the index, to decide whether to read it again. `None` when there is no index.
pub fn index_modified(dir: &Path) -> Option<SystemTime> {
    fs::metadata(index_path(dir)).and_then(|m| m.modified()).ok()
}

/// Reads the index; the pictures come sorted by number. A missing index is an empty gallery.
pub fn read(dir: &Path) -> Result<Vec<Entry>, ReadError> {
    let path = index_path(dir);
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(ReadError::Io(e)),
    };
    if meta.len() > MAX_INDEX_BYTES {
        return Err(ReadError::Unreadable);
    }
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => ReadError::Unreadable,
        _ => ReadError::Io(e),
    })?;
    parse(&text).ok_or(ReadError::Unreadable)
}

/// Why [`lock_index`] failed.
pub(crate) enum LockError {
    NoDir,
    InUse,
    Io(io::Error),
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The advisory lock `index.json.lock`. A writer that finds it held waits a short while (the panel, command line and frontend may write together) and then gives up with `InUse`.
pub(crate) fn lock_index(dir: &Path) -> Result<File, LockError> {
    if !dir.exists() {
        return Err(LockError::NoDir);
    }
    let path = dir.join(format!("{INDEX_NAME}.lock"));
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(LockError::Io)?;
    for attempt in 0..10 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if attempt < 9 => std::thread::sleep(Duration::from_millis(50)),
            Err(fs::TryLockError::WouldBlock) => return Err(LockError::InUse),
            Err(fs::TryLockError::Error(e)) => return Err(LockError::Io(e)),
        }
    }
    Err(LockError::InUse)
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            crate::create_dir_private(dir)?;
        }
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Counts one use of a picture (it was chosen as a candidate) without requiring the `pinyin` or `image` crates.
/// Takes the same `index.json.lock` as `gallery::Gallery::record_use` and preserves every other field in `index.json`.
/// Returns `Ok(true)` if the picture was found and updated, `Ok(false)` if the gallery or picture does not exist.
pub fn record_use(dir: &Path, id: &str) -> Result<bool, ReadError> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let _lock = match lock_index(dir) {
        Ok(f) => f,
        Err(LockError::NoDir) => return Ok(false),
        Err(LockError::InUse) => return Err(ReadError::Io(io::Error::new(io::ErrorKind::WouldBlock, "gallery index is in use"))),
        Err(LockError::Io(e)) => return Err(ReadError::Io(e)),
    };
    let path = index_path(dir);
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(ReadError::Io(e)),
    };
    if meta.len() > MAX_INDEX_BYTES {
        return Err(ReadError::Unreadable);
    }
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => ReadError::Unreadable,
        _ => ReadError::Io(e),
    })?;
    let mut root: Value = serde_json::from_str(&text).map_err(|_| ReadError::Unreadable)?;
    if root.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return Err(ReadError::Unreadable);
    }
    let Some(rows) = root.get_mut("pictures").and_then(Value::as_array_mut) else {
        return Err(ReadError::Unreadable);
    };
    let Some(row) = rows.iter_mut().find(|r| r.get("id").and_then(Value::as_str) == Some(id)) else {
        return Ok(false);
    };
    let uses = row.get("uses").and_then(Value::as_u64).and_then(|u| u32::try_from(u).ok()).ok_or(ReadError::Unreadable)?;
    let obj = row.as_object_mut().ok_or(ReadError::Unreadable)?;
    obj.insert("uses".into(), json!(uses.saturating_add(1)));
    obj.insert("last".into(), json!(now_secs()));
    let mut out = serde_json::to_string_pretty(&root).map_err(|_| ReadError::Unreadable)?;
    out.push('\n');
    write_bytes_atomic(&path, out.as_bytes()).map_err(ReadError::Io)?;
    Ok(true)
}

/// The path of a picture's file, and of its thumbnail (always a PNG), under the gallery directory.
pub fn file_path(dir: &Path, entry: &Entry) -> PathBuf {
    dir.join("files").join(format!("{}.{}", entry.id, entry.kind.extension()))
}

pub fn thumbnail_path(dir: &Path, entry: &Entry) -> PathBuf {
    dir.join("thumbs").join(format!("{}.png", entry.id))
}

pub(crate) fn parse(text: &str) -> Option<Vec<Entry>> {
    let root: Value = serde_json::from_str(text).ok()?;
    if root.get("v")?.as_u64()? != VERSION {
        return None;
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut ids = HashSet::new();
    let mut numbers = HashSet::new();
    for row in root.get("pictures")?.as_array()? {
        let id = row.get("id")?.as_str()?.to_owned();
        let number = u32::try_from(row.get("n")?.as_u64()?).ok().filter(|n| (1..=MAX_NUMBER).contains(n))?;
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) || !ids.insert(id.clone()) || !numbers.insert(number) {
            return None;
        }
        let mut keywords = Vec::new();
        for k in row.get("kw")?.as_array()? {
            let strings = |key: &str| -> Option<Vec<String>> { k.get(key)?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect() };
            keywords.push(Keyword::stored(k.get("t")?.as_str()?.to_owned(), strings("m")?, strings("p")?, strings("i")?));
        }
        out.push(Entry { id, number, title: row.get("title")?.as_str()?.to_owned(), kind: Kind::from_extension(row.get("kind")?.as_str()?)?, keywords });
    }
    out.sort_by_key(|e| e.number);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = r#"{"v":1,"pictures":[
      {"id":"00ff","n":3,"title":"猫","kw":[{"t":"猫","m":[],"p":["mao"],"i":["m"]},{"t":"开心","m":["kaixin"],"p":["kaixin"],"i":["kx"]}],"kind":"gif","bytes":1,"w":1,"h":1,"created":1,"uses":0,"last":0},
      {"id":"aa01","n":1,"title":"","kw":[],"kind":"png","bytes":1,"w":1,"h":1,"created":1,"uses":0,"last":0}]}"#;

    #[test]
    fn the_index_is_read_by_the_stored_forms_and_sorted_by_number() {
        let entries = parse(INDEX).unwrap();
        assert_eq!(entries.iter().map(|e| e.number).collect::<Vec<_>>(), [1, 3]);
        let cat = &entries[1];
        assert_eq!((cat.title.as_str(), cat.kind), ("猫", Kind::Gif));
        assert!(cat.keywords[0].matches_text("猫") && cat.keywords[0].matches_letters("mao"));
        assert!(cat.keywords[1].matches_letters("kaixin") && cat.keywords[1].matches_letters("kx"));
        assert!(!cat.keywords[1].matches_letters("k"), "a single initial never matches");
    }

    #[test]
    fn a_bad_index_is_unreadable_not_empty() {
        assert!(parse("not json").is_none());
        assert!(parse(r#"{"v":2,"pictures":[]}"#).is_none());
        assert!(parse(&INDEX.replace("\"n\":1", "\"n\":3")).is_none(), "two pictures with one number");
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).unwrap().is_empty(), "no index is an empty gallery");
        fs::write(index_path(dir.path()), "{").unwrap();
        assert!(matches!(read(dir.path()), Err(ReadError::Unreadable)));
    }

    #[test]
    fn the_files_of_a_picture_are_named_by_its_id() {
        let e = &parse(INDEX).unwrap()[1];
        assert_eq!(file_path(Path::new("/g"), e), Path::new("/g/files/00ff.gif"));
        assert_eq!(thumbnail_path(Path::new("/g"), e), Path::new("/g/thumbs/00ff.png"));
    }

    #[test]
    fn record_use_updates_only_the_matching_picture_and_keeps_keywords() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(record_use(dir.path(), "00ff").unwrap(), false, "missing index");
        fs::write(index_path(dir.path()), INDEX).unwrap();
        assert_eq!(record_use(dir.path(), "deadbeef").unwrap(), false, "unknown id");
        assert_eq!(record_use(dir.path(), "../bad").unwrap(), false, "non-hex id");
        assert_eq!(record_use(dir.path(), "00ff").unwrap(), true);
        assert_eq!(record_use(dir.path(), "00ff").unwrap(), true);
        let root: Value = serde_json::from_str(&fs::read_to_string(index_path(dir.path())).unwrap()).unwrap();
        let rows = root["pictures"].as_array().unwrap();
        let cat = rows.iter().find(|r| r["id"] == "00ff").unwrap();
        assert_eq!(cat["uses"], 2);
        assert!(cat["last"].as_u64().unwrap() > 0);
        assert_eq!(cat["kw"][1]["p"][0], "kaixin", "stored pinyin preserved");
        assert_eq!(cat["kw"][1]["i"][0], "kx", "stored initials preserved");
        let other = rows.iter().find(|r| r["id"] == "aa01").unwrap();
        assert_eq!(other["uses"], 0);
        assert_eq!(other["last"], 0);
    }

    #[test]
    fn record_use_leaves_an_unreadable_index_untouched() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(index_path(dir.path()), "{").unwrap();
        assert!(matches!(record_use(dir.path(), "00ff"), Err(ReadError::Unreadable)));
        assert_eq!(fs::read_to_string(index_path(dir.path())).unwrap(), "{");
    }
}
