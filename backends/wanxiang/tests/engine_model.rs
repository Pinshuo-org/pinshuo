//! 万象后端引擎层的模型测试(输入法用 `MockIme`,不依赖 librime,宿主机直接跑):
//! 随机按键序列对拍一个只有"剩余拼音"一个状态的参考模型,并验证"回滚"和长输入。
//!
//! 后端协议的承诺(`protocol/engine/README.md`、`docs/testing/pinyin-input-requirements.md` 的 B 系列):
//!
//! - B1 预编辑里的拼音(去掉分隔符)永远等于还没被选走、没被删掉的字母。
//! - B2 退格删最后一个字母,删空那一次是 `CANCELLED`,没有组合时交还前端(`UNHANDLED`);Esc 同理;回车上屏原始拼音。
//! - B3 部分选词当场上屏所选文字,剩余拼音留在预编辑,候选按剩余拼音重新生成;选完最后一段上屏并结束组合。
//! - B4 字母守恒:敲下的字母 = 被退格删掉的 + 被 Esc 或重置丢弃的 + 回车上屏的 + 选词消耗的 + 还留在预编辑里的。
//! - B5 每次返回候选的结果都换一个更大的快照号;旧快照选词一律 `STALE_SNAPSHOT`,而且不改变状态;越界下标 `INVALID_CANDIDATE`。
//! - B6 回滚:退格 k 次再把这 k 个字母敲回去,预编辑和候选与退格之前完全一致;重置加重放与全新会话完全一致。
//! - B7 两个会话互不影响。
//! - B8 超长输入(上千个字母)不崩、不丢字母、逐个退格能回到空。

use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::mock::MockIme;
use pinshuo_proto::engine::{ErrorCode, KeyEvent, PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

fn engine() -> Engine {
    let engine = Engine::new(EngineConfig::default());
    engine.attach(Arc::new(MockIme::new()));
    engine
}

fn key(e: &Engine, session: &str, vk: u32) -> PinyinResult {
    e.pinyin_key(session, Some(&KeyEvent { virtual_key: vk, modifiers: None }), 0)
        .expect("按键不应被拒绝")
}

fn letter(e: &Engine, session: &str, c: char) -> PinyinResult {
    key(e, session, c.to_ascii_uppercase() as u32)
}

fn type_text(e: &Engine, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(letter(e, session, c));
    }
    last.expect("至少一个字母")
}

fn code(r: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(r.code).expect("已知结果码")
}

fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

fn texts(r: &PinyinResult) -> Vec<String> {
    r.candidates.as_ref().map(|c| c.texts.clone()).unwrap_or_default()
}

fn snapshot(r: &PinyinResult) -> u64 {
    r.candidates.as_ref().map_or(0, |c| c.snapshot)
}

// ---------------------------------------------------------------------------
// 参考模型:一个会话 = 剩余拼音 + 字母账
// ---------------------------------------------------------------------------

/// 与 `MockIme` 的小词表一致(整段匹配的排前面,之后是最长真前缀的)。词表是测试数据的一部分,抄在这里。
const ENTRIES: &[(&str, &[&str])] = &[
    ("ni", &["你", "尼", "泥", "呢", "拟", "逆", "倪"]),
    ("hao", &["好", "号", "豪", "毫"]),
    ("nihao", &["你好", "拟好"]),
    ("ma", &["吗", "马", "码", "妈"]),
    ("haoma", &["号码", "好吗"]),
    ("nihaoma", &["你好吗", "你号码"]),
    ("shi", &["是", "十", "时", "事", "市", "实", "室"]),
];

fn expected_candidates(rest: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == rest) {
        out.extend(texts.iter().map(|t| (t.to_string(), rest.len())));
    }
    for end in (1..rest.len()).rev() {
        if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == &rest[..end]) {
            out.extend(texts.iter().map(|t| (t.to_string(), end)));
            break;
        }
    }
    out
}

#[derive(Default, Clone)]
struct Account {
    typed: usize,
    backspaced: usize,
    discarded: usize,
    raw_committed: usize,
    consumed_by_select: usize,
}

