//! 多引擎语音的评测语料:本机、默认关闭,只记人确认过的选择卡;以及离线重放(决策 0032)。
//!
//! 这是决策 0007 第 8 条"记录里没有识别出的文字"的**例外**,所以边界卡得很死:
//! - **默认关闭。** 只有配置 `gateway.speech_corpus` 写了文件路径才记;不写、写 `"off"`、写空串都不记。
//! - **只记人确认过的段**:停在选择卡上、被人 `CONFIRM`、并上屏。倒计时自动选用、取消、没有出现选择卡的段都不记,
//!   所以语料里的"选了哪个"是人的判断,不是系统自己的猜测(决策 0007 第 7 条)。
//! - **只写本机文件**,权限 0600(只有本用户可读写),不进日志、不进外发出口、不进仓库。日志里只有"记了一条"这样的计数。
//! - **想清空就删文件**。文件超过 [`MAX_BYTES`] 时丢掉较早的一半,不会无限增长。
//! - 写失败只记一句不含内容的日志,不影响语音。
//!
//! 一行一次选择卡:`{"v":1,"t":<unix 秒>,"lanes":[{"who":"引擎 id","text":"这一路的文字"}...],"chosen":["被选中的引擎 id"],"text":"上屏的文字"}`。
//! `lanes` 是各引擎自己的原始结果(一路一项,按配置顺序),所以任何新的合并、对齐、投票算法都可以拿它重放,
//! 与人当时的选择比较。重放入口是 `pinshuo-gateway --eval-corpus <文件>`([`evaluate_file`])。

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pinshuo_proto::client as pb;
use serde_json::{json, Value};

use super::speech_align::{self, LaneText};
use super::speech_merge::{self, normalize, Item};

const VERSION: u64 = 1;
/// 文件超过这么大就丢掉较早的一半。
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// 评测语料的记录器。`path` 为 None 表示关闭。
#[derive(Debug, Clone)]
pub(crate) struct SpeechCorpus {
    path: Option<PathBuf>,
}

impl SpeechCorpus {
    /// `setting` 是配置里的 `speech_corpus`:None、空串、`"off"` 都是关闭。
    pub fn from_setting(setting: Option<&str>) -> Self {
        let path = setting.map(str::trim).filter(|s| !s.is_empty() && *s != "off").map(PathBuf::from);
        Self { path }
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    /// 追加一次被人确认的选择卡。`lanes` 是各引擎自己的结果,`chosen` 是被选中的引擎,`text` 是上屏的文字。
    /// 会写文件,要放进 `spawn_blocking`。
    pub fn append(&self, lanes: &[(String, String)], chosen: &[String], text: &str) {
        let Some(path) = &self.path else { return };
        match append_to(path, lanes, chosen, text, unix_now()) {
            Ok(()) => eprintln!("多引擎语音:评测语料多了 1 条({} 路)", lanes.len()),
            Err(error) => eprintln!("多引擎语音:评测语料写入失败({})", error.kind()),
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
        // 文件可能是别的方式先建好的:每次都收紧权限。
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(format!("{row}\n").as_bytes())?;
    if file.metadata()?.len() > MAX_BYTES {
        halve(path)?;
    }
    Ok(())
}

/// 丢掉较早的一半行,写临时文件(同样 0600)再换名。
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

/// 语料里的一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sample {
    pub lanes: Vec<(String, String)>,
    pub text: String,
}

/// 读语料。读不了的行、别的版本的行、少于两路的行跳过,返回 (样本, 跳过的行数)。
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

/// 决策 0007 的老规则:归一后完全相同的算一项,票数最多的赢,票数相同取最靠前的一路。重放时当基线。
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

/// 放一个分数的累加器。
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

/// 重放结果。
#[derive(Debug, Default)]
pub struct EvalReport {
    pub samples: usize,
    pub skipped: usize,
    baseline_top1: Rate,
    new_top1: Rate,
    weighted_top1: Rate,
    composite_match: Rate,
    /// 新规则判定"没有要人定的槽位"(系统自己定下)的样本里,自动选对的比例:这是最要紧的安全指标。
    auto_resolved_correct: Rate,
    needs_human_baseline: Rate,
    needs_human_new: Rate,
    open_slots: usize,
    bits: f64,
    wait_baseline: f64,
    wait_new: f64,
    align_micros: Vec<u128>,
}

impl fmt::Display for EvalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "样本 {} 条(跳过 {} 行)", self.samples, self.skipped)?;
        if self.samples == 0 {
            return writeln!(f, "没有可重放的样本:先在配置里写 gateway.speech_corpus,用一阵多引擎语音。");
        }
        let n = self.samples as f64;
        writeln!(f, "默认选项和人最后选的一致(越高越好):")?;
        writeln!(f, "  老规则(完全相同才算一票,平票取配置靠前的)  {}", self.baseline_top1)?;
        writeln!(f, "  新规则(同音归并,平票取配置靠前的)          {}", self.new_top1)?;
        writeln!(f, "  新规则加引擎权重(留一法的选中率)            {}", self.weighted_top1)?;
        writeln!(f, "综合结果与人最后选的一致                         {}", self.composite_match)?;
        writeln!(f, "需要人来定:老规则(没有多数一致) {};新规则(有未定槽位) {}", self.needs_human_baseline, self.needs_human_new)?;
        writeln!(f, "新规则自己定下的样本里,自动选对的比例(要接近 100%) {}", self.auto_resolved_correct)?;
        writeln!(f, "平均每条未定槽位 {:.2} 个,不确定度 {:.2} 比特", self.open_slots as f64 / n, self.bits / n)?;
        writeln!(f, "倒计时平均:老 {:.2} 秒,新 {:.2} 秒", self.wait_baseline / n, self.wait_new / n)?;
        if !self.align_micros.is_empty() {
            let mut sorted = self.align_micros.clone();
            sorted.sort_unstable();
            let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
            writeln!(f, "对齐耗时(微秒):中位 {},p95 {},最大 {}", at(0.5), at(0.95), sorted[sorted.len() - 1])?;
        }
        Ok(())
    }
}

