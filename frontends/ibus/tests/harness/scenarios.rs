//! Scenarios. Ported one by one from the old C++ harness (`ibus-harness.cpp`, removed along with the C++ engine); the assertions and strings are unchanged. `pinyin-during-voice-stream` is new.

use std::sync::atomic::Ordering;

use pinshuo_ibus::ffi::{IBUS_CONTROL_MASK, IBUS_KEY_ALT_R, IBUS_KEY_ESCAPE, IBUS_KEY_RETURN, IBUS_KEY_SHIFT_L, IBUS_SHIFT_MASK};
use pinshuo_proto::client as pb;

use crate::script::*;
use crate::{check, Ctx};

const KEY_A: u32 = 0x61;
const KEY_N: u32 = 0x6e;
const KEY_1: u32 = 0x31;
const KEY_2: u32 = 0x32;
const KEY_SPACE: u32 = 0x20;
const KEY_RETURN: u32 = 0xff0d;
const KEY_TAB: u32 = 0xff09;
const KEY_DOWN: u32 = 0xff54;

pub struct Scenario {
    pub name: &'static str,
    pub run: fn(&Ctx),
    /// Starts a fake UI helper process.
    pub helper: bool,
}

const fn s(name: &'static str, run: fn(&Ctx)) -> Scenario {
    Scenario { name, run, helper: false }
}
const fn with_helper(name: &'static str, run: fn(&Ctx)) -> Scenario {
    Scenario { name, run, helper: true }
}

pub const ALL: &[Scenario] = &[
    s("voice-hold-release", voice_hold_release),
    s("voice-pass-through", voice_pass_through),
    s("voice-continuous", voice_continuous),
    s("voice-stop-key", voice_stop_key),
    s("voice-tap", voice_tap),
    s("voice-cancel", voice_cancel),
    s("pinyin-compose", pinyin_compose),
    s("pinyin-blocks-voice", pinyin_blocks_voice),
    s("focus-out", focus_out),
    s("shared-session", shared_session),
    s("pinyin-during-voice-stream", pinyin_during_voice_stream),
    with_helper("voice-ui-panel", voice_ui_panel),
    s("voice-choice-keys", voice_choice_keys),
    s("voice-choice-esc", voice_choice_esc),
    with_helper("voice-choice-ui", voice_choice_ui),
    with_helper("toolbar-engine", toolbar_engine),
    with_helper("toolbar-voice-engine", toolbar_voice_engine),
    with_helper("toolbar-disable", toolbar_disable),
    with_helper("toolbar-unsupported", toolbar_unsupported),
];

fn preedit(c: &Ctx) -> String {
    c.app.seen.borrow().preedit.clone()
}
fn commits(c: &Ctx) -> Vec<String> {
    c.app.seen.borrow().commits.clone()
}
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
fn wait_preedit(c: &Ctx, text: &str) -> bool {
    c.app.pump_until(|| c.app.seen.borrow().preedit == text, 4000)
}
fn wait_committed_and_cleared(c: &Ctx) -> bool {
    c.app.pump_until(
        || {
            let seen = c.app.seen.borrow();
            !seen.commits.is_empty() && seen.preedit.is_empty()
        },
        4000,
    )
}

