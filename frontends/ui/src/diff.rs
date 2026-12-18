//! 多引擎语音的文字差异(纯逻辑,不依赖 Qt,可以单独测试)。
//!
//! 比较的单位是"键":英文和数字的一段是一个键(小写),其他有意义的字符(汉字、假名等)各是一个键。
//! 标点、空白和符号不参与比较,所以只差标点、空白或大小写的两段文字不算不同。
//! 对应关系用最长公共子序列(LCS)求出,改动换算回字符位置后用于显示。
//!
//! 选择卡的差异按列对齐(移植台阶的 align_choice_slots 的思路):以"最像其他的那一段"为锚,
//! 每段文字切成一串区域,未改动的区域和有改动的区域在各行的同一个列号上。有改动的区域每行一个格子,
//! 格子的列宽取各行的最大值,所以改动的字在各行的同一列对齐。
//! 未改动的部分折叠成"…",只保留每处改动两边各 `CONTEXT` 个字;"全文"时不折叠。
//! 折叠有几档(`FOLD_LEVELS`):第 0 档保留 `CONTEXT` 个字,往后越来越紧,最后一档只留改动、其余全是"…"。
//! 界面按卡片宽度挑第一个放得下的档,所以长句、多处不同时各路也还是一行、改动仍然竖着对齐,不必退回换行的全文。
//!
//! 重复的差异只展示一次:大语言模型识别完会按自己的语言环境整体校正,同一个词在一次识别里被改成什么样通常前后一致
//! (比如每个引擎都把"哈基"读成自己的那一种)。某一列的改动在各行的读法与前面已经出现过的一列完全相同(按键比较,
//! 忽略标点、空白和大小写),它就是重复:只有第一处标成改动,后面的各档折叠里是"…",全文里是普通文字,
//! 不再占一个改动格子,"N 处不同"也按不同的读法数,不按出现的次数数。

/// 差异两边保留的字符数(按键计)。
pub const CONTEXT: usize = 3;
/// 折叠的未改动部分至少这么多个字(按键计)才折叠。
pub const MIN_FOLD: usize = 4;
/// 折叠的档位:(差异两边保留的字符数, 至少折叠几个字)。从宽到紧;第 0 档就是 `CONTEXT` 和 `MIN_FOLD`。
pub const FOLD_LEVELS: [(usize, usize); 3] = [(CONTEXT, MIN_FOLD), (1, 2), (0, 2)];
/// 文字不超过这么长(按键计)就不折叠。
pub const MIN_TOTAL: usize = 14;
/// 两段文字共有的字不到较短那段的这个比例,就不标差异(说的根本不是同一句,标出来只是噪声)。
const MIN_SHARE: f64 = 0.4;
/// 超过这么长的文字不比(界面不做差异,只显示原文)。
const MAX_CHARS: usize = 1500;
/// LCS 表的最大格数,超过就不比。
const MAX_CELLS: usize = 4_000_000;

/// 一段文字拆成的键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toks {
    pub chars: Vec<char>,
    pub keys: Vec<String>,
    /// 每个键在 `chars` 里的起止位置(字符下标)。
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

    /// 第 k 个键的起点;k 等于键数时是文字末尾。
    pub fn start(&self, k: usize) -> usize {
        self.starts.get(k).copied().unwrap_or(self.chars.len())
    }

    /// 比较用的字符数(键的字符数之和),用于"共有太少"的判断。
    pub fn size(&self) -> usize {
        self.keys.iter().map(|k| k.chars().count()).sum()
    }

    /// 字符区间 [a, b) 的文字(越界部分截掉)。
    pub fn text(&self, a: usize, b: usize) -> String {
        let n = self.chars.len();
        let (a, b) = (a.min(n), b.min(n).max(a.min(n)));
        self.chars[a..b].iter().collect()
    }
}

/// 两段键序列的匹配:(a 的下标, b 的下标),按顺序。文字太大时为 None。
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

