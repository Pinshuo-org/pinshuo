//! The picture gallery (decision 0067, item 7): pictures the person keeps on this machine, each with a fixed number, a title and keywords, so a picture can be offered while typing pinyin.
//!
//! Layout of the gallery directory (`$PINSHUO_IMAGES_DIR`, else `$XDG_DATA_HOME/pinshuo/images`, else `~/.local/share/pinshuo/images`; Windows has no default and needs the variable):
//!
//! - `index.json`: `{"v":1,"pictures":[…]}`, replaced whole by rename, so a reader sees the old or the new one. The Gateway rereads it by modification time and never writes it.
//! - `files/<id>.png|gif`: the stored picture ([`crate::gallery_image`]: stills are PNG without metadata, a GIF is kept as it was). `<id>` is the first 16 hex digits of the SHA-256 of the stored bytes.
//! - `thumbs/<id>.png`: the thumbnail for the candidate card and the settings page.
//!
//! The rules the panel and the command line (`pinshuo image`) both rely on, so they write identical files:
//! - A **number** (1 to [`MAX_NUMBER`]) is given when the picture is added (the smallest free one), is unique, and is changed only on purpose ([`Gallery::edit`], [`Gallery::swap_numbers`]); `#3` is always the same picture.
//! - A picture whose stored bytes are already in the gallery is not added twice ([`GalleryError::Duplicate`] names the existing one).
//! - Writing takes the advisory lock `index.json.lock`; if another writer holds it for more than a moment the write is refused ([`GalleryError::InUse`]). Reading does not lock.
//! - An index that cannot be read is never overwritten ([`GalleryError::Unreadable`]).
//! - **Privacy:** a title, keyword, file name or picture never goes to a log or an error text from this module except the title of the picture a refusal is about; nothing here uses the network.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
#[cfg(feature = "gallery-import")]
use sha2::{Digest, Sha256};

use crate::gallery_image::{Kind, Refusal};
use crate::gallery_keyword::{self, Keyword, KeywordError};

pub use crate::gallery_read::{images_dir, images_dir_from, DIR_ENV, MAX_NUMBER};
use crate::gallery_read::{INDEX_NAME, MAX_INDEX_BYTES, VERSION};
/// A title is at most this many characters.
pub const MAX_TITLE_CHARS: usize = 60;
/// How many pictures one gallery holds.
pub const MAX_PICTURES: usize = 5000;

/// One picture of the gallery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// First 16 hex digits of the SHA-256 of the stored bytes; names the files.
    pub id: String,
    /// The fixed number, the one typed after the prefix.
    pub number: u32,
    /// What the person calls it; may be empty.
    pub title: String,
    pub keywords: Vec<Keyword>,
    pub kind: Kind,
    /// Size of the stored file.
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    /// Unix seconds.
    pub created: u64,
    /// How often the picture was chosen, and when last (Unix seconds, 0 for never).
    pub uses: u32,
    pub last_used: u64,
}

