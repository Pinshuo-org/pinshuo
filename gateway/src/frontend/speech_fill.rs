//! Which forks could be filled in for the person, replayed over the evaluation corpus (decision 0095): simple rules in shadow, and a
//! per-fork probability model next to them. The report is counts and shares, never text.
//! [`train`] fits the same model on the whole corpus for the card (the UI applies it in `view.rs`).
//!
//! Cards are replayed in the order they were confirmed. The engines' records are those of the earlier cards only, the model is fitted
//! on the oldest [`TRAIN_PERCENT`] of the cards, and every row of the report is measured on the rest.
//!
//! Forks are the slots of this side's alignment (`speech_align`) with the confirmed sentence aligned in as one more lane of no weight.
//! The card's own forks come from the helper's alignment and may be cut a little differently, and the corpus holds no voiceprint vote.

use std::fmt::Write as _;

use pinshuo_proto::client as pb;

use super::speech_align::{self, LaneText};
use super::speech_corpus::Sample;
use super::speech_history;
use super::speech_merge::{self, normalize, Item};

const TRAIN_PERCENT: usize = 70;
const SHARES: [f64; 3] = [0.7, 0.8, 0.9];
/// The engine the "one engine plus two others" rule is about.
const LEAD: &str = "doubao";
/// Fewer forks than this and no model is handed out: the card keeps its share rule.
const MIN_FORKS: usize = 500;
const EPOCHS: usize = 400;
const RATE: f64 = 0.5;
const L2: f64 = 1e-3;

/// One reading of a fork and the engines (indexes into the fork table's engine list) that gave it.
struct Reading {
    engines: Vec<usize>,
    /// Share of the weight of the engines that answered, as the card weighs them (decision 0092).
    share: f64,
    by_default: bool,
    empty: bool,
    right: bool,
}

/// A fork: readings by share, largest first.
struct Fork {
    card: usize,
    readings: Vec<Reading>,
}

/// The weight of decision 0092: the square of the smoothed share of places won.
fn weight_of((places, won): (u32, u32)) -> f64 {
    let rate = (won as f64 + 5.0) / (places as f64 + 10.0);
    rate * rate
}

/// All forks of `samples`, replayed in order, with the engine names their indexes refer to.
fn forks_of(samples: &[Sample]) -> (Vec<Fork>, Vec<String>) {
    let mut engines: Vec<String> = Vec::new();
    let mut records: Vec<(u32, u32)> = Vec::new();
    let mut forks = Vec::new();
    for (card, sample) in samples.iter().enumerate() {
        let lanes: Vec<(&str, &str)> = sample.lanes.iter().filter(|(_, t)| !normalize(t).is_empty()).map(|(w, t)| (w.as_str(), t.as_str())).collect();
        let ids: Vec<usize> = lanes
            .iter()
            .map(|(who, _)| {
                engines.iter().position(|e| e == who).unwrap_or_else(|| {
                    engines.push(who.to_string());
                    records.push((0, 0));
                    engines.len() - 1
                })
            })
            .collect();
        let weights: Vec<f64> = ids.iter().map(|&e| weight_of(records[e])).collect();
        let results: Vec<(String, String, u32)> = lanes.iter().map(|(w, t)| (w.to_string(), t.to_string(), 0)).collect();
        let items = speech_merge::group_scored(&results);
        // Spellings of one sound make one item but still a fork on the card.
        if lanes.iter().any(|(_, t)| normalize(t) != normalize(lanes[0].1)) {
            let order: Vec<String> = lanes.iter().map(|(w, _)| w.to_string()).collect();
            let auto = &items[speech_merge::auto_index_weighted(&items, &order, &weights)];
            let default_lane = lanes.iter().position(|(_, t)| normalize(t) == normalize(&auto.text));
            let mut input: Vec<LaneText> = lanes.iter().zip(&weights).map(|((_, text), &weight)| LaneText { text, weight }).collect();
            input.push(LaneText { text: &sample.text, weight: 0.0 });
            let truth_lane = lanes.len();
            let aligned = speech_align::align(&input);
            let total: f64 = weights.iter().sum();
            for slot in &aligned.slots {
                let spelled: Vec<String> = (0..=truth_lane).map(|l| normalize(&aligned.spelled(slot, l))).collect();
                let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
                for (lane, text) in spelled[..truth_lane].iter().enumerate() {
                    match groups.iter_mut().find(|g| g.0 == text) {
                        Some(g) => g.1.push(lane),
                        None => groups.push((text, vec![lane])),
                    }
                }
                // Only the confirmed sentence differed here: the card had no fork.
                if groups.len() < 2 {
                    continue;
                }
                let mut readings: Vec<Reading> = groups
                    .into_iter()
                    .map(|(text, members)| Reading {
                        share: members.iter().map(|&l| weights[l]).sum::<f64>() / total,
                        by_default: default_lane.is_some_and(|d| members.contains(&d)),
                        empty: text.is_empty(),
                        right: text == spelled[truth_lane],
                        engines: members.into_iter().map(|l| ids[l]).collect(),
                    })
                    .collect();
                readings.sort_by(|a, b| b.share.partial_cmp(&a.share).unwrap_or(std::cmp::Ordering::Equal).then(b.by_default.cmp(&a.by_default)));
                forks.push(Fork { card, readings });
            }
        }
        let scored: Vec<Item> = lanes.iter().map(|(w, t)| Item { engine_ids: vec![w.to_string()], text: t.to_string(), score: 0 }).collect();
        for score in speech_history::score(&sample.text, &scored) {
            if let Some(e) = engines.iter().position(|e| *e == score.engine_id) {
                records[e].0 += score.places;
                records[e].1 += score.won;
            }
        }
    }
    (forks, engines)
}

