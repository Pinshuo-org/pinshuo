//! `pinshuo lexicon export` and `pinshuo lexicon merge --dry-run` (ADR 0061, phase 2).
//!
//! Both work on the files only and never connect to the Gateway: there is no management RPC for them yet, and neither
//! changes the lexicon file. `export` writes the sync state file `lexicon.sync.json` (this machine's device id and its
//! tombstones) and the export document; `merge --dry-run` reads other devices' exports and reports counts. The Gateway
//! flushes its learns to the lexicon file about two seconds after a change, so an export can lag by that much.
//!
//! Output holds counts only, except the export document itself, which is the explicit output. Notes go to standard error
//! when the document is on standard output, so the document stays valid JSON.

use std::path::{Path, PathBuf};

use pinshuo_config::lexicon::Lexicon;
use pinshuo_config::lexicon_merge::{Policy, DEFAULT_HALF_LIFE_DAYS};
use pinshuo_config::lexicon_sync as sync;
use serde_json::{json, Value};

/// Smallest and largest capacity the merge may apply (the Gateway's range).
pub const CAPACITY_RANGE: std::ops::RangeInclusive<usize> = 1..=100_000;

/// Writes this machine's export: to `file`, or to standard output when there is no file or it is `-`.
pub fn export(
    lexicon: &Lexicon,
    file: Option<&Path>,
    force: bool,
    now: u64,
) -> Result<(Value, String), String> {
    let target = file.filter(|p| p.as_os_str() != "-");
    if let Some(path) = target {
        if path == lexicon.path() || path == sync::sidecar_path(lexicon) {
            return Err("refusing to write the export over the lexicon file or its sync state file".into());
        }
        if path.exists() && !force {
            return Err(format!(
                "{} already exists; add --force to replace it",
                path.display()
            ));
        }
    }
    let exported = sync::export(lexicon, now).map_err(|e| e.to_string())?;
    let Some(path) = target else {
        for note in &exported.notes {
            eprintln!("pinshuo: {note}");
        }
        let value: Value = serde_json::from_str(&exported.document).map_err(|e| e.to_string())?;
        return Ok((value, exported.document));
    };
    sync::write_private(path, &exported.document).map_err(|e| e.to_string())?;
    let value = json!({
        "file": path.display().to_string(),
        "rows": exported.rows,
        "live": exported.live,
        "with_tombstone": exported.with_tombstone,
        "via": "file",
    });
    let mut text = format!(
        "exported {} rows ({} live, {} with a tombstone) to {}",
        exported.rows,
        exported.live,
        exported.with_tombstone,
        path.display()
    );
    for note in &exported.notes {
        text.push_str(&format!("\nNote: {note}"));
    }
    Ok((value, text))
}

/// Dry-run merge: reads the export files and reports what a merge would change. Writes nothing.
pub fn merge(
    lexicon: &Lexicon,
    files: &[PathBuf],
    dry_run: bool,
    capacity: usize,
    now: u64,
) -> Result<(Value, String), String> {
    if !dry_run {
        return Err(
            "applying a merge is not available yet; add --dry-run to see what it would change (ADR 0061, phase 2)"
                .into(),
        );
    }
    if !CAPACITY_RANGE.contains(&capacity) {
        return Err(format!(
            "capacity must be between {} and {}",
            CAPACITY_RANGE.start(),
            CAPACITY_RANGE.end()
        ));
    }
    let documents = files
        .iter()
        .map(|file| sync::read_export(file, now))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let policy = Policy {
        half_life_days: DEFAULT_HALF_LIFE_DAYS,
        capacity,
    };
    let report = sync::dry_run(lexicon, &documents, now, &policy).map_err(|e| e.to_string())?;
    let plan = report.plan;
    let value = json!({
        "dry_run": true,
        "written": false,
        "files": report.files,
        "added": plan.added,
        "added_back": plan.added_back,
        "raised": plan.raised,
        "rejected": report.rejected,
        "evicted": plan.evicted,
        "clamped": report.clamped,
        "capacity": capacity,
        "via": "file",
    });
    let mut text = format!(
        "Dry run, nothing written: from {} file(s), {} rows added, {} added back, {} raised, {} rejected, {} evicted (capacity {capacity})",
        report.files, plan.added, plan.added_back, plan.raised, report.rejected, plan.evicted
    );
    for note in &report.notes {
        text.push_str(&format!("\nNote: {note}"));
    }
    Ok((value, text))
}
