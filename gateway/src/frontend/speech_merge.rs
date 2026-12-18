//! Merging of results from several speech engines (pure functions; no network or session access).
//!
//! Rules (decision 0007, matching taijie-ime's multi-lane speech):
//! - Normalize before comparing: drop whitespace and punctuation, lowercase letters, treat "他/她/它" as one character, then convert to toneless pinyin (`speech_phonetic`),
//!     so homophones (在/再) can also merge. Items that sound the same but are written differently merge into one only when one spelling is backed by strictly more engines than the others
//!     (decision 0032); a tie (for example 北京/背景 one to one) is not merged, so the person sees the difference.
//! - Items are sorted by "number of engines that said this text", most first; when the counts are equal, the higher vocabulary score comes first (terms written correctly rank higher, since an engine that gets a term right on its own
//!     scores above one corrected by the vocabulary, decision 0008); if the scores are also equal, engine order is kept. This only reorders; it does not change the auto-selection rule.
//! - Auto-selection picks the item with the most votes (decision 0027); when several items tie for the most votes (including two engines with one vote each), it picks the item of the engine that comes first in the configuration
//!     among those with results, matching decision 0007's original rule.
//! - Majority agreement (the top item has at least 60% of all engines with results, and strictly more than the second item): the countdown is capped at 1.5 seconds.
//! - Differences are computed as the longest common subsequence of the normalized characters; each contiguous run outside the common subsequence counts as one spot.
//! - The countdown ranges from 3 to 10 seconds by the number of differing characters: 3 seconds for 1 character, plus 1.4 seconds each time it doubles, capped at 10 seconds.
//!
//! Recognized text is handled only in memory and is not logged.

use std::time::Duration;

use super::speech_phonetic;

/// One kind of result, and the engines that said it (in engine order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub engine_ids: Vec<String>,
    /// The text as written by the top-ranked engine; when homophones are merged, the original text of the top-ranked engine among the leading spelling.
    pub text: String,
    /// The vocabulary score of this item (the highest among its members); 0 when there is no vocabulary.
    pub score: u32,
}

/// When the texts being compared are too long, skip the character-by-character comparison (O(n·m)) and count them as fully different.
const MAX_DIFF_CHARS: usize = 2000;

