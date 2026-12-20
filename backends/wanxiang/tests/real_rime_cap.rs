//! The `max_candidates` limit takes effect on real librime. A separate file: librime can only be started once per process,
//! and each integration test file is a separate process. Requires librime-devel; without it the whole file is not compiled.
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::KeyEvent;

#[test]
fn candidate_count_is_capped() {
    let user = tempfile::tempdir().expect("temp dir");
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"))
        .expect("read test data")
    {
        let entry = entry.expect("dir entry");
        std::fs::copy(entry.path(), user.path().join(entry.file_name())).expect("copy");
    }
    let ime = RimeIme::start(&RimeOptions {
        shared_data_dir: user.path().to_path_buf(),
        user_data_dir: user.path().to_path_buf(),
        schema: "mini".to_string(),
        max_candidates: 2,
        log_level: 2,
        full_check: true,
        canary: None,
    })
    .expect("librime should start");
    let engine = Engine::new(EngineConfig::default());
    engine.attach(Arc::new(ime));

    let mut last = None;
    for vk in [0x4E, 0x49] {
        last = Some(
            engine
                .pinyin_key(
                    "s1",
                    Some(&KeyEvent {
                        virtual_key: vk,
                        modifiers: None,
                    }),
                    0,
                )
                .expect("key"),
        );
    }
    let texts = last.unwrap().candidates.expect("candidates").texts;
    assert_eq!(texts.len(), 2, "'ni' has 4 candidates, limit 2 takes only 2: {texts:?}");
}
