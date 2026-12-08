//! `max_candidates` 的上限对真实 librime 生效。单独一个文件:librime 一个进程里只能启动一次,
//! 每个集成测试文件是一个独立进程。需要 librime-devel;没有时整个文件不编译。
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::KeyEvent;

#[test]
fn candidate_count_is_capped() {
    let user = tempfile::tempdir().expect("临时目录");
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"))
        .expect("读测试数据")
    {
        let entry = entry.expect("目录项");
        std::fs::copy(entry.path(), user.path().join(entry.file_name())).expect("复制");
    }
    let ime = RimeIme::start(&RimeOptions {
        shared_data_dir: user.path().to_path_buf(),
        user_data_dir: user.path().to_path_buf(),
        schema: "mini".to_string(),
        max_candidates: 2,
        log_level: 2,
        full_check: true,
    })
    .expect("librime 应能启动");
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
                .expect("按键"),
        );
    }
    let texts = last.unwrap().candidates.expect("候选").texts;
    assert_eq!(texts.len(), 2, "'ni' 有 4 个候选,上限 2 只取 2 个:{texts:?}");
}