/// 匹配的键的字符数之和(两段文字共有的字)是否够多。
fn share_enough(a: &Toks, b: &Toks, pairs: &[(usize, usize)]) -> bool {
    let shared: usize = pairs.iter().map(|&(i, _)| a.keys[i].chars().count()).sum();
    shared as f64 >= MIN_SHARE * a.size().min(b.size()) as f64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Equal,
    Replace,
    Insert,
    Delete,
}

/// 一步改动:a 的 [i1, i2) 对应 b 的 [j1, j2)。Equal 每次只含一个键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Op {
    pub tag: Tag,
    pub i1: usize,
    pub i2: usize,
    pub j1: usize,
    pub j2: usize,
}

/// 由匹配对得到完整的操作序列(相等的和改动的交替)。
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

/// 改动的数量:不相等的操作里,两边读法不同的有几种。同一对读法(如"哈基"→"哈吉")出现多次只算一处。
fn change_count(list: &[Op], a: &Toks, b: &Toks) -> usize {
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for op in list.iter().filter(|op| op.tag != Tag::Equal) {
        seen.insert((a.keys[op.i1..op.i2].join("\u{1}"), b.keys[op.j1..op.j2].join("\u{1}")));
    }
    seen.len()
}

/// 锚的每个键边界(0..=n)对应到另一段的键位置:left 是边界左边内容结束的位置,right 是右边内容开始的位置。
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

/// 一列:未改动的一段(锚的键区间 [s, e)),或有改动的一段(从第一个原子到最后一个原子)。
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

/// 一列在每段文字里的键区间和字符区间。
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

/// 折叠方案(相对未改动区域的起点的键数)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// 只保留末尾:区域在第一列(前面没有改动)。
    Suffix(usize),
    /// 只保留开头:区域在最后一列(后面没有改动)。
    Prefix(usize),
    /// 两头保留,中间折叠。
    Middle(usize, usize),
    /// 整段折成"…"(最紧的一档,两边不留字)。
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

/// 锚的未改动区域怎么折叠。与台阶 align_choice_slots 的 focus 条件一致;`ctx` 和 `min_fold` 是档位(`FOLD_LEVELS`)。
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

/// 一个格子:有改动的(diff)或未改动的(同一列在各行文字一样)。文字可能含"…"(折叠)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub diff: bool,
    pub text: String,
}

/// 选择卡的一行。fold 是折叠后的格子,full 是全文的格子;两者列数相同。
/// folds 是各档折叠(`FOLD_LEVELS`,第 0 档等于 fold,越往后越紧),列数同样相同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRow {
    pub fold: Vec<Cell>,
    pub folds: Vec<Vec<Cell>>,
    pub full: Vec<Cell>,
    /// 这一行与其他行相比,改动的处数(取与各行比较的最大值)。
    pub diffs: usize,
}

/// 选择卡的布局。`aligned` 为假时(文字太不一样、完全相同、或太长)每行只有一个未改动的格子,没有差异标注。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceLayout {
    pub rows: Vec<ChoiceRow>,
    /// 每一列的列宽(字数):有改动的列取各行的最大字数,未改动的列为 0。
    pub cols: Vec<usize>,
    pub aligned: bool,
    /// 因为重复而没有再标成改动的列数(0 为没有重复)。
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