// Voice engine: hold, release, draft, final commit.
fn voice_hold_release(c: &Ctx) {
    open_session(&c.gw, "ib-1");
    speech_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");

    check(c.app.press(IBUS_KEY_ALT_R, 0), "Alt_R press is consumed and starts voice");
    check(c.gw.count("SpeechPress") == 1, "SpeechPress is called once");
    check(preedit(c).is_empty(), "nothing is drawn at the instant of the press (a tap must not flash)");
    check(wait_preedit(c, "正在聆听..."), "the listening indicator appears once the key is held past the delay");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "Alt_R release is consumed and sends SpeechRelease");
    check(c.gw.count("SpeechRelease") == 1, "SpeechRelease is called once");

    c.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    c.gw.push_event(ev_draft("你好草稿"));
    check(wait_preedit(c, "你好草稿"), "the draft arrives as preedit");
    c.gw.push_event(ev_final("你好世界"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(wait_committed_and_cleared(c), "the final result is committed and the preedit cleared");
    check(commits(c) == strings(&["你好世界"]), "the committed text is the final result");
}

// The voice engine passes all other keys through and does not touch the Gateway: normal typing is unaffected.
fn voice_pass_through(c: &Ctx) {
    open_session(&c.gw, "ib-pass");
    speech_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");
    // Control: the engine really is online. Without this, "all keys pass through" would also pass when the engine never started.
    check(c.app.press(IBUS_KEY_ALT_R, 0), "control: the engine is running and consumes the voice key");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "control: and its release");
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(c.gw.count("SpeechPress") == 1, "control: SpeechPress was sent");
    c.app.pump(300);
    check(!c.app.press(KEY_A, 0), "letter a is not consumed");
    check(!c.app.press(KEY_N, 0), "letter n is not consumed");
    check(!c.app.press(KEY_SPACE, 0), "space is not consumed");
    check(!c.app.press(KEY_RETURN, 0), "Return is not consumed");
    check(!c.app.release(KEY_A, 0), "a key release is not consumed");
    check(!c.app.press(IBUS_KEY_ALT_R, IBUS_SHIFT_MASK), "the voice key with Shift held is not consumed");
    check(c.gw.count("PinyinKey") == 0 && c.gw.count("PinyinSelect") == 0, "no pinyin request reaches the Gateway");
    check(commits(c).is_empty() && preedit(c).is_empty(), "nothing is committed or drawn");
}

