//! Evaluation corpus for multi-engine speech: local, off by default, records only choice cards a person confirmed; plus offline replay (decision 0032).
//!
//! This is the **exception** to decision 0007 item 8 ("no recognized text in the record"), so the boundary is kept tight:
//! - **Off by default.** Recorded only when the config `gateway.speech_corpus` sets a file path; unset, `"off"` or an empty string records nothing.
//! - **Only segments a person confirmed**: the segment stopped on the choice card, was confirmed (`CONFIRM`) by a person, and was committed. Segments auto-picked after the countdown, cancelled, or with no choice card shown are not recorded,
//!   so "which one was chosen" in the corpus is a human judgment, not the system's own guess (decision 0007 item 7).
//! - **Only written to a local file**, with permission 0600 (readable and writable only by this user); never in logs, never sent out, never in the repository. The log shows only counts such as "one entry recorded".
//! - **To clear it, delete the file.** When the file exceeds [`MAX_BYTES`], the older half is dropped, so it does not grow without bound.
//! - A write failure logs only one line without content and does not affect speech.
//!
//! One choice card per line: `{"v":1,"t":<unix seconds>,"lanes":[{"who":"engine id","text":"this lane's text"}...],"chosen":["chosen engine id"],"text":"committed text"}`.
//! `lanes` are each engine's own raw results (one item per lane, in config order), so any new merging, alignment or voting algorithm can replay them
//! and compare the result with the person's choice at the time. The replay entry point is `pinshuo-gateway --eval-corpus <file>` ([`evaluate_file`]).

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pinshuo_proto::client as pb;
use serde_json::{json, Value};

use super::speech_align::{self, LaneText};
use super::speech_fill;
use super::speech_history;
use super::speech_merge::{self, normalize, Item};

const VERSION: u64 = 1;
/// If the file exceeds this size, the older half is dropped.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Recorder for the evaluation corpus. `path` None means disabled.
#[derive(Debug, Clone)]
pub(crate) struct SpeechCorpus {
    path: Option<PathBuf>,
    /// The fork model fitted on the file (decision 0095): fitted once per process, off the request path.
    fit: Arc<Once>,
    model: Arc<OnceLock<Option<pb::ForkModel>>>,
}

impl SpeechCorpus {
    /// `setting` is the config's `speech_corpus`: None, an empty string, or `"off"` all mean disabled.
    pub fn from_setting(setting: Option<&str>) -> Self {
        let path = setting.map(str::trim).filter(|s| !s.is_empty() && *s != "off").map(PathBuf::from);
        Self { path, fit: Arc::new(Once::new()), model: Arc::default() }
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    /// The fork model, once it is fitted. The first call starts fitting and returns None, as do all calls until it is done.
    pub fn fork_model(&self) -> Option<pb::ForkModel> {
        let path = self.path.clone()?;
        self.fit.call_once(|| {
            let cell = self.model.clone();
            std::thread::spawn(move || {
                let model = fs::read_to_string(path).ok().and_then(|text| speech_fill::train(&parse(&text).0));
                eprintln!("multi-engine speech: fork model {}", if model.is_some() { "fitted" } else { "not fitted" });
                let _ = cell.set(model);
            });
        });
        self.model.get().cloned().flatten()
    }

    /// Appends one person-confirmed choice card. `lanes` are each engine's own results, `chosen` is the chosen engine, and `text` is the committed text.
    /// Writes a file, so it must go inside `spawn_blocking`.
    pub fn append(&self, lanes: &[(String, String)], chosen: &[String], text: &str) {
        let Some(path) = &self.path else { return };
        match append_to(path, lanes, chosen, text, unix_now()) {
            Ok(()) => eprintln!("multi-engine speech: evaluation corpus gained 1 entry ({} lanes)", lanes.len()),
            Err(error) => eprintln!("multi-engine speech: failed to write evaluation corpus ({})", error.kind()),
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn append_to(path: &Path, lanes: &[(String, String)], chosen: &[String], text: &str, now: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let row = json!({
        "v": VERSION,
        "t": now,
        "lanes": lanes.iter().map(|(who, text)| json!({"who": who, "text": text})).collect::<Vec<_>>(),
        "chosen": chosen,
        "text": text,
    });
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        // The file may have been created another way first: tighten the permissions every time.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(format!("{row}\n").as_bytes())?;
    if file.metadata()?.len() > MAX_BYTES {
        halve(path)?;
    }
    Ok(())
}

/// Drops the older half of the lines, writes a temp file (also 0600), then renames it over the original.
fn halve(path: &Path) -> std::io::Result<()> {
    let text = fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let kept = lines[lines.len() / 2..].join("\n") + "\n";
    let tmp = path.with_extension("jsonl.tmp");
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&tmp)?.write_all(kept.as_bytes())?;
    fs::rename(tmp, path)
}

/// One entry in the corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sample {
    pub lanes: Vec<(String, String)>,
    pub text: String,
}

/// Reads the corpus. Lines that cannot be read, lines of another version, and lines with fewer than two lanes are skipped; returns (samples, number of skipped lines).
pub(crate) fn parse(text: &str) -> (Vec<Sample>, usize) {
    let (mut samples, mut skipped) = (Vec::new(), 0);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let sample = (|| {
            let row: Value = serde_json::from_str(line).ok()?;
            if row.get("v")?.as_u64()? != VERSION {
                return None;
            }
            let lanes: Vec<(String, String)> = row
                .get("lanes")?
                .as_array()?
                .iter()
                .filter_map(|l| Some((l.get("who")?.as_str()?.to_string(), l.get("text")?.as_str()?.to_string())))
                .collect();
            let text = row.get("text")?.as_str()?.to_string();
            (lanes.len() >= 2).then_some(Sample { lanes, text })
        })();
        match sample {
            Some(sample) => samples.push(sample),
            None => skipped += 1,
        }
    }
    (samples, skipped)
}

/// The old rule from decision 0007: entries that are identical after normalization count as one vote; the most votes wins, and ties go to the earliest lane. Used as the baseline when replaying.
fn baseline_pick(lanes: &[(String, String)]) -> Option<String> {
    let mut groups: Vec<(String, usize, &str)> = Vec::new();
    for (_, text) in lanes {
        let key = normalize(text);
        if key.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1 += 1,
            None => groups.push((key, 1, text)),
        }
    }
    let most = groups.iter().map(|g| g.1).max()?;
    groups.iter().find(|g| g.1 == most).map(|g| g.2.to_string())
}

