//! Tests for multi-pinyin backends (candidate aggregation, decision 0009):`cargo test -p pinshuo-gateway --test client_multi_pinyin`。
//!
//! A real Gateway frontend with several fake backends, each giving different candidates for the same pinyin through custom entries (`FakeConfig::pinyin_lexicon`),
//! the client goes through the full gRPC path over loopback TCP. Covers: candidate merging and de-duplication, committing with space and digit keys, lane alignment after partial selection,
//! PinyinSelect snapshots, a slow secondary backend dropping out, a backend disconnecting mid-way, all backends disconnecting, per-lane reset when a session is released,
//! single-item `pinyin_engines`, capability state aggregation, config validation. All waits are bounded.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen,
};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, pinyin_key_response,
    pinyin_select_response, ClientErrorCode, CloseSessionRequest, GetCapabilitiesRequest, KeyEvent,
    OpenSessionRequest, PinyinKeyRequest, PinyinOutcome, PinyinPageRequest, PinyinResult,
    PinyinSelectRequest,
};
use pinshuo_proto::Capability as EngineCapability;
use tonic::transport::{Channel, Endpoint};

const WAIT: Duration = Duration::from_secs(10);
const VK_SPACE: u32 = 0x20;
const VK_ESC: u32 = 0x1B;

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

fn digit(n: u32) -> u32 {
    0x30 + n
}

/// Settings for one fake backend.
struct Fake {
    id: &'static str,
    /// Custom pinyin entries; they replace the built-in entries for the same pinyin.
    lexicon: Vec<(&'static str, Vec<&'static str>)>,
    health: FakeHealth,
    faults: Faults,
    /// Preedit separates syllables with apostrophes (like the Doubao engine), and reports each candidate's consumed length in that notation.
    apostrophes: bool,
    /// Declares deep reading (decision 0018); the value is the page limit deep reading can supply, 0 means not declared. Once declared, key presses carry only the first page of candidates.
    depth: u32,
    /// Pinyin priority (declared `pinyin-priority`); `None` means not declared, the default 100 is used.
    priority: Option<u32>,
    /// Declares feature `self-learning` (the backend learns on its own, decision 0037).
    self_learning: bool,
    /// Declares feature `key-batch` and handles `more_keys` (decision 0033).
    key_batch: bool,
}

fn fake(id: &'static str, lexicon: Vec<(&'static str, Vec<&'static str>)>) -> Fake {
    Fake {
        id,
        lexicon,
        health: FakeHealth::Ready,
        faults: Faults::default(),
        apostrophes: false,
        depth: 0,
        priority: None,
        self_learning: false,
        key_batch: false,
    }
}

/// Fake backend that declares deep reading.
fn fake_deep(id: &'static str, lexicon: Vec<(&'static str, Vec<&'static str>)>) -> Fake {
    Fake {
        depth: 5,
        ..fake(id, lexicon)
    }
}

/// Fake backend whose preedit uses apostrophes.
fn fake_apostrophes(id: &'static str, lexicon: Vec<(&'static str, Vec<&'static str>)>) -> Fake {
    Fake {
        apostrophes: true,
        ..fake(id, lexicon)
    }
}

struct Rig {
    server: FrontendServer,
    client: Client,
    fakes: Vec<FakeServer>,
}

fn fake_config(spec: &Fake) -> FakeConfig {
    FakeConfig {
        capabilities: vec![EngineCapability::Pinyin],
        health: HealthConfig {
            state: spec.health,
            detail: "test-injected".to_string(),
        },
        faults: spec.faults.clone(),
        apostrophe_preedit: spec.apostrophes,
        candidate_depth_pages: spec.depth,
        pinyin_lexicon: spec
            .lexicon
            .iter()
            .map(|(key, texts)| {
                (
                    key.to_string(),
                    texts.iter().map(|t| t.to_string()).collect(),
                )
            })
            .collect(),
        self_learning: spec.self_learning,
        key_batch: spec.key_batch,
        priorities: spec
            .priority
            .map(|p| vec![(EngineCapability::Pinyin, p)])
            .unwrap_or_default(),
        ..FakeConfig::default()
    }
}

async fn start_fake(spec: &Fake) -> FakeServer {
    let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    bounded("start fake backend", start_fake_server(listen, fake_config(spec)))
        .await
        .expect("fake backend should start")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    addr.port()
}

/// Config text: the backends in `engines` are listed in `pinyin_engines` in order (not listed when `listed` is false; used to test single items and the default).
fn config_text(
    ports: &[(&str, u16)],
    pinyin_engines: &[&str],
    lane_wait_ms: u64,
    extra: &str,
) -> String {
    // The lexicon is on by default (decision 0042): tests keep it in memory only and never touch the real data directory; a case that tests persistence writes lexicon_path into extra itself.
    let lexicon_path = if extra.contains("lexicon_path") { "" } else { "lexicon_path = \"off\"\n" };
    let mut text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\npinyin_lane_wait_ms = {lane_wait_ms}\n\
         pinyin_settle_delay_ms = 30\npinyin_engines = [{}]\n{lexicon_path}{extra}\n",
        pinyin_engines
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for (id, port) in ports {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"tcp:127.0.0.1:{port}\"\n\
             request_timeout_ms = 1000\nconnect_timeout_ms = 500\n\
             health_interval_ms = 100\nretry_initial_ms = 50\nretry_max_ms = 200\n"
        ));
    }
    text
}

/// Start: the order of `specs` is the order of `pinyin_engines` (priority).
async fn rig(specs: Vec<Fake>) -> Rig {
    rig_with(specs, 150, true).await
}

async fn rig_with(specs: Vec<Fake>, lane_wait_ms: u64, wait_usable: bool) -> Rig {
    rig_extra(specs, lane_wait_ms, wait_usable, "").await
}

/// `extra`: config lines appended to the end of the `[gateway]` section.
async fn rig_extra(specs: Vec<Fake>, lane_wait_ms: u64, wait_usable: bool, extra: &str) -> Rig {
    let mut fakes = Vec::new();
    for spec in &specs {
        fakes.push(start_fake(spec).await);
    }
    let ports: Vec<(&str, u16)> = specs
        .iter()
        .zip(&fakes)
        .map(|(spec, fake)| (spec.id, port_of(fake)))
        .collect();
    let listed: Vec<&str> = specs.iter().map(|spec| spec.id).collect();
    start_extra(&ports, &listed, lane_wait_ms, fakes, wait_usable, extra).await
}

async fn start(
    ports: &[(&str, u16)],
    listed: &[&str],
    lane_wait_ms: u64,
    fakes: Vec<FakeServer>,
    wait_usable: bool,
) -> Rig {
    start_extra(ports, listed, lane_wait_ms, fakes, wait_usable, "").await
}

async fn start_extra(
    ports: &[(&str, u16)],
    listed: &[&str],
    lane_wait_ms: u64,
    fakes: Vec<FakeServer>,
    wait_usable: bool,
    extra: &str,
) -> Rig {
    let text = config_text(ports, listed, lane_wait_ms, extra);
    start_text(&text, fakes, wait_usable).await
}

/// Start the Gateway and frontend from ready-made config text, and wait until pinyin capability is usable (`wait_usable`).
async fn start_text(text: &str, fakes: Vec<FakeServer>, wait_usable: bool) -> Rig {
    let config = GatewayConfig::from_toml_str(text).expect("test config should be valid");
    // If export_listen is set in the config (decision 0049), the export service is bound too, as in main.rs.
    let export = config.gateway.export_listen.clone();
    let gateway = bounded("Gateway start", Gateway::start(config))
        .await
        .expect("Gateway should start");
    let mut listener = bounded(
        "bind frontend loopback port",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("frontend should bind");
    if let Some(address) = &export {
        listener = bounded("bind export listener", listener.with_export(address)).await.expect("export listener should bind");
    }
    let addr = listener.local_addr().expect("TCP listener has an address");
    let server = listener.serve(std::sync::Arc::new(gateway));
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("endpoint address is valid");
    let channel = bounded("connect to frontend", endpoint.connect())
        .await
        .expect("frontend should be connectable");
    let mut client = ClientServiceClient::new(channel);
    if wait_usable {
        let deadline = Instant::now() + WAIT;
        loop {
            let status = pinyin_status(&mut client).await;
            if status.usable {
                break;
            }
            assert!(Instant::now() < deadline, "pinyin capability still not usable: {status:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    Rig {
        server,
        client,
        fakes,
    }
}

impl Rig {
    async fn finish(self) {
        for fake in self.fakes {
            // A fake backend that already disconnected may error on shutdown; ignore it.
            let _ = bounded("shut down fake backend", fake.shutdown()).await;
        }
        bounded("shut down frontend service", self.server.shutdown())
            .await
            .expect("frontend service should shut down");
    }
}

async fn pinyin_status(client: &mut Client) -> pb::CapabilityStatus {
    let response = bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities should succeed")
    .into_inner();
    response
        .capabilities
        .into_iter()
        .find(|status| status.capability == pb::Capability::Pinyin as i32)
        .expect("should have pinyin capability")
}

async fn wait_pinyin_state(client: &mut Client, state: pb::ServiceState) {
    let deadline = Instant::now() + WAIT;
    loop {
        let status = pinyin_status(client).await;
        if status.state == state as i32 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "pinyin capability did not become {state:?}: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn open(client: &mut Client) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: "multi-pinyin-test".to_string(),
        }),
    )
    .await
    .expect("OpenSession transport should succeed")
    .into_inner();
    match response.outcome.expect("should have outcome") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open session: {error:?}"),
    }
}

async fn close(client: &mut Client, session: &str) {
    let response = bounded(
        "CloseSession",
        client.close_session(CloseSessionRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("CloseSession transport should succeed")
    .into_inner();
    match response.outcome.expect("should have outcome") {
        close_session_response::Outcome::Result(()) => {}
        close_session_response::Outcome::Error(error) => panic!("failed to close session: {error:?}"),
    }
}

async fn key(client: &mut Client, session: &str, vk: u32) -> Result<PinyinResult, pb::ClientError> {
    key_with_context(client, session, vk, None).await
}

async fn key_with_context(
    client: &mut Client,
    session: &str,
    vk: u32,
    context: Option<pb::InputContext>,
) -> Result<PinyinResult, pb::ClientError> {
    key_full(client, session, vk, context, &[]).await
}

/// Key press carrying pinyin backend preferences (`PinyinKeyRequest.pinyin_engines`).
async fn key_full(
    client: &mut Client,
    session: &str,
    vk: u32,
    context: Option<pb::InputContext>,
    prefer: &[&str],
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinKey",
        client.pinyin_key(PinyinKeyRequest {
            session_id: session.to_string(),
            key: Some(KeyEvent {
                virtual_key: vk,
                modifiers: None,
            }),
            context,
            pinyin_engines: prefer.iter().map(|s| s.to_string()).collect(),
        }),
    )
    .await
    .expect("PinyinKey transport should succeed")
    .into_inner();
    match response.outcome.expect("should have outcome") {
        pinyin_key_response::Outcome::Result(result) => Ok(result),
        pinyin_key_response::Outcome::Error(error) => Err(error),
    }
}

async fn select(
    client: &mut Client,
    session: &str,
    index_in_page: u32,
    snapshot: u64,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinSelect",
        client.pinyin_select(PinyinSelectRequest {
            session_id: session.to_string(),
            index_in_page,
            snapshot,
        }),
    )
    .await
    .expect("PinyinSelect transport should succeed")
    .into_inner();
    match response.outcome.expect("should have outcome") {
        pinyin_select_response::Outcome::Result(result) => Ok(result),
        pinyin_select_response::Outcome::Error(error) => Err(error),
    }
}

/// Press a string of letters in turn and return the result of the last press.
async fn type_letters(client: &mut Client, session: &str, letters: &str) -> PinyinResult {
    let mut last = None;
    for c in letters.chars() {
        last = Some(
            key(client, session, letter(c))
                .await
                .unwrap_or_else(|e| panic!("key {c} failed: {e:?}")),
        );
    }
    last.expect("at least one letter")
}

fn page_texts(result: &PinyinResult) -> Vec<&str> {
    result
        .page
        .as_ref()
        .expect("should have a candidate page")
        .texts
        .iter()
        .map(String::as_str)
        .collect()
}

/// Source backends of each candidate on the current page (comma-joined), for easy assertions.
fn page_sources(result: &PinyinResult) -> Vec<String> {
    result
        .page
        .as_ref()
        .expect("should have a candidate page")
        .sources
        .iter()
        .map(|s| s.engine_ids.join(","))
        .collect()
}

/// State of each configured backend in this composition: (id, still participating).
fn page_lanes(result: &PinyinResult) -> Vec<(String, bool)> {
    result
        .page
        .as_ref()
        .expect("should have a candidate page")
        .lanes
        .iter()
        .map(|l| (l.engine_id.clone(), l.state == pb::PinyinLaneState::Active as i32))
        .collect()
}

fn preferred(result: &PinyinResult) -> i32 {
    result.page.as_ref().expect("should have a candidate page").preferred
}

fn total(result: &PinyinResult) -> u32 {
    result.page.as_ref().expect("should have a candidate page").total
}

// ---------------------------------------------------------------------------
// Merging
// ---------------------------------------------------------------------------

