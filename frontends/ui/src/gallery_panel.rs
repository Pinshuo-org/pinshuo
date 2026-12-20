//! The "gallery" page of the settings panel: add pictures, give them titles, numbers and keywords, and delete them (decision 0067, item 7).
//!
//! The read/write rules all live in the `gallery` module of `pinshuo-config`: the command-line `pinshuo image` and this page write the same files (`index.json`, `files/`, `thumbs/`),
//! and the Gateway rereads the index by modification time. This file only does the panel's own work: it turns the text typed or dropped into the page into paths,
//! arranges the pictures into the JSON QML needs, and states every result in one sentence. No Qt dependency; has unit tests.
//!
//! Conventions (same as the command line):
//! - Adding gives the smallest free number; a picture whose stored bytes are already in the gallery is not added twice, and the existing one is selected instead.
//! - A refused edit changes nothing; asking for a number that another picture has is refused with that picture named, and the page then offers to swap.
//! - The gallery is the user's data: messages carry numbers and reasons, never keywords, and nothing here is written to the log.

use std::path::{Path, PathBuf};

use pinshuo_config::gallery::{Edit, Gallery, GalleryError, Picture, MAX_NUMBER, MAX_PICTURES, MAX_TITLE_CHARS};
use pinshuo_config::gallery_image::{Refusal, MAX_BYTES};
use pinshuo_config::gallery_keyword::{KeywordError, MAX_KEYWORDS, MAX_KEYWORD_CHARS};
use serde_json::{json, Value};

/// Result of one operation; `Model` turns it into one sentence on the status bar.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Wrote the index (the status bar flashes "saved").
    pub saved: bool,
    /// What to say to the user. `None` is a plain "saved"; when there is something to say, the status bar is red unless `saved` and `calm` are both true.
    pub message: Option<String>,
    /// The message is good news ("已添加 3 张"), not a complaint: the status bar stays calm.
    pub calm: bool,
    /// The picture the page should select (the one just added, or the existing one a duplicate points to).
    pub focus: Option<String>,
}

impl Outcome {
    fn saved() -> Self {
        Outcome { saved: true, message: None, calm: true, focus: None }
    }
    fn saved_with(message: String, focus: Option<String>) -> Self {
        Outcome { saved: true, message: Some(message), calm: true, focus }
    }
    fn nothing(message: String) -> Self {
        Outcome { saved: false, message: Some(message), calm: false, focus: None }
    }
    fn refused(e: &GalleryError) -> Self {
        let focus = match e {
            GalleryError::Duplicate { id, .. } => Some(id.clone()),
            _ => None,
        };
        Outcome { saved: false, message: Some(describe(e)), calm: false, focus }
    }
}

fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