#[derive(Default)]
struct Session {
    id: String,
    rest: String,
    account: Account,
    last_snapshot: u64,
    /// 最近一次结果里的候选快照号(没有组合时为 0)。
    live_snapshot: u64,
    committed: Vec<String>,
    /// 最近一次"在组合中"的结果:(去分隔符的预编辑,候选文字)。回滚前后拿它比。
    last: Option<(String, Vec<String>)>,
}

impl Session {
    fn new(id: &str) -> Self {
        Self { id: id.to_string(), ..Self::default() }
    }

    /// 核对一次结果:预编辑、候选、快照都与模型一致(B1、B3、B5)。
    fn check(&mut self, e: &Engine, r: &PinyinResult, what: &str) {
        if self.rest.is_empty() {
            assert!(r.candidates.is_none() || texts(r).is_empty(), "{what}:没有组合时不该有候选");
            self.live_snapshot = 0;
            return;
        }
        assert_eq!(bare(&r.preedit), self.rest, "{what}:预编辑 {:?} 应对应剩余拼音 {:?}", r.preedit, self.rest);
        self.last = Some((bare(&r.preedit), texts(r)));
        assert!(!r.preedit.contains(' '), "{what}:音节分隔用撇号,不用空格");
        let want: Vec<String> = expected_candidates(&self.rest).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts(r), want, "{what}:候选(剩余拼音 {:?})", self.rest);
        if !want.is_empty() {
            let s = snapshot(r);
            assert!(s > self.last_snapshot, "{what}:快照号 {s} 没有比 {} 大(B5)", self.last_snapshot);
            self.last_snapshot = s;
            self.live_snapshot = s;
        }
        let _ = e;
    }

    fn assert_balanced(&self, what: &str) {
        let a = &self.account;
        let accounted = a.backspaced + a.discarded + a.raw_committed + a.consumed_by_select + self.rest.len();
        assert_eq!(a.typed, accounted, "{what}:字母不守恒 {} 敲了 {},账上 {}(B4)", self.id, a.typed, accounted);
    }

    fn type_letter(&mut self, e: &Engine, c: char) {
        let r = letter(e, &self.id, c);
        self.rest.push(c);
        self.account.typed += 1;
        assert_eq!(code(&r), PinyinCode::Composing, "字母 {c}");
        self.check(e, &r, &format!("字母 {c}"));
    }

    fn backspace(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_BACKSPACE);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "没有组合时退格交还前端");
            return;
        }
        self.rest.pop();
        self.account.backspaced += 1;
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Cancelled, "删空的那一次退格是 CANCELLED");
            assert!(r.commit_text.is_empty());
        } else {
            assert_eq!(code(&r), PinyinCode::Composing);
        }
        self.check(e, &r, "退格");
    }

    fn escape(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_ESCAPE);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "没有组合时 Esc 交还前端");
        } else {
            assert_eq!(code(&r), PinyinCode::Cancelled);
            assert!(r.commit_text.is_empty(), "Esc 不上屏");
            self.account.discarded += self.rest.len();
            self.rest.clear();
        }
        self.check(e, &r, "Esc");
    }

    fn enter(&mut self, e: &Engine) {
        let r = key(e, &self.id, VK_RETURN);
        if self.rest.is_empty() {
            assert_eq!(code(&r), PinyinCode::Unhandled, "没有组合时回车交还前端");
        } else {
            assert_eq!(code(&r), PinyinCode::Committed);
            assert_eq!(r.commit_text, self.rest, "回车上屏原始拼音(B2)");
            self.account.raw_committed += self.rest.len();
            self.committed.push(r.commit_text.clone());
            self.rest.clear();
        }
        self.check(e, &r, "回车");
    }

    fn space(&mut self, e: &Engine) {
        // 空格不是后端的按键:组合中由前端发 PinyinSelect;后端对没有组合的空格交还前端。
        if self.rest.is_empty() {
            assert_eq!(code(&key(e, &self.id, VK_SPACE)), PinyinCode::Unhandled);
        }
    }

    fn select(&mut self, e: &Engine, index: usize) {
        let cands = expected_candidates(&self.rest);
        let select_key = if index == 0 { SelectKey::Space } else { SelectKey::Digit };
        let outcome = e.pinyin_select(&self.id, self.live_snapshot, index as u32, select_key as i32);
        if self.rest.is_empty() {
            let err = outcome.expect_err("没有组合时选词必须被拒绝");
            assert_eq!(err.code, ErrorCode::StaleSnapshot);
            return;
        }
        if cands.is_empty() {
            // 组合中但没有候选:没有东西可选。快照过期或下标越界都是合理的拒绝,要求是被拒绝。
            let err = outcome.expect_err("没有候选时选词必须被拒绝");
            assert!(matches!(err.code, ErrorCode::StaleSnapshot | ErrorCode::InvalidCandidate), "{:?}", err.code);
            return;
        }
        if index >= cands.len() {
            let err = outcome.expect_err("越界下标必须被拒绝(B5)");
            assert_eq!(err.code, ErrorCode::InvalidCandidate);
            return;
        }
        let (text, consumed) = cands[index].clone();
        let r = outcome.expect("合法选词");
        assert_eq!(code(&r), PinyinCode::Committed, "选词当场上屏(B3)");
        assert_eq!(r.commit_text, text);
        self.committed.push(text);
        self.account.consumed_by_select += consumed;
        self.rest = self.rest[consumed..].to_string();
        self.check(e, &r, "选词");
    }

    fn stale_select_is_rejected_and_changes_nothing(&mut self, e: &Engine) {
        if self.live_snapshot == 0 {
            return;
        }
        let stale = self.live_snapshot - 1;
        let err = e
            .pinyin_select(&self.id, stale, 0, SelectKey::Space as i32)
            .expect_err("旧快照选词必须被拒绝(B5)");
        assert_eq!(err.code, ErrorCode::StaleSnapshot);
        // 状态不变:再敲一个字母再退回来,预编辑仍与模型一致。
        let r = letter(e, &self.id, 'a');
        assert_eq!(bare(&r.preedit), format!("{}a", self.rest));
        let r = key(e, &self.id, VK_BACKSPACE);
        assert_eq!(bare(&r.preedit), self.rest);
        let want: Vec<String> = expected_candidates(&self.rest).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts(&r), want);
        // 敲 a 再退格也换了快照:同步一下账。
        self.last_snapshot = self.last_snapshot.max(snapshot(&r));
        self.live_snapshot = snapshot(&r);
    }

    fn reset(&mut self, e: &Engine) {
        e.pinyin_reset(&self.id).expect("重置");
        self.account.discarded += self.rest.len();
        self.rest.clear();
        if self.live_snapshot != 0 {
            let err = e
                .pinyin_select(&self.id, self.live_snapshot, 0, SelectKey::Space as i32)
                .expect_err("重置之后旧快照必须作废");
            assert_eq!(err.code, ErrorCode::StaleSnapshot);
        }
        self.live_snapshot = 0;
        assert_eq!(code(&key(e, &self.id, VK_BACKSPACE)), PinyinCode::Unhandled, "重置之后没有组合可退");
    }
}

