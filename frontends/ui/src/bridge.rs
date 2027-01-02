//! Bridge between Rust and QML: one QObject (`UiBridge`) whose properties are the flat state the UI displays.
//!
//! Threads: the interface-protocol gRPC service runs on its own thread and tokio runtime. After receiving a Scene it hands the work back to the Qt main thread via `qt_thread().queue`,
//! where all properties are updated at once. Properties are only written on the main thread.

use core::pin::Pin;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cxx_qt::{CxxQtThread, Threading};
use cxx_qt_lib::QString;
use pinshuo_proto::ui::ui_service_server::UiServiceServer;
use pinshuo_proto::ui::{helper_message, Appearance, CancelRequested, ChoiceComposed, ChoiceForks,ChoicePicked, ColorScheme, DisplayFailure, DisplayState, ForkMark, HelperFeatures, HelperMessage, LanePicked, Placement, Scene};

use crate::locator::{self, Located};
use crate::overlay;
use crate::settings;
use crate::sound;
use crate::theme;
use crate::server::{Outbox, Reply, Sink, UiServer};
use crate::view::View;

/// Process-level config, written by main before starting Qt.
pub struct Config {
    pub listen: PathBuf,
    /// `--list-screens`: only lists screens and exits; no service is started.
    pub list_screens: bool,
    /// When set, each Scene renders the UI as a PNG into this directory after it is applied (for tests and visual checks).
    pub snapshot_dir: Option<PathBuf>,
    /// How long to wait before the snapshot, in milliseconds; default 650, enough for animations to settle.
    pub snapshot_delay_ms: i32,
    /// Overlay mode (probed by main before creating QGuiApplication).
    pub overlay: overlay::Mode,
}

pub static CONFIG: OnceLock<Config> = OnceLock::new();

/// Send outlet of the interface protocol (mouse-picked choices go back to the frontend through it). Set by `run_server` before it starts listening.
pub static OUTBOX: OnceLock<Arc<Outbox>> = OnceLock::new();

/// Full sequence number of the Scene holding the currently clickable panel (voice choice card); the protocol uses u64, but sequence numbers in UI properties have only 31 bits.
static PICK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `start,length,byHand;…` from the fork view (decision 0091); a part that does not parse is left out.
fn fork_marks(marks: &str) -> Vec<ForkMark> {
    marks.split(';').filter_map(|mark| {
        let mut parts = mark.split(',').map(str::parse::<u32>);
        Some(ForkMark { start: parts.next()?.ok()?, len: parts.next()?.ok()?, by_hand: parts.next()?.ok()? == 1, flags: parts.next()?.ok()? })
    }).collect()
}