/// 选择卡的布局:各段文字(按界面顺序)的差异、对齐和折叠。
pub fn choice_layout(texts: &[&str]) -> ChoiceLayout {
    let n = texts.len();
    if n < 2 || texts.iter().any(|t| t.chars().count() > MAX_CHARS) {
        return plain(texts);
    }
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
    if toks.iter().any(|t| t.keys.is_empty()) {
        return plain(texts);
    }
    // 两两匹配。任一对共有的字太少,整体不标差异。
    let mut pairs: Vec<Vec<Vec<(usize, usize)>>> = vec![vec![Vec::new(); n]; n];
    for i in 0..n {
        for j in (i + 1)..n {
            let Some(p) = matches(&toks[i], &toks[j]) else { return plain(texts) };
            if !share_enough(&toks[i], &toks[j], &p) {
                return plain(texts);
            }
            let mut back: Vec<(usize, usize)> = p.iter().map(|&(a, b)| (b, a)).collect();
            back.sort_unstable();
            pairs[i][j] = p;
            pairs[j][i] = back;
        }
    }
    // 每对的改动数(每行的"N 处不同"用)。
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
    // 锚:与其他各段最像的那一段(同台阶的 consensus anchor,n 为 2 时取第一段)。
    let anchor = (0..n)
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
        .unwrap_or(0);

    let la = toks[anchor].keys.len();
    let mut tok_diff = vec![false; la];
    let mut gap_diff = vec![false; la + 1];
    let mut bnds: Vec<Bounds> = Vec::with_capacity(n);
    for i in 0..n {
        if i == anchor {
            bnds.push(identity(la));
            continue;
        }
        let list = ops(&pairs[anchor][i], la, toks[i].keys.len());
        for op in &list {
            match op.tag {
                Tag::Insert => gap_diff[op.i1] = true,
                Tag::Replace | Tag::Delete => (op.i1..op.i2).for_each(|p| tok_diff[p] = true),
                Tag::Equal => {}
            }
        }
        bnds.push(bounds(&list, la, toks[i].keys.len()));
    }
    if !tok_diff.iter().any(|&d| d) && !gap_diff.iter().any(|&d| d) {
        return plain(texts);
    }

    // 原子序列 gap0, tok0, gap1, ..., tok(la-1), gap(la),按改动与否分成区域。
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
            // 相邻的两个改动之间如果只有未改动的 gap(没有插入),它们在文字上紧挨着,合并成一个改动列。
            if let Some(Kind::Diff { last: prev_last, .. }) = kinds.last_mut() {
                *prev_last = last;
            } else {
                kinds.push(Kind::Diff { first, last });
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
        return plain(texts);
    }

    // 每列在每段文字里的键区间与字符区间。字符区间首尾相接、覆盖整段文字,所以各列拼起来就是原文。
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

    // 重复的差异:这一列各行的读法与前面某一列完全相同,只留第一处。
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
                        // 重复的差异在折叠档里只剩"…"(各行相同,列对齐不受影响);全文里是普通文字。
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

/// 一条通道的标注:(文字, 是否有改动) 的段落,以及它与其他通道的改动数(None 表示有一对共有的字太少)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneMarks {
    pub segs: Vec<(String, bool)>,
    pub diffs: Option<usize>,
}