/// What [`Gallery::edit`] changes; `None` leaves a part as it is.
#[derive(Debug, Clone, Default)]
pub struct Edit {
    pub title: Option<String>,
    pub number: Option<u32>,
    /// Keyword specs (`word` or `word=spelling`), the whole new list.
    pub keywords: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum GalleryError {
    #[error("picture refused: {0}")]
    Refused(Refusal),
    #[error("that picture is already in the gallery as number {number}")]
    Duplicate { id: String, number: u32, title: String },
    #[error("number {number} is used by another picture")]
    NumberTaken { number: u32, owner: String, owner_title: String },
    #[error("a picture number is a whole number from 1 to {MAX_NUMBER}")]
    BadNumber,
    #[error("a title is at most {MAX_TITLE_CHARS} characters and has no control characters")]
    BadTitle,
    #[error("{0}")]
    Keyword(KeywordError),
    #[error("the gallery holds at most {MAX_PICTURES} pictures")]
    Full,
    #[error("no such picture")]
    NoSuchPicture,
    #[error("cannot find the gallery directory: set {DIR_ENV}")]
    NoDirectory,
    #[error("the gallery index {} is in use by another writer; try again", .0.display())]
    InUse(PathBuf),
    #[error("the gallery index {} cannot be read; it was left untouched", .0.display())]
    Unreadable(PathBuf),
    #[error("failed to read or write {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
}

impl GalleryError {
    /// A short stable word for the reason, for a panel or a script to branch on.
    pub fn code(&self) -> &'static str {
        match self {
            GalleryError::Refused(Refusal::TooLarge { .. }) => "too-large",
            GalleryError::Refused(Refusal::UnsupportedType) => "unsupported-type",
            GalleryError::Refused(Refusal::Damaged) => "damaged",
            GalleryError::Refused(Refusal::TooManyPixels { .. }) => "too-many-pixels",
            GalleryError::Refused(Refusal::AnimatedWebp) => "animated-webp",
            GalleryError::Duplicate { .. } => "duplicate",
            GalleryError::NumberTaken { .. } => "number-taken",
            GalleryError::BadNumber => "bad-number",
            GalleryError::BadTitle => "bad-title",
            GalleryError::Keyword(KeywordError::Empty) => "keyword-empty",
            GalleryError::Keyword(KeywordError::TooLong) => "keyword-too-long",
            GalleryError::Keyword(KeywordError::BadCharacter) => "keyword-bad-character",
            GalleryError::Keyword(KeywordError::BadSpelling) => "keyword-bad-spelling",
            GalleryError::Keyword(KeywordError::TooMany) => "keyword-too-many",
            GalleryError::Full => "full",
            GalleryError::NoSuchPicture => "no-such-picture",
            GalleryError::NoDirectory => "no-directory",
            GalleryError::InUse(_) => "in-use",
            GalleryError::Unreadable(_) => "unreadable",
            GalleryError::Io { .. } => "io",
        }
    }
}