// ---------------------------------------------------------------------------
// 伪随机
// ---------------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn below(&mut self, n: usize) -> usize {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
    }
}

/// 输入偏向词表里有的拼音,这样选词、部分选词经常发生;偶尔来点随机字母。
fn next_letter(rng: &mut Rng, rest: &str) -> char {
    const WORDS: [&str; 5] = ["nihaoma", "shi", "haoma", "ni", "ma"];
    if rng.below(5) == 0 {
        return (b'a' + rng.below(26) as u8) as char;
    }
    let word = WORDS[rng.below(WORDS.len())];
    word.chars().nth(rest.len() % word.len()).unwrap()
}

fn run(seed: u64, ops: usize) {
    let e = engine();
    let mut rng = Rng::new(seed);
    let mut sessions = [Session::new("A"), Session::new("B")];
    for step in 0..ops {
        let s = &mut sessions[rng.below(2)]; // B7:两个会话交错,互不影响
        let roll = rng.below(100);
        match roll {
            0..=44 => {
                let c = next_letter(&mut rng, &s.rest);
                s.type_letter(&e, c);
            }
            45..=56 => s.backspace(&e),
            57..=62 => s.escape(&e),
            63..=67 => s.enter(&e),
            68..=70 => s.space(&e),
            71..=84 => {
                let n = expected_candidates(&s.rest).len();
                s.select(&e, rng.below(n + 2));
            }
            85..=90 => s.stale_select_is_rejected_and_changes_nothing(&e),
            91..=93 => s.reset(&e),
            _ => {
                // B6:回滚——退格 k 次再敲回去,预编辑和候选与之前一致。
                rollback_and_retype(&e, s, 1 + rng.below(4));
            }
        }
        for s in sessions.iter() {
            s.assert_balanced(&format!("种子 {seed} 第 {step} 步"));
        }
    }
}

