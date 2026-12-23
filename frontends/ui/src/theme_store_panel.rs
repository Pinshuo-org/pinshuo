//! The settings panel's theme library (decision 0075): the themes of the theme site (`pinshuo-rime-themes`, <https://rime-themes.hagicode.com>),
//! searched and installed as custom theme files (decision 0073). Pure logic, no Qt: the state of the row and its JSON for QML.
//!
//! The index is downloaded only when the user presses the row's button (never when the panel opens), on a thread of its own; the bridge hands the
//! result back to the Qt thread (`SettingsBridge::themeStoreLoad`). Searching filters the downloaded index (`pinshuo_config::theme_index::Entry::matches`,
//! the same rule as `pinshuo theme search`). Installing writes `<config>/themes/<id>.json` with the same text as the site's file; the panel then rescans
//! its catalog, so the new theme shows up among the swatches above at once.

use pinshuo_config::theme_index::{hue_label, Entry, Index};
use pinshuo_config::themes::{Catalog, Origin, Theme};
use serde_json::{json, Value};

use crate::theme;

/// The row's key: its value is the JSON of [`Store::json`].
pub const KEY: &str = "theme_store";

/// Most tiles shown at once; a search narrows the rest.
pub const MAX_SHOWN: usize = 60;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing downloaded yet.
    #[default]
    Idle,
    Loading,
    /// The index and where it came from.
    Ready(Index, String),
    Failed(String),
}

/// What the row shows: the download state, the search text, and a counter that goes up with each change (so QML notices).
#[derive(Debug, Clone, Default)]
pub struct Store {
    pub phase: Phase,
    pub query: String,
    pub seq: u64,
}

/// `installed` (the same file is in the folder), `differs` (a custom theme of that id exists with other colours or name: installing updates it) or `available`.
pub fn status(entry: &Entry, catalog: &Catalog) -> &'static str {
    match catalog.get(&entry.id) {
        Some(t) if entry.same_as(t) => "installed",
        Some(_) => "differs",
        None => "available",
    }
}

impl Store {
    /// Starts a download. False while one is running (the button is pressed twice).
    pub fn begin(&mut self) -> bool {
        if self.phase == Phase::Loading {
            return false;
        }
        self.phase = Phase::Loading;
        self.seq += 1;
        true
    }

    pub fn loaded(&mut self, result: Result<(Index, String), String>) {
        self.phase = match result {
            Ok((index, url)) => Phase::Ready(index, url),
            Err(why) => Phase::Failed(why),
        };
        self.seq += 1;
    }

    pub fn search(&mut self, query: &str) {
        self.query = query.trim().to_string();
        self.seq += 1;
    }

    pub fn index(&self) -> Option<&Index> {
        match &self.phase {
            Phase::Ready(index, _) => Some(index),
            _ => None,
        }
    }