#[tokio::test]
async fn candidates_from_two_backends_are_merged_and_deduplicated() {
    // a uses the built-in lexicon ("ni" has 14 candidates); b gives only three for "ni", one of which, 霓虹, a does not have.
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    assert_eq!(result.preedit, "ni");
    // 14 plus 霓虹 makes 15; the duplicate 你 and 尼 count once. The first position is anchor backend a's first item.
    assert_eq!(total(&result), 15);
    assert_eq!(page_texts(&result), ["你", "尼", "泥", "霓虹", "呢"]);
    rig.finish().await;
}

#[tokio::test]
async fn a_preference_leaves_the_disabled_backend_out_of_the_composition() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    // Only b: the candidates are b's three; a does not participate and is not drawn to the frontend (one lane left, the card is drawn as a single engine).
    let first = key_full(&mut rig.client, &session, letter('n'), None, &["b"])
        .await
        .expect("n");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    let result = key_full(&mut rig.client, &session, letter('i'), None, &["b"])
        .await
        .expect("i");
    assert_eq!(total(&result), 3);
    assert_eq!(page_lanes(&result), [("b".to_string(), true)], "a, turned off by preference, is not in lanes");
    // Changing the preference mid-composition does not change this segment; the next composition uses the new preference: all backends.
    key(&mut rig.client, &session, 0x1b).await.expect("Esc");
    let again = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&again), 15);
    rig.finish().await;
}

