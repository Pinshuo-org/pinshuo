//! 后端驱动的输入法软件自己的信息:版本、数据版本和取得方式。
//!
//! 它写进能力声明的 `software.pinshuo.dev/*` 注解(见 `protocol/engine/features.md`),和适配程序自己的
//! `engine_version` 分开。取不到的字段留空,声明里就不写,不写猜的值。
//!
//! 隐私:这里只读版本号和方案文件头,不读用户词库,不记录输入。

use std::path::Path;

use pinshuo_proto::engine::GetCapabilitiesResponse;

/// 输入法软件的信息。三个字段都可以为空。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoftwareInfo {
    /// 输入法软件的版本。
    pub version: Option<String>,
    /// 输入法所用数据(方案、词库)的版本或指纹。
    pub data_version: Option<String>,
    /// 版本是怎么取得的,例如 `librime-api`、`build-time`、`schema-yaml`。
    pub source: Option<String>,
}

impl SoftwareInfo {
    pub fn is_empty(&self) -> bool {
        self.version.is_none() && self.data_version.is_none() && self.source.is_none()
    }

    /// 写进能力声明。空字段不写。
    pub fn apply(&self, caps: GetCapabilitiesResponse) -> GetCapabilitiesResponse {
        caps.with_software_version(self.version.clone().unwrap_or_default())
            .with_software_data_version(self.data_version.clone().unwrap_or_default())
            .with_software_source(self.source.clone().unwrap_or_default())
    }
}

/// 取 YAML 文本里的 `version`。`indented` 为真取缩进的(方案文件 `schema:` 下的),否则取顶格的(词库文件头的)。
/// 只看文件开头的 20000 字节,读不到返回 `None`。不是完整的 YAML 解析:方案文件的这一行写法固定。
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
        // 去掉行尾注释和引号。
        let value = rest.split('#').next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// 方案文件里 `dictionary:` 指向的词库名。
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

/// 从 Rime 的用户目录和共享目录里读方案的版本(`<方案>.schema.yaml` 的 `schema/version`)和词库的版本
/// (方案里 `dictionary:` 指向的 `<词库>.dict.yaml` 的文件头 `version`)。用户目录优先,和 librime 的查找顺序一致。
/// `data_version` 写成 `方案版本` 或 `方案版本 / 词库版本`;两者读不到都为空。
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

/// 读一个 `键=值` 的文本文件,键是 `version`、`data-version`、`source`,`#` 开头的行是注释。文件不存在或没有可用的键得 `None`。
/// 镜像构建时把包管理器里的版本写进这个文件(例如 libime 镜像用 `rpm -q`),运行时读出来;镜像里没有 shell 和 rpm 数据库的读取工具。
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

/// 文件的大小和修改日期(UTC),写成 `dict.qj 41234567 bytes, modified 2026-12-11`。
/// 它不是内容指纹,只能回答「是不是同一个文件」的大致问题;取不到返回 `None`。
pub fn file_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let name = path.file_name()?.to_string_lossy();
    let secs = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    Some(format!("{name} {} bytes, modified {y:04}-{m:02}-{d:02}", meta.len()))
}

/// 自 1970-01-01 起的天数转公历年月日(Howard Hinnant 的 civil_from_days)。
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
