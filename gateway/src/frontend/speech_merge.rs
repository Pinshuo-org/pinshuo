//! 多引擎语音的结果合并(纯函数,不碰网络和会话)。
//!
//! 规则(决策 0007,对应 taijie-ime 的多路语音):
//! - 比较前先归一:去掉空白和标点,字母转小写,"他/她/它"算同一个字。归一后相同的结果算同一种,合并成一项,
//!   上屏的是排在前面的那个引擎自己的写法。
//! - 各项按"说出这种文字的引擎数"从多到少排序;引擎数相同时,词表分高的在前(含术语的文字靠前,引擎自己说对
//!   术语比被词表改对的分更高,决策 0008);分数也相同就保持引擎顺序。只调整顺序,不改变自动选用的规则。
//! - 自动选用的是配置里最靠前、且有结果的那个引擎所在的项。
//! - 差异按归一后的字符做最长公共子序列,不在公共子序列里的连续一段算一处。
//! - 倒计时按差异字数在 3 到 10 秒之间浮动:1 个字 3 秒,每翻一倍加 1.4 秒,封顶 10 秒。
//!
//! 识别文字只在内存里处理,不写日志。

use std::time::Duration;

/// 一种结果,以及说出它的引擎(按引擎顺序)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub engine_ids: Vec<String>,
    /// 排在最前的那个引擎自己的写法。
    pub text: String,
    /// 这一项的词表分(成员里最高的),没有词表时为 0。
    pub score: u32,
}

/// 参与比较的文字太长时不做逐字比较(O(n·m)),直接按"全不同"算。
const MAX_DIFF_CHARS: usize = 2000;

/// 比较用的归一文字。
pub(crate) fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            '她' | '它' => '他',
            // 汉字数字和阿拉伯数字不算不同(三点 / 3点)。只比较用,两边同样处理,不影响上屏的原文。
            '零' | '〇' => '0',
            '一' => '1',
            '二' | '两' => '2',
            '三' => '3',
            '四' => '4',
            '五' => '5',
            '六' => '6',
            '七' => '7',
            '八' => '8',
            '九' => '9',
            other => other,
        })
        .collect()
}

/// 把各引擎的结果(引擎 id、文字,已按引擎顺序)分组合并,并排序。归一后为空(没有文字、只有标点)的结果不参与。
#[cfg(test)]
pub(crate) fn group(results: &[(String, String)]) -> Vec<Item> {
    let scored: Vec<(String, String, u32)> = results
        .iter()
        .map(|(engine, text)| (engine.clone(), text.clone(), 0))
        .collect();
    group_scored(&scored)
}

/// 同 [`group`],每个结果带一个词表分(见 `vocabulary::Corrected::score`),用来在引擎数相同时排序。
pub(crate) fn group_scored(results: &[(String, String, u32)]) -> Vec<Item> {
    let mut keys: Vec<String> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    for (engine, text, score) in results {
        // 只有标点或空白的结果(噪声常见)等于没听到,不参与。
        let key = normalize(text);
        if key.is_empty() {
            continue;
        }
        match keys.iter().position(|k| *k == key) {
            Some(i) => {
                items[i].engine_ids.push(engine.clone());
                items[i].score = items[i].score.max(*score);
            }
            None => {
                keys.push(key);
                items.push(Item {
                    engine_ids: vec![engine.clone()],
                    text: text.clone(),
                    score: *score,
                });
            }
        }
    }
    // 稳定排序:引擎数多的在前;同数时词表分高的在前;再同就保持引擎顺序。
    items.sort_by(|a, b| {
        b.engine_ids
            .len()
            .cmp(&a.engine_ids.len())
            .then(b.score.cmp(&a.score))
    });
    items
}

/// 自动选用哪一项:配置顺序里最靠前、且在某一项里出现的引擎所在的项。
pub(crate) fn auto_index(items: &[Item], engine_order: &[String]) -> usize {
    engine_order
        .iter()
        .find_map(|engine| {
            items
                .iter()
                .position(|item| item.engine_ids.contains(engine))
        })
        .unwrap_or(0)
}