/// An accumulator for a score.
#[derive(Debug, Default, Clone, Copy)]
struct Rate {
    hit: usize,
    of: usize,
}

impl Rate {
    fn add(&mut self, hit: bool) {
        self.of += 1;
        self.hit += hit as usize;
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.of == 0 {
            write!(f, "—")
        } else {
            write!(f, "{}/{} = {:.1}%", self.hit, self.of, 100.0 * self.hit as f64 / self.of as f64)
        }
    }
}

/// Replay result.
#[derive(Debug, Default)]
pub struct EvalReport {
    pub samples: usize,
    pub skipped: usize,
    baseline_top1: Rate,
    new_top1: Rate,
    weighted_top1: Rate,
    composite_match: Rate,
    /// Among samples where the new rule found no slot needing a person (decided by the system itself), the share the automatic choice got right. This is the most important safety metric.
    auto_resolved_correct: Rate,
    needs_human_baseline: Rate,
    needs_human_new: Rate,
    open_slots: usize,
    bits: f64,
    wait_baseline: f64,
    wait_new: f64,
    align_micros: Vec<u128>,
    /// Filling forks in, in shadow (decision 0095).
    fill: String,
}

impl fmt::Display for EvalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "samples: {} (skipped {} lines)", self.samples, self.skipped)?;
        if self.samples == 0 {
            return writeln!(f, "no samples to replay: first set gateway.speech_corpus in the config and use multi-engine speech for a while.");
        }
        let n = self.samples as f64;
        writeln!(f, "default choice matches the person's final pick (higher is better):")?;
        writeln!(f, "  old rule (only exact matches count as a vote; ties take the earlier lane in config)  {}", self.baseline_top1)?;
        writeln!(f, "  new rule (merges homophones; ties take the earlier lane in config)                 {}", self.new_top1)?;
        writeln!(f, "  new rule with engine weights (leave-one-out pick rate)                             {}", self.weighted_top1)?;
        writeln!(f, "composite result matches the person's final pick                                 {}", self.composite_match)?;
        writeln!(f, "needs a person to decide: old rule (no majority agreement) {}; new rule (open slots) {}", self.needs_human_baseline, self.needs_human_new)?;
        writeln!(f, "share of samples the new rule settled itself that it got right (should be close to 100%) {}", self.auto_resolved_correct)?;
        writeln!(f, "average open slots per sample {:.2}, uncertainty {:.2} bits", self.open_slots as f64 / n, self.bits / n)?;
        writeln!(f, "average countdown: old {:.2} s, new {:.2} s", self.wait_baseline / n, self.wait_new / n)?;
        if !self.align_micros.is_empty() {
            let mut sorted = self.align_micros.clone();
            sorted.sort_unstable();
            let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
            writeln!(f, "alignment time (us): median {}, p95 {}, max {}", at(0.5), at(0.95), sorted[sorted.len() - 1])?;
        }
        f.write_str(&self.fill)
    }
}