/// What QML says about a switch of the choice card (decision 0090): 1 on, 0 off, anything else untouched.
fn switched(value: i32) -> Option<bool> {
    match value {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(bool, card_visible, cxx_name = "cardVisible")]
        #[qproperty(QString, preedit)]
        #[qproperty(QString, candidates)]
        #[qproperty(QString, thumbnails)]
        #[qproperty(i32, highlight)]
        #[qproperty(i32, page_index, cxx_name = "pageIndex")]
        #[qproperty(i32, page_count, cxx_name = "pageCount")]
        #[qproperty(QString, run_text, cxx_name = "runText")]
        #[qproperty(i32, picked)]
        #[qproperty(QString, cand_sources, cxx_name = "candSources")]
        #[qproperty(QString, pinyin_lanes, cxx_name = "pinyinLanes")]
        #[qproperty(i32, pinyin_preferred, cxx_name = "pinyinPreferred")]
        #[qproperty(bool, voice_visible, cxx_name = "voiceVisible")]
        #[qproperty(i32, voice_phase, cxx_name = "voicePhase")]
        #[qproperty(f32, voice_level, cxx_name = "voiceLevel")]
        #[qproperty(QString, voice_draft, cxx_name = "voiceDraft")]
        #[qproperty(i32, voice_outcome, cxx_name = "voiceOutcome")]
        #[qproperty(QString, voice_final, cxx_name = "voiceFinal")]
        #[qproperty(QString, voice_verify, cxx_name = "voiceVerify")]
        #[qproperty(i32, voice_dictation, cxx_name = "voiceDictation")]
        #[qproperty(i32, voice_idle_total, cxx_name = "voiceIdleTotal")]
        #[qproperty(i32, voice_idle_left, cxx_name = "voiceIdleLeft")]
        #[qproperty(QString, voice_lanes, cxx_name = "voiceLanes")]
        #[qproperty(QString, voice_live_forks, cxx_name = "voiceLiveForks")]
        #[qproperty(QString, voice_choice, cxx_name = "voiceChoice")]
        #[qproperty(QString, voice_record, cxx_name = "voiceRecord")]
        #[qproperty(bool, notice_visible, cxx_name = "noticeVisible")]
        #[qproperty(QString, notice_text, cxx_name = "noticeText")]
        #[qproperty(bool, exit_immediate, cxx_name = "exitImmediate")]
        #[qproperty(i32, scene_seq, cxx_name = "sceneSeq")]
        #[qproperty(i32, voice_size, cxx_name = "voiceSize")]
        #[qproperty(i32, voice_position, cxx_name = "voicePosition")]
        #[qproperty(QString, fork_frame, cxx_name = "forkFrame")]
        #[qproperty(QString, fork_frame_color, cxx_name = "forkFrameColor")]
        #[qproperty(bool, fork_homophone, cxx_name = "forkHomophone")]
        #[qproperty(bool, fork_prechain, cxx_name = "forkPrechain")]
        #[qproperty(QString, voice_screens, cxx_name = "voiceScreens")]
        #[qproperty(bool, list_screens, cxx_name = "listScreens")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        #[qproperty(i32, snapshot_delay, cxx_name = "snapshotDelay")]
        #[qproperty(i32, overlay_mode, cxx_name = "overlayMode")]
        #[qproperty(bool, caret_known, cxx_name = "caretKnown")]
        #[qproperty(f32, caret_x, cxx_name = "caretX")]
        #[qproperty(f32, caret_y, cxx_name = "caretY")]
        #[qproperty(f32, caret_w, cxx_name = "caretW")]
        #[qproperty(f32, caret_h, cxx_name = "caretH")]
        #[qproperty(QString, output_name, cxx_name = "outputName")]
        #[qproperty(i32, fallback_position, cxx_name = "fallbackPosition")]
        #[qproperty(bool, popup_known, cxx_name = "popupKnown")]
        #[qproperty(f32, popup_x, cxx_name = "popupX")]
        #[qproperty(f32, popup_y, cxx_name = "popupY")]
        #[qproperty(f32, popup_w, cxx_name = "popupW")]
        #[qproperty(f32, popup_h, cxx_name = "popupH")]
        #[qproperty(QString, popup_output, cxx_name = "popupOutput")]
        #[qproperty(QString, theme)]
        type UiBridge = super::UiBridgeRust;

        /// Called once by QML after the root object is created; starts the interface-protocol service.
        #[qinvokable]
        fn start(self: Pin<&mut UiBridge>);

        /// Mouse click on item `index` of the choice card: sent back to the frontend through the interface protocol (ChoicePicked); the frontend turns it into a confirmation.
        #[qinvokable]
        #[cxx_name = "choicePick"]
        fn choice_pick(self: &UiBridge, index: i32);

        /// "None of them" on the choice card: the same as Esc (CancelRequested; the frontend turns it into SpeechCancel).
        #[qinvokable]
        #[cxx_name = "choiceCancel"]
        fn choice_cancel(self: &UiBridge);

        /// "Commit" in the fork view: the sentence put together, over item `index` (the highlighted one).
        #[qinvokable]
        #[cxx_name = "choicePickText"]
        fn choice_pick_text(self: &UiBridge, index: i32, text: QString, suffix: i32, translate: i32, marks: QString);

        /// A pick in the fork view that is not committed yet: the frontend stops the countdown and remembers the sentence.
        #[qinvokable]
        #[cxx_name = "choiceCompose"]
        fn choice_compose(self: &UiBridge, text: QString, suffix: i32, translate: i32, marks: QString);

        /// The choice card started or stopped showing forks: while it does, the frontend sends the arrow keys to them.
        #[qinvokable]
        #[cxx_name = "choiceForks"]
        fn choice_forks(self: &UiBridge, shown: bool);

        /// The pointer moved onto another reading in the fork view: the tick sound, if it is on.
        #[qinvokable]
        #[cxx_name = "forkTick"]
        fn fork_tick(self: &UiBridge);

        /// While recognition is still running, a mouse click on lane `index` in the comparison panel: sent back to the frontend through the interface protocol (LanePicked); the frontend uses that lane's current text right away.
        #[qinvokable]
        #[cxx_name = "lanePick"]
        fn lane_pick(self: &UiBridge, index: i32);

        /// Index of the screen selected by the voice panel's screen preference (`voiceScreens`): `names` are Qt screen names joined with U+001F; returns the index, or -1 if none matches.
        #[qinvokable]
        #[cxx_name = "chooseScreen"]
        fn choose_screen(self: &UiBridge, names: &QString) -> i32;

        /// `--list-screens`: QML calls this once per screen, printing one line to stdout.
        #[qinvokable]
        #[cxx_name = "printScreen"]
        fn print_screen(self: &UiBridge, number: i32, name: &QString, width: i32, height: i32, primary: bool);

        /// Called by QML after it computes the window position (global logical coordinates). Overlay placement is done in the platform shim.
        #[qinvokable]
        #[cxx_name = "placeWindow"]
        fn place_window(self: &UiBridge, x: i32, y: i32);
    }

    impl cxx_qt::Threading for UiBridge {}
}