/// 第 0 项与其余各项相比,最大的差异(字数,处数)。只有一项时为 (0, 0)。
pub(crate) fn differences(items: &[Item]) -> (usize, usize) {
    let Some(first) = items.first() else {
        return (0, 0);
    };
    let base = normalize(&first.text);
    items
        .iter()
        .skip(1)
        .map(|item| diff(&base, &normalize(&item.text)))
        .fold((0, 0), |(chars, spots), (c, s)| {
            (chars.max(c), spots.max(s))
        })
}

/// 两段归一文字的差异:(不同的字数, 处数)。字数取两边不在公共子序列里的字符数的较大者。
pub(crate) fn diff(a: &str, b: &str) -> (usize, usize) {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a == b {
        return (0, 0);
    }
    if a.len() > MAX_DIFF_CHARS || b.len() > MAX_DIFF_CHARS {
        return (a.len().max(b.len()), 1);
    }
    // 最长公共子序列表。
    let mut table = vec![vec![0u16; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let lcs = table[0][0] as usize;
    // 回溯:统计 a 一侧和 b 一侧各自不在公共子序列里的连续段,取两侧的并集作为"处"。
    let (mut i, mut j) = (0, 0);
    let mut spots = 0;
    let mut in_spot = false;
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
            in_spot = false;
            continue;
        }
        if !in_spot {
            spots += 1;
            in_spot = true;
        }
        if j >= b.len() || (i < a.len() && table[i + 1][j] >= table[i][j + 1]) {
            i += 1;
        } else {
            j += 1;
        }
    }
    (a.len().max(b.len()) - lcs, spots)
}

