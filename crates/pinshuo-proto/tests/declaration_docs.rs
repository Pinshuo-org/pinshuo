//! 规范文档和代码里的登记表保持一致:`protocol/engine/features.md` 里登记的特性和标签,
//! 必须正好是 `pinshuo_proto::feature::KNOWN` 和 `label::KNOWN`。加了一边忘了另一边,这里会失败。

use std::collections::BTreeSet;

use pinshuo_proto::{feature, label, param, software};

const FEATURES_MD: &str = include_str!("../../../protocol/engine/features.md");

/// 取一节(`## 标题` 到下一个 `## `)里表格每行第一列的反引号内容。
fn first_column(section: &str) -> BTreeSet<String> {
    let mut lines = FEATURES_MD.lines().skip_while(|l| !l.starts_with(&format!("## {section}")));
    lines.next().unwrap_or_else(|| panic!("features.md 里没有「{section}」一节"));
    lines
        .take_while(|l| !l.starts_with("## "))
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once('`').map(|(name, _)| name.to_string()))
        .collect()
}

#[test]
fn registered_features_match_the_documentation() {
    let documented = first_column("已登记的特性");
    let in_code: BTreeSet<String> = feature::KNOWN
        .iter()
        .map(|(key, _)| key.strip_prefix("feature.pinshuo.dev/").expect("特性键在 feature.pinshuo.dev 下").to_string())
        .collect();
    assert_eq!(documented, in_code, "features.md 的特性表和 feature::KNOWN 不一致");
}

#[test]
fn registered_labels_match_the_documentation() {
    let documented = first_column("已登记的标签");
    let in_code: BTreeSet<String> = label::KNOWN.iter().map(|k| k.to_string()).collect();
    assert_eq!(documented, in_code, "features.md 的标签表和 label::KNOWN 不一致");
}

#[test]
fn registered_params_match_the_documentation() {
    let documented = first_column("已登记的参数");
    let in_code: BTreeSet<String> = param::KNOWN
        .iter()
        .map(|key| key.strip_prefix("param.pinshuo.dev/").expect("参数键在 param.pinshuo.dev 下").to_string())
        .collect();
    assert_eq!(documented, in_code, "features.md 的参数表和 param::KNOWN 不一致");
}

#[test]
fn registered_software_keys_match_the_documentation() {
    let documented = first_column("已登记的软件信息");
    let in_code: BTreeSet<String> = software::KNOWN
        .iter()
        .map(|key| key.strip_prefix("software.pinshuo.dev/").expect("软件信息键在 software.pinshuo.dev 下").to_string())
        .collect();
    assert_eq!(documented, in_code, "features.md 的软件信息表和 software::KNOWN 不一致");
}

#[test]
fn every_known_feature_has_revision_one_in_the_documentation() {
    // 文档写的是“修订号都是 `1`”;登记表里出现别的修订号时,这句话和这里都要改。
    assert!(FEATURES_MD.contains("修订号都是 `1`"));
    assert!(feature::KNOWN.iter().all(|(_, revision)| *revision == 1));
}