#[derive(Default)]
pub struct UiBridgeRust {
    card_visible: bool,
    preedit: QString,
    candidates: QString,
    thumbnails: QString,
    highlight: i32,
    page_index: i32,
    page_count: i32,
    run_text: QString,
    picked: i32,
    cand_sources: QString,
    pinyin_lanes: QString,
    pinyin_preferred: i32,
    voice_visible: bool,
    voice_phase: i32,
    voice_level: f32,
    voice_draft: QString,
    voice_outcome: i32,
    voice_final: QString,
    voice_verify: QString,
    voice_dictation: i32,
    voice_idle_total: i32,
    voice_idle_left: i32,
    voice_lanes: QString,
    voice_live_forks: QString,
    voice_choice: QString,
    voice_record: QString,
    notice_visible: bool,
    notice_text: QString,
    exit_immediate: bool,
    scene_seq: i32,
    voice_size: i32,
    voice_position: i32,
    fork_frame: QString,
    fork_frame_color: QString,
    fork_homophone: bool,
    fork_prechain: bool,
    voice_screens: QString,
    list_screens: bool,
    snapshot_dir: QString,
    snapshot_delay: i32,
    overlay_mode: i32,
    caret_known: bool,
    caret_x: f32,
    caret_y: f32,
    caret_w: f32,
    caret_h: f32,
    output_name: QString,
    fallback_position: i32,
    popup_known: bool,
    popup_x: f32,
    popup_y: f32,
    popup_w: f32,
    popup_h: f32,
    popup_output: QString,
    theme: QString,
}

/// Reads the user's hotwords and terms when the voice panel comes up, so their words stay whole in the forks (decision 0088). Nothing is logged.
fn load_names(voice: bool) {
    static SHOWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SHOWING.swap(voice, Ordering::SeqCst) || !voice {
        return;
    }
    let Ok(vocabulary) = pinshuo_config::vocabulary::Vocabulary::from_env() else { return };
    let mut words: Vec<String> = vocabulary.voice_hotwords().unwrap_or_default().into_iter().map(|h| h.word).collect();
    for term in vocabulary.terms().unwrap_or_default() {
        words.push(term.correct);
        words.extend(term.wrong);
    }
    crate::diff::set_names(&words);
}

