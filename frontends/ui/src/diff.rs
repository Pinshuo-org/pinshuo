//! Text diff for multi-engine speech (pure logic, does not depend on Qt, can be tested on its own).
//!
//! The unit of comparison is the "key": a run of English letters and digits is one key (lowercased); every other meaningful character (Han characters, kana, etc.) is one key each.
//! Punctuation, whitespace and symbols do not take part in the comparison, so two texts that differ only in punctuation, whitespace or case are not treated as different.
//! The correspondence is found with a longest common subsequence (LCS); changes are converted back to character positions for display.
//!
//! Choice-card diffs are column-aligned (following the approach of `align_choice_slots` in Taijie): using "the segment most like the others" as the anchor,
//! each text is split into a series of regions; unchanged regions and changed regions sit at the same column index in every row. Each changed region has one cell per row,
//! and the column width is the maximum across rows, so changed characters line up in the same column in every row.
//! Unchanged parts fold into "…", keeping only `CONTEXT` characters on each side of each change; the full-text view does not fold.
//! There are several fold levels (`FOLD_LEVELS`): level 0 keeps `CONTEXT` characters, later levels get tighter, and the last level keeps only the changes, with everything else "…".
//! The UI picks the first level that fits the card width, so long sentences with several differences still keep one line per lane with changes vertically aligned, without falling back to wrapped full text.
//!
//! Repeated differences are shown only once: after recognition the large language model corrects the whole text according to its own locale, so what a word becomes within one recognition is usually consistent
//! (for example, every engine reads the same word in its own consistent way). A column's change whose reading in each row is exactly the same as that of an earlier column (compared by key,
//! ignoring punctuation, whitespace and case) is a repeat: only the first occurrence is marked as a change; in the fold levels it is "…", and in the full text it is plain text,
//! it no longer takes a change cell, and the "N differences" count counts distinct readings, not occurrences.

/// Characters kept on each side of a difference (counted in keys).
pub const CONTEXT: usize = 3;
/// An unchanged stretch is folded only if it is at least this many characters long (counted in keys).
pub const MIN_FOLD: usize = 4;
/// Fold levels: (characters kept on each side of a difference, minimum number of characters to fold). From loose to tight; level 0 is `CONTEXT` and `MIN_FOLD`.
pub const FOLD_LEVELS: [(usize, usize); 3] = [(CONTEXT, MIN_FOLD), (1, 2), (0, 2)];
/// Texts this long (counted in keys) are not folded.
pub const MIN_TOTAL: usize = 14;
/// If the two texts share fewer than this fraction of the shorter one's characters, no differences are marked (they are not the same sentence at all; marking would only be noise).
const MIN_SHARE: f64 = 0.4;
/// A text with under this fraction of the base's characters, and more than `MIN_MISSING` short of it, takes no part in the forks: it missed
/// a chunk of the sentence, which would become one long difference and swallow the small ones inside it.
const MIN_LENGTH: f64 = 0.6;
const MIN_MISSING: usize = 8;
/// Texts longer than this are not compared (the UI does no diffing and shows only the original text).
const MAX_CHARS: usize = 1500;
/// Maximum number of cells in the LCS table; above this, no comparison.
const MAX_CELLS: usize = 4_000_000;

/// The keys a text is split into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toks {
    pub chars: Vec<char>,
    pub keys: Vec<String>,
    /// Start and end positions of each key in `chars` (character indices).
    pub starts: Vec<usize>,
    pub ends: Vec<usize>,
}

impl Toks {
    pub fn new(text: &str) -> Toks {
        let chars: Vec<char> = text.chars().collect();
        let (mut keys, mut starts, mut ends) = (Vec::new(), Vec::new(), Vec::new());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_ascii_alphanumeric() {
                let s = i;
                while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                keys.push(chars[s..i].iter().collect::<String>().to_ascii_lowercase());
                starts.push(s);
                ends.push(i);
            } else {
                if c.is_alphanumeric() {
                    keys.push(c.to_lowercase().collect());
                    starts.push(i);
                    ends.push(i + 1);
                }
                i += 1;
            }
        }
        Toks { chars, keys, starts, ends }
    }

    /// Start of key k; when k equals the number of keys, the end of the text.
    pub fn start(&self, k: usize) -> usize {
        self.starts.get(k).copied().unwrap_or(self.chars.len())
    }

    /// Number of characters used for comparison (sum of the keys' character counts), used to judge "too few in common".
    pub fn size(&self) -> usize {
        self.keys.iter().map(|k| k.chars().count()).sum()
    }

    /// Text of the character range [a, b) (out-of-range parts are cut off).
    pub fn text(&self, a: usize, b: usize) -> String {
        let n = self.chars.len();
        let (a, b) = (a.min(n), b.min(n).max(a.min(n)));
        self.chars[a..b].iter().collect()
    }
}

