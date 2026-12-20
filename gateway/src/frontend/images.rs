//! Image candidates (decision 0067): read-only view of the person's gallery, prefix mode (`#3`), and keyword matching (characters and stored pinyin).
//!
//! Rules:
//! - Off by default (`images` setting in `settings_dir`; when `settings_dir` is unset or `images` is not `on`, nothing is read, listed or offered).
//! - Never active in a sensitive field (`SessionState.no_learn`).
//! - Never logs picture titles, keywords, file names, ids or paths.
//! - Re-reads `index.json` only when its modification time changes; an unreadable index acts as an empty gallery and is never overwritten.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use pinshuo_config::gallery_read::{self, Entry};
use pinshuo_config::settings::{Store, IMAGES, IMAGES_KEYWORDS, IMAGES_MAX, IMAGES_PREFIX};
use pinshuo_proto::client::{self as pb, PinyinOutcome};

use super::error::Failure;
use super::pinyin::{PAGE_SIZE, VK_DOWN, VK_NEXT, VK_PRIOR, VK_SPACE, VK_UP};
use super::session::{Core, SessionState};

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_DIGIT_0: u32 = 0x30;
const VK_DIGIT_9: u32 = 0x39;
const VK_NUMPAD_0: u32 = 0x60;
const VK_NUMPAD_9: u32 = 0x69;

/// Effective image-candidate settings read from `settings_dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub prefix: char,
    pub keywords: bool,
    pub max: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            prefix: '#',
            keywords: true,
            max: 2,
        }
    }
}

/// Shared read-only cache of the gallery index and settings location.
pub(crate) struct Images {
    settings_dir: Option<PathBuf>,
    images_dir: Option<PathBuf>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    modified: Option<SystemTime>,
    entries: Vec<Entry>,
}

impl Images {
    pub fn new(settings_dir: Option<PathBuf>, images_dir: Option<PathBuf>) -> Self {
        Self {
            settings_dir,
            images_dir,
            cache: Mutex::new(Cache::default()),
        }
    }

    pub fn from_env(settings_dir: Option<&Path>) -> Self {
        Self::new(
            settings_dir.map(Path::to_path_buf),
            gallery_read::images_dir(),
        )
    }

    /// Reads current settings from disk; returns disabled when no settings directory is configured or `images` is off.
    pub fn settings(&self) -> Settings {
        let Some(dir) = self.settings_dir.as_deref() else {
            return Settings::default();
        };
        let store = Store::new(dir);
        let enabled = store
            .get(&IMAGES)
            .is_ok_and(|e| e.value.eq_ignore_ascii_case("on"));
        if !enabled {
            return Settings::default();
        }
        let prefix = store
            .get(&IMAGES_PREFIX)
            .ok()
            .and_then(|e| e.value.chars().next())
            .unwrap_or('#');
        let keywords = store
            .get(&IMAGES_KEYWORDS)
            .map_or(true, |e| e.value.eq_ignore_ascii_case("on"));
        let max = store
            .get(&IMAGES_MAX)
            .ok()
            .and_then(|e| e.value.parse::<usize>().ok())
            .map_or(2, |n| n.clamp(1, 5));
        Settings {
            enabled: true,
            prefix,
            keywords,
            max,
        }
    }

    /// Current gallery entries, re-read only when `index.json`'s modification time changed.
    pub fn entries(&self) -> Vec<Entry> {
        let Some(dir) = self.images_dir.as_deref() else {
            return Vec::new();
        };
        let modified = gallery_read::index_modified(dir);
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.modified == modified {
            return cache.entries.clone();
        }
        cache.modified = modified;
        cache.entries = match modified {
            None => Vec::new(),
            Some(_) => gallery_read::read(dir).unwrap_or_default(),
        };
        cache.entries.clone()
    }
}

/// Active prefix-mode picture picker (`#`, `#3`, ...). Owned by the Gateway; backends never see it.
#[derive(Debug, Clone)]
pub(crate) struct PrefixState {
    pub prefix: char,
    pub digits: String,
    pub entries: Vec<Entry>,
    pub highlight: usize,
    pub snapshot: u64,
}

impl PrefixState {
    fn new(prefix: char, all: Vec<Entry>, snapshot: u64) -> Self {
        let mut s = Self {
            prefix,
            digits: String::new(),
            entries: Vec::new(),
            highlight: 0,
            snapshot,
        };
        s.apply_filter(all);
        s
    }