impl qobject::UiBridge {
    /// Writes the flat state into the properties. Order: content first, then visibility, and the sequence number last (a change of sequence number triggers the snapshot).
    fn apply_view(mut self: Pin<&mut Self>, v: &View, seq: i32) {
        self.as_mut().refresh_theme();
        if v.voice_visible && !*self.voice_visible() {
            self.as_mut().refresh_settings(); // voice panel just appeared: read the latest size and screen preference
        }
        self.as_mut().set_preedit(QString::from(v.preedit.as_str()));
        self.as_mut().set_candidates(QString::from(v.candidates.as_str()));
        self.as_mut().set_thumbnails(QString::from(v.thumbnails.as_str()));
        self.as_mut().set_highlight(v.highlight);
        self.as_mut().set_page_index(v.page_index);
        self.as_mut().set_page_count(v.page_count);
        self.as_mut().set_run_text(QString::from(v.run_text.as_str()));
        self.as_mut().set_picked(v.picked);
        self.as_mut().set_cand_sources(QString::from(v.cand_sources.as_str()));
        self.as_mut().set_pinyin_lanes(QString::from(v.pinyin_lanes.as_str()));
        self.as_mut().set_pinyin_preferred(v.pinyin_preferred);
        self.as_mut().set_voice_phase(v.voice_phase);
        self.as_mut().set_voice_level(v.voice_level);
        self.as_mut().set_voice_draft(QString::from(v.voice_draft.as_str()));
        self.as_mut().set_voice_outcome(v.voice_outcome);
        self.as_mut().set_voice_final(QString::from(v.voice_final.as_str()));
        self.as_mut().set_voice_verify(QString::from(v.voice_verify.as_str()));
        self.as_mut().set_voice_dictation(v.voice_dictation);
        self.as_mut().set_voice_idle_total(v.voice_idle_total);
        self.as_mut().set_voice_idle_left(v.voice_idle_left);
        self.as_mut().set_voice_lanes(QString::from(v.lanes.as_str()));
        self.as_mut().set_voice_live_forks(QString::from(v.live_forks.as_str()));
        self.as_mut().set_voice_choice(QString::from(v.choice.as_str()));
        self.as_mut().set_voice_record(QString::from(v.record.as_str()));
        self.as_mut().set_notice_text(QString::from(v.notice_text.as_str()));
        self.as_mut().set_exit_immediate(v.exit_immediate);
        self.as_mut().set_card_visible(v.card_visible);
        self.as_mut().set_voice_visible(v.voice_visible);
        self.as_mut().set_notice_visible(v.notice_visible);
        self.as_mut().set_scene_seq(seq);
    }

    /// Updates the properties when the appearance (colors, fonts, animation speed) changes. Files are cached by timestamp; unchanged files are not reread.
    fn refresh_theme(mut self: Pin<&mut Self>) {
        // Shares one loader with the toolbar, so compare against this object's own previous result instead of asking the loader whether it changed (it only tells the first caller).
        let json = theme::with_loader(|l| l.current());
        if String::from(self.theme()) != json {
            self.as_mut().set_theme(QString::from(json.as_str()));
        }
    }

    /// Position of the system candidate window (from the KWin script, see locator.rs). Cards are placed by it, replacing the cursor.
    fn apply_popup(mut self: Pin<&mut Self>, l: &Located) {
        self.as_mut().set_popup_x(l.x as f32);
        self.as_mut().set_popup_y(l.y as f32);
        self.as_mut().set_popup_w(l.w as f32);
        self.as_mut().set_popup_h(l.h as f32);
        self.as_mut().set_popup_output(QString::from(l.out.as_ref().map(|o| o.name.as_str()).unwrap_or("")));
        self.as_mut().set_popup_known(true);
    }

    pub fn place_window(&self, x: i32, y: i32) {
        overlay::move_to(x, y);
    }

    pub fn choice_pick(&self, index: i32) {
        self.choice_pick_text(index, QString::default(), -1, -1, QString::default());
    }

