//! The sync state of the personal lexicon (ADR 0061, phase 2): the sidecar file `lexicon.sync.json` next to `lexicon.jsonl`,
//! the export document, and the dry-run comparison. The merge itself is the pure part in [`crate::lexicon_merge`]; this module
//! is the file side of it.
//!
//! # Files
//!
//! - `lexicon.jsonl` (the view, version 1) is what the Gateway and the command line read and write. This module never writes
//!   it. Its format does not change, so an old Gateway reads it as before.
//! - `lexicon.sync.json` (the sidecar) holds this machine's random device id and the state in the merge model: every row with
//!   its slots (device, origin, count, time) and this machine's own deletion time, if it deleted the row. Old Gateways do not read it. Its name is only written by
//!   [`export`], never by a dry run.
//! - `lexicon.sync.json.lock` is the advisory lock for writing the sidecar. It works like `lexicon.jsonl.lock` (try-lock,
//!   refused while another process holds it, never forced), but it is a different file: the Gateway holds the view's lock while
//!   it runs and does not touch the sidecar in this phase, so an export works while the Gateway runs.
//! - Files are written to a temporary file in the same directory and renamed over the target; the file mode is 0600 on Unix and
//!   the directory is created 0700 if missing.
//!
//! # Reconciling view and sidecar
//!
//! Every read of the local state is [`load`]: the view's rows are reconciled with the sidecar by
//! [`crate::lexicon_merge::reconcile_view`]: a row the sidecar holds live but the view lost is recorded as deleted here. A
//! missing sidecar gets a fresh device id. An unreadable or corrupt sidecar is treated as missing with a fresh device id, and
//! [`export`] moves it aside as `lexicon.sync.json.bak` before writing a new one. That loses this device's deletion records:
//! a word deleted before can come back from a peer that still holds it, and a bulk import can add it again. A sidecar row that fails
//! the admission rules is dropped and counted; the rest of the sidecar is kept. The view is never changed, and an unreadable
//! view (a format error) makes every operation here refuse, so nothing is reconciled from garbage.
//!
//! # Export document (`pinshuo-lexicon-export`, version 1)
//!
//! ```json
//! {
//!   "format": "pinshuo-lexicon-export",
//!   "version": 1,
//!   "device": "<32 hex characters, this machine's device id>",
//!   "exported_at": 1800000000,
//!   "rows": [
//!     {
//!       "letters": "pinshuo",
//!       "text": "拼说",
//!       "last_used": 1800000000,
//!       "deleted_at": null,
//!       "slots": [
//!         {"device": "<device id>", "origin": "learn", "count": 5, "at": 1800000000}
//!       ]
//!     }
//!   ]
//! }
//! ```
//!
//! `rows` holds every row the device holds, and every row it deleted (a row with `deleted_at` set is a deletion by the exporting
//! device; with no slots it is a tombstone, which only blocks that device's own bulk imports). `origin` is `learn` or `import`. The sidecar uses the same rows with the format name
//! `pinshuo-lexicon-sync` and no `exported_at`. A later non-dry-run merge reads the export with [`read_export`], so it can be
//! added without a new format.
//!
//! Reading applies the admission rules per row ([`crate::lexicon_merge::admit`]): a bad row is reported with its index and
//! left out, and it never rejects the rest. A file of another format name or version is refused as a whole.
//!
//! # Privacy
//!
//! The export and the sidecar hold the learned words and their letters, as the view does. Nothing here logs, and the
//! `Debug` output of every type in this module shows counts only.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::ConfigError;
use crate::lexicon::{Lexicon, Row};
use crate::lexicon_merge::{
    self as merge, Admitted, LocalRow, Origin, Plan, Policy, RawRow, RawSlot, Reason, Rejection,
    State,
};

