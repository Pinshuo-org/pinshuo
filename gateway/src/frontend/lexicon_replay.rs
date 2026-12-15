//! 个人词库的离线重放(决策 0037,任务 6.1):把一份按时间排好的选词记录,交给与生产相同的融合、个人信号和重排,
//! 比较三种排法里被选的词排第几:只用第一路后端、融合但不用词库、融合加词库。
//!
//! 生产代码的原样复用:`pinyin_merge::merge`、`pinyin_multi::personal_view_with`(匹配、自学习缩放、补入)、
//! `context::rerank_with`(首位规则)和 `Lexicon::consider_at`(学习门)。这里不改它们的任何规则。
//! 记录里的时间是模拟的:第 `i` 条的"现在"是 `start + i × gap_secs`,所以衰减按记录的节奏算,不依赖重放用了多久。
//!
//! 记录是用户自己的选词,属于隐私:重放只在终端打印命中率,不写日志,调用方不要把记录写进仓库。

use std::time::Instant;

use crate::config::GatewaySection;
use crate::lexicon::{Lexicon, Settings};

use super::context::rerank_with;
use super::pinyin::PAGE_SIZE;
use super::pinyin_merge::{merge, LaneList};
use super::pinyin_multi::{personal_view_with, MERGED_PAGES};

/// 一路后端对这条输入的回答:候选文字,和每个候选消耗的拼音字母数(与 `texts` 等长)。
#[derive(Debug, Clone)]
pub struct ReplayLane {
    pub texts: Vec<String>,
    pub consumed: Vec<u32>,
}

/// 记录里的一次选词。`letters` 是整段预编辑的字母,`consumed` 是被选的候选消耗的字母数(整段就是 `letters` 的长度)。
#[derive(Debug, Clone)]
pub struct ReplayEntry {
    pub letters: String,
    pub chosen: String,
    pub consumed: u32,
    /// 各后端对这条输入的回答,按优先级排(第一路是锚定后端)。没回答的路不放。
    pub lanes: Vec<ReplayLane>,
}

/// 被选的词在三种排法里的名次(从 0 起);不在前 `MERGED_PAGES × 页大小` 项里是 `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayRanks {
    pub alone: Option<usize>,
    pub off: Option<usize>,
    pub on: Option<usize>,
    /// 这个词之前在记录里被选过几次(学习门通过的),用来区分"第一次见"和"重复"。
    pub seen_before: u32,
}

/// 按记录的顺序重放。`section` 给词库参数(容量、半衰期、首位阈值、补入模式……),`learning` 标出各路是否自学习,
/// `gap_secs` 是相邻两条记录的模拟间隔。
pub fn replay_selections(
    section: &GatewaySection,
    learning: &[bool],
    entries: &[ReplayEntry],
    gap_secs: u64,
) -> Vec<ReplayRanks> {
    let lexicon = Lexicon::in_memory(Settings::from_config(section));
    let limit = MERGED_PAGES * PAGE_SIZE;
    let start = crate::lexicon::unix_now();
    let mut seen: std::collections::HashMap<(String, String), u32> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let now = start + i as u64 * gap_secs;
        let total = entry.letters.len() as u32;
        let lists: Vec<LaneList> = entry
            .lanes
            .iter()
            .enumerate()
            .map(|(lane, l)| LaneList {
                lane,
                weight: 1.0,
                texts: l.texts.clone(),
                consumed: l.consumed.clone(),
            })
            .collect();
        let rank_of = |mut texts: Box<dyn Iterator<Item = &str> + '_>| texts.position(|t| t == entry.chosen);

        let alone = entry
            .lanes
            .first()
            .and_then(|l| rank_of(Box::new(l.texts.iter().take(limit).map(String::as_str))));

        let mut merged = merge(&lists, total, limit);
        let off = rank_of(Box::new(merged.iter().map(|m| m.text.as_str())));

        let view = personal_view_with(&lexicon, learning, &entry.letters, &mut merged, now);
        if view.is_some() {
            rerank_with(&mut merged, None, view.as_ref());
        }
        merged.truncate(limit);
        let on = rank_of(Box::new(merged.iter().map(|m| m.text.as_str())));

        let consumed = (entry.consumed as usize).min(entry.letters.len());
        let key = (entry.letters[..consumed].to_string(), entry.chosen.clone());
        let before = seen.get(&key).copied().unwrap_or(0);
        out.push(ReplayRanks { alone, off, on, seen_before: before });

        // 用户选了它:学习(不管我们的排法有没有把它排出来)。
        if lexicon
            .consider_at(&entry.letters[..consumed], &entry.chosen, false, now, Instant::now())
            .is_some()
        {
            *seen.entry(key).or_insert(0) += 1;
        }
    }
    out
}