    pub fn choice_cancel(&self) {
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage { message: Some(helper_message::Message::CancelRequested(CancelRequested {})) });
        }
    }

    pub fn choice_compose(&self, text: QString, suffix: i32, translate: i32, marks: QString) {
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::ChoiceComposed(ChoiceComposed { scene_seq: PICK_SEQ.load(Ordering::SeqCst), text: text.to_string(), suffix: switched(suffix), translate: switched(translate), forks: fork_marks(&marks.to_string()) })),
            });
        }
    }

    pub fn choice_forks(&self, shown: bool) {
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::ChoiceForks(ChoiceForks { scene_seq: PICK_SEQ.load(Ordering::SeqCst), shown })),
            });
        }
    }

    pub fn choice_pick_text(&self, index: i32, text: QString, suffix: i32, translate: i32, marks: QString) {
        let Ok(index) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::ChoicePicked(ChoicePicked { scene_seq: PICK_SEQ.load(Ordering::SeqCst), index, text: text.to_string(), suffix: switched(suffix), translate: switched(translate), forks: fork_marks(&marks.to_string()) })),
            });
        }
    }

    pub fn fork_tick(&self) {
        static TICKER: OnceLock<sound::Player> = OnceLock::new();
        TICKER.get_or_init(sound::Player::from_env).tick();
    }

    pub fn lane_pick(&self, index: i32) {
        let Ok(index) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::LanePicked(LanePicked { scene_seq: PICK_SEQ.load(Ordering::SeqCst), index })),
            });
        }
    }

    pub fn choose_screen(&self, names: &QString) -> i32 {
        let names: Vec<String> = names.to_string().split(crate::view::CANDIDATE_SEPARATOR).map(str::to_owned).collect();
        let tokens = settings::parse_preference(&self.voice_screens().to_string());
        settings::choose_screen(&tokens, &names).map_or(-1, |i| i as i32)
    }

    pub fn print_screen(&self, number: i32, name: &QString, width: i32, height: i32, primary: bool) {
        println!("{}", settings::format_screen_row(number.max(0) as usize, &name.to_string(), width, height, primary));
    }

    /// Rereads the voice panel settings (size, position, screen preference). Called each time the voice panel appears, so a settings change takes effect on the next speech.
    fn refresh_settings(mut self: Pin<&mut Self>) {
        let dir = settings::config_dir();
        let size = settings::voice_size(std::env::var("PINSHUO_VOICE_SIZE").ok().as_deref(), dir.as_deref());
        let screens = settings::voice_screens(std::env::var("PINSHUO_VOICE_SCREENS").ok().as_deref(), dir.as_deref());
        let position = settings::voice_position(std::env::var("PINSHUO_VOICE_POSITION").ok().as_deref(), dir.as_deref());
        if *self.voice_size() != size {
            self.as_mut().set_voice_size(size);
        }
        if *self.voice_position() != position {
            self.as_mut().set_voice_position(position);
        }
        let frame = settings::fork_frame_word(dir.as_deref(), "voice-fork-frame", &settings::FORK_FRAMES);
        if self.fork_frame().to_string() != frame {
            self.as_mut().set_fork_frame(QString::from(frame.as_str()));
        }
        let color = settings::fork_frame_word(dir.as_deref(), "voice-fork-frame-color", &settings::FORK_FRAME_COLORS);
        if self.fork_frame_color().to_string() != color {
            self.as_mut().set_fork_frame_color(QString::from(color.as_str()));
        }
        let prechain = settings::fork_prechain(dir.as_deref());
        if *self.fork_prechain() != prechain {
            self.as_mut().set_fork_prechain(prechain);
        }
        let homophone = settings::fork_homophone(dir.as_deref());
        if *self.fork_homophone() != homophone {
            self.as_mut().set_fork_homophone(homophone);
        }
        if self.voice_screens().to_string() != screens {
            self.as_mut().set_voice_screens(QString::from(screens.as_str()));
        }
    }

    pub fn start(mut self: Pin<&mut Self>) {
        let config = CONFIG.get().expect("main must write the config first");
        if config.list_screens {
            self.as_mut().set_list_screens(true);
            return; // QML lists the screens and exits; no service is started and no window is moved
        }
        self.as_mut().set_overlay_mode(config.overlay as i32);
        self.as_mut().refresh_settings();
        // The window object already exists now (QML root's Component.onCompleted); configure the overlay properties.
        overlay::attach();
        self.as_mut().set_snapshot_delay(config.snapshot_delay_ms);
        if let Some(dir) = &config.snapshot_dir {
            self.as_mut().set_snapshot_dir(QString::from(dir.to_string_lossy().as_ref()));
        }
        let qt = self.qt_thread();
        let listen = config.listen.clone();
        let overlay_mode = config.overlay;
        let spawned = std::thread::Builder::new().name("ui-server".into()).spawn(move || run_server(qt, listen, overlay_mode));
        if let Err(e) = spawned {
            eprintln!("pinshuo-ui: cannot start the service thread: {e}");
            std::process::exit(1);
        }
    }
}

/// UI side: queues calls back to the Qt main thread.
struct QtSink {
    qt: Mutex<CxxQtThread<qobject::UiBridge>>,
    /// Wayland + KWin: the card is placed at the system candidate window's position (without it, the frontend must supply the cursor or it sends no card).
    locator: Option<Arc<locator::State>>,
    runtime: tokio::runtime::Handle,
    /// Whether the latest Placement carried a cursor. If so, place by cursor and do not wait for the system candidate window.
    caret_known: AtomicBool,
    /// Previous voice panel state (phase, outcome), used to decide whether to play the prompt sound.
    voice_state: Mutex<Option<(i32, i32)>>,
    sound: sound::Player,
}

/// If a reply is slower than this, log a line: the frontend waits only 200 ms for SceneResult, and beyond that it draws the text into the app's preedit (a flicker).
const SLOW_REPLY: std::time::Duration = std::time::Duration::from_millis(100);

