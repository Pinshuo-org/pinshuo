//! Commit ledger (ADR 0062, phase 1; requirements C1 to C8 in `docs/testing/pinyin-input-requirements.md`).
//!
//! The ledger only records. Nothing here checks a visible behaviour: the commits themselves are the same as before, and the tests check what the ledger holds afterwards.
//! Voice reads the voice-suffix settings from `XDG_CONFIG_HOME`, so the one test that commits a voice result points that and the runtime directory at temporary ones first.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pinshuo_frontend_core::commit_ledger::{
    commit_text, records_in, CommitKind, CommitLedger, MAX_CODE_POINTS, MAX_ENTRIES,
};
use pinshuo_frontend_core::input_context::kind_only;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::{InputFieldKind, PinyinOutcome as Out};
use pinshuo_symbols::{PunctStyle, SymbolMode, SymbolWidth};

use common::host::{key_ok, open_ok, result, Ctx};
use voice_rig::{
    ev_draft, ev_final, push_close_session, push_open_session, push_speech_press_ok,
    push_speech_release_ok, Rig,
};

const WAIT: Duration = Duration::from_secs(5);

fn now() -> Instant {
    Instant::now()
}

/// The field kind the adapter reports through the input context (what `input_context::build` would send with collection on).
fn context(kind: InputFieldKind) -> pb::InputContext {
    pb::InputContext {
        app_id: "kate".to_string(),
        field_kind: kind as i32,
        before_cursor: String::new(),
    }
}

/// One commit of each kind, into an input context whose field is `Normal`. Used by the clear tests.
fn seed(session: &pinshuo_frontend_core::session::GatewaySession) {
    commit_text(
        session,
        CommitKind::Pinyin,
        InputFieldKind::Normal,
        "你",
        |_| {},
    );
    commit_text(
        session,
        CommitKind::Voice,
        InputFieldKind::Normal,
        "好",
        |_| {},
    );
    assert_eq!(session.ledger().len(), 2, "seeded");
}

// ---------------------------------------------------------------------------
// The ledger alone: order, caps, sensitivity (C1 to C4)
// ---------------------------------------------------------------------------

#[test]
fn entries_keep_order_and_kind() {
    let mut ledger = CommitLedger::new();
    assert!(ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "你", now()));
    assert!(ledger.record(CommitKind::Symbol, InputFieldKind::Normal, "，", now()));
    assert!(ledger.record(CommitKind::Panel, InputFieldKind::Normal, "你好", now()));
    assert!(ledger.record(
        CommitKind::Voice,
        InputFieldKind::Normal,
        "语音（后缀）",
        now()
    ));

    let texts: Vec<&str> = ledger.iter().map(|e| e.text()).collect();
    assert_eq!(texts, ["你", "，", "你好", "语音（后缀）"], "oldest first");
    let kinds: Vec<CommitKind> = ledger.iter().map(|e| e.kind()).collect();
    assert_eq!(
        kinds,
        [
            CommitKind::Pinyin,
            CommitKind::Symbol,
            CommitKind::Panel,
            CommitKind::Voice
        ]
    );
    assert_eq!(ledger.last().unwrap().text(), "语音（后缀）");
    assert_eq!(
        ledger.last_of(CommitKind::Voice).unwrap().text(),
        "语音（后缀）"
    );
    assert_eq!(
        ledger.last_of(CommitKind::Pinyin).unwrap().text(),
        "你",
        "the last pinyin commit, not the last entry"
    );
    assert_eq!(ledger.last().unwrap().field(), InputFieldKind::Normal);
}

#[test]
fn entry_count_is_capped_at_32() {
    assert_eq!(MAX_ENTRIES, 32, "the cap in ADR 0062 item 2");
    let mut ledger = CommitLedger::new();
    for i in 0..40u32 {
        let text = char::from_u32(0x4e00 + i).unwrap().to_string();
        assert!(ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, &text, now()));
    }
    assert_eq!(ledger.len(), 32);
    assert_eq!(ledger.code_points(), 32);
    assert_eq!(
        ledger.iter().next().unwrap().text(),
        char::from_u32(0x4e00 + 8).unwrap().to_string(),
        "the eight oldest were dropped"
    );
    assert_eq!(
        ledger.last().unwrap().text(),
        char::from_u32(0x4e00 + 39).unwrap().to_string()
    );
}