/// Replays all samples. Engine weights use leave-one-out: each sample's weight looks only at the picks in the other samples, and does not peek at its own answer.
pub(crate) fn evaluate(samples: &[Sample], skipped: usize) -> EvalReport {
    let mut report = EvalReport { samples: samples.len(), skipped, fill: speech_fill::report(samples), ..EvalReport::default() };
    // Each engine's (places, points), for leave-one-out, scored as the choice record scores a card.
    let mut totals: Vec<(String, u32, u32)> = Vec::new();
    let tally = |sample: &Sample| -> Vec<speech_history::EngineScore> {
        let items: Vec<Item> = sample.lanes.iter().filter(|(_, t)| !normalize(t).is_empty()).map(|(who, t)| Item { engine_ids: vec![who.clone()], text: t.clone(), score: 0 }).collect();
        speech_history::score(&sample.text, &items)
    };
    for sample in samples {
        for s in tally(sample) {
            match totals.iter_mut().find(|t| t.0 == s.engine_id) {
                Some(t) => {
                    t.1 += s.places;
                    t.2 += s.won;
                }
                None => totals.push((s.engine_id, s.places, s.won)),
            }
        }
    }
    for sample in samples {
        let chosen = normalize(&sample.text);
        let results: Vec<(String, String, u32)> = sample.lanes.iter().map(|(who, t)| (who.clone(), t.clone(), 0)).collect();
        let order: Vec<String> = sample.lanes.iter().map(|(who, _)| who.clone()).collect();
        let items = speech_merge::group_scored(&results);
        if items.is_empty() {
            continue;
        }
        report.baseline_top1.add(baseline_pick(&sample.lanes).is_some_and(|t| normalize(&t) == chosen));
        let pick = |weights: &[f64]| -> bool {
            let item: &Item = &items[speech_merge::auto_index_weighted(&items, &order, weights)];
            normalize(&item.text) == chosen
        };
        report.new_top1.add(pick(&[]));
        // Leave-one-out: subtract this sample's own contribution.
        let own = tally(sample);
        let record: Vec<pb::EngineRecord> = order
            .iter()
            .map(|id| {
                let (places, won) = totals.iter().find(|t| &t.0 == id).map(|t| (t.1, t.2)).unwrap_or((0, 0));
                let (own_places, own_won) = own.iter().filter(|s| &s.engine_id == id).fold((0, 0), |(p, w), s| (p + s.places, w + s.won));
                pb::EngineRecord { engine_id: id.clone(), places: places - own_places, won: won - own_won }
            })
            .collect();
        let weights = speech_align::weights_from_record(&order, &record);
        report.weighted_top1.add(pick(&weights));

        let started = Instant::now();
        let aligned = speech_align::align(
            &sample.lanes.iter().enumerate().map(|(i, (_, t))| LaneText { text: t, weight: weights[i] }).collect::<Vec<_>>(),
        );
        report.align_micros.push(started.elapsed().as_micros());
        if let Some(composite) = aligned.composite() {
            report.composite_match.add(normalize(&composite) == chosen);
        }
        let open = aligned.open_slots().len();
        report.open_slots += open;
        report.bits += aligned.uncertainty_bits();
        report.needs_human_new.add(open > 0);
        report.needs_human_baseline.add(items.len() > 1 && !speech_merge::has_majority(&items));
        if open == 0 {
            report.auto_resolved_correct.add(pick(&weights));
        }
        let (chars, _) = speech_merge::differences(&items);
        let old_wait = if speech_merge::has_majority(&items) { speech_merge::wait_for(chars).min(speech_merge::MAJORITY_WAIT) } else { speech_merge::wait_for(chars) };
        let new_wait = if aligned.slots.is_empty() { speech_merge::wait_for(chars) } else { speech_align::wait_for_bits(aligned.uncertainty_bits()) };
        report.wait_baseline += if items.len() > 1 { old_wait.as_secs_f64() } else { 0.0 };
        report.wait_new += if items.len() > 1 { new_wait.min(if speech_merge::has_majority(&items) { speech_merge::MAJORITY_WAIT } else { new_wait }).as_secs_f64() } else { 0.0 };
    }
    report
}

