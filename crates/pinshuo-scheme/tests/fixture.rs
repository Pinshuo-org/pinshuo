//! The flypy table against the fixture generated from the Rime schema (`testdata/flypy.tsv`, made by
//! `tools/double-pinyin-eval/gen_scheme_fixture.py`). The fixture is the check: if the table in `src/flypy.rs` or the
//! parser disagrees with it, one of them is wrong. To regenerate both, see the script's header.

use std::collections::{BTreeMap, BTreeSet};

use pinshuo_scheme::{display, parse, Piece, FLYPY};

const FIXTURE: &str = include_str!("../testdata/flypy.tsv");

/// Dictionary syllables the schema shows as a different syllable (the key sequence of `ng` shows `neng`, of `lo`
/// shows `luo`). They are not typeable under their own spelling. Any change to this list is a change to the scheme.
const SHOWN_AS_OTHER: &[(&str, &str)] = &[("lo", "luo"), ("ng", "neng")];

struct Row {
    syllable: String,
    code: String,
    schema: String,
    shown: String,
}

fn rows() -> Vec<Row> {
    FIXTURE
        .lines()
        .filter(|line| !line.starts_with('#') && !line.starts_with("syllable\t"))
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            assert_eq!(f.len(), 4, "four columns: {line}");
            Row {
                syllable: f[0].to_string(),
                code: f[1].to_string(),
                schema: f[2].to_string(),
                shown: f[3].to_string(),
            }
        })
        .collect()
}

#[test]
fn fixture_has_the_expected_shape() {
    let rows = rows();
    // 419 dictionary syllables of rime-ice's cn_dicts (8105, base, ext, others), see the fixture header.
    assert_eq!(rows.len(), 419);
    let syllables: BTreeSet<_> = rows.iter().map(|r| r.syllable.as_str()).collect();
    assert_eq!(syllables.len(), rows.len(), "each syllable once");
    assert!(FIXTURE.contains("# scheme: flypy"));
    assert!(
        FIXTURE.contains("# schema sha256: 73c4f664"),
        "the schema the table was generated from"
    );
}

#[test]
fn table_agrees_with_the_fixture_both_ways() {
    let rows = rows();
    let mut fixture: BTreeMap<&str, &str> = BTreeMap::new();
    for r in &rows {
        // A key sequence always shows the same pinyin.
        let prev = fixture.entry(r.code.as_str()).or_insert(r.shown.as_str());
        assert_eq!(*prev, r.shown, "code {} shows two pinyin", r.code);
    }
    let table: BTreeMap<&str, &str> = FLYPY.entries().iter().copied().collect();
    assert_eq!(
        table.len(),
        FLYPY.entries().len(),
        "no repeated key sequence in the table"
    );
    assert_eq!(
        table, fixture,
        "the table in src/flypy.rs is the fixture's table"
    );
    for r in &rows {
        assert_eq!(FLYPY.lookup(&r.code), Some(r.shown.as_str()));
    }
}

#[test]
fn schema_column_differs_from_shown_only_where_the_engine_was_measured() {
    // The two syllables the schema model and the engine disagree on (docs/research/double-pinyin-eval.md section 1).
    let differing: BTreeSet<(String, String)> = rows()
        .into_iter()
        .filter(|r| r.schema != r.shown)
        .map(|r| (r.code, r.schema))
        .collect();
    let expected: BTreeSet<(String, String)> = [("hm", "hian"), ("hng", "hneng")]
        .iter()
        .map(|(c, s)| (c.to_string(), s.to_string()))
        .collect();
    assert_eq!(differing, expected);
}

#[test]
fn every_dictionary_syllable_round_trips_except_the_listed_ones() {
    let mut shown_as_other = BTreeMap::new();
    for r in rows() {
        match FLYPY.keys_of(&r.syllable) {
            Some(code) => {
                // The syllable is typed by the fixture's keys, and those keys show the syllable.
                assert_eq!(code, r.code, "keys of {}", r.syllable);
                assert_eq!(r.shown, r.syllable, "keys {code} show their own syllable");
                // Typed alone, the keys are a complete syllable, unless a longer code starts with them (`m`, `n`):
                // then they are still being typed.
                let extendable = FLYPY
                    .entries()
                    .iter()
                    .any(|(other, _)| other.len() > code.len() && other.starts_with(code));
                let expected = if extendable {
                    Piece::Partial {
                        keys: 0..code.len(),
                    }
                } else {
                    Piece::Syllable {
                        keys: 0..code.len(),
                        pinyin: FLYPY.lookup(code).unwrap(),
                    }
                };
                assert_eq!(parse(&FLYPY, code), vec![expected], "keys {code}");
                assert_eq!(display(&FLYPY, code), r.syllable, "display of keys {code}");
            }
            None => {
                shown_as_other.insert(r.syllable.clone(), r.shown.clone());
            }
        }
    }
    let expected: BTreeMap<String, String> = SHOWN_AS_OTHER
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(
        shown_as_other, expected,
        "syllables that no keys show under their own spelling"
    );
}

#[test]
fn zero_initial_codes_are_the_twelve_measured_ones() {
    // Codes whose pinyin has no initial (docs/testing/pinyin-input-requirements.md D5, measured on the engine).
    let mut zero: Vec<(&str, &str)> = FLYPY
        .entries()
        .iter()
        .copied()
        .filter(|(_, shown)| shown.starts_with(['a', 'e', 'o']))
        .collect();
    zero.sort();
    let expected = vec![
        ("aa", "a"),
        ("ac", "ao"),
        ("ad", "ai"),
        ("ah", "ang"),
        ("aj", "an"),
        ("ee", "e"),
        ("ef", "en"),
        ("eg", "eng"),
        ("er", "er"),
        ("ew", "ei"),
        ("oo", "o"),
        ("oz", "ou"),
    ];
    assert_eq!(zero, expected);
}

#[test]
fn y_and_w_initial_syllables_are_typed_with_the_y_and_w_keys() {
    // Syllables that start with y or w (no initial in pinyin) use the letter as their first key, and the final after it.
    let rows = rows();
    let mut count = 0;
    for r in rows
        .iter()
        .filter(|r| r.shown.starts_with('y') || r.shown.starts_with('w'))
    {
        assert!(
            r.code.starts_with(&r.shown[..1]),
            "{} -> {}",
            r.shown,
            r.code
        );
        count += 1;
    }
    assert_eq!(count, 24);
    assert_eq!(FLYPY.lookup("yb"), Some("yin"));
    assert_eq!(FLYPY.lookup("yi"), Some("yi"));
}

#[test]
fn engine_measured_displays() {
    // Keys and the pre-edit the engine showed (docs/research/double-pinyin-eval.md sections 1 and 2).
    for (keys, shown) in [
        ("nihc", "ni'hao"),
        ("hc", "hao"),
        ("ul", "shuang"),
        ("xm", "xian"),
        ("ad", "ai"),
        ("ah", "ang"),
        ("eg", "eng"),
        ("ef", "en"),
        ("oz", "ou"),
        ("ew", "ei"),
        ("ac", "ao"),
        ("hm", "hm"),
        ("hng", "hng"),
    ] {
        assert_eq!(display(&FLYPY, keys), shown, "keys {keys}");
    }
}