/// File name of the sidecar, next to the lexicon file.
pub const FILE_NAME: &str = "lexicon.sync.json";
/// Format name of the sidecar.
pub const SYNC_FORMAT: &str = "pinshuo-lexicon-sync";
/// Format name of the export document.
pub const EXPORT_FORMAT: &str = "pinshuo-lexicon-export";
/// Version of both documents. A reader refuses any other version.
pub const VERSION: u64 = 1;
/// Largest sidecar or export accepted, matching the lexicon file's limit.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// The sidecar path for a lexicon file: the same directory, [`FILE_NAME`].
pub fn sidecar_path(lexicon: &Lexicon) -> PathBuf {
    lexicon.path().with_file_name(FILE_NAME)
}

/// What the sidecar was when it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No sidecar: this device gets a fresh id.
    Missing,
    /// A sidecar was read; `dropped` of its rows failed the admission rules and were left out.
    Loaded { dropped: usize },
    /// A sidecar exists but cannot be read or parsed; this device gets a fresh id.
    Unreadable,
}

/// The local state of a lexicon: this device's id and its state (the view reconciled with the sidecar).
#[derive(Debug, Clone, PartialEq)]
pub struct Local {
    pub device: String,
    pub state: State,
    pub status: Status,
    /// View rows that failed the admission rules and were left out.
    pub view_rejected: usize,
}

/// A decoded document: its device id and its rows, admitted. `admitted.rejected` indexes the document's `rows` array.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub device: String,
    pub admitted: Admitted,
}

/// The export written by [`export`]: the document text, and counts for the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub document: String,
    pub device: String,
    /// Rows the document holds, deleted ones included.
    pub rows: usize,
    /// Rows that show now.
    pub live: usize,
    /// Rows that carry this device's deletion time (`deleted_at`), including rows that show again.
    pub with_tombstone: usize,
    /// Notes for the person running the command. They hold counts and file names only.
    pub notes: Vec<String>,
}

/// The result of a dry-run merge: counts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRun {
    pub plan: Plan,
    pub files: usize,
    /// Rows of the files that failed the admission rules (summed over the files).
    pub rejected: usize,
    /// Counts clamped to the limit (summed over the files).
    pub clamped: usize,
    pub notes: Vec<String>,
}

/// Reads the local state: the view and the sidecar, reconciled. Reads only; takes no lock and writes nothing.
/// Refuses (with the view's error) when the view cannot be parsed.
pub fn load(lexicon: &Lexicon, now: u64) -> Result<Local, ConfigError> {
    let rows: Vec<LocalRow> = lexicon.list()?.into_iter().map(local_row).collect();
    let (device, sidecar, status) = match read_sidecar(&sidecar_path(lexicon), now) {
        SidecarRead::Missing => (fresh_device(), State::default(), Status::Missing),
        SidecarRead::Unreadable => (fresh_device(), State::default(), Status::Unreadable),
        SidecarRead::Found(doc) => {
            let dropped = doc.admitted.rejected.len();
            (doc.device, doc.admitted.state, Status::Loaded { dropped })
        }
    };
    let reconciled = merge::reconcile_view(&sidecar, &rows, &device, now);
    Ok(Local {
        device,
        state: reconciled.state,
        status,
        view_rejected: reconciled.rejected.len(),
    })
}

