//! Information about the input-method software driven by the backend: version, data version and how they were obtained.
//!
//! It is written into the capability declaration's `software.pinshuo.dev/*` annotations (see `protocol/engine/features.md`), separate from the adapter program's own
//! `engine_version`. Fields that cannot be obtained are left empty and omitted from the declaration; no guessed values are written.
//!
//! Privacy: this reads only version numbers and scheme file headers; it does not read the user dictionary and does not record input.

use std::path::Path;

use pinshuo_proto::engine::GetCapabilitiesResponse;

/// Information about the input-method software. All three fields may be empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoftwareInfo {
    /// Version of the input-method software.
    pub version: Option<String>,
    /// Version or fingerprint of the data the IME uses (scheme, dictionary).
    pub data_version: Option<String>,
    /// How the version was obtained, e.g. `librime-api`, `build-time`, `schema-yaml`.
    pub source: Option<String>,
}

impl SoftwareInfo {
    pub fn is_empty(&self) -> bool {
        self.version.is_none() && self.data_version.is_none() && self.source.is_none()
    }

    /// Written into the capability declaration. Empty fields are not written.
    pub fn apply(&self, caps: GetCapabilitiesResponse) -> GetCapabilitiesResponse {
        caps.with_software_version(self.version.clone().unwrap_or_default())
            .with_software_data_version(self.data_version.clone().unwrap_or_default())
            .with_software_source(self.source.clone().unwrap_or_default())
    }
}

