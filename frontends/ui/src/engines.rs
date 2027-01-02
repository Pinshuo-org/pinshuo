//! Display names and colors of input methods and engines.
//!
//! Lookup table of display names for known engines (names taken from Taijie IME and the Pinshuo backends); other identifiers are shown as-is.
//! Every non-empty engine identifier takes its color from the 20-color preset palette via a deterministic hash, so colors are fixed and distinguishable from the start;
//! an empty identifier uses neutral gray.

pub const NEUTRAL: &str = "#9aa0a8";

/// Preset 20-color palette: picked in OKLCH space in 18° steps and arranged with a coprime stride,
/// balancing contrast on the dark voice panel (#17191d plus the overlay tint, contrast >= 5.0) and on the light candidate card (contrast >= 3.0 after darkening).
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
    ("azurelive", "Azure Live"),
    ("qwen", "Qwen3"),
    ("funasr", "Fun-ASR"),
    ("sogou", "搜狗"),
    ("apple", "苹果"),
    ("wanxiang", "万象"),
    ("qqpinyin", "QQ拼音"),
    ("baidu", "百度"),
    ("wetype", "微信"),
];

/// Engines whose hashed color another known engine already has get one set here (changing the hash would recolor every engine).
const COLOR_OVERRIDES: &[(&str, &str)] = &[("azurelive", "#ff7f4b")];

/// Deterministically hashes an input method or engine identifier to a fixed color in the 20-color preset palette; an empty identifier returns neutral gray.
pub fn color_for(id: &str) -> &'static str {
    if id.is_empty() {
        return NEUTRAL;
    }
    if let Some((_, color)) = COLOR_OVERRIDES.iter().find(|(known, _)| *known == id) {
        return color;
    }
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325 ^ 45657;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for &b in id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    // SplitMix64 finalizer mix, to scatter short strings and names with similar prefixes
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    PALETTE[(h as usize) % PALETTE.len()]
}

/// (display name, color `#rrggbb`).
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
            ("azurelive", "Azure Live"),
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
            assert!(PALETTE.contains(&color), "{id}: {color} should be in the preset 20 colors");
            assert_eq!(describe(id).1, color, "{id} color should be stable across calls");
            assert!(seen.insert(color), "{id} collides with another known engine's color: {color}");
        }
    }

    #[test]
    fn unknown_non_empty_engines_hash_into_palette_deterministically() {
        let custom = ["qingjian", "libime", "wusong", "baishuang", "rime", "newengine"];
        let mut seen = HashSet::new();
        for id in custom {
            let (name, color) = describe(id);
            assert_eq!(name, id);
            assert!(PALETTE.contains(&color), "{id}: {color} should be in the preset 20 colors");
            assert_ne!(color, NEUTRAL);
            assert_eq!(describe(id).1, color, "{id} hash result should be stable");
            seen.insert(color);
        }
        assert!(seen.len() >= 5, "different names should spread across different colors");
    }

    #[test]
    fn empty_engine_id_uses_neutral_grey() {
        assert_eq!(describe(""), ("", NEUTRAL));
    }
}