#[tokio::test]
async fn a_disabled_backend_takes_no_lane_but_a_chosen_one_that_drops_out_still_does() {
    // Preference a, b: c is turned off by preference and not in lanes; b is selected (even if it gave no result) and stays in lanes, drawn as participating or exited.
    let mut rig = rig(vec![
        fake("a", vec![("ni", vec!["你", "尼"])]),
        fake("b", vec![]),
        fake("c", vec![("ni", vec!["泥"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    key_full(&mut rig.client, &session, letter('n'), None, &["a", "b"])
        .await
        .expect("n");
    let result = key_full(&mut rig.client, &session, letter('i'), None, &["a", "b"])
        .await
        .expect("i");
    let ids: Vec<String> = page_lanes(&result).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["a", "b"], "c is turned off by preference, takes no column or chip: {:?}", page_lanes(&result));
    rig.finish().await;
}

#[tokio::test]
async fn a_preference_that_names_no_configured_backend_is_ignored() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    key_full(&mut rig.client, &session, letter('n'), None, &["ghost"])
        .await
        .expect("n");
    let result = key_full(&mut rig.client, &session, letter('i'), None, &["ghost"])
        .await
        .expect("i");
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

#[tokio::test]
async fn space_commits_the_anchored_first_candidate_and_ends_the_composition() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("nihao", vec!["你好", "你号"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    // nihao: a gives 你好 and 尼豪; b gives 你好 and 你号. Coverage first (decision 0018): the three whole-span candidates rank before all prefix candidates (你, 尼 ...),
    // 你好, which both backends have, ranks first; 尼豪 and 你号, given by only one backend, are not a majority but still rank before 你 and 尼, which both have.
    // Before merging: 3 whole-span candidates + 14 prefix candidates = 17; only the first 3 pages (15) are kept.
    assert_eq!(&page_texts(&result)[..3], ["你好", "尼豪", "你号"]);
    assert_eq!(total(&result), 15);
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "你好");
    assert_eq!(committed.preedit, "");
    assert!(committed.page.is_none());
    // Both backends are cleared: the next composition starts from scratch, and b still participates (霓虹 comes from b's custom entry).
    let again = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(again.preedit, "ni");
    rig.finish().await;
}

#[tokio::test]
async fn digit_selects_the_merged_candidate_on_the_current_page() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    type_letters(&mut rig.client, &session, "ni").await;
    // The 4th item after merging is 霓虹 (only b has it). It is selected on b, and a is reset.
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("digit 4");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "霓虹");
    assert_eq!(committed.preedit, "");
    // A new composition can start right away afterwards (no leftovers in a or b).
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_on_a_shared_candidate_keeps_both_backends_in_step() {
    // The two backends give different candidates for hao, to show that b is still in the composition after selection.
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    // Merged: 你好 and 尼豪 (both have them), and 泥 (a prefix candidate of ni, both have it) rank before 你.
    assert_eq!(page_texts(&result), ["你好", "尼豪", "泥", "你", "尼"]);
    // Select 泥 (item 3): a and b both have it, and each selects. Remaining pinyin: hao.
    let committed = key(&mut rig.client, &session, digit(3))
        .await
        .expect("digit 3");
    assert_eq!(committed.commit_text, "泥");
    assert_eq!(committed.preedit, "hao");
    // With the remaining pinyin both backends are present: 好 is near the top on both sides, 皓 is b's first item and ranks before a's later candidates.
    assert_eq!(&page_texts(&committed)[..2], ["好", "皓"]);
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_replays_the_remaining_pinyin_on_a_backend_without_the_candidate() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    type_letters(&mut rig.client, &session, "nihao").await;
    // Select 你 (item 4, consumes 2 letters): only a has it. b does not have this candidate, so it must reset and replay "hao".
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("digit 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert_eq!(&page_texts(&committed)[..2], ["好", "皓"]);
    // After the replay, b's preedit is also hao: keep committing, and the whole sentence ends.
    let done = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    assert_eq!(done.commit_text, "好");
    assert_eq!(done.preedit, "");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Preedit notation differs (some with apostrophes, some without)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn backends_with_different_preedit_styles_fuse_by_letters() {
    // a's preedit is ni'hao and b's is nihao: compared by letters, both stay in the composition, and the same candidate merges into one item.
    let mut rig = rig(vec![
        fake_apostrophes("a", vec![]),
        fake("b", vec![("nihao", vec!["你好", "你号"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    // The display uses anchor backend a's own notation.
    assert_eq!(result.preedit, "ni'hao");
    // Exactly the same merged result as without apostrophes: no backend is dropped for a different notation, 你好 is not split in two,
    // whole-span candidates rank before prefix candidates, and the total is cut to the first 3 pages.
    assert_eq!(&page_texts(&result)[..3], ["你好", "尼豪", "你号"]);
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_replays_letters_when_the_anchor_uses_apostrophes() {
    let mut rig = rig(vec![
        fake_apostrophes("a", vec![]),
        fake("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    type_letters(&mut rig.client, &session, "nihao").await;
    // Only a has 你. b must reset and replay the remaining letters hao (the apostrophe must not be sent to it).
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("digit 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert_eq!(&page_texts(&committed)[..2], ["好", "皓"]);
    // After the replay b is aligned with a and still in the composition: b's 皓 made it into the merged result.
    assert!(page_texts(&committed).contains(&"皓"));
    let done = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    assert_eq!(done.commit_text, "好");
    assert_eq!(done.preedit, "");
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_replays_letters_on_a_backend_that_uses_apostrophes() {
    // Anchor a has no apostrophes; b has apostrophes and no 你. After selecting 你, b must replay hao, and it writes its preedit back as hao itself.
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake_apostrophes("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    assert_eq!(result.preedit, "nihao");
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("digit 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert!(page_texts(&committed).contains(&"皓"));
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_across_styles_keeps_a_shared_candidate_in_step() {
    // Both backends have 泥, but their consumed-length notation differs (a reports 3, including the apostrophe; b reports 2). After selecting 泥, both stop at hao.
    let mut rig = rig(vec![
        fake_apostrophes("a", vec![("ni", vec!["泥"])]),
        fake("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    let at = page_texts(&result)
        .iter()
        .position(|t| *t == "泥")
        .expect("merged result has 泥");
    let committed = key(&mut rig.client, &session, digit(at as u32 + 1))
        .await
        .expect("select 泥");
    assert_eq!(committed.commit_text, "泥");
    assert_eq!(committed.preedit, "hao");
    assert!(page_texts(&committed).contains(&"皓"));
    rig.finish().await;
}

#[tokio::test]
async fn select_rpc_uses_the_gateway_snapshot_and_rejects_a_stale_one() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let first = type_letters(&mut rig.client, &session, "n").await;
    let n_snapshot = first.page.as_ref().expect("candidate page").snapshot;
    // Keep typing: the candidates changed, so the snapshot number changed.
    let second = type_letters(&mut rig.client, &session, "i").await;
    let snapshot = second.page.as_ref().expect("candidate page").snapshot;
    assert_ne!(snapshot, n_snapshot, "the snapshot number must change on every re-merge");
    // Selection on the old snapshot is rejected.
    let stale = select(&mut rig.client, &session, 0, n_snapshot)
        .await
        .expect_err("old snapshot should be rejected");
    assert_eq!(stale.code, ClientErrorCode::StaleCandidates as i32);
    // Current snapshot: select item 2, 尼.
    let committed = select(&mut rig.client, &session, 1, snapshot)
        .await
        .expect("current snapshot should succeed");
    assert_eq!(committed.commit_text, "尼");
    rig.finish().await;
}

#[tokio::test]
async fn escape_clears_the_composition_on_every_backend() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    type_letters(&mut rig.client, &session, "ni").await;
    let cancelled = key(&mut rig.client, &session, VK_ESC).await.expect("Esc");
    assert_eq!(cancelled.code, PinyinOutcome::Cancelled as i32);
    assert_eq!(cancelled.preedit, "");
    // Restart: both lanes are present (total 15 means b also participates).
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Failures and isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_slow_secondary_backend_drops_out_without_slowing_the_key() {
    // Each RPC of b is fixed at 400 ms slow, exceeding pinyin_lane_wait_ms (100). a is normal.
    let mut slow = fake("b", vec![("ni", vec!["霓虹"])]);
    slow.faults.delay = Duration::from_millis(400);
    let mut rig = rig_with(vec![fake("a", vec![]), slow], 100, true).await;
    let session = open(&mut rig.client).await;
    let started = Instant::now();
    let result = key(&mut rig.client, &session, letter('n'))
        .await
        .expect("n");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(350),
        "secondary backend must not slow key presses: {elapsed:?}"
    );
    assert_eq!(result.preedit, "n");
    let result = key(&mut rig.client, &session, letter('i'))
        .await
        .expect("i");
    // b exited: only a's 14 candidates, no 霓虹 from b.
    assert_eq!(total(&result), 14);
    assert!(!page_texts(&result).contains(&"霓虹"));
    // a's composition commits as usual.
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    assert_eq!(committed.commit_text, "你");
    rig.finish().await;
}

#[tokio::test]
async fn a_slow_anchor_does_not_hold_back_a_select_another_backend_already_made() {
    // a (anchor, highest priority) is 500 ms slow per RPC, b is normal; both have 你. When selecting, a exceeds pinyin_lane_wait_ms (100)
    // without answering yet, b has already selected the same candidate: stop waiting for a, and the committed text is returned to the frontend immediately (the frontend's call deadline is only a few hundred milliseconds).
    let mut slow = fake("a", vec![]);
    slow.faults.delay = Duration::from_millis(500);
    let mut rig = rig_with(vec![slow, fake("b", vec![])], 100, true).await;
    let session = open(&mut rig.client).await;
    // In key presses a is the anchor and must be waited for; no timing here.
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&result)[0], "你");
    let started = Instant::now();
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    let elapsed = started.elapsed();
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "");
    assert!(
        elapsed < Duration::from_millis(400),
        "committing must not wait for a slow anchor backend: {elapsed:?}"
    );
    // The next composition starts as usual.
    let next = key(&mut rig.client, &session, letter('n')).await.expect("n");
    assert_eq!(next.preedit, "n");
    rig.finish().await;
}

#[tokio::test]
async fn a_lane_that_keeps_missing_is_evicted_and_stops_costing_time() {
    // b is 400 ms slow per RPC, with a 100 ms wait limit. A lane that misses within one composition already exits that composition,
    // but the start of the next composition still resets and queries it again, each time waiting up to the limit. Two consecutive misses evict it: later compositions no longer ask it.
    // The cooldown is set very long, so it is not probed again during the test.
    let mut slow = fake("b", vec![("ni", vec!["霓虹"])]);
    slow.faults.delay = Duration::from_millis(400);
    let mut rig = rig_extra(
        vec![fake("a", vec![]), slow],
        100,
        true,
        "pinyin_evict_after_misses = 2\npinyin_evict_cooldown_ms = 60000\n",
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut elapsed = Vec::new();
    for round in 0..5 {
        let started = Instant::now();
        let result = key(&mut rig.client, &session, letter('n'))
            .await
            .unwrap_or_else(|e| panic!("key press {round} failed: {e:?}"));
        elapsed.push(started.elapsed());
        assert!(!page_texts(&result).contains(&"霓虹"), "press {round}");
        key(&mut rig.client, &session, letter('i'))
            .await
            .expect("i");
        key(&mut rig.client, &session, VK_SPACE)
            .await
            .expect("space commit");
    }
    assert!(
        elapsed[0] >= Duration::from_millis(90),
        "before eviction, b's full limit must be waited: {elapsed:?}"
    );
    for later in &elapsed[2..] {
        assert!(
            *later < Duration::from_millis(60),
            "after eviction the composition no longer waits for b: {elapsed:?}"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_backend_that_disconnects_mid_composition_leaves_the_rest_working() {
    // b disconnects about 800 ms after startup.
    let mut dying = fake("b", vec![("ni", vec!["霓虹"])]);
    dying.faults.disconnect_after = Some(Duration::from_millis(800));
    let mut rig = rig(vec![fake("a", vec![]), dying]).await;
    let session = open(&mut rig.client).await;
    let first = key(&mut rig.client, &session, letter('n'))
        .await
        .expect("n");
    assert_eq!(first.preedit, "n");
    wait_pinyin_state(&mut rig.client, pb::ServiceState::Degraded).await;
    let result = key(&mut rig.client, &session, letter('i'))
        .await
        .expect("i");
    assert_eq!(result.preedit, "ni");
    assert_eq!(total(&result), 14, "b disconnected; only a's candidates remain");
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("space");
    assert_eq!(committed.commit_text, "你");
    rig.finish().await;
}

#[tokio::test]
async fn when_every_backend_is_gone_the_key_fails_and_the_composition_is_lost() {
    let mut a = fake("a", vec![]);
    a.faults.disconnect_after = Some(Duration::from_millis(800));
    let mut b = fake("b", vec![("ni", vec!["霓虹"])]);
    b.faults.disconnect_after = Some(Duration::from_millis(800));
    let mut rig = rig(vec![a, b]).await;
    let session = open(&mut rig.client).await;
    key(&mut rig.client, &session, letter('n'))
        .await
        .expect("n");
    wait_pinyin_state(&mut rig.client, pb::ServiceState::Unavailable).await;
    let error = key(&mut rig.client, &session, letter('i'))
        .await
        .expect_err("all backends unavailable");
    assert_eq!(error.code, ClientErrorCode::CapabilityUnavailable as i32);
    // Space no longer has a composition to commit.
    let after = key(&mut rig.client, &session, VK_SPACE).await;
    assert!(
        after
            .map(|r| r.code == PinyinOutcome::Unhandled as i32)
            .unwrap_or(true),
        "composition discarded, space must not commit"
    );
    rig.finish().await;
}

#[tokio::test]
async fn closing_a_session_resets_every_backend_so_another_session_can_use_them() {
    // A fake backend lets only one session hold pinyin at a time. The first session has a composition on both backends; after it closes, the second session can use both.
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let first = open(&mut rig.client).await;
    type_letters(&mut rig.client, &first, "ni").await;
    close(&mut rig.client, &first).await;
    let second = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &second, "ni").await;
    assert_eq!(total(&result), 15, "both backends should already be released");
    rig.finish().await;
}

#[tokio::test]
async fn a_second_session_cannot_start_while_the_first_holds_the_backends() {
    // As a control for the previous test: without closing the first session, the second session gets no backend.
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["霓虹"])]),
    ])
    .await;
    let first = open(&mut rig.client).await;
    type_letters(&mut rig.client, &first, "n").await;
    let second = open(&mut rig.client).await;
    let error = key(&mut rig.client, &second, letter('n'))
        .await
        .expect_err("backend held by the first session");
    assert_eq!(error.code, ClientErrorCode::CapabilityUnavailable as i32);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Config and state
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_single_entry_in_pinyin_engines_picks_that_backend_only() {
    // Both declare pinyin, but only b is listed in pinyin_engines: takes the original single-backend path and only looks at b.
    let specs = vec![fake("a", vec![]), fake("b", vec![("ni", vec!["霓虹"])])];
    let mut fakes = Vec::new();
    for spec in &specs {
        fakes.push(start_fake(spec).await);
    }
    let ports: Vec<(&str, u16)> = specs
        .iter()
        .zip(&fakes)
        .map(|(spec, fake)| (spec.id, port_of(fake)))
        .collect();
    let mut rig = start(&ports, &["b"], 150, fakes, true).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&result), ["霓虹"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Source info (decision 0014): who gave each candidate, who participates, and why the first item is what it is
// ---------------------------------------------------------------------------

#[tokio::test]
async fn each_candidate_reports_which_backends_gave_it() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    // 你 and 尼 are given by both; 泥 only by a; 霓虹 only by b.
    assert_eq!(page_texts(&result), ["你", "尼", "泥", "霓虹", "呢"]);
    assert_eq!(page_sources(&result), ["a,b", "a,b", "a", "b", "a"]);
    assert_eq!(
        page_lanes(&result),
        [("a".to_string(), true), ("b".to_string(), true)]
    );
    // The first item is anchor backend a's own first item.
    assert_eq!(preferred(&result), pb::PreferredReason::Anchor as i32);
    rig.finish().await;
}

#[tokio::test]
async fn a_majority_first_choice_is_reported_as_consensus() {
    // a's first item is 尼; b's and c's first items are 你: strictly more than half, so it replaces the anchor backend's first item.
    let mut rig = rig(vec![
        fake("a", vec![("ni", vec!["尼", "你"])]),
        fake("b", vec![("ni", vec!["你", "尼"])]),
        fake("c", vec![("ni", vec!["你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&result)[0], "你");
    assert_eq!(page_sources(&result)[0], "a,b,c");
    assert_eq!(preferred(&result), pb::PreferredReason::Consensus as i32);
    rig.finish().await;
}

#[tokio::test]
async fn a_backend_that_dropped_out_is_marked_and_stops_giving_sources() {
    let mut slow = fake("b", vec![("ni", vec!["霓虹"])]);
    slow.faults.delay = Duration::from_millis(400);
    let mut rig = rig_with(vec![fake("a", vec![]), slow], 100, true).await;
    let session = open(&mut rig.client).await;
    key(&mut rig.client, &session, letter('n')).await.expect("n");
    let result = key(&mut rig.client, &session, letter('i')).await.expect("i");
    // b exited: it is still in lanes but marked as exited; the candidates' source is only a; with one lane left there is no "preferred" reason.
    assert_eq!(
        page_lanes(&result),
        [("a".to_string(), true), ("b".to_string(), false)]
    );
    assert!(page_sources(&result).iter().all(|s| s == "a"));
    assert_eq!(preferred(&result), pb::PreferredReason::Unspecified as i32);
    rig.finish().await;
}

#[tokio::test]
async fn a_single_backend_path_sends_no_source_information() {
    let specs = vec![fake("a", vec![]), fake("b", vec![("ni", vec!["霓虹"])])];
    let mut fakes = Vec::new();
    for spec in &specs {
        fakes.push(start_fake(spec).await);
    }
    let ports: Vec<(&str, u16)> = specs
        .iter()
        .zip(&fakes)
        .map(|(spec, fake)| (spec.id, port_of(fake)))
        .collect();
    let mut rig = start(&ports, &["b"], 150, fakes, true).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert!(page_sources(&result).is_empty());
    assert!(page_lanes(&result).is_empty());
    assert_eq!(preferred(&result), pb::PreferredReason::Unspecified as i32);
    rig.finish().await;
}

#[tokio::test]
async fn capability_status_aggregates_the_configured_backends() {
    let mut degraded = fake("b", vec![]);
    degraded.health = FakeHealth::Degraded;
    let mut rig = rig(vec![fake("a", vec![]), degraded]).await;
    wait_pinyin_state(&mut rig.client, pb::ServiceState::Degraded).await;
    let status = pinyin_status(&mut rig.client).await;
    assert!(status.usable);
    assert!(
        status.detail.contains("multi-pinyin backends") && status.detail.contains("2/2"),
        "status detail should summarize each lane: {}",
        status.detail
    );
    rig.finish().await;
}

#[test]
fn config_rejects_unknown_and_duplicate_pinyin_engines() {
    let backends = "\n[[backend]]\nid = \"a\"\naddress = \"tcp:127.0.0.1:1\"\n";
    let unknown = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_engines = [\"a\", \"zzz\"]\n{backends}"
    );
    let error = GatewayConfig::from_toml_str(&unknown).expect_err("unregistered backend should be rejected");
    assert!(
        error.to_string().contains("gateway.pinyin_engines"),
        "{error}"
    );
    let duplicate = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_engines = [\"a\", \"a\"]\n{backends}"
    );
    let error = GatewayConfig::from_toml_str(&duplicate).expect_err("duplicate should be rejected");
    assert!(error.to_string().contains("more than once"), "{error}");
    let zero_wait =
        format!("[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_lane_wait_ms = 0\n{backends}");
    assert!(GatewayConfig::from_toml_str(&zero_wait).is_err());
    let fine =
        format!("[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_engines = [\"a\"]\n{backends}");
    let config = GatewayConfig::from_toml_str(&fine).expect("a single item is a valid config");
    assert_eq!(config.gateway.pinyin_engines.len(), 1, "one item is not multi-backend");
    assert_eq!(config.gateway.pinyin_lane_wait_ms, 150);
}

// ---------------------------------------------------------------------------
// Deep reading: after a key pause, deeper candidates are merged in the background (decision 0018)
// ---------------------------------------------------------------------------

async fn page(client: &mut Client, session: &str, direction: pb::PageDirection) -> pb::CandidatePage {
    let response = bounded(
        "PinyinPage",
        client.pinyin_page(PinyinPageRequest {
            session_id: session.to_string(),
            direction: direction as i32,
        }),
    )
    .await
    .expect("PinyinPage transport should succeed")
    .into_inner();
    match response.outcome.expect("should have outcome") {
        pb::pinyin_page_response::Outcome::Page(page) => page,
        pb::pinyin_page_response::Outcome::Error(error) => panic!("page turn failed: {error:?}"),
    }
}

/// Two fake backends declaring deep reading: 共识 ranks 6th and 7th on both, so it is not visible when key presses carry only the first page.
fn deep_pair() -> Vec<Fake> {
    vec![
        fake_deep(
            "a",
            vec![("nihao", vec!["你好", "甲一", "甲二", "甲三", "甲四", "共识", "甲六"])],
        ),
        fake_deep(
            "b",
            vec![("nihao", vec!["你好", "乙一", "乙二", "乙三", "乙四", "乙五", "共识"])],
        ),
    ]
}

#[tokio::test]
async fn deeper_candidates_are_integrated_after_the_first_page_which_stays_put() {
    let mut rig = rig(deep_pair()).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    // Key presses carry only the first page: 5 per lane, 9 after merging; 共识 has not appeared yet.
    let first_page: Vec<String> = page_texts(&result).iter().map(|t| t.to_string()).collect();
    assert_eq!(first_page, ["你好", "甲一", "乙一", "甲二", "乙二"]);
    assert_eq!(total(&result), 9);

    // After the pause, deep reading and merging run in the background: 共识 is in both lanes, a unanimous majority, and ranks first on page 2.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let second = page(&mut rig.client, &session, pb::PageDirection::Next).await;
    assert_eq!(second.texts.first().map(String::as_str), Some("共识"), "{second:?}");
    assert!(second.total > 9, "candidates increased after deep reading: {second:?}");
    // Page 1 did not change at all.
    let back = page(&mut rig.client, &session, pb::PageDirection::Previous).await;
    assert_eq!(back.texts, first_page);
    rig.finish().await;
}

#[tokio::test]
async fn selecting_on_the_first_page_with_the_old_snapshot_still_works_after_integration() {
    let mut rig = rig(deep_pair()).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    let old = result.page.as_ref().expect("candidate page").snapshot;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Background merging changed the snapshot number; the frontend holds the old one, and selection on page 1 is still valid.
    let committed = select(&mut rig.client, &session, 1, old)
        .await
        .expect("old snapshot should be valid on page 1");
    assert_eq!(committed.commit_text, "甲一");
    // A snapshot that is not from this segment's candidates is still stale.
    type_letters(&mut rig.client, &session, "nihao").await;
    let stale = select(&mut rig.client, &session, 0, old).await;
    assert_eq!(stale.err().map(|e| e.code), Some(ClientErrorCode::StaleCandidates as i32));
    rig.finish().await;
}

#[tokio::test]
async fn a_new_key_cancels_the_pending_deep_read() {
    let mut rig = rig(deep_pair()).await;
    let session = open(&mut rig.client).await;
    type_letters(&mut rig.client, &session, "nihao").await;
    // A key arrives while deep reading is still waiting for the pause (nihaox has no entry): it is based on the new candidates, the old deep reading is discarded, and its old result is not merged in.
    let result = key(&mut rig.client, &session, letter('x')).await.expect("key press");
    let before = page_texts(&result).iter().map(|t| t.to_string()).collect::<Vec<_>>();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let page_one = page(&mut rig.client, &session, pb::PageDirection::Previous).await;
    assert_eq!(page_one.texts, before);
    assert!(!page_one.texts.iter().any(|t| t == "共识"));
    rig.finish().await;
}

#[tokio::test]
async fn pinyin_events_stream_pushes_the_integrated_page_without_a_voice_stream() {
    let mut rig = rig(deep_pair()).await;
    let session = open(&mut rig.client).await;
    // Open only the pinyin event stream, not the voice SessionEvents: pinyin and voice pushes are separate.
    let mut events = rig
        .client
        .pinyin_events(pb::PinyinEventsRequest {
            session_id: session.clone(),
        })
        .await
        .expect("PinyinEvents should start")
        .into_inner();
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    let old = result.page.as_ref().expect("candidate page").snapshot;
    assert_eq!(total(&result), 9);

    // After the pause, background merging pushes an update through the pinyin event stream: the current page (page 1) is unchanged, the total grows, and the snapshot number is updated.
    let event = tokio::time::timeout(WAIT, events.message())
        .await
        .expect("should receive the merge update in time")
        .expect("event stream should not error")
        .expect("event stream should not end early");
    assert_eq!(event.seq, 1);
    let Some(pb::pinyin_event::Event::CandidatesUpdated(update)) = event.event else {
        panic!("should be a candidate update: {event:?}");
    };
    let page = update.page.expect("update carries the current page");
    assert_eq!(page.page_index, 0);
    assert_eq!(page.texts, ["你好", "甲一", "乙一", "甲二", "乙二"]);
    assert!(page.total > 9, "candidates increased after merging: {page:?}");
    assert_ne!(page.snapshot, old);

    // The new snapshot in the event can be used directly for selection.
    let committed = select(&mut rig.client, &session, 1, page.snapshot)
        .await
        .expect("select on the new snapshot");
    assert_eq!(committed.commit_text, "甲一");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Segment-by-segment parsing of streaming input (decision 0021)
// ---------------------------------------------------------------------------

type Events = tonic::Streaming<pb::PinyinEvent>;

async fn open_events(client: &mut Client, session: &str) -> Events {
    client
        .pinyin_events(pb::PinyinEventsRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("PinyinEvents should start")
        .into_inner()
}

async fn resolve(
    client: &mut Client,
    session: &str,
    segment_id: u64,
    revision: u64,
    letters: &str,
    supersedes: u64,
) -> Result<(), pb::ClientError> {
    let reply = bounded(
        "PinyinResolve",
        client.pinyin_resolve(pb::PinyinResolveRequest {
            session_id: session.to_string(),
            segment_id,
            revision,
            letters: letters.to_string(),
            supersedes,
            pinyin_engines: Vec::new(),
        }),
    )
    .await
    .expect("PinyinResolve transport should succeed")
    .into_inner();
    match reply.outcome.expect("should have a result") {
        pb::pinyin_resolve_response::Outcome::Accepted(()) => Ok(()),
        pb::pinyin_resolve_response::Outcome::Error(error) => Err(error),
    }
}

/// Collect events until the `done` for a given (segment, revision); return all of its pushes (in arrival order).
async fn collect_segment(
    events: &mut Events,
    segment_id: u64,
    revision: u64,
) -> Vec<pb::PinyinSegmentResolved> {
    let mut seen = Vec::new();
    loop {
        let event = bounded("wait for segment_resolved", events.message())
            .await
            .expect("event stream should not error")
            .expect("event stream should not end early");
        if let Some(pb::pinyin_event::Event::SegmentResolved(resolved)) = event.event {
            let ours = resolved.segment_id == segment_id && resolved.revision == revision;
            let done = resolved.done;
            if ours {
                seen.push(resolved);
                if done {
                    return seen;
                }
            }
        }
    }
}

fn lane_active(resolved: &pb::PinyinSegmentResolved, id: &str) -> bool {
    resolved
        .lanes
        .iter()
        .find(|lane| lane.engine_id == id)
        .is_some_and(|lane| lane.state == pb::PinyinLaneState::Active as i32)
}

#[tokio::test]
async fn resolve_is_acknowledged_at_once_and_the_fused_candidates_follow_on_the_event_stream() {
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    let started = Instant::now();
    resolve(&mut rig.client, &session, 7, 1, "ni", 0)
        .await
        .expect("should accept");
    assert!(started.elapsed() < Duration::from_millis(100), "acknowledgement must not wait for backends");

    let pushes = collect_segment(&mut events, 7, 1).await;
    let last = pushes.last().expect("at least one push");
    assert!(last.done);
    assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
    assert!(last.texts.iter().any(|t| t == "你"), "has a's candidates");
    assert!(last.texts.iter().any(|t| t == "霓虹"), "has b's candidates");
    // Each push's snapshot is higher than the previous one.
    assert!(
        pushes.windows(2).all(|w| w[0].snapshot < w[1].snapshot),
        "{pushes:?}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_newer_revision_of_a_segment_is_answered_and_snapshots_keep_rising_across_revisions() {
    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    resolve(&mut rig.client, &session, 1, 1, "n", 0).await.expect("rev 1");
    resolve(&mut rig.client, &session, 1, 2, "ni", 1).await.expect("rev 2");
    let second = collect_segment(&mut events, 1, 2).await;
    let last = second.last().expect("push");
    assert!(last.texts.iter().any(|t| t == "你"), "{last:?}");

    // Later update revisions get a higher snapshot: the frontend only adopts results with a higher snapshot.
    resolve(&mut rig.client, &session, 1, 3, "ni", 0).await.expect("rev 3");
    let third = collect_segment(&mut events, 1, 3).await;
    assert!(third[0].snapshot > last.snapshot);
    rig.finish().await;
}

#[tokio::test]
async fn a_slow_secondary_backend_is_left_out_of_a_segment_answer_then_evicted() {
    // b is 400 ms slow and the segment deadline is 100 ms; two consecutive misses evict it, and the cooldown is long.
    let mut slow = fake("b", vec![("ni", vec!["霓虹"])]);
    slow.faults.delay = Duration::from_millis(400);
    let mut rig = rig_extra(
        vec![fake("a", vec![]), slow],
        150,
        true,
        "pinyin_segment_deadline_ms = 100\npinyin_evict_after_misses = 2\npinyin_evict_cooldown_ms = 60000\n",
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    let mut elapsed = Vec::new();
    for n in 1..=4u64 {
        let started = Instant::now();
        resolve(&mut rig.client, &session, n, 1, "ni", 0).await.expect("accept");
        let pushes = collect_segment(&mut events, n, 1).await;
        elapsed.push(started.elapsed());
        let last = pushes.last().expect("push");
        assert!(lane_active(last, "a") && !lane_active(last, "b"), "segment {n}: {last:?}");
        assert!(last.texts.iter().any(|t| t == "你"));
        assert!(!last.texts.iter().any(|t| t == "霓虹"), "b did not catch up");
    }
    assert!(
        elapsed[0] >= Duration::from_millis(90),
        "before eviction, the full deadline must be waited: {elapsed:?}"
    );
    assert!(
        elapsed[3] < Duration::from_millis(60),
        "after eviction no longer waits for b: {elapsed:?}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn resolve_rejects_bad_letters_and_needs_the_event_stream_and_a_session() {
    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let session = open(&mut rig.client).await;

    // No event stream open: the result has nowhere to go, so reject.
    let error = resolve(&mut rig.client, &session, 1, 1, "ni", 0)
        .await
        .expect_err("no event stream open");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);

    let _events = open_events(&mut rig.client, &session).await;
    for bad in ["", "n i", "ni'hao", "你好", &"a".repeat(65)] {
        let error = resolve(&mut rig.client, &session, 1, 1, bad, 0)
            .await
            .expect_err("letters are invalid");
        assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32, "{bad:?}");
    }
    let error = resolve(&mut rig.client, &session, 1, 0, "ni", 0)
        .await
        .expect_err("revision must start at 1");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);

    let error = resolve(&mut rig.client, "nobody", 1, 1, "ni", 0)
        .await
        .expect_err("unknown session");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    rig.finish().await;
}

#[tokio::test]
async fn cancel_of_a_segment_is_accepted_even_when_nothing_is_running() {
    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let session = open(&mut rig.client).await;
    let reply = bounded(
        "PinyinResolveCancel",
        rig.client.pinyin_resolve_cancel(pb::PinyinResolveCancelRequest {
            session_id: session,
            segment_id: 9,
            revision: 1,
        }),
    )
    .await
    .expect("transport")
    .into_inner();
    assert!(matches!(
        reply.outcome,
        Some(pb::pinyin_resolve_cancel_response::Outcome::Result(()))
    ));
    rig.finish().await;
}

#[tokio::test]
async fn sessions_resolving_at_once_share_the_backends_in_turn_and_leave_them_free() {
    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let first = open(&mut rig.client).await;
    let second = open(&mut rig.client).await;
    let mut first_events = open_events(&mut rig.client, &first).await;
    let mut second_events = open_events(&mut rig.client, &second).await;

    for n in 1..=3u64 {
        resolve(&mut rig.client, &first, n, 1, "ni", 0).await.expect("first session");
        resolve(&mut rig.client, &second, n, 1, "hao", 0).await.expect("second session");
    }
    for n in 1..=3u64 {
        let ni = collect_segment(&mut first_events, n, 1).await;
        let last = ni.last().expect("push");
        assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
        assert!(last.texts.iter().any(|t| t == "你"));
        let hao = collect_segment(&mut second_events, n, 1).await;
        let last = hao.last().expect("push");
        assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
        assert!(last.texts.iter().any(|t| t == "好"));
    }
    // After everything is done the backends are empty: compositions on the synchronous path can start normally.
    let result = type_letters(&mut rig.client, &first, "ni").await;
    assert_eq!(result.preedit, "ni");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Input-context reordering (decision 0022)
// ---------------------------------------------------------------------------

/// Both backends give the same three words for "ni": the merged order is their own order, which makes it easy to see whether the context moved them.
fn context_rig() -> Vec<Fake> {
    let lexicon = vec![("ni", vec!["尼姑", "你们", "泥巴"])];
    vec![fake("a", lexicon.clone()), fake("b", lexicon)]
}

fn input_context(app: &str, kind: pb::InputFieldKind, before: &str) -> pb::InputContext {
    pb::InputContext {
        app_id: app.to_string(),
        field_kind: kind as i32,
        before_cursor: before.to_string(),
    }
}

/// The first key press carries context, the others do not; returns the last result.
async fn type_with_context(
    client: &mut Client,
    session: &str,
    letters: &str,
    context: Option<pb::InputContext>,
) -> PinyinResult {
    let mut context = context;
    let mut last = None;
    for c in letters.chars() {
        last = Some(
            key_with_context(client, session, letter(c), context.take())
                .await
                .unwrap_or_else(|e| panic!("key {c} failed: {e:?}")),
        );
    }
    last.expect("at least one letter")
}

#[tokio::test]
async fn without_context_the_order_is_unchanged() {
    let mut rig = rig(context_rig()).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&result), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

#[tokio::test]
async fn text_before_the_cursor_promotes_a_candidate_seen_nearby() {
    let mut rig = rig(context_rig()).await;
    let session = open(&mut rig.client).await;
    let ctx = input_context("org.kde.kate", pb::InputFieldKind::Normal, "我们和你们一起去");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["你们", "尼姑", "泥巴"]);
    rig.finish().await;
}

#[tokio::test]
async fn context_is_bound_to_one_composition_only() {
    let mut rig = rig(context_rig()).await;
    let session = open(&mut rig.client).await;
    let ctx = input_context("org.kde.kate", pb::InputFieldKind::Normal, "我们和你们一起去");
    let first = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&first), ["你们", "尼姑", "泥巴"]);
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc clears the composition");
    // The next composition carries no context: it must not reuse the previous one.
    let second = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&second), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

#[tokio::test]
async fn sensitive_field_context_is_ignored() {
    let mut rig = rig(context_rig()).await;
    let session = open(&mut rig.client).await;
    let ctx = input_context("firefox", pb::InputFieldKind::Sensitive, "我们和你们一起去");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

#[tokio::test]
async fn context_rerank_can_be_switched_off() {
    let mut rig = rig_extra(context_rig(), 150, true, "context_rerank = false").await;
    let session = open(&mut rig.client).await;
    let ctx = input_context("org.kde.kate", pb::InputFieldKind::Normal, "我们和你们一起去");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

#[tokio::test]
async fn app_profile_promotes_its_phrases_and_a_hostile_app_id_reads_nothing() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("konsole.txt"), "# 终端常用\n泥巴\n").expect("write app profile");
    std::fs::write(dir.path().join("secret.txt"), "你们\n").expect("write another profile");
    let extra = format!("context_dir = \"{}\"", dir.path().display());
    let mut rig = rig_extra(context_rig(), 150, true, &extra).await;
    let session = open(&mut rig.client).await;

    let ctx = input_context("konsole", pb::InputFieldKind::Terminal, "");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["泥巴", "尼姑", "你们"]);
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc clears the composition");

    // A program id with path traversal reads no profile; there is no other signal, so the order is unchanged.
    let ctx = input_context("../secret", pb::InputFieldKind::Terminal, "");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Incremental append in segment parsing (decision 0021): the composition is kept in the backend, and an append at the end sends only the new letters
// ---------------------------------------------------------------------------

/// Parse a segment and wait for its last push.
async fn resolve_final(
    client: &mut Client,
    events: &mut Events,
    session: &str,
    segment_id: u64,
    revision: u64,
    letters: &str,
) -> pb::PinyinSegmentResolved {
    resolve(client, session, segment_id, revision, letters, 0)
        .await
        .unwrap_or_else(|e| panic!("accept {letters}: {e:?}"));
    collect_segment(events, segment_id, revision).await.pop().expect("at least one push")
}

fn stats(rig: &Rig) -> Vec<pinshuo_backend_fake::engine::PinyinStats> {
    rig.fakes.iter().map(|f| f.pinyin_stats()).collect()
}

fn words_rig() -> Vec<Fake> {
    let lexicon = vec![("nihao", vec!["你好"]), ("nihaoma", vec!["你好吗"]), ("woshi", vec!["我是"])];
    vec![fake("a", lexicon.clone()), fake("b", lexicon)]
}

#[tokio::test]
async fn typing_a_segment_one_letter_at_a_time_sends_each_key_to_each_backend_once() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    let word = "nihao";
    let mut last = None;
    for n in 1..=word.len() {
        last = Some(resolve_final(&mut rig.client, &mut events, &session, 1, n as u64, &word[..n]).await);
    }
    let last = last.unwrap();
    assert!(lane_active(&last, "a") && lane_active(&last, "b"), "{last:?}");
    assert!(last.texts.iter().any(|t| t == "你好"), "{:?}", last.texts);

    for (i, s) in stats(&rig).iter().enumerate() {
        // A full replay takes 1+2+3+4+5 = 15 keys; an increment takes only 5.
        assert_eq!(s.keys, word.len() as u64, "keys received by backend {i}");
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some(word), "composition still kept in the backend");
    }
    rig.finish().await;
}

#[tokio::test]
async fn segment_results_say_how_many_letters_each_candidate_consumes() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    // The whole span matches: letters consumed equal the letters in this segment.
    let whole = resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await;
    assert_eq!(whole.consumed.len(), whole.texts.len(), "{whole:?}");
    let at = whole.texts.iter().position(|t| t == "你好").expect("has 你好");
    assert_eq!(whole.consumed[at], 5);

    // The whole span does not match and only the prefix has an entry: candidates consume only the prefix, and the frontend parses the remaining letters next (decision 0047).
    let prefix = resolve_final(&mut rig.client, &mut events, &session, 2, 1, "nihaowoshi").await;
    assert_eq!(prefix.consumed.len(), prefix.texts.len(), "{prefix:?}");
    let at = prefix.texts.iter().position(|t| t == "你好").unwrap_or_else(|| panic!("expected a prefix-only 你好: {prefix:?}"));
    assert_eq!(prefix.consumed[at], 5, "{prefix:?}");
    assert!(prefix.consumed.iter().all(|&c| (1..=10).contains(&c)), "{prefix:?}");
    rig.finish().await;
}

#[tokio::test]
async fn an_incremental_answer_equals_a_fresh_replay_of_the_same_letters() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    for n in 1..=5usize {
        resolve_final(&mut rig.client, &mut events, &session, 1, n as u64, &"nihao"[..n]).await;
    }
    let incremental = resolve_final(&mut rig.client, &mut events, &session, 1, 6, "nihaoma").await;
    // Another segment (different segment number) has no kept composition, so it must replay the whole span.
    let fresh = resolve_final(&mut rig.client, &mut events, &session, 2, 1, "nihaoma").await;
    assert_eq!(incremental.texts, fresh.texts);
    assert!(incremental.texts.iter().any(|t| t == "你好吗"), "{:?}", incremental.texts);
    rig.finish().await;
}

#[tokio::test]
async fn deleting_or_editing_inside_the_segment_replays_it() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await; // 5 keys
    let before = stats(&rig)[0].keys;
    assert_eq!(before, 5);

    resolve_final(&mut rig.client, &mut events, &session, 1, 2, "niha").await; // Trailing letter deleted: replay 4
    assert_eq!(stats(&rig)[0].keys, before + 4);
    let after_delete = stats(&rig)[0].keys;

    resolve_final(&mut rig.client, &mut events, &session, 1, 3, "nihao").await; // Appended after the sent niha: 1
    assert_eq!(stats(&rig)[0].keys, after_delete + 1);
    let after_append = stats(&rig)[0].keys;

    let edited = resolve_final(&mut rig.client, &mut events, &session, 1, 4, "nxhao").await; // Middle changed: replay 5
    assert_eq!(stats(&rig)[0].keys, after_append + 5);
    assert_eq!(stats(&rig)[0].composing.as_ref().map(|c| c.1.as_str()), Some("nxhao"));
    assert!(!edited.texts.iter().any(|t| t == "你好"), "edited letters must not carry old results: {:?}", edited.texts);
    rig.finish().await;
}

#[tokio::test]
async fn another_session_takes_over_a_backend_by_releasing_the_previous_owner() {
    let mut rig = rig(words_rig()).await;
    let first = open(&mut rig.client).await;
    let second = open(&mut rig.client).await;
    let mut first_events = open_events(&mut rig.client, &first).await;
    let mut second_events = open_events(&mut rig.client, &second).await;

    resolve_final(&mut rig.client, &mut first_events, &first, 1, 1, "ni").await;
    assert_eq!(stats(&rig)[0].composing.as_ref().map(|c| c.0.as_str()), Some(first.as_str()));
    let hao = resolve_final(&mut rig.client, &mut second_events, &second, 1, 1, "woshi").await;
    assert!(lane_active(&hao, "a") && lane_active(&hao, "b"), "{hao:?}");
    assert!(hao.texts.iter().any(|t| t == "我是"));
    assert_eq!(stats(&rig)[0].composing, Some((second.clone(), "woshi".to_string())));
    // The first session comes back to append: the previous owner has changed, so it must replay rather than continue on someone else's composition.
    let again = resolve_final(&mut rig.client, &mut first_events, &first, 1, 2, "nihao").await;
    assert!(again.texts.iter().any(|t| t == "你好"), "{:?}", again.texts);
    assert_eq!(stats(&rig)[0].composing, Some((first, "nihao".to_string())));
    rig.finish().await;
}

#[tokio::test]
async fn a_sync_key_from_another_session_is_not_blocked_by_a_held_segment() {
    let mut rig = rig(words_rig()).await;
    let first = open(&mut rig.client).await;
    let second = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &first).await;

    resolve_final(&mut rig.client, &mut events, &first, 1, 1, "nihao").await;
    assert!(stats(&rig)[0].composing.is_some(), "segment composition still kept in the backend");
    // Without releasing here the backend returns ENGINE_BUSY (like the real backend, the fake holds only one composition at a time).
    let result = type_letters(&mut rig.client, &second, "ni").await;
    assert_eq!(result.preedit, "ni");
    rig.finish().await;
}

#[tokio::test]
async fn the_held_composition_is_released_when_idle_cancelled_or_the_session_closes() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    // Cancel: released quickly.
    resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    rig.client
        .pinyin_resolve_cancel(pb::PinyinResolveCancelRequest { session_id: session.clone(), segment_id: 1, revision: 1 })
        .await
        .expect("cancel");
    // The idle timer is 2 seconds; cancel must release on its own, quickly, and not rely on it.
    wait_until_within(Duration::from_millis(1000), "release after cancel", || stats(&rig).iter().all(|s| s.composing.is_none())).await;

    // Idle: released when due (wait at most one idle period plus a margin).
    resolve_final(&mut rig.client, &mut events, &session, 2, 1, "woshi").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    wait_until("release after idle", || stats(&rig).iter().all(|s| s.composing.is_none())).await;

    // Release the session: released.
    resolve_final(&mut rig.client, &mut events, &session, 3, 1, "nihao").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    let closed = rig.client.close_session(CloseSessionRequest { session_id: session.clone() }).await;
    assert!(closed.is_ok());
    wait_until_within(Duration::from_millis(1000), "release after closing the session", || stats(&rig).iter().all(|s| s.composing.is_none())).await;
    rig.finish().await;
}

async fn wait_until(what: &str, done: impl FnMut() -> bool) {
    wait_until_within(Duration::from_secs(6), what, done).await;
}

async fn wait_until_within(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "not reached: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn a_job_cut_off_in_the_middle_leaves_a_state_that_is_replayed_not_trusted() {
    // Each backend call is fixed at 60 ms slow: "nihao" takes over 300 ms; at 100 ms a newer revision arrives and aborts the in-flight old task.
    let slow = |id| Fake { faults: Faults { delay: Duration::from_millis(60), ..Faults::default() }, ..fake(id, vec![]) };
    let mut rig = rig(vec![slow("a"), slow("b")]).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    resolve(&mut rig.client, &session, 1, 1, "nihao", 0).await.expect("rev 1");
    tokio::time::sleep(Duration::from_millis(130)).await;
    resolve(&mut rig.client, &session, 1, 2, "nihaoma", 1).await.expect("rev 2");
    let last = collect_segment(&mut events, 1, 2).await.pop().unwrap();
    assert!(lane_active(&last, "a") && lane_active(&last, "b"), "{last:?}");
    for s in stats(&rig) {
        assert_eq!(s.composing.map(|c| c.1), Some("nihaoma".to_string()), "the backend holds exactly the new letters, not polluted by half-finished old letters");
    }
    rig.finish().await;
}

/// A random series of edits (append, delete at end, insert in the middle, replace the whole span, switch segment, another session interleaving): each step's result must match exactly a full replay on a fresh backend.
#[tokio::test]
async fn random_edit_sequences_give_the_same_answers_as_fresh_replays() {
    const WORDS: [&str; 8] = ["ni", "hao", "wo", "men", "zhong", "guo", "ren", "shi"];
    let mut rng = 0x9E3779B97F4A7C15u64;
    let mut next = move |n: u64| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % n
    };

    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let mut control = rig_extra(vec![fake("a", vec![]), fake("b", vec![])], 150, true, "").await;
    let session = open(&mut rig.client).await;
    let other = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;
    let mut other_events = open_events(&mut rig.client, &other).await;

    let mut segments: Vec<(u64, String, u64)> = vec![(1, String::new(), 0)]; // (segment id, letters, revision)
    let (mut appends, mut replays, mut other_runs) = (0u32, 0u32, 0u32);
    let mut revision = 0u64;
    let mut last_at = 0usize;
    for step in 0..60u32 {
        let pick = next(100);
        // Usually keep editing the previous segment (like real typing), occasionally jump to another segment.
        let at = if next(100) < 75 { last_at.min(segments.len() - 1) } else { next(segments.len() as u64) as usize };
        last_at = at;
        let (segment_id, letters, rev) = segments[at].clone();
        let mut text = letters.clone();
        let mut kind = "append";
        if pick < 55 || text.is_empty() {
            text.push_str(WORDS[next(WORDS.len() as u64) as usize]);
        } else if pick < 70 {
            text.pop();
            kind = "delete";
        } else if pick < 80 {
            let at = next(text.len() as u64 + 1) as usize;
            text.insert_str(at, WORDS[next(WORDS.len() as u64) as usize]);
            kind = "insert";
        } else if pick < 88 {
            text = WORDS[next(WORDS.len() as u64) as usize].to_string();
            kind = "replace";
        } else if pick < 94 {
            let id = segments.len() as u64 + 1;
            segments.push((id, String::new(), 0));
            continue;
        } else {
            // Another session parses a segment on the same backends: the previous owner must be released.
            other_runs += 1;
            revision += 1;
            resolve_final(&mut rig.client, &mut other_events, &other, 1, revision, "woshi").await;
            continue;
        }
        if text.is_empty() || text.len() > 60 {
            continue;
        }
        revision += 1;
        let before: u64 = stats(&rig).iter().map(|s| s.keys).sum();
        let got = resolve_final(&mut rig.client, &mut events, &session, segment_id, revision.max(rev + 1), &text).await;
        let sent: u64 = stats(&rig).iter().map(|s| s.keys).sum::<u64>() - before;
        if sent < 2 * text.len() as u64 {
            appends += 1;
        } else {
            replays += 1;
        }
        segments[at] = (segment_id, text.clone(), revision.max(rev + 1));

        // Control: a fresh session replays the whole span on fresh backends.
        let fresh_session = open(&mut control.client).await;
        let mut fresh_events = open_events(&mut control.client, &fresh_session).await;
        let want = resolve_final(&mut control.client, &mut fresh_events, &fresh_session, 1, 1, &text).await;
        assert_eq!(got.texts, want.texts, "step {step} ({kind}): {letters} -> {text}");
        assert!(lane_active(&got, "a") && lane_active(&got, "b"), "step {step}: {got:?}");
        let _ = control.client.close_session(CloseSessionRequest { session_id: fresh_session }).await;
    }
    // Coverage: increments and replays both really happened, and another session interleaved; otherwise this test proves nothing.
    assert!(appends >= 10, "increments happened only {appends} times");
    assert!(replays >= 5, "replays happened only {replays} times");
    assert!(other_runs >= 1, "another session never interleaved");
    rig.finish().await;
    control.finish().await;
}

// ---------------------------------------------------------------------------
// An in-progress composition meets a registration (decision 0035): the list used when the composition started does not change until it ends
// ---------------------------------------------------------------------------

/// Auto-registering Gateway: backends are sockets in `dir`, the list is derived from the registry, and it is rescanned every 100 ms.
async fn discovering_rig(dir: &Path, specs: Vec<Fake>) -> Rig {
    let mut fakes = Vec::new();
    for spec in &specs {
        fakes.push(start_discovered(dir, spec).await);
    }
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\n\
         discover_interval_ms = 100\npinyin_lane_wait_ms = 150\npinyin_settle_delay_ms = 30\nlexicon_path = \"off\"\n",
        dir.display().to_string()
    );
    start_text(&text, fakes, true).await
}

/// Start a backend in `dir` (socket `<id>.sock`); the periodic rescan registers it later.
async fn start_discovered(dir: &Path, spec: &Fake) -> FakeServer {
    let listen = FakeListen::Unix(dir.join(format!("{}.sock", spec.id)));
    bounded("start fake backend", start_fake_server(listen, fake_config(spec)))
        .await
        .expect("fake backend should start")
}

/// Wait for a few periodic rescans (100 ms apart) so newly registered backends connect.
async fn let_scans_run() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

fn lane_ids(result: &PinyinResult) -> Vec<String> {
    page_lanes(result).into_iter().map(|(id, _)| id).collect()
}

fn ni(text: &'static str) -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("ni", vec![text])]
}

#[tokio::test]
async fn a_backend_registered_during_a_composition_joins_only_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![fake("alpha", ni("你")), fake("beta", ni("泥"))]).await;
    let session = open(&mut rig.client).await;
    let before = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(lane_ids(&before), ["alpha", "beta"]);

    // A composition is in progress; gamma, with a smaller (earlier) priority number, registers.
    let gamma = start_discovered(dir.path(), &Fake { priority: Some(0), ..fake("gamma", ni("拟")) }).await;
    rig.fakes.push(gamma);
    let_scans_run().await;

    // Keep typing in the same composition: the lanes and anchor are unchanged, and gamma received no key presses.
    let during = type_letters(&mut rig.client, &session, "h").await;
    assert_eq!(lane_ids(&during), ["alpha", "beta"]);
    assert_eq!(rig.fakes.last().unwrap().pinyin_stats().keys, 0, "an in-progress composition does not take new backends");

    // After the composition ends (Esc clears it), the new composition uses the new list: gamma has the highest priority, ranks first and participates.
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc should succeed");
    let next = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(lane_ids(&next), ["gamma", "alpha", "beta"]);
    assert!(rig.fakes.last().unwrap().pinyin_stats().keys > 0, "gamma received key presses in the new composition");
    rig.finish().await;
}

#[tokio::test]
async fn a_single_backend_composition_does_not_switch_to_multi_when_one_registers_midway() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![fake("alpha", ni("你"))]).await;
    let session = open(&mut rig.client).await;
    let before = type_letters(&mut rig.client, &session, "ni").await;
    assert!(page_lanes(&before).is_empty(), "single-backend composition carries no lane info: {before:?}");

    let beta = start_discovered(dir.path(), &fake("beta", ni("泥"))).await;
    rig.fakes.push(beta);
    let_scans_run().await;

    // The in-progress single-backend composition keeps the single-backend path: no lane info, and the new backend received no key presses.
    let during = type_letters(&mut rig.client, &session, "hao").await;
    assert_eq!(during.code, PinyinOutcome::Composing as i32, "composition should still be in progress: {during:?}");
    assert!(page_lanes(&during).is_empty(), "in-progress composition did not switch to multi-backend: {during:?}");
    assert_eq!(rig.fakes.last().unwrap().pinyin_stats().keys, 0);

    // Only the next composition uses two backends.
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc should succeed");
    let next = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(lane_ids(&next), ["alpha", "beta"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Personal lexicon (decision 0037)
// ---------------------------------------------------------------------------

/// Open the lexicon, memory only (no disk).
const LEX: &str = "lexicon = true\nlexicon_path = \"off\"\n";

/// Five-letter pinyin `xiyou`; all six candidates are two-character words, consuming the whole span.
fn xiyou() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("xiyou", vec!["西游", "喜悠", "细游", "洗油", "西优", "惜有"])]
}

/// Start a composition: the first key carries context and backend preference, the others are plain key presses. Returns the last result.
async fn compose(
    client: &mut Client,
    session: &str,
    letters: &str,
    context: Option<pb::InputContext>,
    prefer: &[&str],
) -> PinyinResult {
    let mut chars = letters.chars();
    let first = chars.next().expect("at least one letter");
    let mut last = key_full(client, session, letter(first), context, prefer)
        .await
        .unwrap_or_else(|e| panic!("key {first} failed: {e:?}"));
    for c in chars {
        last = key(client, session, letter(c))
            .await
            .unwrap_or_else(|e| panic!("key {c} failed: {e:?}"));
    }
    last
}

/// Select the n-th candidate on the current page (counting from 1) with a digit key; it must commit.
async fn choose(client: &mut Client, session: &str, n: u32) -> PinyinResult {
    let result = key(client, session, digit(n))
        .await
        .unwrap_or_else(|e| panic!("select {n} failed: {e:?}"));
    assert_eq!(result.code, PinyinOutcome::Committed as i32, "{result:?}");
    result
}

/// Select the same word `times` times: each time start a new composition, find `word` on the current page and select it (its position moves forward as it is learned, so it cannot be picked by a fixed index).
async fn choose_repeatedly(
    client: &mut Client,
    session: &str,
    letters: &str,
    word: &str,
    times: usize,
    prefer: &[&str],
) -> String {
    let mut text = String::new();
    for _ in 0..times {
        let result = compose(client, session, letters, None, prefer).await;
        let at = page_texts(&result)
            .iter()
            .position(|t| *t == word)
            .unwrap_or_else(|| panic!("{word} is not on the current page: {result:?}"));
        text = choose(client, session, at as u32 + 1).await.commit_text;
    }
    text
}

#[tokio::test]
async fn lexicon_word_selected_repeatedly_moves_earlier() {
    // A word's bonus needs a score of 2 to reach decision 0022's minimum bonus, and the score decays over time, so 2 selections are borderline and it takes stable effect from the 3rd.
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        LEX,
    )
    .await;
    let session = open(&mut rig.client).await;
    let before = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&before), ["西游", "喜悠", "细游", "洗油", "西优"]);
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

    let text = choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    assert_eq!(text, "洗油");

    // 4th time: 洗油 ranks after the first item (score 3, below the top-position threshold of 5, so the first item is unchanged).
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "洗油", "喜悠", "细游", "西优"]);
    assert_eq!(total(&after), total(&before), "only reorders, does not add or remove candidates");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_entry_reaching_the_first_position_threshold_becomes_the_first_candidate() {
    // Three selections score about 3.0. The score decays a little with every second that passes after the last write, so with a
    // threshold of exactly 3.0 this test failed whenever a second boundary fell between the last selection and the final compose
    // (about 1 run in 50 under load). At 2.5, three selections clear it at any time and two (about 2.0) do not.
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_first_threshold = 2.5\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after)[0], "洗油", "score reached the threshold, replaces the first item: {after:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_disabled_creates_no_file_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lexicon.jsonl");
    // A path is configured but the lexicon is explicitly off (default on, decision 0042): no learning, no file created.
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("lexicon = false\nlexicon_path = \"{}\"\n", path.display()),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"]);
    rig.finish().await;
    assert!(!path.exists(), "no file should be created when the lexicon is not open");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the directory should contain nothing");
}

#[tokio::test]
async fn lexicon_single_backend_and_resolve_are_unchanged() {
    // Single backend: takes the original path; opening the lexicon does not change the candidate order and does not learn.
    let mut single = rig_extra(vec![fake("a", xiyou())], 150, true, LEX).await;
    let session = open(&mut single.client).await;
    choose_repeatedly(&mut single.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = type_letters(&mut single.client, &session, "xiyou").await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"]);
    single.finish().await;

    // Multi-backend: words learned in a composition do not change PinyinResolve results (segment parsing does not use the personal lexicon).
    let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let mut events = open_events(&mut rig.client, &session).await;
    resolve(&mut rig.client, &session, 1, 1, "xiyou", 0).await.expect("should accept");
    let pushes = collect_segment(&mut events, 1, 1).await;
    let last = pushes.last().expect("push");
    assert_eq!(last.texts[..5], ["西游", "喜悠", "细游", "洗油", "西优"], "{last:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_prefix_selection_is_keyed_by_consumed_letters() {
    // Preedit xiyouji; candidates consume only the first 5 letters (xiyou). The learned key is xiyou, not the whole xiyouji.
    let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    for _ in 0..3 {
        let result = compose(&mut rig.client, &session, "xiyouji", None, &[]).await;
        let at = page_texts(&result).iter().position(|t| *t == "洗油").expect("has 洗油");
        let committed = choose(&mut rig.client, &session, at as u32 + 1).await;
        assert_eq!(committed.commit_text, "洗油");
        assert_eq!(committed.preedit, "ji", "unconfirmed pinyin left over");
        key(&mut rig.client, &session, VK_ESC).await.expect("cancel the rest");
    }
    // Typing only xiyou also hits, and the ranking benefits.
    let short = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&short)[1], "洗油", "{short:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");
    // Typing xiyouji: the same word also ranks high.
    let long = compose(&mut rig.client, &session, "xiyouji", None, &[]).await;
    assert_eq!(page_texts(&long)[1], "洗油", "{long:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_self_learning_backend_gets_no_boost() {
    // Both backends declare self-learning: every candidate's source is self-learning, the coefficient defaults to 0, and the lexicon adds no bonus.
    let learning = |id| Fake { self_learning: true, ..fake(id, xiyou()) };
    let mut rig = rig_extra(vec![learning("a"), learning("b")], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"], "{after:?}");
    rig.finish().await;

    // Listing them in the config is equally valid; with only one backend listed, the candidates have a source that is not self-learning, so they still get a bonus.
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_self_learning = [\"a\", \"b\"]\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"], "{after:?}");
    rig.finish().await;

    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_self_learning = [\"a\"]\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after)[1], "洗油", "mixed sources get the full bonus: {after:?}");
    rig.finish().await;
}

fn sensitive_context() -> pb::InputContext {
    pb::InputContext {
        app_id: String::new(),
        field_kind: pb::InputFieldKind::Sensitive as i32,
        before_cursor: String::new(),
    }
}

#[tokio::test]
async fn lexicon_sensitive_marker_creates_no_entry_even_with_context_rerank_off() {
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}context_rerank = false\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    // Select 4 times in a sensitive input field: learn nothing.
    for _ in 0..4 {
        compose(&mut rig.client, &session, "xiyou", Some(sensitive_context()), &[]).await;
        choose(&mut rig.client, &session, 4).await;
    }
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"], "should not learn in a sensitive input field: {after:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

    // Later normal compositions learn as usual: the flag only applies to that composition.
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    let learned = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&learned)[1], "洗油", "{learned:?}");
    rig.finish().await;
}

/// Backspace right after committing: the frontend sends one `PinyinReset` with the undo flag.
async fn retract(client: &mut Client, session: &str) {
    client
        .pinyin_reset(pb::PinyinResetRequest {
            session_id: session.to_string(),
            retract_last_commit: true,
        })
        .await
        .expect("undo");
}

#[tokio::test]
async fn lexicon_retract_rolls_back_and_a_newer_write_blocks_it() {
    // Threshold 3.5: after the 4th selection 洗油 ranks first; undoing that one returns it to second place.
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_first_threshold = 3.5\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;

    // 4th selection, immediately undone: this count is removed.
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 1, &[]).await;
    retract(&mut rig.client, &session).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after)[0], "西游", "after undo the score returns to 3, below the top-position threshold: {after:?}");
    assert_eq!(page_texts(&after)[1], "洗油");
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

    // One commit can be undone only once: undoing again has no effect.
    retract(&mut rig.client, &session).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 1, &[]).await; // back to 4
    // After committing, a new composition started: the undo flag no longer applies to old writes (and nothing is undone during a composition).
    compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    retract(&mut rig.client, &session).await;
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");
    retract(&mut rig.client, &session).await;
    let kept = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&kept)[0], "洗油", "old writes cannot be undone after a new composition starts: {kept:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_retract_without_a_lexicon_or_a_write_is_harmless() {
    let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, "").await;
    let session = open(&mut rig.client).await;
    retract(&mut rig.client, &session).await;
    let page = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&page), ["西游", "喜悠", "细游", "洗油", "西优"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Personal lexicon: candidate backfill (decision 0037 D6, tier 2)
// ---------------------------------------------------------------------------

/// `xiyou` with only two candidates: no 洗油.
fn xiyou_short() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("xiyou", vec!["西游", "喜悠"])]
}

