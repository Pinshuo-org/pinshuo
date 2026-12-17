//! 拼音音节表和本地切分(决策 0046):把一串字母切成音节,并在选中的中文文字和字母之间按"一个汉字一个音节"对齐。
//!
//! 纯逻辑,没有 I/O,不依赖输入法框架和后端。切分只用来**画块和定位**(点哪个字、改哪几个字母);候选从哪里来、
//! 排哪个在前仍由后端和 Gateway 决定。音节表是不带声调的标准拼音音节(`ü` 写成 `v`,`lue`、`nue` 两种写法都收),
//! 去掉了几个极罕见、只会造成误切的音节(`din`、`fiao`、`wong`)。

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

/// 最长的音节有 6 个字母(`chuang`、`shuang`、`zhuang`)。
const MAX_SYLLABLE: usize = 6;

pub fn is_syllable(s: &str) -> bool {
    table().contains(s)
}

/// `s` 是某个音节的前缀(含完整音节本身):用户还在打这个音节。
pub fn is_syllable_prefix(s: &str) -> bool {
    prefixes().contains(s)
}

/// 切分结果:完整音节的字节范围(按顺序,首尾相接),加一个还没打完的尾巴(可能为空)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    pub syllables: Vec<Range<usize>>,
    /// 不属于任何完整音节的结尾:打了一半的音节(`sh`),或根本不是拼音。空范围表示没有。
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

/// 可达表:`reach[pos][k]` 为真,当且仅当从 `pos` 起恰好用 `k` 个音节能走到 `letters` 的末尾。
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

/// 在可达表上走一条路径:每一步取最长的、还能走通的音节(与常见输入法"最长优先"的习惯一致)。
/// 调用方保证 `reach[0][k]` 为真。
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

/// 恰好切成 `count` 个音节;没有这样的切法返回 `None`。`letters` 只能含小写字母。
pub fn split_exact(letters: &str, count: usize) -> Option<Vec<Range<usize>>> {
    if count == 0 || letters.is_empty() || !all_lowercase(letters) {
        return None;
    }
    let reach = reach_table(letters, count);
    reach[0][count].then(|| walk(letters, &reach, count))
}

/// 最佳切分:整串能切成音节时,取音节最少的切法(`xian` 是一个音节而不是 `xi an`),同样少时最长优先;
/// 整串切不完时,把结尾的 1 到 6 个字母当作没打完的音节(`nihaosh` 的 `sh`),前面照切;都不行,整串是尾巴。
/// 输入含 a 到 z 以外的字符时整串是尾巴。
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

/// 文字非空且全是汉字。
pub fn all_han(text: &str) -> bool {
    !text.is_empty() && text.chars().all(is_han)
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2a6df)
}

/// 一个汉字和它对应的字母。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// 在候选文字里的字节范围(正好一个汉字)。
    pub text: Range<usize>,
    /// 在字母串里的字节范围(正好一个音节)。
    pub letters: Range<usize>,
}

/// 把选中的候选文字和字母对齐:`text` 全是汉字、有 N 个字,`letters` 恰好能切成 N 个音节时,一个字对一个音节。
/// 否则(含标点、英文、预测补全出来的更长的词、儿化等音节数对不上的情况)返回 `None`,调用方把这一段当整块。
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
        let l = "fangan"; // fang an 和 fan gan 一样多,最长优先取 fang an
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
        assert!(align("nihao", "你好吗啊").is_none()); // 预测补全:字比音节多(nihao 最多切成 ni ha o 三个)
        assert!(align("nihao", "你").is_none());
        assert!(align("ni3", "你").is_none());
    }
}
