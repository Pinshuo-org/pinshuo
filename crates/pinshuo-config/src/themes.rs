//! Colour themes of the candidate card, the floating toolbar and the settings panel (decision 0073): the built-in ones and the ones found in a folder.
//!
//! A theme is one JSON file. Its id is the file name without `.json`; the file gives a display name and two variants, each three colours
//! (the UI helper derives every other role from them, with its contrast rules):
//!
//! ```json
//! {
//!   "name": "黛青",
//!   "dark":  { "surface": "#1b2628", "text": "#e4efee", "accent": "#43bfb0" },
//!   "light": { "surface": "#f0f6f5", "text": "#1a2b2d", "accent": "#0e7d73" }
//! }
//! ```
//!
//! - Built-in themes are the files in `crates/pinshuo-config/themes/`, compiled into the program, in the fixed order of [`BUILTIN_IDS`].
//! - Custom themes are the `*.json` files in `<config dir>/themes/` ([`themes_dir`]). The folder is scanned again whenever something asks
//!   ([`Catalog::refresh`] compares names, sizes and modification times, and reparses only when they changed), so adding, editing or deleting a file
//!   needs no restart. A custom file that does not parse, has a bad id, or takes the id of a built-in theme or `system` is skipped and reported in [`Catalog::problems`];
//!   it never stops the other themes from loading.
//! - The setting `candidate-theme` names `system` or one of these ids. A theme that disappears afterwards falls back to `system` when read.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

/// The setting value "follow the system colours": no theme.
pub const SYSTEM: &str = "system";

/// Name of the custom theme folder inside the config directory.
pub const DIR_NAME: &str = "themes";

/// Ids of the built-in themes, in display order.
pub const BUILTIN_IDS: [&str; 5] = ["dai", "indigo", "amber", "rouge", "moss"];

const BUILTIN_FILES: [(&str, &str); 5] = [
    ("dai", include_str!("../themes/dai.json")),
    ("indigo", include_str!("../themes/indigo.json")),
    ("amber", include_str!("../themes/amber.json")),
    ("rouge", include_str!("../themes/rouge.json")),
    ("moss", include_str!("../themes/moss.json")),
];

/// Largest theme file read; anything bigger is not a theme.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Most custom themes taken from the folder (the first ones by id); the rest are reported as problems.
pub const MAX_CUSTOM: usize = 200;
/// Longest id and display name, in characters.
pub const MAX_ID_LEN: usize = 32;
pub const MAX_NAME_LEN: usize = 24;

/// One variant of a theme: surface, text and accent as `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Variant {
    pub surface: u32,
    pub text: u32,
    pub accent: u32,
}

/// Where a theme comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Builtin,
    Custom(PathBuf),
}

/// One theme: a dark and a light variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub dark: Variant,
    pub light: Variant,
    pub origin: Origin,
}

impl Theme {
    pub fn is_builtin(&self) -> bool {
        self.origin == Origin::Builtin
    }
}

/// A custom theme file that was skipped, and why (in English, for the command line and logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: PathBuf,
    pub reason: String,
}

/// Whether `id` may name a theme: 1 to [`MAX_ID_LEN`] characters of lower-case ASCII letters, digits, `-` and `_`, starting with a letter or digit, and not `system`.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok && id.len() <= MAX_ID_LEN && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') && id != SYSTEM
}

/// Parses `#rrggbb` (the `#` is optional; case is ignored).
pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn parse_variant(v: &Value, which: &str) -> Result<Variant, String> {
    let obj = v.get(which).and_then(Value::as_object).ok_or_else(|| format!("missing object \"{which}\""))?;
    let color = |role: &str| {
        let raw = obj.get(role).and_then(Value::as_str).ok_or_else(|| format!("missing \"{which}.{role}\""))?;
        parse_color(raw).ok_or_else(|| format!("\"{which}.{role}\" is not a #rrggbb colour: {raw}"))
    };
    Ok(Variant { surface: color("surface")?, text: color("text")?, accent: color("accent")? })
}

