//! 内置的小词表。固定不变,用于确定性的拼音测试。
//!
//! 候选规则:
//! - 整个组合正好等于某个词条时,该词条的候选排在最前,每个候选消耗整段拼音。
//! - 之后附加最长真前缀的词条(只取最长的一个),每个候选只消耗这个前缀。
//!   部分上屏后,剩余拼音留在预编辑里,重新生成候选。

/// 一个候选:文字,以及上屏后从组合开头消耗的字节数(拼音都是 ASCII,字节即字符)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub text: &'static str,
    pub consumed: usize,
}

/// (拼音, 候选文字)。"shi" 有 14 个候选,用于测试每页 5 个的翻页。
const ENTRIES: &[(&str, &[&str])] = &[
    ("ni", &["你", "尼", "泥", "呢", "拟", "逆", "倪", "腻", "匿", "溺", "妮", "昵", "霓", "怩"]),
    ("hao", &["好", "号", "豪", "毫", "浩", "郝", "耗", "嚎", "壕", "皓"]),
    ("nihao", &["你好", "尼豪"]),
    ("shi", &["是", "十", "时", "事", "市", "实", "室", "视", "试", "世", "势", "释", "使", "施"]),
    ("zhongguo", &["中国", "中过", "种过"]),
    ("shuru", &["输入", "书入", "舒入"]),
    ("shurufa", &["输入法", "书入法"]),
    ("pinyin", &["拼音", "频音"]),
    ("wo", &["我", "窝", "握", "沃", "卧"]),
    ("tian", &["天", "田", "甜", "填"]),
    ("tianqi", &["天气", "天奇"]),
    ("qi", &["气", "其", "起", "七"]),
    ("bu", &["不", "步", "布", "部"]),
    ("cuo", &["错", "措", "挫"]),
    ("bucuo", &["不错", "布错"]),
];

/// 精确查找一段拼音的词条。
pub fn lookup(key: &str) -> Option<&'static [&'static str]> {
    ENTRIES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, texts)| *texts)
}

/// 由当前组合生成候选列表(按上面的规则)。组合为空时没有候选。
pub fn candidates_for(buffer: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    if buffer.is_empty() {
        return out;
    }
    if let Some(texts) = lookup(buffer) {
        out.extend(texts.iter().map(|&text| Candidate {
            text,
            consumed: buffer.len(),
        }));
    }
    // 最长的真前缀:从长到短找第一个有词条的前缀。
    for end in (1..buffer.len()).rev() {
        if !buffer.is_char_boundary(end) {
            continue;
        }
        if let Some(texts) = lookup(&buffer[..end]) {
            out.extend(texts.iter().map(|&text| Candidate {
                text,
                consumed: end,
            }));
            break;
        }
    }
    out
}