/// Matching of two key sequences: (index in a, index in b), in order. None when the text is too large.
pub fn matches(a: &Toks, b: &Toks) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.keys.len(), b.keys.len());
    if n == 0 || m == 0 {
        return Some(Vec::new());
    }
    if n.checked_mul(m)? > MAX_CELLS {
        return None;
    }
    let w = m + 1;
    let mut dp = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * w + j] = if a.keys[i] == b.keys[j] { dp[(i + 1) * w + j + 1] + 1 } else { dp[(i + 1) * w + j].max(dp[i * w + j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n && j < m {
        if a.keys[i] == b.keys[j] {
            out.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * w + j] >= dp[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    Some(out)
}

/// Whether the sum of the characters of matched keys (the characters the two texts share) is large enough.
fn share_enough(a: &Toks, b: &Toks, pairs: &[(usize, usize)]) -> bool {
    let shared: usize = pairs.iter().map(|&(i, _)| a.keys[i].chars().count()).sum();
    shared as f64 >= MIN_SHARE * a.size().min(b.size()) as f64
}

/// Whether `t` is so much shorter than `base` that it stays out of the forks built on it.
fn too_short(base: &Toks, t: &Toks) -> bool {
    let (long, short) = (base.size(), t.size());
    long.saturating_sub(short) > MIN_MISSING && (short as f64) < MIN_LENGTH * long as f64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Equal,
    Replace,
    Insert,
    Delete,
}

/// One change step: a's [i1, i2) corresponds to b's [j1, j2). Equal contains only one key at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Op {
    pub tag: Tag,
    pub i1: usize,
    pub i2: usize,
    pub j1: usize,
    pub j2: usize,
}

/// The full sequence of operations from the matched pairs (equal and changed, alternating).
pub fn ops(pairs: &[(usize, usize)], n: usize, m: usize) -> Vec<Op> {
    let mut out = Vec::new();
    let (mut pi, mut pj) = (0, 0);
    for &(i, j) in pairs.iter().chain(std::iter::once(&(n, m))) {
        if i > pi || j > pj {
            let tag = match (i > pi, j > pj) {
                (true, true) => Tag::Replace,
                (true, false) => Tag::Delete,
                _ => Tag::Insert,
            };
            out.push(Op { tag, i1: pi, i2: i, j1: pj, j2: j });
        }
        if i < n {
            out.push(Op { tag: Tag::Equal, i1: i, i2: i + 1, j1: j, j2: j + 1 });
        }
        pi = i + 1;
        pj = j + 1;
    }
    out
}

/// Number of changes: among the unequal operations, how many distinct reading pairs differ on the two sides. The same pair of readings appearing several times counts as one (for example, one word read as X in one lane and Y in another).
fn change_count(list: &[Op], a: &Toks, b: &Toks) -> usize {
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for op in list.iter().filter(|op| op.tag != Tag::Equal) {
        seen.insert((a.keys[op.i1..op.i2].join("\u{1}"), b.keys[op.j1..op.j2].join("\u{1}")));
    }
    seen.len()
}

/// Each key boundary (0..=n) of the anchor mapped to a key position in the other text: left is where the content left of the boundary ends, right is where the content right of it starts.
struct Bounds {
    left: Vec<usize>,
    right: Vec<usize>,
}

fn bounds(list: &[Op], n: usize, m: usize) -> Bounds {
    let mut left = vec![0; n + 1];
    let mut right = vec![0; n + 1];
    for op in list {
        match op.tag {
            Tag::Equal | Tag::Replace | Tag::Delete => {
                right[op.i1] = op.j1;
                left[op.i2] = op.j2;
            }
            Tag::Insert => {
                left[op.i1] = op.j1;
                right[op.i1] = op.j2;
            }
        }
    }
    right[n] = m;
    Bounds { left, right }
}

fn identity(n: usize) -> Bounds {
    Bounds { left: (0..=n).collect(), right: (0..=n).collect() }
}

/// A column: an unchanged stretch (the anchor's key range [s, e)), or a changed stretch (from the first atom to the last atom).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Atom {
    Gap(usize),
    Tok(usize),
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Same { s: usize, e: usize },
    Diff { first: Atom, last: Atom },
}

/// Key range and character range of a column in each text.
struct Resolved {
    kind: Kind,
    spans: Vec<(usize, usize)>,
    chars: Vec<(usize, usize)>,
}

fn span(kind: Kind, bd: &Bounds) -> (usize, usize) {
    match kind {
        Kind::Same { s, e } => (bd.right[s], bd.left[e]),
        Kind::Diff { first, last } => {
            let ts = match first {
                Atom::Gap(p) => bd.left[p],
                Atom::Tok(p) => bd.right[p],
            };
            let te = match last {
                Atom::Gap(p) => bd.right[p],
                Atom::Tok(p) => bd.left[p + 1],
            };
            (ts, te.max(ts))
        }
    }
}

/// Fold plan (number of keys relative to the start of the unchanged region).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// Keep only the tail: the region is in the first column (no change before it).
    Suffix(usize),
    /// Keep only the head: the region is in the last column (no change after it).
    Prefix(usize),
    /// Keep both ends, fold the middle.
    Middle(usize, usize),
    /// Fold the whole stretch into "…" (the tightest level; no characters kept at either end).
    All,
}

fn suffix_start(a: &Toks, s: usize, e: usize, ctx: usize) -> usize {
    let (mut k, mut chars) = (e, 0);
    while k > s && chars < ctx {
        k -= 1;
        chars += a.keys[k].chars().count();
    }
    k
}

fn prefix_end(a: &Toks, s: usize, e: usize, ctx: usize) -> usize {
    let (mut k, mut chars) = (s, 0);
    while k < e && chars < ctx {
        chars += a.keys[k].chars().count();
        k += 1;
    }
    k
}

/// How the anchor's unchanged regions are folded. Consistent with the focus condition of Taijie's `align_choice_slots`; `ctx` and `min_fold` are the level (`FOLD_LEVELS`).
fn plan(a: &Toks, kind: Kind, first: bool, last: bool, cs: usize, ce: usize, focus: bool, (ctx, min_fold): (usize, usize)) -> Option<Plan> {
    let Kind::Same { s, e } = kind else { return None };
    if !focus {
        return None;
    }
    let n_tok = e - s;
    let len = ce - cs;
    if ctx == 0 {
        return (len >= min_fold).then_some(Plan::All);
    }
    if first && !last && n_tok > 1 && len > ctx + min_fold {
        let k = suffix_start(a, s, e, ctx);
        if k > s && a.start(k) - cs >= min_fold {
            return Some(Plan::Suffix(k - s));
        }
    }
    if last && !first && n_tok > 1 && len > ctx + min_fold {
        let k = prefix_end(a, s, e, ctx);
        if k < e && ce - a.ends[k - 1] >= min_fold {
            return Some(Plan::Prefix(k - s));
        }
    }
    if !first && !last && n_tok > 2 && len > 2 * ctx + min_fold {
        let kp = prefix_end(a, s, e, ctx);
        let ks = suffix_start(a, s, e, ctx);
        if kp < ks && a.start(ks) - a.ends[kp - 1] >= min_fold {
            return Some(Plan::Middle(kp - s, ks - s));
        }
    }
    None
}

/// A cell: changed (diff) or unchanged (the same column has the same text in every row). The text may contain "…" (folded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub diff: bool,
    pub text: String,
}

/// One row of the choice card. `fold` is the folded cells and `full` the full-text cells; both have the same number of columns.
/// `folds` are the fold levels (`FOLD_LEVELS`; level 0 equals `fold`, and later ones are tighter); the column count is the same too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRow {
    pub fold: Vec<Cell>,
    pub folds: Vec<Vec<Cell>>,
    pub full: Vec<Cell>,
    /// Number of changes in this row compared with the other rows (the maximum over comparisons with each row).
    pub diffs: usize,
}

/// Layout of the choice card. When `aligned` is false (the texts are too different, identical, or too long), each row has only one unchanged cell, with no difference marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceLayout {
    pub rows: Vec<ChoiceRow>,
    /// Width of each column (in characters): changed columns take the maximum over the rows; unchanged columns are 0.
    pub cols: Vec<usize>,
    pub aligned: bool,
    /// Number of columns not marked as changes again because they repeat (0 means no repeats).
    pub repeats: usize,
}

fn plain(texts: &[&str]) -> ChoiceLayout {
    let rows = texts
        .iter()
        .map(|t| {
            let cell = vec![Cell { diff: false, text: t.to_string() }];
            ChoiceRow { fold: cell.clone(), folds: vec![cell.clone()], full: cell, diffs: 0 }
        })
        .collect();
    ChoiceLayout { rows, cols: Vec::new(), aligned: false, repeats: 0 }
}

/// The segment most like the other segments (as in Taijie's consensus anchor; with two segments the first one is taken).
fn consensus_anchor(toks: &[Toks], pairs: &[Vec<Vec<(usize, usize)>>]) -> usize {
    let n = toks.len();
    (0..n)
        .max_by(|&x, &y| {
            let score = |k: usize| -> f64 {
                (0..n)
                    .filter(|&j| j != k)
                    .map(|j| {
                        let shared = pairs[k][j].len() as f64;
                        2.0 * shared / (toks[k].keys.len() + toks[j].keys.len()) as f64
                    })
                    .sum()
            };
            score(x).partial_cmp(&score(y)).unwrap_or(std::cmp::Ordering::Equal).then(y.cmp(&x))
        })
        .unwrap_or(0)
}

/// Longer dictionary entries are phrases, too much to take or leave as one piece.
const MAX_WORD: usize = 4;

/// The user's own words (voice hotwords and terms) as keys, the longest first: a fork keeps each whole, whatever the dictionary makes of it.
static NAMES: std::sync::RwLock<Vec<Vec<String>>> = std::sync::RwLock::new(Vec::new());
/// A longer entry is a sentence someone saved, not a name.
const MAX_NAME: usize = 8;

/// Replaces the user's words used to size forks.
pub fn set_names(words: &[String]) {
    let mut keys: Vec<Vec<String>> = words.iter().map(|w| Toks::new(w).keys).filter(|k| (2..=MAX_NAME).contains(&k.len())).collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    keys.dedup();
    *NAMES.write().unwrap_or_else(|e| e.into_inner()) = keys;
}

/// The words of a text as key ranges, only those of two keys and more (a single key is its own column anyway).
fn words(toks: &Toks) -> Vec<(usize, usize)> {
    // Loading the dictionary takes a moment, so it happens once, on the first card that needs it.
    static JIEBA: std::sync::OnceLock<jieba_rs::Jieba> = std::sync::OnceLock::new();
    let text: String = toks.chars.iter().collect();
    let mut at = 0;
    let mut out: Vec<(usize, usize)> = Vec::new();
    let overlaps = |out: &[(usize, usize)], s: usize, e: usize| out.iter().any(|&(a, b)| a < e && s < b);
    for name in NAMES.read().unwrap_or_else(|e| e.into_inner()).iter() {
        for (s, window) in toks.keys.windows(name.len()).enumerate() {
            if window == name.as_slice() && !overlaps(&out, s, s + name.len()) {
                out.push((s, s + name.len()));
            }
        }
    }
    for token in JIEBA.get_or_init(jieba_rs::Jieba::new).cut(&text, false) {
        let end = at + token.word.chars().count();
        let (s, e) = (toks.starts.partition_point(|&c| c < at), toks.starts.partition_point(|&c| c < end));
        if e > s + 1 && e - s <= MAX_WORD && !overlaps(&out, s, e) {
            out.push((s, e));
        }
        at = end;
    }
    out
}

