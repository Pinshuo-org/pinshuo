//! Voice post-processing (ADR 0060, step 1): local rules on the final voice text. `speech::finalize_speech` runs them after vocabulary replacement and before `SpeechFinal`.
//!
//! Pure: no I/O, no state. Every rule is narrow and leaves the text alone when it is unsure:
//! - `spacing`: one space between a Chinese character and an adjacent ASCII letter (`用Pinshuo` → `用 Pinshuo`). Existing spaces are never removed. Digits are not spaced,
//!   so `2026年` stays as it is, and text that already has Azure's spaces comes out unchanged.
//! - `numbers`: `二零二六年` → `2026年` (exactly four digit characters, not preceded by another numeral, then 年), and `百分之五十` → `50%`
//!   (a plain positional number of 1 to 100, optionally with 点 and one digit; anything else such as `百分之一二三` is left alone).
//! - `fillers`: 嗯, 呃, 额 are removed only at the edges of the utterance and only when set off by punctuation or a space. `嗯，我想去` → `我想去`;
//!   `额度`, `额外`, `数额` and `我呃觉得` stay.
//!
//! [`apply`] repeats the rules until nothing changes, so `apply(apply(x)) == apply(x)`. A text that does not settle returns the raw text (fail open).
//! [`run`] is the same rules as an inline chain (`pinshuo-chain`, decision 0064): one hook per rule, repeated until the text settles, with the Gateway's fail-open guards: a length limit, a 50 ms budget per rule and a panic guard
//! per rule. It returns the status, rule counts and timing, never the text.
//! The edits carry the text they changed; they are for tests and are not logged.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use pinshuo_chain::{Chain, Ctx, Hook, Intent, Kind, Status as ChainStatus};

/// Longest text, in characters, the stage processes. Longer text is committed as it came.
const MAX_CHARS: usize = 2000;
/// Time budget of one run. The rules are linear, so this only guards against a stall; a run over budget returns the raw text.
const BUDGET: Duration = Duration::from_millis(50);
/// Passes before giving up. Each pass that changes anything removes characters or adds a space between a Chinese character and a letter, so a real text settles in two or three.
const MAX_PASSES: usize = 8;

/// Characters that belong to a number, so a digit run next to one of them is not a whole year.
const NUMERAL_CHARS: &str = "零〇一二三四五六七八九十百千万亿点两";
const FILLERS: [char; 3] = ['嗯', '呃', '额'];
/// Punctuation and spaces that can set a filler off. Half-width and full-width forms are both included.
const SEPARATORS: &str = "，,、。.！!？?；;：:…～~";

/// Which rules run. Each switch turns one rule off; the Gateway's `voice_postprocess` master switch decides whether the stage runs at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Options {
    pub spacing: bool,
    pub numbers: bool,
    pub fillers: bool,
}

impl Options {
    /// Every rule on.
    #[cfg(test)]
    pub(crate) const ALL: Options = Options {
        spacing: true,
        numbers: true,
        fillers: true,
    };
}

/// One rule, as counted in logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Rule {
    Spacing,
    Year,
    Percent,
    FillerHead,
    FillerTail,
}

impl Rule {
    const ALL: [Rule; 5] = [
        Rule::Spacing,
        Rule::Year,
        Rule::Percent,
        Rule::FillerHead,
        Rule::FillerTail,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Rule::Spacing => "spacing",
            Rule::Year => "year",
            Rule::Percent => "percent",
            Rule::FillerHead => "filler_head",
            Rule::FillerTail => "filler_tail",
        }
    }
}

/// One change. `before` and `after` are the text involved; they stay in memory and are never logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub rule: Rule,
    pub before: String,
    pub after: String,
}