impl From<KeywordError> for GalleryError {
    fn from(e: KeywordError) -> Self {
        GalleryError::Keyword(e)
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Checks a title: trimmed, at most [`MAX_TITLE_CHARS`] characters, no control characters.
pub fn check_title(title: &str) -> Result<String, GalleryError> {
    let title = title.trim();
    if title.chars().count() > MAX_TITLE_CHARS || title.chars().any(char::is_control) {
        return Err(GalleryError::BadTitle);
    }
    Ok(title.to_owned())
}

/// The title a picture gets from its file name: the stem, cut to the limit, with control characters left out.
pub fn title_from_file_name(name: &str) -> String {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let cleaned: String = stem.chars().filter(|c| !c.is_control()).collect();
    cleaned.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// A gallery directory. Cheap to make; every call reads the index afresh.
#[derive(Debug, Clone)]
pub struct Gallery {
    dir: PathBuf,
}

impl Gallery {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The gallery at the directory of the environment.
    pub fn from_env() -> Result<Self, GalleryError> {
        images_dir().map(Self::open).ok_or(GalleryError::NoDirectory)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_NAME)
    }

    /// Where the stored picture is.
    pub fn file_path(&self, picture: &Picture) -> PathBuf {
        self.dir.join("files").join(format!("{}.{}", picture.id, picture.kind.extension()))
    }

    /// Where the thumbnail is.
    pub fn thumbnail_path(&self, picture: &Picture) -> PathBuf {
        self.dir.join("thumbs").join(format!("{}.png", picture.id))
    }

    fn io(&self, path: &Path, source: io::Error) -> GalleryError {
        GalleryError::Io { path: path.to_path_buf(), source }
    }

    /// Every picture, by number. A missing index is an empty gallery. No lock.
    pub fn list(&self) -> Result<Vec<Picture>, GalleryError> {
        let mut pictures = self.read()?;
        pictures.sort_by_key(|p| p.number);
        Ok(pictures)
    }

    pub fn get(&self, id: &str) -> Result<Picture, GalleryError> {
        self.read()?.into_iter().find(|p| p.id == id).ok_or(GalleryError::NoSuchPicture)
    }

    pub fn by_number(&self, number: u32) -> Result<Picture, GalleryError> {
        self.read()?.into_iter().find(|p| p.number == number).ok_or(GalleryError::NoSuchPicture)
    }

    #[cfg(feature = "gallery-import")]
    /// Reads a picture file from disk and adds it; the title is taken from the file name.
    pub fn add_file(&self, path: &Path) -> Result<Picture, GalleryError> {
        let meta = fs::metadata(path).map_err(|e| self.io(path, e))?;
        if !meta.is_file() {
            return Err(GalleryError::Refused(Refusal::UnsupportedType));
        }
        if meta.len() > crate::gallery_image::MAX_BYTES {
            return Err(GalleryError::Refused(Refusal::TooLarge { bytes: meta.len() }));
        }
        let bytes = fs::read(path).map_err(|e| self.io(path, e))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.add_bytes(&bytes, name.as_deref())
    }

    #[cfg(feature = "gallery-import")]
    /// Adds a picture from its bytes (a file, a drop, the clipboard). `name` is only used for the title.
    pub fn add_bytes(&self, bytes: &[u8], name: Option<&str>) -> Result<Picture, GalleryError> {
        let prepared = crate::gallery_image::prepare(bytes).map_err(GalleryError::Refused)?;
        let hash = hex(&Sha256::digest(&prepared.bytes));
        let id = hash[..16].to_owned();
        let title = name.map(title_from_file_name).unwrap_or_default();
        self.modify(true, |pictures| {
            if let Some(same) = pictures.iter().find(|p| p.id == id) {
                return Err(GalleryError::Duplicate { id: same.id.clone(), number: same.number, title: same.title.clone() });
            }
            if pictures.len() >= MAX_PICTURES {
                return Err(GalleryError::Full);
            }
            let used: HashSet<u32> = pictures.iter().map(|p| p.number).collect();
            let number = (1..=MAX_NUMBER).find(|n| !used.contains(n)).ok_or(GalleryError::Full)?;
            let picture = Picture {
                id: id.clone(),
                number,
                title,
                keywords: Vec::new(),
                kind: prepared.kind,
                bytes: prepared.bytes.len() as u64,
                width: prepared.width,
                height: prepared.height,
                created: now(),
                uses: 0,
                last_used: 0,
            };
            // The files first, then the index that names them: a crash between leaves an unused file, never a picture without its file.
            let file = self.file_path(&picture);
            let thumb = self.thumbnail_path(&picture);
            write_bytes_atomic(&file, &prepared.bytes).map_err(|e| self.io(&file, e))?;
            if let Err(e) = write_bytes_atomic(&thumb, &prepared.thumbnail) {
                let _ = fs::remove_file(&file);
                return Err(self.io(&thumb, e));
            }
            pictures.push(picture.clone());
            Ok((picture, true))
        })
    }

    /// Changes a title, a number or the keywords of a picture. A number that another picture has is refused with that picture named (use [`Gallery::swap_numbers`] to exchange).
    pub fn edit(&self, id: &str, edit: &Edit) -> Result<Picture, GalleryError> {
        let title = edit.title.as_deref().map(check_title).transpose()?;
        let keywords = match &edit.keywords {
            Some(specs) => Some(gallery_keyword::parse_list(specs.iter().map(String::as_str))?),
            None => None,
        };
        if let Some(n) = edit.number {
            if n == 0 || n > MAX_NUMBER {
                return Err(GalleryError::BadNumber);
            }
        }
        self.modify(false, |pictures| {
            if let Some(n) = edit.number {
                if let Some(owner) = pictures.iter().find(|p| p.number == n && p.id != id) {
                    return Err(GalleryError::NumberTaken { number: n, owner: owner.id.clone(), owner_title: owner.title.clone() });
                }
            }
            let picture = pictures.iter_mut().find(|p| p.id == id).ok_or(GalleryError::NoSuchPicture)?;
            let before = picture.clone();
            if let Some(title) = title {
                picture.title = title;
            }
            if let Some(n) = edit.number {
                picture.number = n;
            }
            if let Some(keywords) = keywords {
                picture.keywords = keywords;
            }
            let changed = *picture != before;
            Ok((picture.clone(), changed))
        })
    }

    /// Exchanges the numbers of two pictures.
    pub fn swap_numbers(&self, a: &str, b: &str) -> Result<(), GalleryError> {
        self.modify(false, |pictures| {
            let ia = pictures.iter().position(|p| p.id == a).ok_or(GalleryError::NoSuchPicture)?;
            let ib = pictures.iter().position(|p| p.id == b).ok_or(GalleryError::NoSuchPicture)?;
            let (na, nb) = (pictures[ia].number, pictures[ib].number);
            pictures[ia].number = nb;
            pictures[ib].number = na;
            Ok(((), ia != ib))
        })
    }

    /// Takes a picture out of the gallery and deletes its files.
    pub fn remove(&self, id: &str) -> Result<Picture, GalleryError> {
        let removed = self.modify(false, |pictures| {
            let at = pictures.iter().position(|p| p.id == id).ok_or(GalleryError::NoSuchPicture)?;
            Ok((pictures.remove(at), true))
        })?;
        // The index no longer names the files; a failure to delete them only leaves garbage.
        let _ = fs::remove_file(self.file_path(&removed));
        let _ = fs::remove_file(self.thumbnail_path(&removed));
        Ok(removed)
    }

    /// Counts a use of the picture (it was chosen as a candidate).
    pub fn record_use(&self, id: &str) -> Result<(), GalleryError> {
        self.modify(false, |pictures| {
            let picture = pictures.iter_mut().find(|p| p.id == id).ok_or(GalleryError::NoSuchPicture)?;
            picture.uses = picture.uses.saturating_add(1);
            picture.last_used = now();
            Ok(((), true))
        })
    }

    fn read(&self) -> Result<Vec<Picture>, GalleryError> {
        let path = self.index_path();
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(self.io(&path, e)),
        };
        if meta.len() > MAX_INDEX_BYTES {
            return Err(GalleryError::Unreadable(path));
        }
        let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => GalleryError::Unreadable(path.clone()),
            _ => self.io(&path, e),
        })?;
        parse_index(&text).ok_or(GalleryError::Unreadable(path))
    }

    /// Takes the lock, reads, lets `f` change the list (it returns the result and whether anything changed), and writes the index back when it did.
    fn modify<T>(&self, create: bool, f: impl FnOnce(&mut Vec<Picture>) -> Result<(T, bool), GalleryError>) -> Result<T, GalleryError> {
        if create && !self.dir.exists() {
            crate::create_dir_private(&self.dir).map_err(|e| self.io(&self.dir, e))?;
        }
        let _lock = self.lock()?;
        let mut pictures = self.read()?;
        let (result, changed) = f(&mut pictures)?;
        if changed {
            let path = self.index_path();
            write_bytes_atomic(&path, render_index(&pictures).as_bytes()).map_err(|e| self.io(&path, e))?;
        }
        Ok(result)
    }

    /// The advisory lock `index.json.lock`. A writer that finds it held waits a short while (the panel and the command line may write together) and then gives up with `InUse`.
    fn lock(&self) -> Result<File, GalleryError> {
        let path = self.dir.join(format!("{INDEX_NAME}.lock"));
        if !self.dir.exists() {
            return Err(GalleryError::NoSuchPicture);
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|e| self.io(&path, e))?;
        for attempt in 0..10 {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) if attempt < 9 => std::thread::sleep(Duration::from_millis(50)),
                Err(fs::TryLockError::WouldBlock) => return Err(GalleryError::InUse(self.index_path())),
                Err(fs::TryLockError::Error(e)) => return Err(self.io(&path, e)),
            }
        }
        Err(GalleryError::InUse(self.index_path()))
    }
}