/// Parses one theme file. `id` comes from the file name; the name falls back to the id when the file gives none.
pub fn parse(id: &str, text: &str, origin: Origin) -> Result<Theme, String> {
    if !valid_id(id) {
        return Err(format!("bad theme id \"{id}\": use 1 to {MAX_ID_LEN} lower-case letters, digits, - or _, not \"{SYSTEM}\""));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    if !v.is_object() {
        return Err("the file must hold one JSON object".to_string());
    }
    let name = match v.get("name") {
        None | Some(Value::Null) => id.to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() && !s.chars().any(char::is_control) && s.trim().chars().count() <= MAX_NAME_LEN => s.trim().to_string(),
        Some(_) => return Err(format!("\"name\" must be one line of 1 to {MAX_NAME_LEN} characters")),
    };
    Ok(Theme { id: id.to_string(), name, dark: parse_variant(&v, "dark")?, light: parse_variant(&v, "light")?, origin })
}

/// The built-in themes, in [`BUILTIN_IDS`] order.
pub fn builtin() -> Vec<Theme> {
    BUILTIN_FILES.iter().map(|(id, text)| parse(id, text, Origin::Builtin).expect("built-in theme parses (checked by a test)")).collect()
}

/// The custom theme folder for a config directory.
pub fn themes_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(DIR_NAME)
}

type Stamp = Vec<(OsString, Option<SystemTime>, u64)>;