/// 倒计时时长。`differing_chars` 为 0 当作 1。
pub(crate) fn wait_for(differing_chars: usize) -> Duration {
    let d = differing_chars.max(1) as f64;
    let seconds = (3.0 + 1.4 * d.log2()).min(10.0);
    Duration::from_millis((seconds * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    #[test]
    fn chinese_and_arabic_digits_are_the_same() {
        assert_eq!(super::normalize("下午三点。"), super::normalize("下午3点"));
    }

    #[test]
    fn equal_votes_are_ordered_by_vocabulary_score_then_engine_order() {
        let results = vec![
            ("a".to_string(), "甲".to_string(), 0),
            ("b".to_string(), "乙".to_string(), 100),
            ("c".to_string(), "丙".to_string(), 300),
            ("d".to_string(), "丁".to_string(), 300),
        ];
        let items = super::group_scored(&results);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, vec!["丙", "丁", "乙", "甲"], "同分保持引擎顺序");
        // 引擎数仍然优先:两个引擎说同一种,分再低也在前。
        let results = vec![
            ("a".to_string(), "甲".to_string(), 0),
            ("b".to_string(), "甲".to_string(), 0),
            ("c".to_string(), "乙".to_string(), 300),
        ];
        let items = super::group_scored(&results);
        assert_eq!(items[0].text, "甲");
        assert_eq!(items[0].engine_ids, vec!["a", "b"]);
    }

    #[test]
    fn punctuation_only_results_do_not_take_part() {
        let results = vec![
            ("a".to_string(), "。".to_string()),
            ("b".to_string(), "嗯".to_string()),
            ("c".to_string(), " , ".to_string()),
        ];
        let items = super::group(&results);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "嗯");
    }

    use super::*;

    fn r(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn punctuation_whitespace_and_case_are_not_differences() {
        assert_eq!(normalize("好的, 收到。"), normalize("好的收到"));
        assert_eq!(normalize("Hello World"), normalize("hello,world!"));
        assert_eq!(normalize("他来了"), normalize("她来了"));
        assert_eq!(normalize("它来了"), normalize("他来了"));
        assert_ne!(normalize("买"), normalize("卖"));
    }

    #[test]
    fn identical_results_merge_into_one_item_with_the_first_engines_wording() {
        let items = group(&r(&[
            ("doubao", "好的,收到。"),
            ("sensevoice", "好的 收到"),
            ("azure", "好的收到"),
        ]));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].engine_ids, ["doubao", "sensevoice", "azure"]);
        assert_eq!(items[0].text, "好的,收到。");
    }

    #[test]
    fn more_engines_saying_the_same_thing_sorts_first_and_ties_keep_engine_order() {
        let items = group(&r(&[
            ("doubao", "天汽很好"),
            ("xunfei", "天气很好"),
            ("sensevoice", "天气很好"),
        ]));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "天气很好");
        assert_eq!(items[0].engine_ids, ["xunfei", "sensevoice"]);
        let items = group(&r(&[("doubao", "甲"), ("xunfei", "乙")]));
        assert_eq!(items[0].text, "甲");
    }

    #[test]
    fn empty_results_are_ignored() {
        let items = group(&r(&[("doubao", "  "), ("sensevoice", "你好")]));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].engine_ids, ["sensevoice"]);
    }

    #[test]
    fn auto_pick_follows_the_configured_engine_order() {
        let order: Vec<String> = ["doubao", "xunfei", "sensevoice"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let items = group(&r(&[
            ("xunfei", "天气很好"),
            ("sensevoice", "天气很好"),
            ("doubao", "天汽很好"),
        ]));
        // 多数在第 0 项,但首选引擎 doubao 在第 1 项:自动选用 doubao 所在的项。
        assert_eq!(auto_index(&items, &order), 1);
        let only = group(&r(&[("sensevoice", "你好"), ("xunfei", "您好")]));
        assert_eq!(
            auto_index(&only, &order),
            1,
            "doubao 没有结果,取排序里最靠前的引擎 xunfei"
        );
    }

    #[test]
    fn one_changed_character_is_one_spot_and_one_char() {
        assert_eq!(diff("今天天气很好", "今天天汽很好"), (1, 1));
        assert_eq!(diff("今天天气很好", "今天天气很好"), (0, 0));
    }

    #[test]
    fn insertions_deletions_and_two_spots() {
        assert_eq!(diff("补上周报", "补上周报表"), (1, 1));
        assert_eq!(
            diff("完的周包补上番茄牛南顺便", "完的周报补上番茄牛腩顺便"),
            (2, 2)
        );
        let (chars, spots) = diff("甲乙丙丁", "戊己庚辛");
        assert_eq!((chars, spots), (4, 1));
    }

    #[test]
    fn differences_take_the_largest_gap_against_the_first_item() {
        let items = group(&r(&[
            ("a", "今天天气很好"),
            ("b", "今天天汽很好"),
            ("c", "明天天汽不好"),
        ]));
        let (chars, spots) = differences(&items);
        assert!(chars >= 2 && spots >= 2, "{chars} {spots}");
        assert_eq!(differences(&group(&r(&[("a", "你好")]))), (0, 0));
    }

    #[test]
    fn very_long_texts_do_not_blow_up() {
        let a = "字".repeat(MAX_DIFF_CHARS + 1);
        let b = "词".repeat(10);
        assert_eq!(diff(&a, &b), (MAX_DIFF_CHARS + 1, 1));
    }

    #[test]
    fn the_countdown_follows_the_log_curve_and_is_capped() {
        let ms = |d| wait_for(d).as_millis() as i64;
        assert_eq!(ms(0), 3000);
        assert_eq!(ms(1), 3000);
        assert!((ms(2) - 4400).abs() <= 1);
        assert!((ms(4) - 5800).abs() <= 1);
        assert!((ms(8) - 7200).abs() <= 1);
        assert_eq!(ms(32), 10000);
        assert_eq!(ms(1000), 10000);
    }
}
