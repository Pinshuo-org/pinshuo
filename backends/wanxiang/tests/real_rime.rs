//! 对真实 librime 的集成测试(需要 librime-devel;没有时整个文件不编译)。
//!
//! 用 `tests/data/` 里的最小方案 `mini`,不依赖万象数据。验证后端对 librime 的用法:
//! 部署、按键、候选全表、部分选词当场上屏、回车上屏原始拼音、Esc、会话独立。
//!
//! librime 一个进程里只能启动一次,所以所有场景在同一个测试函数里顺序进行。
//! 在容器里跑:`backends/wanxiang/tests/run-in-container.sh`。
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, Health};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::{PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("建目录");
    for entry in std::fs::read_dir(from).expect("读目录") {
        let entry = entry.expect("目录项");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("类型").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("复制文件");
        }
    }
}

fn key(engine: &Engine, session: &str, vk: u32) -> PinyinResult {
    engine
        .pinyin_key(
            session,
            Some(&pinshuo_proto::engine::KeyEvent {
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

fn code(result: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(result.code).expect("已知结果码")
}

fn texts(result: &PinyinResult) -> Vec<String> {
    result.candidates.as_ref().expect("应带候选").texts.clone()
}

fn position(result: &PinyinResult, text: &str) -> u32 {
    texts(result)
        .iter()
        .position(|t| t == text)
        .unwrap_or_else(|| panic!("候选里应有 {text},实际 {:?}", texts(result))) as u32
}

fn snapshot(result: &PinyinResult) -> u64 {
    result.candidates.as_ref().expect("应带候选").snapshot
}

/// librime 的预编辑里音节之间有空格("ni hao"),比较时去掉。
/// 去掉音节分隔符(撇号;librime 原本用空格,后端已换成撇号)。
fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

#[test]
fn real_librime_follows_the_protocol() {
    let user = tempfile::tempdir().expect("临时目录");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"),
        user.path(),
    );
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
    assert_eq!(engine.health_state(), Health::Ready);

    // 0. 能力声明带上输入法软件的版本:librime 自己报的版本,和方案、词库文件头里的版本(两者相同时只写一个)。
    let caps = engine.capabilities();
    let version = caps.software_version().expect("应报告 librime 版本");
    assert!(version.starts_with("librime "), "{version}");
    assert_eq!(caps.software_data_version(), Some("0.1"));
    assert_eq!(caps.software_source(), Some("librime-api,schema-yaml"));
    assert_eq!(caps.validate(), vec![]);

    // 1. 字母组合,首选是词组。
    let result = type_text(&engine, "s1", "nihao");
    assert_eq!(code(&result), PinyinCode::Composing);
    assert_eq!(bare(&result.preedit), "nihao");
    assert!(!result.preedit.contains(' '), "音节之间用撇号,不用空格:{:?}", result.preedit);
    assert_eq!(texts(&result)[0], "你好", "词组权重最高,排第一");
    assert!(texts(&result).contains(&"你".to_string()), "也有单字候选");

    // 2. 选首选:整段上屏。
    let index = position(&result, "你好");
    let committed = engine
        .pinyin_select("s1", snapshot(&result), index, SelectKey::Space as i32)
        .expect("选词");
    assert_eq!(code(&committed), PinyinCode::Committed);
    assert_eq!(committed.commit_text, "你好");
    assert!(committed.candidates.is_none());

    // 3. 部分选词:选"你好"(消耗 ni hao),留下 ma。librime 自己把已选文字留在组合里,
    //    后端把它取出来当场上屏,剩余拼音重放进干净的组合:COMMITTED 加只有拼音的预编辑。
    let result = type_text(&engine, "s1", "nihaoma");
    let index = position(&result, "你好");
    let partial = engine
        .pinyin_select("s1", snapshot(&result), index, SelectKey::Digit as i32)
        .expect("部分选词");
    assert_eq!(code(&partial), PinyinCode::Committed, "部分选词按协议当场上屏");
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(bare(&partial.preedit), "ma", "预编辑只有剩余拼音");
    assert!(
        partial.preedit.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\''),
        "预编辑只有字母和撇号:{:?}",
        partial.preedit
    );
    assert!(texts(&partial).contains(&"吗".to_string()));
    assert_ne!(snapshot(&partial), snapshot(&result), "部分选词之后换新快照");

    // 4. 退格只改剩余拼音,不会撤销已上屏的选词。
    let shorter = key(&engine, "s1", VK_BACKSPACE);
    assert_eq!(code(&shorter), PinyinCode::Composing);
    assert_eq!(bare(&shorter.preedit), "m");
    assert_eq!(code(&key(&engine, "s1", VK_BACKSPACE)), PinyinCode::Cancelled);

    // 5. 再来一遍,选完最后一段:上屏剩下的文字,组合结束。
    let result = type_text(&engine, "s1", "nihaoma");
    let partial = engine
        .pinyin_select("s1", snapshot(&result), position(&result, "你好"), SelectKey::Space as i32)
        .expect("再次部分选词");
    let done = engine
        .pinyin_select("s1", snapshot(&partial), position(&partial, "吗"), SelectKey::Space as i32)
        .expect("选最后一段");
    assert_eq!(code(&done), PinyinCode::Committed);
    assert_eq!(done.commit_text, "吗");
    assert!(done.candidates.is_none());

    // 6. 回车上屏原始拼音。
    type_text(&engine, "s1", "nihao");
    let raw = key(&engine, "s1", VK_RETURN);
    assert_eq!(code(&raw), PinyinCode::Committed);
    assert_eq!(raw.commit_text, "nihao");

    // 7. Esc 取消;没有组合时 Esc、空格不被处理。
    type_text(&engine, "s1", "ni");
    assert_eq!(code(&key(&engine, "s1", VK_ESCAPE)), PinyinCode::Cancelled);
    assert_eq!(code(&key(&engine, "s1", VK_ESCAPE)), PinyinCode::Unhandled);
    assert_eq!(code(&key(&engine, "s1", VK_SPACE)), PinyinCode::Unhandled);

    // 8. 退格删到空:取消。
    type_text(&engine, "s1", "n");
    assert_eq!(code(&key(&engine, "s1", VK_BACKSPACE)), PinyinCode::Cancelled);

    // 9. 两个会话同时组合,互不影响。
    let a = type_text(&engine, "A", "ni");
    let b = type_text(&engine, "B", "hao");
    assert_eq!(bare(&a.preedit), "ni");
    assert_eq!(bare(&b.preedit), "hao");
    let done_a = engine
        .pinyin_select("A", snapshot(&a), position(&a, "你"), SelectKey::Space as i32)
        .expect("A 选词");
    assert_eq!(done_a.commit_text, "你");
    let done_b = engine
        .pinyin_select("B", snapshot(&b), position(&b, "好"), SelectKey::Space as i32)
        .expect("B 选词");
    assert_eq!(done_b.commit_text, "好");

    // 10. 重置:快照失效,可以重新开始。
    let typed = type_text(&engine, "s1", "ni");
    engine.pinyin_reset("s1").expect("重置");
    let stale = engine
        .pinyin_select("s1", snapshot(&typed), 0, SelectKey::Space as i32)
        .expect_err("重置后快照失效");
    assert_eq!(stale.code, pinshuo_proto::engine::ErrorCode::StaleSnapshot);
    assert_eq!(bare(&type_text(&engine, "s1", "hao").preedit), "hao");
}
