//! The theme index of the theme site (decision 0075): a list of ready-made themes the settings panel and `pinshuo theme search`
//! show, search and install as custom theme files (decision 0073).
//!
//! The site is `pinshuo-rime-themes` (<https://rime-themes.hagicode.com>); it serves the index at [`DEFAULT_INDEX_URL`]:
//!
//! ```json
//! {
//!   "format": "pinshuo-theme-index",
//!   "version": 1,
//!   "site": "https://rime-themes.hagicode.com/",
//!   "themes": [
//!     { "id": "wechat", "name": "微信", "nameEn": "WeChat", "author": "Pinshuo-org", "license": "Apache-2.0", "hue": "green",
//!       "file": "https://rime-themes.hagicode.com/pinshuo/themes/wechat.json",
//!       "theme": { "name": "微信", "dark": { "surface": "#191919", ... }, "light": { ... } } }
//!   ]
//! }
//! ```
//!
//! Each entry carries the theme itself, so installing needs no second download. Parsing is strict per entry and lenient for the list:
//! an entry that would not make a valid theme file (bad id, a built-in id, a bad colour) is skipped with its reason, the others stay.
//! Unknown fields are ignored; a `version` above [`INDEX_VERSION`] is refused, so an older client never misreads a newer index.
//! This module does no network I/O; downloading is [`crate::theme_fetch`] (feature `theme-fetch`).

use serde_json::Value;

use crate::themes::{self, Origin, Theme, Variant, BUILTIN_IDS};

/// Where the index is downloaded from unless [`INDEX_URL_ENV`] says otherwise.
pub const DEFAULT_INDEX_URL: &str = "https://rime-themes.hagicode.com/pinshuo/themes.json";
/// Environment variable that replaces [`DEFAULT_INDEX_URL`] (an `http(s)://` URL, a `file://` URL or a local path).
pub const INDEX_URL_ENV: &str = "PINSHUO_THEME_INDEX_URL";
/// The `format` an index must declare.
pub const INDEX_FORMAT: &str = "pinshuo-theme-index";
/// The newest index `version` this program reads.
pub const INDEX_VERSION: u64 = 1;
/// Largest index read, and most entries taken from it.
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 2000;

/// The index URL to use: [`INDEX_URL_ENV`] when set and not empty, else [`DEFAULT_INDEX_URL`].
pub fn index_url() -> String {
    std::env::var(INDEX_URL_ENV).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_INDEX_URL.to_string())
}

/// The Chinese name of a colour family of the theme site (`scripts/themelib.py` `HUE_FAMILIES`, the site's `zh-CN` labels); empty for an unknown one.
pub fn hue_label(hue: &str) -> &'static str {
    match hue {
        "red" => "红",
        "orange" => "橙",
        "yellow" => "黄",
        "green" => "绿",
        "teal" => "青",
        "blue" => "蓝",
        "purple" => "紫",
        "pink" => "粉",
        "neutral" => "灰",
        _ => "",
    }
}

/// One theme of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    /// Display name (the theme file's `name`).
    pub name: String,
    pub name_en: String,
    pub author: String,
    pub license: String,
    /// Colour family on the site (`red`, `green`, ...); may be empty.
    pub hue: String,
    /// URL of the single theme file; informational, installing uses [`Entry::file_text`].
    pub file: String,
    pub dark: Variant,
    pub light: Variant,
}

impl Entry {
    /// The theme file to write for this entry (same layout as the site's file).
    pub fn file_text(&self) -> String {
        themes::render_file(&self.name, self.dark, self.light)
    }

    /// Whether `installed` (the catalog's theme of the same id) has the same name and colours, so installing again changes nothing.
    pub fn same_as(&self, installed: &Theme) -> bool {
        installed.name == self.name && installed.dark == self.dark && installed.light == self.light
    }

    /// Whether every word of `query` occurs in the id, the name, the English name or the colour family, in English or Chinese (case is ignored).
    /// An empty query matches everything.
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!("{}\n{}\n{}\n{}\n{}", self.id, self.name, self.name_en, self.hue, hue_label(&self.hue)).to_lowercase();
        query.split_whitespace().all(|word| hay.contains(&word.to_lowercase()))
    }
}

/// An index entry that was left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub id: String,
    pub reason: String,
}

/// A parsed index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    pub site: String,
    pub entries: Vec<Entry>,
    pub skipped: Vec<Skipped>,
}

impl Index {
    /// The entries that match `query` (see [`Entry::matches`]), in index order.
    pub fn search(&self, query: &str) -> Vec<&Entry> {
        self.entries.iter().filter(|e| e.matches(query)).collect()
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }
}

fn text_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).map(|s| s.trim().chars().filter(|c| !c.is_control()).take(200).collect()).unwrap_or_default()
}

fn parse_entry(v: &Value) -> Result<Entry, (String, String)> {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let fail = |reason: String| (id.clone(), reason);
    if BUILTIN_IDS.contains(&id.as_str()) {
        return Err(fail(format!("\"{id}\" is a built-in theme id")));
    }
    let theme = v.get("theme").filter(|t| t.is_object()).ok_or_else(|| fail("missing object \"theme\"".to_string()))?;
    // the same rules as a theme file on disk, so whatever is listed can be installed
    let parsed = themes::parse(&id, &theme.to_string(), Origin::Builtin).map_err(fail)?;
    Ok(Entry {
        name: parsed.name,
        name_en: text_field(v, "nameEn"),
        author: text_field(v, "author"),
        license: text_field(v, "license"),
        hue: text_field(v, "hue"),
        file: text_field(v, "file"),
        dark: parsed.dark,
        light: parsed.light,
        id,
    })
}

