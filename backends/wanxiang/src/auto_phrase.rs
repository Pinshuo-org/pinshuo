use std::fs;
use std::io::{self, Write};
use std::path::Path;

use pinshuo_backend_wanxiang::rime::RimeOptions;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};

#[derive(Serialize, Deserialize)]
struct Backup {
    original: Option<String>,
    applied: String,
    #[serde(default)]
    previous: Option<String>,
}

pub(super) fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(super) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let result = (|| -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        match fs::metadata(path) {
            Ok(metadata) => file.as_file().set_permissions(metadata.permissions())?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    })();
    result.map_err(|e| format!("{}: {e}", path.display()))
}

pub(super) fn parse(text: &str) -> Result<Value, String> {
    serde_yaml_ng::from_str(text).map_err(|e| format!("invalid YAML: {e}"))
}

pub(super) fn read_schema(options: &RimeOptions) -> Result<String, String> {
    match read_optional(&options.user_data_dir.join("wanxiang.schema.yaml"))? {
        Some(text) => Ok(text),
        None => fs::read_to_string(options.shared_data_dir.join("wanxiang.schema.yaml"))
            .map_err(|e| format!("cannot read wanxiang.schema.yaml: {e}")),
    }
}

fn filtered_custom(schema: &str, original: Option<&str>) -> Result<Option<String>, String> {
    let schema = parse(schema)?;
    let mut custom = parse(original.unwrap_or(""))?;
    if custom.is_null() {
        custom = Value::Mapping(Mapping::new());
    }
    let root = custom.as_mapping_mut().ok_or("custom must be a YAML mapping")?;
    let patch = root
        .entry(Value::from("patch"))
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    let patch = patch.as_mapping_mut().ok_or("patch must be a YAML mapping")?;
    // Do not overwrite the user's add/remove patches with the original scheme's list, or other filters would be lost.
    if patch.keys().any(|key| {
        key.as_str()
            .is_some_and(|key| key.starts_with("engine/filters/") || key == "engine")
    }) {
        return Err("first merge the add/remove or nested patches for engine/filters into a complete list".into());
    }
    let filters = patch
        .get(Value::from("engine/filters"))
        .unwrap_or(&schema["engine"]["filters"])
        .as_sequence()
        .ok_or("engine/filters list not found")?;
    let mut keep = Vec::new();
    for item in filters {
        let name = item.as_str().ok_or("engine/filters entries must be strings")?;
        if name != "lua_filter@*wanxiang.auto_phrase" {
            keep.push(item.clone());
        }
    }
    if keep.len() == filters.len() {
        return Ok(None);
    }
    patch.insert(Value::from("engine/filters"), Value::Sequence(keep));
    serde_yaml_ng::to_string(&custom)
        .map(Some)
        .map_err(|e| format!("cannot generate custom: {e}"))
}

