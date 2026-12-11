//! 多引擎语音的结果合并(纯函数,不碰网络和会话)。
//!
//! 规则(决策 0007,对应 taijie-ime 的多路语音):
//! - 比较前先归一:去掉空白和标点,字母转小写,"他/她/它"算同一个字,再转成无声调拼音(`speech_phonetic`),
//!   所以同音字(在/再)也能归并。读音相同、写法不同的几项,只有某种写法的引擎数严格多于其他写法时才并进它
//!   (决策 0032);平票(例如 北京/背景 一比一)不合并,让人看到差异。
//! - 各项按"说出这种文字的引擎数"从多到少排序;引擎数相同时,词表分高的在前(含术语的文字靠前,引擎自己说对
//!   术语比被词表改对的分更高,决策 0008);分数也相同就保持引擎顺序。只调整顺序,不改变自动选用的规则。
//! - 自动选用票数最多的那一项(决策 0027);票数最多的有几项并列(含只有两个引擎各一票)时,取其中配置里最靠前、
//!   且有结果的那个引擎所在的项,和决策 0007 原来的规则一致。
//! - 多数一致(最多的一项占全部有结果的引擎的六成以上、且严格多于第二项)时,倒计时缩到 1.5 秒封顶。
//! - 差异按归一后的字符做最长公共子序列,不在公共子序列里的连续一段算一处。
//! - 倒计时按差异字数在 3 到 10 秒之间浮动:1 个字 3 秒,每翻一倍加 1.4 秒,封顶 10 秒。
//!
//! 识别文字只在内存里处理,不写日志。

use std::time::Duration;

use super::speech_phonetic;

/// 一种结果,以及说出它的引擎(按引擎顺序)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub engine_ids: Vec<String>,
    /// 排在最前的那个引擎自己的写法;同音归并时是领先的那种写法里排在最前的引擎的原文。
    pub text: String,
    /// 这一项的词表分(成员里最高的),没有词表时为 0。
    pub score: u32,
}

/// 参与比较的文字太长时不做逐字比较(O(n·m)),直接按"全不同"算。
const MAX_DIFF_CHARS: usize = 2000;