/// Keys of the base that another text's word may join into one fork. Longer borrowed words chained with the neighboring differences into
/// long readings.
const MAX_BORROWED: usize = 2;

/// The key ranges of `toks[anchor]` that are one word in any of the texts, so that a fork reads as a word ("发布/发步") and not a lone character.
/// The base text's own split is not enough: a misheard word usually falls apart into single characters there.
fn anchor_words(toks: &[Toks], anchor: usize, pairs: &[Vec<(usize, usize)>]) -> Vec<(usize, usize)> {
    let la = toks[anchor].keys.len();
    let own = words(&toks[anchor]);
    let mut out = own.clone();
    for (i, text) in toks.iter().enumerate().filter(|&(i, _)| i != anchor) {
        for (s, e) in words(text) {
            // From just after the last match before the word to the first match after it
            let lo = pairs[i].iter().rev().find(|&&(_, j)| j < s).map_or(0, |&(a, _)| a + 1);
            let hi = pairs[i].iter().find(|&&(_, j)| j >= e).map_or(la, |&(a, _)| a);
            // Far longer than the word means the text has a hole or ends there, not that the word covers it all.
            // Another text may only join keys the base leaves loose: a misheard one holds words that straddle the base's own ("开平").
            let straddles = own.iter().any(|&(a, b)| a < hi && lo < b && !(lo <= a && b <= hi));
            if hi > lo + 1 && hi - lo <= (e - s + 1).min(MAX_BORROWED) && !straddles {
                out.push((lo, hi));
            }
        }
    }
    out
}

/// The columns of the texts aligned on `anchor` (`pairs[i]`: the matching of the anchor and text i). None when no column differs.
/// A difference inside one of `words` (key ranges of the anchor) widens to the whole of it.
fn columns(toks: &[Toks], anchor: usize, pairs: &[Vec<(usize, usize)>], words: &[(usize, usize)]) -> Option<Vec<Resolved>> {
    let n = toks.len();
    let la = toks[anchor].keys.len();
    let mut tok_diff = vec![false; la];
    let mut gap_diff = vec![false; la + 1];
    let mut bnds: Vec<Bounds> = Vec::with_capacity(n);
    // Gaps inside a stretch some text read differently as one piece: no column may end there.
    let mut joined = vec![false; la + 1];
    for i in 0..n {
        if i == anchor {
            bnds.push(identity(la));
            continue;
        }
        let list = ops(&pairs[i], la, toks[i].keys.len());
        for op in &list {
            match op.tag {
                Tag::Insert => gap_diff[op.i1] = true,
                Tag::Replace | Tag::Delete => {
                    (op.i1..op.i2).for_each(|p| tok_diff[p] = true);
                    (op.i1 + 1..op.i2).for_each(|p| joined[p] = true);
                }
                Tag::Equal => {}
            }
        }
        bnds.push(bounds(&list, la, toks[i].keys.len()));
    }
    if !tok_diff.iter().any(|&d| d) && !gap_diff.iter().any(|&d| d) {
        return None;
    }
    // Only the places that differ as heard widen: following a widened word into the next one would swallow the sentence.
    let (tok_heard, gap_heard) = (tok_diff.clone(), gap_diff.clone());
    // Where a widened word starts or ends, so that neighbors stay separate forks.
    let mut edges = vec![false; la + 1];
    for &(s, e) in words {
        if (s..e).any(|p| tok_heard[p]) || (s + 1..e).any(|p| gap_heard[p]) {
            tok_diff[s..e].fill(true);
            gap_diff[s + 1..e].fill(true);
            (edges[s], edges[e]) = (true, true);
        }
    }

    // Atom sequence gap0, tok0, gap1, ..., tok(la-1), gap(la), split into regions by whether they changed.
    let mut atoms: Vec<(Atom, bool)> = Vec::with_capacity(2 * la + 1);
    for p in 0..la {
        atoms.push((Atom::Gap(p), gap_diff[p]));
        atoms.push((Atom::Tok(p), tok_diff[p]));
    }
    atoms.push((Atom::Gap(la), gap_diff[la]));
    let mut kinds: Vec<Kind> = Vec::new();
    let mut idx = 0;
    while idx < atoms.len() {
        let flag = atoms[idx].1;
        let mut end = idx;
        while end + 1 < atoms.len() && atoms[end + 1].1 == flag {
            end += 1;
        }
        let group = &atoms[idx..=end];
        if flag {
            let (first, last) = (group[0].0, group[group.len() - 1].0);
            // Two adjacent changes with only an unchanged gap between them (no insertion) sit right next to each other in the text, so merge them into one change column.
            let apart = matches!(first, Atom::Tok(p) if edges[p] && !joined[p]);
            match kinds.last_mut() {
                Some(Kind::Diff { last: prev_last, .. }) if !apart => *prev_last = last,
                _ => kinds.push(Kind::Diff { first, last }),
            }
        } else {
            let toks_in: Vec<usize> = group.iter().filter_map(|(a, _)| if let Atom::Tok(p) = a { Some(*p) } else { None }).collect();
            if let (Some(&s), Some(&e)) = (toks_in.first(), toks_in.last()) {
                kinds.push(Kind::Same { s, e: e + 1 });
            }
        }
        idx = end + 1;
    }
    if !kinds.iter().any(|k| matches!(k, Kind::Diff { .. })) {
        return None;
    }

    // Key range and character range of each column in each text. The character ranges join end to end and cover the whole text, so the columns together are the original text.
    let mut cursor = vec![0usize; n];
    let mut resolved: Vec<Resolved> = Vec::with_capacity(kinds.len());
    for (r, &kind) in kinds.iter().enumerate() {
        let last_col = r + 1 == kinds.len();
        let mut spans = Vec::with_capacity(n);
        let mut chars = Vec::with_capacity(n);
        for i in 0..n {
            let keys = toks[i].keys.len();
            let (ts, te) = span(kind, &bnds[i]);
            let (ts, te) = (ts.min(keys), te.min(keys).max(ts.min(keys)));
            let cs = cursor[i];
            let ce = if last_col { toks[i].chars.len() } else { toks[i].start(te) }.max(cs);
            cursor[i] = ce;
            spans.push((ts, te));
            chars.push((cs, ce));
        }
        resolved.push(Resolved { kind, spans, chars });
    }
    Some(resolved)
}

/// For each text, the character ranges of the columns that differ, each with the rank of its reading in that column:
/// 0 for the reading most texts give, ties in text order. Texts that share too little with the consensus take no part (they get no ranges).
fn reading_groups(toks: &[Toks]) -> Vec<Vec<(usize, usize, usize)>> {
    let mut out = vec![Vec::new(); toks.len()];
    let usable: Vec<usize> = (0..toks.len()).filter(|&i| !toks[i].keys.is_empty() && toks[i].chars.len() <= MAX_CHARS).collect();
    if usable.len() < 2 {
        return out;
    }
    let part: Vec<Toks> = usable.iter().map(|&i| toks[i].clone()).collect();
    let n = part.len();
    let mut pairs: Vec<Vec<Vec<(usize, usize)>>> = vec![vec![Vec::new(); n]; n];
    for i in 0..n {
        for j in (i + 1)..n {
            let Some(p) = matches(&part[i], &part[j]) else { return out };
            let mut back: Vec<(usize, usize)> = p.iter().map(|&(a, b)| (b, a)).collect();
            back.sort_unstable();
            pairs[i][j] = p;
            pairs[j][i] = back;
        }
    }
    let anchor = consensus_anchor(&part, &pairs);
    let kept: Vec<usize> = (0..n).filter(|&i| i == anchor || share_enough(&part[anchor], &part[i], &pairs[anchor][i])).collect();
    let anchor_pairs: Vec<Vec<(usize, usize)>> = kept.iter().map(|&i| pairs[anchor][i].clone()).collect();
    let anchor = kept.iter().position(|&i| i == anchor).unwrap_or(0);
    let part: Vec<Toks> = kept.iter().map(|&i| part[i].clone()).collect();
    let Some(cols) = columns(&part, anchor, &anchor_pairs, &[]) else { return out };
    for col in cols.iter().filter(|c| matches!(c.kind, Kind::Diff { .. })) {
        let reads: Vec<&[String]> = (0..part.len()).map(|i| &part[i].keys[col.spans[i].0..col.spans[i].1]).collect();
        // (reading, number of texts), in order of first appearance; the empty reading has nothing to color and takes no rank
        let mut ranked: Vec<(&[String], usize)> = Vec::new();
        for &r in reads.iter().filter(|r| !r.is_empty()) {
            match ranked.iter_mut().find(|(seen, _)| *seen == r) {
                Some((_, count)) => *count += 1,
                None => ranked.push((r, 1)),
            }
        }
        ranked.sort_by(|a, b| b.1.cmp(&a.1)); // stable
        for (i, r) in reads.iter().enumerate() {
            if let Some(rank) = ranked.iter().position(|(seen, _)| seen == r) {
                out[usable[kept[i]]].push((col.chars[i].0, col.chars[i].1, rank));
            }
        }
    }
    out
}