#[cfg(feature = "gallery-import")]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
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

fn render_index(pictures: &[Picture]) -> String {
    let mut sorted: Vec<&Picture> = pictures.iter().collect();
    sorted.sort_by_key(|p| p.number);
    let rows: Vec<Value> = sorted
        .iter()
        .map(|p| {
            let keywords: Vec<Value> = p.keywords.iter().map(|k| json!({"t": k.text, "m": k.manual, "p": k.pinyin, "i": k.initials})).collect();
            json!({
                "id": p.id, "n": p.number, "title": p.title, "kw": keywords, "kind": p.kind.extension(),
                "bytes": p.bytes, "w": p.width, "h": p.height, "created": p.created, "uses": p.uses, "last": p.last_used,
            })
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&json!({"v": VERSION, "pictures": rows})).unwrap_or_default();
    text.push('\n');
    text
}

fn parse_index(text: &str) -> Option<Vec<Picture>> {
    let root: Value = serde_json::from_str(text).ok()?;
    if root.get("v")?.as_u64()? != VERSION {
        return None;
    }
    let mut out: Vec<Picture> = Vec::new();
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
            let text = k.get("t")?.as_str()?.to_owned();
            let strings = |key: &str| -> Option<Vec<String>> { k.get(key)?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect() };
            // The derived forms are stored for the Gateway, which has no pinyin table; they are made again here so that a hand edit cannot leave them out of step with the word.
            let manual = strings("m")?;
            keywords.push(Keyword::build(text, manual));
        }
        out.push(Picture {
            id,
            number,
            title: row.get("title")?.as_str()?.to_owned(),
            keywords,
            kind: Kind::from_extension(row.get("kind")?.as_str()?)?,
            bytes: row.get("bytes")?.as_u64()?,
            width: u32::try_from(row.get("w")?.as_u64()?).ok()?,
            height: u32::try_from(row.get("h")?.as_u64()?).ok()?,
            created: row.get("created")?.as_u64()?,
            uses: u32::try_from(row.get("uses")?.as_u64()?).ok()?,
            last_used: row.get("last")?.as_u64()?,
        });
    }
    Some(out)
}

