# UI protocol

The contract between the IME frontend and the UI helper process. The contract body is [`ui.proto`](ui.proto) (package `pinshuo.ui.v1`); for decisions see [0005](../../docs/decisions/0005-ui-qt-quick-helper-process.md) and [0006](../../docs/decisions/0006-ui-helper-rust-and-ui-protocol.md).

## Who talks to whom

```
Frontend (fcitx5 / IBus / TSF proxy / macOS)
   │  client.proto (gRPC)           ↕  ui.proto (gRPC bidirectional stream, local)
   ▼                                 ▼
Gateway                         UI helper process (Rust + Qt Quick)
```

- The helper process is the server; the frontend is the client. The frontend launches the helper process, connects over a local address, and opens only one bidirectional stream, `UiService.Session`.
- The helper process does not connect to the Gateway and does not handle keys. It only displays the `Scene`s the frontend sends.
- Candidate pages (`CandidatePage`), speech phases (`SpeechPhase`) and capability status (`CapabilityStatus`) directly reuse the types from `client.proto`.

## Messages

| Direction | Message | Purpose |
| --- | --- | --- |
| Frontend → helper process | `FrontendHello` | The first message on the stream. Protocol version, frontend identifier, platform |
| | `Scene` | The complete state the interface should have right now: candidate card, voice panel, status hints. An absent panel means hidden |
| | `Placement` | Caret rectangle and screen. Updated frequently as the caret moves |
| | `Appearance` | The user's appearance settings; only overridden items are sent, and the rest is read from the system by the helper process |
| | `Toolbar` | State of the floating toolbar: whether the IME is active (`active`), badge, busy text. Not bound by `Scene`'s `seq` and `SceneResult` |
| | `OpenSettings` | Request to open the settings panel; may carry a page id (`lifecycle`, `pinyin`, `maintenance`, `toolbar`, `shortcuts`, `general`; legacy `voice` and `vocabulary` map into `lifecycle`) |
| | `ServiceOverview` | Service status shown in the tray: the frontend's connection to the Gateway (`gateway`), each capability, each backend. Full state, not bound by `Scene` |
| Helper process → frontend | `HelperHello` | Protocol version, version number, capabilities (overlay, follow caret, mouse selection, animation, `locates_system_popup`, `toolbar`, `settings_panel`, `tray`) |
| | `SceneResult` | One per `Scene`: `SHOWN`, `HIDDEN` or `FAILED` (with reason) |
| | `CandidatePicked`, `PageRequested`, `CancelRequested` | Mouse interactions. The frontend turns them into `PinyinSelect`, `PinyinPage` and `SpeechCancel` in `client.proto` |

## Rules that must be followed

1. **State, not commands.** On every change the frontend sends the whole `Scene`, with `seq` increasing monotonically; the helper process ignores any `Scene` whose `seq` is not greater than the last processed one.
2. **The helper process must reply.** Each `Scene` gets a `SceneResult` within 200 milliseconds. The frontend may only hide the system candidate window after receiving `SHOWN`; if it receives no result, receives `FAILED`, or the stream breaks, the frontend must show the system candidate window immediately.
3. **Version.** If the major versions in the two sides' `Hello` differ, the frontend closes the stream and falls back to the system candidate window.
4. **Coordinates.** `Rect` uses global logical pixels (device-independent pixels), with the origin at the top-left of the virtual desktop, y pointing down, in the same coordinate system as Qt's `QScreen::geometry`; each platform frontend converts on its own. When `Placement.output_name` is non-empty, the helper process positions relative to that screen (layer-shell margins are relative to the screen, so the screen must be known); when empty, the screen is found from the caret position.
5. **Privacy.** `preedit`, `run_text`, `texts`, `draft` and `final_text` are input content and must not be written to logs.

6. **Self-locating helper process (`locates_system_popup`).** On Wayland, when the frontend cannot get global caret coordinates, the helper process can find the position of the system candidate window itself (KDE: via a KWin script). In that case the frontend's `Placement` is `caret_known=false`, and **`SHOWN` is not a reason to hide the system candidate window** (locating depends on it); the frontend keeps drawing the system interface. When there is no position, the helper process replies `FAILED` with `DISPLAY_FAILURE_CARET_UNKNOWN`. A helper process that does not report this capability will not receive cards on Wayland.
7. **Floating toolbar and settings entry (`Toolbar`, `OpenSettings`, optional new additions within v1).** They are not `Scene`s: they have no `seq`, the helper process does not reply with `SceneResult`, and the 200-millisecond rule does not apply; input works as usual without them.
   - The frontend only sends the corresponding messages when `toolbar` / `settings_panel` is true in Hello; the helper process not reporting them means they are not sent.
   - `Toolbar.active` means "Pinshuo is the current input method". Every time the frontend connects to the helper process it must resend the current state (if no input method is active at this moment, it does not send); after the stream breaks, it does not assume the helper process still remembers anything.
   - The translation button on the capsule (decision 0066) needs no message of its own: the helper shows it when `ServiceOverview.lifecycle_hooks.voice_translate_configured` is true (only while `gateway` is `CONNECTED`; a down link leaves the button as it was) and reads and writes the `voice-translate` setting itself. The frontend sends the direction to the Gateway with each press and shows the "not translated" hint with the ordinary hint panel.
   - Whether it is actually shown also depends on the user's setting (the "show floating toolbar" option in the settings panel; the close button on the toolbar writes the same item). This setting belongs to the helper process; the frontend neither reads nor changes it.
   - When several input contexts subscribe at the same time, it counts as active if any one is active. fcitx5 deactivates and then activates on every focus change, so the helper process should debounce `active=false` briefly, to avoid the toolbar flickering during a focus change and to avoid it disappearing when the user clicks the settings window; IBus uses activate/deactivate and does not have this problem.
   - `OpenSettings` is a one-shot request: if connected, it is sent immediately; if not connected, the frontend first launches the helper process and sends it after connecting; if connection fails or the helper process does not support it, it is discarded and a settings window will not pop up later.
   - A helper process without overlay (`overlay=false`) will have its connection refused by the frontend, so with such a helper process there is no toolbar and no settings entry.