    fn apply_filter(&mut self, all: Vec<Entry>) {
        if self.digits.is_empty() {
            self.entries = all;
        } else {
            let exact: Option<u32> = self.digits.parse().ok();
            let mut hits: Vec<Entry> = all
                .into_iter()
                .filter(|e| e.number.to_string().starts_with(&self.digits))
                .collect();
            hits.sort_by_key(|e| (exact != Some(e.number), e.number));
            self.entries = hits;
        }
        self.highlight = 0;
        self.snapshot += 1;
    }

    fn preedit(&self) -> String {
        format!("{}{}", self.prefix, self.digits)
    }

    fn page_count(&self) -> usize {
        self.entries.len().div_ceil(PAGE_SIZE)
    }

    fn page_index(&self) -> usize {
        self.highlight / PAGE_SIZE
    }

    pub(crate) fn index_in_page(&self, row: usize) -> Option<usize> {
        let idx = self.page_index() * PAGE_SIZE + row;
        (idx < self.entries.len()).then_some(idx)
    }

    pub(crate) fn candidate_page(&self) -> pb::CandidatePage {
        let start = (self.page_index() * PAGE_SIZE).min(self.entries.len());
        let end = (start + PAGE_SIZE).min(self.entries.len());
        let slice = &self.entries[start..end];
        pb::CandidatePage {
            snapshot: self.snapshot,
            page_index: self.page_index() as u32,
            page_count: self.page_count() as u32,
            page_size: PAGE_SIZE as u32,
            total: self.entries.len() as u32,
            texts: slice.iter().map(label_of).collect(),
            highlight_in_page: (self.highlight % PAGE_SIZE) as u32,
            sources: Vec::new(),
            lanes: Vec::new(),
            preferred: 0,
            picture_ids: slice.iter().map(|e| e.id.clone()).collect(),
        }
    }

    fn composing(&self) -> pb::PinyinResult {
        let preedit = self.preedit();
        let cursor = preedit.len() as u32;
        pb::PinyinResult {
            code: PinyinOutcome::Composing as i32,
            commit_text: String::new(),
            preedit,
            cursor,
            page: Some(self.candidate_page()),
            composition_lost: false,
            commit_image: String::new(),
        }
    }

    fn move_up(&mut self) {
        self.highlight = self.highlight.saturating_sub(1);
    }

    fn move_down(&mut self) {
        if self.highlight + 1 < self.entries.len() {
            self.highlight += 1;
        }
    }

    fn page_up(&mut self) {
        let page = self.page_index();
        if page > 0 {
            self.highlight = (page - 1) * PAGE_SIZE;
        }
    }

    fn page_down(&mut self) {
        let page = self.page_index();
        if page + 1 < self.page_count() {
            self.highlight = (page + 1) * PAGE_SIZE;
        }
    }
}

/// Maps one of the configured prefix characters (`#`, `@`, `/`, `\`, `~`) to `(virtual_key, shift)`.
pub(crate) fn prefix_key(prefix: char) -> Option<(u32, bool)> {
    match prefix {
        '#' => Some((0x33, true)),
        '@' => Some((0x32, true)),
        '/' => Some((0xBF, false)),
        '\\' => Some((0xDC, false)),
        '~' => Some((0xC0, true)),
        _ => None,
    }
}

/// Readable label for a picture candidate (used in `CandidatePage.texts` for windows that cannot draw images).
pub(crate) fn label_of(entry: &Entry) -> String {
    if entry.title.is_empty() {
        format!("#{}", entry.number)
    } else {
        entry.title.clone()
    }
}

/// A committed-picture result (ADR 0067 item 4: `commit_image` instead of `commit_text`).
pub(crate) fn committed(id: String) -> pb::PinyinResult {
    pb::PinyinResult {
        code: PinyinOutcome::Committed as i32,
        commit_text: String::new(),
        preedit: String::new(),
        cursor: 0,
        page: None,
        composition_lost: false,
        commit_image: id,
    }
}

fn cancelled() -> pb::PinyinResult {
    pb::PinyinResult {
        code: PinyinOutcome::Cancelled as i32,
        commit_text: String::new(),
        preedit: String::new(),
        cursor: 0,
        page: None,
        composition_lost: false,
        commit_image: String::new(),
    }
}

fn unhandled(state: &PrefixState) -> pb::PinyinResult {
    pb::PinyinResult {
        code: PinyinOutcome::Unhandled as i32,
        commit_text: String::new(),
        preedit: state.preedit(),
        cursor: state.preedit().len() as u32,
        page: Some(state.candidate_page()),
        composition_lost: false,
        commit_image: String::new(),
    }
}

fn digit_of(vk: u32) -> Option<char> {
    match vk {
        VK_DIGIT_0..=VK_DIGIT_9 => char::from_u32(vk),
        VK_NUMPAD_0..=VK_NUMPAD_9 => char::from_u32(b'0' as u32 + (vk - VK_NUMPAD_0)),
        _ => None,
    }
}