/// 每条通道标出自己的文字里,被其他通道读成不同的字。
/// `live` 为真时(有通道还在识别),各通道的末尾可能只是还没说完,末尾的改动不标,空的通道不参与比较。
pub fn lane_marks(texts: &[&str], live: bool) -> Vec<LaneMarks> {
    let toks: Vec<Toks> = texts.iter().map(|t| Toks::new(t)).collect();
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
                    continue; // 另一条是空的:没有可比的,不计改动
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
                        continue; // 末尾还在说
                    }
                    // 同一对读法出现多次只算一处;文字里每一处仍然都标出来。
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
            for (k, &c) in t.chars.iter().enumerate() {
                match segs.last_mut() {
                    Some(last) if last.1 == flags[k] => last.0.push(c),
                    _ => segs.push((c.to_string(), flags[k])),
                }
            }
            LaneMarks { segs, diffs }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一行的全文拼起来必须等于原文(列没有丢字、没有重复)。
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
        // 通道一多了"豆包",通道二没有它:多出来的字在通道一里标出,通道二没有要标的字。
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
        // 同一列的改动字在各行的位置相同:第 k 个改动格子在每行都是同一个列号。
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
        // 40 个字,中间一个不同:前面留 3 个字(接在 "…" 后面),后面留 3 个字。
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
        // 全文不折叠。
        assert_eq!(joined(&layout.rows[0].full), a);
        assert_eq!(joined(&layout.rows[1].full), b);
    }

    #[test]
    fn tighter_levels_only_shrink_the_unchanged_cells() {
        // 长句里有好几处不同:折叠越紧,未改动的格子越短,改动的格子和列数不变,第 0 档就是 fold。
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
                assert!(widths.windows(2).all(|w| w[1] <= w[0]), "列 {c} 越折越长：{widths:?}");
                for level in &row.folds {
                    assert_eq!(level[c].diff, row.full[c].diff);
                    if row.full[c].diff {
                        assert_eq!(level[c].text, row.full[c].text, "改动的格子不能被折叠");
                    }
                }
            }
        }
        // 最紧的一档:未改动的格子只剩 "…"(够长的)或原样(只有一个字)。
        for cell in layout.rows[0].folds.last().unwrap().iter().filter(|c| !c.diff) {
            assert!(cell.text == "…" || cell.text.chars().count() < 2, "{cell:?}");
        }
        // 最紧的一档比第 0 档短得多。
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
        // 通道一只说到"汽",通道二已经说到"气很好":末尾的不同还不算,中间的"汽"与"气"(前面已经定下)才标。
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
    fn empty_lane_is_plain_and_not_counted() {
        let marks = lane_marks(&["", "我想用包"], false);
        assert!(marks[0].segs.is_empty());
        assert_eq!(marks[1].segs, vec![("我想用包".into(), false)]);
        assert_eq!(marks[1].diffs, Some(0));
    }

    #[test]
    fn a_difference_read_the_same_way_every_time_is_shown_once() {
        // 两个引擎各自把"哈基"读成固定的样子,整段里出现三次:只有第一处是改动格子。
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
        // 折叠档里重复的那些列只剩"…"。
        let fold = &layout.rows[0].fold;
        assert_eq!(fold.iter().filter(|c| !c.diff && c.text == "…").count(), 2, "{fold:?}");
        // 通道标注:文字里每一处都标,处数只算一种读法。
        let marks = lane_marks(&[a, b], false);
        assert_eq!(marks[0].diffs, Some(1));
        assert_eq!(marks[0].segs.iter().filter(|(_, d)| *d).count(), 3);
    }

    #[test]
    fn different_readings_of_the_same_word_are_all_shown() {
        // 第二个引擎前两次读成"哈吉"、第三次读成"哈鸡":读法不同,不是重复。
        let a = "哈基说今天哈基要上线然后哈基发布新版本";
        let b = "哈吉说今天哈吉要上线然后哈鸡发布新版本";
        let layout = choice_layout(&[a, b]);
        assert_eq!(layout.repeats, 1);
        assert_eq!(layout.rows[0].full.iter().filter(|c| c.diff).count(), 2);
        assert_eq!(layout.rows[1].diffs, 2);
        // 三路里,同一处在各路的读法组合不同(第一处是 基/吉/鸡,第二处是 基/吉/基),也不算重复。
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

        // 三路里相邻位置各自不同,也合并成同一个差异格子。
        let layout3 = choice_layout(&["我想用豆包", "我想用豆腐", "我想用面包"]);
        assert!(layout3.aligned);
        assert_eq!(diff_texts(&layout3.rows[0].full), vec!["豆包"]);
        assert_eq!(diff_texts(&layout3.rows[1].full), vec!["豆腐"]);
        assert_eq!(diff_texts(&layout3.rows[2].full), vec!["面包"]);

        // 中间隔着相同字的差异仍然分开。
        let separated = choice_layout(&["我想用豆子包", "我想用面子报"]);
        assert!(separated.aligned);
        assert_eq!(diff_texts(&separated.rows[0].full), vec!["豆", "包"]);
        assert_eq!(diff_texts(&separated.rows[1].full), vec!["面", "报"]);
    }
}