/// One sentence for a refusal. Numbers and limits only: no titles, keywords or file names.
pub fn describe(e: &GalleryError) -> String {
    match e {
        GalleryError::Refused(Refusal::TooLarge { bytes }) => format!("图片太大：{} MB，上限 {} MB", mib(*bytes).max(1), mib(MAX_BYTES)),
        GalleryError::Refused(Refusal::UnsupportedType) => "只收 PNG、JPEG、WebP 和 GIF 图片".into(),
        GalleryError::Refused(Refusal::Damaged) => "这张图片打不开，文件可能已损坏".into(),
        GalleryError::Refused(Refusal::TooManyPixels { .. }) => "图片像素太多，缩小后再加".into(),
        GalleryError::Refused(Refusal::AnimatedWebp) => "不收动图 WebP；动画请用 GIF".into(),
        GalleryError::Duplicate { number, .. } => format!("这张图已经在图库里，是 #{number}"),
        GalleryError::NumberTaken { number, .. } => format!("#{number} 已经是另一张图的号码"),
        GalleryError::BadNumber => format!("号码是 1 到 {MAX_NUMBER} 的整数"),
        GalleryError::BadTitle => format!("标题最多 {MAX_TITLE_CHARS} 个字，不能含控制字符"),
        GalleryError::Keyword(KeywordError::Empty) => "关键词不能是空的".into(),
        GalleryError::Keyword(KeywordError::TooLong) => format!("一个关键词最多 {MAX_KEYWORD_CHARS} 个字"),
        GalleryError::Keyword(KeywordError::BadCharacter) => "关键词里不能有空格或控制字符".into(),
        GalleryError::Keyword(KeywordError::BadSpelling) => "等号后面的拼音只能写小写字母 a 到 z，多种读法用斜杠隔开".into(),
        GalleryError::Keyword(KeywordError::TooMany) => format!("一张图最多 {MAX_KEYWORDS} 个关键词"),
        GalleryError::Full => format!("图库最多放 {MAX_PICTURES} 张"),
        GalleryError::NoSuchPicture => "这张图已经不在图库里了".into(),
        GalleryError::NoDirectory => "没有图库文件夹：设置环境变量 PINSHUO_IMAGES_DIR 指到一个文件夹".into(),
        GalleryError::InUse(_) => "图库正被另一个程序改写，稍后再试".into(),
        GalleryError::Unreadable(path) => format!("图库索引读不了，已原样保留：{}", path.display()),
        GalleryError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => "找不到这个文件".into(),
        GalleryError::Io { source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied => "没有权限读写这个文件".into(),
        GalleryError::Io { .. } => "读写图库文件失败".into(),
    }
}

/// Text for the reason a file was skipped, shortest form, for the tally ("重复 2、格式不对 1").
fn tally_word(e: &GalleryError) -> &'static str {
    match e {
        GalleryError::Duplicate { .. } => "重复",
        GalleryError::Refused(Refusal::UnsupportedType) => "格式不对",
        GalleryError::Refused(Refusal::TooLarge { .. }) => "太大",
        GalleryError::Refused(Refusal::TooManyPixels { .. }) => "像素太多",
        GalleryError::Refused(Refusal::Damaged) => "打不开",
        GalleryError::Refused(Refusal::AnimatedWebp) => "动图 WebP",
        GalleryError::Full => "图库已满",
        GalleryError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => "找不到文件",
        _ => "出错",
    }
}

/// The paths in a block of text typed, pasted or dropped into the page: one per line, quotes and `file://` URLs accepted, `~/` expanded.
/// A line that is not a file but whose space-separated words all are (several paths typed on one line) counts as those files.
pub fn parse_paths(text: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let one = resolve(line, home);
        if one.exists() {
            paths.push(one);
            continue;
        }
        let words: Vec<PathBuf> = line.split_whitespace().map(|w| resolve(w, home)).collect();
        if words.len() > 1 && words.iter().all(|w| w.exists()) {
            paths.extend(words);
        } else {
            paths.push(one);
        }
    }
    paths
}

