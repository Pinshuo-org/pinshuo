//! Pinyin syllable table and local segmentation (decision 0046 / ADR 0046): splits a string of letters into syllables, and aligns the selected Chinese text with the letters, one character to one syllable.
//!
//! Pure logic, no I/O, does not depend on the input framework or backends. Segmentation is used only for **drawing blocks and locating** (which character was clicked, which letters to change); where candidates come from and which comes first
//! is still decided by the backend and the Gateway. The syllable table is the standard toneless pinyin syllables (`ü` written as `v`; both `lue` and `nue` spellings are accepted),
//! with a few extremely rare syllables that only cause wrong splits removed (`din`, `fiao`, `wong`).

use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

const SYLLABLES: &str = "\
    a ai an ang ao ba bai ban bang bao bei ben beng bi bian biang biao bie bin bing bo bong bu \
    ca cai can cang cao ce cei cen ceng cha chai chan chang chao che chen cheng chi chong chou \
    chu chua chuai chuan chuang chui chun chuo ci cong cou cu cuan cui cun cuo da dai dan dang \
    dao de dei den deng di dia dian diao die ding diu dong dou du duan dui dun duo e ei en eng \
    er fa fan fang fei fen feng fo fou fu ga gai gan gang gao ge gei gen geng gong gou gu gua \
    guai guan guang gui gun guo ha hai han hang hao he hei hen heng hong hou hu hua huai huan \
    huang hui hun huo ji jia jian jiang jiao jie jin jing jiong jiu ju juan jue jun ka kai kan \
    kang kao ke kei ken keng kong kou ku kua kuai kuan kuang kui kun kuo la lai lan lang lao le \
    lei len leng li lia lian liang liao lie lin ling liu lo long lou lu luan lue lun luo lv lve \
    ma mai man mang mao me mei men meng mi mian miao mie min ming miu mo mou mu na nai nan nang \
    nao ne nei nen neng ni nia nian niang niao nie nin ning niu nong nou nu nuan nue nun nuo nv \
    nve o ou pa pai pan pang pao pei pen peng pi pian piao pie pin ping po pou pu qi qia qian \
    qiang qiao qie qin qing qiong qiu qu quan que qun ran rang rao re ren reng ri rong rou ru \
    rua ruan rui run ruo sa sai san sang sao se sen seng sha shai shan shang shao she shei shen \
    sheng shi shou shu shua shuai shuan shuang shui shun shuo si song sou su suan sui sun suo ta \
    tai tan tang tao te tei teng ti tian tiao tie ting tong tou tu tuan tui tun tuo wa wai wan \
    wang wei wen weng wo wu xi xia xian xiang xiao xie xin xing xiong xiu xu xuan xue xun ya yan \
    yang yao ye yi yin ying yo yong you yu yuan yue yun za zai zan zang zao ze zei zen zeng zha \
    zhai zhan zhang zhao zhe zhei zhen zheng zhi zhong zhou zhu zhua zhuai zhuan zhuang zhui \
    zhun zhuo zi zong zou zu zuan zui zun zuo";

fn table() -> &'static HashSet<&'static str> {
    static TABLE: OnceLock<HashSet<&'static str>> = OnceLock::new();
    TABLE.get_or_init(|| SYLLABLES.split_whitespace().collect())
}

fn prefixes() -> &'static HashSet<&'static str> {
    static PREFIXES: OnceLock<HashSet<&'static str>> = OnceLock::new();
    PREFIXES.get_or_init(|| {
        let mut set = HashSet::new();
        for s in table() {
            for end in 1..=s.len() {
                set.insert(&s[..end]);
            }
        }
        set
    })
}

/// The longest syllable has 6 letters (`chuang`, `shuang`, `zhuang`).
const MAX_SYLLABLE: usize = 6;

pub fn is_syllable(s: &str) -> bool {
    table().contains(s)
}

/// `s` is a prefix of some syllable (including the complete syllable itself): the user is still typing this syllable.
pub fn is_syllable_prefix(s: &str) -> bool {
    prefixes().contains(s)
}

/// Segmentation result: byte ranges of the complete syllables (in order, back to back), plus an unfinished tail (possibly empty).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    pub syllables: Vec<Range<usize>>,
    /// The ending that is part of no complete syllable: a half-typed syllable (`sh`), or not pinyin at all. An empty range means none.
    pub tail: Range<usize>,
}

impl Split {
    pub fn tail_is_empty(&self) -> bool {
        self.tail.is_empty()
    }
}

fn all_lowercase(letters: &str) -> bool {
    letters.bytes().all(|b| b.is_ascii_lowercase())
}