/// Features of one reading; `None` stands for "none of the readings is what will be confirmed".
fn features(reading: Option<&Reading>, fork: &Fork, engines: usize) -> Vec<f64> {
    let said: usize = fork.readings.iter().map(|r| r.engines.len()).sum();
    let many = fork.readings.len() as f64 / 4.0;
    let mut x = vec![0.0; 7 + engines];
    match reading {
        Some(r) => {
            x[0] = r.share;
            x[1] = r.engines.len() as f64 / said as f64;
            x[2] = f64::from(r.by_default);
            x[3] = f64::from(r.empty);
            x[4] = f64::from(r.engines.len() == 1);
            for &e in &r.engines {
                x[7 + e] = 1.0;
            }
        }
        None => {
            x[5] = 1.0;
            x[6] = many;
        }
    }
    x
}

/// Probabilities of the fork's readings, then of none of them.
fn odds(weights: &[f64], rows: &[Vec<f64>]) -> Vec<f64> {
    let scores: Vec<f64> = rows.iter().map(|x| x.iter().zip(weights).map(|(a, b)| a * b).sum()).collect();
    let top = scores.iter().cloned().fold(f64::MIN, f64::max);
    let exps: Vec<f64> = scores.iter().map(|s| (s - top).exp()).collect();
    let total: f64 = exps.iter().sum();
    exps.into_iter().map(|e| e / total).collect()
}

fn rows_of(fork: &Fork, engines: usize) -> Vec<Vec<f64>> {
    fork.readings.iter().map(|r| features(Some(r), fork, engines)).chain([features(None, fork, engines)]).collect()
}

/// A softmax over each fork's readings, fitted by plain gradient descent.
fn fit(forks: &[&Fork], engines: usize) -> Vec<f64> {
    let data: Vec<(Vec<Vec<f64>>, usize)> = forks
        .iter()
        .map(|f| (rows_of(f, engines), f.readings.iter().position(|r| r.right).unwrap_or(f.readings.len())))
        .collect();
    let mut weights = vec![0.0; 7 + engines];
    for _ in 0..EPOCHS {
        let mut step: Vec<f64> = weights.iter().map(|w| -L2 * w).collect();
        for (rows, right) in &data {
            for (i, (row, p)) in rows.iter().zip(odds(&weights, rows)).enumerate() {
                let miss = f64::from(i == *right) - p;
                for (s, x) in step.iter_mut().zip(row) {
                    *s += miss * x / data.len() as f64;
                }
            }
        }
        for (w, s) in weights.iter_mut().zip(step) {
            *w += RATE * s;
        }
    }
    weights
}

/// The model the card uses, from every fork of `samples`. Its weights are [`features`] in order, then one per engine.
pub(super) fn train(samples: &[Sample]) -> Option<pb::ForkModel> {
    let (forks, engines) = forks_of(samples);
    if forks.len() < MIN_FORKS {
        return None;
    }
    let mut weights = fit(&forks.iter().collect::<Vec<_>>(), engines.len());
    let biases = weights.split_off(7);
    Some(pb::ForkModel { weights, engine_bias: engines.into_iter().zip(biases).collect() })
}

/// (filled, right) of a rule over `forks`.
fn tally(forks: &[&Fork], rule: impl Fn(&Fork) -> Option<usize>) -> (usize, usize) {
    forks.iter().fold((0, 0), |(filled, right), f| match rule(f) {
        Some(i) => (filled + 1, right + usize::from(f.readings[i].right)),
        None => (filled, right),
    })
}

fn percent(part: usize, of: usize) -> String {
    if of == 0 {
        "—".to_string()
    } else {
        format!("{:.1}%", 100.0 * part as f64 / of as f64)
    }
}

