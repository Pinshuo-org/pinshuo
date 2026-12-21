//! Offline replay of the personal lexicon (decision 0037, task 6.1): a time-ordered record of word choices is run through the same fusion, personal signal and reranking as production,
//! and compares where the chosen word ranks under three orderings: first backend only, fusion without the lexicon, and fusion with the lexicon.
//!
//! Production code is reused unchanged: `pinyin_merge::merge`, `pinyin_multi::personal_view_with` (matching, self-learning scaling, injection),
//! `context::rerank_with` (top-position rule) and `Lexicon::consider_at` (learning gate). None of their rules are changed here.
//! Times in the record are simulated: the "now" of entry `i` is `start + i × gap_secs`, so decay follows the record's pace and does not depend on how long the replay takes.
//!
//! The record is the user's own word choices and is private: the replay only prints hit rates to the terminal, does not log, and callers must not commit the record to the repository.

use std::time::Instant;

use crate::config::GatewaySection;
use crate::lexicon::{Lexicon, Settings};

use super::context::rerank_with;
use super::pinyin::PAGE_SIZE;
use super::pinyin_merge::{FusionStrategy, LaneList};
use super::pinyin_multi::{personal_view_with, MERGED_PAGES};

/// One backend's answer for this input: candidate texts, and the number of pinyin letters each candidate consumes (same length as `texts`).
#[derive(Debug, Clone)]
pub struct ReplayLane {
    pub texts: Vec<String>,
    pub consumed: Vec<u32>,
}

/// One word choice from the record. `letters` is all the letters of the whole pre-edit, `consumed` is the number of letters the chosen candidate consumes (for a whole-buffer choice it equals the length of `letters`).
#[derive(Debug, Clone)]
pub struct ReplayEntry {
    pub letters: String,
    pub chosen: String,
    pub consumed: u32,
    /// Each backend's answer for this input, in priority order (the first backend is the anchor). Backends that gave no answer are left out.
    pub lanes: Vec<ReplayLane>,
}

/// Rank (from 0) of the chosen word under each of the three orderings; `None` if it is not in the first `MERGED_PAGES × page size` items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayRanks {
    pub alone: Option<usize>,
    pub off: Option<usize>,
    pub on: Option<usize>,
    /// How many times this word was chosen earlier in the record (that passed the learning gate); distinguishes "first time seen" from "repeat".
    pub seen_before: u32,
}

/// Replays in record order. `section` gives the lexicon parameters (capacity, half-life, top-position threshold, injection mode, ...), `learning` marks which backends self-learn,
/// `gap_secs` is the simulated interval between adjacent records.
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

        let mut merged = FusionStrategy::default().merge(&lists, total, limit);
        let off = rank_of(Box::new(merged.iter().map(|m| m.text.as_str())));

        let view = personal_view_with(&lexicon, lexicon.settings().inject, learning, &entry.letters, &mut merged, now);
        if view.is_some() {
            rerank_with(&mut merged, None, view.as_ref());
        }
        merged.truncate(limit);
        let on = rank_of(Box::new(merged.iter().map(|m| m.text.as_str())));

        let consumed = (entry.consumed as usize).min(entry.letters.len());
        let key = (entry.letters[..consumed].to_string(), entry.chosen.clone());
        let before = seen.get(&key).copied().unwrap_or(0);
        out.push(ReplayRanks { alone, off, on, seen_before: before });

        // The user picked it: learn (whether or not our ordering ranked it).
        if lexicon
            .consider_at(&entry.letters[..consumed], &entry.chosen, false, now, Instant::now())
            .is_some()
        {
            *seen.entry(key).or_insert(0) += 1;
        }
    }
    out
}
