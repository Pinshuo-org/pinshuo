//! Input context (decision 0022): the frontend reports the program the input box belongs to and the text before the cursor, and the Gateway uses it to rerank candidates.
//!
//! Only tier 1 is implemented: local, synchronous, pure functions. The context is not forwarded to any backend and does not change the candidate set; it only adjusts the order of some candidates after fusion.
//!
//! There are two signals, both meaning "this candidate appeared here before":
//! - The candidate appears in the text before the cursor (a name or term just used in the same document); the closer to the cursor, the higher the weight, with half-life [`HALF_LIFE`] characters.
//! - The candidate is in the application profile: `<context_dir>/<app_id>.txt`, one word per line; lines starting with `#` are comments.
//!
//! Conservative reranking rules (see [`rerank`]): order is swapped only within a "group" (adjacent candidates that consume the same number of letters and are both ASCII or both non-ASCII),
//! so the coverage-first and top-position-anchoring rules are not broken; candidates whose bonus is below [`MIN_BONUS`] are left alone.
//!
//! Privacy: `before_cursor` and `app_id` are handled only in memory and never logged. The context of a password-type input box is discarded entirely.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use pinshuo_proto::client as pb;

use super::pinyin_merge::Merged;
use crate::lexicon::{Personal, PersonalView};

/// Maximum number of characters of text before the cursor that are kept (the segment closest to the cursor).
pub(crate) const MAX_BEFORE_CHARS: usize = 256;
/// Maximum number of bytes in a program id.
const MAX_APP_ID_BYTES: usize = 128;
/// Upper limit on the size of an application profile file; larger files are not read.
const MAX_PROFILE_BYTES: u64 = 64 * 1024;
/// Maximum number of words read from an application profile.
const MAX_PROFILE_PHRASES: usize = 2000;
/// Half-life of repeated signals: when a candidate last appeared this many characters before the cursor, its weight halves.
const HALF_LIFE: f64 = 64.0;
/// Bonus for an application profile hit.
const PROFILE_BONUS: f64 = 1.0;
/// Candidates with a bonus below this are left alone: weak signals do not change the order.
pub(crate) const MIN_BONUS: f64 = 0.2;

/// The input context of one composition, already cleaned.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Context {
    /// The cleaned program id, possibly empty. Contains only letters, digits, `.`, `_` and `-`.
    pub app_id: String,
    pub field: i32,
    /// The nearest segment of text before the cursor.
    pub before: Vec<char>,
    /// The words in this program's application profile.
    pub phrases: BTreeSet<String>,
}

impl Context {
    /// Built from the context sent by the frontend. Returns `None` when the context is empty or comes from a sensitive input box.
    /// `profiles` is the application profile directory; without one, application profiles are not used.
    pub(crate) fn from_proto(raw: pb::InputContext, profiles: Option<&Path>) -> Option<Self> {
        if raw.field_kind == pb::InputFieldKind::Sensitive as i32 {
            return None;
        }
        let app_id = clean_app_id(&raw.app_id);
        let before: Vec<char> = {
            let chars: Vec<char> = raw.before_cursor.chars().collect();
            let skip = chars.len().saturating_sub(MAX_BEFORE_CHARS);
            chars[skip..].to_vec()
        };
        if app_id.is_empty() && before.is_empty() {
            return None;
        }
        let phrases = match (profiles, app_id.is_empty()) {
            (Some(dir), false) => read_profile(&dir.join(format!("{app_id}.txt"))),
            _ => BTreeSet::new(),
        };
        Some(Self {
            app_id,
            field: raw.field_kind,
            before,
            phrases,
        })
    }

    /// The bonus for one candidate. 0 means no signal.
    pub(crate) fn bonus(&self, text: &str) -> f64 {
        let mut bonus = 0.0;
        if self.phrases.contains(text) {
            bonus += PROFILE_BONUS;
        }
        bonus + self.repeat_bonus(text)
    }

    /// Bonus for the candidate's most recent appearance in the text before the cursor: length weight times distance decay.
    fn repeat_bonus(&self, text: &str) -> f64 {
        let needle: Vec<char> = text.chars().collect();
        // Single characters and pure-ASCII echoes (the pinyin itself) are not signals: they appear in almost any text.
        let weight = match needle.len() {
            0 | 1 => return 0.0,
            2 => 0.5,
            _ => 1.0,
        };
        if needle.iter().all(char::is_ascii) {
            return 0.0;
        }
        let Some(start) = rfind(&self.before, &needle) else {
            return 0.0;
        };
        let distance = (self.before.len() - (start + needle.len())) as f64;
        weight * 0.5f64.powf(distance / HALF_LIFE)
    }
}

