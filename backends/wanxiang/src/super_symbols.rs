//! Drops Wanxiang's `super_symbols` translator. It only answers `/sym` and `/emoji`, which a composition here cannot start
//! with (`keymap::starts_composition` accepts letters only), yet it loads its symbol tables into every IME session.
//!
//! Unlike `auto_phrase`, this does not rewrite `wanxiang.custom.yaml`: it inserts a marked block under `patch:`,
//! so the user's comments stay and the file can still be edited.

use std::fs;

use pinshuo_backend_wanxiang::rime::RimeOptions;
use serde_yaml_ng::Value;

use crate::auto_phrase::{parse, read_optional, read_schema, write_atomic};

const BEGIN: &str = "# >>> pinshuo: super_symbols";
const END: &str = "# <<< pinshuo: super_symbols";
const ENTRY: &str = "lua_translator@*wanxiang.super_symbols";

/// The user's own part of the custom file, without the block written here. `None` when nothing of their own is left.
pub(super) fn without_block(custom: String) -> Option<String> {
    let lines: Vec<&str> = custom.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| l.trim_start().starts_with(BEGIN));
    let end = lines.iter().position(|l| l.trim_start().starts_with(END));
    let (Some(start), Some(end)) = (start, end) else {
        return Some(custom);
    };
    if start > end {
        return Some(custom);
    }
    let own: String = lines[..start]
        .iter()
        .chain(&lines[end + 1..])
        .copied()
        .collect();
    // A bare `patch:` is what is left of a file that did not exist before the block was added.
    Some(own).filter(|own| !matches!(own.trim(), "" | "patch:"))
}

/// `custom` (without the block) with the block added. `None` when there is nothing to do:
/// the scheme has no `super_symbols`, or the user patches `engine/translators` themselves.
fn with_block(schema: &str, custom: &str) -> Result<Option<String>, String> {
    let schema = parse(schema)?;
    let Some(all) = schema["engine"]["translators"].as_sequence() else {
        return Ok(None);
    };
    let keep: Vec<&Value> = all
        .iter()
        .filter(|item| item.as_str() != Some(ENTRY))
        .collect();
    if keep.len() == all.len() {
        return Ok(None);
    }
    let own_patch = parse(custom)?;
    if own_patch["patch"].as_mapping().is_some_and(|patch| {
        patch
            .keys()
            .filter_map(Value::as_str)
            .any(|key| key == "engine" || key.starts_with("engine/translators"))
    }) {
        return Ok(None);
    }
    let list =
        serde_yaml_ng::to_string(&keep).map_err(|e| format!("cannot generate custom: {e}"))?;

    let lines: Vec<&str> = custom.split_inclusive('\n').collect();
    let patch_line = lines.iter().position(|l| l.trim_end() == "patch:");
    // The block has to sit at the same depth as the entries already under `patch:`.
    let indent = patch_line
        .and_then(|at| {
            lines[at + 1..]
                .iter()
                .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        })
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .filter(|&n| n > 0)
        .unwrap_or(2);
    let pad = " ".repeat(indent);
    let mut entry = format!("{pad}engine/translators:\n");
    for line in list.lines() {
        entry.push_str(&format!("{pad}{pad}{line}\n"));
    }

    let at = patch_line.map_or(lines.len(), |at| at + 1);
    let mut out: String = lines[..at].concat();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if patch_line.is_none() {
        out.push_str("patch:\n");
    }
    out.push_str(&format!(
        "{pad}{BEGIN} (written at startup)\n{entry}{pad}{END}\n"
    ));
    out.push_str(&lines[at..].concat());
    // A layout this simple insertion does not handle shows up as invalid YAML (for example a second `patch` key).
    parse(&out)?;
    Ok(Some(out))
}

pub(super) fn configure(options: &RimeOptions) -> Result<(), String> {
    if options.schema != "wanxiang" {
        return Ok(());
    }
    let path = options.user_data_dir.join("wanxiang.custom.yaml");
    let current = read_optional(&path)?;
    let own = current.clone().and_then(without_block);
    let added = with_block(&read_schema(options)?, own.as_deref().unwrap_or(""))?;
    let removed = added.is_some();
    let next = added.or(own);
    if next != current {
        match &next {
            Some(text) => write_atomic(&path, text)?,
            None => fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?,
        }
    }
    if removed {
        eprintln!("pinshuo-backend-wanxiang: removed super_symbols");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "engine:\n  translators:\n    - punct_translator\n    - lua_translator@*wanxiang.super_symbols\n    - lua_translator@*wanxiang.super_english*T\n  filters:\n    - lua_filter@*wanxiang.auto_phrase\n    - uniquifier\n";

    fn options(dir: &std::path::Path) -> RimeOptions {
        fs::write(dir.join("wanxiang.schema.yaml"), SCHEMA).unwrap();
        RimeOptions {
            shared_data_dir: dir.into(),
            user_data_dir: dir.into(),
            schema: "wanxiang".into(),
            max_candidates: 100,
            log_level: 2,
            full_check: false,
            canary: None,
        }
    }

    #[test]
    fn inserts_a_block_and_leaves_every_other_byte_alone() {
        for own in [
            "# mine\npatch:\n  # why\n  menu/page_size: 9\n  translator/packs:\n    - terms\n",
            "patch:\n    menu/page_size: 9\nother: 1\n",
        ] {
            let out = with_block(SCHEMA, own).unwrap().unwrap();
            let value = parse(&out).unwrap();
            assert_eq!(value["patch"]["menu/page_size"], Value::from(9));
            assert_eq!(
                value["patch"]["engine/translators"],
                parse("[punct_translator, 'lua_translator@*wanxiang.super_english*T']").unwrap()
            );
            assert_eq!(without_block(out).as_deref(), Some(own));
        }
    }

    #[test]
    fn leaves_a_hand_written_translator_list_alone_and_rejects_layouts_it_cannot_edit() {
        for own in [
            "patch:\n  engine/translators:\n    - punct_translator\n",
            "patch:\n  engine/translators/+:\n    - mine\n",
        ] {
            assert_eq!(with_block(SCHEMA, own).unwrap(), None);
        }
        assert!(with_block(SCHEMA, "patch: {menu/page_size: 9}\n").is_err());
        assert_eq!(
            with_block("engine:\n  translators: [punct_translator]\n", "").unwrap(),
            None
        );
    }

    #[test]
    fn works_together_with_the_auto_phrase_patch_across_restarts_and_edits() {
        let dir = tempfile::tempdir().unwrap();
        let opts = options(dir.path());
        let custom = dir.path().join("wanxiang.custom.yaml");
        let start = |auto_phrase| {
            crate::auto_phrase::configure(&opts, auto_phrase).unwrap();
            configure(&opts).unwrap();
            fs::read_to_string(&custom).unwrap()
        };
        // Neither removal had a file to start from.
        let off = start(false);
        assert!(!off.contains("wanxiang.auto_phrase") && !off.contains(ENTRY));
        assert_eq!(start(false), off);
        // Turning auto_phrase back on restores the filter and keeps super_symbols out.
        let on = start(true);
        assert!(!on.contains("engine/filters"));
        assert!(on.contains("engine/translators"));
        assert_eq!(start(true), on);
        // Without an auto_phrase override the file stays editable.
        fs::write(&custom, format!("{on}  menu/page_size: 7\n")).unwrap();
        assert!(start(true).contains("menu/page_size: 7"));
    }
}