/// Reads the corpus file and replays it, for the command line (`pinshuo-gateway --eval-corpus <file>`).
pub fn evaluate_file(path: &Path) -> std::io::Result<EvalReport> {
    let text = fs::read_to_string(path)?;
    let (samples, skipped) = parse(&text);
    Ok(evaluate(&samples, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lanes(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn it_is_off_unless_a_path_is_configured() {
        assert!(!SpeechCorpus::from_setting(None).enabled());
        assert!(!SpeechCorpus::from_setting(Some("")).enabled());
        assert!(!SpeechCorpus::from_setting(Some("off")).enabled());
        assert!(SpeechCorpus::from_setting(Some("/tmp/x.jsonl")).enabled());
    }

    #[test]
    fn a_pick_is_written_privately_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("corpus.jsonl");
        let corpus = SpeechCorpus::from_setting(path.to_str());
        corpus.append(&lanes(&[("a", "今天天气很好"), ("b", "今天天空很好")]), &["a".to_string()], "今天天气很好");
        corpus.append(&lanes(&[("a", "甲"), ("b", "乙")]), &["b".to_string()], "乙");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let (samples, skipped) = parse(&fs::read_to_string(&path).unwrap());
        assert_eq!((samples.len(), skipped), (2, 0));
        assert_eq!(samples[0].text, "今天天气很好");
        assert_eq!(samples[1].lanes[1], ("b".to_string(), "乙".to_string()));
    }

    #[test]
    fn a_loose_existing_file_is_tightened() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("corpus.jsonl");
            fs::write(&path, "").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            SpeechCorpus::from_setting(path.to_str()).append(&lanes(&[("a", "x"), ("b", "y")]), &[], "x");
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_disabled_corpus_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corpus.jsonl");
        SpeechCorpus::from_setting(Some("off")).append(&lanes(&[("a", "x"), ("b", "y")]), &[], "x");
        assert!(!path.exists());
    }

    #[test]
    fn a_big_file_loses_its_older_half() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corpus.jsonl");
        let filler = "字".repeat(4000);
        for i in 0..1200 {
            append_to(&path, &lanes(&[("a", &filler), ("b", "乙")]), &["a".to_string()], &format!("{i}"), 1).unwrap();
        }
        let size = fs::metadata(&path).unwrap().len();
        assert!(size <= MAX_BYTES + 20_000, "{size}");
        let (samples, _) = parse(&fs::read_to_string(&path).unwrap());
        assert_eq!(samples.last().unwrap().text, "1199", "keep the newer ones");
    }

    #[test]
    fn broken_and_foreign_lines_are_skipped() {
        let text = "{\"v\":1,\"lanes\":[{\"who\":\"a\",\"text\":\"甲\"},{\"who\":\"b\",\"text\":\"乙\"}],\"chosen\":[\"a\"],\"text\":\"甲\"}\nnot json\n{\"v\":2}\n{\"v\":1,\"lanes\":[{\"who\":\"a\",\"text\":\"甲\"}],\"text\":\"甲\"}\n";
        let (samples, skipped) = parse(text);
        assert_eq!((samples.len(), skipped), (1, 3));
    }

    #[test]
    fn replay_scores_the_new_rules_against_the_humans_choices() {
        // Three of the five lanes write "再", one writes "在", and one has a different pronunciation; the person picked "再".
        let s = |items: &[(&str, &str)], text: &str| Sample { lanes: lanes(items), text: text.to_string() };
        let samples = vec![
            s(&[("a", "我在这里"), ("b", "我再这里"), ("c", "我再这里"), ("d", "我再这里"), ("e", "我山这里")], "我再这里"),
            s(&[("a", "今天天空很好"), ("b", "今天天气很好")], "今天天气很好"),
            s(&[("a", "你好世界"), ("b", "你好世界")], "你好世界"),
        ];
        let report = evaluate(&samples, 0);
        assert_eq!(report.samples, 3);
        assert_eq!(report.new_top1.of, 3);
        assert_eq!(report.new_top1.hit, 2, "second sample: two lanes tie, the default takes the earlier a, but the person picked b");
        assert_eq!(report.baseline_top1.hit, 2);
        assert_eq!(report.composite_match.of, 2, "the all-identical sample has no composite result");
        assert_eq!(report.composite_match.hit, 2);
        assert!(report.align_micros.len() == 3);
        let shown = report.to_string();
        assert!(shown.contains("samples: 3"), "{shown}");
    }

    #[test]
    fn replay_of_nothing_says_how_to_start() {
        assert!(evaluate(&[], 0).to_string().contains("gateway.speech_corpus"));
    }
}
