//! 输入法/引擎的显示名和颜色。
//!
//! 已知引擎的显示名查表（名称取自台阶输入法及拼说各后端），其余标识原样显示。
//! 每个非空引擎标识都通过确定性哈希从 20 色预设色板中取色，从而初始即自带固定且可区分的颜色；
//! 空标识使用中性灰。

pub const NEUTRAL: &str = "#9aa0a8";

/// 预设 20 色色板：在 OKLCH 空间按 18° 步进选取并用互质步长排布，
/// 兼顾深色语音面板（#17191d 及叠加底染上对比度 ≥ 5.0）与浅色候选卡片（压暗后对比度 ≥ 3.0）。
pub const PALETTE: [&str; 20] = [
    "#fb6e94",
    "#7ebf3b",
    "#68a5ff",
    "#ff716d",
    "#40c76b",
    "#8c9bff",
    "#ff7f4b",
    "#00c697",
    "#ab8eff",
    "#f58a00",
    "#00c3b5",
    "#c980f3",
    "#e19e00",
    "#00bfcd",
    "#e077d8",
    "#c9ab00",
    "#00bbe6",
    "#f171b8",
    "#acb700",
    "#0eafff",
];

const DISPLAY_NAMES: &[(&str, &str)] = &[
    ("doubao", "豆包"),
    ("xunfei", "讯飞"),
    ("sensevoice", "SenseVoice"),
    ("azure", "Azure"),
    ("qwen", "Qwen3"),
    ("funasr", "Fun-ASR"),
    ("sogou", "搜狗"),
    ("wanxiang", "万象"),
    ("qqpinyin", "QQ拼音"),
    ("baidu", "百度"),
    ("wetype", "微信"),
];

/// 根据输入法/引擎标识进行确定性哈希，映射到 20 色预设色板中的固定颜色；空标识返回中性灰。
pub fn color_for(id: &str) -> &'static str {
    if id.is_empty() {
        return NEUTRAL;
    }
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325 ^ 45657;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for &b in id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    // SplitMix64 终混，打散短串及前缀相近的名称
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    PALETTE[(h as usize) % PALETTE.len()]
}

/// (显示名, 颜色 `#rrggbb`)。
pub fn describe(id: &str) -> (&str, &'static str) {
    let name = match DISPLAY_NAMES.iter().find(|(known, _)| *known == id) {
        Some((_, name)) => *name,
        None => id,
    };
    (name, color_for(id))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn palette_has_twenty_distinct_hex_colors() {
        assert_eq!(PALETTE.len(), 20);
        let unique: HashSet<&str> = PALETTE.iter().copied().collect();
        assert_eq!(unique.len(), 20);
        for c in PALETTE {
            assert_eq!(c.len(), 7, "{c}");
            assert!(c.starts_with('#'), "{c}");
            assert!(c[1..].bytes().all(|b| b.is_ascii_hexdigit()), "{c}");
            assert_ne!(c, NEUTRAL);
        }
    }

    #[test]
    fn known_engines_have_their_names_and_deterministic_distinct_colors() {
        let cases = [
            ("doubao", "豆包"),
            ("xunfei", "讯飞"),
            ("sensevoice", "SenseVoice"),
            ("azure", "Azure"),
            ("qwen", "Qwen3"),
            ("funasr", "Fun-ASR"),
            ("sogou", "搜狗"),
            ("wanxiang", "万象"),
            ("qqpinyin", "QQ拼音"),
            ("baidu", "百度"),
            ("wetype", "微信"),
        ];
        let mut seen = HashSet::new();
        for (id, want_name) in cases {
            let (name, color) = describe(id);
            assert_eq!(name, want_name);
            assert!(PALETTE.contains(&color), "{id}: {color} 应在预设 20 色中");
            assert_eq!(describe(id).1, color, "{id} 每次哈希颜色应固定");
            assert!(seen.insert(color), "{id} 与其他已知引擎颜色冲突: {color}");
        }
    }

    #[test]
    fn unknown_non_empty_engines_hash_into_palette_deterministically() {
        let custom = ["qingjian", "libime", "wusong", "baishuang", "rime", "newengine"];
        let mut seen = HashSet::new();
        for id in custom {
            let (name, color) = describe(id);
            assert_eq!(name, id);
            assert!(PALETTE.contains(&color), "{id}: {color} 应在预设 20 色中");
            assert_ne!(color, NEUTRAL);
            assert_eq!(describe(id).1, color, "{id} 哈希结果应稳定");
            seen.insert(color);
        }
        assert!(seen.len() >= 5, "不同名称应分散到不同颜色");
    }

    #[test]
    fn empty_engine_id_uses_neutral_grey() {
        assert_eq!(describe(""), ("", NEUTRAL));
    }
}