/// The `*.json` files of the folder (hidden files skipped), sorted by name, with their modification time and size. A missing or unreadable folder gives an empty list.
fn stamp(dir: &Path) -> Stamp {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Stamp = entries
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && name.ends_with(".json")
        })
        .filter_map(|e| {
            let meta = std::fs::metadata(e.path()).ok()?; // follows symlinks
            meta.is_file().then(|| (e.file_name(), meta.modified().ok(), meta.len()))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Reads the custom themes of a folder. Returns the themes sorted by id, and the files that were skipped.
pub fn scan(dir: &Path) -> (Vec<Theme>, Vec<Problem>) {
    scan_stamped(dir, &stamp(dir))
}

fn scan_stamped(dir: &Path, files: &Stamp) -> (Vec<Theme>, Vec<Problem>) {
    let mut themes: Vec<Theme> = Vec::new();
    let mut problems = Vec::new();
    for (name, _, len) in files {
        let path = dir.join(name);
        let mut skip = |reason: String| problems.push(Problem { file: path.clone(), reason });
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            skip("file name is not UTF-8".to_string());
            continue;
        };
        if BUILTIN_IDS.contains(&id) {
            skip(format!("\"{id}\" is a built-in theme; built-in themes cannot be replaced, rename the file"));
            continue;
        }
        if *len > MAX_FILE_BYTES {
            skip(format!("file is larger than {MAX_FILE_BYTES} bytes"));
            continue;
        }
        if themes.len() >= MAX_CUSTOM {
            skip(format!("more than {MAX_CUSTOM} custom themes; the rest are ignored"));
            continue;
        }
        let parsed = std::fs::read_to_string(&path).map_err(|e| format!("cannot read: {e}")).and_then(|text| parse(id, &text, Origin::Custom(path.clone())));
        match parsed {
            Ok(theme) => themes.push(theme),
            Err(reason) => skip(reason),
        }
    }
    (themes, problems)
}

/// Built-in themes plus the custom themes of a config directory, rescanned on demand.
/// Each process holds one (the card's loader, the settings panel, the command line); [`Catalog::refresh`] is cheap when nothing changed: one directory listing.
#[derive(Debug, Clone)]
pub struct Catalog {
    dir: Option<PathBuf>,
    stamp: Option<Stamp>,
    themes: Vec<Theme>,
    problems: Vec<Problem>,
}

impl Catalog {
    /// A catalog for a config directory (`None`: built-in themes only). Scans once.
    pub fn new(config_dir: Option<&Path>) -> Catalog {
        let mut c = Catalog { dir: config_dir.map(themes_dir), stamp: None, themes: builtin(), problems: Vec::new() };
        c.refresh();
        c
    }

    /// The custom theme folder this catalog scans.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Rescans the folder if any file was added, removed or changed. Returns whether the list of themes or problems changed.
    pub fn refresh(&mut self) -> bool {
        let Some(dir) = self.dir.clone() else { return false };
        let now = stamp(&dir);
        if self.stamp.as_ref() == Some(&now) {
            return false;
        }
        let (custom, problems) = scan_stamped(&dir, &now);
        self.stamp = Some(now);
        let mut themes = builtin();
        themes.extend(custom);
        let changed = themes != self.themes || problems != self.problems;
        self.themes = themes;
        self.problems = problems;
        changed
    }

    /// Every theme: built-in first, in their fixed order, then custom ones by id.
    pub fn themes(&self) -> &[Theme] {
        &self.themes
    }

    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    pub fn get(&self, id: &str) -> Option<&Theme> {
        self.themes.iter().find(|t| t.id == id)
    }

    /// Whether `value` is a value `candidate-theme` may take now: `system` or the id of a theme in the catalog.
    pub fn accepts(&self, value: &str) -> bool {
        value == SYSTEM || self.get(value).is_some()
    }
}

/// The text of a theme file, in the layout the theme site writes (`pinshuo/<id>.json` in `pinshuo-rime-themes`):
/// the name, then the dark and the light variant, one line each.
pub fn render_file(name: &str, dark: Variant, light: Variant) -> String {
    let variant = |v: Variant| format!("{{ \"surface\": \"#{:06x}\", \"text\": \"#{:06x}\", \"accent\": \"#{:06x}\" }}", v.surface, v.text, v.accent);
    format!("{{\n  \"name\": {},\n  \"dark\": {},\n  \"light\": {}\n}}\n", Value::String(name.to_string()), variant(dark), variant(light))
}

/// Writes a custom theme file `<config>/themes/<id>.json` (decision 0075: installing from the theme site), replacing an older file of the same id.
/// The text must parse as a theme; built-in ids and `system` are refused, as they would be skipped by the scan.
/// The file is written to a hidden temporary file first and renamed, so a scan never sees half a theme. Returns the path written.
pub fn install(config_dir: &Path, id: &str, text: &str) -> Result<PathBuf, String> {
    if BUILTIN_IDS.contains(&id) {
        return Err(format!("\"{id}\" is a built-in theme and cannot be replaced"));
    }
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("theme file is larger than {MAX_FILE_BYTES} bytes"));
    }
    parse(id, text, Origin::Builtin)?;
    let dir = themes_dir(config_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{id}.json"));
    let tmp = dir.join(format!(".{id}.json.tmp"));
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })?;
    Ok(path)
}