/// Records per-stage timing of slow replies: `queue` is the wait before being queued to the Qt main thread (including waiting for the system candidate window position), `apply` is `apply_view` itself.
/// Only the sequence number and milliseconds are recorded, not the text.
fn log_slow_reply(seq: u64, received: std::time::Instant, started: std::time::Instant, applied: std::time::Instant) {
    let total = applied.saturating_duration_since(received);
    if total >= SLOW_REPLY {
        eprintln!(
            "pinshuo-ui: slow scene reply seq={seq} total={}ms queue={}ms apply={}ms",
            total.as_millis(),
            started.saturating_duration_since(received).as_millis(),
            applied.saturating_duration_since(started).as_millis(),
        );
    }
}

/// Time spent waiting for the system candidate window position. Shorter than the frontend's 200 ms wait for Scene results, leaving time for the reply.
const LOCATE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(120);

impl Sink for QtSink {
    fn apply_scene(&self, scene: Scene, reply: Reply) {
        load_names(scene.voice.is_some());
        let mut view = View::from_scene(&scene);
        // The reply is computed from what the frontend sent (collapsed means HIDDEN); the "done" the UI adds itself does not affect it.
        let shown = if view.is_empty() { DisplayState::Hidden } else { DisplayState::Shown };
        let seq = (scene.seq & 0x7fff_ffff) as i32;
        if crate::view::voice_scene_takes_clicks(&scene) {
            PICK_SEQ.store(scene.seq, Ordering::SeqCst);
        }
        // Prompt sounds: one each when recording starts and when the final text lands on screen. Playback never blocks and does not affect the reply.
        {
            let mut prev = self.voice_state.lock().unwrap();
            // The frontend sends ENDED/FINAL with the draft and final text when the final text lands on screen (the UI runs the verification animation), and only then collapses after LINGER.
            // If it sends no ENDED/FINAL, collapse anyway (for example an older frontend collapsed by LINGER while listening or recognizing): the UI adds "done",
            // so the done animation and prompt sound can play, and it lingers for a while on its own before collapsing.
            if view.voice_finished_by_hide(*prev) {
                view.mark_voice_done();
            }
            let next = view.voice_visible.then_some((view.voice_phase, view.voice_outcome));
            // Continuous recording moves between listening and recognizing with every sentence: the start sound is for the panel appearing only.
            if let Some(kind) = sound::cue(*prev, next).filter(|_| view.voice_dictation == 0 || prev.is_none()) {
                self.sound.play(kind);
            }
            *prev = next;
        }
        // For tests: the state the UI received (JSON) is also written into the screenshot directory; the tests check this, not guesses from the PNG.
        if let Some(dir) = CONFIG.get().and_then(|c| c.snapshot_dir.as_ref()) {
            let _ = std::fs::write(dir.join(format!("scene-{seq}.json")), view.state_json().to_string());
        }
        // If the queue fails the closure does not run, so the reply lives in a shared slot; whoever takes it first calls it.
        let slot: Arc<Mutex<Option<Reply>>> = Arc::new(Mutex::new(Some(reply)));
        let qt = self.qt.lock().unwrap().clone();
        let fail = {
            let slot = slot.clone();
            move |why: DisplayFailure| {
                if let Some(reply) = slot.lock().unwrap().take() {
                    reply(DisplayState::Failed, why);
                }
            }
        };
        let received = std::time::Instant::now();
        let scene_seq = scene.seq;
        let apply = {
            let slot = slot.clone();
            let fail = fail.clone();
            move |located: Option<Located>| {
                let queued = qt.queue(move |mut obj| {
                    let started = std::time::Instant::now();
                    if let Some(l) = &located {
                        obj.as_mut().apply_popup(l);
                    }
                    obj.apply_view(&view, seq);
                    let applied = std::time::Instant::now();
                    if let Some(reply) = slot.lock().unwrap().take() {
                        reply(shown, DisplayFailure::Unspecified);
                    }
                    log_slow_reply(scene_seq, received, started, applied);
                });
                if queued.is_err() {
                    fail(DisplayFailure::RenderError);
                }
            }
        };

        // When the card is shown by the system candidate window's position (Wayland + KWin, frontend supplied no cursor), wait until the position arrives before showing it:
        // the card never appears in the wrong place first; if it does not arrive, fail, and the frontend keeps using the system candidate window (which was never hidden or collapsed).
        let state = match &self.locator {
            Some(state) if shown == DisplayState::Shown && scene.card.is_some() && !self.caret_known.load(Ordering::SeqCst) => state.clone(),
            Some(state) => {
                state.set_wanted(false); // a card not shown by the system candidate window's position: the script restores the system candidate window to visible
                apply(None);
                return;
            }
            None => {
                apply(None);
                return;
            }
        };
        let wanted = state.clone();
        state.locate(&self.runtime, LOCATE_TIMEOUT, move |located| match located {
            Some(l) => {
                wanted.set_wanted(true);
                apply(Some(l));
            }
            None => {
                wanted.set_wanted(false);
                fail(DisplayFailure::CaretUnknown);
            }
        });
    }