#[cfg(all(test, feature = "gallery-import"))]
mod tests {
    use super::*;
    use crate::gallery_image::testing::picture;
    use image::ImageFormat;

    fn gallery() -> (tempfile::TempDir, Gallery) {
        let tmp = tempfile::tempdir().unwrap();
        let g = Gallery::open(tmp.path().join("images"));
        (tmp, g)
    }

    fn png(rgb: [u8; 3]) -> Vec<u8> {
        picture(ImageFormat::Png, 32, 24, rgb)
    }

    #[test]
    fn the_directory_follows_the_environment_rules() {
        assert_eq!(images_dir_from(Some("/x"), Some("/d"), Some("/h")), Some(PathBuf::from("/x")));
        #[cfg(not(windows))]
        {
            assert_eq!(images_dir_from(None, Some("/d"), Some("/h")), Some(PathBuf::from("/d/pinshuo/images")));
            assert_eq!(images_dir_from(Some(""), None, Some("/h")), Some(PathBuf::from("/h/.local/share/pinshuo/images")));
            assert_eq!(images_dir_from(None, None, None), None);
        }
    }

    #[test]
    fn a_missing_gallery_is_empty_and_reading_makes_nothing() {
        let (_t, g) = gallery();
        assert!(g.list().unwrap().is_empty());
        assert!(!g.dir().exists());
    }