/// Deletes the custom theme file of `id`. Returns `Ok(false)` when there was none. Built-in themes cannot be removed.
pub fn remove(config_dir: &Path, id: &str) -> Result<bool, String> {
    if BUILTIN_IDS.contains(&id) {
        return Err(format!("\"{id}\" is a built-in theme and cannot be removed"));
    }
    if !valid_id(id) {
        return Err(format!("bad theme id \"{id}\""));
    }
    let path = themes_dir(config_dir).join(format!("{id}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot delete {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORD: &str = r##"{"name": "北极", "dark": {"surface": "#2e3440", "text": "#eceff4", "accent": "#88c0d0"}, "light": {"surface": "#ECEFF4", "text": "2e3440", "accent": "#5e81ac"}}"##;

    #[test]
    fn builtin_themes_parse_in_their_fixed_order_with_the_old_colours() {
        let list = builtin();
        assert_eq!(list.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), BUILTIN_IDS);
        assert_eq!(list.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["黛青", "靛蓝", "琥珀", "胭脂", "苔绿"]);
        assert!(list.iter().all(Theme::is_builtin));
        // The values the themes had while they were constants in frontends/ui/src/theme.rs.
        assert_eq!(list[0].dark, Variant { surface: 0x1b2628, text: 0xe4efee, accent: 0x43bfb0 });
        assert_eq!(list[4].light, Variant { surface: 0xf2f6ea, text: 0x232d1c, accent: 0x4b7a1c });
    }

    #[test]
    fn ids_and_colours_are_parsed_strictly() {
        for good in ["nord", "a", "solarized-dark", "x_1", "9lives"] {
            assert!(valid_id(good), "{good}");
        }
        for bad in ["", "system", "Nord", "-x", "_x", "a b", "a.b", "中文", &"x".repeat(MAX_ID_LEN + 1)] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert_eq!(parse_color("#A0b1C2"), Some(0xa0b1c2));
        assert_eq!(parse_color("a0b1c2"), Some(0xa0b1c2));
        for bad in ["#fff", "#gggggg", "", "#a0b1c2ff", "rgb(1,2,3)"] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_theme_file_needs_both_variants_and_every_colour() {
        let t = parse("nord", NORD, Origin::Builtin).unwrap();
        assert_eq!((t.name.as_str(), t.light.surface, t.light.text), ("北极", 0xeceff4, 0x2e3440));
        let no_name = parse("plain", r##"{"dark": {"surface": "#000000", "text": "#ffffff", "accent": "#ff0000"}, "light": {"surface": "#ffffff", "text": "#000000", "accent": "#ff0000"}}"##, Origin::Builtin).unwrap();
        assert_eq!(no_name.name, "plain", "the id stands in for a missing name");
        for (bad, why) in [
            ("[]", "one JSON object"),
            ("{", "not valid JSON"),
            (r##"{"dark": {"surface": "#000000", "text": "#ffffff", "accent": "#ff0000"}}"##, "\"light\""),
            (r##"{"dark": {"surface": "#000000", "text": "#ffffff"}, "light": {}}"##, "dark.accent"),
            (r##"{"dark": {"surface": "#000", "text": "#ffffff", "accent": "#ff0000"}, "light": {}}"##, "dark.surface"),
            (r##"{"name": "", "dark": {}, "light": {}}"##, "\"name\""),
            (r##"{"name": 3, "dark": {}, "light": {}}"##, "\"name\""),
        ] {
            let err = parse("x", bad, Origin::Builtin).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
        assert!(parse("System", NORD, Origin::Builtin).is_err());
    }

    #[test]
    fn the_catalog_lists_builtin_then_custom_and_reports_what_it_skips() {
        let cfg = tempfile::tempdir().unwrap();
        let dir = themes_dir(cfg.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nord.json"), NORD).unwrap();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        std::fs::write(dir.join("dai.json"), NORD).unwrap();
        std::fs::write(dir.join("Upper.json"), NORD).unwrap();
        std::fs::write(dir.join(".hidden.json"), NORD).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::create_dir(dir.join("folder.json")).unwrap();
        let c = Catalog::new(Some(cfg.path()));
        let ids: Vec<&str> = c.themes().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["dai", "indigo", "amber", "rouge", "moss", "nord"]);
        assert_eq!(c.get("dai").unwrap().name, "黛青", "a custom file never replaces a built-in theme");
        assert_eq!(c.get("nord").unwrap().origin, Origin::Custom(dir.join("nord.json")));
        let mut skipped: Vec<String> = c.problems().iter().map(|p| p.file.file_name().unwrap().to_string_lossy().into_owned()).collect();
        skipped.sort();
        assert_eq!(skipped, ["Upper.json", "broken.json", "dai.json"]);
        assert!(c.accepts("system") && c.accepts("nord") && c.accepts("moss") && !c.accepts("broken") && !c.accepts(""));
    }

    #[test]
    fn refresh_picks_up_added_edited_and_removed_files_and_says_so_only_once() {
        let cfg = tempfile::tempdir().unwrap();
        let mut c = Catalog::new(Some(cfg.path()));
        assert_eq!(c.themes().len(), 5, "no folder: built-in only");
        assert!(!c.refresh());
        let dir = themes_dir(cfg.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nord.json"), NORD).unwrap();
        assert!(c.refresh(), "a new file is seen without a restart");
        assert!(c.get("nord").is_some());
        assert!(!c.refresh(), "nothing changed");
        // An edit that changes the size is seen even within the same second.
        std::fs::write(dir.join("nord.json"), NORD.replace("北极", "北极光")).unwrap();
        assert!(c.refresh());
        assert_eq!(c.get("nord").unwrap().name, "北极光");
        std::fs::remove_file(dir.join("nord.json")).unwrap();
        assert!(c.refresh());
        assert!(c.get("nord").is_none() && !c.accepts("nord"));
        assert!(!Catalog::new(None).accepts("nord") && Catalog::new(None).accepts("dai"));
    }

    #[test]
    fn oversized_files_are_skipped() {
        let cfg = tempfile::tempdir().unwrap();
        let dir = themes_dir(cfg.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("big.json"), " ".repeat(MAX_FILE_BYTES as usize + 1)).unwrap();
        let c = Catalog::new(Some(cfg.path()));
        assert!(c.get("big").is_none());
        assert!(c.problems()[0].reason.contains("larger"));
    }

    #[test]
    fn install_writes_a_custom_file_the_catalog_picks_up_and_remove_deletes_it() {
        let cfg = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::new(Some(cfg.path()));
        let t = parse("nord", NORD, Origin::Builtin).unwrap();
        let text = render_file(&t.name, t.dark, t.light);
        assert_eq!(parse("nord", &text, Origin::Builtin).unwrap().dark, t.dark, "render_file round-trips");
        let path = install(cfg.path(), "nord", &text).unwrap();
        assert_eq!(path, themes_dir(cfg.path()).join("nord.json"));
        assert!(catalog.refresh());
        assert_eq!(catalog.get("nord").map(|t| t.name.as_str()), Some("北极"));
        assert!(catalog.problems().is_empty(), "no temporary file is left behind: {:?}", catalog.problems());
        assert_eq!(std::fs::read_dir(themes_dir(cfg.path())).unwrap().count(), 1);
        // a second install replaces the file
        install(cfg.path(), "nord", &render_file("北极光", t.dark, t.light)).unwrap();
        catalog.refresh();
        assert_eq!(catalog.get("nord").map(|t| t.name.as_str()), Some("北极光"));
        assert!(install(cfg.path(), "dai", &text).unwrap_err().contains("built-in"));
        assert!(install(cfg.path(), "system", &text).is_err());
        assert!(install(cfg.path(), "bad", "{").is_err());
        assert_eq!(std::fs::read_dir(themes_dir(cfg.path())).unwrap().count(), 1, "refused installs write nothing");
        assert_eq!(remove(cfg.path(), "nord"), Ok(true));
        assert_eq!(remove(cfg.path(), "nord"), Ok(false));
        assert!(remove(cfg.path(), "dai").is_err());
        assert!(remove(cfg.path(), "../x").is_err());
        catalog.refresh();
        assert!(catalog.get("nord").is_none());
    }

    #[test]
    fn render_file_matches_the_theme_site_layout() {
        let v = |s, t, a| Variant { surface: s, text: t, accent: a };
        let text = render_file("微信", v(0x191919, 0xe8eae8, 0x2aae67), v(0xf5f7f5, 0x191919, 0x07c160));
        // byte for byte pinshuo/wechat.json of pinshuo-rime-themes
        assert_eq!(
            text,
            "{\n  \"name\": \"微信\",\n  \"dark\": { \"surface\": \"#191919\", \"text\": \"#e8eae8\", \"accent\": \"#2aae67\" },\n  \"light\": { \"surface\": \"#f5f7f5\", \"text\": \"#191919\", \"accent\": \"#07c160\" }\n}\n"
        );
    }
}