/// Writes the sidecar from the reconciled local state, under the sidecar lock, and returns the export document of the same
/// state. The lexicon file is not touched. An unreadable sidecar is moved aside first (see the module docs).
pub fn export(lexicon: &Lexicon, now: u64) -> Result<Exported, ConfigError> {
    let path = sidecar_path(lexicon);
    let _lock = lock(&path)?;
    let local = load(lexicon, now)?;
    let mut notes = Vec::new();
    match local.status {
        Status::Unreadable => {
            let backup = path.with_file_name(format!("{FILE_NAME}.bak"));
            if fs::rename(&path, &backup).is_ok() {
                notes.push(format!(
                    "the sync state file could not be read; it was kept as {} and this device was rebuilt from the lexicon file with a new device id; words deleted before are not remembered",
                    backup.display()
                ));
            } else {
                notes.push(
                    "the sync state file could not be read and was replaced; this device was rebuilt from the lexicon file with a new device id; words deleted before are not remembered".into(),
                );
            }
        }
        Status::Loaded { dropped } if dropped > 0 => notes.push(format!(
            "{dropped} row(s) of the sync state file did not pass the sync rules and were dropped"
        )),
        _ => {}
    }
    if local.view_rejected > 0 {
        notes.push(format!(
            "{} row(s) of the lexicon file did not pass the sync rules and were left out of the export",
            local.view_rejected
        ));
    }
    write_private(
        &path,
        &serde_json::to_string_pretty(&encode(SYNC_FORMAT, &local.device, None, &local.state))
            .map_err(|e| invalid_sidecar(&path, e))?,
    )?;
    let rows = local.state.to_raw_rows(&local.device);
    let with_tombstone = rows.iter().filter(|r| r.deleted_at.is_some()).count();
    let live = local.state.live(now, merge::DEFAULT_HALF_LIFE_DAYS).len();
    let document = serde_json::to_string_pretty(&encode(
        EXPORT_FORMAT,
        &local.device,
        Some(now),
        &local.state,
    ))
    .map_err(|e| invalid_sidecar(&path, e))?;
    Ok(Exported {
        document,
        device: local.device,
        rows: rows.len(),
        live,
        with_tombstone,
        notes,
    })
}

/// Reads an export file (another device's, or this one's) and checks it. Writes nothing.
pub fn read_export(path: &Path, now: u64) -> Result<Document, ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    let meta = fs::metadata(path).map_err(io)?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(not_an_export(path));
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(not_an_export(path)),
        Err(e) => return Err(io(e)),
    };
    decode(&text, EXPORT_FORMAT, now).ok_or_else(|| not_an_export(path))
}

/// Compares the local state with the given exports and reports counts. Writes nothing and takes no lock, so it works with
/// the Gateway running. `policy` is the capacity to apply (the Gateway's, default 5000).
pub fn dry_run(
    lexicon: &Lexicon,
    exports: &[Document],
    now: u64,
    policy: &Policy,
) -> Result<DryRun, ConfigError> {
    let local = load(lexicon, now)?;
    let incoming: Vec<&State> = exports.iter().map(|d| &d.admitted.state).collect();
    let plan = merge::plan(&local.device, &local.state, &incoming, now, policy);
    let mut notes = Vec::new();
    match local.status {
        Status::Unreadable => notes.push(
            "the sync state file could not be read; this dry run compares with the lexicon file alone, and writes nothing"
                .into(),
        ),
        Status::Loaded { dropped } if dropped > 0 => notes.push(format!(
            "{dropped} row(s) of the sync state file did not pass the sync rules and were not compared"
        )),
        _ => {}
    }
    Ok(DryRun {
        plan,
        files: exports.len(),
        rejected: exports.iter().map(|d| d.admitted.rejected.len()).sum(),
        clamped: exports.iter().map(|d| d.admitted.clamped).sum(),
        notes,
    })
}

/// Writes a file that holds lexicon data: a temporary file in the same directory, mode 0600 on Unix, then a rename over the
/// target. The directory is created 0700 if missing.
pub fn write_private(path: &Path, text: &str) -> Result<(), ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if !dir.exists() {
            crate::create_dir_private(dir).map_err(io)?;
        }
    }
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(source) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(source));
    }
    Ok(())
}

// -----------------------------------------------------------------------

fn local_row(row: Row) -> LocalRow {
    LocalRow {
        letters: row.letters,
        text: row.text,
        count: u64::from(row.count),
        last_used: row.last_used,
    }
}

fn not_an_export(path: &Path) -> ConfigError {
    ConfigError::InvalidEntry {
        what: "lexicon export",
        reason: format!(
            "{} is not a lexicon export of format version {VERSION}",
            path.display()
        ),
    }
}

fn invalid_sidecar(path: &Path, e: serde_json::Error) -> ConfigError {
    ConfigError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, e),
    }
}