    #[test]
    fn adding_gives_the_smallest_free_number_and_keeps_files_and_a_thumbnail() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([255, 0, 0]), Some("red cat.png")).unwrap();
        let b = g.add_bytes(&png([0, 255, 0]), Some("green.png")).unwrap();
        assert_eq!((a.number, b.number), (1, 2));
        assert_eq!(a.title, "red cat");
        assert_eq!(a.id.len(), 16);
        assert!(g.file_path(&a).is_file() && g.thumbnail_path(&a).is_file());
        // a freed number is used again, the smallest first
        g.remove(&a.id).unwrap();
        let c = g.add_bytes(&png([0, 0, 255]), None).unwrap();
        assert_eq!(c.number, 1);
        assert_eq!(c.title, "");
        let list = g.list().unwrap();
        assert_eq!(list.iter().map(|p| p.number).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn the_same_picture_is_not_added_twice() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([9, 9, 9]), Some("one")).unwrap();
        match g.add_bytes(&png([9, 9, 9]), Some("two")) {
            Err(GalleryError::Duplicate { id, number, title }) => assert_eq!((id, number, title.as_str()), (a.id.clone(), 1, "one")),
            other => panic!("{other:?}"),
        }
        assert_eq!(g.list().unwrap().len(), 1);
        // what is compared is the stored picture, so a picture that comes out as the same PNG is the same picture whatever its format was
        assert!(matches!(g.add_bytes(&picture(ImageFormat::Jpeg, 32, 24, [9, 9, 9]), None), Err(GalleryError::Duplicate { .. })));
        assert!(g.add_bytes(&png([200, 9, 9]), None).is_ok());
    }

    #[test]
    fn a_refused_picture_changes_nothing() {
        let (_t, g) = gallery();
        assert!(matches!(g.add_bytes(b"not a picture", Some("x")), Err(GalleryError::Refused(Refusal::UnsupportedType))));
        assert!(!g.index_path().exists());
        assert_eq!(GalleryError::Refused(Refusal::Damaged).code(), "damaged");
    }

    #[test]
    fn a_file_is_added_by_its_path_and_the_title_comes_from_its_name() {
        let (t, g) = gallery();
        let path = t.path().join("晚安.png");
        fs::write(&path, png([1, 2, 3])).unwrap();
        let p = g.add_file(&path).unwrap();
        assert_eq!(p.title, "晚安");
        assert!(matches!(g.add_file(&t.path().join("none.png")), Err(GalleryError::Io { .. })));
        assert!(matches!(g.add_file(t.path()), Err(GalleryError::Refused(Refusal::UnsupportedType))));
    }

    #[test]
    fn edit_changes_title_number_and_keywords() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), Some("a")).unwrap();
        let b = g.add_bytes(&png([2, 2, 2]), Some("b")).unwrap();
        let edited = g.edit(&a.id, &Edit { title: Some("  晚安猫 ".into()), number: Some(7), keywords: Some(vec!["晚安".into(), "猫".into(), "晚安".into()]) }).unwrap();
        assert_eq!((edited.title.as_str(), edited.number), ("晚安猫", 7));
        assert_eq!(edited.keywords.len(), 2);
        assert!(edited.keywords[0].matches_letters("wanan") && edited.keywords[0].matches_letters("wa") && !edited.keywords[0].matches_letters("wana"));
        assert_eq!(g.by_number(7).unwrap().id, a.id);
        assert_eq!(g.get(&b.id).unwrap().number, 2);
        // the keywords are in the stored index with their pinyin, for the Gateway
        let text = fs::read_to_string(g.index_path()).unwrap();
        assert!(text.contains("wanan"), "{text}");
    }

    #[test]
    fn a_number_in_use_is_refused_naming_its_owner_and_can_be_swapped() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), Some("first")).unwrap();
        let b = g.add_bytes(&png([2, 2, 2]), Some("second")).unwrap();
        match g.edit(&b.id, &Edit { number: Some(1), ..Edit::default() }) {
            Err(GalleryError::NumberTaken { number, owner, owner_title }) => assert_eq!((number, owner, owner_title.as_str()), (1, a.id.clone(), "first")),
            other => panic!("{other:?}"),
        }
        // keeping its own number is not a conflict
        assert!(g.edit(&a.id, &Edit { number: Some(1), ..Edit::default() }).is_ok());
        g.swap_numbers(&a.id, &b.id).unwrap();
        assert_eq!((g.get(&a.id).unwrap().number, g.get(&b.id).unwrap().number), (2, 1));
        assert!(matches!(g.edit(&a.id, &Edit { number: Some(0), ..Edit::default() }), Err(GalleryError::BadNumber)));
        assert!(matches!(g.edit(&a.id, &Edit { number: Some(MAX_NUMBER + 1), ..Edit::default() }), Err(GalleryError::BadNumber)));
    }

    #[test]
    fn bad_titles_and_keywords_are_refused_before_anything_is_written() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), Some("a")).unwrap();
        let before = fs::read(g.index_path()).unwrap();
        assert!(matches!(g.edit(&a.id, &Edit { title: Some("x".repeat(MAX_TITLE_CHARS + 1)), ..Edit::default() }), Err(GalleryError::BadTitle)));
        assert!(matches!(g.edit(&a.id, &Edit { title: Some("a\nb".into()), ..Edit::default() }), Err(GalleryError::BadTitle)));
        assert!(matches!(g.edit(&a.id, &Edit { keywords: Some(vec!["a b".into()]), ..Edit::default() }), Err(GalleryError::Keyword(KeywordError::BadCharacter))));
        assert!(matches!(g.edit("nope", &Edit::default()), Err(GalleryError::NoSuchPicture)));
        assert_eq!(fs::read(g.index_path()).unwrap(), before);
    }

    #[test]
    fn removing_deletes_the_files() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), None).unwrap();
        let (file, thumb) = (g.file_path(&a), g.thumbnail_path(&a));
        g.remove(&a.id).unwrap();
        assert!(!file.exists() && !thumb.exists());
        assert!(g.list().unwrap().is_empty());
        assert!(matches!(g.remove(&a.id), Err(GalleryError::NoSuchPicture)));
    }

    #[test]
    fn a_use_is_counted() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), None).unwrap();
        g.record_use(&a.id).unwrap();
        g.record_use(&a.id).unwrap();
        let a = g.get(&a.id).unwrap();
        assert_eq!(a.uses, 2);
        assert!(a.last_used > 0);
    }

    #[test]
    fn an_unreadable_index_is_never_overwritten() {
        let (_t, g) = gallery();
        g.add_bytes(&png([1, 1, 1]), None).unwrap();
        fs::write(g.index_path(), "{ this is not the index").unwrap();
        assert!(matches!(g.list(), Err(GalleryError::Unreadable(_))));
        assert!(matches!(g.add_bytes(&png([2, 2, 2]), None), Err(GalleryError::Unreadable(_))));
        assert_eq!(fs::read_to_string(g.index_path()).unwrap(), "{ this is not the index");
        // two pictures with the same number are as bad as junk
        fs::write(g.index_path(), r#"{"v":1,"pictures":[{"id":"aa","n":1,"title":"","kw":[],"kind":"png","bytes":1,"w":1,"h":1,"created":0,"uses":0,"last":0},{"id":"bb","n":1,"title":"","kw":[],"kind":"png","bytes":1,"w":1,"h":1,"created":0,"uses":0,"last":0}]}"#).unwrap();
        assert!(matches!(g.list(), Err(GalleryError::Unreadable(_))));
    }

    #[test]
    fn writing_is_refused_while_another_writer_holds_the_lock_but_reading_is_not() {
        let (_t, g) = gallery();
        g.add_bytes(&png([1, 1, 1]), None).unwrap();
        let held = g.lock().unwrap();
        assert!(matches!(g.add_bytes(&png([2, 2, 2]), None), Err(GalleryError::InUse(_))));
        assert_eq!(g.list().unwrap().len(), 1);
        drop(held);
        assert!(g.add_bytes(&png([2, 2, 2]), None).is_ok());
    }

    #[test]
    fn the_index_round_trips_with_pinyin_and_manual_spellings() {
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), Some("x")).unwrap();
        g.edit(&a.id, &Edit { keywords: Some(vec!["鸡你太美=jntm".into(), "ok".into()]), ..Edit::default() }).unwrap();
        let again = g.get(&a.id).unwrap();
        assert_eq!(again.keywords[0].spec(), "鸡你太美=jntm");
        assert!(again.keywords[0].matches_letters("jntm") && again.keywords[0].matches_letters("jinitaimei"));
        assert!(again.keywords[1].matches_text("OK"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(g.index_path()).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(g.file_path(&again)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn the_gateways_reader_sees_what_the_library_wrote() {
        use crate::gallery_read;
        let (_t, g) = gallery();
        let a = g.add_bytes(&png([1, 1, 1]), Some("猫")).unwrap();
        let b = g.add_bytes(&png([2, 2, 2]), Some("狗")).unwrap();
        g.edit(&a.id, &Edit { keywords: Some(vec!["开心".into(), "还没=haimei".into()]), ..Edit::default() }).unwrap();
        g.edit(&b.id, &Edit { number: Some(7), ..Edit::default() }).unwrap();
        let written = g.list().unwrap();
        let read = gallery_read::read(g.dir()).unwrap();
        assert_eq!(read.len(), written.len());
        for (w, r) in written.iter().zip(&read) {
            assert_eq!((&w.id, w.number, &w.title, w.kind), (&r.id, r.number, &r.title, r.kind));
            assert_eq!(w.keywords, r.keywords, "the stored forms are the derived ones");
            assert_eq!(g.file_path(w), gallery_read::file_path(g.dir(), r));
            assert_eq!(g.thumbnail_path(w), gallery_read::thumbnail_path(g.dir(), r));
        }
        assert!(gallery_read::index_modified(g.dir()).is_some());
    }
}
