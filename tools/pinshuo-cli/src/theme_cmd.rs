//! `pinshuo theme search|install|remove` (decision 0075): the themes of the theme site (`pinshuo-rime-themes`), installed as
//! custom theme files `<config>/themes/<id>.json` (decision 0073). The index is downloaded only when one of these commands runs.

use pinshuo_config::settings::{self, Source};
use pinshuo_config::theme_fetch;
use pinshuo_config::theme_index::{self, Entry, Index};
use pinshuo_config::themes::{self, Catalog, Variant};
use serde_json::{json, Value};

use crate::{Ctx, Failure, Output};

fn index(source: Option<&str>) -> Result<(String, Index), Failure> {
    let url = source.map(str::to_string).unwrap_or_else(theme_index::index_url);
    let idx = theme_fetch::fetch_index(&url).map_err(Failure)?;
    Ok((url, idx))
}

/// `installed` / `differs` (a file of that id exists with other colours or name, so installing updates it) / `available`.
fn status(entry: &Entry, catalog: &Catalog) -> &'static str {
    match catalog.get(&entry.id) {
        Some(t) if entry.same_as(t) => "installed",
        Some(_) => "differs",
        None => "available",
    }
}

fn variant(v: &Variant) -> Value {
    let hex = |c: u32| format!("#{c:06x}");
    json!({"surface": hex(v.surface), "text": hex(v.text), "accent": hex(v.accent)})
}

pub fn search(ctx: &Ctx, query: &[String], source: Option<&str>) -> Output {
    let catalog = ctx.store()?.themes();
    let (url, idx) = index(source)?;
    let query = query.join(" ");
    let found = idx.search(&query);
    let themes: Vec<Value> = found
        .iter()
        .map(|e| {
            json!({"id": e.id, "name": e.name, "nameEn": e.name_en, "hue": e.hue, "author": e.author, "license": e.license,
                   "status": status(e, &catalog), "dark": variant(&e.dark), "light": variant(&e.light)})
        })
        .collect();
    let skipped: Vec<Value> = idx.skipped.iter().map(|s| json!({"id": s.id, "reason": s.reason})).collect();
    let mut lines: Vec<String> = found.iter().map(|e| format!("{}\t{}\t{}\t{}\t{}", e.id, e.name, e.name_en, e.hue, status(e, &catalog))).collect();
    lines.push(format!("{} of {} themes from {url}", found.len(), idx.entries.len()));
    lines.extend(idx.skipped.iter().map(|s| format!("skipped\t{}\t{}", s.id, s.reason)));
    Ok((json!({"index": url, "query": query, "total": idx.entries.len(), "themes": themes, "skipped": skipped}), lines.join("\n")))
}

pub fn install(ctx: &Ctx, ids: &[String], source: Option<&str>, use_it: bool) -> Output {
    let store = ctx.store()?;
    if use_it && ids.len() != 1 {
        return Err(Failure("--use takes exactly one theme id".into()));
    }
    let (url, idx) = index(source)?;
    // check every id before writing anything
    let entries: Vec<&Entry> = ids
        .iter()
        .map(|id| idx.get(id).ok_or_else(|| Failure(format!("no theme \"{id}\" in {url} (pinshuo theme search lists them)"))))
        .collect::<Result<_, _>>()?;
    let mut done = Vec::new();
    let mut lines = Vec::new();
    for e in entries {
        let path = themes::install(store.dir(), &e.id, &e.file_text()).map_err(Failure)?;
        lines.push(format!("installed\t{}\t{}\t{}", e.id, e.name, path.display()));
        done.push(json!({"id": e.id, "name": e.name, "file": path.display().to_string()}));
    }
    let mut used = Value::Null;
    if use_it {
        let s = settings::find("candidate-theme").expect("candidate-theme is a setting");
        let value = store.set(s, &ids[0])?;
        lines.push(format!("candidate-theme\t{value}"));
        used = json!(value);
    }
    Ok((json!({"index": url, "installed": done, "candidateTheme": used}), lines.join("\n")))
}

pub fn remove(ctx: &Ctx, id: &str) -> Output {
    let store = ctx.store()?;
    let removed = themes::remove(store.dir(), id).map_err(Failure)?;
    if !removed {
        return Err(Failure(format!("no custom theme \"{id}\" in {}", themes::themes_dir(store.dir()).display())));
    }
    // The setting keeps the id; it reads as `system` until a file of that id comes back (decision 0073).
    let s = settings::find("candidate-theme").expect("candidate-theme is a setting");
    let was_current = store.read_raw(s)?.is_some_and(|v| v.trim() == id) && store.get(s)?.source == Source::InvalidFile;
    let mut text = format!("removed\t{id}");
    if was_current {
        text.push_str("\nthe candidate card was using it and now follows the system colours");
    }
    Ok((json!({"removed": id, "wasCurrent": was_current}), text))
}