    fn apply_appearance(&self, appearance: Appearance) {
        let scheme = ColorScheme::try_from(appearance.color_scheme).unwrap_or(ColorScheme::Unspecified) as i32;
        let fallback = appearance.fallback_position;
        theme::with_loader(|l| {
            l.set_overrides(theme::Overrides {
                scheme,
                font_family: appearance.font_family.clone().filter(|f| !f.is_empty()),
                font_pixel_size: appearance.font_pixel_size,
                reduce_motion: appearance.reduce_motion,
                accent_rgb: appearance.accent_rgb,
                ..Default::default()
            })
        });
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            obj.as_mut().set_fallback_position(fallback);
            obj.as_mut().refresh_theme();
        });
    }

    fn apply_toolbar(&self, toolbar: pinshuo_proto::ui::Toolbar) {
        crate::toolbar::apply(toolbar);
    }

    fn open_settings(&self, request: pinshuo_proto::ui::OpenSettings) {
        crate::settings_panel::request_open(request.page);
    }

    fn apply_overview(&self, session: u64, overview: pinshuo_proto::ui::ServiceOverview) {
        crate::settings_panel::apply_overview(&overview); // the settings panel's engine switches follow the Gateway's speech backend
        crate::toolbar::apply_overview(&overview); // the translation button is shown when the Gateway has translation configured
        crate::tray::apply(session, overview);
    }

    fn frontend_connected(&self, session: u64) {
        crate::tray::frontend_connected(session);
    }

    fn frontend_gone(&self, session: u64) {
        crate::tray::frontend_gone(session);
    }

    fn apply_placement(&self, placement: Placement) {
        // Only the cursor and screen name are recorded; QML computes placement from content size and screen bounds (the window position is then handed to the platform shim through placeWindow).
        let caret = placement.caret.unwrap_or_default();
        let known = placement.caret_known && placement.caret.is_some();
        self.caret_known.store(known, Ordering::SeqCst);
        let output = placement.output_name;
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            // The Windows frontend gives physical screen pixels; here (on the Qt thread) they are converted to Qt logical coordinates; other platforms are unchanged.
            let (x, y, w, h) = if known { crate::overlay::native_to_logical((caret.x, caret.y, caret.width, caret.height)) } else { (caret.x, caret.y, caret.width, caret.height) };
            obj.as_mut().set_caret_x(x);
            obj.as_mut().set_caret_y(y);
            obj.as_mut().set_caret_w(w);
            obj.as_mut().set_caret_h(h);
            obj.as_mut().set_output_name(QString::from(output.as_str()));
            obj.as_mut().set_caret_known(known);
        });
    }
}

/// Unix: binds the socket (first removes a file left by an abnormal previous exit); only the current user can connect.
#[cfg(unix)]
fn bind_incoming(listen: &std::path::Path) -> std::io::Result<tokio_stream::wrappers::UnixListenerStream> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(listen);
    let listener = tokio::net::UnixListener::bind(listen)?;
    let _ = std::fs::set_permissions(listen, std::fs::Permissions::from_mode(0o600));
    Ok(tokio_stream::wrappers::UnixListenerStream::new(listener))
}

/// Windows: named pipe. Only one helper process may hold a given pipe name at a time (`first_pipe_instance`): a second one fails and exits,
/// unlike on Unix where it takes over the socket file. Remote clients are refused; access control uses the default security descriptor (creator, SYSTEM, administrators), so only processes of the current user can write.
#[cfg(windows)]
fn bind_incoming(listen: &std::path::Path) -> std::io::Result<tokio_stream::wrappers::ReceiverStream<std::io::Result<pipe::PipeConn>>> {
    pipe::bind(listen.as_os_str().to_owned())
}

#[cfg(windows)]
mod pipe {
    use std::ffi::OsString;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio_stream::wrappers::ReceiverStream;

    /// The connection type tonic needs: one connected instance of the named pipe.
    pub struct PipeConn(NamedPipeServer);

