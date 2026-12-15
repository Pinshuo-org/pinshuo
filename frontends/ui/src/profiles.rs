//! 拼音引擎的内置方案(Profile):一键把"拼音引擎"开关换成一组实验里比较过的组合(决策 0039)。
//!
//! 方案不是新的设置项:选一个方案就是把它的引擎列表写进 `pinyin-engines` 文件(同逐个开关写的是同一个文件),
//! 前端每个按键都重读,下一段拼音组合生效。当前列表和某个方案的引擎集合相同,面板就显示这个方案被选中,否则显示"自定义"。
//!
//! 数字抄自文档站仓库 `Pinshuo.Docs` 的 `experiments/fusion-eval/results/cost_subset.md` 和 `src/data/fusion-eval.ts` 的 `CHOICES`:
//! 公开语料 35000 条、10 个引擎上的**理想融合**(简单多数投票,所有引擎按时回答),延迟取自另一次单键测量(1620 键)。
//! 它们不是线上实测。实验重跑后两处一起改,并改 `tests` 里对数字的核对。
//!
//! 方案里的引擎在 Gateway 里没有登记(或还没起来)时照样可以选:Gateway 只用偏好与已登记后端的交集,交集为空或全连不上时
//! 忽略偏好、用全部可用的后端(`gateway/src/frontend/pinyin_multi.rs` 的 `choose_lanes`),所以输入不会因此失效。面板在方案卡片上写明缺哪几路。

use serde_json::{json, Value};

use crate::engines;

/// 线上并发问各引擎时,次要引擎超过这个毫秒数就退出本段组合(Gateway 的 `pinyin_lane_wait_ms`)。
pub const LATENCY_LIMIT_MS: f64 = 150.0;

/// 文档站的地址和方案说明页(中文在根路由,英文在 `en-US/`)。
const DOCS_SITE: &str = "https://pinshuo.hagicode.com";
const DOCS_PAGE: &str = "research/pinyin-profiles/";

/// 一个内置方案。
#[derive(Debug, PartialEq)]
pub struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    /// 一句话:适合什么情况。
    pub summary: &'static str,
    /// 引擎的后端 id,按显示顺序。
    pub engines: &'static [&'static str],
    /// 首选整句命中率(Top 1)、前三名加权分(Top 3 加权)、首页 5 项命中率(Top 5),单位是百分点。
    pub top1: f64,
    pub weighted: f64,
    pub top5: f64,
    /// 组合里最慢一路的单键 p99(毫秒)。
    pub p99_ms: f64,
    /// 经外部桥接(Wine、fcitx、Windows 输入法)的引擎个数。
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

/// 当前列表不是任何方案时,面板显示的值。
pub const CUSTOM: &str = "custom";

pub fn find(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id)
}

impl Profile {
    /// 要写进 `pinyin-engines` 的列表。
    pub fn engine_list(&self) -> Vec<String> {
        self.engines.iter().map(|s| s.to_string()).collect()
    }

    /// 方案里 `available`(Gateway 登记的拼音后端)没有的引擎,按方案里的顺序。
    pub fn missing(&self, available: &[String]) -> Vec<&'static str> {
        self.engines.iter().copied().filter(|id| !available.iter().any(|a| a == id)).collect()
    }

    /// 最慢一路是否超过线上的限时。
    pub fn over_limit(&self) -> bool {
        self.p99_ms > LATENCY_LIMIT_MS
    }
}

/// 列表(`pinyin-engines` 的内容)的引擎集合和哪个方案相同(不看顺序);都不相同是 None。
pub fn matching(list: &[String]) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.engines.len() == list.len() && p.engines.iter().all(|id| list.iter().any(|x| x == id)))
}

/// 方案里引擎的中文名。拼说的显示名表(`engines::describe`)里没有这几个开源引擎,这里补上,不改候选卡片上用的显示名。
fn engine_name(id: &str) -> String {
    match id {
        "rime-frost" => "白霜".into(),
        "rime-ice" => "雾凇".into(),
        "qingjian" => "青简".into(),
        "libime" => "libime".into(),
        other => engines::describe(other).0.to_owned(),
    }
}

/// 文档的两个地址(中文、英文),设置面板按系统语言选一个打开。
pub fn docs_urls() -> (String, String) {
    (format!("{DOCS_SITE}/{DOCS_PAGE}"), format!("{DOCS_SITE}/en-US/{DOCS_PAGE}"))
}

/// 给 QML 的方案卡片。`available` 是面板上拼音后端的列表,`known` 是它是否来自 Gateway
/// (没连上过 Gateway 时只是固定的几个常见后端,不能据此说某个引擎"缺"):
/// `status` 是 `missing`(缺引擎)、`ready`(都在)或 `unknown`(还没连上 Gateway,不知道)。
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
                    // 方案里的引擎 Gateway 一个都没有:偏好与已登记后端没有交集,Gateway 会忽略偏好、用全部可用的后端。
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
            assert!(PROFILES[i + 1..].iter().all(|q| q.id != p.id), "{} 重复", p.id);
            assert!(!p.engines.is_empty());
            for id in p.engines {
                // 能原样写进 `pinyin-engines`:只有字母、数字、`_`、`-`。
                assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'), "{id}");
            }
            let mut sorted = p.engines.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), p.engines.len(), "{} 里有重复的引擎", p.id);
        }
        assert!(find(RECOMMENDED).is_some());
    }

    #[test]
    fn every_profile_is_found_by_its_own_engine_list_and_by_no_other() {
        // 否则 `matching` 分不出选中的是哪一个。
        for p in &PROFILES {
            let same: Vec<_> = PROFILES.iter().filter(|q| matching(&q.engine_list()).map(|m| m.id) == Some(p.id)).collect();
            assert_eq!(same.len(), 1, "{} 的引擎集合和别的方案相同", p.id);
            assert_eq!(matching(&p.engine_list()), Some(p));
        }
    }

    #[test]
    fn matching_ignores_order_and_needs_the_same_set() {
        assert_eq!(matching(&ids(&["qqpinyin", "libime", "rime-frost"])).map(|p| p.id), Some("balanced"));
        assert_eq!(matching(&ids(&["wanxiang"])).map(|p| p.id), Some("single"));
        assert_eq!(matching(&ids(&["libime", "rime-frost"])), None, "少一路不算");
        assert_eq!(matching(&ids(&["rime-frost", "libime", "qqpinyin", "sogou"])), None, "多一路不算");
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

    /// 抄自 `cost_subset.md`(全样本)。改数字要和文档站一起改。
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
        assert_eq!(card("fast")["noneAvailable"], false, "libime 和白霜在,豆包不在");
        let bare = cards_json(&ids(&["sogou"]), true);
        assert!(bare.as_array().unwrap().iter().all(|c| c["noneAvailable"] == true && c["status"] == "missing"));
        assert_eq!(card("single")["status"], "ready");
        assert_eq!(card("balanced")["engines"][2]["missing"], true);
        assert_eq!(card("balanced")["engines"][0]["missing"], false);
        assert_eq!(card("quality")["overLimit"], true);
        assert_eq!(card("balanced")["recommended"], true);

        // 没连上过 Gateway:列表只是固定的常见后端,不能说缺。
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