/// Reachability table: `reach[pos][k]` is true if and only if, starting at `pos`, exactly `k` syllables reach the end of `letters`.
fn reach_table(letters: &str, max_k: usize) -> Vec<Vec<bool>> {
    let n = letters.len();
    let mut reach = vec![vec![false; max_k + 1]; n + 1];
    reach[n][0] = true;
    for pos in (0..n).rev() {
        for len in 1..=MAX_SYLLABLE.min(n - pos) {
            if !is_syllable(&letters[pos..pos + len]) {
                continue;
            }
            for k in 1..=max_k {
                if reach[pos + len][k - 1] {
                    reach[pos][k] = true;
                }
            }
        }
    }
    reach
}

/// Walks one path over the reachability table: at each step takes the longest syllable that still leads to the end (consistent with the common "longest first" habit of input methods).
/// The caller guarantees that `reach[0][k]` is true.
fn walk(letters: &str, reach: &[Vec<bool>], mut k: usize) -> Vec<Range<usize>> {
    let n = letters.len();
    let mut pos = 0;
    let mut out = Vec::with_capacity(k);
    while pos < n && k > 0 {
        let step = (1..=MAX_SYLLABLE.min(n - pos))
            .rev()
            .find(|&len| is_syllable(&letters[pos..pos + len]) && reach[pos + len][k - 1]);
        let Some(len) = step else { break };
        out.push(pos..pos + len);
        pos += len;
        k -= 1;
    }
    out
}

/// Splits into exactly `count` syllables; returns `None` if there is no such split. `letters` may only contain lowercase letters.
pub fn split_exact(letters: &str, count: usize) -> Option<Vec<Range<usize>>> {
    if count == 0 || letters.is_empty() || !all_lowercase(letters) {
        return None;
    }
    let reach = reach_table(letters, count);
    reach[0][count].then(|| walk(letters, &reach, count))
}

/// Best segmentation: when the whole string can be split into syllables, takes the split with the fewest syllables (`xian` is one syllable, not `xi an`), and the longest-first split when tied;
/// when the whole string cannot be split, the trailing 1 to 6 letters are treated as an unfinished syllable (the `sh` of `nihaosh`) and the rest is split as usual; if neither works, the whole string is the tail.
/// If the input contains characters outside a to z, the whole string is the tail.
pub fn split(letters: &str) -> Split {
    let n = letters.len();
    if n == 0 {
        return Split::default();
    }
    if !all_lowercase(letters) {
        return Split {
            syllables: Vec::new(),
            tail: 0..n,
        };
    }
    for tail_len in 0..=MAX_SYLLABLE.min(n) {
        let head = &letters[..n - tail_len];
        let tail = &letters[n - tail_len..];
        if tail_len > 0 && !is_syllable_prefix(tail) {
            continue;
        }
        if head.is_empty() {
            return Split {
                syllables: Vec::new(),
                tail: 0..n,
            };
        }
        let reach = reach_table(head, head.len());
        if let Some(k) = (1..=head.len()).find(|&k| reach[0][k]) {
            return Split {
                syllables: walk(head, &reach, k),
                tail: n - tail_len..n,
            };
        }
    }
    Split {
        syllables: Vec::new(),
        tail: 0..n,
    }
}

/// The text is non-empty and consists only of Chinese characters.
pub fn all_han(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_han)
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2a6df)
}

/// A Chinese character and its corresponding letters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Byte range within the candidate text (exactly one character).
    pub text: Range<usize>,
    /// Byte range within the letter string (exactly one syllable).
    pub letters: Range<usize>,
}