#[test]
fn code_points_are_capped_at_256_chars_not_bytes() {
    assert_eq!(MAX_CODE_POINTS, 256, "the cap in ADR 0062 item 2");
    let mut ledger = CommitLedger::new();

    // 256 three-byte characters: 768 bytes, but exactly at the cap in code points, so it is kept.
    let han = "字".repeat(256);
    assert_eq!(han.len(), 768);
    assert!(ledger.record(CommitKind::Voice, InputFieldKind::Normal, &han, now()));
    assert_eq!((ledger.len(), ledger.code_points()), (1, 256));

    // One more code point: the older entry goes to make room.
    assert!(ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "a", now()));
    assert_eq!((ledger.len(), ledger.code_points()), (1, 1));

    // Eight entries of 30 code points fill 240; the ninth does not fit, so the oldest goes.
    let mut ledger = CommitLedger::new();
    for _ in 0..9 {
        assert!(ledger.record(
            CommitKind::Panel,
            InputFieldKind::Normal,
            &"字".repeat(30),
            now()
        ));
    }
    assert_eq!((ledger.len(), ledger.code_points()), (8, 240));

    // Mixed text: 200 Han and 56 ASCII letters is 256 code points and is kept.
    let mut ledger = CommitLedger::new();
    let mixed = "字".repeat(200) + &"a".repeat(56);
    assert!(ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, &mixed, now()));
    assert_eq!(ledger.code_points(), 256);
}

#[test]
fn a_text_over_the_cap_clears_the_ledger() {
    let mut ledger = CommitLedger::new();
    assert!(ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "你", now()));
    // 257 code points cannot be kept at all. The older "你" must not now look like the latest commit, so the ledger is emptied.
    assert!(!ledger.record(
        CommitKind::Voice,
        InputFieldKind::Normal,
        &"字".repeat(257),
        now()
    ));
    assert!(ledger.is_empty());
    assert_eq!(ledger.code_points(), 0);
    assert!(ledger.last().is_none());
}

#[test]
fn an_empty_text_changes_nothing() {
    let mut ledger = CommitLedger::new();
    ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "你", now());
    assert!(!ledger.record(CommitKind::Voice, InputFieldKind::Normal, "", now()));
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger.last().unwrap().text(), "你");
}

#[test]
fn unknown_and_sensitive_fields_record_nothing() {
    assert!(records_in(InputFieldKind::Normal));
    assert!(records_in(InputFieldKind::Url));
    assert!(records_in(InputFieldKind::Email));
    assert!(records_in(InputFieldKind::Number));
    assert!(records_in(InputFieldKind::Terminal));
    assert!(
        !records_in(InputFieldKind::Unspecified),
        "unknown is not known to be safe"
    );
    assert!(!records_in(InputFieldKind::Sensitive));

    let mut ledger = CommitLedger::new();
    for field in [InputFieldKind::Unspecified, InputFieldKind::Sensitive] {
        assert!(
            !ledger.record(CommitKind::Voice, field, "密码", now()),
            "{field:?}"
        );
        assert!(ledger.is_empty(), "{field:?} leaves no entry");
    }

    // A commit that is not recorded also clears the older entries (see CommitLedger::record).
    ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "你", now());
    ledger.record(CommitKind::Pinyin, InputFieldKind::Sensitive, "密码", now());
    assert!(
        ledger.is_empty(),
        "the older entry does not look like the most recent commit"
    );
}

#[test]
fn unknown_and_sensitive_commits_still_reach_the_framework() {
    // The ledger changes what is remembered, not what is committed.
    let c = Ctx::new();
    c.ctl
        .set_input_context(kind_only(InputFieldKind::Sensitive));
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(
        *c.host.commits.borrow(),
        vec!["你".to_string()],
        "the commit is handed to the framework"
    );
    assert!(
        c.session.ledger().is_empty(),
        "but a sensitive field records nothing"
    );
}

#[test]
fn pinyin_without_a_reported_field_kind_records_nothing() {
    // With PINSHUO_CONTEXT off, the adapter sends no context for an ordinary field (only a sensitive one has a context), so there is no kind to record under.
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(*c.host.commits.borrow(), vec!["你".to_string()]);
    assert!(c.session.ledger().is_empty());
}

// ---------------------------------------------------------------------------
// Every commit site (C1, C8)
// ---------------------------------------------------------------------------