/// Starts prefix mode if `key` matches the configured prefix while idle and allowed. Returns `Some(result)` when started.
pub(crate) fn maybe_start_prefix(
    core: &Core,
    st: &mut SessionState,
    key: &pb::KeyEvent,
) -> Option<pb::PinyinResult> {
    if st.no_learn || st.composition.is_some() || st.image_prefix.is_some() {
        return None;
    }
    let m = key.modifiers.unwrap_or_default();
    if m.control || m.alt || m.meta {
        return None;
    }
    let settings = core.images.settings();
    if !settings.enabled {
        return None;
    }
    let (vk, want_shift) = prefix_key(settings.prefix)?;
    if key.virtual_key != vk || m.shift != want_shift {
        return None;
    }
    let entries = core.images.entries();
    st.multi_snapshot += 1;
    let state = PrefixState::new(settings.prefix, entries, st.multi_snapshot);
    let reply = state.composing();
    st.image_prefix = Some(state);
    Some(reply)
}

/// Handles a key while prefix mode is active.
pub(crate) fn key_prefix(core: &Core, st: &mut SessionState, key: &pb::KeyEvent) -> pb::PinyinResult {
    let vk = key.virtual_key;
    let m = key.modifiers.unwrap_or_default();
    if m.shift || m.control || m.alt || m.meta {
        return unhandled(st.image_prefix.as_ref().expect("checked by caller"));
    }
    if let Some(d) = digit_of(vk) {
        let all = core.images.entries();
        let state = st.image_prefix.as_mut().expect("checked by caller");
        if state.digits.len() < 4 {
            state.digits.push(d);
            state.apply_filter(all);
        }
        return state.composing();
    }
    match vk {
        VK_BACKSPACE => {
            let all = core.images.entries();
            let state = st.image_prefix.as_mut().expect("checked by caller");
            if state.digits.pop().is_none() {
                st.image_prefix = None;
                return cancelled();
            }
            state.apply_filter(all);
            state.composing()
        }
        VK_ESCAPE => {
            st.image_prefix = None;
            cancelled()
        }
        VK_SPACE | VK_RETURN => {
            let picked = st
                .image_prefix
                .as_ref()
                .and_then(|s| s.entries.get(s.highlight))
                .map(|e| e.id.clone());
            match picked {
                Some(id) => {
                    st.image_prefix = None;
                    committed(id)
                }
                None => st.image_prefix.as_ref().expect("checked by caller").composing(),
            }
        }
        VK_UP => {
            let state = st.image_prefix.as_mut().expect("checked by caller");
            state.move_up();
            state.composing()
        }
        VK_DOWN => {
            let state = st.image_prefix.as_mut().expect("checked by caller");
            state.move_down();
            state.composing()
        }
        VK_PRIOR => {
            let state = st.image_prefix.as_mut().expect("checked by caller");
            state.page_up();
            state.composing()
        }
        VK_NEXT => {
            let state = st.image_prefix.as_mut().expect("checked by caller");
            state.page_down();
            state.composing()
        }
        _ => unhandled(st.image_prefix.as_ref().expect("checked by caller")),
    }
}

/// Paging while prefix mode is active.
pub(crate) fn page_prefix(
    st: &mut SessionState,
    direction: pb::PageDirection,
) -> Result<pb::CandidatePage, Failure> {
    let state = st.image_prefix.as_mut().ok_or_else(Failure::stale_candidates)?;
    match direction {
        pb::PageDirection::Previous => state.page_up(),
        _ => state.page_down(),
    }
    Ok(state.candidate_page())
}

/// Selection while prefix mode is active.
pub(crate) fn select_prefix(
    st: &mut SessionState,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    let state = st.image_prefix.as_ref().ok_or_else(Failure::stale_candidates)?;
    if snapshot != 0 && snapshot != state.snapshot {
        return Err(Failure::stale_candidates());
    }
    let idx = state
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    let id = state.entries[idx].id.clone();
    st.image_prefix = None;
    Ok(committed(id))
}