/// Normalization used for comparison: what each character becomes, or None when it is dropped (punctuation, whitespace). Shared by `normalize` and alignment (`speech_align`),
/// so both must agree on what counts as "the same character".
pub(crate) fn normalize_char(c: char) -> Option<char> {
    if !c.is_alphanumeric() {
        return None;
    }
    let c = c.to_lowercase().next().unwrap_or(c);
    Some(match c {
        '她' | '它' => '他',
        // Chinese numerals and Arabic digits are not different (三点 / 3点). Used for comparison only, on both sides alike; the committed original text is not affected.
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

/// Normalized text used for comparison.
pub(crate) fn normalize(text: &str) -> String {
    text.chars().filter_map(normalize_char).collect()
}

/// Group and merge each engine's results (engine id, text, already in engine order), then sort. Results that are empty after normalization (only punctuation, or no text) do not take part.
#[cfg(test)]
pub(crate) fn group(results: &[(String, String)]) -> Vec<Item> {
    let scored: Vec<(String, String, u32)> = results
        .iter()
        .map(|(engine, text)| (engine.clone(), text.clone(), 0))
        .collect();
    group_scored(&scored)
}

/// Same as [`group`], but each result carries a vocabulary score (see `vocabulary::Corrected::score`), used to sort when the engine counts are equal.
pub(crate) fn group_scored(results: &[(String, String, u32)]) -> Vec<Item> {
    // Step 1: results that are identical after normalization form one item (the order in which the engines appear is the index).
    struct Slot {
        key: String,
        sound: String,
        engines: Vec<(usize, String)>,
        text: String,
        score: u32,
    }
    let mut slots: Vec<Slot> = Vec::new();
    for (index, (engine, text, score)) in results.iter().enumerate() {
        // Results with only punctuation or whitespace (common as noise) count as not heard, and do not take part.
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
    // Step 2: several items with the same pronunciation are merged into one only when one spelling is backed by strictly more engines than the others (for same-sounding words with different meanings, such as 北京/背景,
    // a tie must show the person the difference, so ties are not merged; the minority spellings that were merged away are still in the "previous raw results of each lane").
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
                    // Items merged away now have no engine, and are removed below.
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
    // Stable sort: more engines first; with equal counts, the higher vocabulary score first; if still equal, keep engine order.
    items.sort_by(|a, b| {
        b.engine_ids
            .len()
            .cmp(&a.engine_ids.len())
            .then(b.score.cmp(&a.score))
    });
    items
}

/// Which item is selected automatically: the item with the most votes. On a tie, vote weight decides first (the sum of the selection-rate weights of the engines that said it, see `speech_align::weights_from_record`),
/// and if still tied, the item of the highest-ranked configured engine among the tied items (decisions 0027, 0032). Vote weight only breaks ties; it does not change "most votes".
#[cfg(test)]
pub(crate) fn auto_index(items: &[Item], engine_order: &[String]) -> usize {
    auto_index_weighted(items, engine_order, &[])
}

/// Same as [`auto_index`]; `weights` corresponds one-to-one with `engine_order`. If it is too short or empty, the missing ones count as 1.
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

/// Majority agreement: the top item has at least 60% of all engines with results, and strictly more than the second item. False when there is only one item or no results.
/// The UI helper process (`majority` in `frontends/ui/src/view.rs`) folds the choice cards by the same rule; change it here and there together.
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

/// The largest difference between item 0 and each of the others, as (characters, spots). (0, 0) when there is only one item.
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

/// Difference between two normalized texts: (number of differing characters, number of spots). The character count is the larger of the numbers of characters on each side that are not in the common subsequence.
pub(crate) fn diff(a: &str, b: &str) -> (usize, usize) {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a == b {
        return (0, 0);
    }
    if a.len() > MAX_DIFF_CHARS || b.len() > MAX_DIFF_CHARS {
        return (a.len().max(b.len()), 1);
    }
    // Longest-common-subsequence table.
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
    // Backtrack: count the contiguous runs not in the common subsequence on side a and on side b; the union of the two sides is the "spots".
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

/// Countdown length. A `differing_chars` of 0 counts as 1.
pub(crate) fn wait_for(differing_chars: usize) -> Duration {
    let d = differing_chars.max(1) as f64;
    let seconds = (3.0 + 1.4 * d.log2()).min(10.0);
    Duration::from_millis((seconds * 1000.0).round() as u64)
}

/// Upper limit of the countdown under majority agreement: most engines already agree, and whoever disagrees can press an arrow key to stop the countdown.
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
        assert_eq!(texts, vec!["丙", "丁", "乙", "甲"], "equal scores keep engine order");
        // Engine count still comes first: two engines saying the same thing rank above it, however low its score.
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
        // Three lanes say "再", one says "在": same pronunciation, "再" leads, so they merge into one item, and the engines stay in order.
        let items = group(&r(&[
            ("a", "我在这里"),
            ("b", "我再这里"),
            ("c", "我再这里"),
            ("d", "我今天来"),
        ]));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].engine_ids, ["a", "b", "c"]);
        assert_eq!(items[0].text, "我再这里");
        // Tie one to one: homophones with different meanings (北京/背景) are not merged.
        let items = group(&r(&[("a", "北京欢迎你"), ("b", "背景欢迎你")]));
        assert_eq!(items.len(), 2);
        // Two to two is also a tie.
        let items = group(&r(&[("a", "做饭"), ("b", "作饭"), ("c", "做饭"), ("d", "作饭")]));
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn near_sounds_do_not_merge() {
        // 知 / 资 are only near-sounding and a real disagreement, so they stay as two items.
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
        // Two votes to one: the preferred engine doubao is in the minority item, so the majority item is selected automatically (decision 0027).
        assert_eq!(auto_index(&items, &order), 0);
        // One vote each: a tie; take the item of the highest-ranked configured engine, xunfei (doubao has no result).
        let tied = group(&r(&[("sensevoice", "你好"), ("xunfei", "您好")]));
        assert_eq!(
            auto_index(&tied, &order),
            1,
            "doubao has no result; on a tie take the top-ranked engine, xunfei"
        );
        // The two tied items have two votes each and the third has one, with the preferred engine in the one-vote item: pick in order among only the two tied items.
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
        // Two items with two votes each: with no weights, take the item of the first configured engine, a.
        assert_eq!(items[auto_index_weighted(&items, &order, &[])].engine_ids, ["a", "d"]);
        // b and c have the higher selection rate: with the same two votes, the item with the larger vote weight wins.
        let w = [0.8, 1.2, 1.2, 0.8];
        assert_eq!(items[auto_index_weighted(&items, &order, &w)].engine_ids, ["b", "c"]);
        // Vote weight cannot override vote count: three votes to one, even if that one engine's weight is larger.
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
        assert!(!m(&["甲", "甲", "乙", "乙", "丙"]), "2/5, tied with the second item");
        assert!(m(&["甲", "甲", "乙"]), "2/3 is a majority");
        assert!(!m(&["甲", "乙"]), "1/2 is not");
        assert!(!m(&["甲", "甲", "甲", "乙", "乙", "丙", "丁", "戊", "己", "庚"]), "3/10 is not");
        assert!(m(&["甲", "甲", "甲", "甲", "甲", "甲", "乙", "乙", "乙", "丙"]), "6/10");
        assert!(!m(&["甲", "甲", "甲", "甲", "乙", "乙", "乙", "丙", "丁", "戊"]), "4/10");
        assert!(!has_majority(&[]), "no results");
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
