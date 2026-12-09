//! 分段流式输入的"重置加重放"在真实 librime 上是否可靠(决策 0021 第 4 条)。
//!
//! 分段输入要在一段中间改字母。后端只接受"追加字母、退格",所以改一段 = `PinyinReset` 再把这一段的字母整段重放。
//! 这个文件验证:任何脏状态(打错的字母、残留的组合、部分选词留下的状态)之后,重置加重放得到的预编辑和候选,
//! 与一个全新会话直接输入同样字母得到的完全一致;重置之后旧快照作废,组合不残留;并量一下重放每个字母的耗时。
//!
//! 单独一个文件:librime 一个进程里只能启动一次,每个集成测试文件是一个独立进程。需要 librime-devel;
//! 没有时整个文件不编译。在容器里跑:`backends/wanxiang/tests/run-in-container.sh`(会跑全部测试)。
//! 要看耗时:在容器里 `cargo test -p pinshuo-backend-wanxiang --test real_rime_replay -- --nocapture`。
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::{ErrorCode, KeyEvent, PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;

fn key(engine: &Engine, session: &str, vk: u32) -> PinyinResult {
    engine
        .pinyin_key(
            session,
            Some(&KeyEvent {
                virtual_key: vk,
                modifiers: None,
            }),
            0,
        )
        .expect("按键不应被拒绝")
}

fn type_text(engine: &Engine, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(key(engine, session, c.to_ascii_uppercase() as u32));
    }
    last.expect("至少一个字母")
}

/// 预编辑里的音节分隔符(撇号或空格)各后端写法不同,比较时去掉(0009)。
fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

fn texts(result: &PinyinResult) -> Vec<String> {
    result
        .candidates
        .as_ref()
        .map(|c| c.texts.clone())
        .unwrap_or_default()
}

fn replay(engine: &Engine, session: &str, letters: &str) -> PinyinResult {
    engine.pinyin_reset(session).expect("重置");
    type_text(engine, session, letters)
}

#[test]
fn reset_and_replay_follow_the_segment_contract() {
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
        max_candidates: 100,
        log_level: 2,
        full_check: true,
    })
    .expect("librime 应能启动并选上方案 mini");
    let engine = Engine::new(EngineConfig::default());
    engine.attach(Arc::new(ime));

    // 一段脏状态之后重置加重放,与全新会话直接输入一致。
    // (脏状态:打错的字母、更长的残留组合、已经退格过的组合。)
    let finals = ["ni", "hao", "nihao", "ma", "nihaoma", "nimahao"];
    let dirt: [&str; 3] = ["nihxo", "mamamama", "zzzz"];
    for (round, target) in finals.iter().enumerate() {
        let fresh_session = format!("fresh-{round}");
        let fresh = type_text(&engine, &fresh_session, target);
        assert_eq!(PinyinCode::try_from(fresh.code), Ok(PinyinCode::Composing));

        for (n, junk) in dirt.iter().enumerate() {
            let session = format!("edit-{round}-{n}");
            let dirty = type_text(&engine, &session, junk);
            let stale_snapshot = dirty.candidates.as_ref().map_or(0, |c| c.snapshot);
            // 再退两格,制造"退格过的组合"。
            key(&engine, &session, VK_BACKSPACE);
            key(&engine, &session, VK_BACKSPACE);

            let replayed = replay(&engine, &session, target);
            assert_eq!(
                bare(&replayed.preedit),
                bare(&fresh.preedit),
                "{target}:预编辑一致"
            );
            assert_eq!(
                texts(&replayed),
                texts(&fresh),
                "{target}:候选一致(脏状态 {junk})"
            );
            assert_ne!(
                replayed.candidates.as_ref().map(|c| c.snapshot),
                Some(stale_snapshot),
                "{target}:重放换了新快照"
            );
            if stale_snapshot != 0 {
                let stale = engine
                    .pinyin_select(&session, stale_snapshot, 0, SelectKey::Space as i32)
                    .expect_err("重置之前的快照必须作废");
                assert_eq!(stale.code, ErrorCode::StaleSnapshot);
            }
        }
    }

    // 重置之后没有组合:退格交还前端,旧快照选词被拒绝。
    let session = "after-reset";
    type_text(&engine, session, "nihao");
    engine.pinyin_reset(session).expect("重置");
    let backspace = key(&engine, session, VK_BACKSPACE);
    assert_eq!(
        PinyinCode::try_from(backspace.code),
        Ok(PinyinCode::Unhandled),
        "重置后没有组合可退"
    );

    // 部分选词之后重置:剩余拼音不残留,重放结果与全新会话一致。
    let partial_session = "after-partial";
    let result = type_text(&engine, partial_session, "nihaoma");
    let snapshot = result.candidates.as_ref().expect("候选").snapshot;
    let index = texts(&result)
        .iter()
        .position(|t| t == "你好")
        .expect("有 你好") as u32;
    let partial = engine
        .pinyin_select(partial_session, snapshot, index, SelectKey::Digit as i32)
        .expect("部分选词");
    assert_eq!(bare(&partial.preedit), "ma");
    let replayed = replay(&engine, partial_session, "hao");
    let fresh = type_text(&engine, "fresh-hao", "hao");
    assert_eq!(bare(&replayed.preedit), "hao", "部分选词留下的 ma 不能残留");
    assert_eq!(texts(&replayed), texts(&fresh));

    // 耗时:整段 N 个字母的重放,每个字母一次按键。librime 在进程内,所以只打印,断言一个宽松的上限防止回退。
    for letters in [
        "ni",
        "nihao",
        "nihaonihaonihao",
        "nihaonihaonihaonihaonihao",
    ] {
        let mut samples = Vec::new();
        for n in 0..20 {
            let session = format!("time-{}-{n}", letters.len());
            let started = Instant::now();
            replay(&engine, &session, letters);
            samples.push(started.elapsed());
        }
        samples.sort();
        let median = samples[samples.len() / 2];
        let worst = *samples.last().expect("有样本");
        eprintln!(
            "重放 {:>2} 个字母:中位数 {:?},最慢 {:?},每个字母约 {:?}",
            letters.len(),
            median,
            worst,
            median / letters.len() as u32
        );
        assert!(
            median.as_millis() < 200,
            "{} 个字母的重放中位数 {median:?} 超过 200 毫秒",
            letters.len()
        );
    }
}