fn resolve(item: &str, home: Option<&Path>) -> PathBuf {
    let item = item.trim();
    let item = if item.len() >= 2 && ((item.starts_with('"') && item.ends_with('"')) || (item.starts_with('\'') && item.ends_with('\''))) { &item[1..item.len() - 1] } else { item };
    if let Some(rest) = item.strip_prefix("file://") {
        // `file:///home/x` and `file://localhost/home/x` on Linux, `file:///C:/x` on Windows.
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decode(rest);
        let decoded = if cfg!(windows) && decoded.starts_with('/') && decoded.as_bytes().get(2) == Some(&b':') { decoded[1..].to_owned() } else { decoded };
        return PathBuf::from(decoded);
    }
    if let (Some(rest), Some(home)) = (item.strip_prefix("~/"), home) {
        return home.join(rest);
    }
    PathBuf::from(item)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The sentence after a batch: what was added, and what was skipped and why.
fn batch_message(added: usize, skipped: &[&'static str], single_refusal: Option<String>) -> Option<String> {
    if let Some(one) = single_refusal {
        return Some(one);
    }
    let mut parts = Vec::new();
    if added > 0 {
        parts.push(format!("已添加 {added} 张"));
    }
    if !skipped.is_empty() {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for word in skipped {
            match counts.iter_mut().find(|(w, _)| w == word) {
                Some((_, n)) => *n += 1,
                None => counts.push((word, 1)),
            }
        }
        let detail = counts.iter().map(|(w, n)| format!("{w} {n}")).collect::<Vec<_>>().join("、");
        parts.push(format!("跳过 {} 张（{detail}）", skipped.len()));
    }
    (!parts.is_empty()).then(|| parts.join("；"))
}

/// Adds the pictures named by `text` (see [`parse_paths`]). One file: its own refusal is stated in full. Several: a tally.
pub fn add_paths(gallery: &Gallery, text: &str, home: Option<&Path>) -> Outcome {
    let paths = parse_paths(text, home);
    if paths.is_empty() {
        return Outcome::nothing("先输入图片的路径，或把图片文件拖进来".into());
    }
    let mut added = 0;
    let mut skipped: Vec<&'static str> = Vec::new();
    let mut last: Option<String> = None;
    let mut first_refusal: Option<Outcome> = None;
    for path in &paths {
        match gallery.add_file(path) {
            Ok(picture) => {
                added += 1;
                last = Some(picture.id);
            }
            Err(e) => {
                if matches!(e, GalleryError::Unreadable(_) | GalleryError::NoDirectory | GalleryError::InUse(_)) {
                    // Nothing more can succeed; say why and stop.
                    return Outcome::refused(&e);
                }
                skipped.push(tally_word(&e));
                // The first refusal is the one a single file states in full, and a duplicate in it points the page at the picture already there.
                first_refusal.get_or_insert_with(|| Outcome::refused(&e));
            }
        }
    }
    if paths.len() == 1 {
        return match first_refusal {
            Some(refusal) => refusal,
            None => Outcome::saved_with("已添加 1 张，给它写几个关键词".into(), last),
        };
    }
    let focus = last.or_else(|| first_refusal.and_then(|o| o.focus));
    let message = batch_message(added, &skipped, None);
    Outcome { saved: added > 0, message, calm: added > 0, focus }
}

/// Adds a picture that arrived as bytes (the clipboard). `name` is what the title is made of (`None` leaves it empty).
pub fn add_bytes(gallery: &Gallery, bytes: &[u8], name: Option<&str>) -> Outcome {
    if bytes.is_empty() {
        return Outcome::nothing("剪贴板里没有图片".into());
    }
    match gallery.add_bytes(bytes, name) {
        Ok(picture) => Outcome::saved_with("已添加 1 张，给它写几个关键词".into(), Some(picture.id)),
        Err(e) => Outcome::refused(&e),
    }
}

fn parse_number(text: &str) -> Result<u32, GalleryError> {
    let text = text.trim().trim_start_matches('#');
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) || text.len() > 5 {
        return Err(GalleryError::BadNumber);
    }
    text.parse().map_err(|_| GalleryError::BadNumber)
}

/// One field edit. `field` is `title`, `number` (digits, `#` allowed) or `keywords` (a JSON array of specs: `word` or `word=spell/spell`).
pub fn edit(gallery: &Gallery, id: &str, field: &str, value: &str) -> Outcome {
    let edit = match field {
        "title" => Edit { title: Some(value.to_owned()), ..Edit::default() },
        "number" => match parse_number(value) {
            Ok(n) => Edit { number: Some(n), ..Edit::default() },
            Err(e) => return Outcome::refused(&e),
        },
        "keywords" => match serde_json::from_str::<Vec<String>>(value) {
            Ok(specs) => Edit { keywords: Some(specs), ..Edit::default() },
            Err(_) => return Outcome::nothing("关键词没有读懂，请重试".into()),
        },
        _ => return Outcome::nothing("这一项不能改".into()),
    };
    match gallery.edit(id, &edit) {
        Ok(_) => Outcome::saved(),
        Err(e) => Outcome::refused(&e),
    }
}

/// Exchange the numbers of two pictures.
pub fn swap(gallery: &Gallery, a: &str, b: &str) -> Outcome {
    match gallery.swap_numbers(a, b) {
        Ok(()) => Outcome::saved_with("号码已互换".into(), Some(a.to_owned())),
        Err(e) => Outcome::refused(&e),
    }
}

/// Delete a picture (its files too).
pub fn remove(gallery: &Gallery, id: &str) -> Outcome {
    match gallery.remove(id) {
        Ok(picture) => Outcome::saved_with(format!("已删除 #{}", picture.number), None),
        Err(e) => Outcome::refused(&e),
    }
}

fn picture_json(gallery: &Gallery, p: &Picture) -> Value {
    let file = gallery.file_path(p);
    let thumb = gallery.thumbnail_path(p);
    let thumb = if thumb.exists() { thumb } else { file.clone() };
    let keywords: Vec<Value> = p
        .keywords
        .iter()
        .map(|k| {
            let reading = k.pinyin.first().cloned().unwrap_or_default();
            // ASCII words stand for themselves; showing "ok" under "ok" says nothing.
            let reading = if reading.eq_ignore_ascii_case(&k.text) { String::new() } else { reading };
            json!({"text": k.text, "spec": k.spec(), "pinyin": reading, "manual": !k.manual.is_empty()})
        })
        .collect();
    json!({
        "id": p.id, "number": p.number, "title": p.title, "kind": p.kind.extension(),
        "bytes": p.bytes, "width": p.width, "height": p.height, "created": p.created, "uses": p.uses,
        "file": file.to_string_lossy(), "thumb": thumb.to_string_lossy(), "keywords": keywords,
    })
}

/// What the page shows: `{"pictures":[…], "error":"", "unreadable":false, "focus":"<id>", "seq":N}`, by number. `seq` goes up with every result that names a picture to select, so QML notices a repeat.
/// If the index cannot be read, the list is empty, `error` says why and `unreadable` is true (the page then refuses to edit).
pub fn gallery_json(gallery: &Gallery, focus: Option<&str>, seq: u64) -> Value {
    match gallery.list() {
        Ok(mut list) => {
            list.sort_by_key(|p| p.number);
            json!({"pictures": list.iter().map(|p| picture_json(gallery, p)).collect::<Vec<_>>(), "error": "", "unreadable": false, "focus": focus.unwrap_or(""), "seq": seq})
        }
        Err(e) => json!({"pictures": [], "error": describe(&e), "unreadable": matches!(e, GalleryError::Unreadable(_)), "focus": "", "seq": seq}),
    }
}

/// The gallery page's value when there is no gallery directory.
pub fn missing_json(seq: u64) -> Value {
    json!({"pictures": [], "error": describe(&GalleryError::NoDirectory), "unreadable": true, "focus": "", "seq": seq})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(color: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[color; 4 * 4 * 4]).unwrap();
        drop(w);
        out
    }

    fn open() -> (tempfile::TempDir, Gallery) {
        let dir = tempfile::tempdir().unwrap();
        let g = Gallery::open(dir.path().join("images"));
        (dir, g)
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn paths_accept_quotes_urls_tilde_and_several_words_on_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let a = write(dir.path(), "a b.png", &png(1));
        let c = write(dir.path(), "c.png", &png(2));
        let d = write(dir.path(), "d.png", &png(3));
        let text = format!("\"{}\"\nfile://{}\n{} {}\n# a comment\n\n~/missing.png", a.display(), c.display().to_string().replace(' ', "%20"), c.display(), d.display());
        let paths = parse_paths(&text, Some(Path::new("/home/me")));
        assert_eq!(paths, vec![a, c.clone(), c, d, PathBuf::from("/home/me/missing.png")]);
    }

    #[test]
    fn a_path_with_spaces_stays_one_path_when_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let a = write(dir.path(), "two words.png", &png(1));
        assert_eq!(parse_paths(&a.display().to_string(), None), vec![a]);
    }

    #[test]
    fn percent_decoding_handles_a_stray_percent_at_the_end() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("x%2"), "x%2");
        assert_eq!(percent_decode("%e6%b5%8b"), "测");
    }

    #[test]
    fn adding_one_picture_selects_it_and_says_what_to_do_next() {
        let (dir, g) = open();
        let file = write(dir.path(), "cat.png", &png(10));
        let out = add_paths(&g, &file.display().to_string(), None);
        assert!(out.saved && out.calm);
        assert!(out.message.unwrap().contains("关键词"));
        let list = g.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(out.focus.as_deref(), Some(list[0].id.as_str()));
        assert_eq!(list[0].number, 1);
    }

    #[test]
    fn adding_the_same_picture_again_points_at_the_one_already_there() {
        let (dir, g) = open();
        let file = write(dir.path(), "cat.png", &png(10));
        add_paths(&g, &file.display().to_string(), None);
        let out = add_paths(&g, &file.display().to_string(), None);
        assert!(!out.saved && !out.calm);
        assert!(out.message.as_deref().unwrap().contains("#1"));
        assert_eq!(out.focus.as_deref(), Some(g.list().unwrap()[0].id.as_str()));
        assert_eq!(g.list().unwrap().len(), 1);
    }

    #[test]
    fn a_batch_adds_what_it_can_and_tallies_the_rest() {
        let (dir, g) = open();
        let a = write(dir.path(), "a.png", &png(1));
        let b = write(dir.path(), "b.png", &png(2));
        let bad = write(dir.path(), "c.png", b"not a picture at all");
        let text = format!("{}\n{}\n{}\n{}", a.display(), b.display(), a.display(), bad.display());
        let out = add_paths(&g, &text, None);
        assert!(out.saved && out.calm);
        assert_eq!(out.message.as_deref(), Some("已添加 2 张；跳过 2 张（重复 1、格式不对 1）"));
        assert_eq!(g.list().unwrap().len(), 2);
        // The last one added is selected.
        let last = g.list().unwrap().into_iter().find(|p| p.number == 2).unwrap();
        assert_eq!(out.focus.as_deref(), Some(last.id.as_str()));
    }

    #[test]
    fn a_missing_file_and_an_empty_input_are_said_plainly() {
        let (dir, g) = open();
        let out = add_paths(&g, &dir.path().join("none.png").display().to_string(), None);
        assert!(!out.saved);
        assert_eq!(out.message.as_deref(), Some("找不到这个文件"));
        assert_eq!(add_paths(&g, "  \n ", None).message.as_deref(), Some("先输入图片的路径，或把图片文件拖进来"));
    }

    #[test]
    fn clipboard_bytes_are_added_or_refused_like_files() {
        let (_dir, g) = open();
        assert!(add_bytes(&g, &png(5), None).saved);
        assert_eq!(add_bytes(&g, &[], None).message.as_deref(), Some("剪贴板里没有图片"));
        assert_eq!(add_bytes(&g, b"hello", None).message.as_deref(), Some("只收 PNG、JPEG、WebP 和 GIF 图片"));
        assert_eq!(g.list().unwrap().len(), 1);
    }

    #[test]
    fn editing_title_number_and_keywords_goes_through_the_library() {
        let (dir, g) = open();
        let a = write(dir.path(), "a.png", &png(1));
        let b = write(dir.path(), "b.png", &png(2));
        add_paths(&g, &format!("{}\n{}", a.display(), b.display()), None);
        let list = g.list().unwrap();
        let (one, two) = (list.iter().find(|p| p.number == 1).unwrap().id.clone(), list.iter().find(|p| p.number == 2).unwrap().id.clone());

        assert!(edit(&g, &one, "title", "猫").saved);
        assert_eq!(g.get(&one).unwrap().title, "猫");
        assert!(edit(&g, &one, "keywords", r#"["变化","ok","女=nv"]"#).saved);
        let kws = g.get(&one).unwrap().keywords;
        assert_eq!(kws.len(), 3);
        assert!(kws[0].pinyin.contains(&"bianhua".to_owned()));

        // The number another picture has is refused, with the number said; nothing changes.
        let out = edit(&g, &one, "number", "#2");
        assert!(!out.saved);
        assert_eq!(out.message.as_deref(), Some("#2 已经是另一张图的号码"));
        assert_eq!(g.get(&one).unwrap().number, 1);
        assert!(edit(&g, &one, "number", "7").saved);
        assert_eq!(g.get(&one).unwrap().number, 7);
        assert_eq!(edit(&g, &one, "number", "abc").message.as_deref(), Some("号码是 1 到 9999 的整数"));
        assert_eq!(edit(&g, &one, "number", "0").message.as_deref(), Some("号码是 1 到 9999 的整数"));
        assert_eq!(edit(&g, &one, "keywords", "not json").message.as_deref(), Some("关键词没有读懂，请重试"));
        assert!(edit(&g, &one, "keywords", r#"["a b"]"#).message.unwrap().contains("空格"));
        assert_eq!(edit(&g, &one, "colour", "x").message.as_deref(), Some("这一项不能改"));

        let out = swap(&g, &one, &two);
        assert!(out.saved);
        assert_eq!((g.get(&one).unwrap().number, g.get(&two).unwrap().number), (2, 7));
    }

    #[test]
    fn removing_names_the_number_and_a_second_removal_is_refused() {
        let (dir, g) = open();
        let a = write(dir.path(), "a.png", &png(1));
        add_paths(&g, &a.display().to_string(), None);
        let id = g.list().unwrap()[0].id.clone();
        assert_eq!(remove(&g, &id).message.as_deref(), Some("已删除 #1"));
        assert!(g.list().unwrap().is_empty());
        assert_eq!(remove(&g, &id).message.as_deref(), Some("这张图已经不在图库里了"));
    }

    #[test]
    fn the_page_json_lists_by_number_with_pinyin_and_usable_picture_paths() {
        let (dir, g) = open();
        let a = write(dir.path(), "a.png", &png(1));
        let b = write(dir.path(), "b.png", &png(2));
        add_paths(&g, &format!("{}\n{}", a.display(), b.display()), None);
        let two = g.list().unwrap().into_iter().find(|p| p.number == 2).unwrap().id;
        edit(&g, &two, "keywords", r#"["变化","ok"]"#);
        let v = gallery_json(&g, Some(&two), 3);
        assert_eq!(v["seq"], 3);
        assert_eq!(v["focus"], two.as_str());
        assert_eq!(v["error"], "");
        let pictures = v["pictures"].as_array().unwrap();
        assert_eq!(pictures.iter().map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2]);
        let with_keywords = pictures.iter().find(|p| p["id"] == two.as_str()).unwrap();
        assert_eq!(with_keywords["keywords"][0]["text"], "变化");
        assert_eq!(with_keywords["keywords"][0]["pinyin"], "bianhua");
        // An ASCII word has no reading line of its own.
        assert_eq!(with_keywords["keywords"][1]["pinyin"], "");
        assert!(Path::new(with_keywords["thumb"].as_str().unwrap()).exists());
        assert!(Path::new(with_keywords["file"].as_str().unwrap()).exists());
    }

    #[test]
    fn an_unreadable_index_is_reported_and_left_alone() {
        let (_dir, g) = open();
        std::fs::create_dir_all(g.dir()).unwrap();
        std::fs::write(g.index_path(), "{ this is not json").unwrap();
        let v = gallery_json(&g, None, 0);
        assert_eq!(v["unreadable"], true);
        assert!(v["error"].as_str().unwrap().contains("index.json"));
        let out = remove(&g, "0123456789abcdef");
        assert!(!out.saved);
        assert_eq!(std::fs::read_to_string(g.index_path()).unwrap(), "{ this is not json");
    }

    #[test]
    fn a_missing_directory_says_which_variable_to_set() {
        let v = missing_json(0);
        assert_eq!(v["unreadable"], true);
        assert!(v["error"].as_str().unwrap().contains("PINSHUO_IMAGES_DIR"));
    }

    #[test]
    fn messages_never_carry_a_keyword_or_title() {
        // Every refusal that could name user text names a number or a limit instead.
        let e = GalleryError::Duplicate { id: "x".into(), number: 4, title: "秘密".into() };
        assert!(!describe(&e).contains("秘密"));
        let e = GalleryError::NumberTaken { number: 4, owner: "x".into(), owner_title: "秘密".into() };
        assert!(!describe(&e).contains("秘密"));
    }
}
