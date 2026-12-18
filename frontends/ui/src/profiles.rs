//! Built-in profiles of the pinyin engine: one click swaps the "pinyin engine" switches for a combination that was compared in an experiment (decision 0039).
//!
//! A profile is not a new setting: choosing one writes its engine list into the `pinyin-engines` file (the same file the per-engine switches write),
//! and the frontend rereads it on every key press, so the next pinyin composition uses it. If the current list has the same engine set as a profile, the panel shows that profile as selected; otherwise it shows "custom".
//!
//! The numbers are copied from the docs site repo `Pinshuo.Docs`: `experiments/fusion-eval/results/cost_subset.md` and `CHOICES` in `src/data/fusion-eval.ts`:
//! ideal fusion (simple majority vote, all engines answer in time) over 10 engines on 35000 public corpus entries; latency comes from a separate single-key measurement (1620 keys).
//! These are not live measurements. When the experiment is rerun, change both places together and update the numeric checks in `tests`.
//!
//! An engine in a profile that the Gateway has not registered (or that is not running yet) can still be chosen: the Gateway uses only the intersection of the preference and the registered backends. If the intersection is empty or none connect,
//! it ignores the preference and uses all available backends (`choose_lanes` in `gateway/src/frontend/pinyin_multi.rs`), so input does not break. The panel states on the profile card which lanes are missing.

use serde_json::{json, Value};

use crate::engines;

/// On the live path, when the engines are asked concurrently, secondary engines that exceed this many milliseconds drop out of this composition (the Gateway's `pinyin_lane_wait_ms`).
pub const LATENCY_LIMIT_MS: f64 = 150.0;

/// Address of the docs site and of the profile description page (Chinese at the root route, English under `en-US/`).
const DOCS_SITE: &str = "https://pinshuo.hagicode.com";
const DOCS_PAGE: &str = "research/pinyin-profiles/";

/// One built-in profile.
#[derive(Debug, PartialEq)]
pub struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    /// One sentence: when it suits.
    pub summary: &'static str,
    /// Engine backend ids, in display order.
    pub engines: &'static [&'static str],
    /// Top-1 whole-sentence hit rate, top-3 weighted score and top-5 first-page hit rate, in percentage points.
    pub top1: f64,
    pub weighted: f64,
    pub top5: f64,
    /// Single-key p99 (ms) of the slowest lane in the combination.
    pub p99_ms: f64,
    /// Number of engines bridged through an external path (Wine, fcitx, Windows IMEs).
    pub bridges: u8,
}

pub const RECOMMENDED: &str = "balanced";

pub const PROFILES: [Profile; 5] = [
    Profile {
        id: "balanced",
        name: "均衡",
        summary: "推荐。首选和前三名都好于十路全集，最慢一路只有 26 毫秒，只有 1 路经外部桥接。",
        engines: &["rime-frost", "libime", "qqpinyin"],
        top1: 54.9,
        weighted: 61.4,
        top5: 67.4,
        p99_ms: 26.0,
        bridges: 1,
    },
    Profile {
        id: "quality",
        name: "效果优先",
        summary: "各项指标最高，但万象的单键 p99 是 169 毫秒，超过 150 毫秒限时，线上会丢掉它的一部分键，实际效果低于这里的数字。",
        engines: &["wanxiang", "rime-frost", "libime", "qqpinyin"],
        top1: 56.4,
        weighted: 63.1,
        top5: 70.4,
        p99_ms: 169.3,
        bridges: 1,
    },
    Profile {
        id: "page",
        name: "首页优先",
        summary: "首页 5 项的命中率比均衡高 1.2 个点，首选和前三名略低，多两路本地引擎。",
        engines: &["rime-frost", "rime-ice", "qingjian", "libime", "qqpinyin"],
        top1: 53.6,
        weighted: 60.2,
        top5: 68.6,
        p99_ms: 26.0,
        bridges: 1,
    },
    Profile {
        id: "fast",
        name: "极速",
        summary: "只用最快的几路，最慢一路 p99 不到 12 毫秒，效果比十路全集低一些。",
        engines: &["doubao", "rime-frost", "rime-ice", "libime"],
        top1: 52.3,
        weighted: 57.9,
        top5: 64.0,
        p99_ms: 11.9,
        bridges: 1,
    },
    Profile {
        id: "single",
        name: "单引擎(对照)",
        summary: "只用万象，不做投票。首选不低，但前三名和首页明显不如多引擎投票；延迟同样超限。",
        engines: &["wanxiang"],
        top1: 54.1,
        weighted: 56.0,
        top5: 58.0,
        p99_ms: 169.3,
        bridges: 0,
    },
];