    /// The row's state for QML. `current` is the `candidate-theme` in use, so its tile can say so.
    pub fn json(&self, catalog: &Catalog, current: &str) -> Value {
        let (phase, error, url) = match &self.phase {
            Phase::Idle => ("idle", "", ""),
            Phase::Loading => ("loading", "", ""),
            Phase::Ready(_, url) => ("ready", "", url.as_str()),
            Phase::Failed(why) => ("failed", why.as_str(), ""),
        };
        let mut out = json!({"phase": phase, "error": error, "url": url, "query": self.query, "seq": self.seq, "total": 0, "matched": 0, "themes": []});
        let Some(index) = self.index() else { return out };
        let found = index.search(&self.query);
        let shown: Vec<&Entry> = found.iter().take(MAX_SHOWN).copied().collect();
        // the same swatches as the theme row above, so a tile looks like the theme it installs
        let as_themes: Vec<Theme> = shown.iter().map(|e| Theme { id: e.id.clone(), name: e.name.clone(), dark: e.dark, light: e.light, origin: Origin::Custom(Default::default()) }).collect();
        let swatches = theme::with_loader(|l| l.swatches(&as_themes));
        let swatches = swatches.as_array().map(|a| &a[1..]).unwrap_or(&[]); // the first one is "跟随系统"
        let themes: Vec<Value> = shown
            .iter()
            .zip(swatches)
            .map(|(e, sw)| {
                json!({"id": e.id, "name": e.name, "nameEn": e.name_en, "hue": e.hue, "hueLabel": hue_label(&e.hue), "author": e.author, "license": e.license,
                       "status": status(e, catalog), "current": e.id == current, "dark": sw["dark"], "light": sw["light"]})
            })
            .collect();
        out["total"] = json!(index.entries.len());
        out["matched"] = json!(found.len());
        out["themes"] = Value::Array(themes);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_config::theme_index;

    const INDEX: &str = r##"{"format": "pinshuo-theme-index", "version": 1, "themes": [
        {"id": "wechat", "nameEn": "WeChat", "hue": "green", "theme": {"name": "微信", "dark": {"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}, "light": {"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}},
        {"id": "qq", "nameEn": "QQ", "hue": "blue", "theme": {"name": "QQ", "dark": {"surface": "#141a22", "text": "#e6edf5", "accent": "#3aa0ff"}, "light": {"surface": "#f3f7fb", "text": "#141a22", "accent": "#0b7ad6"}}}
    ]}"##;

    #[test]
    fn the_row_goes_from_idle_to_loading_to_a_searchable_list() {
        let cfg = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(Some(cfg.path()));
        let mut s = Store::default();
        assert_eq!(s.json(&catalog, "system")["phase"], "idle");
        assert!(s.begin());
        assert!(!s.begin(), "a second press while loading starts nothing");
        assert_eq!(s.json(&catalog, "system")["phase"], "loading");
        s.loaded(Err("offline".into()));
        let v = s.json(&catalog, "system");
        assert_eq!((v["phase"].as_str(), v["error"].as_str()), (Some("failed"), Some("offline")));
        assert!(s.begin());
        s.loaded(Ok((theme_index::parse(INDEX).unwrap(), "https://example.test/pinshuo/themes.json".into())));
        let v = s.json(&catalog, "system");
        assert_eq!((v["phase"].as_str(), v["total"].as_u64(), v["matched"].as_u64()), (Some("ready"), Some(2), Some(2)));
        assert_eq!(v["themes"][0]["name"], "微信");
        assert_eq!(v["themes"][0]["hueLabel"], "绿");
        assert_eq!(v["themes"][0]["status"], "available");
        assert!(v["themes"][0]["dark"]["surface"].is_string(), "tiles carry the derived swatch colours");
        s.search(" 蓝 ");
        let v = s.json(&catalog, "system");
        assert_eq!((v["query"].as_str(), v["matched"].as_u64(), v["themes"][0]["id"].as_str()), (Some("蓝"), Some(1), Some("qq")));
    }

    #[test]
    fn a_tile_says_whether_its_theme_is_installed_changed_or_in_use() {
        let cfg = tempfile::tempdir().unwrap();
        let index = theme_index::parse(INDEX).unwrap();
        let wechat = index.get("wechat").unwrap();
        pinshuo_config::themes::install(cfg.path(), "wechat", &wechat.file_text()).unwrap();
        let qq = index.get("qq").unwrap();
        pinshuo_config::themes::install(cfg.path(), "qq", &pinshuo_config::themes::render_file("旧的", qq.dark, qq.light)).unwrap();
        let catalog = Catalog::new(Some(cfg.path()));
        let mut s = Store::default();
        s.loaded(Ok((index, String::new())));
        let v = s.json(&catalog, "wechat");
        assert_eq!((v["themes"][0]["status"].as_str(), v["themes"][0]["current"].as_bool()), (Some("installed"), Some(true)));
        assert_eq!((v["themes"][1]["status"].as_str(), v["themes"][1]["current"].as_bool()), (Some("differs"), Some(false)));
    }
}