/// 回滚(B6):退格 k 次,再把这 k 个字母敲回去,预编辑和候选必须与退格之前完全一致。
fn rollback_and_retype(e: &Engine, s: &mut Session, k: usize) {
    if s.rest.len() < 2 || s.last.is_none() {
        return;
    }
    let k = k.min(s.rest.len() - 1); // 至少留一个字母:删到空是另一回事,别处测
    let before = s.rest.clone();
    let before_state = s.last.clone();
    let tail = before[before.len() - k..].to_string();
    for _ in 0..k {
        s.backspace(e);
    }
    assert_eq!(s.rest, before[..before.len() - k]);
    for c in tail.chars() {
        s.type_letter(e, c);
    }
    assert_eq!(s.rest, before);
    assert_eq!(s.last, before_state, "回滚之后预编辑和候选必须回到原样(退格 {k} 次再敲回)");
}

#[test]
fn random_sessions_agree_with_the_remaining_pinyin_model() {
    for seed in 1..=300 {
        run(seed, 400);
    }
}

// ---------------------------------------------------------------------------
// 回滚:重置加重放、部分选词之后的恢复
// ---------------------------------------------------------------------------

#[test]
fn reset_and_replay_equals_a_fresh_session_for_any_dirty_state() {
    let e = engine();
    let targets = ["n", "ni", "nih", "nihao", "nihaom", "nihaoma", "shi", "xyz", "haoma", &"ni".repeat(40)];
    let dirt = ["", "zzzz", "nihxo", "mamamama", "nihaoma", "q"];
    for (t, target) in targets.iter().enumerate() {
        let fresh = type_text(&e, &format!("fresh-{t}"), target);
        for (d, junk) in dirt.iter().enumerate() {
            let id = format!("dirty-{t}-{d}");
            if !junk.is_empty() {
                let dirty = type_text(&e, &id, junk);
                let stale = snapshot(&dirty);
                // 再退一格,把状态弄得更脏,然后重置。
                key(&e, &id, VK_BACKSPACE);
                e.pinyin_reset(&id).expect("重置");
                if stale != 0 {
                    assert_eq!(
                        e.pinyin_select(&id, stale, 0, SelectKey::Space as i32).expect_err("旧快照作废").code,
                        ErrorCode::StaleSnapshot
                    );
                }
            }
            let replayed = type_text(&e, &id, target);
            assert_eq!(bare(&replayed.preedit), bare(&fresh.preedit), "{target}:预编辑(脏状态 {junk:?})");
            assert_eq!(texts(&replayed), texts(&fresh), "{target}:候选(脏状态 {junk:?})");
        }
    }
}

#[test]
fn backspacing_back_to_empty_and_retyping_reproduces_every_intermediate_state() {
    let e = engine();
    let target = "nihaoma";
    // 记下每个前缀的状态。
    let mut states = Vec::new();
    for n in 1..=target.len() {
        let r = type_text(&e, &format!("ref-{n}"), &target[..n]);
        states.push((bare(&r.preedit), texts(&r)));
    }
    // 打满,一路退到空,每一步都要与记下的前缀状态一致;再一路敲回去,同样一致。
    let id = "walk";
    type_text(&e, id, target);
    for n in (1..target.len()).rev() {
        let r = key(&e, id, VK_BACKSPACE);
        assert_eq!((bare(&r.preedit), texts(&r)), states[n - 1], "退到 {n} 个字母");
    }
    assert_eq!(code(&key(&e, id, VK_BACKSPACE)), PinyinCode::Cancelled);
    for n in 1..=target.len() {
        let r = letter(&e, id, target.chars().nth(n - 1).unwrap());
        assert_eq!((bare(&r.preedit), texts(&r)), states[n - 1], "敲回 {n} 个字母");
    }
}