8. **Tray status (`ServiceOverview`, optional new additions within v1).** The helper process does not connect to the Gateway; whether "the Gateway is online and which backends are running" shown in the tray is obtained by the frontend from the Gateway's `WatchStatus` stream (`client.proto`), organized, and sent. `ServiceOverview.export` (field 5, decision 0049) passes on the Gateway's decision export buffer usage unchanged; `ServiceOverview.lifecycle_hooks` (field 6, decision 0064) passes on the Gateway's `LifecycleHooksStatus` unchanged so the settings panel's Lifecycle page can distinguish unconfigured resources from off toggles. If absent they are not carried.
   - The frontend only sends this when `tray` is true in Hello; it resends the current state every time it connects to the helper process. There is no `seq` for it, no reply, and no 200-millisecond rule.
   - `gateway` has three states: `CONNECTED` (the stream is being read, `capabilities` and `backends` are fresh), `UNREACHABLE` (cannot connect or the stream broke; the frontend is reconnecting; in this case `capabilities` and `backends` must be treated as unknown, and old data must not be shown), and `UNSPECIFIED` (the frontend has not tried yet).
   - When the frontend stream closes (the frontend exits or crashes), the helper process marks the tray as "frontend not connected" by itself (it does not know the Gateway's status at this point). So "Gateway not online" and "frontend not online" are two different displays.
   - `tray` being true only means the helper process implements it; when the desktop has no system tray, the helper process draws nothing, and input is unaffected.

## Removed: segment bar

`CandidateCard.segments` (6), `HelperMessage.segment_picked` (7) and `HelperFeatures.segment_pick` (9) were removed on 2026-12-20 with the frontend's panel input; the numbers and names are reserved.

## Lane-picked on the recognition channel (`HelperMessage.lane_picked`, decision 0028)

Multi-engine speech draws the lane view (`VoicePanel.lanes`) before the choice card appears. When one lane already has text, clicking it sends `LanePicked{scene_seq, index}`, where `index` is in the same order as `lanes`; the frontend turns it into `SpeechChoose` (`PICK_LANE`) and immediately selects that lane's current text.

- The window receives mouse input (still without keyboard focus) when at least one lane in the lane view has text; when none has text, clicks pass through. Lanes with no text, failed lanes, or lanes that heard nothing cannot be clicked.
- The frontend only accepts clicks from the `Scene` that is drawing the lane view; clicks with an expired `scene_seq` are discarded; after the choice card appears, clicks go through `ChoicePicked` (with `text` when the sentence was put together from several items; `ChoiceComposed` carries picks not yet confirmed, decision 0088).
- A helper process with `mouse_pick` false cannot be clicked for lanes, and frontend behavior is unchanged.

## Silence countdown (`VoicePanel.idle_left_ms`, `idle_total_ms`)

While continuous recording stands by, the frontend says how long it has before it ends by itself (decision 0079). The helper counts down on its own from `idle_left_ms`, against `idle_total_ms`, until the next Scene; no further messages are needed. Both are 0 when there is no countdown.

## Selection rate bar (`VoicePanel.record`)

`VoicePanel.record` (field 8, optional) is how often each engine was picked by a person over the last 90 days; its type is `EngineRecord` from `client.proto` (`engine_id`, `picks`, `won`).
The frontend passes the most recent `SpeechLanes.record` / `SpeechChoice.record` unchanged into the Scene of the lane view and the choice card (if the choice card does not carry it, it reuses what the lane view carried);
if empty (no history, a single engine, or the Gateway turned off recording), this bar is not drawn. An engine with `picks` of 0 shows "no record", not 0%. There are only counts, no text.

## Known gaps

- Volume (`VoicePanel.level`): comes from `SessionEvent.speech_level` in `client.proto`, which comes from the engine's `SpeechLevel`. When a backend does not declare the feature `feature.pinshuo.dev/speech-level`, there are no such events, `level` is always 0, and the panel's volume bar stays at its lowest. See decision 0006.
- Transport address: Linux and macOS use Unix sockets, Windows uses named pipes. The specific paths and permissions are described in each frontend's directory; this contract does not specify them.

## Forks and arrow keys (decision 0088)

The helper sends `ChoiceForks{scene_seq, shown}` when the choice card starts or stops showing forks. While it shows them, the frontend does not move the highlight on an arrow key: it puts the key in `VoiceChoice.fork_key` (a digit as `FORK_KEY_COLUMN` with `fork_column`, and never commits an item) and raises `fork_key_seq`, and the helper answers a changed reading with `ChoiceComposed`. A helper that never sends `ChoiceForks` gets the old behavior. `VoiceChoice.composed` is the sentence Enter commits when it is none of the items.

## Switches after the commit button (decision 0090)

`VoiceChoice.options` lists the switches the fork view offers after its commit button, with their defaults. `ChoicePicked` and `ChoiceComposed` carry what was set (`suffix`, `translate`); an absent field keeps the default.

`VoiceChoice.voice_votes` (decision 0092) is `SpeechChoice.voice_votes` passed on; the helper shows each vote on the reading it names.

`VoiceChoice.fork_model` (decision 0095) is `SpeechChoice.fork_model` passed on; the helper applies it to the forks it cuts.

`ChoicePicked.forks` and `ChoiceComposed.forks` say where the forks of `text` stand and which readings the user picked (decision 0091), with `flags` saying how each was offered (decision 0095).
