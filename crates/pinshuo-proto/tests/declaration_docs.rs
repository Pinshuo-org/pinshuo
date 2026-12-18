//! The spec document and the registries in code must agree: the features and labels registered in `protocol/engine/features.md`
//! must match `pinshuo_proto::feature::KNOWN` and `label::KNOWN` exactly. If one side is changed and the other is forgotten, this test fails.

use std::collections::BTreeSet;

use pinshuo_proto::{feature, label, param, software};

const FEATURES_MD: &str = include_str!("../../../protocol/engine/features.md");

/// Takes the backticked content of the first column of each table row in a section (from `## heading` to the next `## `).
fn first_column(section: &str) -> BTreeSet<String> {
    let mut lines = FEATURES_MD.lines().skip_while(|l| !l.starts_with(&format!("## {section}")));
    lines.next().unwrap_or_else(|| panic!("features.md has no \"{section}\" section"));
    lines
        .take_while(|l| !l.starts_with("## "))
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once('`').map(|(name, _)| name.to_string()))
        .collect()
}

#[test]
fn registered_features_match_the_documentation() {
    let documented = first_column("Registered features");
    let in_code: BTreeSet<String> = feature::KNOWN
        .iter()
        .map(|(key, _)| key.strip_prefix("feature.pinshuo.dev/").expect("feature key is under feature.pinshuo.dev").to_string())
        .collect();
    assert_eq!(documented, in_code, "the features table in features.md and feature::KNOWN are inconsistent");
}

#[test]
fn registered_labels_match_the_documentation() {
    let documented = first_column("Registered labels");
    let in_code: BTreeSet<String> = label::KNOWN.iter().map(|k| k.to_string()).collect();
    assert_eq!(documented, in_code, "the labels table in features.md and label::KNOWN are inconsistent");
}

#[test]
fn registered_params_match_the_documentation() {
    let documented = first_column("Registered parameters");
    let in_code: BTreeSet<String> = param::KNOWN
        .iter()
        .map(|key| key.strip_prefix("param.pinshuo.dev/").expect("parameter key is under param.pinshuo.dev").to_string())
        .collect();
    assert_eq!(documented, in_code, "the parameters table in features.md and param::KNOWN are inconsistent");
}

#[test]
fn registered_software_keys_match_the_documentation() {
    let documented = first_column("Registered software information");
    let in_code: BTreeSet<String> = software::KNOWN
        .iter()
        .map(|key| key.strip_prefix("software.pinshuo.dev/").expect("software information key is under software.pinshuo.dev").to_string())
        .collect();
    assert_eq!(documented, in_code, "the software information table in features.md and software::KNOWN are inconsistent");
}

#[test]
fn every_known_feature_has_revision_one_in_the_documentation() {
    // the doc says "Every revision is `1`"; if another revision appears in the registry, this sentence and this test must change too.
    assert!(FEATURES_MD.contains("Every revision is `1`"));
    assert!(feature::KNOWN.iter().all(|(_, revision)| *revision == 1));
}