/// The report, as text; empty when there are too few cards to split.
pub(crate) fn report(samples: &[Sample]) -> String {
    let (forks, engines) = forks_of(samples);
    let cut = samples.len() * TRAIN_PERCENT / 100;
    let train: Vec<&Fork> = forks.iter().filter(|f| f.card < cut).collect();
    let test: Vec<&Fork> = forks.iter().filter(|f| f.card >= cut).collect();
    if train.is_empty() || test.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let _ = writeln!(out, "filling forks in (shadow; {} forks on the newest {} cards, model fitted on {} forks before them):", test.len(), samples.len() - cut, train.len());
    let _ = writeln!(out, "  {:<44} {:>8} {:>8}", "rule", "filled", "right");
    let mut line = |name: &str, (filled, right): (usize, usize)| {
        let _ = writeln!(out, "  {name:<44} {:>8} {:>8}", percent(filled, test.len()), percent(right, filled));
    };
    line("always the heaviest reading", tally(&test, |_| Some(0)));
    let lead = engines.iter().position(|e| e == LEAD);
    line("doubao and two other engines agree", tally(&test, |f| f.readings.iter().position(|r| lead.is_some_and(|l| r.engines.contains(&l)) && r.engines.len() >= 3)));
    for share in SHARES {
        line(&format!("share at least {share}"), tally(&test, |f| (f.readings[0].share >= share - 1e-9).then_some(0)));
    }
    let shipped = tally(&test, |f| (f.readings[0].by_default && f.readings[0].share >= 0.8 - 1e-9).then_some(0));
    line("share at least 0.8 and the default (chained)", shipped);

    let weights = fit(&train, engines.len());
    // Each test fork's most probable reading, most confident first.
    let mut guesses: Vec<(f64, bool, bool)> = test
        .iter()
        .map(|f| {
            let p = odds(&weights, &rows_of(f, engines.len()));
            let best = (0..f.readings.len()).max_by(|&a, &b| p[a].total_cmp(&p[b])).unwrap_or(0);
            (p[best], f.readings[best].right, f.readings[best].by_default)
        })
        .collect();
    guesses.sort_by(|a, b| b.0.total_cmp(&a.0));
    let sure = |t: f64| guesses.iter().filter(|g| g.0 >= t).fold((0, 0), |(n, r), g| (n + 1, r + usize::from(g.1)));
    for t in [0.9, 0.95, 0.98] {
        line(&format!("model, probability at least {t}"), sure(t));
        let chained = guesses.iter().filter(|g| g.0 >= t && g.2).fold((0, 0), |(n, r), g| (n + 1, r + usize::from(g.1)));
        line(&format!("model, probability at least {t}, default only"), chained);
    }
    // The fair comparison with a rule: how much the model fills while staying at least as right as the rule is.
    if shipped.0 > 0 {
        let target = shipped.1 as f64 / shipped.0 as f64;
        let mut right = 0;
        let mut most = (0, 0);
        for (n, guess) in guesses.iter().enumerate() {
            right += usize::from(guess.1);
            if right as f64 >= target * (n + 1) as f64 {
                most = (n + 1, right);
            }
        }
        line("model, as right as the chained rule", most);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(a: &str, b: &str, c: &str, text: &str) -> Sample {
        Sample { lanes: vec![("doubao".into(), a.into()), ("b".into(), b.into()), ("c".into(), c.into())], text: text.into() }
    }

    #[test]
    fn forks_are_labelled_by_the_confirmed_sentence() {
        let (forks, engines) = forks_of(&[sample("今天天气很好", "今天天汽很好", "今天天气很好", "今天天气很好")]);
        assert_eq!(engines, ["doubao", "b", "c"]);
        assert_eq!(forks.len(), 1);
        let top = &forks[0].readings[0];
        assert!(top.right && top.by_default && top.engines == [0, 2]);
        assert!(!forks[0].readings[1].right);
    }

    #[test]
    fn a_change_only_the_person_made_is_not_a_fork() {
        let (forks, _) = forks_of(&[sample("我想要苹果", "我想要苹果", "我想要平果", "我想吃苹果")]);
        assert!(forks.iter().all(|f| f.readings.len() >= 2));
        assert_eq!(forks.len(), 1);
    }

    #[test]
    fn the_report_compares_rules_and_the_model_on_the_newest_cards_without_their_text() {
        // The second engine is right where the three part: the model can learn what the shares cannot.
        let samples: Vec<Sample> = (0..40).map(|_| sample("今天天汽很好", "今天天气很好", "今天天汽很好", "今天天气很好")).collect();
        let shown = report(&samples);
        assert!(shown.contains("on the newest 12 cards"), "{shown}");
        assert!(shown.contains("model, probability at least 0.9"), "{shown}");
        assert!(!shown.contains('天'), "{shown}");
        assert_eq!(report(&[]), "");
    }

    #[test]
    fn a_model_is_handed_out_only_with_enough_forks() {
        let card = sample("今天天汽很好", "今天天气很好", "今天天汽很好", "今天天气很好");
        assert!(train(&vec![card.clone(); MIN_FORKS - 1]).is_none());
        let model = train(&vec![card; MIN_FORKS]).expect("enough forks");
        assert_eq!(model.weights.len(), 7);
        assert!(model.engine_bias["b"] > model.engine_bias["c"], "the engine that is right counts for more");
    }
}