#[test]
fn after_a_partial_select_edits_only_touch_the_rest_and_a_reset_forgets_everything() {
    let e = engine();
    let r = type_text(&e, "s", "nihaoma");
    // "nihaoma" 的候选:整段匹配的 你好吗、你号码 在前,最长真前缀 nihao 的 你好、拟好 在后。选 你好:消耗 nihao,剩 ma。
    let index = texts(&r).iter().position(|t| t == "你好").expect("有 你好") as u32;
    let partial = e.pinyin_select("s", snapshot(&r), index, SelectKey::Digit as i32).expect("选词");
    assert_eq!(code(&partial), PinyinCode::Committed);
    assert_eq!(partial.commit_text, "你好");
    let rest = bare(&partial.preedit);
    assert_eq!(rest, "ma");
    // 退格只改剩余拼音,已上屏的不会回来。
    let shorter = key(&e, "s", VK_BACKSPACE);
    assert_eq!(bare(&shorter.preedit), rest[..rest.len() - 1]);
    assert!(shorter.commit_text.is_empty());
    // 重置:什么都不留。
    e.pinyin_reset("s").expect("重置");
    assert_eq!(code(&key(&e, "s", VK_BACKSPACE)), PinyinCode::Unhandled);
    assert_eq!(bare(&type_text(&e, "s", "hao").preedit), "hao");
}

// ---------------------------------------------------------------------------
// 超长输入
// ---------------------------------------------------------------------------

#[test]
fn very_long_input_is_kept_letter_for_letter_and_backspaces_down_to_empty() {
    for n in [1usize, 63, 64, 65, 200, 1000, 2000] {
        let e = engine();
        let letters: String = "nihaomashi".chars().cycle().take(n).collect();
        let started = Instant::now();
        let r = type_text(&e, "long", &letters);
        assert_eq!(code(&r), PinyinCode::Composing, "{n}");
        assert_eq!(bare(&r.preedit), letters, "{n}:预编辑一个字母不少");

        // 回车上屏原始拼音:完整、不截断。
        let enter = key(&e, "long", VK_RETURN);
        assert_eq!(code(&enter), PinyinCode::Committed);
        assert_eq!(enter.commit_text, letters, "{n}:回车上屏的原始拼音完整");

        // 再打一遍,逐个退格:每一步预编辑都少一个字母,最后一次是 CANCELLED。
        type_text(&e, "long", &letters);
        for left in (1..n).rev() {
            let r = key(&e, "long", VK_BACKSPACE);
            assert_eq!(code(&r), PinyinCode::Composing);
            assert_eq!(bare(&r.preedit).len(), left, "{n}:退到 {left}");
        }
        assert_eq!(code(&key(&e, "long", VK_BACKSPACE)), PinyinCode::Cancelled, "{n}");
        assert_eq!(code(&key(&e, "long", VK_BACKSPACE)), PinyinCode::Unhandled, "{n}");

        // Esc 和重置:长组合也能整个丢掉。
        type_text(&e, "long", &letters);
        assert_eq!(code(&key(&e, "long", VK_ESCAPE)), PinyinCode::Cancelled);
        type_text(&e, "long", &letters);
        e.pinyin_reset("long").expect("重置");
        assert_eq!(code(&key(&e, "long", VK_ESCAPE)), PinyinCode::Unhandled);

        assert!(started.elapsed() < Duration::from_secs(20), "{n} 个字母用了 {:?}", started.elapsed());
    }
}

#[test]
fn a_long_composition_can_still_be_selected_from_and_finished() {
    let e = engine();
    // "nihaoma" 重复:只有开头能匹配词表,选词消耗开头,剩余拼音很长。
    let letters = format!("nihao{}", "x".repeat(300));
    let r = type_text(&e, "s", &letters);
    let index = texts(&r).iter().position(|t| t == "你好").expect("有 你好") as u32;
    let partial = e.pinyin_select("s", snapshot(&r), index, SelectKey::Digit as i32).expect("选词");
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(bare(&partial.preedit), "x".repeat(300), "剩余的 300 个字母原样留在预编辑里");
    let enter = key(&e, "s", VK_RETURN);
    assert_eq!(enter.commit_text, "x".repeat(300));
}