/// Finds the last occurrence of `needle` in `haystack` and returns its start.
fn rfind(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| haystack[i..i + needle.len()] == *needle)
}

/// The program id keeps only letters, digits, `.`, `_` and `-`, must not start with `.`, and must not be too long; an invalid one is discarded entirely.
/// It is joined into a file name, so path separators and `..` are not allowed.
fn clean_app_id(raw: &str) -> String {
    let ok = !raw.is_empty()
        && raw.len() <= MAX_APP_ID_BYTES
        && !raw.starts_with('.')
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        raw.to_string()
    } else {
        String::new()
    }
}

fn read_profile(path: &Path) -> BTreeSet<String> {
    let Ok(meta) = fs::metadata(path) else {
        return BTreeSet::new();
    };
    if !meta.is_file() || meta.len() > MAX_PROFILE_BYTES {
        return BTreeSet::new();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .take(MAX_PROFILE_PHRASES)
        .map(str::to_string)
        .collect()
}

/// `context_dir` from the config: `None` uses the default location, `"off"` disables application profiles, anything else is a directory.
pub(crate) fn profile_dir(setting: Option<&str>) -> Option<PathBuf> {
    match setting {
        Some("off") => None,
        Some(path) => Some(PathBuf::from(path)),
        None => {
            let base = std::env::var_os("XDG_DATA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .filter(|v| !v.is_empty())
                        .map(|home| PathBuf::from(home).join(".local/share"))
                })?;
            Some(base.join("pinshuo/context/apps"))
        }
    }
}

/// Adjusts the order of fused candidates by context. Returns whether any candidate changed position.
///
/// Swaps only within a "group": adjacent candidates that consume the same number of letters and are both ASCII (or both non-ASCII). Within a group, candidates with a bonus not below [`MIN_BONUS`]
/// are moved to the front in descending bonus order; the rest keep their original relative order. Groups are never moved relative to each other, so coverage-first, majority agreement and top-position anchoring are all unaffected
/// — except that if the group holding the first item has a candidate with a strong enough bonus, that candidate may replace the first item, because the context exists to answer "which one is more likely to be typed here".
pub(crate) fn rerank(merged: &mut [Merged], context: &Context) -> bool {
    rerank_with(merged, Some(context), None)
}

/// [`rerank`] plus the personal lexicon signal (decision 0037). When `personal` is `None` (or empty) it is byte-for-byte identical to [`rerank`] and takes the original code path.
///
/// Rules for the personal signal:
/// - Total bonus = context bonus + personal bonus; the in-group swap rules are unchanged (groups, the weak-signal floor and the stable sort all work as above).
/// - **Injected candidates** (no engine source) are not sorted within the group by personal bonus: they stay at the end of the group and can only reach the top through the top-position rule below.
/// - **Top-position rule**: a candidate in the first group that replaces the first item must either have a context bonus of at least [`MIN_BONUS`] itself, or a personal score of at least the top-position threshold
///   (`PersonalView::first_threshold`), and its total bonus must be higher than the first item's. Personal signals below the threshold can only adjust later positions,
///   and cannot change "what a space commits".
pub(crate) fn rerank_with(
    merged: &mut [Merged],
    context: Option<&Context>,
    personal: Option<&PersonalView>,
) -> bool {
    let personal = personal.filter(|view| !view.is_empty());
    let mut changed = false;
    let mut start = 0;
    while start < merged.len() {
        let key = group_of(&merged[start]);
        let mut end = start + 1;
        while end < merged.len() && group_of(&merged[end]) == key {
            end += 1;
        }
        let group = &mut merged[start..end];
        let order = match personal {
            None => legacy_order(group, context),
            Some(view) => personal_order(group, context, view, start == 0),
        };
        if order.iter().enumerate().any(|(to, &from)| to != from) {
            changed = true;
            let reordered: Vec<Merged> = order.iter().map(|&i| group[i].clone()).collect();
            group.clone_from_slice(&reordered);
        }
        start = end;
    }
    changed
}

/// The new order of a group with only context signals (`order[to] = from`). This is the original logic of decision 0022.
fn legacy_order(group: &[Merged], context: Option<&Context>) -> Vec<usize> {
    let bonus: Vec<f64> = group
        .iter()
        .map(|m| context.map_or(0.0, |c| c.bonus(&m.text)))
        .collect();
    let mut order: Vec<usize> = (0..group.len()).collect();
    if bonus.iter().any(|b| *b >= MIN_BONUS) {
        // Stable sort: higher bonus first, in descending order; everything else counts as 0 and keeps its original relative order.
        order.sort_by(|&a, &b| qualifying(bonus[b]).total_cmp(&qualifying(bonus[a])));
    }
    order
}