/// Applies the enabled rules until the text stops changing, and returns the new text and every edit made.
/// A text that does not settle within [`MAX_PASSES`] comes back unchanged with no edits.
/// The flow runs the same rules as a chain ([`run`]); this single loop stays as the reference the chain is tested against.
#[cfg(test)]
pub(crate) fn apply(text: &str, options: &Options) -> (String, Vec<Edit>) {
    let mut current = text.to_string();
    let mut edits = Vec::new();
    for _ in 0..MAX_PASSES {
        let mut changed = false;
        // Order inside one pass: spacing, numbers, fillers. Fillers run last, so a filler that spacing has just set off with a space is removed in the same pass.
        if options.spacing {
            let (next, found) = spacing(&current);
            changed |= !found.is_empty();
            current = next;
            edits.extend(found);
        }
        if options.numbers {
            let (next, found) = numbers(&current);
            changed |= !found.is_empty();
            current = next;
            edits.extend(found);
        }
        if options.fillers {
            let (next, found) = fillers(&current);
            changed |= !found.is_empty();
            current = next;
            edits.extend(found);
        }
        if !changed {
            return (current, edits);
        }
    }
    (text.to_string(), Vec::new())
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

/// One space between a Chinese character and an ASCII letter where there is none. Nothing else changes.
fn spacing(text: &str) -> (String, Vec<Edit>) {
    let mut out = String::with_capacity(text.len() + 4);
    let mut edits = Vec::new();
    let mut previous: Option<char> = None;
    for c in text.chars() {
        if let Some(p) = previous {
            if (is_cjk(p) && c.is_ascii_alphabetic()) || (p.is_ascii_alphabetic() && is_cjk(c)) {
                out.push(' ');
                edits.push(Edit {
                    rule: Rule::Spacing,
                    before: String::new(),
                    after: " ".to_string(),
                });
            }
        }
        out.push(c);
        previous = Some(c);
    }
    (out, edits)
}

fn digit_value(c: char) -> Option<u32> {
    Some(match c {
        '零' | '〇' => 0,
        '一' => 1,
        '二' => 2,
        '三' => 3,
        '四' => 4,
        '五' => 5,
        '六' => 6,
        '七' => 7,
        '八' => 8,
        '九' => 9,
        _ => return None,
    })
}

fn is_numeral(c: char) -> bool {
    NUMERAL_CHARS.contains(c) || c.is_ascii_digit()
}

fn starts_with(chars: &[char], at: usize, pattern: &str) -> bool {
    pattern
        .chars()
        .enumerate()
        .all(|(k, p)| chars.get(at + k) == Some(&p))
}

/// `二零二六` → `2026`. Only for exactly four digit characters.
fn year_digits(run: &[char]) -> Option<String> {
    run.iter()
        .map(|c| digit_value(*c).map(|v| char::from(b'0' + v as u8)))
        .collect()
}

/// 1 to 100 in plain positional Chinese numerals: 一 … 九, 十, 十一, 二十, 二十五, 一百.
fn plain_int(chars: &[char]) -> Option<u32> {
    let digit = |c: char| digit_value(c).filter(|v| *v >= 1);
    match chars {
        ['十'] => Some(10),
        ['一', '百'] => Some(100),
        [a] => digit(*a),
        [a, '十'] => Some(digit(*a)? * 10),
        ['十', b] => Some(10 + digit(*b)?),
        [a, '十', b] => Some(digit(*a)? * 10 + digit(*b)?),
        _ => None,
    }
}

/// The text of a percent run after 百分之: `五十` → `50%`, `三点五` → `3.5%`.
fn percent_text(run: &[char]) -> Option<String> {
    let (whole, decimal) = match run.iter().position(|c| *c == '点') {
        Some(at) => (&run[..at], Some(&run[at + 1..])),
        None => (run, None),
    };
    let whole = plain_int(whole)?;
    match decimal {
        None => Some(format!("{whole}%")),
        Some([d]) => Some(format!("{whole}.{}%", digit_value(*d)?)),
        Some(_) => None,
    }
}

fn numbers(text: &str) -> (String, Vec<Edit>) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut edits = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if starts_with(&chars, i, "百分之") {
            let start = i + 3;
            let mut end = start;
            while end < chars.len() && is_numeral(chars[end]) {
                end += 1;
            }
            if end > start {
                if let Some(after) = percent_text(&chars[start..end]) {
                    edits.push(Edit {
                        rule: Rule::Percent,
                        before: chars[i..end].iter().collect(),
                        after: after.clone(),
                    });
                    out.push_str(&after);
                    i = end;
                    continue;
                }
            }
        }
        // A year starts at the first digit of a run only: the character before must not be a numeral, or a digit run inside a larger number would match.
        let starts_run = i == 0 || !is_numeral(chars[i - 1]);
        if starts_run && digit_value(chars[i]).is_some() {
            let mut end = i;
            while end < chars.len() && digit_value(chars[end]).is_some() {
                end += 1;
            }
            if end - i == 4 && chars.get(end) == Some(&'年') {
                if let Some(digits) = year_digits(&chars[i..end]) {
                    let after = format!("{digits}年");
                    edits.push(Edit {
                        rule: Rule::Year,
                        before: chars[i..=end].iter().collect(),
                        after: after.clone(),
                    });
                    out.push_str(&after);
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, edits)
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || SEPARATORS.contains(c)
}

fn is_filler(c: char) -> bool {
    FILLERS.contains(&c)
}

/// Removes a filler run at the start, and the separators after it. Refuses when nothing would be left, or when the run is not set off.
/// Returns (rest, removed).
fn strip_head(text: &str) -> Option<(String, String)> {
    let run: usize = text
        .chars()
        .take_while(|c| is_filler(*c))
        .map(char::len_utf8)
        .sum();
    if run == 0 {
        return None;
    }
    let after = &text[run..];
    if !after.chars().next().is_some_and(is_separator) {
        return None;
    }
    let rest = after.trim_start_matches(is_separator);
    if rest.is_empty() {
        return None;
    }
    Some((
        rest.to_string(),
        text[..text.len() - rest.len()].to_string(),
    ))
}

/// Removes a filler run at the end, with the separator before it. Final punctuation stays. Refuses when the run is not set off by a separator (`数额`), or when nothing would be left.
/// Returns (rest, removed).
fn strip_tail(text: &str) -> Option<(String, String)> {
    let body = text.trim_end_matches(is_separator);
    let tail = &text[body.len()..];
    let run: usize = body
        .chars()
        .rev()
        .take_while(|c| is_filler(*c))
        .map(char::len_utf8)
        .sum();
    if run == 0 {
        return None;
    }
    let head = &body[..body.len() - run];
    if !head.chars().next_back().is_some_and(is_separator) {
        return None;
    }
    let kept = head.trim_end_matches(is_separator);
    if kept.is_empty() {
        return None;
    }
    let removed = &text[kept.len()..text.len() - tail.len()];
    Some((format!("{kept}{tail}"), removed.to_string()))
}

fn fillers(text: &str) -> (String, Vec<Edit>) {
    let mut current = text.to_string();
    let mut edits = Vec::new();
    loop {
        if let Some((rest, removed)) = strip_head(&current) {
            edits.push(Edit {
                rule: Rule::FillerHead,
                before: removed,
                after: String::new(),
            });
            current = rest;
        } else if let Some((rest, removed)) = strip_tail(&current) {
            edits.push(Edit {
                rule: Rule::FillerTail,
                before: removed,
                after: String::new(),
            });
            current = rest;
        } else {
            return (current, edits);
        }
    }
}

/// How one run ended. Only these, the rule counts and the timing are logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// Rules ran and changed nothing (or none were enabled).
    Unchanged,
    Applied,
    /// Longer than [`MAX_CHARS`]; the raw text is returned.
    Skipped,
    /// Over [`BUDGET`]; the raw text is returned.
    TimedOut,
    /// A rule panicked; the raw text is returned.
    Failed,
}

impl Status {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Status::Unchanged => "unchanged",
            Status::Applied => "applied",
            Status::Skipped => "skipped",
            Status::TimedOut => "timed-out",
            Status::Failed => "failed",
        }
    }
}

