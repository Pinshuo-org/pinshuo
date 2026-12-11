//! 读音:多引擎语音按"听起来像不像"比较文字(纯函数,不碰网络和会话)。
//!
//! 两个用途:
//! - **归并同音字**(决策 0007 第 4 条早就这么写,决策 0032 补上实现):归一后的文字转成无声调拼音再比较,
//!   `在/再`、`做/作` 这类只差同音字的结果算同一种,不再让人在两张几乎一样的卡之间挑。
//! - **音近代价**:对齐和投票时,`z/zh`、`an/ang` 这类常见的口音混淆比完全不同的字便宜,
//!   这样"听成了近音"和"听成了别的词"在界面上能分开颜色。
//!
//! 只用无声调拼音。多音字取 crate 的第一个读音:读错最多让两个本来同音的结果没有归并(和以前一样),
//! 不会把不同音的归并在一起。识别文字只在内存里处理,不写日志。

use pinyin::ToPinyin;

/// 一个比较单位:汉字带它的无声调拼音;其他字符(英文、数字、假名等)只有字符本身。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unit {
    pub ch: char,
    pub syllable: Option<&'static str>,
}

impl Unit {
    pub fn of(ch: char) -> Unit {
        Unit {
            ch,
            syllable: ch.to_pinyin().map(|p| p.plain()),
        }
    }

    /// 同音(拼音相同,或没有拼音时字符相同)。
    pub fn same_sound(&self, other: &Unit) -> bool {
        match (self.syllable, other.syllable) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.ch == other.ch,
            _ => false,
        }
    }
}

/// 一段已归一的文字(见 `speech_merge::normalize`)拆成单位。
pub(crate) fn units(normalized: &str) -> Vec<Unit> {
    normalized.chars().map(Unit::of).collect()
}

/// 读音键:同音的文字键相同。音节之间加空格,避免 `xi an` 和 `xian` 混淆。
pub(crate) fn sound_key(normalized: &str) -> String {
    let mut key = String::with_capacity(normalized.len() * 2);
    for unit in units(normalized) {
        match unit.syllable {
            Some(s) => {
                key.push_str(s);
                key.push(' ');
            }
            None => key.push(unit.ch),
        }
    }
    key
}

const INITIALS: [&str; 21] = [
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r", "z",
    "c", "s",
];
/// 容易互相听混的声母。
const FUZZY_INITIALS: [(&str, &str); 6] = [("zh", "z"), ("ch", "c"), ("sh", "s"), ("l", "n"), ("f", "h"), ("r", "l")];
/// 容易互相听混的韵母。
const FUZZY_FINALS: [(&str, &str); 5] = [("an", "ang"), ("en", "eng"), ("in", "ing"), ("ian", "iang"), ("uan", "uang")];

fn split(syllable: &str) -> (&str, &str) {
    for initial in INITIALS {
        if let Some(rest) = syllable.strip_prefix(initial) {
            return (initial, rest);
        }
    }
    ("", syllable)
}

fn fuzzy(table: &[(&str, &str)], a: &str, b: &str) -> bool {
    table.iter().any(|&(x, y)| (a == x && b == y) || (a == y && b == x))
}

/// 两个单位的替换代价:0 同音,0.4 一处近音,0.7 声母韵母都是近音,1 完全不同。
pub(crate) fn substitution_cost(a: &Unit, b: &Unit) -> f32 {
    if a.same_sound(b) {
        return 0.0;
    }
    let (Some(sa), Some(sb)) = (a.syllable, b.syllable) else {
        return 1.0;
    };
    let ((ia, fa), (ib, fb)) = (split(sa), split(sb));
    let initial = ia == ib || fuzzy(&FUZZY_INITIALS, ia, ib);
    let final_ = fa == fb || fuzzy(&FUZZY_FINALS, fa, fb);
    match (initial, final_) {
        (true, true) => {
            if ia == ib || fa == fb {
                0.4
            } else {
                0.7
            }
        }
        _ => 1.0,
    }
}

/// 差异的类别:界面用淡色表示同音,用重色表示读音真的不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 同音(字不同)。
    Homophone,
    /// 近音(口音混淆一类)。
    Near,
    /// 读音不同。
    Distinct,
}

/// 把替换代价归成类别。
pub(crate) fn kind_of(cost: f32) -> Kind {
    if cost <= 0.0 {
        Kind::Homophone
    } else if cost < 0.8 {
        Kind::Near
    } else {
        Kind::Distinct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homophones_share_a_sound_key() {
        assert_eq!(sound_key("在"), sound_key("再"));
        assert_eq!(sound_key("做饭"), sound_key("作饭"));
        assert_ne!(sound_key("在"), sound_key("是"));
    }

    #[test]
    fn syllable_boundaries_do_not_merge() {
        // xi an(西安)和 xian(先)不是同一个键。
        assert_ne!(sound_key("西安"), sound_key("先"));
    }

    #[test]
    fn non_chinese_characters_compare_as_themselves() {
        assert_eq!(sound_key("abc3"), "abc3");
        assert_ne!(sound_key("abc"), sound_key("abd"));
    }

    #[test]
    fn substitution_costs_rank_by_how_alike_they_sound() {
        let c = |a: char, b: char| substitution_cost(&Unit::of(a), &Unit::of(b));
        assert_eq!(c('在', '再'), 0.0);
        // zhi / zi:声母近音。
        assert!((c('知', '资') - 0.4).abs() < 1e-6);
        // xin / xing:韵母近音。
        assert!((c('新', '星') - 0.4).abs() < 1e-6);
        // 完全不同。
        assert_eq!(c('在', '山'), 1.0);
        // 汉字和英文字母。
        assert_eq!(c('在', 'a'), 1.0);
        assert_eq!(c('a', 'a'), 0.0);
    }

    #[test]
    fn kinds_follow_cost() {
        assert_eq!(kind_of(0.0), Kind::Homophone);
        assert_eq!(kind_of(0.4), Kind::Near);
        assert_eq!(kind_of(0.7), Kind::Near);
        assert_eq!(kind_of(1.0), Kind::Distinct);
    }
}