/// 比较用的归一:一个字符归一成什么,被丢掉(标点、空白)时是 None。`normalize` 和对齐(`speech_align`)共用,
/// 两边对"同一个字"的看法必须一致。
pub(crate) fn normalize_char(c: char) -> Option<char> {
    if !c.is_alphanumeric() {
        return None;
    }
    let c = c.to_lowercase().next().unwrap_or(c);
    Some(match c {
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
}

/// 比较用的归一文字。
pub(crate) fn normalize(text: &str) -> String {
    text.chars().filter_map(normalize_char).collect()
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
    // 第一步:归一后完全相同的算一项(各引擎出现的先后顺序即下标)。
    struct Slot {
        key: String,
        sound: String,
        engines: Vec<(usize, String)>,
        text: String,
        score: u32,
    }
    let mut slots: Vec<Slot> = Vec::new();
    for (index, (engine, text, score)) in results.iter().enumerate() {
        // 只有标点或空白的结果(噪声常见)等于没听到,不参与。
        let key = normalize(text);
        if key.is_empty() {
            continue;
        }
        match slots.iter_mut().find(|slot| slot.key == key) {
            Some(slot) => {
                slot.engines.push((index, engine.clone()));
                slot.score = slot.score.max(*score);
            }
            None => slots.push(Slot {
                sound: speech_phonetic::sound_key(&key),
                key,
                engines: vec![(index, engine.clone())],
                text: text.clone(),
                score: *score,
            }),
        }
    }
    // 第二步:读音相同的几项,只有某种写法的引擎数严格多于其他写法时才并进它(北京/背景 这类同音不同义的词,
    // 一比一时人要看到差异,所以平票不合并;被并掉的少数写法仍在"上一次的各路原始结果"里)。
    let mut i = 0;
    while i < slots.len() {
        let same: Vec<usize> = (0..slots.len()).filter(|&j| slots[j].sound == slots[i].sound).collect();
        if same.len() > 1 && same[0] == i {
            let top = same.iter().copied().max_by(|&x, &y| {
                slots[x].engines.len().cmp(&slots[y].engines.len()).then(y.cmp(&x))
            });
            if let Some(top) = top {
                let strictly_ahead = same.iter().all(|&j| j == top || slots[j].engines.len() < slots[top].engines.len());
                if strictly_ahead {
                    let mut merged: Vec<(usize, String)> = Vec::new();
                    let mut score = 0;
                    for &j in &same {
                        merged.append(&mut slots[j].engines);
                        score = score.max(slots[j].score);
                    }
                    merged.sort_by_key(|(index, _)| *index);
                    slots[top].engines = merged;
                    slots[top].score = score;
                    // 被并掉的几项现在没有引擎,下面统一去掉。
                }
            }
        }
        i += 1;
    }
    let mut items: Vec<Item> = slots
        .into_iter()
        .filter(|slot| !slot.engines.is_empty())
        .map(|slot| Item {
            engine_ids: slot.engines.into_iter().map(|(_, id)| id).collect(),
            text: slot.text,
            score: slot.score,
        })
        .collect();
    // 稳定排序:引擎数多的在前;同数时词表分高的在前;再同就保持引擎顺序。
    items.sort_by(|a, b| {
        b.engine_ids
            .len()
            .cmp(&a.engine_ids.len())
            .then(b.score.cmp(&a.score))
    });
    items
}

/// 自动选用哪一项:票数最多的项;并列时先看票权(说它的引擎的选中率权重之和,见 `speech_align::weights_from_record`),
/// 还并列就取并列各项里配置顺序最靠前的引擎所在的项(决策 0027、0032)。票权只用来破平,不改变"票数最多"。
#[cfg(test)]
pub(crate) fn auto_index(items: &[Item], engine_order: &[String]) -> usize {
    auto_index_weighted(items, engine_order, &[])
}

/// 同 [`auto_index`],`weights` 与 `engine_order` 一一对应;长度不够或为空时缺的按 1 算。
pub(crate) fn auto_index_weighted(items: &[Item], engine_order: &[String], weights: &[f64]) -> usize {
    let most = items.iter().map(|item| item.engine_ids.len()).max().unwrap_or(0);
    let weight_of = |engine: &String| -> f64 {
        engine_order.iter().position(|e| e == engine).and_then(|i| weights.get(i)).copied().unwrap_or(1.0)
    };
    let item_weight = |item: &Item| -> f64 { item.engine_ids.iter().map(weight_of).sum() };
    let best = items
        .iter()
        .filter(|item| item.engine_ids.len() == most)
        .map(item_weight)
        .fold(f64::MIN, f64::max);
    engine_order
        .iter()
        .find_map(|engine| {
            items.iter().position(|item| {
                item.engine_ids.len() == most && item_weight(item) >= best - 1e-9 && item.engine_ids.contains(engine)
            })
        })
        .unwrap_or(0)
}

/// 多数一致:最多的一项至少占全部有结果的引擎的 60%,并且严格多于第二项。只有一项或没有结果时为假。
/// 界面辅助进程(`frontends/ui/src/view.rs` 的 `majority`)按同一条规则折叠选择卡,改这里要一起改。
pub(crate) fn has_majority(items: &[Item]) -> bool {
    let votes: Vec<usize> = items.iter().map(|item| item.engine_ids.len()).collect();
    let total: usize = votes.iter().sum();
    let mut sorted = votes;
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    match (sorted.first(), sorted.get(1)) {
        (Some(top), Some(second)) => top > second && top * 10 >= total * 6,
        _ => false,
    }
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

/// 多数一致时倒计时的上限:大多数引擎已经同意,不同意的人按方向键就会停住倒计时。
pub(crate) const MAJORITY_WAIT: Duration = Duration::from_millis(1500);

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
            ("doubao", "天空很好"),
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
    fn homophones_merge_only_into_a_strictly_leading_spelling() {
        // 三路说"再",一路说"在":读音相同,"再"领先,合成一项,引擎仍按顺序。
        let items = group(&r(&[
            ("a", "我在这里"),
            ("b", "我再这里"),
            ("c", "我再这里"),
            ("d", "我今天来"),
        ]));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].engine_ids, ["a", "b", "c"]);
        assert_eq!(items[0].text, "我再这里");
        // 一比一平票:同音不同义的词(北京/背景)不合并。
        let items = group(&r(&[("a", "北京欢迎你"), ("b", "背景欢迎你")]));
        assert_eq!(items.len(), 2);
        // 二比二也是平票。
        let items = group(&r(&[("a", "做饭"), ("b", "作饭"), ("c", "做饭"), ("d", "作饭")]));
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn near_sounds_do_not_merge() {
        // 知 / 资 只是近音,是真正的分歧,仍然是两项。
        assert_eq!(group(&r(&[("a", "我知道"), ("b", "我资道")])).len(), 2);
    }

    #[test]
    fn empty_results_are_ignored() {
        let items = group(&r(&[("doubao", "  "), ("sensevoice", "你好")]));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].engine_ids, ["sensevoice"]);
    }

    #[test]
    fn auto_pick_takes_the_plurality_and_breaks_ties_by_the_configured_order() {
        let order: Vec<String> = ["doubao", "xunfei", "sensevoice"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let items = group(&r(&[
            ("xunfei", "天气很好"),
            ("sensevoice", "天气很好"),
            ("doubao", "天空很好"),
        ]));
        // 两票对一票:首选引擎 doubao 在少数那一项,自动选用多数那一项(决策 0027)。
        assert_eq!(auto_index(&items, &order), 0);
        // 各一票:并列,取配置里最靠前的引擎 xunfei 所在的项(doubao 没有结果)。
        let tied = group(&r(&[("sensevoice", "你好"), ("xunfei", "您好")]));
        assert_eq!(
            auto_index(&tied, &order),
            1,
            "doubao 没有结果,并列时取排序里最靠前的引擎 xunfei"
        );
        // 并列的两项各两票,第三项一票,而首选引擎恰在一票那项:只在并列的两项里按顺序取。
        let order: Vec<String> = ["e", "a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        let items = group(&r(&[
            ("a", "甲"),
            ("b", "乙"),
            ("c", "甲"),
            ("d", "乙"),
            ("e", "丙"),
        ]));
        assert_eq!(items[auto_index(&items, &order)].engine_ids, ["a", "c"]);
    }

    #[test]
    fn a_tie_goes_to_the_heavier_engines_and_then_to_the_configured_order() {
        let order: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        let items = group(&r(&[("a", "甲"), ("b", "乙"), ("c", "乙"), ("d", "甲")]));
        // 两项各两票:没有权重时取配置里最靠前的 a 所在的项。
        assert_eq!(items[auto_index_weighted(&items, &order, &[])].engine_ids, ["a", "d"]);
        // b、c 的选中率更高:同样两票,票权更大的一项赢。
        let w = [0.8, 1.2, 1.2, 0.8];
        assert_eq!(items[auto_index_weighted(&items, &order, &w)].engine_ids, ["b", "c"]);
        // 票权不能越过票数:三票对一票,哪怕那一票的引擎权重再大。
        let items = group(&r(&[("a", "甲"), ("b", "乙"), ("c", "乙"), ("d", "乙")]));
        assert_eq!(items[auto_index_weighted(&items, &order, &[9.0, 0.5, 0.5, 0.5])].engine_ids, ["b", "c", "d"]);
    }

    #[test]
    fn a_majority_needs_sixty_percent_and_to_beat_the_runner_up() {
        let m = |votes: &[&str]| {
            let results: Vec<(String, String)> = votes
                .iter()
                .enumerate()
                .map(|(i, text)| (format!("e{i}"), text.to_string()))
                .collect();
            has_majority(&group(&results))
        };
        assert!(m(&["甲", "甲", "甲", "乙", "丙"]), "3/5 = 60%");
        assert!(!m(&["甲", "甲", "乙", "乙", "丙"]), "2/5,且与第二项并列");
        assert!(m(&["甲", "甲", "乙"]), "2/3 是多数");
        assert!(!m(&["甲", "乙"]), "1/2 不是");
        assert!(!m(&["甲", "甲", "甲", "乙", "乙", "丙", "丁", "戊", "己", "庚"]), "3/10 不是");
        assert!(m(&["甲", "甲", "甲", "甲", "甲", "甲", "乙", "乙", "乙", "丙"]), "6/10");
        assert!(!m(&["甲", "甲", "甲", "甲", "乙", "乙", "乙", "丙", "丁", "戊"]), "4/10");
        assert!(!has_majority(&[]), "没有结果");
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