/// The texts as keys and their pairwise matchings. None when differences are not to be marked at all.
type Pairs = Vec<Vec<Vec<(usize, usize)>>>;

fn matched(texts: &[&str]) -> Option<(Vec<Toks>, Pairs)> {
    let n = texts.len();
    if n < 2 || texts.iter().any(|t| t.chars().count() > MAX_CHARS) {
        return None;
    }
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
    if toks.iter().any(|t| t.keys.is_empty()) {
        return None;
    }
    // Pairwise matching. If any pair shares too few characters, no differences are marked at all.
    let mut pairs: Vec<Vec<Vec<(usize, usize)>>> = vec![vec![Vec::new(); n]; n];
    for i in 0..n {
        for j in (i + 1)..n {
            let Some(p) = matches(&toks[i], &toks[j]) else { return None };
            if !share_enough(&toks[i], &toks[j], &p) {
                return None;
            }
            let mut back: Vec<(usize, usize)> = p.iter().map(|&(a, b)| (b, a)).collect();
            back.sort_unstable();
            pairs[i][j] = p;
            pairs[j][i] = back;
        }
    }
    Some((toks, pairs))
}

/// A stretch of the sentence in the fork view (decision 0088).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Read the same by every text.
    Same(String),
    Fork(Fork),
}

/// A place where the texts read differently. Readings equal by key are one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fork {
    /// (the reading as written, the texts that give it). Reading 0 is the base text's; the others follow by number of texts.
    pub readings: Vec<(String, Vec<usize>)>,
    /// For each text, the index of its reading.
    pub of: Vec<usize>,
    /// Forks with the same number split the texts over the same readings (a repeated word), so one pick applies to all of them.
    pub link: usize,
}

/// Which text the forks of the choice card are built on. `auto` (the one committed by default) as long as no other text has more texts in common
/// with it; otherwise the first of those with the most. A highlight moved off `auto` onto a text that takes no part there, but has something in common
/// with others, becomes the base, so the user can switch to the other group.
pub fn fork_base(texts: &[&str], auto: usize, highlight: usize) -> usize {
    if texts.is_empty() || texts.iter().any(|t| t.chars().count() > MAX_CHARS) {
        return auto;
    }
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
    let shares = |i: usize, j: usize| !toks[j].keys.is_empty() && matches(&toks[i], &toks[j]).is_some_and(|found| share_enough(&toks[i], &toks[j], &found) && !too_short(&toks[i], &toks[j]) && !too_short(&toks[j], &toks[i]));
    let peers: Vec<usize> = (0..texts.len()).map(|i| (0..texts.len()).filter(|&j| j != i && shares(i, j)).count()).collect();
    let most = peers.iter().copied().max().unwrap_or(0);
    let auto = auto.min(texts.len() - 1);
    let base = if peers[auto] == most { auto } else { peers.iter().position(|&n| n == most).unwrap_or(auto) };
    if highlight != auto && highlight < texts.len() && highlight != base && !shares(base, highlight) && peers[highlight] > 0 {
        return highlight;
    }
    base
}

/// The sentence of `texts[base]` with the places where the texts differ marked out. Joining every piece's reading 0 gives `texts[base]` exactly.
/// Texts with too little in common with the base, or much shorter than it (`too_short`), take no part and are returned as the second value (their readings are 0 in `of`), so that one stray
/// result does not take the fork view away from the others. None when fewer than two texts take part or those that do read the same.
pub fn choice_forks(texts: &[&str], base: usize) -> Option<(Vec<Piece>, Vec<usize>)> {
    if texts.iter().any(|t| t.chars().count() > MAX_CHARS) {
        return None;
    }
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
    let base = base.min(texts.len().checked_sub(1)?);
    let mut used = Vec::new();
    let mut pairs = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let found = matches(&toks[base], t)?;
        if i == base || (!t.keys.is_empty() && share_enough(&toks[base], t, &found) && !too_short(&toks[base], t)) {
            used.push(i);
            pairs.push(found);
        }
    }
    if used.len() < 2 {
        return None;
    }
    let at = used.iter().position(|&i| i == base)?;
    let rows: Vec<Toks> = used.iter().map(|&i| toks[i].clone()).collect();
    let resolved = columns(&rows, at, &pairs, &anchor_words(&rows, at, &pairs))?;
    let mut out = pieces(&rows, at, &resolved, |_, _| true, false);
    renumber(&mut out, &used, texts.len());
    let left_out = (0..texts.len()).filter(|i| !used.contains(i)).collect();
    Some((out, left_out))
}

/// Puts the row numbers of the texts that took part (`used`) back to positions among all `n`.
fn renumber(pieces: &mut [Piece], used: &[usize], n: usize) {
    for piece in pieces {
        if let Piece::Fork(fork) = piece {
            let mut of = vec![0; n];
            for (row, &i) in used.iter().enumerate() {
                of[i] = fork.of[row];
            }
            fork.of = of;
            for (_, readers) in &mut fork.readings {
                readers.iter_mut().for_each(|r| *r = used[*r]);
            }
        }
    }
}

/// The fork view while recognition is still going on: `lanes` are (text so far, whether that lane is finished).
/// The base text is the one most lanes have something in common with, the longest of those (a stray lane that runs long must not become the base). A lane still speaking has not said what comes after the last thing it shares with the base, so it takes no part there
/// (no fork appears just because it lags behind); a lane with no text, too little in common with the base, or finished much shorter than it, takes no part at all.
/// Reading 0 is the one most lanes give. Row numbers are positions in `lanes`. With one lane taking part the text is shown as it is; None only while no
/// lane has any text.
pub fn live_forks(lanes: &[(&str, bool)]) -> Option<Vec<Piece>> {
    let toks: Vec<Toks> = lanes.iter().map(|&(t, _)| Toks::new(t)).collect();
    if lanes.iter().any(|&(t, _)| t.chars().count() > MAX_CHARS) {
        return None;
    }
    let support = |i: usize| toks.iter().filter(|t| !t.keys.is_empty() && matches(&toks[i], t).is_some_and(|p| share_enough(&toks[i], t, &p))).count();
    // Among equals the first lane
    let base = (0..toks.len()).rev().filter(|&i| !toks[i].keys.is_empty()).max_by_key(|&i| (support(i), toks[i].keys.len()))?;
    let b = &toks[base];
    // (lane, text padded with the base's tail, number of base keys the lane has reached)
    let mut used: Vec<(usize, Toks, usize)> = Vec::new();
    let mut pairs: Vec<Vec<(usize, usize)>> = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if t.keys.is_empty() {
            continue;
        }
        let found = matches(b, t)?;
        if i != base && !share_enough(b, t, &found) {
            continue;
        }
        let (row, reached) = match found.last() {
            Some(&(bk, tk)) if i != base && !lanes[i].1 => (Toks::new(&(t.text(0, t.ends[tk]) + &b.text(b.ends[bk], b.chars.len()))), bk + 1),
            _ => (t.clone(), b.keys.len()),
        };
        // After padding, so that a lane still speaking is not taken as short
        if i != base && too_short(b, &row) {
            continue;
        }
        pairs.push(matches(b, &row)?);
        used.push((i, row, reached));
    }
    let plain = || Some(vec![Piece::Same(b.text(0, b.chars.len()))]);
    if used.len() < 2 {
        return plain();
    }
    let at = used.iter().position(|u| u.0 == base)?;
    let rows: Vec<Toks> = used.iter().map(|u| u.1.clone()).collect();
    let Some(resolved) = columns(&rows, at, &pairs, &anchor_words(&rows, at, &pairs)) else {
        return plain();
    };
    let mut out = pieces(&rows, at, &resolved, |row, from| from < used[row].2, true);
    renumber(&mut out, &used.iter().map(|u| u.0).collect::<Vec<_>>(), lanes.len());
    Some(out)
}