/// Aligns the selected candidate text with the letters: when `text` is all Chinese characters, N of them, and `letters` splits into exactly N syllables, one character corresponds to one syllable.
/// Otherwise (including punctuation, English, a longer word from prediction completion, erhua, or any case where the syllable count does not match) returns `None`, and the caller treats the segment as one block.
pub fn align(letters: &str, text: &str) -> Option<Vec<Chunk>> {
    let count = text.chars().count();
    if count == 0 || !text.chars().all(is_han) {
        return None;
    }
    let syllables = split_exact(letters, count)?;
    Some(
        text.char_indices()
            .zip(syllables)
            .map(|((start, c), letters)| Chunk {
                text: start..start + c.len_utf8(),
                letters,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces<'a>(letters: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
        ranges.iter().map(|r| &letters[r.clone()]).collect()
    }

    #[test]
    fn table_has_the_standard_syllables_and_not_junk() {
        assert!(table().len() > 400 && table().len() < 430);
        for s in [
            "a", "o", "e", "er", "zhuang", "lv", "lve", "nue", "yue", "ju", "qu", "xun", "biang",
        ] {
            assert!(is_syllable(s), "{s}");
        }
        for s in ["", "x", "zh", "ng", "xyz", "iu", "ve", "shuaang", "din"] {
            assert!(!is_syllable(s), "{s}");
        }
    }

    #[test]
    fn prefixes_include_initials_and_whole_syllables() {
        for s in ["s", "sh", "zh", "ch", "sha", "shua", "shuang", "xi"] {
            assert!(is_syllable_prefix(s), "{s}");
        }
        assert!(!is_syllable_prefix("shb"));
        assert!(!is_syllable_prefix("xyz"));
    }

    #[test]
    fn splits_a_plain_sentence() {
        let l = "nihaoshijie";
        let s = split(l);
        assert_eq!(pieces(l, &s.syllables), ["ni", "hao", "shi", "jie"]);
        assert!(s.tail_is_empty());
    }

    #[test]
    fn prefers_fewer_syllables_then_longest_first() {
        let l = "xian";
        assert_eq!(pieces(l, &split(l).syllables), ["xian"]);
        let l = "fangan"; // fang an and fan gan have the same count; the longest-first rule picks fang an
        assert_eq!(pieces(l, &split(l).syllables), ["fang", "an"]);
    }

    #[test]
    fn exact_count_picks_the_split_with_that_many_syllables() {
        let l = "xian";
        assert_eq!(pieces(l, &split_exact(l, 1).unwrap()), ["xian"]);
        assert_eq!(pieces(l, &split_exact(l, 2).unwrap()), ["xi", "an"]);
        assert!(split_exact(l, 3).is_none());
        let l = "fangan";
        assert_eq!(pieces(l, &split_exact(l, 2).unwrap()), ["fang", "an"]);
        assert!(split_exact("", 1).is_none());
        assert!(split_exact("ni", 0).is_none());
    }

    #[test]
    fn unfinished_last_syllable_is_a_tail() {
        let l = "nihaosh";
        let s = split(l);
        assert_eq!(pieces(l, &s.syllables), ["ni", "hao"]);
        assert_eq!(&l[s.tail.clone()], "sh");
        let l = "sh";
        let s = split(l);
        assert!(s.syllables.is_empty());
        assert_eq!(&l[s.tail], "sh");
    }

    #[test]
    fn non_pinyin_is_all_tail() {
        let s = split("qzx");
        assert!(s.syllables.is_empty());
        assert_eq!(s.tail, 0..3);
        let s = split("ni3");
        assert!(s.syllables.is_empty());
        assert_eq!(s.tail, 0..3);
        assert_eq!(split(""), Split::default());
    }

    #[test]
    fn ranges_are_contiguous_and_cover_the_letters() {
        for l in [
            "nihaoshijie",
            "woshizhongguoren",
            "xianzaijiu",
            "zhuangshang",
            "nvhai",
            "lvyou",
            "nihaosh",
        ] {
            let s = split(l);
            let mut at = 0;
            for r in &s.syllables {
                assert_eq!(r.start, at, "{l}");
                at = r.end;
            }
            assert_eq!(at, s.tail.start, "{l}");
            assert_eq!(s.tail.end, l.len(), "{l}");
        }
    }

    #[test]
    fn aligns_one_character_per_syllable() {
        let l = "nihaoshijie";
        let text = "你好世界";
        let chunks = align(l, text).unwrap();
        let got: Vec<(&str, &str)> = chunks
            .iter()
            .map(|c| (&text[c.text.clone()], &l[c.letters.clone()]))
            .collect();
        assert_eq!(
            got,
            [("你", "ni"), ("好", "hao"), ("世", "shi"), ("界", "jie")]
        );
    }

    #[test]
    fn alignment_uses_the_character_count_to_resolve_ambiguity() {
        let one = align("xian", "先").unwrap();
        assert_eq!(one[0].letters, 0..4);
        let two = align("xian", "西安").unwrap();
        assert_eq!(two[0].letters, 0..2);
        assert_eq!(two[1].letters, 2..4);
    }

    #[test]
    fn no_alignment_when_text_is_not_all_han_or_counts_differ() {
        assert!(align("nihao", "你好a").is_none());
        assert!(align("nihao", "你好!").is_none());
        assert!(align("nihao", "").is_none());
        assert!(align("nihao", "你好吗啊").is_none()); // prediction completion: more characters than syllables (nihao splits into at most ni ha o, three)
        assert!(align("nihao", "你").is_none());
        assert!(align("ni3", "你").is_none());
    }
}
