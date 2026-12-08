//! 多引擎选择卡的人工选择记录(界面的"选中率 近 90 天"条)。
//!
//! 规则取自台阶输入法的 `speech_history.py`:一段语音只有在**停在选择卡上、被人用 SpeechChoose 确认、并且上屏**时才算一次。
//! 倒计时自动选用不算。那张卡上每个有最终文字的引擎多一次机会(`picks`);文字与上屏的文字相同的引擎算被选中(`won`)。
//!
//! 文件是 jsonl,每行一次被回答的选择卡,带版本号 `v`,与台阶的 `speech.jsonl` 同形:
//! `{"v":1,"t":<unix 秒>,"card":true,"how":"pick","end":"commit","engines":[{"who":"doubao","card":true,"out":"final","agree":true}]}`。
//! **只有次数和类别,没有任何识别出的文字。**
//!
//! 容错:文件不存在、行损坏、别的版本的行,读的时候一律跳过;写失败只在日志里记一句(不含内容),不影响语音流程。
//! 窗口 90 天:读的时候只数窗口内的行;追加时文件超过 [`COMPACT_BYTES`] 就把窗口外的行整理掉。
//!
//! 路径来自配置 `gateway.speech_history`;不写则是 `$XDG_DATA_HOME/pinshuo/speech-history.jsonl`(没有它再用
//! `$HOME/.local/share/pinshuo/...`);写 `"off"` 关闭记录(此时不读不写,界面不画这一条)。

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pinshuo_proto::client as pb;
use serde_json::{json, Value};

/// 统计窗口(天)。
pub(crate) const DAYS: u64 = 90;
const DAY_SECS: u64 = 86_400;
/// 追加时,文件超过这个大小就整理一次。
const COMPACT_BYTES: u64 = 256 * 1024;
const VERSION: u64 = 1;

/// 选择记录。`path` 为 None 表示关闭。
#[derive(Debug, Clone)]
pub(crate) struct SpeechHistory {
    path: Option<PathBuf>,
}

impl SpeechHistory {
    /// `setting` 是配置里的 `speech_history`:None 用默认位置,`"off"` 关闭,其余是文件路径。
    pub fn from_setting(setting: Option<&str>) -> Self {
        let path = match setting {
            Some("off") => None,
            Some(path) => Some(PathBuf::from(path)),
            None => default_path(),
        };
        Self { path }
    }

    /// 近 90 天每个引擎的记录,按 `engines` 的顺序一个引擎一项。关闭、没有文件、或窗口内一次都没有时返回空,
    /// 界面据此不画这一条。会读文件,调用方不要在异步上下文里直接调(用 `spawn_blocking`)。
    pub fn record(&self, engines: &[String]) -> Vec<pb::EngineRecord> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        record_from(path, engines, unix_now())
    }

    /// 追加一次被人回答的选择卡:`engines` 是卡上有最终文字的引擎,`agree` 为真表示它的文字就是上屏的文字。
    /// 失败只记一句不含内容的日志。会写文件,同样要放进 `spawn_blocking`。
    pub fn append_pick(&self, engines: &[(String, bool)]) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(error) = append_to(path, engines, unix_now()) {
            eprintln!("多引擎语音:选择记录写入失败({})", error.kind());
        }
    }
}

fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(base.join("pinshuo").join("speech-history.jsonl"))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 一行记录的内容:被人选过的卡才有值,否则 None。
fn picked_engines(line: &str, since: u64) -> Option<Vec<(String, bool)>> {
    if !line.contains("pick") {
        return None; // 大多数行不是被选过的卡,免得解析
    }
    let row: Value = serde_json::from_str(line).ok()?;
    let row = row.as_object()?;
    if row.get("v")?.as_u64()? != VERSION || row.get("t")?.as_u64()? < since {
        return None;
    }
    if row.get("card")?.as_bool()? != true
        || row.get("how")?.as_str()? != "pick"
        || row.get("end")?.as_str()? != "commit"
    {
        return None;
    }
    let mut out = Vec::new();
    for e in row.get("engines")?.as_array()? {
        let Some(e) = e.as_object() else { continue };
        let Some(who) = e.get("who").and_then(Value::as_str) else {
            continue;
        };
        if e.get("card").and_then(Value::as_bool) != Some(true)
            || e.get("out").and_then(Value::as_str) != Some("final")
        {
            continue;
        }
        let agree = e.get("agree").and_then(Value::as_bool).unwrap_or(false);
        out.push((who.to_string(), agree));
    }
    Some(out)
}

fn record_from(path: &Path, engines: &[String], now: u64) -> Vec<pb::EngineRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let since = now.saturating_sub(DAYS * DAY_SECS);
    let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for line in text.lines() {
        let Some(row) = picked_engines(line, since) else {
            continue;
        };
        for (who, agree) in row {
            let entry = counts.entry(who).or_default();
            entry.0 += 1;
            if agree {
                entry.1 += 1;
            }
        }
    }
    if !engines.iter().any(|id| counts.contains_key(id)) {
        return Vec::new();
    }
    engines
        .iter()
        .map(|id| {
            let (picks, won) = counts.get(id).copied().unwrap_or((0, 0));
            pb::EngineRecord {
                engine_id: id.clone(),
                picks,
                won,
            }
        })
        .collect()
}