/// The pieces of aligned texts. `covers(row, key)` says whether that text has got as far as the base's key `key`; with `by_count` reading 0 is the most
/// common one rather than the base's.
fn pieces(toks: &[Toks], base: usize, resolved: &[Resolved], covers: impl Fn(usize, usize) -> bool, by_count: bool) -> Vec<Piece> {
    let n = toks.len();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut links: Vec<Vec<Vec<String>>> = Vec::new();
    let push_same = |pieces: &mut Vec<Piece>, text: &str| match pieces.last_mut() {
        _ if text.is_empty() => {}
        Some(Piece::Same(last)) => last.push_str(text),
        _ => pieces.push(Piece::Same(text.to_string())),
    };
    for res in resolved {
        let slice = |i: usize| toks[i].text(res.chars[i].0, res.chars[i].1);
        if matches!(res.kind, Kind::Same { .. }) {
            push_same(&mut pieces, &slice(base));
            continue;
        }
        // Punctuation and spaces around a reading are the base text's, whichever reading is picked.
        let edge = |c: char| !c.is_alphanumeric();
        let body = |i: usize| slice(i).trim_matches(edge).to_string();
        let keys: Vec<Vec<String>> = (0..n).map(|i| toks[i].keys[res.spans[i].0..res.spans[i].1].to_vec()).collect();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let from = res.spans[base].0;
        for i in std::iter::once(base).chain((0..n).filter(|&i| i != base && covers(i, from))) {
            match groups.iter_mut().find(|g| keys[g[0]] == keys[i]) {
                Some(group) => group.push(i),
                None => groups.push(vec![i]),
            }
        }
        if groups.len() < 2 {
            push_same(&mut pieces, &slice(base));
            continue;
        }
        groups[usize::from(!by_count)..].sort_by(|a, b| b.len().cmp(&a.len())); // stable
        let mut of = vec![0; n];
        for (r, group) in groups.iter().enumerate() {
            group.iter().for_each(|&i| of[i] = r);
        }
        let link = match links.iter().position(|seen| *seen == keys) {
            Some(link) => link,
            None => {
                links.push(keys);
                links.len() - 1
            }
        };
        let readings = groups.into_iter().map(|mut g| {
            let text = body(g[0]);
            g.sort_unstable();
            (text, g)
        });
        let readings = readings.collect();
        let whole = slice(base);
        let core = whole.trim_matches(edge);
        let (lead, tail) = if core.is_empty() {
            ("", whole.as_str())
        } else {
            let at = whole.find(core).unwrap_or(0);
            (&whole[..at], &whole[at + core.len()..])
        };
        push_same(&mut pieces, lead);
        pieces.push(Piece::Fork(Fork { readings, of, link }));
        push_same(&mut pieces, tail);
    }
    pieces
}

/// Layout of the choice card: the differences, alignment and folding of the texts (in UI order).
pub fn choice_layout(texts: &[&str]) -> ChoiceLayout {
    let n = texts.len();
    let Some((toks, pairs)) = matched(texts) else { return plain(texts) };
    // Number of changes per pair (used for the "N differences" of each row).
    let mut pair_changes = vec![vec![0usize; n]; n];
    for i in 0..n {
        for j in 0..n {
            if i != j {
                pair_changes[i][j] = change_count(&ops(&pairs[i][j], toks[i].keys.len(), toks[j].keys.len()), &toks[i], &toks[j]);
            }
        }
    }
    if pair_changes.iter().all(|r| r.iter().all(|&c| c == 0)) {
        return plain(texts);
    }
    let anchor = consensus_anchor(&toks, &pairs);
    let Some(resolved) = columns(&toks, anchor, &pairs[anchor], &[]) else { return plain(texts) };

    // Repeated difference: the reading of this column in each row is exactly the same as some earlier column; only the first is kept.
    let mut seen_reads: std::collections::HashSet<Vec<String>> = std::collections::HashSet::new();
    let repeated: Vec<bool> = resolved
        .iter()
        .map(|res| {
            if !matches!(res.kind, Kind::Diff { .. }) {
                return false;
            }
            let reads: Vec<String> = (0..n).map(|i| toks[i].keys[res.spans[i].0..res.spans[i].1].join("\u{1}")).collect();
            !seen_reads.insert(reads)
        })
        .collect();
    let repeats = repeated.iter().filter(|&&r| r).count();

    let focus = toks[anchor].chars.len() > MIN_TOTAL;
    let col_count = resolved.len();
    let plans_at = |level: (usize, usize)| -> Vec<Option<Plan>> {
        resolved
            .iter()
            .enumerate()
            .map(|(r, res)| {
                let (cs, ce) = res.chars[anchor];
                plan(&toks[anchor], res.kind, r == 0, r + 1 == col_count, cs, ce, focus, level)
            })
            .collect()
    };
    let level_plans: Vec<Vec<Option<Plan>>> = FOLD_LEVELS.iter().map(|&l| plans_at(l)).collect();

    let cell_text = |i: usize, res: &Resolved, plan: Option<Plan>| -> String {
        let t = &toks[i];
        let (ts, _) = res.spans[i];
        let (cs, ce) = res.chars[i];
        match (res.kind, plan) {
            (Kind::Same { .. }, Some(Plan::Suffix(rel))) => format!("…{}", t.text(t.start(ts + rel), ce)),
            (Kind::Same { .. }, Some(Plan::Prefix(rel))) => format!("{}…", t.text(cs, t.ends[ts + rel - 1])),
            (Kind::Same { .. }, Some(Plan::Middle(rp, rs))) => {
                format!("{}…{}", t.text(cs, t.ends[ts + rp - 1]), t.text(t.start(ts + rs), ce))
            }
            (Kind::Same { .. }, Some(Plan::All)) => "…".to_string(),
            _ => t.text(cs, ce),
        }
    };

    let mut cols = vec![0usize; col_count];
    for (r, res) in resolved.iter().enumerate() {
        if matches!(res.kind, Kind::Diff { .. }) && !repeated[r] {
            cols[r] = (0..n).map(|i| cell_text(i, res, None).chars().count()).max().unwrap_or(0);
        }
    }

    let rows = (0..n)
        .map(|i| {
            let cells = |plans: Option<&Vec<Option<Plan>>>| -> Vec<Cell> {
                resolved
                    .iter()
                    .enumerate()
                    .map(|(r, res)| {
                        let diff = matches!(res.kind, Kind::Diff { .. }) && !repeated[r];
                        let p = plans.and_then(|ps| ps[r]);
                        // A repeated difference in the fold levels is only "…" (the rows are identical, so column alignment is unaffected); in the full text it is plain text.
                        let text = match (repeated[r] && plans.is_some(), cell_text(i, res, p)) {
                            (true, t) if !t.is_empty() => "…".to_string(),
                            (_, t) => t,
                        };
                        Cell { diff, text }
                    })
                    .collect()
            };
            let diffs = (0..n).filter(|&j| j != i).map(|j| pair_changes[i][j]).max().unwrap_or(0);
            let folds: Vec<Vec<Cell>> = level_plans.iter().map(|ps| cells(Some(ps))).collect();
            ChoiceRow { fold: folds[0].clone(), folds, full: cells(None), diffs }
        })
        .collect();
    ChoiceLayout { rows, cols, aligned: true, repeats }
}

/// Annotation for one lane: the segments of (text, changed?), plus its number of changes against the other lanes (None means one pair shares too few characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneMarks {
    pub segs: Vec<(String, bool)>,
    /// For each segment, the rank of its reading among the lanes at that spot (0 for unchanged segments and for the most common reading).
    pub groups: Vec<usize>,
    pub diffs: Option<usize>,
}