/// The value the panel shows when the current list is not any profile.
pub const CUSTOM: &str = "custom";

pub fn find(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id)
}

impl Profile {
    /// The list to write into `pinyin-engines`.
    pub fn engine_list(&self) -> Vec<String> {
        self.engines.iter().map(|s| s.to_string()).collect()
    }

    /// Engines of the profile that `available` (the pinyin backends registered with the Gateway) does not have, in profile order.
    pub fn missing(&self, available: &[String]) -> Vec<&'static str> {
        self.engines.iter().copied().filter(|id| !available.iter().any(|a| a == id)).collect()
    }

    /// Whether the slowest lane exceeds the online time limit.
    pub fn over_limit(&self) -> bool {
        self.p99_ms > LATENCY_LIMIT_MS
    }
}

/// Whether the engine set of the list (the content of `pinyin-engines`) is the same as a profile's (order ignored); None if none match.
pub fn matching(list: &[String]) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.engines.len() == list.len() && p.engines.iter().all(|id| list.iter().any(|x| x == id)))
}

/// Chinese display names of the engines in the profiles. The display-name table of Pinshuo (`engines::describe`) does not include these open-source engines, so they are added here; the display names used on candidate cards are not changed.
fn engine_name(id: &str) -> String {
    match id {
        "rime-frost" => "白霜".into(),
        "rime-ice" => "雾凇".into(),
        "qingjian" => "青简".into(),
        "libime" => "libime".into(),
        other => engines::describe(other).0.to_owned(),
    }
}

/// The two docs addresses (Chinese, English); the settings panel opens one of them depending on the system language.
pub fn docs_urls() -> (String, String) {
    (format!("{DOCS_SITE}/{DOCS_PAGE}"), format!("{DOCS_SITE}/en-US/{DOCS_PAGE}"))
}