/// Three fake backends: a and b's `xiyou` have no 洗油, c has it. First prefer c and select 洗油 `times` times so the lexicon remembers it,
/// then, when preferring a and b (c does not participate), 洗油 can only be backfilled from the lexicon.
async fn injection_rig(extra: &str, c_apostrophes: bool) -> (Rig, String) {
    let c = if c_apostrophes {
        fake_apostrophes("c", xiyou())
    } else {
        fake("c", xiyou())
    };
    let mut rig = rig_extra(
        vec![
            fake("a", xiyou_short()),
            fake("b", xiyou_short()),
            c,
        ],
        150,
        true,
        &format!("{LEX}{extra}"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &["c"]).await;
    (rig, session)
}

#[tokio::test]
async fn lexicon_injects_a_whole_preedit_candidate_and_selecting_it_commits() {
    let (mut rig, session) = injection_rig("", false).await;
    let page = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    let texts = page_texts(&page);
    let at = texts.iter().position(|t| *t == "洗油").unwrap_or_else(|| panic!("the lexicon should backfill 洗油: {page:?}"));
    assert!(page_sources(&page)[at].is_empty(), "backfilled candidate has no engine source: {:?}", page_sources(&page));
    assert!(page_sources(&page).iter().enumerate().all(|(i, s)| i == at || !s.is_empty()));

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let committed = select(&mut rig.client, &session, at as u32, snapshot).await.expect("select the backfilled candidate");
    assert_eq!(committed.commit_text, "洗油");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(committed.preedit.is_empty(), "composition ends after the whole-span candidate is committed: {committed:?}");
    assert!(committed.page.is_none() || page_texts(&committed).is_empty());
    rig.finish().await;
}

/// In-sentence correction (decision 0044): a and b vote `dongbeihuanyingni` as 冬北欢迎你; in the lexicon, dongbei → 东北 was selected a few times (given by c).
async fn correction_rig(extra: &str, times: usize) -> (Rig, String) {
    let sentence = || vec![("dongbeihuanyingni", vec!["冬北欢迎你", "动北欢迎你"])];
    let mut rig = rig_extra(
        vec![
            fake("a", sentence()),
            fake("b", sentence()),
            fake("c", vec![("dongbei", vec!["东北"])]),
        ],
        150,
        true,
        &format!("{LEX}{extra}"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "dongbei", "东北", times, &["c"]).await;
    (rig, session)
}

#[tokio::test]
async fn lexicon_correction_adds_the_personal_spelling_after_the_voted_sentence() {
    let (mut rig, session) = correction_rig("", 4).await;
    let page = compose(&mut rig.client, &session, "dongbeihuanyingni", None, &["a", "b"]).await;
    let texts = page_texts(&page);
    assert_eq!(&texts[..2], ["冬北欢迎你", "东北欢迎你"], "vote result unchanged, correction right after it: {texts:?}");
    assert!(page_sources(&page)[1].is_empty(), "correction candidate has no engine source: {:?}", page_sources(&page));
    assert!(!page_sources(&page)[0].is_empty());

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let committed = select(&mut rig.client, &session, 1, snapshot).await.expect("select the correction candidate");
    assert_eq!(committed.commit_text, "东北欢迎你");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(committed.preedit.is_empty(), "composition ends after the whole sentence is committed: {committed:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_correction_stays_second_while_the_entry_is_below_the_first_threshold() {
    // 4 selections score about 4, below the top-position threshold of 5: space still commits the vote result.
    let (mut rig, session) = correction_rig("", 4).await;
    let page = compose(&mut rig.client, &session, "dongbeihuanyingni", None, &["a", "b"]).await;
    assert_eq!(page_texts(&page)[0], "冬北欢迎你");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_correction_takes_the_first_place_at_the_first_threshold() {
    let (mut rig, session) = correction_rig("", 6).await;
    let page = compose(&mut rig.client, &session, "dongbeihuanyingni", None, &["a", "b"]).await;
    assert_eq!(&page_texts(&page)[..2], ["东北欢迎你", "冬北欢迎你"]);
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_correction_can_be_switched_off() {
    let (mut rig, session) = correction_rig("lexicon_correct = false\n", 6).await;
    let page = compose(&mut rig.client, &session, "dongbeihuanyingni", None, &["a", "b"]).await;
    assert!(!page_texts(&page).contains(&"东北欢迎你"), "{:?}", page_texts(&page));
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_engine_state_stays_clean_after_an_injected_select() {
    let (mut rig, session) = injection_rig("", false).await;
    let page = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill");
    let resets_before: Vec<u64> = stats(&rig).iter().map(|s| s.resets).collect();
    let snapshot = page.page.as_ref().unwrap().snapshot;
    select(&mut rig.client, &session, at as u32, snapshot).await.expect("select");
    // The participating a and b are both reset; no leftover composition remains in the backends.
    let after = stats(&rig);
    for i in 0..2 {
        assert!(after[i].composing.is_none(), "backend {i} should have no composition left: {:?}", after[i]);
        assert!(after[i].resets > resets_before[i], "backend {i} should be reset");
    }
    // The next composition proceeds as usual.
    let next = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert!(page_texts(&next).contains(&"西游"));
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_stale_snapshot_on_an_injected_candidate_is_rejected() {
    let (mut rig, session) = injection_rig("", false).await;
    let first = type_letters_with(&mut rig.client, &session, "xiyo", &["a", "b"]).await;
    let old = first.page.as_ref().unwrap().snapshot;
    let page = key(&mut rig.client, &session, letter('u')).await.expect("u");
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill");
    let stale = select(&mut rig.client, &session, at as u32, old).await.expect_err("old snapshot should be rejected");
    assert_eq!(stale.code, ClientErrorCode::StaleCandidates as i32);
    // The current snapshot can still be selected.
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let ok = select(&mut rig.client, &session, at as u32, snapshot).await.expect("current snapshot");
    assert_eq!(ok.commit_text, "洗油");
    rig.finish().await;
}

/// The first key carries backend preference, the others are plain key presses.
async fn type_letters_with(client: &mut Client, session: &str, letters: &str, prefer: &[&str]) -> PinyinResult {
    compose(client, session, letters, None, prefer).await
}

const LONG: &str = "xiyounihao";

/// Prefix backfill scenario: a and b (may be slow, may declare key-batch) have no 洗油 in `xiyou`, c has it.
/// First prefer c, select 洗油 4 times in `xiyounihao` (consuming only `xiyou`), so the lexicon remembers (xiyou, 洗油).
async fn prefix_rig(a: Fake, b: Fake) -> (Rig, String) {
    let mut rig = rig_extra(
        vec![a, b, fake("c", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_inject = \"prefix\"\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    for _ in 0..4 {
        let page = compose(&mut rig.client, &session, LONG, None, &["c"]).await;
        let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("c gives 洗油");
        let done = choose(&mut rig.client, &session, at as u32 + 1).await;
        assert_eq!(done.preedit, "nihao", "only xiyou was consumed: {done:?}");
        key(&mut rig.client, &session, VK_ESC).await.expect("cancel");
    }
    (rig, session)
}

#[tokio::test]
async fn lexicon_injected_prefix_candidate_replays_the_remaining_letters() {
    let (mut rig, session) = prefix_rig(fake("a", xiyou_short()), fake("b", xiyou_short())).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("prefix mode backfills 洗油");
    assert!(page_sources(&page)[at].is_empty());

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("select the backfilled prefix candidate");
    assert_eq!(done.commit_text, "洗油");
    assert_eq!(done.preedit, "nihao", "remaining pinyin stays in preedit: {done:?}");
    // The next candidates are for the remaining pinyin nihao, not for xiyounihao.
    assert_eq!(&page_texts(&done)[..2], ["你好", "尼豪"], "{done:?}");
    // a's and b's backends hold exactly the remaining letters; they are replayed in order.
    for s in &stats(&rig)[..2] {
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("nihao"), "{s:?}");
    }
    // Selection can continue afterwards.
    let next = select(&mut rig.client, &session, 0, done.page.as_ref().unwrap().snapshot).await.expect("continue selecting");
    assert_eq!(next.commit_text, "你好");
    assert!(next.preedit.is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_injected_prefix_replay_is_batched_where_the_backend_declares_key_batch() {
    let batching = |id| Fake { key_batch: true, ..fake(id, xiyou_short()) };
    let (mut rig, session) = prefix_rig(batching("a"), batching("b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill");
    let batches_before: Vec<u64> = stats(&rig).iter().map(|s| s.batches).collect();
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("select");
    assert_eq!(done.preedit, "nihao");
    for (i, s) in stats(&rig)[..2].iter().enumerate() {
        assert!(s.batches > batches_before[i], "backend {i} should receive the whole batch of remaining letters: {s:?}");
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("nihao"));
    }
    rig.finish().await;
}

fn slow_by(ms: u64, id: &'static str) -> Fake {
    Fake { faults: Faults { delay: Duration::from_millis(ms), ..Faults::default() }, ..fake(id, xiyou_short()) }
}

#[tokio::test]
async fn lexicon_slow_secondary_lane_leaves_the_composition() {
    // b is 40 ms slow per call: typing letter by letter still keeps up, but replaying 5 letters does not fit in 150 ms, so this lane exits the composition.
    let (mut rig, session) = prefix_rig(fake("a", xiyou_short()), slow_by(40, "b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("select");
    assert_eq!(done.commit_text, "洗油");
    assert_eq!(done.preedit, "nihao");
    let lanes = page_lanes(&done);
    assert!(lanes.iter().any(|(id, active)| id == "a" && *active), "{lanes:?}");
    assert!(lanes.iter().any(|(id, active)| id == "b" && !*active), "the slow lane exited: {lanes:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_replay_failing_everywhere_commits_and_ends_the_composition() {
    let (mut rig, session) = prefix_rig(slow_by(40, "a"), slow_by(40, "b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("select");
    assert_eq!(done.commit_text, "洗油", "text commits as usual");
    assert_eq!(done.code, PinyinOutcome::Committed as i32);
    assert!(done.composition_lost, "composition ends and the frontend is told: {done:?}");
    assert!(done.preedit.is_empty() && done.page.is_none(), "{done:?}");
    // Input can still continue afterwards: the lanes are reset before the next composition.
    let again = compose(&mut rig.client, &session, "ni", None, &[]).await;
    assert!(page_texts(&again).contains(&"你"), "{again:?}");
    for s in &stats(&rig)[..2] {
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("ni"), "lanes are reset before the new composition, without old letters: {s:?}");
    }
    rig.finish().await;
}

/// Select the backfilled 洗油 once (composition `xiyou`, only a and b).
async fn select_injected_word(rig: &mut Rig, session: &str) -> PinyinResult {
    let page = compose(&mut rig.client, session, "xiyou", None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("backfill 洗油");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    select(&mut rig.client, session, at as u32, snapshot).await.expect("select the backfilled candidate")
}

#[tokio::test]
async fn lexicon_injected_selection_counts_and_rolls_back() {
    // Already selected 4 times (score about 4); threshold 4.5: one more selection is enough to replace the first item.
    let (mut rig, session) = injection_rig("lexicon_first_threshold = 4.5\n", false).await;
    let before = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&before)[0], "西游", "{before:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

    // Select the backfilled candidate and undo at once: the count returns to the original, and the first item is unchanged.
    select_injected_word(&mut rig, &session).await;
    retract(&mut rig.client, &session).await;
    let rolled = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&rolled)[0], "西游", "after undo, back to before the selection: {rolled:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

    // No undo: the count rose, 洗油 reaches the threshold and replaces the first item.
    select_injected_word(&mut rig, &session).await;
    let counted = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&counted)[0], "洗油", "a selected backfilled candidate also counts: {counted:?}");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Admin interface: change the running personal lexicon through AdminService (decision 0041)
// ---------------------------------------------------------------------------

mod admin_rpc {
    use super::*;
    use pinshuo_proto::admin::admin_service_client::AdminServiceClient;
    use pinshuo_proto::admin::{
        lexicon_clear_response, lexicon_list_response, lexicon_remove_response,
        lexicon_upsert_response, AdminErrorCode, LexiconClearRequest, LexiconEntries,
        LexiconListRequest, LexiconRemoveRequest, LexiconUpsertRequest,
    };

    async fn admin(rig: &Rig) -> AdminServiceClient<Channel> {
        let addr = rig.server.local_addr().expect("TCP listener has an address");
        let channel = bounded(
            "connect to admin service",
            Endpoint::from_shared(format!("http://{addr}")).unwrap().connect(),
        )
        .await
        .expect("the same listener should have the admin service");
        AdminServiceClient::new(channel)
    }

    async fn list(admin: &mut AdminServiceClient<Channel>) -> LexiconEntries {
        match bounded("LexiconList", admin.lexicon_list(LexiconListRequest {}))
            .await
            .unwrap()
            .into_inner()
            .outcome
        {
            Some(lexicon_list_response::Outcome::Result(entries)) => entries,
            other => panic!("listing should succeed: {other:?}"),
        }
    }

    async fn upsert(
        admin: &mut AdminServiceClient<Channel>,
        letters: &str,
        text: &str,
        count: u32,
    ) -> lexicon_upsert_response::Outcome {
        bounded(
            "LexiconUpsert",
            admin.lexicon_upsert(LexiconUpsertRequest {
                letters: letters.into(),
                text: text.into(),
                count,
            }),
        )
        .await
        .unwrap()
        .into_inner()
        .outcome
        .expect("has a result")
    }

    #[tokio::test]
    async fn engine_list_shows_registered_backends_and_restart_refuses_unsupervised_ones() {
        use pinshuo_proto::admin::{engine_list_response, engine_restart_response, EngineListRequest, EngineRestartRequest};
        let rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
        let mut admin = admin(&rig).await;

        match bounded("EngineList", admin.engine_list(EngineListRequest {})).await.unwrap().into_inner().outcome {
            Some(engine_list_response::Outcome::Result(entries)) => {
                let ids: Vec<&str> = entries.engines.iter().map(|e| e.id.as_str()).collect();
                assert_eq!(ids, ["a", "b"]);
                // The fake backend has no supervisor; without auto-registration there is no control socket directory either.
                assert!(entries.engines.iter().all(|e| e.registered && !e.supervised));
            }
            other => panic!("listing engines should succeed: {other:?}"),
        }

        let restart = |id: &str| EngineRestartRequest { id: id.to_string() };
        for (id, code) in [
            ("a", AdminErrorCode::EngineUnsupervised),
            ("../x", AdminErrorCode::InvalidRequest),
            ("", AdminErrorCode::InvalidRequest),
        ] {
            match bounded("EngineRestart", admin.engine_restart(restart(id))).await.unwrap().into_inner().outcome {
                Some(engine_restart_response::Outcome::Error(error)) => assert_eq!(error.code, code as i32, "{id:?}"),
                other => panic!("{id:?} should be rejected: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn an_entry_added_through_the_admin_service_changes_the_next_composition() {
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
        let mut admin = admin(&rig).await;
        let session = open(&mut rig.client).await;
        let before = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        assert_eq!(page_texts(&before)[0], "西游");
        key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

        // Count 9: enough for the top-position threshold, not via selection learning.
        match upsert(&mut admin, "Xi'You", "洗油", 9).await {
            lexicon_upsert_response::Outcome::Result(done) => {
                assert_eq!(done.letters, "xiyou");
                assert!(done.created);
            }
            other => panic!("{other:?}"),
        }
        let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        assert_eq!(page_texts(&after)[0], "洗油", "{after:?}");
        key(&mut rig.client, &session, VK_ESC).await.expect("cancel");

        // Adding the same entry again is an adjustment.
        match upsert(&mut admin, "xiyou", "洗油", 3).await {
            lexicon_upsert_response::Outcome::Result(done) => {
                assert!(!done.created);
                assert_eq!(done.previous_count, 9);
            }
            other => panic!("{other:?}"),
        }
        let entries = list(&mut admin).await;
        assert!(!entries.persisted, "lexicon_path = off uses memory only");
        assert_eq!(entries.entries.len(), 1);
        assert_eq!(entries.entries[0].count, 3);

        // No effect after deletion; deleting again returns NOT_FOUND.
        let removed = admin
            .lexicon_remove(LexiconRemoveRequest {
                text: "洗油".into(),
                letters: Some("xi'you".into()),
            })
            .await
            .unwrap()
            .into_inner()
            .outcome;
        assert!(matches!(removed, Some(lexicon_remove_response::Outcome::Result(r)) if r.removed == 1));
        let again = admin
            .lexicon_remove(LexiconRemoveRequest {
                text: "洗油".into(),
                letters: None,
            })
            .await
            .unwrap()
            .into_inner()
            .outcome;
        assert!(
            matches!(again, Some(lexicon_remove_response::Outcome::Error(e)) if e.code == AdminErrorCode::NotFound as i32)
        );
        let last = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        assert_eq!(page_texts(&last)[0], "西游");
        rig.finish().await;
    }

    #[tokio::test]
    async fn bad_entries_are_refused_without_echoing_them_and_clear_empties() {
        let rig = rig_extra(vec![fake("a", xiyou())], 150, true, LEX).await;
        let mut admin = admin(&rig).await;
        for (letters, text, count) in [("xi1you", "洗油", 5), ("xiyou", "a", 5), ("xiyou", "xiyou", 5), ("xiyou", "洗油", 0)] {
            match upsert(&mut admin, letters, text, count).await {
                lexicon_upsert_response::Outcome::Error(e) => {
                    assert_eq!(e.code, AdminErrorCode::InvalidRequest as i32);
                    assert!(!e.message.contains("洗油"), "error message must not contain the word: {}", e.message);
                }
                other => panic!("{letters} {text} {count}:{other:?}"),
            }
        }
        assert!(list(&mut admin).await.entries.is_empty());
        upsert(&mut admin, "xiyou", "洗油", 5).await;
        upsert(&mut admin, "ceshi", "测试", 5).await;
        let cleared = admin
            .lexicon_clear(LexiconClearRequest {})
            .await
            .unwrap()
            .into_inner()
            .outcome;
        assert!(matches!(cleared, Some(lexicon_clear_response::Outcome::Result(r)) if r.removed == 2));
        assert!(list(&mut admin).await.entries.is_empty());
        rig.finish().await;
    }

    #[tokio::test]
    async fn every_call_says_so_when_the_lexicon_is_off() {
        let rig = rig_extra(vec![fake("a", xiyou())], 150, true, "lexicon = false\n").await;
        let mut admin = admin(&rig).await;
        let listed = admin.lexicon_list(LexiconListRequest {}).await.unwrap().into_inner().outcome;
        assert!(
            matches!(listed, Some(lexicon_list_response::Outcome::Error(e)) if e.code == AdminErrorCode::LexiconDisabled as i32)
        );
        assert!(matches!(
            upsert(&mut admin, "xiyou", "洗油", 5).await,
            lexicon_upsert_response::Outcome::Error(e) if e.code == AdminErrorCode::LexiconDisabled as i32
        ));
        rig.finish().await;
    }
}

/// Decision event export (decision 0049): a selection is recorded as one event, which the collector service pulls through `ExportService.Pull`.
mod export_rpc {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::{
        decision_event::Payload, pull_response, CorrectionKind, ExportErrorCode, PullRequest, PullResult,
    };
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixStream;
    use tower::service_fn;

    fn export_config(dir: &Path) -> String {
        format!("{LEX}export_listen = \"unix:{}\"\n", dir.join("export.sock").display())
    }

    async fn exporter(rig: &Rig) -> ExportServiceClient<Channel> {
        let path = rig.server.export_socket_path().expect("export listener is a Unix socket").to_path_buf();
        let channel = bounded(
            "connect to export service",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
                move |_: tonic::codegen::http::Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                },
            )),
        )
        .await
        .expect("should be able to connect to the export service");
        ExportServiceClient::new(channel)
    }

    fn request(boot_id: &str, after_seq: u64, max_events: u32, wait_ms: u32) -> PullRequest {
        PullRequest { boot_id: boot_id.to_string(), after_seq, max_events, wait_ms }
    }

    async fn pull(export: &mut ExportServiceClient<Channel>, boot_id: &str, after_seq: u64, wait_ms: u32) -> PullResult {
        match bounded("Pull", export.pull(request(boot_id, after_seq, 100, wait_ms)))
            .await
            .expect("transport should succeed")
            .into_inner()
            .outcome
            .expect("has a result")
        {
            pull_response::Outcome::Result(result) => result,
            pull_response::Outcome::Error(error) => panic!("pull should succeed: {error:?}"),
        }
    }

    #[tokio::test]
    async fn a_pinyin_selection_becomes_one_decision_event() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        choose(&mut rig.client, &session, 4).await;

        let pulled = pull(&mut export, "", 0, 0).await;
        assert!(pulled.boot_changed, "first pull has an empty boot_id, which counts as a restart");
        assert_eq!((pulled.events.len(), pulled.oldest_seq, pulled.next_seq, pulled.dropped_total), (1, 1, 2, 0));
        assert_eq!(pulled.protocol_version, pinshuo_proto::INGEST_PROTOCOL_VERSION);
        let event = &pulled.events[0];
        assert_eq!(event.seq, 1);
        assert!(event.time_unix_ms > 0);
        let Some(Payload::Pinyin(decision)) = &event.payload else { panic!("should be a pinyin decision: {event:?}") };
        assert_eq!(
            (decision.letters.as_str(), decision.text.as_str(), decision.consumed, decision.rank, decision.backends_total),
            ("xiyou", "洗油", 5, 3, 2)
        );
        assert_eq!(decision.sources, ["a", "b"]);
        assert!(!decision.from_personal_lexicon);
        assert!(decision.shown.len() >= 4, "{decision:?}");
        assert_eq!(decision.shown[3].text, "洗油", "the selected one is in shown; its position is its rank");
        rig.finish().await;
    }

    #[tokio::test]
    async fn nothing_is_recorded_in_a_sensitive_field() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        compose(&mut rig.client, &session, "xiyou", Some(sensitive_context()), &[]).await;
        choose(&mut rig.client, &session, 1).await;
        let none = pull(&mut export, "", 0, 0).await;
        assert!(none.events.is_empty(), "selections in a sensitive input field are not recorded: {none:?}");
        // The flag only applies to that composition; and unrecorded items do not take a seq.
        compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        choose(&mut rig.client, &session, 2).await;
        let one = pull(&mut export, &none.boot_id, 0, 0).await;
        assert_eq!(one.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1]);
        rig.finish().await;
    }

    fn selected(letters: &str, text: &str, consumed: u32, rank: u32) -> pinshuo_proto::client::SelectedSegment {
        pinshuo_proto::client::SelectedSegment {
            letters: letters.to_string(),
            text: text.to_string(),
            consumed,
            rank,
            shown: vec![
                pinshuo_proto::client::SegmentCandidate { text: "第一".into(), consumed },
                pinshuo_proto::client::SegmentCandidate { text: text.to_string(), consumed },
            ],
        }
    }

    async fn report(
        client: &mut Client,
        session: &str,
        segments: Vec<pinshuo_proto::client::SelectedSegment>,
    ) -> Result<(), pinshuo_proto::client::ClientError> {
        use pinshuo_proto::client::{pinyin_report_selections_response::Outcome, PinyinReportSelectionsRequest};
        match bounded("PinyinReportSelections", client.pinyin_report_selections(PinyinReportSelectionsRequest {
            session_id: session.to_string(),
            segments,
        }))
        .await
        .expect("transport should succeed")
        .into_inner()
        .outcome
        .expect("has an outcome")
        {
            Outcome::Result(()) => Ok(()),
            Outcome::Error(error) => Err(error),
        }
    }

    #[tokio::test]
    async fn reported_segments_become_decisions_marked_as_coming_from_the_frontend() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        report(&mut rig.client, &session, vec![selected("nihao", "你好", 0, 1), selected("shijie", "世界", 6, 3)])
            .await
            .expect("a valid report is accepted");

        let pulled = pull(&mut export, "", 0, 0).await;
        assert_eq!(pulled.events.len(), 2, "{pulled:?}");
        let Some(Payload::Pinyin(first)) = &pulled.events[0].payload else { panic!("{:?}", pulled.events[0]) };
        assert_eq!((first.letters.as_str(), first.text.as_str(), first.rank), ("nihao", "你好", 1));
        assert_eq!(first.consumed, 5, "0 means the whole segment");
        assert!(first.from_segments);
        assert!(first.sources.is_empty() && !first.from_personal_lexicon && first.backends_total == 0, "unknown, not 'none': {first:?}");
        assert_eq!(first.shown.len(), 2);
        let Some(Payload::Pinyin(second)) = &pulled.events[1].payload else { panic!("{:?}", pulled.events[1]) };
        assert_eq!((second.letters.as_str(), second.consumed, second.rank), ("shijie", 6, 3));
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_report_that_breaks_the_limits_is_rejected_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        let invalid = pinshuo_proto::client::ClientErrorCode::InvalidRequest as i32;
        let too_long = "a".repeat(65);
        let bad: Vec<Vec<pinshuo_proto::client::SelectedSegment>> = vec![
            vec![selected("nihao", "你好", 5, 0), selected("ni hao", "你好", 5, 0)], // a space in the letters; the valid first one must not be recorded either
            vec![selected(&too_long, "啊", 0, 0)],
            vec![selected("", "啊", 0, 0)],
            vec![selected("a", "", 0, 0)],
            (0..65).map(|_| selected("a", "啊", 0, 0)).collect(),
        ];
        for segments in bad {
            let error = report(&mut rig.client, &session, segments).await.expect_err("should be rejected");
            assert_eq!(error.code, invalid, "{error:?}");
        }
        assert!(report(&mut rig.client, "no-such-session", vec![selected("a", "啊", 0, 0)]).await.is_err());
        assert!(pull(&mut export, "", 0, 0).await.events.is_empty(), "a rejected report records nothing");
        rig.finish().await;
    }

    #[tokio::test]
    async fn reported_segments_are_not_recorded_in_a_sensitive_field() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        compose(&mut rig.client, &session, "xiyou", Some(sensitive_context()), &[]).await;
        report(&mut rig.client, &session, vec![selected("xiyou", "洗油", 5, 3)]).await.expect("accepted, but not recorded");
        assert!(pull(&mut export, "", 0, 0).await.events.is_empty(), "the same rule as the classic path");
        rig.finish().await;
    }

    #[tokio::test]
    async fn backspace_right_after_the_commit_records_one_correction() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        choose(&mut rig.client, &session, 1).await;
        retract(&mut rig.client, &session).await;
        retract(&mut rig.client, &session).await; // Taking it uses it up: the same decision is not corrected twice

        let pulled = pull(&mut export, "", 0, 0).await;
        assert_eq!(pulled.events.len(), 2, "{pulled:?}");
        let Some(Payload::Correction(correction)) = &pulled.events[1].payload else {
            panic!("the second should be a correction: {:?}", pulled.events[1])
        };
        assert_eq!((correction.target_seq, correction.kind), (1, CorrectionKind::UndoneByBackspace as i32));
        rig.finish().await;
    }

    #[tokio::test]
    async fn pulling_follows_the_cursor_and_a_new_boot_id_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let session = open(&mut rig.client).await;
        for n in 1..=3 {
            compose(&mut rig.client, &session, "xiyou", None, &[]).await;
            choose(&mut rig.client, &session, n).await;
        }
        let first = pull(&mut export, "", 0, 0).await;
        assert_eq!(first.events.len(), 3);
        let boot = first.boot_id.clone();
        // Read after the cursor: same boot_id, no boot_changed.
        let rest = pull(&mut export, &boot, 1, 0).await;
        assert!(!rest.boot_changed);
        assert_eq!(rest.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
        // Caught up: empty.
        assert!(pull(&mut export, &boot, 3, 0).await.events.is_empty());
        // A different boot_id (the collector remembers the one from before the Gateway restarted): re-serve from the oldest entry, and after_seq is ignored.
        let restarted = pull(&mut export, "an-older-boot", 3, 0).await;
        assert!(restarted.boot_changed);
        assert_eq!(restarted.events.len(), 3);
        rig.finish().await;
    }

    #[tokio::test]
    async fn bad_pull_requests_get_an_error_not_a_transport_failure() {
        let dir = tempfile::tempdir().unwrap();
        let rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        for (max_events, wait_ms) in [(0, 0), (1001, 0), (10, 30_001)] {
            let outcome = bounded("Pull", export.pull(request("", 0, max_events, wait_ms)))
                .await
                .expect("transport should succeed")
                .into_inner()
                .outcome
                .expect("has a result");
            match outcome {
                pull_response::Outcome::Error(error) => {
                    assert_eq!(error.code, ExportErrorCode::InvalidRequest as i32, "{max_events} {wait_ms}")
                }
                other => panic!("{max_events} {wait_ms} should be invalid: {other:?}"),
            }
        }
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_waiting_pull_returns_when_the_decision_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, &export_config(dir.path())).await;
        let mut export = exporter(&rig).await;
        let boot = pull(&mut export, "", 0, 0).await.boot_id;
        let mut waiting = exporter(&rig).await;
        let waiter = tokio::spawn(async move { pull(&mut waiting, &boot, 0, 10_000).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let session = open(&mut rig.client).await;
        compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        choose(&mut rig.client, &session, 1).await;
        let started = Instant::now();
        let result = bounded("pending pull", waiter).await.expect("task should not panic");
        assert_eq!(result.events.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(5), "the call should return as soon as a decision arrives, without waiting the full 10 seconds");
        rig.finish().await;
    }

    #[tokio::test]
    async fn the_export_socket_is_private_and_removed_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let path = rig.server.export_socket_path().expect("Unix socket").to_path_buf();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        rig.finish().await;
        assert!(!path.exists(), "export socket should be deleted after the service shuts down");
    }
}