/// Matches gallery entries against the current composition's pinyin letters and first-page text candidates.
pub(crate) fn match_keywords(
    entries: &[Entry],
    preedit: &str,
    texts: &[String],
    max: usize,
) -> Vec<(String, String)> {
    if max == 0 || entries.is_empty() {
        return Vec::new();
    }
    let letters = super::pinyin_multi::letters(preedit);
    let page0 = &texts[..texts.len().min(PAGE_SIZE)];
    let mut out = Vec::new();
    for entry in entries {
        let hit = entry.keywords.iter().any(|kw| {
            (!letters.is_empty() && kw.matches_letters(&letters))
                || page0.iter().any(|t| kw.matches_text(t))
        });
        if hit {
            out.push((entry.id.clone(), label_of(entry)));
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Recomputes `st.composition.images` after a composition changes (keyword mode).
pub(crate) fn attach(core: &Core, st: &mut SessionState) {
    let Some(comp) = st.composition.as_mut() else {
        return;
    };
    if st.no_learn {
        comp.images.clear();
        return;
    }
    let settings = core.images.settings();
    if !settings.enabled || !settings.keywords {
        comp.images.clear();
        return;
    }
    let entries = core.images.entries();
    comp.images = match_keywords(&entries, &comp.preedit, &comp.texts, settings.max);
}

/// Returns the picture id if `row` (0-based within the current page) refers to an appended picture candidate on page 0.
pub(crate) fn picture_at_row(st: &SessionState, row: usize) -> Option<String> {
    let comp = st.composition.as_ref()?;
    if comp.page_index() != 0 || comp.images.is_empty() {
        return None;
    }
    let text_count = comp.texts.len().min(PAGE_SIZE);
    let pic_idx = row.checked_sub(text_count)?;
    comp.images.get(pic_idx).map(|(id, _)| id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_config::gallery_image::Kind;
    use pinshuo_config::gallery_keyword::Keyword;

    fn entry(id: &str, number: u32, title: &str, kws: &[(&str, &[&str], &[&str])]) -> Entry {
        Entry {
            id: id.into(),
            number,
            title: title.into(),
            kind: Kind::Png,
            keywords: kws
                .iter()
                .map(|(t, p, i)| {
                    Keyword::stored(
                        (*t).into(),
                        vec![],
                        p.iter().map(|s| (*s).into()).collect(),
                        i.iter().map(|s| (*s).into()).collect(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn prefix_mode_orders_exact_number_first_and_labels_untitled_by_number() {
        let all = vec![
            entry("aa", 1, "猫", &[]),
            entry("bb", 3, "", &[]),
            entry("cc", 13, "笑", &[]),
            entry("dd", 30, "累", &[]),
        ];
        let mut st = PrefixState::new('#', all.clone(), 0);
        assert_eq!(st.candidate_page().texts, ["猫", "#3", "笑", "累"]);
        st.digits = "3".into();
        st.apply_filter(all);
        assert_eq!(st.candidate_page().texts, ["#3", "累"]);
        assert_eq!(st.candidate_page().picture_ids, ["bb", "dd"]);
    }

    #[test]
    fn keyword_match_uses_letters_and_page_zero_texts_and_respects_limit() {
        let entries = vec![
            entry("a1", 1, "猫", &[("猫", &["mao"], &["m"])]),
            entry("a2", 2, "晚安", &[("晚安", &["wanan"], &["wa"])]),
            entry("a3", 3, "开心", &[("开心", &["kaixin"], &["kx"])]),
            entry("a4", 4, "另一只猫", &[("猫", &["mao"], &["m"])]),
        ];
        // Pinyin full match and initials match (>= 2 letters); single initial `m` does not match by pinyin.
        assert_eq!(match_keywords(&entries, "ma", &[], 2), vec![]);
        assert_eq!(
            match_keywords(&entries, "wa", &[], 2),
            vec![("a2".into(), "晚安".into())]
        );
        // Text match on page 0 picks up "猫" even when letters don't match; capped at max=1.
        let texts = vec!["猫".to_string()];
        assert_eq!(
            match_keywords(&entries, "x", &texts, 1),
            vec![("a1".into(), "猫".into())]
        );
        assert_eq!(
            match_keywords(&entries, "mao", &[], 2),
            vec![("a1".into(), "猫".into()), ("a4".into(), "另一只猫".into())]
        );
    }

    #[test]
    fn settings_default_off_and_read_overrides_from_dir() {
        let dir = tempfile::tempdir().unwrap();
        let imgs = Images::new(Some(dir.path().to_path_buf()), None);
        assert!(!imgs.settings().enabled);
        std::fs::write(dir.path().join("images"), "on\n").unwrap();
        std::fs::write(dir.path().join("images-prefix"), "@\n").unwrap();
        std::fs::write(dir.path().join("images-keywords"), "off\n").unwrap();
        std::fs::write(dir.path().join("images-max"), "4\n").unwrap();
        assert_eq!(
            imgs.settings(),
            Settings {
                enabled: true,
                prefix: '@',
                keywords: false,
                max: 4,
            }
        );
    }
}