/// Result of one run through the Gateway. `text` is what gets committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub text: String,
    pub status: Status,
    /// Rules that changed something, with the number of changes; rules with none are left out.
    pub counts: Vec<(Rule, usize)>,
    pub elapsed: Duration,
}

impl Outcome {
    /// Rule counts as text for a log line, for example `spacing=2,year=1`; `none` when no rule changed anything.
    pub(crate) fn counts_text(&self) -> String {
        if self.counts.is_empty() {
            return "none".to_string();
        }
        self.counts
            .iter()
            .map(|(rule, n)| format!("{}={n}", rule.name()))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn raw(text: &str, status: Status, started: Instant) -> Outcome {
        Outcome {
            text: text.to_string(),
            status,
            counts: Vec::new(),
            elapsed: started.elapsed(),
        }
    }
}

/// One rule as a link of the inline chain (decision 0064). It runs the rule once and answers `Replace` when the rule changed something, `Skip` otherwise.
/// It keeps the rules of its edits so [`run`] can count them; the counts are for logs, and a step the chain ignored (late, panicked) is flagged by the status, not by these counts.
struct RuleHook {
    which: Which,
    edits: Mutex<Vec<Rule>>,
}

#[derive(Debug, Clone, Copy)]
enum Which {
    Spacing,
    Numbers,
    Fillers,
}

impl RuleHook {
    fn new(which: Which) -> Self {
        Self { which, edits: Mutex::new(Vec::new()) }
    }