pub(super) fn configure(options: &RimeOptions, enabled: bool) -> Result<(), String> {
    if options.schema != "wanxiang" {
        return Ok(());
    }
    let custom = options.user_data_dir.join("wanxiang.custom.yaml");
    let backup = options
        .user_data_dir
        .join(".pinshuo-auto-phrase-backup.json");
    // The `super_symbols` block is added after this step and is not part of what the backup tracks.
    let current = read_optional(&custom)?.and_then(crate::super_symbols::without_block);
    let mut original = current.clone();
    if let Some(text) = read_optional(&backup)? {
        let state: Backup =
            serde_json::from_str(&text).map_err(|e| format!("invalid auto_phrase backup: {e}"))?;
        if current.as_deref() != Some(&state.applied)
            && current != state.original
            && (state.previous.is_none() || current != state.previous)
        {
            return Err("wanxiang.custom.yaml was modified after the default patch was applied; restore or merge it first using .pinshuo-auto-phrase-backup.json; it is not overwritten automatically".into());
        }
        if enabled {
            match state.original {
                Some(text) => write_atomic(&custom, &text)?,
                None if current.is_some() => {
                    fs::remove_file(&custom).map_err(|e| format!("{}: {e}", custom.display()))?;
                }
                None => {}
            }
            fs::remove_file(&backup).map_err(|e| format!("{}: {e}", backup.display()))?;
            eprintln!("pinshuo-backend-wanxiang: restored the auto_phrase patch applied by the image");
            return Ok(());
        }
        original = state.original;
    }
    if enabled {
        return Ok(());
    }
    let schema = read_schema(options)?;
    let Some(applied) = filtered_custom(&schema, original.as_deref())? else {
        if backup.exists() {
            return configure(options, true);
        }
        eprintln!("pinshuo-backend-wanxiang: engine/filters no longer contains auto_phrase");
        return Ok(());
    };
    if current.as_deref() == Some(&applied) {
        return Ok(());
    }
    let state = Backup {
        original,
        applied,
        previous: current,
    };
    // Back up first: if interrupted before custom is replaced, the next start can still recover safely.
    write_atomic(
        &backup,
        &serde_json::to_string(&state).map_err(|e| e.to_string())?,
    )?;
    write_atomic(&custom, &state.applied)?;
    eprintln!("pinshuo-backend-wanxiang: removed auto_phrase; other filters kept");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "engine:\n  filters:\n    - lua_filter@*wanxiang.auto_phrase\n    - lua_filter@*wanxiang.super_replacer\n    - uniquifier\n";

    fn options(dir: &Path) -> RimeOptions {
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
    fn disable_is_idempotent_and_enable_restores_original_bytes() {
        for original in [None, Some("# 用户注释\npatch:\n  menu/page_size: 5\n")] {
            let dir = tempfile::tempdir().unwrap();
            let opts = options(dir.path());
            fs::write(dir.path().join("wanxiang.schema.yaml"), SCHEMA).unwrap();
            let custom = dir.path().join("wanxiang.custom.yaml");
            if let Some(text) = original {
                fs::write(&custom, text).unwrap();
            }
            configure(&opts, false).unwrap();
            let first = fs::read_to_string(&custom).unwrap();
            assert!(!first.contains("wanxiang.auto_phrase"));
            assert!(first.contains("wanxiang.super_replacer"));
            configure(&opts, false).unwrap();
            assert_eq!(fs::read_to_string(&custom).unwrap(), first);
            configure(&opts, true).unwrap();
            assert_eq!(read_optional(&custom).unwrap().as_deref(), original);
            assert!(!dir.path().join(".pinshuo-auto-phrase-backup.json").exists());
        }
    }

    #[test]
    fn custom_filters_and_other_settings_are_preserved() {
        let original = "patch:\n  engine/filters:\n    - user_filter\n    - lua_filter@*wanxiang.auto_phrase\n    - uniquifier\n  menu/page_size: 9\n";
        let text = filtered_custom(SCHEMA, Some(original)).unwrap().unwrap();
        let value = parse(&text).unwrap();
        assert_eq!(value["patch"]["menu/page_size"], Value::from(9));
        assert_eq!(
            value["patch"]["engine/filters"],
            Value::Sequence(vec![Value::from("user_filter"), Value::from("uniquifier")])
        );
    }

    #[test]
    fn rejects_conflicting_edits_and_incremental_patches() {
        let dir = tempfile::tempdir().unwrap();
        let opts = options(dir.path());
        fs::write(dir.path().join("wanxiang.schema.yaml"), SCHEMA).unwrap();
        configure(&opts, false).unwrap();
        let custom = dir.path().join("wanxiang.custom.yaml");
        fs::write(&custom, "patch:\n  menu/page_size: 7\n").unwrap();
        for enabled in [false, true] {
            assert!(configure(&opts, enabled).unwrap_err().contains("was modified"));
        }
        assert_eq!(
            fs::read_to_string(&custom).unwrap(),
            "patch:\n  menu/page_size: 7\n"
        );
        assert!(filtered_custom(
            SCHEMA,
            Some("patch:\n  engine/filters/@next: user_filter\n")
        )
        .is_err());
        assert!(filtered_custom(SCHEMA, Some("patch: [")).is_err());
    }

    #[test]
    fn shared_schema_is_read_only_and_other_schemas_are_untouched() {
        let user = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::write(shared.path().join("wanxiang.schema.yaml"), SCHEMA).unwrap();
        let mut opts = options(user.path());
        opts.shared_data_dir = shared.path().into();
        opts.schema = "rime_ice".into();
        configure(&opts, false).unwrap();
        assert!(!user.path().join("wanxiang.custom.yaml").exists());
        opts.schema = "wanxiang".into();
        configure(&opts, false).unwrap();
        assert_eq!(
            fs::read_to_string(shared.path().join("wanxiang.schema.yaml")).unwrap(),
            SCHEMA
        );
        assert_eq!(
            filtered_custom("engine:\n  filters: [uniquifier]\n", None).unwrap(),
            None
        );
    }

    #[test]
    fn schema_upgrade_refreshes_the_managed_list() {
        let dir = tempfile::tempdir().unwrap();
        let opts = options(dir.path());
        let schema = dir.path().join("wanxiang.schema.yaml");
        let custom = dir.path().join("wanxiang.custom.yaml");
        fs::write(&schema, SCHEMA).unwrap();
        configure(&opts, false).unwrap();
        fs::write(
            &schema,
            SCHEMA.replace("    - uniquifier", "    - new_filter\n    - uniquifier"),
        )
        .unwrap();
        configure(&opts, false).unwrap();
        assert!(fs::read_to_string(&custom).unwrap().contains("new_filter"));
        fs::write(&schema, "engine:\n  filters: [uniquifier]\n").unwrap();
        configure(&opts, false).unwrap();
        assert!(!custom.exists());
    }
}