/// Marks, in each lane's own text, the characters that other lanes read differently.
/// When `live` is true (some lanes are still recognizing), a lane's tail may not be finished yet, so tail changes are not marked, and empty lanes do not take part in the comparison.
pub fn lane_marks(texts: &[&str], live: bool) -> Vec<LaneMarks> {
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
    let readings = reading_groups(&toks);
    (0..texts.len())
        .map(|i| {
            let t = &toks[i];
            let mut flags = vec![false; t.chars.len()];
            let mut diffs = Some(0usize);
            for j in 0..texts.len() {
                if j == i || t.keys.is_empty() {
                    continue;
                }
                let u = &toks[j];
                if u.keys.is_empty() {
                    if live {
                        continue;
                    }
                    continue; // the other one is empty: nothing to compare, no change counted
                }
                let Some(pairs) = matches(t, u) else {
                    diffs = None;
                    continue;
                };
                if !share_enough(t, u, &pairs) {
                    if !live {
                        diffs = None;
                    }
                    continue;
                }
                let list = ops(&pairs, t.keys.len(), u.keys.len());
                let mut reads: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
                for op in list.iter().filter(|op| op.tag != Tag::Equal) {
                    if live && (op.i2 == t.keys.len() || op.j2 == u.keys.len()) {
                        continue; // the tail is still being spoken
                    }
                    // The same pair of readings appearing several times counts as one; each occurrence in the text is still marked.
                    reads.insert((t.keys[op.i1..op.i2].join("\u{1}"), u.keys[op.j1..op.j2].join("\u{1}")));
                    for p in op.i1..op.i2 {
                        for k in t.starts[p]..t.ends[p] {
                            flags[k] = true;
                        }
                    }
                }
                diffs = diffs.map(|d| d.max(reads.len()));
            }
            let mut segs: Vec<(String, bool)> = Vec::new();
            let mut groups: Vec<usize> = Vec::new();
            for (k, &c) in t.chars.iter().enumerate() {
                let group = if flags[k] { readings[i].iter().find(|&&(a, b, _)| a <= k && k < b).map_or(0, |r| r.2) } else { 0 };
                match segs.last_mut() {
                    Some(last) if last.1 == flags[k] && groups.last() == Some(&group) => last.0.push(c),
                    _ => {
                        segs.push((c.to_string(), flags[k]));
                        groups.push(group);
                    }
                }
            }
            LaneMarks { segs, groups, diffs }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The full text of a row, joined, must equal the original text (no characters lost from the columns, no duplicates).
    fn joined(cells: &[Cell]) -> String {
        cells.iter().map(|c| c.text.as_str()).collect()
    }

    fn diff_texts(cells: &[Cell]) -> Vec<&str> {
        cells.iter().filter(|c| c.diff).map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn identical_texts_have_no_differences() {
        let layout = choice_layout(&["我想用豆包输入", "我想用豆包输入"]);
        assert!(!layout.aligned);
        assert!(layout.rows.iter().all(|r| r.diffs == 0 && r.full.len() == 1 && !r.full[0].diff));
        let marks = lane_marks(&["我想用豆包输入", "我想用豆包输入"], false);
        assert!(marks.iter().all(|m| m.segs.iter().all(|(_, d)| !d) && m.diffs == Some(0)));
    }

    #[test]
    fn one_differing_character_is_the_only_diff_cell() {
        let layout = choice_layout(&["我想用包", "我想用报"]);
        assert!(layout.aligned);
        assert_eq!(layout.cols, vec![0, 1]);
        assert_eq!(diff_texts(&layout.rows[0].full), vec!["包"]);
        assert_eq!(diff_texts(&layout.rows[1].full), vec!["报"]);
        assert_eq!(joined(&layout.rows[0].full), "我想用包");
        assert_eq!(joined(&layout.rows[1].full), "我想用报");
        assert_eq!(layout.rows[0].diffs, 1);
        assert_eq!(layout.rows[1].diffs, 1);
    }

    #[test]
    fn punctuation_case_and_spacing_are_not_differences() {
        let a = choice_layout(&["你好，世界。", "你好，世界！"]);
        assert!(!a.aligned && a.rows.iter().all(|r| r.diffs == 0));
        let b = choice_layout(&["OK 你好", "ok你好"]);
        assert!(!b.aligned);
        let marks = lane_marks(&["你好，世界。OK", "你好，世界！ok"], false);
        assert!(marks.iter().all(|m| m.segs.iter().all(|(_, d)| !d)));
    }

    #[test]
    fn insertion_and_deletion_are_marked_in_the_longer_text_only() {
        // Lane one has an extra word that lane two lacks: the extra characters are marked in lane one; lane two has nothing to mark.
        let marks = lane_marks(&["我想用豆包输入", "我想用输入"], false);
        assert_eq!(marks[0].segs, vec![("我想用".into(), false), ("豆包".into(), true), ("输入".into(), false)]);
        assert!(marks[1].segs.iter().all(|(_, d)| !d));
        assert_eq!((marks[0].diffs, marks[1].diffs), (Some(1), Some(1)));

        let layout = choice_layout(&["今天天气很好", "今天天气"]);
        assert_eq!(joined(&layout.rows[0].full), "今天天气很好");
        assert_eq!(joined(&layout.rows[1].full), "今天天气");
    }

    #[test]
    fn three_and_four_lanes_share_their_columns() {
        let texts3 = ["天上午九点半要参加产品评审会议", "天上午神点半要参加产品评审会议", "天上午九点半要参加产品评审会议"];
        let l3 = choice_layout(&texts3);
        assert!(l3.aligned);
        assert_eq!(l3.rows.len(), 3);
        let cols3 = l3.rows[0].full.len();
        assert!(l3.rows.iter().all(|r| r.full.len() == cols3 && r.fold.len() == cols3));
        // Changed characters in the same column sit at the same position in every row: the k-th change cell is the same column number in every row.
        let positions = |cells: &[Cell]| cells.iter().enumerate().filter(|(_, c)| c.diff).map(|(i, _)| i).collect::<Vec<_>>();
        assert_eq!(positions(&l3.rows[0].full), positions(&l3.rows[1].full));
        assert_eq!(l3.rows[1].diffs, 1);

        let texts4 = ["我想用包输入", "我想用报输入", "我想用包输入吧", "我想用豹输入"];
        let l4 = choice_layout(&texts4);
        assert!(l4.aligned);
        let cols4 = l4.rows[0].full.len();
        assert!(l4.rows.iter().all(|r| r.full.len() == cols4));
        assert_eq!(l4.cols.len(), cols4);
        for (row, text) in l4.rows.iter().zip(texts4) {
            assert_eq!(joined(&row.full), text);
        }
    }

    #[test]
    fn fold_keeps_three_characters_around_each_difference() {
        // 40 characters, one different in the middle: keep 3 characters before it (after "…") and 3 after it.
        let base: Vec<char> = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉戌亥天地玄黄宇宙洪荒日月盈昃辰宿列".chars().take(40).collect();
        let mut other = base.clone();
        other[20] = '鬼';
        let a: String = base.iter().collect();
        let b: String = other.iter().collect();
        let layout = choice_layout(&[&a, &b]);
        assert!(layout.aligned);
        let fold = &layout.rows[0].fold;
        assert_eq!(fold.len(), 3, "{fold:?}");
        assert_eq!(fold[0], Cell { diff: false, text: format!("…{}", base[17..20].iter().collect::<String>()) });
        assert_eq!(fold[1], Cell { diff: true, text: base[20].to_string() });
        assert_eq!(fold[2], Cell { diff: false, text: format!("{}…", base[21..24].iter().collect::<String>()) });
        // The full text does not fold.
        assert_eq!(joined(&layout.rows[0].full), a);
        assert_eq!(joined(&layout.rows[1].full), b);
    }

    #[test]
    fn tighter_levels_only_shrink_the_unchanged_cells() {
        // A long sentence with several differences: the tighter the fold, the shorter the unchanged cells; changed cells and the column count stay the same, and level 0 is fold.
        let texts = [
            "但是自进化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态也就是说是配套的",
            "但是自进化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态也就是说是配套的",
            "但是自净化技能库和特定的技能库通常可能来说我们希望设计的是邦定的状态也就是说是配套的",
            "但是自净化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态也就是说是配套的吧",
        ];
        let layout = choice_layout(&texts);
        assert!(layout.aligned);
        for row in &layout.rows {
            assert_eq!(row.folds.len(), FOLD_LEVELS.len());
            assert_eq!(row.folds[0], row.fold);
            for level in &row.folds {
                assert_eq!(level.len(), row.full.len());
            }
            for c in 0..row.full.len() {
                let widths: Vec<usize> = row.folds.iter().map(|l| l[c].text.chars().count()).collect();
                assert!(widths.windows(2).all(|w| w[1] <= w[0]), "column {c} gets longer as it folds tighter: {widths:?}");
                for level in &row.folds {
                    assert_eq!(level[c].diff, row.full[c].diff);
                    if row.full[c].diff {
                        assert_eq!(level[c].text, row.full[c].text, "a changed cell must not be folded");
                    }
                }
            }
        }
        // The tightest level: unchanged cells are only "…" (if long enough) or the original (if only one character).
        for cell in layout.rows[0].folds.last().unwrap().iter().filter(|c| !c.diff) {
            assert!(cell.text == "…" || cell.text.chars().count() < 2, "{cell:?}");
        }
        // The tightest level is much shorter than level 0.
        let total = |cells: &[Cell]| cells.iter().map(|c| c.text.chars().count()).sum::<usize>();
        assert!(total(layout.rows[0].folds.last().unwrap()) < total(&layout.rows[0].folds[0]));
    }

    #[test]
    fn short_text_is_not_folded() {
        let layout = choice_layout(&["一二三四五六七", "一二三四五鬼七"]);
        assert!(layout.rows.iter().all(|r| r.fold.iter().all(|c| !c.text.contains('…'))));
        assert_eq!(layout.rows[0].fold, layout.rows[0].full);
    }

    #[test]
    fn texts_that_share_too_little_are_not_compared() {
        let layout = choice_layout(&["我们去公园散步", "明天下雨了吗"]);
        assert!(!layout.aligned);
        assert_eq!(joined(&layout.rows[1].full), "明天下雨了吗");
    }

    #[test]
    fn long_text_is_left_alone() {
        let long = "字".repeat(MAX_CHARS + 1);
        let layout = choice_layout(&[&long, "字"]);
        assert!(!layout.aligned);
    }

    #[test]
    fn live_lane_tail_still_being_spoken_is_not_marked() {
        // Lane one has only reached the first character of the word, lane two has gone further: a difference at the tail does not count yet, but a difference in the middle (already settled) is marked.
        let marks = lane_marks(&["今天天汽", "今天天气很好"], true);
        assert!(marks[0].segs.iter().all(|(_, d)| !d), "{:?}", marks[0].segs);
        let marks = lane_marks(&["今天天汽很好", "今天天气很好"], true);
        assert_eq!(marks[0].segs, vec![("今天天".into(), false), ("汽".into(), true), ("很好".into(), false)]);
    }

    #[test]
    fn lane_marks_count_differences_per_lane() {
        let marks = lane_marks(&["我想用包", "我想用报", "我想用报"], false);
        assert_eq!(marks[0].diffs, Some(1));
        assert_eq!(marks[1].segs, vec![("我想用".into(), false), ("报".into(), true)]);
        assert_eq!(marks[2].segs, vec![("我想用".into(), false), ("报".into(), true)]);
    }

    #[test]
    fn lanes_that_read_a_spot_the_same_way_share_a_group() {
        let marks = lane_marks(&["我想用报输入", "我想用包输入", "我想用包输入", "我想用豹输入", "我想用报输入", "我想用包输入"], false);
        let group = |i: usize| marks[i].segs.iter().zip(&marks[i].groups).find(|((_, d), _)| *d).map(|(_, g)| *g);
        // 包 (three lanes) ranks first, 报 (two) second, 豹 (one) last
        assert_eq!((0..6).map(group).collect::<Vec<_>>(), [Some(1), Some(0), Some(0), Some(2), Some(1), Some(0)]);
        assert!(marks.iter().all(|m| m.groups.len() == m.segs.len()));
    }

    #[test]
    fn empty_lane_is_plain_and_not_counted() {
        let marks = lane_marks(&["", "我想用包"], false);
        assert!(marks[0].segs.is_empty());
        assert_eq!(marks[1].segs, vec![("我想用包".into(), false)]);
        assert_eq!(marks[1].diffs, Some(0));
    }

    #[test]
    fn a_difference_read_the_same_way_every_time_is_shown_once() {
        // Two engines each read one word in a fixed way, appearing three times in the text: only the first is a change cell.
        let a = "哈基说今天哈基要上线然后哈基发布新版本";
        let b = "哈吉说今天哈吉要上线然后哈吉发布新版本";
        let layout = choice_layout(&[a, b]);
        assert!(layout.aligned);
        assert_eq!(layout.repeats, 2);
        for (row, text) in layout.rows.iter().zip([a, b]) {
            assert_eq!(joined(&row.full), text, "全文仍然是原文");
            assert_eq!(row.full.iter().filter(|c| c.diff).count(), 1);
            assert_eq!(row.diffs, 1, "三次同样的改动只算一处");
            for level in &row.folds {
                assert_eq!(level.len(), row.full.len(), "列数不变");
                assert_eq!(level.iter().filter(|c| c.diff).count(), 1);
            }
        }
        assert_eq!(diff_texts(&layout.rows[0].full), vec!["基"]);
        assert_eq!(diff_texts(&layout.rows[1].full), vec!["吉"]);
        assert_eq!(layout.cols.iter().filter(|&&w| w > 0).count(), 1);
        // Repeated columns in the fold levels are only "…".
        let fold = &layout.rows[0].fold;
        assert_eq!(fold.iter().filter(|c| !c.diff && c.text == "…").count(), 2, "{fold:?}");
        // Lane annotation: every occurrence in the text is marked, but the count is per reading.
        let marks = lane_marks(&[a, b], false);
        assert_eq!(marks[0].diffs, Some(1));
        assert_eq!(marks[0].segs.iter().filter(|(_, d)| *d).count(), 3);
    }

    #[test]
    fn different_readings_of_the_same_word_are_all_shown() {
        // The second engine reads it one way twice and differently the third time: the readings differ, so this is not a repeat.
        let a = "哈基说今天哈基要上线然后哈基发布新版本";
        let b = "哈吉说今天哈吉要上线然后哈鸡发布新版本";
        let layout = choice_layout(&[a, b]);
        assert_eq!(layout.repeats, 1);
        assert_eq!(layout.rows[0].full.iter().filter(|c| c.diff).count(), 2);
        assert_eq!(layout.rows[1].diffs, 2);
        // Across three lanes the same spot has different reading combinations per lane (the first spot reads three different ways, the second only two), so it is not a repeat either.
        let layout = choice_layout(&[a, "哈吉说今天哈吉要上线然后哈基发布新版本", "哈鸡说今天哈基要上线然后哈基发布新版本"]);
        assert_eq!(layout.repeats, 0);
        assert_eq!(layout.rows[0].full.iter().filter(|c| c.diff).count(), 2);
    }

    #[test]
    fn repeated_differences_keep_columns_aligned_across_many_lanes() {
        let texts = [
            "哈基说今天哈基要上线然后哈基发布新版本大家都很期待",
            "哈吉说今天哈吉要上线然后哈吉发布新版本大家都很期待",
            "哈基说今天哈基要上线然后哈基发布新版本大家都很期待",
            "哈鸡说今天哈鸡要上线然后哈鸡发布新板本大家都很期待",
        ];
        let layout = choice_layout(&texts);
        assert!(layout.aligned);
        let cols = layout.rows[0].full.len();
        for (row, text) in layout.rows.iter().zip(texts) {
            assert_eq!(joined(&row.full), text);
            assert_eq!(row.full.len(), cols);
            assert!(row.folds.iter().all(|l| l.len() == cols));
        }
        assert_eq!(layout.cols.len(), cols);
    }

    #[test]
    fn consecutive_differences_merge_into_one_cell() {
        let layout = choice_layout(&["我想用豆包输入", "我想用米饭输入"]);
        assert!(layout.aligned);
        assert_eq!(diff_texts(&layout.rows[0].full), vec!["豆包"]);
        assert_eq!(diff_texts(&layout.rows[1].full), vec!["米饭"]);
        assert_eq!(layout.rows[0].full.len(), 3);

        // Adjacent positions that each differ across three lanes are also merged into one difference cell.
        let layout3 = choice_layout(&["我想用豆包", "我想用豆腐", "我想用面包"]);
        assert!(layout3.aligned);
        assert_eq!(diff_texts(&layout3.rows[0].full), vec!["豆包"]);
        assert_eq!(diff_texts(&layout3.rows[1].full), vec!["豆腐"]);
        assert_eq!(diff_texts(&layout3.rows[2].full), vec!["面包"]);

        // Differences separated by identical characters stay separate.
        let separated = choice_layout(&["我想用豆子包", "我想用面子报"]);
        assert!(separated.aligned);
        assert_eq!(diff_texts(&separated.rows[0].full), vec!["豆", "包"]);
        assert_eq!(diff_texts(&separated.rows[1].full), vec!["面", "报"]);
    }

    fn rebuilt(pieces: &[Piece], row: usize) -> String {
        pieces.iter().map(|p| match p {
            Piece::Same(t) => t.clone(),
            Piece::Fork(f) => f.readings[f.of[row]].0.clone(),
        }).collect()
    }

    #[test]
    fn forks_rebuild_the_base_text_and_link_repeated_words() {
        let texts = ["哈基说周三发布，哈基。", "哈吉说周四发布，哈吉。", "哈基说周三发步，哈基。"];
        let (pieces, left_out) = choice_forks(&texts, 0).expect("aligned");
        assert!(left_out.is_empty());
        assert_eq!(rebuilt(&pieces, 0), texts[0]);
        assert_eq!(rebuilt(&pieces, 1), "哈吉说周四发布，哈吉。");
        let forks: Vec<&Fork> = pieces.iter().filter_map(|p| if let Piece::Fork(f) = p { Some(f) } else { None }).collect();
        assert_eq!(forks.len(), 4);
        assert_eq!(forks[0].link, forks[3].link);
        assert_ne!(forks[0].link, forks[1].link);
        assert_eq!(forks[0].readings, vec![("哈基".to_string(), vec![0, 2]), ("哈吉".to_string(), vec![1])]);
    }

    #[test]
    fn the_users_own_words_stay_whole() {
        let texts = ["让霁岚泽去看一下", "让霁澜泽去看一下"];
        set_names(&["霁岚泽".to_string()]);
        let (pieces, _) = choice_forks(&texts, 0).expect("aligned");
        set_names(&[]);
        assert_eq!(forks_of(&pieces)[0].readings, vec![("霁岚泽".to_string(), vec![0]), ("霁澜泽".to_string(), vec![1])]);
    }

    #[test]
    fn forks_are_whole_words_and_neighbors_stay_apart() {
        let (pieces, _) = choice_forks(&["明天上午九点开评审会", "明天上午酒点开评审会", "明天上午九点开平审会"], 0).expect("aligned");
        let readings: Vec<Vec<&str>> = forks_of(&pieces).iter().map(|f| f.readings.iter().map(|r| r.0.as_str()).collect()).collect();
        assert_eq!(readings, vec![vec!["九点", "酒点"], vec!["评审会", "平审会"]]);
    }

    #[test]
    fn a_stray_default_is_not_the_base_and_the_highlight_can_switch_groups() {
        let stray = "完全另外一句话语";
        let texts = [stray, "周三发布新版本", "周四发布新版本", "周三发步新版本"];
        assert_eq!(fork_base(&texts, 0, 0), 1, "the default stands alone, so the next one with the most in common");
        assert_eq!(fork_base(&texts, 2, 2), 2, "a default that agrees with most stays");
        assert_eq!(fork_base(&texts, 2, 0), 2, "a highlight with nothing in common shows its own text");
        let two = ["周三发布新版本", "周四发布新版本", "周三发步新版本", "帮我打开设置", "帮我打开设计"];
        assert_eq!(fork_base(&two, 0, 4), 4, "the highlight moved to the smaller group");
        assert_eq!(fork_base(&two, 0, 1), 0, "the base does not move within a group");
        assert_eq!(fork_base(&["甲乙丙丁", "戊己庚辛"], 1, 1), 1, "nothing agrees: no change");
    }

    #[test]
    fn a_much_shorter_text_takes_no_part_in_the_forks() {
        let long = "这个格式是正确的，但是我们希望添加一个新的约定，让它默认折叠";
        let other = "这个格式是正确的，但是我们希望添加一个新的约定，让它默认展开";
        let short = "这个格式";
        let (pieces, left_out) = choice_forks(&[long, other, short], 0).expect("aligned");
        assert_eq!(left_out, vec![2]);
        assert!(forks_of(&pieces).iter().all(|f| f.readings.iter().all(|r| r.0.chars().count() <= 4)));
        // A short text that is highlighted does not take the others over as the base.
        assert_eq!(fork_base(&[long, other, short], 0, 2), 0);
        // A finished short lane stays out; one still speaking is only behind.
        let forks = live_forks(&[(long, true), (other, true), (short, true)]).expect("text");
        assert!(forks_of(&forks).iter().all(|f| f.of[2] == 0 && f.readings.iter().all(|r| !r.1.contains(&2))));
    }

    #[test]
    fn a_long_word_of_another_text_does_not_join_neighboring_differences() {
        let (pieces, _) = choice_forks(&["我要去电视气看一看", "我要去电视机看一看", "我要去电视气和一看"], 0).expect("aligned");
        assert!(forks_of(&pieces).iter().all(|f| f.readings.iter().all(|r| r.0.chars().count() <= 3)));
    }

    #[test]
    fn forks_need_aligned_texts() {
        assert!(choice_forks(&["今天天气很好", "完全另外一句话语"], 0).is_none());
        assert!(choice_forks(&["一样", "一样。"], 0).is_none());
    }

    fn forks_of(pieces: &[Piece]) -> Vec<&Fork> {
        pieces.iter().filter_map(|p| if let Piece::Fork(f) = p { Some(f) } else { None }).collect()
    }

    #[test]
    fn a_lane_that_lags_behind_makes_no_fork_at_the_tail() {
        let longest = "明天上午九点开评审会，请准时参加";
        let pieces = live_forks(&[(longest, false), ("明天上午酒点开评", false), ("", false)]).expect("two lanes");
        let forks = forks_of(&pieces);
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].readings, vec![("九点".to_string(), vec![0]), ("酒点".to_string(), vec![1])]);
        assert_eq!(rebuilt(&pieces, 0), longest);
    }

    #[test]
    fn the_middle_reading_is_the_one_most_lanes_give() {
        let pieces = live_forks(&[("周四发布新版本好吗", true), ("周三发布新版本", false), ("周三发布新版", false)]).expect("lanes");
        let forks = forks_of(&pieces);
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].readings, vec![("周三".to_string(), vec![1, 2]), ("周四".to_string(), vec![0])]);
        assert_eq!(forks[0].of, vec![1, 0, 0]);
    }

    #[test]
    fn live_forks_show_plain_text_until_two_lanes_differ() {
        assert!(live_forks(&[("", false), ("", false)]).is_none());
        assert_eq!(live_forks(&[("只有一路", false), ("", false)]), Some(vec![Piece::Same("只有一路".to_string())]));
        assert_eq!(live_forks(&[("大家一样的话", false), ("大家一样", false)]), Some(vec![Piece::Same("大家一样的话".to_string())]));
    }

    #[test]
    fn a_stray_result_neither_becomes_the_base_nor_removes_the_forks() {
        let stray = "完全无关的一长串胡乱识别出来的内容啊啊啊啊啊啊";
        let live = live_forks(&[("周三发布新版本", false), (stray, false), ("周四发布新版本", false)]).expect("text");
        assert_eq!(rebuilt(&live, 0), "周三发布新版本");
        assert_eq!(forks_of(&live).len(), 1);
        let (card, left_out) = choice_forks(&["周三发布新版本", "周四发布新版本", stray], 0).expect("two agree");
        assert_eq!((forks_of(&card).len(), left_out), (1, vec![2]));
    }
}