    fn counts(&self) -> Vec<Rule> {
        self.edits.lock().map(|edits| edits.clone()).unwrap_or_default()
    }
}

impl Hook for RuleHook {
    fn name(&self) -> &'static str {
        match self.which {
            Which::Spacing => "spacing",
            Which::Numbers => "numbers",
            Which::Fillers => "fillers",
        }
    }

    /// The step budget of ADR 0060: one rule over this long is dropped, and the text before it goes on.
    fn deadline(&self) -> Duration {
        BUDGET
    }

    fn intents(&self) -> &'static [Kind] {
        &[Kind::Replace]
    }

    fn run(&self, ctx: &Ctx<'_>) -> Intent {
        let (next, found) = match self.which {
            Which::Spacing => spacing(ctx.text),
            Which::Numbers => numbers(ctx.text),
            Which::Fillers => fillers(ctx.text),
        };
        if found.is_empty() {
            return Intent::Skip;
        }
        if let Ok(mut edits) = self.edits.lock() {
            edits.extend(found.iter().map(|edit| edit.rule));
        }
        Intent::Replace(next)
    }
}

/// The rules as an inline chain: spacing, numbers, fillers, repeated until the text settles. Fail-open per rule: a rule that panics or is over its budget is ignored and the text before it goes on.
/// Never panics out. `text` longer than [`MAX_CHARS`] is returned as it came. The status is `Failed` or `TimedOut` when a rule was ignored, even if the others changed the text.
pub(crate) fn run(text: &str, options: &Options) -> Outcome {
    let started = Instant::now();
    if text.chars().count() > MAX_CHARS {
        return Outcome::raw(text, Status::Skipped, started);
    }
    let rules: Vec<RuleHook> = [
        (options.spacing, Which::Spacing),
        (options.numbers, Which::Numbers),
        (options.fillers, Which::Fillers),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, which)| RuleHook::new(which))
    .collect();
    let chain = Chain::settling(rules.iter().map(|rule| rule as &dyn Hook).collect(), MAX_PASSES).expect("no rule must be last");
    let report = chain.run(text, "", None, false);
    // A text that does not settle comes back as it was, with no edits (as `apply` does).
    if report.unsettled {
        return Outcome::raw(text, Status::Unchanged, started);
    }
    let edits: Vec<Rule> = rules.iter().flat_map(RuleHook::counts).collect();
    let counts = Rule::ALL
        .into_iter()
        .map(|rule| (rule, edits.iter().filter(|r| **r == rule).count()))
        .filter(|(_, n)| *n > 0)
        .collect();
    let status = if report.steps.iter().any(|step| step.status == ChainStatus::TimedOut) {
        Status::TimedOut
    } else if report.steps.iter().any(|step| step.status.failed_open()) {
        Status::Failed
    } else if report.text == text {
        Status::Unchanged
    } else {
        Status::Applied
    };
    Outcome { text: report.text, status, counts, elapsed: started.elapsed() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVAL: &str = include_str!("../testdata/postprocess-eval.tsv");

    fn applied(text: &str) -> String {
        apply(text, &Options::ALL).0
    }

    #[test]
    fn spacing_separates_chinese_from_english_letters() {
        assert_eq!(applied("用Pinshuo测试"), "用 Pinshuo 测试");
        assert_eq!(applied("我在Mac上写代码"), "我在 Mac 上写代码");
        assert_eq!(applied("这是HagiCode的文档"), "这是 HagiCode 的文档");
    }

    #[test]
    fn spacing_leaves_azure_style_text_alone() {
        // Azure joins segments with a space between English words and puts none between Chinese characters. Its output must come out unchanged.
        for text in [
            "用 Azure 转写",
            "hello world 你好",
            "我用 Pinshuo 输入",
            "Azure 是微软的语音服务",
            "v1 版本",
            "2026年",
        ] {
            assert_eq!(
                apply(text, &Options::ALL),
                (text.to_string(), Vec::new()),
                "{text}"
            );
        }
    }

    #[test]
    fn spacing_never_spaces_digits_or_punctuation() {
        assert_eq!(applied("版本v1版"), "版本 v1版");
        assert_eq!(applied("你好，world."), "你好，world.");
        assert_eq!(applied("第2版"), "第2版");
    }

    #[test]
    fn year_numbers_are_converted_only_as_four_digits_and_year() {
        assert_eq!(applied("二零二六年"), "2026年");
        assert_eq!(applied("我们在二零二五年做的"), "我们在2025年做的");
        assert_eq!(applied("一九九九年出生"), "1999年出生");
        assert_eq!(applied("二〇二六年"), "2026年");
    }

    #[test]
    fn percent_numbers_are_converted_from_plain_positional_forms() {
        assert_eq!(applied("百分之五十"), "50%");
        assert_eq!(applied("完成了百分之八十"), "完成了80%");
        assert_eq!(applied("百分之三点五"), "3.5%");
        assert_eq!(applied("百分之一百"), "100%");
        assert_eq!(applied("百分之十五左右"), "15%左右");
        assert_eq!(applied("百分之二十五的人"), "25%的人");
    }

    #[test]
    fn numbers_that_are_not_clear_are_left_alone() {
        for text in [
            "一个人",
            "一下子",
            "二手车",
            "一年级",
            "一年",
            "三十年",
            "二零年",
            "一九年",
            "十年",
            "两年",
            "一万二零二六年",
            "百分之一二三",
            "百分比增长",
            "百分之",
            "第二十章",
        ] {
            assert_eq!(
                apply(text, &Options::ALL),
                (text.to_string(), Vec::new()),
                "{text}"
            );
        }
    }

    #[test]
    fn fillers_are_removed_only_at_the_edges_when_set_off() {
        assert_eq!(applied("嗯，我想去"), "我想去");
        assert_eq!(applied("呃 我想去"), "我想去");
        assert_eq!(applied("额，这个方案可以"), "这个方案可以");
        assert_eq!(applied("我想去，嗯。"), "我想去。");
        assert_eq!(applied("好的，呃"), "好的");
        assert_eq!(applied("嗯，嗯，好"), "好");
    }

    #[test]
    fn fillers_inside_words_or_mid_sentence_are_left_alone() {
        for text in [
            "额度不够",
            "额外的费用",
            "这个数额。",
            "我呃觉得可以",
            "我想去呃",
            "嗯",
            "额，",
        ] {
            assert_eq!(
                apply(text, &Options::ALL),
                (text.to_string(), Vec::new()),
                "{text}"
            );
        }
    }

    #[test]
    fn a_text_that_is_only_fillers_is_kept() {
        assert_eq!(applied("嗯。"), "嗯。");
        assert_eq!(applied("呃"), "呃");
    }

    #[test]
    fn each_switch_turns_its_rule_off() {
        let text = "嗯，二零二六年用Pinshuo测百分之五十";
        let only = |spacing, numbers, fillers| {
            apply(
                text,
                &Options {
                    spacing,
                    numbers,
                    fillers,
                },
            )
            .0
        };
        assert_eq!(only(false, false, false), text);
        assert_eq!(
            only(true, false, false),
            "嗯，二零二六年用 Pinshuo 测百分之五十"
        );
        assert_eq!(only(false, true, false), "嗯，2026年用Pinshuo测50%");
        assert_eq!(only(false, false, true), "二零二六年用Pinshuo测百分之五十");
        assert_eq!(only(true, true, true), "2026年用 Pinshuo 测50%");
    }

    #[test]
    fn apply_is_idempotent_on_the_samples_here() {
        for text in [
            "嗯，嗯，二零二六年用Pinshuo测百分之五十",
            "我想去，嗯。",
            "额，这个Azure方案",
            "用 Azure 转写",
        ] {
            let once = apply(text, &Options::ALL).0;
            assert_eq!(apply(&once, &Options::ALL).0, once, "{text}");
        }
    }

    #[test]
    fn run_reports_status_and_counts_without_needing_the_text() {
        let outcome = run("嗯，用Pinshuo", &Options::ALL);
        assert_eq!(outcome.text, "用 Pinshuo");
        assert_eq!(outcome.status, Status::Applied);
        assert_eq!(outcome.counts_text(), "spacing=1,filler_head=1");

        let plain = run("一个人", &Options::ALL);
        assert_eq!(
            (plain.status, plain.counts_text()),
            (Status::Unchanged, "none".to_string())
        );

        let off = run(
            "嗯，用Pinshuo",
            &Options {
                spacing: false,
                numbers: false,
                fillers: false,
            },
        );
        assert_eq!(
            (off.text.as_str(), off.status),
            ("嗯，用Pinshuo", Status::Unchanged)
        );
    }

    #[test]
    fn run_returns_raw_text_for_long_input() {
        let long = "用Pinshuo测试".repeat(MAX_CHARS);
        let outcome = run(&long, &Options::ALL);
        assert_eq!(outcome.status, Status::Skipped);
        assert_eq!(outcome.text, long);
    }

    #[test]
    fn the_chain_gives_the_same_text_as_the_single_loop_for_every_switch_setting() {
        let mut checked = 0usize;
        for line in EVAL.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let input = line.split('\t').nth(1).expect("an input column");
            for bits in 0..8u8 {
                let options = Options { spacing: bits & 1 != 0, numbers: bits & 2 != 0, fillers: bits & 4 != 0 };
                let outcome = run(input, &options);
                assert_eq!(outcome.text, apply(input, &options).0, "{input:?} with {options:?}");
                assert!(matches!(outcome.status, Status::Applied | Status::Unchanged));
                checked += 1;
            }
        }
        assert!(checked > 100, "the evaluation set is too small to mean anything: {checked}");
    }

    #[test]
    fn evaluation_set_has_no_false_edits_and_is_idempotent() {
        // Synthetic samples (not engine output). `+` rows must become the expected text; `=` rows must come out exactly as they went in, with no edit at all.
        // Every row must also be a fixed point: running the rules again changes nothing.
        let (mut must_change, mut must_keep) = (0usize, 0usize);
        for (index, line) in EVAL.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = index + 1;
            let cols: Vec<&str> = line.split('\t').collect();
            let input = match cols.as_slice() {
                ["+", input, expected] => {
                    let (out, _) = apply(input, &Options::ALL);
                    assert_eq!(out, *expected, "line {at}: wrong or missing edit");
                    must_change += 1;
                    *input
                }
                ["=", input] => {
                    let (out, edits) = apply(input, &Options::ALL);
                    assert!(edits.is_empty() && out == *input, "line {at}: false edit");
                    must_keep += 1;
                    *input
                }
                _ => panic!("line {at}: expected `+<TAB>input<TAB>expected` or `=<TAB>input`"),
            };
            let once = apply(input, &Options::ALL).0;
            assert_eq!(
                apply(&once, &Options::ALL).0,
                once,
                "line {at}: not idempotent"
            );
        }
        assert!(
            must_change >= 20 && must_keep >= 30,
            "evaluation set shrank: {must_change} changes, {must_keep} keeps"
        );
    }
}