// Continuous recording (decision 0078): a tap with Ctrl starts it, sentences are committed while it runs, the next tap ends it.
fn voice_continuous(c: &Ctx) {
    open_session(&c.gw, "ib-cont");
    speech_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");
    check(c.app.press(IBUS_KEY_ALT_R, IBUS_CONTROL_MASK), "Ctrl with the voice key is consumed");
    check(c.gw.count("SpeechPress") == 0, "nothing starts before the release");
    check(c.app.release(IBUS_KEY_ALT_R, IBUS_CONTROL_MASK), "and its release");
    check(c.gw.count("SpeechPress") == 1, "the release starts the recording");
    c.gw.push_event(ev_final("第一句"));
    c.app.pump(500);
    check(commits(c) == strings(&["第一句"]), "a sentence is committed while recording goes on");
    check(c.gw.count("SpeechRelease") == 0, "and does not end it");
    check(!c.app.press(IBUS_KEY_ESCAPE, 0), "Esc goes to the application");
    check(c.app.press(IBUS_KEY_ALT_R, 0) && c.app.release(IBUS_KEY_ALT_R, 0), "a plain tap ends it");
    check(c.gw.count("SpeechRelease") == 1, "SpeechRelease reached the Gateway");
    c.gw.push_event(ev_final("第二句"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    c.app.pump(500);
    check(commits(c) == strings(&["第一句", "第二句"]), "the last sentence is committed too");
    check(preedit(c).is_empty(), "the preedit is cleared");
}

// Stop keys (decision 0081): Return ends a continuous recording and is kept from the application.
fn voice_stop_key(c: &Ctx) {
    open_session(&c.gw, "ib-stop");
    speech_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");
    check(!c.app.press(IBUS_KEY_RETURN, 0), "Return with no recording goes to the application");
    c.app.release(IBUS_KEY_RETURN, 0);
    c.app.press(IBUS_KEY_ALT_R, IBUS_CONTROL_MASK);
    c.app.release(IBUS_KEY_ALT_R, IBUS_CONTROL_MASK);
    check(!c.app.press(IBUS_KEY_RETURN, IBUS_SHIFT_MASK), "Shift+Return goes to the application");
    c.app.release(IBUS_KEY_RETURN, IBUS_SHIFT_MASK);
    check(c.gw.count("SpeechRelease") == 0, "and does not end the recording");
    check(c.app.press(IBUS_KEY_RETURN, 0) && c.app.release(IBUS_KEY_RETURN, 0), "Return is consumed");
    check(c.gw.count("SpeechRelease") == 1, "SpeechRelease reached the Gateway");
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    c.app.pump(500);
    check(!c.app.press(IBUS_KEY_RETURN, 0), "afterwards Return is the application's again");
}

// Tap: the recording request is still sent, but not a single character may flash.
fn voice_tap(c: &Ctx) {
    open_session(&c.gw, "ib-tap");
    speech_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");
    check(c.app.press(IBUS_KEY_ALT_R, 0), "press is consumed");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "a quick release is consumed");
    c.gw.push_event(ev_phase(pb::SpeechPhase::Listening));
    c.gw.push_event(ev_no_speech());
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    c.app.pump(600);
    check(c.app.seen.borrow().shown_preedits.is_empty(), "a tap never shows any text, not even a hint");
    check(commits(c).is_empty(), "a tap commits nothing");
}

// Esc cancels.
fn voice_cancel(c: &Ctx) {
    open_session(&c.gw, "ib-cancel");
    speech_press_ok(&c.gw);
    speech_cancel_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");
    check(c.app.press(IBUS_KEY_ALT_R, 0), "press starts voice");
    check(wait_preedit(c, "正在聆听..."), "the listening indicator appears");
    check(c.app.press(IBUS_KEY_ESCAPE, 0), "Esc is consumed while voice is active");
    check(c.gw.count("SpeechCancel") == 1, "SpeechCancel is called once");
    check(preedit(c).is_empty(), "the indicator is cleared");
}

// Pinshuo engine: letters start a composition, the candidate table holds only the page the Gateway sent, and a number key selects a word to commit.
fn pinyin_compose(c: &Ctx) {
    open_session(&c.gw, "ib-py");
    composing(&c.gw, "n", &["那", "哪", "呢", "拿", "内"]);
    select_committed(&c.gw, "哪");
    close_session(&c.gw);
    c.app.set_engine("pinshuo");
    check(c.app.press(KEY_N, 0), "letter n starts a composition and is consumed");
    check(preedit(c) == "n", "the preedit shows n");
    check(c.app.seen.borrow().lookup == strings(&["那", "哪", "呢", "拿", "内"]), "the lookup table shows the Gateway's page");
    check(c.app.press(KEY_2, 0), "digit 2 selects the second candidate");
    check(c.gw.count("PinyinSelect") == 1, "PinyinSelect is called once");
    check(commits(c) == strings(&["哪"]), "the selected candidate is committed");
    check(preedit(c).is_empty() && c.app.seen.borrow().lookup.is_empty(), "the preedit and the lookup table are cleared");
    check(!c.app.press(KEY_SPACE, 0), "with no composition, space goes to the application");
    check(!c.app.press(KEY_1, 0), "with no composition, a digit goes to the application");
}

// Pinshuo engine: letters with Ctrl go back to the app; a voice key pressed during a pinyin composition goes back to the app, and no SpeechPress is sent.
fn pinyin_blocks_voice(c: &Ctx) {
    open_session(&c.gw, "ib-excl");
    composing(&c.gw, "n", &["那", "哪", "呢", "拿", "内"]);
    reset_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo");
    check(!c.app.press(KEY_N, IBUS_CONTROL_MASK), "Ctrl+n goes to the application");
    check(c.gw.count("PinyinKey") == 0, "Ctrl+n sends nothing");
    check(c.app.press(KEY_N, 0), "letter n starts a composition");
    check(!c.app.press(IBUS_KEY_ALT_R, 0), "the voice key during a composition goes to the application");
    check(c.gw.count("SpeechPress") == 0, "SpeechPress is not called while composing");
    check(preedit(c) == "n", "the pinyin preedit stays intact");
}

// Focus-out: the pinyin composition gets PinyinReset first, then CloseSession (in request arrival order).
fn focus_out(c: &Ctx) {
    open_session(&c.gw, "ib-focus");
    composing(&c.gw, "n", &["那", "哪", "呢", "拿", "内"]);
    reset_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo");
    check(c.app.press(KEY_N, 0), "letter n starts a composition");
    c.app.focus_out();
    check(c.app.pump_until(|| c.gw.count("CloseSession") == 1, 4000), "focus out closes the session");
    let (mut reset_seq, mut close_seq) = (0, 0);
    for call in c.gw.calls() {
        if call.method == "PinyinReset" {
            reset_seq = call.seq;
        }
        if call.method == "CloseSession" {
            close_seq = call.seq;
        }
    }
    check(reset_seq != 0 && reset_seq < close_seq, "PinyinReset comes before CloseSession");
    check(preedit(c).is_empty() && c.app.seen.borrow().lookup.is_empty(), "the composition is cleared");
}

// Pinyin and voice share one session: voice first, then pinyin, with only one OpenSession. The voice SessionEvents stream is still open at this point, and the synchronous pinyin PinyinKey still returns within its deadline.
fn shared_session(c: &Ctx) {
    open_session(&c.gw, "ib-shared");
    speech_ok(&c.gw);
    composing(&c.gw, "n", &["那", "哪", "呢", "拿", "内"]);
    close_session(&c.gw);
    c.app.set_engine("pinshuo");
    check(c.app.press(IBUS_KEY_ALT_R, 0), "voice starts");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "voice key released");
    c.gw.push_event(ev_final("语音文本"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(wait_committed_and_cleared(c), "the voice result is committed");
    check(c.app.press(KEY_N, 0), "pinyin works right after voice");
    check(c.gw.count("OpenSession") == 1, "pinyin reuses the session opened for voice");
    check(preedit(c) == "n", "the pinyin preedit is drawn");
}

// A synchronous PinyinKey (blocks the main thread, with a timeout) coexisting with the long-lived SessionEvents stream: first run one voice round, so the session and the event stream both exist;
// then have the Gateway answer one PinyinKey slowly (300 ms, below the 700 ms timeout), while a background thread keeps pushing events into the stream.
// To verify: the call does not deadlock or time out (called once, preedit drawn), events pushed during the slow reply are neither lost nor garbling the pinyin display, and the stream keeps working afterwards.
fn pinyin_during_voice_stream(c: &Ctx) {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    open_session(&c.gw, "ib-coexist");
    speech_ok(&c.gw);
    c.gw.pinyin_key.push(
        crate::fake_gateway::Scripted::ok(pb::PinyinKeyResponse {
            outcome: Some(pb::pinyin_key_response::Outcome::Result(pb::PinyinResult {
                code: pb::PinyinOutcome::Composing as i32,
                preedit: "n".to_string(),
                cursor: 1,
                page: Some(pb::CandidatePage { snapshot: 1, page_count: 1, page_size: 5, total: 2, texts: strings(&["那", "哪"]), ..Default::default() }),
                ..Default::default()
            })),
        })
        .delayed(Duration::from_millis(300)),
    );
    composing(&c.gw, "n", &["那", "哪"]);
    close_session(&c.gw);
    c.app.set_engine("pinshuo");

    // Run one full voice round first; the event stream stays open from then on.
    check(c.app.press(IBUS_KEY_ALT_R, 0), "voice starts");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "voice key released");
    c.gw.push_event(ev_final("先说一句"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(wait_committed_and_cleared(c), "the voice result is committed (the event stream is up)");

    // The background thread keeps pushing events while PinyinKey blocks the main thread; the stream's thread receives them and hands them to the main thread, so they are only processed after PinyinKey returns.
    let stop = AtomicBool::new(false);
    let pushed = std::sync::atomic::AtomicUsize::new(0);
    let started = Instant::now();
    let gw = &c.gw; // only the fake Gateway is lent to the thread: GLib objects in Ctx cannot cross threads
    let (stop_ref, pushed_ref) = (&stop, &pushed);
    let handled = std::thread::scope(|scope| {
        scope.spawn(move || {
            while !stop_ref.load(Ordering::SeqCst) {
                gw.push_event(ev_lanes(&[("doubao", "无关的草稿")]));
                pushed_ref.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let handled = c.app.press(KEY_N, 0);
        stop.store(true, Ordering::SeqCst);
        handled
    });
    let elapsed = started.elapsed();
    check(handled, "letter n is consumed while the event stream is busy");
    check(c.gw.count("PinyinKey") == 1, "PinyinKey was called exactly once (no timeout, no retry)");
    check(elapsed >= Duration::from_millis(280) && elapsed < Duration::from_millis(1500), "the slow PinyinKey took its 300 ms and the key returned (no deadlock)");
    check(pushed.load(Ordering::SeqCst) >= 15, "events kept flowing from the Gateway while the main thread was blocked");
    check(c.app.pump_until(|| preedit(c) == "n", 2000), "the pinyin preedit is drawn after the event burst is processed");
    c.app.pump(300);
    check(preedit(c) == "n", "the leftover voice events did not overwrite the pinyin preedit");
    check(c.app.seen.borrow().commits == strings(&["先说一句"]), "no stray commit came from the leftover events");
    // The stream is still alive: later pinyin keys are still answered.
    check(c.app.press(KEY_N, 0), "pinyin still works afterwards");
    check(c.gw.count("PinyinKey") == 2, "the second PinyinKey went through");
    check(c.gw.count("OpenSession") == 1, "the same session served voice and both pinyin keys");
}

// Standalone voice view (decisions 0005, 0006): when the helper is running, the voice panel is drawn inside it, and the preedit is not taken over.
// The engine process is started by the daemon; the helper's socket is at the default location ($XDG_RUNTIME_DIR/pinshuo-ui.sock).
fn voice_ui_panel(c: &Ctx) {
    let helper = c.helper();
    open_session(&c.gw, "ib-ui");
    speech_press_ok(&c.gw); // warm-up tap
    speech_release_ok(&c.gw);
    speech_ok(&c.gw); // the real round
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");

    // One tap makes the engine process connect to the helper (every press warms the connection); the tap draws nothing.
    check(c.app.press(IBUS_KEY_ALT_R, 0), "a warm-up tap: press is consumed");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "a warm-up tap: release is consumed");
    check(c.app.pump_until(|| helper.hello_count() >= 1, 6000), "the engine process connected to the helper");
    c.gw.push_event(ev_phase(pb::SpeechPhase::Listening));
    c.gw.push_event(ev_no_speech());
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended)); // the tap's round ends here; the next press starts a new round
    c.app.pump(500);
    check(c.app.seen.borrow().shown_preedits.is_empty(), "the warm-up tap drew nothing");

    check(c.app.press(IBUS_KEY_ALT_R, 0), "Alt_R press starts voice");
    check(c.app.pump_until(|| helper.scene_count() >= 1, 4000), "the helper got the listening scene");
    c.app.pump(300); // before the fake helper replies SHOWN, the preedit must not be drawn first either (7f10dcf: no flicker when the helper works)
    check(c.app.seen.borrow().preedit.is_empty(), "the preedit stays empty while the helper shows the panel");
    check(c.app.seen.borrow().shown_preedits.is_empty(), "the preedit never flashed before the helper replied SHOWN");
    check(c.app.release(IBUS_KEY_ALT_R, 0), "Alt_R release is consumed");
    c.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    c.gw.push_event(ev_draft("你好草稿"));
    check(c.app.pump_until(|| helper.any_content_in("你好草稿"), 4000), "the draft reaches the helper");
    check(preedit(c).is_empty(), "the draft is not drawn as preedit");
    c.gw.push_event(ev_final("你好世界"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(
        c.app.pump_until(
            || {
                let all = helper.scenes();
                !commits(c).is_empty() && all.last().is_some_and(|scene| !scene.has_voice)
            },
            4000,
        ),
        "the final result is committed and the panel is hidden",
    );
    check(commits(c) == strings(&["你好世界"]), "the committed text is the final result");
    check(!c.app.seen.borrow().shown_preedits.iter().any(|p| p == "你好草稿"), "the draft was never drawn as preedit");
}

// Choice card open: the engine takes the keys first (they are not given to pinyin): Down and Shift+Tab move, modifier keys pass through, letters are swallowed (pinyin does not compose),
// number 2 confirms item 2, and later keys are swallowed; SpeechFinal commits.
fn voice_choice_keys(c: &Ctx) {
    open_session(&c.gw, "ib-choice");
    speech_press_ok(&c.gw);
    for _ in 0..3 {
        choose_ok(&c.gw); // MOVE twice, CONFIRM once
    }
    close_session(&c.gw);
    c.app.set_engine("pinshuo");

    check(c.app.press(IBUS_KEY_ALT_R, 0), "Alt_R press starts voice in the pinshuo engine");
    c.gw.push_event(ev_lanes(&two_items()));
    c.gw.push_event(ev_choice(7, &two_items(), 0));
    check(wait_preedit(c, "[1 豆包:你好]  2 讯飞:你号"), "the choice is drawn in the preedit");
    check(c.app.press(KEY_DOWN, 0), "Down is consumed while choosing");
    check(preedit(c) == "1 豆包:你好  [2 讯飞:你号]", "Down moves the highlight at once");
    check(c.app.press(KEY_TAB, IBUS_SHIFT_MASK), "Shift+Tab is consumed while choosing");
    check(preedit(c) == "[1 豆包:你好]  2 讯飞:你号", "Shift+Tab moves the highlight back");
    check(!c.app.press(IBUS_KEY_SHIFT_L, 0), "a bare modifier passes to the application");
    check(c.app.press(KEY_A, 0), "a letter is swallowed while choosing");
    check(c.gw.count("PinyinKey") == 0, "the letter never reaches the pinyin side");
    check(c.app.press(KEY_2, 0), "digit 2 is consumed");
    check(c.app.release(KEY_2, 0), "its release is swallowed");
    check(c.app.press(KEY_RETURN, 0), "Return after the confirm is swallowed");
    check(
        choose_calls(&c.gw)
            == vec![(pb::ChooseAction::Move as i32, 1), (pb::ChooseAction::Move as i32, 0), (pb::ChooseAction::Confirm as i32, 1)],
        "MOVE 1, MOVE 0, then CONFIRM index 1 (digit 2); nothing more",
    );
    c.gw.push_event(ev_final("你号"));
    c.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    check(wait_committed_and_cleared(c), "SpeechFinal commits and clears the preedit");
    check(commits(c) == strings(&["你号"]), "the committed text is the chosen one");
}

// Esc with the choice card open: SpeechCancel, nothing is committed.
fn voice_choice_esc(c: &Ctx) {
    open_session(&c.gw, "ib-choice-esc");
    speech_press_ok(&c.gw);
    speech_cancel_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");

    check(c.app.press(IBUS_KEY_ALT_R, 0), "press starts voice");
    c.gw.push_event(ev_choice(3, &two_items(), 0));
    check(wait_preedit(c, "[1 豆包:你好]  2 讯飞:你号"), "the choice is drawn in the preedit");
    check(c.app.press(IBUS_KEY_ESCAPE, 0), "Esc is consumed while choosing");
    check(c.gw.count("SpeechCancel") == 1, "Esc sends SpeechCancel once");
    check(choose_calls(&c.gw).is_empty(), "Esc sends no SpeechChoose");
    check(preedit(c).is_empty() && commits(c).is_empty(), "the preedit is cleared and nothing is committed");
}

// The UI helper draws the choice card; it reports that item 2 was clicked -> CONFIRM index 1.
fn voice_choice_ui(c: &Ctx) {
    let helper = c.helper();
    open_session(&c.gw, "ib-choice-ui");
    speech_press_ok(&c.gw);
    choose_ok(&c.gw);
    close_session(&c.gw);
    c.app.set_engine("pinshuo-voice");

    check(c.app.press(IBUS_KEY_ALT_R, 0), "press starts voice");
    c.gw.push_event(ev_lanes(&two_items()));
    c.gw.push_event(ev_choice(9, &two_items(), 0));
    check(c.app.pump_until(|| helper.scenes().last().is_some_and(|scene| scene.has_choice), 4000), "the helper gets the choice scene");
    let seq = helper.scenes().last().map(|scene| scene.seq).unwrap_or(0);
    check(preedit(c).is_empty(), "the preedit stays empty while the helper shows the choice");
    check(helper.push_choice_picked(seq, 1), "the helper reports a click on item 2");
    check(c.app.pump_until(|| c.gw.count("SpeechChoose") == 1, 4000), "the click sends SpeechChoose");
    check(choose_calls(&c.gw) == vec![(pb::ChooseAction::Confirm as i32, 1)], "the click is CONFIRM index 1");
}

// Floating toolbar and settings entry (decision 0004): when the engine is enabled it tells the helper Toolbar active=true;
// when the "设置…" (Settings) engine property is clicked, OpenSettings is sent (the pinyin engine has no page, the voice-only engine uses "voice"); when the engine is disabled, active=false.
fn last_toolbar_active(c: &Ctx) -> bool {
    c.helper().toolbars().last().is_some_and(|t| t.active)
}

fn toolbar_engine(c: &Ctx) {
    let helper = c.helper();
    c.app.set_engine("pinshuo");
    check(c.app.pump_until(|| last_toolbar_active(c), 6000), "enabling the pinyin engine shows the toolbar (active=true)");
    check(helper.opened_settings().is_empty(), "no settings window is opened by itself");
    c.app.property_activate("pinshuo-settings");
    check(c.app.pump_until(|| helper.opened_settings().len() == 1, 4000), "activating the settings property sends OpenSettings");
    let opened = helper.opened_settings();
    check(opened.len() == 1 && opened[0].is_empty(), "the pinyin engine opens the settings window at its default page");
}

fn toolbar_voice_engine(c: &Ctx) {
    let helper = c.helper();
    c.app.set_engine("pinshuo-voice");
    check(c.app.pump_until(|| last_toolbar_active(c), 6000), "enabling the voice engine shows the toolbar (active=true)");
    c.app.property_activate("pinshuo-settings");
    check(c.app.pump_until(|| helper.opened_settings().len() == 1, 4000), "activating the settings property sends OpenSettings");
    let opened = helper.opened_settings();
    check(opened.len() == 1 && opened[0] == "voice", "the voice engine opens the voice page");
}

fn toolbar_disable(c: &Ctx) {
    let helper = c.helper();
    c.app.set_engine("pinshuo");
    check(c.app.pump_until(|| last_toolbar_active(c), 6000), "enabling the pinyin engine shows the toolbar");
    c.app.set_engine("xkb:us::eng");
    check(
        c.app.pump_until(|| !helper.toolbars().is_empty() && !last_toolbar_active(c), 6000),
        "switching to another engine hides the toolbar (active=false)",
    );
}

fn toolbar_unsupported(c: &Ctx) {
    let helper = c.helper();
    assert!(!helper.toolbar.load(Ordering::SeqCst) && !helper.settings_panel.load(Ordering::SeqCst));
    c.app.set_engine("pinshuo");
    check(c.app.pump_until(|| helper.hello_count() >= 1, 6000), "the engine connected to the helper");
    c.app.property_activate("pinshuo-settings");
    c.app.pump(800);
    check(helper.toolbars().is_empty(), "a helper without the toolbar feature gets no Toolbar");
    check(helper.opened_settings().is_empty(), "a helper without the settings feature gets no OpenSettings");
}
