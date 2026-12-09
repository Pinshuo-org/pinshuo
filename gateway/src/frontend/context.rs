//! 输入上下文(决策 0022):前端报告输入框所在的程序和光标前的文字,Gateway 用它给候选重排。
//!
//! 只做第 1 档:本地、同步、纯函数。上下文不转发给任何后端,也不改变候选集合,只在融合之后调整一部分候选的顺序。
//!
//! 信号有两个,都是"这个候选以前在这里出现过":
//! - 光标前的文字里出现过这个候选(同一份文档里刚用过的人名、术语),离光标越近权重越高,半衰期 [`HALF_LIFE`] 个字。
//! - 应用档案里有这个候选:`<context_dir>/<app_id>.txt`,每行一个词,`#` 开头是注释。
//!
//! 重排的保守规则(见 [`rerank`]):只在"同一组"里调换顺序(消耗的字母数相同、同为 ASCII 或同为非 ASCII 的相邻候选),
//! 所以覆盖度优先和首位锚定的规则不被打破;加分低于 [`MIN_BONUS`] 的候选不动。
//!
//! 隐私:`before_cursor` 和 `app_id` 只在内存里处理,不写日志。密码类输入框的上下文整个丢弃。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use pinshuo_proto::client as pb;

use super::pinyin_merge::Merged;

/// 光标前的文字最多保留的字数(取最靠近光标的一段)。
pub(crate) const MAX_BEFORE_CHARS: usize = 256;
/// 程序标识的最大字节数。
const MAX_APP_ID_BYTES: usize = 128;
/// 应用档案文件的大小上限;更大的文件不读。
const MAX_PROFILE_BYTES: u64 = 64 * 1024;
/// 应用档案最多读多少个词。
const MAX_PROFILE_PHRASES: usize = 2000;
/// 重复信号的半衰期:候选上一次出现距光标这么多字时,权重减半。
const HALF_LIFE: f64 = 64.0;
/// 应用档案命中的加分。
const PROFILE_BONUS: f64 = 1.0;
/// 小于这个加分的候选不动:弱信号不改变顺序。
pub(crate) const MIN_BONUS: f64 = 0.2;

/// 一次组合的输入上下文,已经清理过。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Context {
    /// 清理后的程序标识,可能为空。只含字母、数字、`.`、`_`、`-`。
    pub app_id: String,
    pub field: i32,
    /// 光标前最近的一段文字。
    pub before: Vec<char>,
    /// 这个程序的应用档案里的词。
    pub phrases: BTreeSet<String>,
}

impl Context {
    /// 从前端发来的上下文建立。上下文为空、或来自敏感输入框时返回 `None`。
    /// `profiles` 是应用档案目录;没有就不用应用档案。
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

    /// 一个候选的加分。0 表示没有信号。
    pub(crate) fn bonus(&self, text: &str) -> f64 {
        let mut bonus = 0.0;
        if self.phrases.contains(text) {
            bonus += PROFILE_BONUS;
        }
        bonus + self.repeat_bonus(text)
    }

    /// 候选在光标前的文字里最近一次出现的加分:长度权重乘距离衰减。
    fn repeat_bonus(&self, text: &str) -> f64 {
        let needle: Vec<char> = text.chars().collect();
        // 单个字、纯 ASCII 的回显(拼音本身)都不算信号:几乎任何文字里都有。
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

/// 在 `haystack` 里找最后一次出现的 `needle`,返回起点。
fn rfind(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| haystack[i..i + needle.len()] == *needle)
}

/// 程序标识只留字母、数字、`.`、`_`、`-`,且不以 `.` 开头、不超长;不合格的整个丢弃。
/// 它要拼进文件名,所以不允许路径分隔符和 `..`。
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

/// 配置里的 `context_dir`:`None` 用默认位置,`"off"` 关闭应用档案,其余是目录。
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

/// 按上下文调整融合候选的顺序。返回是否有候选换了位置。
///
/// 只在"组"里调换:相邻的、消耗字母数相同且同为 ASCII(或同为非 ASCII)的候选。组内加分不低于 [`MIN_BONUS`] 的
/// 候选按加分从高到低排到前面,其余保持原来的相对顺序。组与组之间不动,所以覆盖度优先、多数一致和首位锚定都不受影响
/// ——除非首项所在的组里有加分够高的候选,这时它可以取代首项,因为上下文正是为了回答"这里更可能打哪个"。
pub(crate) fn rerank(merged: &mut [Merged], context: &Context) -> bool {
    let mut changed = false;
    let mut start = 0;
    while start < merged.len() {
        let key = group_of(&merged[start]);
        let mut end = start + 1;
        while end < merged.len() && group_of(&merged[end]) == key {
            end += 1;
        }
        let group = &mut merged[start..end];
        let bonus: Vec<f64> = group.iter().map(|m| context.bonus(&m.text)).collect();
        if bonus.iter().any(|b| *b >= MIN_BONUS) {
            let mut order: Vec<usize> = (0..group.len()).collect();
            // 稳定排序:加分够高的在前、按加分降序;其余加分一律按 0 算,保持原来的相对顺序。
            order.sort_by(|&a, &b| {
                let score = |i: usize| if bonus[i] >= MIN_BONUS { bonus[i] } else { 0.0 };
                score(b).total_cmp(&score(a))
            });
            if order.iter().enumerate().any(|(to, &from)| to != from) {
                changed = true;
                let reordered: Vec<Merged> = order.iter().map(|&i| group[i].clone()).collect();
                group.clone_from_slice(&reordered);
            }
        }
        start = end;
    }
    changed
}

fn group_of(m: &Merged) -> (u32, bool) {
    (m.consumed, m.text.is_ascii())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::pinyin_merge::Source;

    fn merged(texts: &[(&str, u32)]) -> Vec<Merged> {
        texts
            .iter()
            .enumerate()
            .map(|(i, (text, consumed))| Merged {
                text: text.to_string(),
                consumed: *consumed,
                sources: vec![Source { lane: 0, index: i }],
                score: 0.0,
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
        // 整段(消耗 4)在前,部分(消耗 2)在后:部分候选再贴近上下文也不能越过整段。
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
        // 两个档案词分数相同,保持它们原来的相对顺序;其余在后面,也保持原顺序。
        assert_eq!(texts(&m), ["不属", "部署", "布署", "步署"]);
    }
}