#[test]
fn each_commit_site_records_its_kind() {
    // Pinyin, classic path: a Gateway commit.
    let c = Ctx::new();
    c.ctl
        .set_input_context(Some(context(InputFieldKind::Normal)));
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    {
        let ledger = c.session.ledger();
        let last = ledger.last().expect("the pinyin commit is recorded");
        assert_eq!(
            (last.text(), last.kind(), last.field()),
            ("你", CommitKind::Pinyin, InputFieldKind::Normal)
        );
    }

    // Symbol with no composition: full-width comma, converted by the core and committed by it.
    let c = Ctx::new();
    c.ctl
        .set_input_context(Some(context(InputFieldKind::Normal)));
    c.ctl.set_symbol_source(Rc::new(|| SymbolMode {
        width: SymbolWidth::Full,
        punct: PunctStyle::Chinese,
    }));
    assert!(c.press("comma"));
    assert_eq!(*c.host.commits.borrow(), vec!["，".to_string()]);
    assert_eq!(
        c.session
            .ledger()
            .last_of(CommitKind::Symbol)
            .unwrap()
            .text(),
        "，"
    );

    // Panel input (streaming segmented input): "ni hao", choose the second candidate of "hao", then Enter commits "你号".
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.ctl
        .set_input_context(Some(context(InputFieldKind::Normal)));
    assert!(c.ctl.set_streaming(true));
    type_text(&c, "ni hao");
    let ni = resolve_of(&c, "ni");
    let hao = resolve_of(&c, "hao");
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 1, &["你", "尼", "泥"]));
    c.gw.push_pinyin_event(resolved(hao.0, hao.1, 2, &["好", "号", "浩"]));
    assert!(c
        .host
        .pump_until(WAIT, || c.ctl.view().page.texts == ["好", "号", "浩"]));
    assert!(c.press("2"));
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec!["你号".to_string()]);
    let ledger = c.session.ledger();
    let last = ledger.last().expect("the panel commit is recorded");
    assert_eq!((last.text(), last.kind()), ("你号", CommitKind::Panel));
    assert_eq!(ledger.len(), 1, "one commit, one entry");
}

#[test]
fn ledger_text_never_reaches_the_log() {
    let c = Ctx::new();
    c.ctl
        .set_input_context(Some(context(InputFieldKind::Normal)));
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "秘密文字", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(c.session.ledger().last().unwrap().text(), "秘密文字");

    // The ledger is only read, never logged: every line the framework saw is free of the text.
    let logs = c.host.all_logs();
    assert!(
        !logs.is_empty(),
        "the input context summary is logged, so the check is not vacuous"
    );
    for line in &logs {
        assert!(
            !line.contains("秘密"),
            "log line carries committed text: {line}"
        );
    }
}

#[test]
fn debug_output_hides_the_text() {
    let mut ledger = CommitLedger::new();
    ledger.record(CommitKind::Voice, InputFieldKind::Normal, "机密内容", now());
    let shown = format!("{:?} {:?}", ledger, ledger.last().unwrap());
    assert!(!shown.contains("机密"), "{shown}");
    assert!(
        shown.contains("code_points"),
        "lengths are still shown: {shown}"
    );
}

// ---------------------------------------------------------------------------
// Clears (C6)
// ---------------------------------------------------------------------------

#[test]
fn focus_out_clears() {
    // Pinyin: the adapter releases the controller on focus out.
    let c = Ctx::new();
    seed(&c.session);
    c.ctl.release();
    assert!(c.session.ledger().is_empty(), "pinyin focus out");

    // Voice: focus out shuts voice down.
    let r = Rig::new();
    seed(&r.session);
    r.voice.shutdown();
    assert!(r.session.ledger().is_empty(), "voice focus out");
}

#[test]
fn application_reset_clears() {
    let c = Ctx::new();
    seed(&c.session);
    c.ctl.reset_by_application();
    assert!(c.session.ledger().is_empty(), "pinyin reset");

    // Voice reset clears even when voice is not in progress (it then does nothing else).
    let r = Rig::new();
    seed(&r.session);
    assert!(!r.voice.active());
    r.voice.reset_by_application();
    assert!(r.session.ledger().is_empty(), "voice reset");
}

#[test]
fn caret_move_clears() {
    // Caret move is reported by the framework for the input context (pinyin's adapter path). An insertion can move the caret too; the window for that is decision B, tested in `commit_ledger_read.rs` (the default, zero, is this clearing).
    let c = Ctx::new();
    seed(&c.session);
    c.ctl.caret_moved();
    assert!(c.session.ledger().is_empty());
}

#[test]
fn session_close_clears() {
    let c = Ctx::new();
    seed(&c.session);
    c.session.close(false);
    assert!(c.session.ledger().is_empty(), "close");

    seed(&c.session);
    c.session.forget();
    assert!(
        c.session.ledger().is_empty(),
        "the Gateway forgot the session"
    );
}

// ---------------------------------------------------------------------------
// Voice, with the suffix (C5, C7)
// ---------------------------------------------------------------------------

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