/// Signals below the minimum bonus count as 0.
fn qualifying(bonus: f64) -> f64 {
    if bonus >= MIN_BONUS {
        bonus
    } else {
        0.0
    }
}

/// The new order of a group when there are personal signals. When `first_group` is true, the top-position rule applies.
fn personal_order(
    group: &[Merged],
    context: Option<&Context>,
    view: &PersonalView,
    first_group: bool,
) -> Vec<usize> {
    let ctx: Vec<f64> = group
        .iter()
        .map(|m| context.map_or(0.0, |c| c.bonus(&m.text)))
        .collect();
    let own: Vec<Option<&Personal>> = group.iter().map(|m| view.get(m.consumed, &m.text)).collect();
    // Bonus used for in-group sorting: injected candidates get no personal bonus.
    let rank: Vec<f64> = (0..group.len())
        .map(|i| ctx[i] + own[i].filter(|p| !p.injected).map_or(0.0, |p| p.bonus))
        .collect();
    // Bonus used for the top-position comparison: injected candidates count too.
    let head_value: Vec<f64> = (0..group.len())
        .map(|i| ctx[i] + own[i].map_or(0.0, |p| p.bonus))
        .collect();

    let mut head = 0;
    if first_group {
        let eligible = |i: usize| {
            ctx[i] >= MIN_BONUS || own[i].is_some_and(|p| p.score >= view.first_threshold)
        };
        let mut best: Option<usize> = None;
        for i in 1..group.len() {
            if eligible(i)
                && qualifying(head_value[i]) > best.map_or(0.0, |b| qualifying(head_value[b]))
            {
                best = Some(i);
            }
        }
        if let Some(winner) = best {
            if qualifying(head_value[winner]) > qualifying(head_value[0]) {
                head = winner;
            }
        }
    }
    // First group: the first item is fixed and the rest are sorted by bonus. Other groups: no top-position rule; the whole group is sorted by bonus together (injected candidates have rank 0 and stay in place).
    let mut rest: Vec<usize> = (0..group.len()).filter(|&i| !first_group || i != head).collect();
    rest.sort_by(|&a, &b| qualifying(rank[b]).total_cmp(&qualifying(rank[a])));
    let mut order = Vec::with_capacity(group.len());
    if first_group {
        order.push(head);
    }
    order.extend(rest);
    order
}