fn append_to(path: &Path, engines: &[(String, bool)], now: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let row = json!({
        "v": VERSION,
        "t": now,
        "card": true,
        "how": "pick",
        "end": "commit",
        "engines": engines
            .iter()
            .map(|(who, agree)| json!({"who": who, "card": true, "out": "final", "agree": agree}))
            .collect::<Vec<_>>(),
    });
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    // 一行一次 write,追加是原子的,并发的两个 Gateway 也不会写串行。
    file.write_all(format!("{row}\n").as_bytes())?;
    if file.metadata()?.len() > COMPACT_BYTES {
        compact(path, now)?;
    }
    Ok(())
}

/// 把窗口之外和读不懂的行整理掉,写临时文件再换名。
fn compact(path: &Path, now: u64) -> std::io::Result<()> {
    let since = now.saturating_sub(DAYS * DAY_SECS);
    let text = fs::read_to_string(path)?;
    let mut kept = String::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("v").and_then(Value::as_u64) == Some(VERSION)
            && row.get("t").and_then(Value::as_u64).is_some_and(|t| t >= since)
        {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let tmp = path.with_extension("jsonl.tmp");
    fs::write(&tmp, kept)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn line(t: u64, how: &str, end: &str, engines: &[(&str, bool, &str, bool)]) -> String {
        let engines: Vec<Value> = engines
            .iter()
            .map(|(who, card, out, agree)| json!({"who": who, "card": card, "out": out, "agree": agree}))
            .collect();
        json!({"v": 1, "t": t, "card": true, "how": how, "end": end, "engines": engines}).to_string()
    }

    #[test]
    fn counts_picks_and_wins_over_the_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let old = now - 91 * DAY_SECS;
        let recent = now - 10 * DAY_SECS;
        let text = [
            line(recent, "pick", "commit", &[("a", true, "final", true), ("b", true, "final", false)]),
            line(recent, "pick", "commit", &[("a", true, "final", false), ("b", true, "final", true)]),
            line(recent, "pick", "commit", &[("a", true, "final", true), ("b", true, "final", false)]),
            // 窗口之外
            line(old, "pick", "commit", &[("a", true, "final", true)]),
            // 自动选用、没上屏、引擎不在卡上或没有最终文字:都不算
            line(recent, "auto", "commit", &[("a", true, "final", true)]),
            line(recent, "pick", "cancel", &[("a", true, "final", true)]),
            line(recent, "pick", "commit", &[("b", false, "final", true), ("a", true, "none", true)]),
        ]
        .join("\n");
        fs::write(&path, text + "\n").unwrap();
        let record = record_from(&path, &ids(&["a", "b", "c"]), now);
        let got: Vec<_> = record.iter().map(|r| (r.engine_id.as_str(), r.picks, r.won)).collect();
        assert_eq!(got, vec![("a", 3, 2), ("b", 3, 1), ("c", 0, 0)]);
    }

    #[test]
    fn damaged_other_version_and_missing_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let good = line(now - 5, "pick", "commit", &[("a", true, "final", true)]);
        let text = format!(
            "not json pick\n{{\"v\":2,\"t\":{t},\"card\":true,\"how\":\"pick\",\"end\":\"commit\",\"engines\":[{{\"who\":\"a\",\"card\":true,\"out\":\"final\",\"agree\":true}}]}}\n{{\"v\":1,\"how\":\"pick\"}}\n\n{good}\n{{\"v\":1,\"t\":{t}",
            t = now - 5
        );
        fs::write(&path, text).unwrap();
        let record = record_from(&path, &ids(&["a"]), now);
        assert_eq!((record[0].picks, record[0].won), (1, 1));
        assert!(record_from(&dir.path().join("none.jsonl"), &ids(&["a"]), now).is_empty());
    }

    #[test]
    fn no_history_for_the_configured_engines_gives_an_empty_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        fs::write(&path, line(100, "auto", "commit", &[("a", true, "final", true)]) + "\n").unwrap();
        assert!(record_from(&path, &ids(&["a", "b"]), 200).is_empty());
        // 记录里只有别的引擎:同样没有。
        fs::write(&path, line(100, "pick", "commit", &[("z", true, "final", true)]) + "\n").unwrap();
        assert!(record_from(&path, &ids(&["a", "b"]), 200).is_empty());
    }

    #[test]
    fn a_pick_is_written_without_any_text_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/h.jsonl");
        let now = unix_now();
        append_to(&path, &[("a".into(), true), ("b".into(), false)], now).unwrap();
        append_to(&path, &[("a".into(), false), ("b".into(), true)], now).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written.lines().count(), 2);
        assert!(!written.contains("text"), "记录里不能有文字字段:{written}");
        let record = record_from(&path, &ids(&["a", "b"]), now);
        assert_eq!((record[0].picks, record[0].won, record[1].won), (2, 1, 1));
    }

    #[test]
    fn compact_drops_old_and_unreadable_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let text = [
            line(now - 100 * DAY_SECS, "pick", "commit", &[("a", true, "final", true)]),
            "garbage".to_string(),
            line(now - DAY_SECS, "pick", "commit", &[("a", true, "final", true)]),
        ]
        .join("\n");
        fs::write(&path, text + "\n").unwrap();
        compact(&path, now).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
    }

    #[test]
    fn off_disables_both_reading_and_writing() {
        let history = SpeechHistory::from_setting(Some("off"));
        assert!(history.record(&ids(&["a"])).is_empty());
        history.append_pick(&[("a".into(), true)]); // 不 panic,也没有地方可写
    }
}