#[test]
fn voice_commits_are_recorded_as_committed() {
    // The suffix is read from the configuration and runtime directories: point both at temporary ones, so nothing of the developer's machine is read. No other test in this binary commits a voice result.
    let config = tempfile::tempdir().unwrap();
    let dir = config.path().join("pinshuo");
    fs::create_dir_all(&dir).unwrap();
    let runtime = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    std::env::set_var("XDG_RUNTIME_DIR", runtime.path());

    let r = Rig::new();
    // The adapter reports an ordinary field. The test host starts out unknown, which records nothing (C4), so the field is set first.
    r.host.field_kind.set(InputFieldKind::Normal);
    push_open_session(&r.gw, "ledger-voice");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    r.gw.push_event(ev_draft("你好"));
    assert!(r.pump_until(|| r.host.preedit() == "你好"));
    assert!(r.voice.released());

    // Suffix off (no file): the text is recorded as it is.
    r.gw.push_event(ev_final("你好。"));
    assert!(r.pump_until(|| r.host.commits().len() == 1));
    assert_eq!(
        r.session
            .ledger()
            .last_of(CommitKind::Voice)
            .unwrap()
            .text(),
        "你好。"
    );

    // Suffix on: the ledger holds the text as committed, suffix included, and the commit is the same string.
    write(&dir, "voice-suffix-enabled", "on\n");
    write(&dir, "voice-suffix-text", "这段信息来自于语音识别");
    r.gw.push_event(ev_final("再见。"));
    assert!(r.pump_until(|| r.host.commits().len() == 2));
    assert_eq!(r.host.commits()[1], "再见。（这段信息来自于语音识别）");
    {
        let ledger = r.session.ledger();
        let last = ledger.last().unwrap();
        assert_eq!(
            (last.text(), last.kind()),
            ("再见。（这段信息来自于语音识别）", CommitKind::Voice)
        );
        assert_eq!(last.field(), InputFieldKind::Normal);
    }

    // A sensitive field at commit time: the commit is still made as before (this phase changes no behaviour), but nothing is recorded, and what was recorded before is gone.
    r.host.field_kind.set(InputFieldKind::Sensitive);
    r.gw.push_event(ev_final("密码"));
    assert!(r.pump_until(|| r.host.commits().len() == 3));
    assert!(
        r.session.ledger().is_empty(),
        "a sensitive commit leaves no entry"
    );

    // Log privacy for the voice path: the recognised text and the suffix never reach the log.
    assert!(!r.host.log_contains("你好。"));
    assert!(!r.host.log_contains("这段信息来自于语音识别"));
    assert!(!r.host.log_contains("再见"));
}

// ---------------------------------------------------------------------------
// Source guard (C8)
// ---------------------------------------------------------------------------

/// Every call into the framework's commit (`.commit(`) in the core source is one of the known calls, and each of them goes through `commit_text`.
/// `segment_input.rs` calls the streaming host (a `PinyinHost`), which records; it is the only exception and is listed by name.
#[test]
fn every_commit_call_goes_through_the_helper() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let helper_closure = "commit_text(&";
    let mut through_helper = 0;
    let mut exceptions = 0;
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).unwrap();
        for (number, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") || !line.contains(".commit(") {
                continue;
            }
            let where_ = format!("{name}:{}", number + 1);
            if line.contains("|text| self.host.commit(text)") {
                // The framework is called only as the closure given to commit_text, on the same line.
                assert!(
                    line.contains(helper_closure),
                    "{where_}: the framework commit is not inside commit_text"
                );
                through_helper += 1;
            } else if name == "segment_input.rs"
                && line.contains("Effect::Commit(text) => self.host.commit(&text)")
            {
                exceptions += 1;
            } else {
                panic!("{where_}: a commit call that does not go through commit_text: {line}");
            }
        }
    }
    assert_eq!(
        through_helper, 4,
        "pinyin apply, symbol, streaming host, voice"
    );
    assert_eq!(
        exceptions, 1,
        "segment_input's effect, which calls the streaming host"
    );
}

// ---------------------------------------------------------------------------
// Helpers for the panel path (copied from streaming_pinyin.rs, which keeps its own)
// ---------------------------------------------------------------------------

fn type_text(c: &Ctx, text: &str) {
    for ch in text.chars() {
        let name = if ch == ' ' {
            "space".to_string()
        } else {
            ch.to_string()
        };
        assert!(c.press(&name), "key {name} should be consumed");
    }
}

fn resolve_of(c: &Ctx, letters: &str) -> (u64, u64) {
    assert!(
        c.host.pump_until(WAIT, || c
            .gw
            .calls_of("PinyinResolve")
            .iter()
            .any(|r| r.letters == letters)),
        "{letters} request should arrive"
    );
    let call =
        c.gw.calls_of("PinyinResolve")
            .into_iter()
            .rev()
            .find(|r| r.letters == letters)
            .expect("a request exists");
    (call.segment_id, call.revision)
}

fn resolved(segment_id: u64, revision: u64, snapshot: u64, texts: &[&str]) -> pb::PinyinEvent {
    pb::PinyinEvent {
        seq: 0,
        event: Some(pb::pinyin_event::Event::SegmentResolved(
            pb::PinyinSegmentResolved {
                segment_id,
                revision,
                snapshot,
                texts: texts.iter().map(|t| t.to_string()).collect(),
                lanes: Vec::new(),
                consumed: Vec::new(),
                done: true,
            },
        )),
    }
}