/// Takes `version` from YAML text. When `indented` is true, takes the indented one (under the scheme file's `schema:`); otherwise takes the top-level one (in the dictionary file header).
/// Only looks at the first 20000 bytes of the file; returns `None` if not found. This is not a full YAML parser: the scheme file writes this line in a fixed form.
pub fn yaml_version(text: &str, indented: bool) -> Option<String> {
    let head = text.get(..text.len().min(20_000)).unwrap_or(text);
    for line in head.lines() {
        let is_indented = line.starts_with(char::is_whitespace);
        if is_indented != indented {
            continue;
        }
        let Some(rest) = line.trim_start().strip_prefix("version:") else {
            continue;
        };
        // Strip the trailing comment and quotes.
        let value = rest.split('#').next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Dictionary name that `dictionary:` in the scheme file points to.
fn dictionary_name(text: &str) -> Option<String> {
    let head = text.get(..text.len().min(200_000)).unwrap_or(text);
    head.lines().find_map(|line| {
        let value = line.trim_start().strip_prefix("dictionary:")?;
        let value = value.split('#').next()?.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

fn read_in(dirs: &[&Path], name: &str) -> Option<String> {
    dirs.iter().find_map(|d| std::fs::read_to_string(d.join(name)).ok())
}

/// Reads the scheme version (`schema/version` in `<scheme>.schema.yaml`) and the dictionary version from Rime's user directory and shared directory
/// (the file-header `version` of the `<dictionary>.dict.yaml` that `dictionary:` in the scheme points to). The user directory takes precedence, matching librime's lookup order.
/// `data_version` is written as `scheme version` or `scheme version / dictionary version`; both are empty if neither can be read.
pub fn rime_data_version(user_data_dir: &Path, shared_data_dir: &Path, schema: &str) -> Option<String> {
    let dirs = [user_data_dir, shared_data_dir];
    let schema_text = read_in(&dirs, &format!("{schema}.schema.yaml"))?;
    let schema_version = yaml_version(&schema_text, true);
    let dict_version = dictionary_name(&schema_text)
        .and_then(|d| read_in(&dirs, &format!("{d}.dict.yaml")))
        .and_then(|t| yaml_version(&t, false));
    match (schema_version, dict_version) {
        (Some(s), Some(d)) if s != d => Some(format!("{s} / {d}")),
        (Some(s), _) => Some(s),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

/// Reads a `key=value` text file with keys `version`, `data-version` and `source`; lines starting with `#` are comments. A missing file or no usable keys gives `None`.
/// At image build time the package-manager version is written into this file (e.g. the libime image uses `rpm -q`) and read at runtime; the image has no shell or rpm database query tools.
pub fn read_software_file(path: &Path) -> Option<SoftwareInfo> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut info = SoftwareInfo::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "version" => info.version = Some(value.to_string()),
            "data-version" => info.data_version = Some(value.to_string()),
            "source" => info.source = Some(value.to_string()),
            _ => {}
        }
    }
    (!info.is_empty()).then_some(info)
}

/// The file's size and modification date (UTC), written as `dict.qj 41234567 bytes, modified 2026-12-11`.
/// This is not a content fingerprint; it can only roughly answer "is it the same file"; returns `None` if unavailable.
pub fn file_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let name = path.file_name()?.to_string_lossy();
    let secs = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    Some(format!("{name} {} bytes, modified {y:04}-{m:02}-{d:02}", meta.len()))
}

/// Converts days since 1970-01-01 to a Gregorian year, month and day (Howard Hinnant's civil_from_days).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "# Rime schema\nschema:\n  schema_id: wanxiang\n  name: 万象\n  version: \"v15.9.3\"  # 版本\n  author:\n    - x\n\ntranslator:\n  dictionary: wanxiang   # 词库\n  version: 99\n";
    const DICT: &str = "---\nname: wanxiang\nversion: \"2026.12.01\"\nsort: by_weight\n...\n";

    #[test]
    fn reads_schema_and_dict_versions() {
        assert_eq!(yaml_version(SCHEMA, true).as_deref(), Some("v15.9.3"));
        assert_eq!(yaml_version(DICT, false).as_deref(), Some("2026.12.01"));
        assert_eq!(yaml_version("a: 1\n", true), None);
    }

    #[test]
    fn finds_the_dictionary_name() {
        assert_eq!(dictionary_name(SCHEMA).as_deref(), Some("wanxiang"));
    }

    #[test]
    fn rime_data_version_joins_schema_and_dict() {
        let dir = std::env::temp_dir().join(format!("pinshuo-software-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("wanxiang.schema.yaml"), SCHEMA).unwrap();
        std::fs::write(dir.join("wanxiang.dict.yaml"), DICT).unwrap();
        let missing = dir.join("nowhere");
        assert_eq!(rime_data_version(&dir, &missing, "wanxiang").as_deref(), Some("v15.9.3 / 2026.12.01"));
        assert_eq!(rime_data_version(&missing, &dir, "wanxiang").as_deref(), Some("v15.9.3 / 2026.12.01"));
        assert_eq!(rime_data_version(&dir, &dir, "no-such-schema"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_skips_empty_fields() {
        let caps = SoftwareInfo { version: Some("1.2".into()), ..Default::default() }
            .apply(GetCapabilitiesResponse::new("x"));
        assert_eq!(caps.software_version(), Some("1.2"));
        assert_eq!(caps.software_data_version(), None);
        assert!(SoftwareInfo::default().is_empty());
    }

    #[test]
    fn reads_a_software_file() {
        let dir = std::env::temp_dir().join(format!("pinshuo-software-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("software");
        std::fs::write(&file, "# 构建时写入\nversion = libime 1.1.18-1.fc45\ndata-version=libime-data 1.1.18-1.fc45\nsource=rpm\nother=x\n").unwrap();
        let info = read_software_file(&file).unwrap();
        assert_eq!(info.version.as_deref(), Some("libime 1.1.18-1.fc45"));
        assert_eq!(info.data_version.as_deref(), Some("libime-data 1.1.18-1.fc45"));
        assert_eq!(info.source.as_deref(), Some("rpm"));
        std::fs::write(&file, "# 只有注释\n").unwrap();
        assert_eq!(read_software_file(&file), None);
        assert_eq!(read_software_file(&dir.join("missing")), None);
        let stamp = file_stamp(&file).unwrap();
        assert!(stamp.starts_with("software ") && stamp.contains(" bytes, modified 20"), "{stamp}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn civil_dates_are_right() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_070), (2024, 12, 13)); // 2024-12-13
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }
}