/// 把样本重放一遍。引擎权重用留一法:每条样本的权重只看其余样本里的选中情况,不偷看自己的答案。
pub(crate) fn evaluate(samples: &[Sample], skipped: usize) -> EvalReport {
    let mut report = EvalReport { samples: samples.len(), skipped, ..EvalReport::default() };
    // 每个引擎的 (出现次数, 被选中次数),供留一法。"被选中"= 它的文字与上屏的文字归一后相同。
    let mut totals: Vec<(String, u32, u32)> = Vec::new();
    let tally = |sample: &Sample| -> Vec<(String, bool)> {
        sample.lanes.iter().filter(|(_, t)| !normalize(t).is_empty()).map(|(who, t)| (who.clone(), normalize(t) == normalize(&sample.text))).collect()
    };
    for sample in samples {
        for (who, won) in tally(sample) {
            match totals.iter_mut().find(|t| t.0 == who) {
                Some(t) => {
                    t.1 += 1;
                    t.2 += won as u32;
                }
                None => totals.push((who, 1, won as u32)),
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
        // 留一法:减掉这条样本自己的贡献。
        let own = tally(sample);
        let record: Vec<pb::EngineRecord> = order
            .iter()
            .map(|id| {
                let (picks, won) = totals.iter().find(|t| &t.0 == id).map(|t| (t.1, t.2)).unwrap_or((0, 0));
                let (own_picks, own_won) = own.iter().filter(|(who, _)| who == id).fold((0, 0), |(p, w), (_, won)| (p + 1, w + *won as u32));
                pb::EngineRecord { engine_id: id.clone(), picks: picks - own_picks, won: won - own_won }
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

/// 读语料文件并重放,供命令行用(`pinshuo-gateway --eval-corpus <文件>`)。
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
        assert_eq!(samples.last().unwrap().text, "1199", "较新的留着");
    }

    #[test]
    fn broken_and_foreign_lines_are_skipped() {
        let text = "{\"v\":1,\"lanes\":[{\"who\":\"a\",\"text\":\"甲\"},{\"who\":\"b\",\"text\":\"乙\"}],\"chosen\":[\"a\"],\"text\":\"甲\"}\nnot json\n{\"v\":2}\n{\"v\":1,\"lanes\":[{\"who\":\"a\",\"text\":\"甲\"}],\"text\":\"甲\"}\n";
        let (samples, skipped) = parse(text);
        assert_eq!((samples.len(), skipped), (1, 3));
    }

    #[test]
    fn replay_scores_the_new_rules_against_the_humans_choices() {
        // 五路里三路写"再",一路写"在",一路读音不同;人选了"再"。
        let s = |items: &[(&str, &str)], text: &str| Sample { lanes: lanes(items), text: text.to_string() };
        let samples = vec![
            s(&[("a", "我在这里"), ("b", "我再这里"), ("c", "我再这里"), ("d", "我再这里"), ("e", "我山这里")], "我再这里"),
            s(&[("a", "今天天空很好"), ("b", "今天天气很好")], "今天天气很好"),
            s(&[("a", "你好世界"), ("b", "你好世界")], "你好世界"),
        ];
        let report = evaluate(&samples, 0);
        assert_eq!(report.samples, 3);
        assert_eq!(report.new_top1.of, 3);
        assert_eq!(report.new_top1.hit, 2, "第二条两路平票,默认取靠前的 a,人选了 b");
        assert_eq!(report.baseline_top1.hit, 2);
        assert_eq!(report.composite_match.of, 2, "全相同的那条没有综合结果");
        assert_eq!(report.composite_match.hit, 2);
        assert!(report.align_micros.len() == 3);
        let shown = report.to_string();
        assert!(shown.contains("样本 3 条"), "{shown}");
    }

    #[test]
    fn replay_of_nothing_says_how_to_start() {
        assert!(evaluate(&[], 0).to_string().contains("gateway.speech_corpus"));
    }
}