/// Parses an index. Fails only when the document as a whole is not an index this program reads.
pub fn parse(text: &str) -> Result<Index, String> {
    if text.len() as u64 > MAX_INDEX_BYTES {
        return Err(format!("the theme index is larger than {MAX_INDEX_BYTES} bytes"));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("the theme index is not valid JSON: {e}"))?;
    if v.get("format").and_then(Value::as_str) != Some(INDEX_FORMAT) {
        return Err(format!("not a theme index (\"format\" is not \"{INDEX_FORMAT}\")"));
    }
    match v.get("version").and_then(Value::as_u64) {
        Some(n) if (1..=INDEX_VERSION).contains(&n) => {}
        Some(n) => return Err(format!("the theme index has version {n}; this Pinshuo reads up to {INDEX_VERSION}, update Pinshuo")),
        None => return Err("the theme index has no \"version\"".to_string()),
    }
    let list = v.get("themes").and_then(Value::as_array).ok_or("the theme index has no \"themes\" list")?;
    let mut index = Index { site: text_field(&v, "site"), ..Index::default() };
    for item in list {
        if index.entries.len() >= MAX_ENTRIES {
            index.skipped.push(Skipped { id: text_field(item, "id"), reason: format!("more than {MAX_ENTRIES} themes") });
            continue;
        }
        match parse_entry(item) {
            Ok(e) if index.entries.iter().any(|o| o.id == e.id) => index.skipped.push(Skipped { id: e.id, reason: "listed twice".to_string() }),
            Ok(e) => index.entries.push(e),
            Err((id, reason)) => index.skipped.push(Skipped { id, reason }),
        }
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, hue: &str) -> String {
        format!(
            r##"{{"id": "{id}", "name": "{name}", "nameEn": "{id} EN", "author": "Pinshuo-org", "license": "Apache-2.0", "hue": "{hue}", "file": "https://example.test/{id}.json", "extra": 1,
                "theme": {{"name": "{name}", "dark": {{"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}}, "light": {{"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}}}}}"##
        )
    }

    fn index(entries: &[String]) -> String {
        format!(r#"{{"format": "pinshuo-theme-index", "version": 1, "site": "https://example.test/", "themes": [{}]}}"#, entries.join(","))
    }

    #[test]
    fn an_index_lists_valid_entries_and_skips_the_rest_with_a_reason() {
        let text = index(&[
            entry("wechat", "微信", "green"),
            entry("dai", "黛青", "teal"),
            entry("Bad", "x", "red"),
            entry("wechat", "又一个", "green"),
            r#"{"id": "nocolours", "theme": {"name": "x"}}"#.to_string(),
            entry("qq", "QQ", "blue"),
        ]);
        let idx = parse(&text).unwrap();
        assert_eq!(idx.site, "https://example.test/");
        assert_eq!(idx.entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["wechat", "qq"]);
        let skipped: Vec<_> = idx.skipped.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(skipped, ["dai", "Bad", "wechat", "nocolours"]);
        assert!(idx.skipped[0].reason.contains("built-in"));
        let w = idx.get("wechat").unwrap();
        assert_eq!((w.name.as_str(), w.name_en.as_str(), w.hue.as_str(), w.dark.accent), ("微信", "wechat EN", "green", 0x2aae67));
        // what gets written is a theme file the catalog accepts, byte for byte the site's file
        let file = w.file_text();
        let t = themes::parse("wechat", &file, Origin::Builtin).unwrap();
        assert!(w.same_as(&t));
        assert!(file.starts_with("{\n  \"name\": \"微信\",\n  \"dark\": { \"surface\": \"#191919\""));
    }

    #[test]
    fn search_matches_every_word_against_id_names_and_hue() {
        let idx = parse(&index(&[entry("wechat", "微信", "green"), entry("qq", "QQ", "blue"), entry("spotify", "Spotify", "green")])).unwrap();
        let ids = |q: &str| idx.search(q).iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(""), ["wechat", "qq", "spotify"]);
        assert_eq!(ids("微信"), ["wechat"]);
        assert_eq!(ids("GREEN"), ["wechat", "spotify"]);
        assert_eq!(ids("绿"), ["wechat", "spotify"], "colour families match in Chinese too");
        assert_eq!(ids("green spot"), ["spotify"]);
        assert_eq!(ids("en"), ["wechat", "qq", "spotify"], "the English name \"<id> EN\" matches");
        assert!(ids("nothing-like-this").is_empty());
    }

    #[test]
    fn a_document_that_is_not_an_index_this_program_reads_is_refused() {
        assert!(parse("{").unwrap_err().contains("not valid JSON"));
        assert!(parse(r#"{"format": "other", "version": 1, "themes": []}"#).unwrap_err().contains("not a theme index"));
        assert!(parse(r#"{"format": "pinshuo-theme-index", "version": 2, "themes": []}"#).unwrap_err().contains("update Pinshuo"));
        assert!(parse(r#"{"format": "pinshuo-theme-index", "themes": []}"#).unwrap_err().contains("version"));
        assert!(parse(r#"{"format": "pinshuo-theme-index", "version": 1}"#).unwrap_err().contains("themes"));
        assert_eq!(parse(r#"{"format": "pinshuo-theme-index", "version": 1, "themes": []}"#).unwrap(), Index::default());
    }

    #[test]
    fn the_default_url_is_the_theme_site() {
        assert!(DEFAULT_INDEX_URL.starts_with("https://rime-themes.hagicode.com/"));
    }
}