    impl AsyncRead for PipeConn {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for PipeConn {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    impl tonic::transport::server::Connected for PipeConn {
        type ConnectInfo = ();
        fn connect_info(&self) -> Self::ConnectInfo {}
    }

    fn create(name: &OsString, first: bool) -> io::Result<NamedPipeServer> {
        ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(name)
    }

    /// Creates the first pipe instance (fails if a pipe with that name exists) and accepts connections in the background: after each one, it immediately creates the next instance to wait for the next client.
    pub fn bind(name: OsString) -> io::Result<ReceiverStream<io::Result<PipeConn>>> {
        let mut server = create(&name, true)?;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                if let Err(e) = server.connect().await {
                    if tx.send(Err(e)).await.is_err() {
                        return;
                    }
                    continue;
                }
                let next = match create(&name, false) {
                    Ok(next) => next,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                let connected = std::mem::replace(&mut server, next);
                if tx.send(Ok(PipeConn(connected))).await.is_err() {
                    return;
                }
            }
        });
        Ok(ReceiverStream::new(rx))
    }
}

fn run_server(qt: CxxQtThread<qobject::UiBridge>, listen: PathBuf, overlay_mode: overlay::Mode) {
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("pinshuo-ui: cannot create tokio runtime: {e}");
            std::process::exit(1);
        }
    };
    runtime.block_on(async move {
        let incoming = match bind_incoming(&listen) {
            Ok(incoming) => incoming,
            Err(e) => {
                eprintln!("pinshuo-ui: cannot listen on {}: {e}", listen.display());
                std::process::exit(1);
            }
        };
        // Overlay and cursor following are decided by the platform shim (cpp/overlay.cpp): only true with layer-shell or X11; otherwise the frontend does not collapse the system's own candidate window.
        // The window is click-through, so mouse picking is not usable yet.
        let can_overlay = overlay_mode.can_overlay();
        // On Wayland the frontend has no global cursor coordinates: on KDE (KWin), have the KWin script report the system candidate window's position and place the card there (locator.rs).
        // Only tried in layer-shell mode; on failure (not KDE, no KWin, no session bus) the capability is not declared and the frontend keeps using the system candidate window.
        let mut locator_conn = None;
        let locator_state = if overlay_mode == overlay::Mode::LayerShell {
            let state = locator::State::new();
            let qt_for_moves = qt.clone();
            state.on_moved(move |l| {
                let _ = qt_for_moves.queue(move |mut obj| obj.as_mut().apply_popup(&l));
            });
            match locator::start(state.clone()).await {
                Ok(conn) => {
                    eprintln!("pinshuo-ui: KWin script loaded; cards are placed by the system candidate window's position");
                    locator_conn = Some(conn);
                    Some(state)
                }
                Err(e) => {
                    eprintln!("pinshuo-ui: not locating with the KWin script: {e}");
                    None
                }
            }
        } else {
            None
        };
        let features = HelperFeatures {
            overlay: can_overlay,
            caret_follow: can_overlay,
            // The choice card can be picked with the mouse (the window receives mouse input only while the choice card is shown).
            mouse_pick: true,
            animation: true,
            locates_system_popup: locator_state.is_some(),
            toolbar: true,
            settings_panel: true,
            // Declared when the tray is on. Without a system tray on the desktop Qt draws nothing, but sending state from the frontend is harmless.
            // macOS draws no tray icon by default, but the settings panel lists the engines from the same service overview, so it is still asked for.
            tray: crate::tray::enabled() || cfg!(target_os = "macos"),
        };
        let sink = QtSink {
            qt: Mutex::new(qt),
            locator: locator_state,
            runtime: tokio::runtime::Handle::current(),
            caret_known: AtomicBool::new(false),
            voice_state: Mutex::new(None),
            sound: sound::Player::from_env(),
        };
        let server = UiServer::new(Arc::new(sink), features, env!("CARGO_PKG_VERSION"));
        let _ = OUTBOX.set(server.outbox());
        eprintln!("pinshuo-ui: listening on {}", listen.display());
        let served = tonic::transport::Server::builder().add_service(UiServiceServer::new(server)).serve_with_incoming(incoming).await;
        if let Some(conn) = &locator_conn {
            locator::stop(conn).await;
        }
        if let Err(e) = served {
            eprintln!("pinshuo-ui: service exited: {e}");
            std::process::exit(1);
        }
    });
}