fn group_of(m: &Merged) -> (u32, bool) {
    (m.consumed, m.text.is_ascii())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::pinyin_merge::{Origin, Source};

    fn merged(texts: &[(&str, u32)]) -> Vec<Merged> {
        texts
            .iter()
            .enumerate()
            .map(|(i, (text, consumed))| Merged {
                text: text.to_string(),
                consumed: *consumed,
                sources: vec![Source { lane: 0, index: i }],
                score: 0.0,
                origin: Origin::Engines,
            })
            .collect()
    }

    fn texts(m: &[Merged]) -> Vec<&str> {
        m.iter().map(|m| m.text.as_str()).collect()
    }

    fn context(before: &str) -> Context {
        Context {
            before: before.chars().collect(),
            ..Context::default()
        }
    }

    fn raw(app: &str, kind: pb::InputFieldKind, before: &str) -> pb::InputContext {
        pb::InputContext {
            app_id: app.into(),
            field_kind: kind as i32,
            before_cursor: before.into(),
        }
    }

    #[test]
    fn sensitive_field_drops_everything() {
        let ctx = Context::from_proto(raw("firefox", pb::InputFieldKind::Sensitive, "密码是"), None);
        assert!(ctx.is_none());
    }

    #[test]
    fn empty_context_is_none() {
        assert!(Context::from_proto(raw("", pb::InputFieldKind::Normal, ""), None).is_none());
        assert!(Context::from_proto(pb::InputContext::default(), None).is_none());
    }

    #[test]
    fn before_text_keeps_only_the_last_chars() {
        let long = "字".repeat(MAX_BEFORE_CHARS + 50) + "末";
        let ctx = Context::from_proto(raw("a", pb::InputFieldKind::Normal, &long), None).unwrap();
        assert_eq!(ctx.before.len(), MAX_BEFORE_CHARS);
        assert_eq!(*ctx.before.last().unwrap(), '末');
    }

    #[test]
    fn app_id_that_could_escape_the_directory_is_dropped() {
        for bad in ["../etc/passwd", "a/b", ".hidden", "a b", &"x".repeat(129)] {
            assert_eq!(clean_app_id(bad), "", "{bad}");
        }
        assert_eq!(clean_app_id("org.kde.konsole"), "org.kde.konsole");
    }

    #[test]
    fn profile_is_read_by_app_id_and_a_hostile_id_reads_nothing() {
        let dir = std::env::temp_dir().join(format!("pinshuo-ctx-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("konsole.txt"), "# 注释\n部署\n\n回滚\n").unwrap();
        fs::write(dir.join("secret.txt"), "不该读到").unwrap();
        let ctx = Context::from_proto(raw("konsole", pb::InputFieldKind::Terminal, ""), Some(&dir)).unwrap();
        assert_eq!(ctx.phrases.iter().map(String::as_str).collect::<Vec<_>>(), ["回滚", "部署"]);
        let hostile = Context::from_proto(raw("../secret", pb::InputFieldKind::Normal, "x"), Some(&dir)).unwrap();
        assert!(hostile.phrases.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeat_bonus_decays_with_distance() {
        let near = context("今天讨论拼说输入法");
        let far = context(&format!("拼说输入法{}", "。".repeat(200)));
        assert!(near.bonus("拼说") > far.bonus("拼说"));
        assert!(near.bonus("拼说") >= MIN_BONUS);
        assert!(far.bonus("拼说") < MIN_BONUS);
    }

    #[test]
    fn single_chars_and_ascii_echo_are_not_signals() {
        let ctx = context("你好 nihao nihao");
        assert_eq!(ctx.bonus("你"), 0.0);
        assert_eq!(ctx.bonus("nihao"), 0.0);
    }

    #[test]
    fn rerank_promotes_a_candidate_seen_nearby_inside_its_group() {
        let ctx = context("我们在测试拼说");
        let mut m = merged(&[("拼硕", 4), ("拼说", 4), ("品说", 4)]);
        assert!(rerank(&mut m, &ctx));
        assert_eq!(texts(&m), ["拼说", "拼硕", "品说"]);
    }

    #[test]
    fn rerank_never_crosses_groups() {
        // The whole-buffer candidate (consumes 4) comes first and the partial one (consumes 2) after: even if the partial candidate is closer to the context, it cannot pass the whole one.
        let ctx = context("拼说拼说拼说");
        let mut m = merged(&[("拼硕", 4), ("拼说", 2)]);
        assert!(!rerank(&mut m, &ctx));
        assert_eq!(texts(&m), ["拼硕", "拼说"]);
    }

    #[test]
    fn rerank_does_not_mix_ascii_echo_with_chinese() {
        let ctx = context("拼说");
        let mut m = merged(&[("pinshuo", 6), ("拼说", 6)]);
        assert!(!rerank(&mut m, &ctx));
        assert_eq!(texts(&m), ["pinshuo", "拼说"]);
    }

    #[test]
    fn weak_signal_does_not_reorder() {
        let ctx = context(&format!("拼说{}", "。".repeat(300)));
        let mut m = merged(&[("拼硕", 4), ("拼说", 4)]);
        assert!(!rerank(&mut m, &ctx));
        assert_eq!(texts(&m), ["拼硕", "拼说"]);
    }

    #[test]
    fn no_context_signal_keeps_order_exactly() {
        let ctx = Context::default();
        let mut m = merged(&[("甲乙", 4), ("丙丁", 4), ("戊己", 4)]);
        assert!(!rerank(&mut m, &ctx));
        assert_eq!(texts(&m), ["甲乙", "丙丁", "戊己"]);
    }

    #[test]
    fn profile_hit_promotes_and_ties_keep_original_order() {
        let mut ctx = Context::default();
        ctx.phrases.insert("部署".into());
        ctx.phrases.insert("不属".into());
        let mut m = merged(&[("布署", 4), ("不属", 4), ("部署", 4), ("步署", 4)]);
        assert!(rerank(&mut m, &ctx));
        // Two profile phrases with the same score keep their original relative order; the rest come after, also in original order.
        assert_eq!(texts(&m), ["不属", "部署", "布署", "步署"]);
    }

    // -----------------------------------------------------------------------
    // Property tests (the P series in docs/testing/pinyin-input-requirements.md):
    // Whatever the context and candidates look like, reranking must obey these rules, otherwise the "prediction" cannot be trusted.
    // -----------------------------------------------------------------------

    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }
        fn below(&mut self, n: usize) -> usize {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
        }
    }

    /// Random candidates: consumed letters 2, 4 or 6; text is 1 to 3 common characters, occasionally a pure-ASCII pinyin echo, occasionally a repeat.
    fn random_candidates(rng: &mut Rng, pool: &[&str]) -> Vec<Merged> {
        let n = rng.below(40);
        let rows: Vec<(String, u32)> = (0..n)
            .map(|_| {
                let consumed = [2u32, 4, 6][rng.below(3)];
                let text = if rng.below(8) == 0 {
                    "pinshuo"[..2 + rng.below(5)].to_string()
                } else {
                    (0..1 + rng.below(3)).map(|_| pool[rng.below(pool.len())]).collect::<String>()
                };
                (text, consumed)
            })
            .collect();
        let refs: Vec<(&str, u32)> = rows.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        merged(&refs)
    }

    #[test]
    fn rerank_keeps_the_rules_for_any_candidates_and_context() {
        const POOL: [&str; 12] = ["拼", "说", "输", "入", "法", "你", "好", "部", "署", "测", "试", "们"];
        for seed in 1..=400u64 {
            let mut rng = Rng::new(seed);
            let original = random_candidates(&mut rng, &POOL);
            // Context: before the cursor is a random run of characters (including words from the candidates); the application profile randomly gets a few candidate words.
            let before: String = (0..rng.below(200)).map(|_| POOL[rng.below(POOL.len())]).collect();
            let mut ctx = context(&before);
            for m in original.iter().filter(|_| rng.below(6) == 0) {
                ctx.phrases.insert(m.text.clone());
            }

            let mut out = original.clone();
            let changed = rerank(&mut out, &ctx);

            // P1 permutation: nothing dropped, nothing duplicated, no content changed (each item's source, consumed count and text are carried unchanged).
            let mut a: Vec<_> = original.iter().map(|m| (m.text.clone(), m.consumed, m.sources.clone())).collect();
            let mut b: Vec<_> = out.iter().map(|m| (m.text.clone(), m.consumed, m.sources.clone())).collect();
            a.sort_by(|x, y| (&x.0, x.1, &x.2[0].index).cmp(&(&y.0, y.1, &y.2[0].index)));
            b.sort_by(|x, y| (&x.0, x.1, &x.2[0].index).cmp(&(&y.0, y.1, &y.2[0].index)));
            assert_eq!(a, b, "seed {seed}: rerank dropped or added candidates");

            // P2 no cross-group moves: the "group" at each position is the same as before (only swaps within a group).
            let keys = |v: &[Merged]| v.iter().map(group_of).collect::<Vec<_>>();
            assert_eq!(keys(&original), keys(&out), "seed {seed}: a candidate moved across groups");

            // P3 honest return value: changed if and only if the order changed.
            let moved = original.iter().zip(&out).any(|(x, y)| x.sources != y.sources || x.text != y.text);
            assert_eq!(changed, moved, "seed {seed}: return value does not match whether the order actually changed");

            // P4 in-group rules: candidates with a strong enough signal come first, in descending bonus, ties keep their original order; the rest keep their original order and come after.
            let mut start = 0;
            while start < original.len() {
                let key = group_of(&original[start]);
                let end = (start..original.len()).find(|&i| group_of(&original[i]) != key).unwrap_or(original.len());
                let bonus_of = |m: &Merged| ctx.bonus(&m.text);
                let strong: Vec<&Merged> = original[start..end].iter().filter(|m| bonus_of(m) >= MIN_BONUS).collect();
                let weak: Vec<&Merged> = original[start..end].iter().filter(|m| bonus_of(m) < MIN_BONUS).collect();
                if strong.is_empty() {
                    assert_eq!(texts(&original[start..end]), texts(&out[start..end]), "seed {seed}: order changed without a strong enough signal");
                } else {
                    let mut want = strong.clone();
                    want.sort_by(|x, y| bonus_of(y).total_cmp(&bonus_of(x))); // stable sort: ties keep their original order
                    want.extend(weak);
                    let want: Vec<&str> = want.iter().map(|m| m.text.as_str()).collect();
                    assert_eq!(want, texts(&out[start..end]), "seed {seed}: wrong order within the group");
                }
                start = end;
            }

            // P5 idempotent: reranking the result again leaves the order unchanged and returns false (predictions must not get more scrambled; reranking when paging must not make candidates jump around).
            let mut again = out.clone();
            assert!(!rerank(&mut again, &ctx), "seed {seed}: second rerank still changed the order");
            assert_eq!(texts(&again), texts(&out));

            // P6 top position: the first item can only be replaced by a candidate from the same group with a strong enough bonus that is higher than its own.
            if let (Some(before_first), Some(after_first)) = (original.first(), out.first()) {
                if before_first.text != after_first.text || before_first.sources != after_first.sources {
                    assert_eq!(group_of(before_first), group_of(after_first), "seed {seed}: first item replaced by a candidate from another group");
                    assert!(ctx.bonus(&after_first.text) >= MIN_BONUS, "seed {seed}: the candidate replacing the first item has too weak a signal");
                    assert!(ctx.bonus(&after_first.text) > ctx.bonus(&before_first.text), "seed {seed}: the candidate replacing the first item is not stronger than the original first item");
                }
            }
        }
    }

    #[test]
    fn rerank_handles_empty_single_and_duplicate_candidates() {
        let ctx = context("拼说拼说");
        let mut none: Vec<Merged> = Vec::new();
        assert!(!rerank(&mut none, &ctx));
        let mut one = merged(&[("拼说", 4)]);
        assert!(!rerank(&mut one, &ctx));
        // The same text appears twice (two sources): both carry a bonus, relative order is unchanged, none is lost.
        let mut dup = merged(&[("拼硕", 4), ("拼说", 4), ("拼说", 4)]);
        assert!(rerank(&mut dup, &ctx));
        assert_eq!(texts(&dup), ["拼说", "拼说", "拼硕"]);
        assert_eq!(dup[0].sources[0].index, 1);
        assert_eq!(dup[1].sources[0].index, 2);
    }

    #[test]
    fn a_huge_context_and_a_huge_candidate_list_stay_cheap() {
        // A context of a million characters keeps only the last 256; reranking two thousand candidates should not take long.
        let huge = "字".repeat(1_000_000) + "拼说";
        let ctx = Context::from_proto(raw("app", pb::InputFieldKind::Normal, &huge), None).unwrap();
        assert_eq!(ctx.before.len(), MAX_BEFORE_CHARS);
        let rows: Vec<(String, u32)> = (0..2000).map(|i| (format!("词{}", i % 97), 4)).collect();
        let refs: Vec<(&str, u32)> = rows.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        let mut m = merged(&refs);
        m.push(merged(&[("拼说", 4)]).remove(0));
        let started = std::time::Instant::now();
        assert!(rerank(&mut m, &ctx));
        assert_eq!(m[0].text, "拼说", "the word just typed before the cursor ranks first in its group");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "rerank took {:?}", started.elapsed());
    }

    #[test]
    fn the_signal_follows_the_cursor_not_the_whole_document() {
        // A word that appeared long ago (beyond 256 characters) is not a signal; a just-appeared one is.
        let far = format!("拼说{}", "。".repeat(MAX_BEFORE_CHARS));
        let ctx = Context::from_proto(raw("app", pb::InputFieldKind::Normal, &far), None).unwrap();
        assert_eq!(ctx.bonus("拼说"), 0.0, "text outside the retained range produces no signal");
        let near = Context::from_proto(raw("app", pb::InputFieldKind::Normal, "拼说。。"), None).unwrap();
        assert!(near.bonus("拼说") >= MIN_BONUS);
    }

    // -----------------------------------------------------------------------
    // Personal lexicon signal (decision 0037): one more channel on top of context reranking; the rules are in `rerank_with`.
    // -----------------------------------------------------------------------

    fn view(threshold: f64, rows: &[(u32, &str, f64, bool)]) -> PersonalView {
        let mut view = PersonalView::new(threshold);
        for (consumed, text, score, injected) in rows {
            view.insert(
                *consumed,
                text,
                Personal {
                    score: *score,
                    bonus: crate::lexicon::bonus_of(*score),
                    injected: *injected,
                },
            );
        }
        view
    }

    fn lexicon_candidate(text: &str, consumed: u32) -> Merged {
        Merged::lexicon(text.to_string(), consumed, 0.0)
    }

    #[test]
    fn personal_none_is_identical_to_the_old_path() {
        const POOL: [&str; 6] = ["拼", "说", "输", "入", "法", "你"];
        for seed in 1..=200u64 {
            let mut rng = Rng::new(seed);
            let original = random_candidates(&mut rng, &POOL);
            let before: String = (0..rng.below(100)).map(|_| POOL[rng.below(POOL.len())]).collect();
            let ctx = context(&before);
            let mut old = original.clone();
            let mut new = original.clone();
            let mut empty = original.clone();
            let changed_old = rerank(&mut old, &ctx);
            let changed_new = rerank_with(&mut new, Some(&ctx), None);
            let changed_empty = rerank_with(&mut empty, Some(&ctx), Some(&PersonalView::new(5.0)));
            assert_eq!((changed_old, texts(&old)), (changed_new, texts(&new)), "seed {seed}");
            assert_eq!((changed_old, texts(&old)), (changed_empty, texts(&empty)), "seed {seed}: an empty view should not change the result");
        }
    }

    #[test]
    fn no_personal_entries_leaves_order_unchanged() {
        let mut m = merged(&[("甲乙", 4), ("丙丁", 4), ("戊己", 2)]);
        // No entry for any candidate in the view: no signal, the order does not move, returns false.
        let v = view(5.0, &[(4, "别的", 9.0, false)]);
        assert!(!rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["甲乙", "丙丁", "戊己"]);
    }

    #[test]
    fn personal_signal_never_crosses_groups() {
        // The group consuming 4 letters is first, the group consuming 2 letters comes after. A word in the latter group with a high personal score still cannot pass the former group.
        let mut m = merged(&[("甲乙", 4), ("丙丁", 4), ("戊己", 2), ("庚辛", 2)]);
        let v = view(5.0, &[(2, "庚辛", 50.0, false)]);
        assert!(rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["甲乙", "丙丁", "庚辛", "戊己"]);
        // ASCII echoes and Chinese candidates are not in the same group either.
        let mut m = merged(&[("甲乙", 4), ("ab", 4), ("丙丁", 4)]);
        let v = view(5.0, &[(4, "丙丁", 50.0, false)]);
        rerank_with(&mut m, None, Some(&v));
        assert_eq!(texts(&m)[1], "ab");
    }

    #[test]
    fn weak_personal_signal_keeps_order() {
        // Score 1.0 gives a bonus of 0.1, below the minimum bonus of 0.2: no move.
        let mut m = merged(&[("甲乙", 4), ("丙丁", 2), ("戊己", 2)]);
        let v = view(5.0, &[(2, "戊己", 1.0, false)]);
        assert!(!rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["甲乙", "丙丁", "戊己"]);
    }

    #[test]
    fn below_the_first_position_threshold_the_head_stays() {
        // Score 4.0: a bonus of 0.4 is enough to adjust later positions, but below the top-position threshold of 5.0, so the first item stays.
        let mut m = merged(&[("甲乙", 4), ("丙丁", 4), ("戊己", 4)]);
        let v = view(5.0, &[(4, "戊己", 4.0, false)]);
        assert!(rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["甲乙", "戊己", "丙丁"]);
    }

    #[test]
    fn at_the_first_position_threshold_the_head_is_replaced() {
        let mut m = merged(&[("甲乙", 4), ("丙丁", 4), ("戊己", 4)]);
        let v = view(5.0, &[(4, "戊己", 5.0, false)]);
        assert!(rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["戊己", "甲乙", "丙丁"]);
        // When the first item itself has a personal signal, the replacement must be stronger than it.
        let mut m = merged(&[("甲乙", 4), ("戊己", 4)]);
        let v = view(5.0, &[(4, "甲乙", 8.0, false), (4, "戊己", 6.0, false)]);
        assert!(!rerank_with(&mut m, None, Some(&v)));
        assert_eq!(texts(&m), ["甲乙", "戊己"]);
    }

    #[test]
    fn context_and_personal_bonus_add() {
        // Later group: original order 丙丁, 戊己, 庚辛. 丙丁 and 戊己 have the same context bonus; 庚辛 has an extra personal bonus, and only the sum brings it to the front.
        let ctx = Context {
            phrases: ["丙丁", "庚辛"].iter().map(|s| s.to_string()).collect(),
            ..Context::default()
        };
        let mut m = merged(&[("甲乙", 4), ("丙丁", 2), ("戊己", 2), ("庚辛", 2)]);
        rerank_with(&mut m, Some(&ctx), None);
        assert_eq!(texts(&m), ["甲乙", "丙丁", "庚辛", "戊己"], "with context only, ties keep their original order");
        let mut m = merged(&[("甲乙", 4), ("丙丁", 2), ("戊己", 2), ("庚辛", 2)]);
        let v = view(5.0, &[(2, "庚辛", 3.0, false)]);
        rerank_with(&mut m, Some(&ctx), Some(&v));
        assert_eq!(texts(&m), ["甲乙", "庚辛", "丙丁", "戊己"], "context bonus plus personal bonus");
    }

    #[test]
    fn injected_candidates_stay_at_the_end_of_their_group_until_the_first_position_rule() {
        // Injected words are not sorted within the group by personal bonus: they stay at the end of the group, even if their score is above all engine candidates below the threshold.
        let mut m = merged(&[("甲乙", 2), ("丙丁", 2)]);
        m.push(lexicon_candidate("补入", 2));
        m.push(merged(&[("戊己", 2)]).remove(0));
        let v = view(5.0, &[(2, "补入", 4.0, true), (2, "戊己", 3.0, false)]);
        rerank_with(&mut m, None, Some(&v));
        // The first item is unchanged; 戊己 has a bonus and moves forward; the injected word has bonus 0 and keeps its original relative position (after 戊己).
        assert_eq!(texts(&m), ["甲乙", "戊己", "丙丁", "补入"]);
        // Reaching the threshold lets it replace the first item.
        let mut m = merged(&[("甲乙", 2), ("丙丁", 2)]);
        m.push(lexicon_candidate("补入", 2));
        let v = view(5.0, &[(2, "补入", 5.0, true)]);
        rerank_with(&mut m, None, Some(&v));
        assert_eq!(texts(&m)[0], "补入");
    }

    #[test]
    fn rerank_rules_hold_for_random_candidates_and_lexicon() {
        const POOL: [&str; 12] = ["拼", "说", "输", "入", "法", "你", "好", "部", "署", "测", "试", "们"];
        let key = |m: &Merged| (m.text.clone(), m.consumed, m.sources.first().map(|s| s.index));
        for seed in 1..=400u64 {
            let mut rng = Rng::new(seed);
            let mut original = random_candidates(&mut rng, &POOL);
            let threshold = 5.0;
            // Randomly replace some candidates with injected ones (no engine source), then give some candidates a personal score.
            for m in original.iter_mut().filter(|m| !m.text.is_ascii()) {
                if rng.below(5) == 0 {
                    *m = lexicon_candidate(&m.text.clone(), m.consumed);
                }
            }
            // In real fusion the same (text, consumed) pair appears only once: injection already deduplicated against engine candidates.
            let mut seen = std::collections::HashSet::new();
            original.retain(|m| seen.insert((m.text.clone(), m.consumed)));
            let mut personal = PersonalView::new(threshold);
            for m in &original {
                if rng.below(3) == 0 {
                    let score = [0.5, 1.0, 2.5, 4.0, 5.0, 9.0][rng.below(6)];
                    personal.insert(
                        m.consumed,
                        &m.text,
                        Personal {
                            score,
                            bonus: crate::lexicon::bonus_of(score),
                            injected: m.is_injected(),
                        },
                    );
                }
            }
            let use_context = rng.below(2) == 0;
            let before: String = (0..rng.below(150)).map(|_| POOL[rng.below(POOL.len())]).collect();
            let ctx = context(&before);
            let ctx_ref = use_context.then_some(&ctx);
            let ctx_bonus = |m: &Merged| ctx_ref.map_or(0.0, |c| c.bonus(&m.text));
            let personal_of = |m: &Merged| personal.get(m.consumed, &m.text).copied();

            let mut out = original.clone();
            let changed = rerank_with(&mut out, ctx_ref, Some(&personal));

            // P1 permutation: nothing dropped, duplicated or changed.
            let mut a: Vec<_> = original.iter().map(key).collect();
            let mut b: Vec<_> = out.iter().map(key).collect();
            a.sort();
            b.sort();
            assert_eq!(a, b, "seed {seed}: rerank dropped or added candidates");
            // Injected candidates are still injected.
            assert_eq!(
                original.iter().filter(|m| m.is_injected()).count(),
                out.iter().filter(|m| m.is_injected()).count()
            );
            // P2 no cross-group moves.
            let keys = |v: &[Merged]| v.iter().map(group_of).collect::<Vec<_>>();
            assert_eq!(keys(&original), keys(&out), "seed {seed}: candidate moved across groups");
            // P3 honest return value.
            let moved = original.iter().zip(&out).any(|(x, y)| key(x) != key(y));
            assert_eq!(changed, moved, "seed {seed}: return value does not match whether the order changed");
            // P5 idempotent.
            let mut again = out.clone();
            assert!(!rerank_with(&mut again, ctx_ref, Some(&personal)), "seed {seed}: second rerank still changed the order");
            // P6 top position: the replaced first item must be replaced by a candidate of the same group with a qualifying signal (context at least the minimum bonus, or personal score at least the threshold), and a higher total bonus.
            if let (Some(old), Some(new)) = (original.first(), out.first()) {
                if key(old) != key(new) {
                    assert_eq!(group_of(old), group_of(new), "seed {seed}: first item replaced by a candidate from another group");
                    let eligible = ctx_bonus(new) >= MIN_BONUS
                        || personal_of(new).is_some_and(|p| p.score >= threshold);
                    assert!(eligible, "seed {seed}: the candidate replacing the first item does not qualify");
                    let total = |m: &Merged| ctx_bonus(m) + personal_of(m).map_or(0.0, |p| p.bonus);
                    assert!(total(new) > total(old), "seed {seed}: the candidate replacing the first item is not stronger than the original first item");
                }
            }
            // P7 with no context, an injected candidate (when not the first item) never sorts ahead of an engine candidate that was ahead of it originally.
            if !use_context {
                for (at, m) in out.iter().enumerate().skip(1) {
                    if !m.is_injected() {
                        continue;
                    }
                    let was = original.iter().position(|o| key(o) == key(m)).unwrap();
                    for earlier in original[..was].iter().filter(|o| !o.is_injected() && group_of(o) == group_of(m)) {
                        let now = out.iter().position(|o| key(o) == key(earlier)).unwrap();
                        assert!(now < at, "seed {seed}: an injected candidate was sorted ahead of an engine candidate that was originally ahead of it");
                    }
                }
            }
        }
    }
}