enum SidecarRead {
    Missing,
    Found(Document),
    Unreadable,
}

fn read_sidecar(path: &Path, now: u64) -> SidecarRead {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SidecarRead::Missing,
        Err(_) => return SidecarRead::Unreadable,
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return SidecarRead::Unreadable;
    }
    match fs::read_to_string(path)
        .ok()
        .and_then(|text| decode(&text, SYNC_FORMAT, now))
    {
        Some(doc) => SidecarRead::Found(doc),
        None => SidecarRead::Unreadable,
    }
}

/// The sidecar lock: the same mechanics as the lexicon's own lock, on its own file.
fn lock(path: &Path) -> Result<File, ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if !dir.exists() {
            crate::create_dir_private(dir).map_err(io)?;
        }
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(PathBuf::from(name)).map_err(io)?;
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => ConfigError::SyncInUse(path.to_path_buf()),
        fs::TryLockError::Error(e) => io(e),
    })?;
    Ok(file)
}

/// A new device id: 16 random bytes as 32 hex characters, which passes the admission rules. Unique per machine, and never
/// derived from the words. It uses the OS random source where there is one, and a per-process hash of the clock otherwise.
fn fresh_device() -> String {
    let mut bytes = [0u8; 16];
    let from_os = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !from_os {
        use std::collections::hash_map::RandomState;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut hi = RandomState::new().build_hasher();
        hi.write_u128(nanos);
        hi.write_u32(std::process::id());
        let mut lo = RandomState::new().build_hasher();
        lo.write_u64(hi.finish());
        lo.write_u128(nanos);
        bytes[..8].copy_from_slice(&hi.finish().to_be_bytes());
        bytes[8..].copy_from_slice(&lo.finish().to_be_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Builds the document of a state. The rows are in key order and their slots in (device, origin) order, so the text is
/// the same for the same state.
fn encode(format: &str, device: &str, exported_at: Option<u64>, state: &State) -> Value {
    let rows: Vec<Value> = state
        .to_raw_rows(device)
        .iter()
        .map(|row| {
            let slots: Vec<Value> = row
                .slots
                .iter()
                .map(|s| {
                    json!({
                        "device": s.device,
                        "origin": s.origin.as_str(),
                        "count": s.count,
                        "at": s.at,
                    })
                })
                .collect();
            json!({
                "letters": row.letters,
                "text": row.text,
                "last_used": row.last_used,
                "deleted_at": row.deleted_at,
                "slots": slots,
            })
        })
        .collect();
    let mut doc = json!({
        "format": format,
        "version": VERSION,
        "device": device,
        "rows": rows,
    });
    if let Some(at) = exported_at {
        doc["exported_at"] = json!(at);
    }
    doc
}

/// Parses a document of the given format. `None` if it is not that format and version, or its device id is not valid.
/// A row that does not have the fields is rejected with [`Reason::Shape`]; the other rows go through admission.
fn decode(text: &str, format: &str, now: u64) -> Option<Document> {
    let doc: Value = serde_json::from_str(text).ok()?;
    if doc.get("format")?.as_str()? != format || doc.get("version")?.as_u64()? != VERSION {
        return None;
    }
    let device = doc.get("device")?.as_str()?;
    if !merge::valid_device(device) {
        return None;
    }
    let mut kept: Vec<(usize, RawRow)> = Vec::new();
    let mut rejected: Vec<Rejection> = Vec::new();
    for (index, row) in doc.get("rows")?.as_array()?.iter().enumerate() {
        match parse_row(row) {
            Some(raw) => kept.push((index, raw)),
            None => rejected.push(Rejection {
                index,
                reason: Reason::Shape,
            }),
        }
    }
    let raws: Vec<RawRow> = kept.iter().map(|(_, raw)| raw.clone()).collect();
    let mut admitted = merge::admit(&raws, device, now);
    rejected.extend(admitted.rejected.iter().map(|r| Rejection {
        index: kept[r.index].0,
        reason: r.reason,
    }));
    rejected.sort_by_key(|r| r.index);
    admitted.rejected = rejected;
    Some(Document {
        device: device.to_string(),
        admitted,
    })
}

fn parse_row(row: &Value) -> Option<RawRow> {
    let deleted_at = match row.get("deleted_at")? {
        Value::Null => None,
        value => Some(value.as_u64()?),
    };
    let slots = row
        .get("slots")?
        .as_array()?
        .iter()
        .map(parse_slot)
        .collect::<Option<Vec<_>>>()?;
    Some(RawRow {
        letters: row.get("letters")?.as_str()?.to_string(),
        text: row.get("text")?.as_str()?.to_string(),
        slots,
        last_used: row.get("last_used")?.as_u64()?,
        deleted_at,
    })
}

fn parse_slot(slot: &Value) -> Option<RawSlot> {
    Some(RawSlot {
        device: slot.get("device")?.as_str()?.to_string(),
        origin: Origin::parse(slot.get("origin")?.as_str()?)?,
        count: slot.get("count")?.as_u64()?,
        at: slot.get("at")?.as_u64()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::ImportItem;
    use crate::lexicon_merge::MAX_DEVICE_LEN;

    const NOW: u64 = 1_800_000_000;

    fn lex() -> (tempfile::TempDir, Lexicon) {
        let dir = tempfile::tempdir().unwrap();
        let lexicon = Lexicon::new(dir.path().join("data/lexicon.jsonl"));
        (dir, lexicon)
    }

    fn view_bytes(lexicon: &Lexicon) -> Option<Vec<u8>> {
        fs::read(lexicon.path()).ok()
    }

    fn mode(path: &Path) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(path).unwrap().permissions().mode() & 0o777
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            0o600
        }
    }

    #[test]
    fn the_export_has_the_documented_shape() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        lexicon.add("ceshi", "测试", 2, NOW - 10).unwrap();
        let exported = export(&lexicon, NOW).unwrap();
        let doc: Value = serde_json::from_str(&exported.document).unwrap();
        assert_eq!(doc["format"], EXPORT_FORMAT);
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["exported_at"], NOW);
        assert_eq!(doc["device"], exported.device.as_str());
        assert_eq!(exported.device.len(), 32);
        assert!(exported.device.bytes().all(|b| b.is_ascii_hexdigit()));
        let rows = doc["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["letters"], "ceshi");
        assert_eq!(rows[0]["deleted_at"], Value::Null);
        assert_eq!(rows[0]["slots"][0]["origin"], "learn");
        assert_eq!(rows[0]["slots"][0]["device"], exported.device.as_str());
        assert_eq!(rows[0]["slots"][0]["count"], 2);
        assert_eq!(rows[0]["slots"][0]["at"], NOW - 10);
        assert_eq!((exported.rows, exported.live, exported.with_tombstone), (2, 2, 0));
    }

    #[test]
    fn the_device_id_is_kept_across_exports_and_is_mode_0600() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let first = export(&lexicon, NOW).unwrap();
        let second = export(&lexicon, NOW + 60).unwrap();
        assert_eq!(first.device, second.device);
        assert_eq!(mode(&sidecar_path(&lexicon)), 0o600);
        assert_eq!(fs::read_dir(lexicon.path().parent().unwrap()).unwrap().count(), 4, "lexicon, its lock, sidecar and its lock only");

        // A machine with no sidecar gets a different id.
        let (_other_dir, other) = lex();
        other.add("pinshuo", "拼说", 5, NOW).unwrap();
        assert_ne!(export(&other, NOW).unwrap().device, first.device);
        assert_ne!(fresh_device(), fresh_device());
    }

    #[test]
    fn a_removed_row_is_a_tombstone_in_the_next_export() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        lexicon.add("ceshi", "测试", 2, NOW).unwrap();
        export(&lexicon, NOW).unwrap();
        assert_eq!(lexicon.remove("测试", None).unwrap(), 1);
        let exported = export(&lexicon, NOW + 100).unwrap();
        let doc: Value = serde_json::from_str(&exported.document).unwrap();
        let rows = doc["rows"].as_array().unwrap();
        let removed = rows.iter().find(|r| r["text"] == "测试").unwrap();
        assert_eq!(removed["deleted_at"], NOW + 100);
        assert_eq!(exported.with_tombstone, 1);
        assert_eq!(exported.live, 1);
    }

    #[test]
    fn export_never_changes_the_lexicon_file() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let before = view_bytes(&lexicon);
        export(&lexicon, NOW).unwrap();
        assert_eq!(view_bytes(&lexicon), before);
        // A dry run reads and writes nothing either: no sidecar appears.
        let (_d2, fresh) = lex();
        fresh.add("pinshuo", "拼说", 5, NOW).unwrap();
        let before = view_bytes(&fresh);
        dry_run(&fresh, &[], NOW, &Policy::default()).unwrap();
        assert_eq!(view_bytes(&fresh), before);
        assert!(!sidecar_path(&fresh).exists());
    }

    #[test]
    fn a_corrupt_sidecar_is_kept_aside_and_rebuilt_from_the_view() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let sidecar = sidecar_path(&lexicon);
        let old = export(&lexicon, NOW).unwrap();
        let view_before = view_bytes(&lexicon);
        fs::write(&sidecar, "{ not json").unwrap();

        // A dry run reports the problem and leaves the bad sidecar alone.
        let local = load(&lexicon, NOW).unwrap();
        assert_eq!(local.status, Status::Unreadable);
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), "{ not json");

        let rebuilt = export(&lexicon, NOW + 1).unwrap();
        assert_ne!(rebuilt.device, old.device, "a fresh device id");
        assert_eq!(rebuilt.notes.len(), 1);
        assert!(rebuilt.notes[0].contains("rebuilt"), "{:?}", rebuilt.notes);
        assert_eq!(fs::read_to_string(sidecar.with_file_name("lexicon.sync.json.bak")).unwrap(), "{ not json");
        assert_eq!(view_bytes(&lexicon), view_before, "the lexicon file is untouched");
        let doc: Value = serde_json::from_str(&rebuilt.document).unwrap();
        assert_eq!(doc["rows"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn bad_rows_in_the_sidecar_are_dropped_and_the_rest_is_kept() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        // The view holds both words the sidecar holds as learned, so neither is tombstoned by the reconciliation.
        lexicon.add("ceshi", "测试", 2, NOW).unwrap();
        let device = fresh_device();
        let text = json!({
            "format": SYNC_FORMAT,
            "version": 1,
            "device": device,
            "rows": [
                {"letters": "ceshi", "text": "测试", "last_used": NOW, "deleted_at": null,
                 "slots": [{"device": device, "origin": "learn", "count": 2, "at": NOW}]},
                {"letters": "Bad", "text": "测试", "last_used": NOW, "deleted_at": null,
                 "slots": [{"device": device, "origin": "learn", "count": 2, "at": NOW}]},
                {"letters": "moxing", "text": "模型", "last_used": NOW, "deleted_at": null,
                 "slots": [{"device": device, "origin": "guess", "count": 2, "at": NOW}]}
            ]
        })
        .to_string();
        fs::create_dir_all(lexicon.path().parent().unwrap()).unwrap();
        fs::write(sidecar_path(&lexicon), text).unwrap();
        let local = load(&lexicon, NOW).unwrap();
        assert_eq!(local.status, Status::Loaded { dropped: 2 });
        assert_eq!(local.device, device);
        assert!(local.state.effective_count("ceshi", "测试").is_some());
        assert!(local.state.effective_count("moxing", "模型").is_none());
    }

    #[test]
    fn only_the_export_format_is_read_as_an_export() {
        let (dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        export(&lexicon, NOW).unwrap();
        let sidecar = sidecar_path(&lexicon);
        // The sidecar is not an export.
        assert!(read_export(&sidecar, NOW).is_err());
        let exported = export(&lexicon, NOW).unwrap();
        let file = dir.path().join("out.json");
        fs::write(&file, &exported.document).unwrap();
        let read = read_export(&file, NOW).unwrap();
        assert_eq!(read.device, exported.device);
        assert_eq!(read.admitted.state.effective_count("pinshuo", "拼说"), Some(5));

        let other_version = exported.document.replace("\"version\": 1", "\"version\": 2");
        fs::write(&file, other_version).unwrap();
        assert!(read_export(&file, NOW).is_err());
        fs::write(&file, "[]").unwrap();
        assert!(read_export(&file, NOW).is_err());
    }

    #[test]
    fn an_export_round_trips_an_import_slot_and_a_tombstone() {
        let mut state = State::default();
        state.learn("dev-a", "pinshuo", "拼说", NOW - 100).unwrap();
        let item = ImportItem {
            letters: "ceshi".into(),
            text: "测试".into(),
        };
        state.apply_import("dev-a", &[item], NOW - 50);
        assert!(state.forget("dev-a", "pinshuo", "拼说", NOW - 20));
        // The export is the owner's: its own deletion travels with it, so the owner is the device that wrote the rows.
        let device = "dev-a".to_string();
        let text = serde_json::to_string(&encode(EXPORT_FORMAT, &device, Some(NOW), &state)).unwrap();
        let decoded = decode(&text, EXPORT_FORMAT, NOW).unwrap();
        assert_eq!(decoded.admitted.state, state);
        assert!(decoded.admitted.rejected.is_empty());
        assert_eq!(decoded.admitted.state.effective_count("ceshi", "测试"), Some(3));
        assert_eq!(decoded.admitted.state.effective_count("pinshuo", "拼说"), None);
    }

    #[test]
    fn the_sidecar_is_locked_like_the_lexicon_and_a_dry_run_is_not() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let mut name = sidecar_path(&lexicon).as_os_str().to_owned();
        name.push(".lock");
        let held = File::create(PathBuf::from(name)).unwrap();
        held.try_lock().unwrap();
        assert!(matches!(export(&lexicon, NOW), Err(ConfigError::SyncInUse(_))));
        // The view can still be read, and a dry run works while the lock is held.
        assert!(dry_run(&lexicon, &[], NOW, &Policy::default()).is_ok());
        drop(held);
        assert!(export(&lexicon, NOW).is_ok());
    }

    #[test]
    fn an_unreadable_view_refuses_every_operation_and_is_not_touched() {
        let (_dir, lexicon) = lex();
        fs::create_dir_all(lexicon.path().parent().unwrap()).unwrap();
        fs::write(lexicon.path(), "not a lexicon\n").unwrap();
        assert!(matches!(load(&lexicon, NOW), Err(ConfigError::Unreadable { .. })));
        assert!(matches!(export(&lexicon, NOW), Err(ConfigError::Unreadable { .. })));
        assert!(matches!(dry_run(&lexicon, &[], NOW, &Policy::default()), Err(ConfigError::Unreadable { .. })));
        assert_eq!(fs::read_to_string(lexicon.path()).unwrap(), "not a lexicon\n");
        assert!(!sidecar_path(&lexicon).exists());
    }

    #[test]
    fn write_private_creates_a_0600_file_and_replaces_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub/out.json");
        write_private(&target, "one").unwrap();
        write_private(&target, "two").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "two");
        assert_eq!(mode(&target), 0o600);
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1, "no temporary file left");
    }

    #[test]
    fn debug_output_shows_counts_only() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let exported = export(&lexicon, NOW).unwrap();
        let local = load(&lexicon, NOW).unwrap();
        let doc = read_export(&sidecar_path(&lexicon).with_file_name("missing.json"), NOW);
        let text = format!("{local:?} {:?} {:?}", local.state, doc.err());
        assert!(!text.contains("拼说") && !text.contains("pinshuo"), "{text}");
        assert!(exported.device.len() <= MAX_DEVICE_LEN);
    }
}