/// Card for QML. `available` is the list of pinyin backends on the panel; `known` says whether it came from the Gateway
/// (if the Gateway has never been connected, it is just a fixed set of common backends, so no engine can be called "missing" from it):
/// `status` is `missing` (an engine is missing), `ready` (all present) or `unknown` (not connected to the Gateway yet, so unknown).
pub fn cards_json(available: &[String], known: bool) -> Value {
    Value::Array(
        PROFILES
            .iter()
            .map(|p| {
                let missing = if known { p.missing(available) } else { Vec::new() };
                let status = if !known {
                    "unknown"
                } else if missing.is_empty() {
                    "ready"
                } else {
                    "missing"
                };
                json!({
                    "id": p.id,
                    "name": p.name,
                    "summary": p.summary,
                    "recommended": p.id == RECOMMENDED,
                    "engines": p.engines.iter().map(|id| json!({
                        "id": id,
                        "name": engine_name(id),
                        "color": engines::describe(id).1,
                        "missing": missing.contains(id),
                    })).collect::<Vec<_>>(),
                    "top1": p.top1,
                    "weighted": p.weighted,
                    "top5": p.top5,
                    "p99": p.p99_ms,
                    "bridges": p.bridges,
                    "overLimit": p.over_limit(),
                    "status": status,
                    "missing": missing.iter().map(|id| engine_name(id)).collect::<Vec<_>>(),
                    // None of the profile's engines is registered with the Gateway: the preference has no intersection with the registered backends, so the Gateway ignores it and uses all available backends.
                    "noneAvailable": known && missing.len() == p.engines.len(),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn ids_are_unique_and_lists_are_valid_file_tokens() {
        for (i, p) in PROFILES.iter().enumerate() {
            assert!(PROFILES[i + 1..].iter().all(|q| q.id != p.id), "{} is duplicated", p.id);
            assert!(!p.engines.is_empty());
            for id in p.engines {
                // Must be writable verbatim into `pinyin-engines`: only letters, digits, `_` and `-`.
                assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'), "{id}");
            }
            let mut sorted = p.engines.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), p.engines.len(), "{} has duplicate engines", p.id);
        }
        assert!(find(RECOMMENDED).is_some());
    }

    #[test]
    fn every_profile_is_found_by_its_own_engine_list_and_by_no_other() {
        // Otherwise `matching` cannot tell which one is selected.
        for p in &PROFILES {
            let same: Vec<_> = PROFILES.iter().filter(|q| matching(&q.engine_list()).map(|m| m.id) == Some(p.id)).collect();
            assert_eq!(same.len(), 1, "{}'s engine set matches another profile", p.id);
            assert_eq!(matching(&p.engine_list()), Some(p));
        }
    }

    #[test]
    fn matching_ignores_order_and_needs_the_same_set() {
        assert_eq!(matching(&ids(&["qqpinyin", "libime", "rime-frost"])).map(|p| p.id), Some("balanced"));
        assert_eq!(matching(&ids(&["wanxiang"])).map(|p| p.id), Some("single"));
        assert_eq!(matching(&ids(&["libime", "rime-frost"])), None, "one fewer lane does not count");
        assert_eq!(matching(&ids(&["rime-frost", "libime", "qqpinyin", "sogou"])), None, "one extra lane does not count");
        assert_eq!(matching(&[]), None);
    }

    #[test]
    fn missing_lists_engines_the_gateway_does_not_have_in_profile_order() {
        let p = find("quality").unwrap();
        assert_eq!(p.missing(&ids(&["wanxiang", "libime"])), ["rime-frost", "qqpinyin"]);
        assert!(p.missing(&ids(&["qqpinyin", "libime", "rime-frost", "wanxiang", "sogou"])).is_empty());
    }

    #[test]
    fn only_wanxiang_profiles_run_over_the_gateway_time_limit() {
        for p in &PROFILES {
            assert_eq!(p.over_limit(), p.engines.contains(&"wanxiang"), "{}", p.id);
        }
    }

    /// Copied from `cost_subset.md` (full sample). Change the numbers together with the docs site.
    #[test]
    fn numbers_match_the_experiment_report() {
        let row = |id: &str| {
            let p = find(id).unwrap();
            (p.top1, p.weighted, p.top5, p.p99_ms, p.bridges)
        };
        assert_eq!(row("balanced"), (54.9, 61.4, 67.4, 26.0, 1));
        assert_eq!(row("quality"), (56.4, 63.1, 70.4, 169.3, 1));
        assert_eq!(row("page"), (53.6, 60.2, 68.6, 26.0, 1));
        assert_eq!(row("fast"), (52.3, 57.9, 64.0, 11.9, 1));
        assert_eq!(row("single"), (54.1, 56.0, 58.0, 169.3, 0));
    }

    #[test]
    fn cards_say_which_engines_are_missing_only_once_the_gateway_is_known() {
        let have = ids(&["rime-frost", "libime", "wanxiang"]);
        let cards = cards_json(&have, true);
        let card = |id: &str| cards.as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
        assert_eq!(card("balanced")["status"], "missing");
        assert_eq!(card("balanced")["missing"], json!(["QQ拼音"]));
        assert_eq!(card("balanced")["noneAvailable"], false);
        assert_eq!(card("fast")["noneAvailable"], false, "libime and rime-frost are present, doubao is not");
        let bare = cards_json(&ids(&["sogou"]), true);
        assert!(bare.as_array().unwrap().iter().all(|c| c["noneAvailable"] == true && c["status"] == "missing"));
        assert_eq!(card("single")["status"], "ready");
        assert_eq!(card("balanced")["engines"][2]["missing"], true);
        assert_eq!(card("balanced")["engines"][0]["missing"], false);
        assert_eq!(card("quality")["overLimit"], true);
        assert_eq!(card("balanced")["recommended"], true);

        // Never connected to the Gateway: the list is just fixed common backends, so nothing can be called missing.
        let guess = cards_json(&have, false);
        assert!(guess.as_array().unwrap().iter().all(|c| c["status"] == "unknown" && c["missing"] == json!([])));
    }

    #[test]
    fn docs_links_point_at_the_profiles_page_in_both_languages() {
        let (zh, en) = docs_urls();
        assert_eq!(zh, "https://pinshuo.hagicode.com/research/pinyin-profiles/");
        assert_eq!(en, "https://pinshuo.hagicode.com/en-US/research/pinyin-profiles/");
    }
}
