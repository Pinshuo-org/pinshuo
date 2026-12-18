//! 多拼音后端(候选聚合,决策 0009)的测试:`cargo test -p pinshuo-gateway --test client_multi_pinyin`。
//!
//! 真的 Gateway 前端加几台假后端,每台用自定义词条(`FakeConfig::pinyin_lexicon`)对同一串拼音给出不同的候选,
//! 客户端经回环 TCP 走完整的 gRPC 路径。覆盖:候选融合与去重、空格和数字键上屏、部分选词后各路对齐、
//! PinyinSelect 的快照、次要后端太慢退出、后端中途断开、全部断开、释放会话时各路 reset、
//! 单项 `pinyin_engines`、能力状态聚合、配置校验。所有等待都有上限。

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
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

fn digit(n: u32) -> u32 {
    0x30 + n
}

/// 一台假后端的设置。
struct Fake {
    id: &'static str,
    /// 自定义拼音词条,替换内置词表里同一拼音的词条。
    lexicon: Vec<(&'static str, Vec<&'static str>)>,
    health: FakeHealth,
    faults: Faults,
    /// 预编辑按音节用撇号分开(像豆包引擎那样),并按这个写法报告每个候选的消耗长度。
    apostrophes: bool,
    /// 声明读深(决策 0018),值是读深能给的页数上限;0 为不声明。声明后按键只带第一页候选。
    depth: u32,
    /// 拼音优先级(声明的 `pinyin-priority`);`None` 为不声明,用默认的 100。
    priority: Option<u32>,
    /// 声明特性 `self-learning`(后端自己会学习,决策 0037)。
    self_learning: bool,
    /// 声明特性 `key-batch` 并处理 `more_keys`(决策 0033)。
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

/// 声明了读深的假后端。
fn fake_deep(id: &'static str, lexicon: Vec<(&'static str, Vec<&'static str>)>) -> Fake {
    Fake {
        depth: 5,
        ..fake(id, lexicon)
    }
}

/// 预编辑带撇号的假后端。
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
            detail: "测试注入".to_string(),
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
    bounded("启动假后端", start_fake_server(listen, fake_config(spec)))
        .await
        .expect("假后端应能启动")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    addr.port()
}

/// 配置文本:`engines` 里的后端按顺序列进 `pinyin_engines`(`listed` 为 false 时不列,用来测单项和缺省)。
fn config_text(
    ports: &[(&str, u16)],
    pinyin_engines: &[&str],
    lane_wait_ms: u64,
    extra: &str,
) -> String {
    // 词库默认打开(决策 0042):测试一律只放内存,不碰真实的数据目录;要测落盘的用例自己在 extra 里写 lexicon_path。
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

/// 启动:`specs` 的顺序就是 `pinyin_engines` 的顺序(优先级)。
async fn rig(specs: Vec<Fake>) -> Rig {
    rig_with(specs, 150, true).await
}

async fn rig_with(specs: Vec<Fake>, lane_wait_ms: u64, wait_usable: bool) -> Rig {
    rig_extra(specs, lane_wait_ms, wait_usable, "").await
}

/// `extra`:追加到 `[gateway]` 段末尾的配置行。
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

/// 用现成的配置文本启动 Gateway 和前端,并等拼音能力可用(`wait_usable`)。
async fn start_text(text: &str, fakes: Vec<FakeServer>, wait_usable: bool) -> Rig {
    let config = GatewayConfig::from_toml_str(text).expect("测试配置应有效");
    // 配置里写了 export_listen(决策 0049)就同时绑定导出服务,和 main.rs 一样。
    let export = config.gateway.export_listen.clone();
    let gateway = bounded("Gateway 启动", Gateway::start(config))
        .await
        .expect("Gateway 应能启动");
    let mut listener = bounded(
        "绑定前端回环端口",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("前端应能绑定");
    if let Some(address) = &export {
        listener = bounded("绑定导出监听", listener.with_export(address)).await.expect("导出监听应能绑定");
    }
    let addr = listener.local_addr().expect("TCP 监听有地址");
    let server = listener.serve(std::sync::Arc::new(gateway));
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("端点地址有效");
    let channel = bounded("连接前端", endpoint.connect())
        .await
        .expect("前端应可连接");
    let mut client = ClientServiceClient::new(channel);
    if wait_usable {
        let deadline = Instant::now() + WAIT;
        loop {
            let status = pinyin_status(&mut client).await;
            if status.usable {
                break;
            }
            assert!(Instant::now() < deadline, "拼音能力迟迟不可用:{status:?}");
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
            // 已经断开的假后端关闭时可能报错,忽略。
            let _ = bounded("关闭假后端", fake.shutdown()).await;
        }
        bounded("关闭前端服务", self.server.shutdown())
            .await
            .expect("前端服务应能关闭");
    }
}

async fn pinyin_status(client: &mut Client) -> pb::CapabilityStatus {
    let response = bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities 应成功")
    .into_inner();
    response
        .capabilities
        .into_iter()
        .find(|status| status.capability == pb::Capability::Pinyin as i32)
        .expect("应有拼音能力")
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
            "拼音能力没有变成 {state:?}:{status:?}"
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
    .expect("OpenSession 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("打开会话失败:{error:?}"),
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
    .expect("CloseSession 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        close_session_response::Outcome::Result(()) => {}
        close_session_response::Outcome::Error(error) => panic!("关闭会话失败:{error:?}"),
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

/// 带拼音后端偏好的按键(`PinyinKeyRequest.pinyin_engines`)。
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
    .expect("PinyinKey 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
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
    .expect("PinyinSelect 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_select_response::Outcome::Result(result) => Ok(result),
        pinyin_select_response::Outcome::Error(error) => Err(error),
    }
}

/// 依次按下一串字母,返回最后一次的结果。
async fn type_letters(client: &mut Client, session: &str, letters: &str) -> PinyinResult {
    let mut last = None;
    for c in letters.chars() {
        last = Some(
            key(client, session, letter(c))
                .await
                .unwrap_or_else(|e| panic!("按键 {c} 失败:{e:?}")),
        );
    }
    last.expect("至少一个字母")
}

fn page_texts(result: &PinyinResult) -> Vec<&str> {
    result
        .page
        .as_ref()
        .expect("应有候选页")
        .texts
        .iter()
        .map(String::as_str)
        .collect()
}

/// 当前页每个候选的来源引擎(逗号连接),方便断言。
fn page_sources(result: &PinyinResult) -> Vec<String> {
    result
        .page
        .as_ref()
        .expect("应有候选页")
        .sources
        .iter()
        .map(|s| s.engine_ids.join(","))
        .collect()
}

/// 每个配置的后端在这一段组合里的状态:(id, 是否仍参与)。
fn page_lanes(result: &PinyinResult) -> Vec<(String, bool)> {
    result
        .page
        .as_ref()
        .expect("应有候选页")
        .lanes
        .iter()
        .map(|l| (l.engine_id.clone(), l.state == pb::PinyinLaneState::Active as i32))
        .collect()
}

fn preferred(result: &PinyinResult) -> i32 {
    result.page.as_ref().expect("应有候选页").preferred
}

fn total(result: &PinyinResult) -> u32 {
    result.page.as_ref().expect("应有候选页").total
}

// ---------------------------------------------------------------------------
// 融合
// ---------------------------------------------------------------------------

#[tokio::test]
async fn candidates_from_two_backends_are_merged_and_deduplicated() {
    // a 用内置词表("ni" 有 14 个候选);b 对 "ni" 只给三个,其中 霓虹 是 a 没有的。
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["尼", "你", "霓虹"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    assert_eq!(result.preedit, "ni");
    // 14 个加上 霓虹 = 15 个,重复的 你、尼 只算一个。首位是锚定后端 a 的第一项。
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
    // 只要 b:候选只有 b 的三个,a 没有参与,也不画给前端(只剩一路,卡片按单引擎画)。
    let first = key_full(&mut rig.client, &session, letter('n'), None, &["b"])
        .await
        .expect("n");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    let result = key_full(&mut rig.client, &session, letter('i'), None, &["b"])
        .await
        .expect("i");
    assert_eq!(total(&result), 3);
    assert_eq!(page_lanes(&result), [("b".to_string(), true)], "被偏好关掉的 a 不在 lanes 里");
    // 组合中途换偏好不改这一段;下一段组合按新的来:全部后端。
    key(&mut rig.client, &session, 0x1b).await.expect("Esc");
    let again = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&again), 15);
    rig.finish().await;
}

#[tokio::test]
async fn a_disabled_backend_takes_no_lane_but_a_chosen_one_that_drops_out_still_does() {
    // 偏好 a、b:c 被偏好关掉,不进 lanes;b 是选中的(即使它没给出结果),仍在 lanes 里,画成参与或已退出。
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
    assert_eq!(ids, ["a", "b"], "c 被偏好关掉,不占列和芯片:{:?}", page_lanes(&result));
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
    // nihao:a 给 你好、尼豪;b 给 你好、你号。覆盖度优先(决策 0018):三个整段候选排在所有前缀候选(你、尼 ……)之前,
    // 两台都有的 你好 排第一;只有一台给出的 尼豪、你号 虽然不是多数,也在两台都有的 你、尼 之前。
    // 融合前共 3 个整段候选 + 14 个前缀候选 = 17 个,只保留前 3 页(15 个)。
    assert_eq!(&page_texts(&result)[..3], ["你好", "尼豪", "你号"]);
    assert_eq!(total(&result), 15);
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "你好");
    assert_eq!(committed.preedit, "");
    assert!(committed.page.is_none());
    // 两台后端都已清空:下一段组合从头开始,b 仍然参与(霓虹 来自 b 的自定义词条)。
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
    // 融合后第 4 项是 霓虹(只有 b 有)。它在 b 上选词,a 重置。
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("数字 4");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "霓虹");
    assert_eq!(committed.preedit, "");
    // 之后可以立刻开始新的组合(a、b 都没有残留)。
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_on_a_shared_candidate_keeps_both_backends_in_step() {
    // 两台后端对 hao 的候选不同,用来看出选词之后 b 仍在组合里。
    let mut rig = rig(vec![
        fake("a", vec![]),
        fake("b", vec![("ni", vec!["泥"]), ("hao", vec!["皓", "好"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    // 融合:你好、尼豪(两台都有),泥(ni 的前缀候选,两台都有)排在 你 前面。
    assert_eq!(page_texts(&result), ["你好", "尼豪", "泥", "你", "尼"]);
    // 选 泥(第 3 项):a、b 都有它,各自选词。剩余拼音 hao。
    let committed = key(&mut rig.client, &session, digit(3))
        .await
        .expect("数字 3");
    assert_eq!(committed.commit_text, "泥");
    assert_eq!(committed.preedit, "hao");
    // 剩余拼音上两台后端都在:好 是两边的前列,皓 是 b 的第一项,排在 a 的靠后候选之前。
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
    // 选 你(第 4 项,消耗 2 个字母):只有 a 有它。b 没有这个候选,要重置并重放 "hao"。
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("数字 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert_eq!(&page_texts(&committed)[..2], ["好", "皓"]);
    // 重放之后 b 的预编辑也是 hao:继续上屏,整句结束。
    let done = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
    assert_eq!(done.commit_text, "好");
    assert_eq!(done.preedit, "");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 预编辑写法不同(有的带撇号,有的不带)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn backends_with_different_preedit_styles_fuse_by_letters() {
    // a 的预编辑是 ni'hao,b 的是 nihao:按字母比,两台都留在组合里,且同一候选合并成一项。
    let mut rig = rig(vec![
        fake_apostrophes("a", vec![]),
        fake("b", vec![("nihao", vec!["你好", "你号"])]),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    // 展示的是锚定后端 a 自己的写法。
    assert_eq!(result.preedit, "ni'hao");
    // 与不带撇号时完全一样的融合结果:没有后端因为写法不同被踢出,你好 没有被拆成两份,
    // 整段候选排在前缀候选之前,总数截到前 3 页。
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
    // 你 只有 a 有。b 要重置并重放剩余的字母 hao(不能把撇号发给它)。
    let committed = key(&mut rig.client, &session, digit(4))
        .await
        .expect("数字 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert_eq!(&page_texts(&committed)[..2], ["好", "皓"]);
    // b 重放之后和 a 对齐,仍在组合里:b 的 皓 排进了融合结果。
    assert!(page_texts(&committed).contains(&"皓"));
    let done = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
    assert_eq!(done.commit_text, "好");
    assert_eq!(done.preedit, "");
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_replays_letters_on_a_backend_that_uses_apostrophes() {
    // 锚定的 a 不带撇号;b 带撇号,且没有 你。选 你 之后 b 要重放 hao,它自己再把预编辑写成 hao。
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
        .expect("数字 4");
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "hao");
    assert!(page_texts(&committed).contains(&"皓"));
    rig.finish().await;
}

#[tokio::test]
async fn partial_select_across_styles_keeps_a_shared_candidate_in_step() {
    // 泥 两台都有,但消耗长度的写法不同(a 报 3,含撇号;b 报 2)。选 泥 之后两台都停在 hao 上。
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
        .expect("融合结果里有 泥");
    let committed = key(&mut rig.client, &session, digit(at as u32 + 1))
        .await
        .expect("选 泥");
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
    let n_snapshot = first.page.as_ref().expect("候选页").snapshot;
    // 继续输入:候选换了一批,快照号变了。
    let second = type_letters(&mut rig.client, &session, "i").await;
    let snapshot = second.page.as_ref().expect("候选页").snapshot;
    assert_ne!(snapshot, n_snapshot, "每次重新融合快照号都要变");
    // 旧快照上的选词被拒绝。
    let stale = select(&mut rig.client, &session, 0, n_snapshot)
        .await
        .expect_err("旧快照应被拒绝");
    assert_eq!(stale.code, ClientErrorCode::StaleCandidates as i32);
    // 当前快照:选第 2 项 尼。
    let committed = select(&mut rig.client, &session, 1, snapshot)
        .await
        .expect("当前快照应成功");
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
    // 重新开始:两路都在(总数 15 说明 b 也参与)。
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(total(&result), 15);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 失败与隔离
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_slow_secondary_backend_drops_out_without_slowing_the_key() {
    // b 每个 RPC 固定慢 400 毫秒,超过 pinyin_lane_wait_ms(100)。a 正常。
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
        "次要后端不应拖慢按键:{elapsed:?}"
    );
    assert_eq!(result.preedit, "n");
    let result = key(&mut rig.client, &session, letter('i'))
        .await
        .expect("i");
    // b 退出了:候选只有 a 的 14 个,没有 b 的 霓虹。
    assert_eq!(total(&result), 14);
    assert!(!page_texts(&result).contains(&"霓虹"));
    // a 的组合照常上屏。
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
    assert_eq!(committed.commit_text, "你");
    rig.finish().await;
}

#[tokio::test]
async fn a_slow_anchor_does_not_hold_back_a_select_another_backend_already_made() {
    // a(锚定、优先级最高)每个 RPC 慢 500 毫秒,b 正常;两台都有 你。选词时 a 超过 pinyin_lane_wait_ms(100)
    // 还没答,b 已经选完同一个候选:不再等 a,上屏文字立刻回给前端(前端的调用期限只有几百毫秒)。
    let mut slow = fake("a", vec![]);
    slow.faults.delay = Duration::from_millis(500);
    let mut rig = rig_with(vec![slow, fake("b", vec![])], 100, true).await;
    let session = open(&mut rig.client).await;
    // 按键里 a 是锚定,要等它;这里不计时。
    let result = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(page_texts(&result)[0], "你");
    let started = Instant::now();
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
    let elapsed = started.elapsed();
    assert_eq!(committed.commit_text, "你");
    assert_eq!(committed.preedit, "");
    assert!(
        elapsed < Duration::from_millis(400),
        "上屏不应等慢的锚定后端:{elapsed:?}"
    );
    // 下一段组合照常开始。
    let next = key(&mut rig.client, &session, letter('n')).await.expect("n");
    assert_eq!(next.preedit, "n");
    rig.finish().await;
}

#[tokio::test]
async fn a_lane_that_keeps_missing_is_evicted_and_stops_costing_time() {
    // b 每个 RPC 慢 400 毫秒,等待上限 100 毫秒。一次组合里落空的路本来就退出这个组合,
    // 但下一次组合开头还会重置它、再问它,各等一次上限。连续 2 次落空就淘汰:之后的组合不再问它。
    // 冷却设得很长,测试期间不会再试探。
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
            .unwrap_or_else(|e| panic!("第 {round} 次按键失败:{e:?}"));
        elapsed.push(started.elapsed());
        assert!(!page_texts(&result).contains(&"霓虹"), "第 {round} 次");
        key(&mut rig.client, &session, letter('i'))
            .await
            .expect("i");
        key(&mut rig.client, &session, VK_SPACE)
            .await
            .expect("空格上屏");
    }
    assert!(
        elapsed[0] >= Duration::from_millis(90),
        "淘汰之前等满 b 的上限:{elapsed:?}"
    );
    for later in &elapsed[2..] {
        assert!(
            *later < Duration::from_millis(60),
            "淘汰之后组合不再等 b:{elapsed:?}"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_backend_that_disconnects_mid_composition_leaves_the_rest_working() {
    // b 在启动后约 800 毫秒断开。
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
    assert_eq!(total(&result), 14, "b 已断开,只剩 a 的候选");
    let committed = key(&mut rig.client, &session, VK_SPACE)
        .await
        .expect("空格");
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
        .expect_err("全部后端不可用");
    assert_eq!(error.code, ClientErrorCode::CapabilityUnavailable as i32);
    // 空格不再有组合可上屏。
    let after = key(&mut rig.client, &session, VK_SPACE).await;
    assert!(
        after
            .map(|r| r.code == PinyinOutcome::Unhandled as i32)
            .unwrap_or(true),
        "组合已丢弃,空格不能上屏"
    );
    rig.finish().await;
}

#[tokio::test]
async fn closing_a_session_resets_every_backend_so_another_session_can_use_them() {
    // 假后端同一时间只让一个会话占用拼音。第一个会话在两台上都有组合;关闭后第二个会话两台都能用。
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
    assert_eq!(total(&result), 15, "两台后端都应已释放");
    rig.finish().await;
}

#[tokio::test]
async fn a_second_session_cannot_start_while_the_first_holds_the_backends() {
    // 作为上一个测试的对照:不关闭第一个会话时,第二个会话拿不到任何一台后端。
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
        .expect_err("后端被第一个会话占用");
    assert_eq!(error.code, ClientErrorCode::CapabilityUnavailable as i32);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 配置与状态
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_single_entry_in_pinyin_engines_picks_that_backend_only() {
    // 两台都声明了拼音,但只有 b 列在 pinyin_engines 里:走原来的单后端路径,只看 b。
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
// 来源信息(决策 0014):候选由谁给出、谁在参与、首项为什么是它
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
    // 你、尼 两台都给;泥 只有 a;霓虹 只有 b。
    assert_eq!(page_texts(&result), ["你", "尼", "泥", "霓虹", "呢"]);
    assert_eq!(page_sources(&result), ["a,b", "a,b", "a", "b", "a"]);
    assert_eq!(
        page_lanes(&result),
        [("a".to_string(), true), ("b".to_string(), true)]
    );
    // 首项是锚定后端 a 自己的第一项。
    assert_eq!(preferred(&result), pb::PreferredReason::Anchor as i32);
    rig.finish().await;
}

#[tokio::test]
async fn a_majority_first_choice_is_reported_as_consensus() {
    // a 的第一项是 尼,b 和 c 的第一项都是 你:严格多于一半,取代锚定后端的第一项。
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
    // b 退出了:它仍在 lanes 里,但标为退出;候选的来源只剩 a;只剩一路时没有"优选"缘由。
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
        status.detail.contains("多拼音后端") && status.detail.contains("2/2"),
        "状态说明应汇总各路:{}",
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
    let error = GatewayConfig::from_toml_str(&unknown).expect_err("未登记的后端应被拒绝");
    assert!(
        error.to_string().contains("gateway.pinyin_engines"),
        "{error}"
    );
    let duplicate = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_engines = [\"a\", \"a\"]\n{backends}"
    );
    let error = GatewayConfig::from_toml_str(&duplicate).expect_err("重复应被拒绝");
    assert!(error.to_string().contains("重复"), "{error}");
    let zero_wait =
        format!("[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_lane_wait_ms = 0\n{backends}");
    assert!(GatewayConfig::from_toml_str(&zero_wait).is_err());
    let fine =
        format!("[gateway]\nlisten = \"tcp:127.0.0.1:1\"\npinyin_engines = [\"a\"]\n{backends}");
    let config = GatewayConfig::from_toml_str(&fine).expect("一项是有效配置");
    assert_eq!(config.gateway.pinyin_engines.len(), 1, "一项不是多后端");
    assert_eq!(config.gateway.pinyin_lane_wait_ms, 150);
}

// ---------------------------------------------------------------------------
// 读深:按键停顿后在后台整合更深的候选(决策 0018)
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
    .expect("PinyinPage 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pb::pinyin_page_response::Outcome::Page(page) => page,
        pb::pinyin_page_response::Outcome::Error(error) => panic!("翻页失败:{error:?}"),
    }
}

/// 两台声明了读深的假后端:共识 在两台里都排在第 6、7 名,按键只带第一页时看不到它。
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
    // 按键只带第一页:每路 5 个,融合后 9 个;共识 还没出现。
    let first_page: Vec<String> = page_texts(&result).iter().map(|t| t.to_string()).collect();
    assert_eq!(first_page, ["你好", "甲一", "乙一", "甲二", "乙二"]);
    assert_eq!(total(&result), 9);

    // 停顿之后,后台读深并整合:共识 两路都有,是多数一致,排在第 2 页最前面。
    tokio::time::sleep(Duration::from_millis(500)).await;
    let second = page(&mut rig.client, &session, pb::PageDirection::Next).await;
    assert_eq!(second.texts.first().map(String::as_str), Some("共识"), "{second:?}");
    assert!(second.total > 9, "读深之后候选变多了:{second:?}");
    // 第 1 页一个字也没变。
    let back = page(&mut rig.client, &session, pb::PageDirection::Previous).await;
    assert_eq!(back.texts, first_page);
    rig.finish().await;
}

#[tokio::test]
async fn selecting_on_the_first_page_with_the_old_snapshot_still_works_after_integration() {
    let mut rig = rig(deep_pair()).await;
    let session = open(&mut rig.client).await;
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    let old = result.page.as_ref().expect("候选页").snapshot;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // 后台整合换过快照号了;前端手里的是旧的,第 1 页上的选词仍然有效。
    let committed = select(&mut rig.client, &session, 1, old)
        .await
        .expect("旧快照在第 1 页上应有效");
    assert_eq!(committed.commit_text, "甲一");
    // 不是这一段候选的快照仍然过期。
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
    // 读深还在等停顿时又来一个键(nihaox 没有词条):按新的候选,旧的读深作废,不会把旧结果并进来。
    let result = key(&mut rig.client, &session, letter('x')).await.expect("按键");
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
    // 只开拼音事件流,不开语音的 SessionEvents:拼音和语音的推送是分开的。
    let mut events = rig
        .client
        .pinyin_events(pb::PinyinEventsRequest {
            session_id: session.clone(),
        })
        .await
        .expect("PinyinEvents 应开始")
        .into_inner();
    let result = type_letters(&mut rig.client, &session, "nihao").await;
    let old = result.page.as_ref().expect("候选页").snapshot;
    assert_eq!(total(&result), 9);

    // 停顿之后后台整合,更新经拼音事件流推出:当前页(第 1 页)不变,总数变大,快照号更新。
    let event = tokio::time::timeout(WAIT, events.message())
        .await
        .expect("应在限时内收到整合更新")
        .expect("事件流不应出错")
        .expect("事件流不应提前结束");
    assert_eq!(event.seq, 1);
    let Some(pb::pinyin_event::Event::CandidatesUpdated(update)) = event.event else {
        panic!("应为候选更新:{event:?}");
    };
    let page = update.page.expect("更新带当前页");
    assert_eq!(page.page_index, 0);
    assert_eq!(page.texts, ["你好", "甲一", "乙一", "甲二", "乙二"]);
    assert!(page.total > 9, "整合后候选变多:{page:?}");
    assert_ne!(page.snapshot, old);

    // 事件里的新快照可直接用于选词。
    let committed = select(&mut rig.client, &session, 1, page.snapshot)
        .await
        .expect("新快照上选词");
    assert_eq!(committed.commit_text, "甲一");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 流式分段输入的逐段解析(决策 0021)
// ---------------------------------------------------------------------------

type Events = tonic::Streaming<pb::PinyinEvent>;

async fn open_events(client: &mut Client, session: &str) -> Events {
    client
        .pinyin_events(pb::PinyinEventsRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("PinyinEvents 应开始")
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
    .expect("PinyinResolve 传输应成功")
    .into_inner();
    match reply.outcome.expect("应有结果") {
        pb::pinyin_resolve_response::Outcome::Accepted(()) => Ok(()),
        pb::pinyin_resolve_response::Outcome::Error(error) => Err(error),
    }
}

/// 收事件直到某个 (段, 修订) 的 `done`;返回它的全部推送(按到达顺序)。
async fn collect_segment(
    events: &mut Events,
    segment_id: u64,
    revision: u64,
) -> Vec<pb::PinyinSegmentResolved> {
    let mut seen = Vec::new();
    loop {
        let event = bounded("等 segment_resolved", events.message())
            .await
            .expect("事件流不应出错")
            .expect("事件流不应提前结束");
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
        .expect("应接受");
    assert!(started.elapsed() < Duration::from_millis(100), "确认不等后端");

    let pushes = collect_segment(&mut events, 7, 1).await;
    let last = pushes.last().expect("至少一次推送");
    assert!(last.done);
    assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
    assert!(last.texts.iter().any(|t| t == "你"), "有 a 的候选");
    assert!(last.texts.iter().any(|t| t == "霓虹"), "有 b 的候选");
    // 每次推送的快照都比上一次高。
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
    let last = second.last().expect("推送");
    assert!(last.texts.iter().any(|t| t == "你"), "{last:?}");

    // 之后的更新修订得到更高的快照:前端只采用快照更高的结果。
    resolve(&mut rig.client, &session, 1, 3, "ni", 0).await.expect("rev 3");
    let third = collect_segment(&mut events, 1, 3).await;
    assert!(third[0].snapshot > last.snapshot);
    rig.finish().await;
}

#[tokio::test]
async fn a_slow_secondary_backend_is_left_out_of_a_segment_answer_then_evicted() {
    // b 慢 400 毫秒,段的期限 100 毫秒;连续 2 次落空淘汰,冷却很长。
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
        resolve(&mut rig.client, &session, n, 1, "ni", 0).await.expect("接受");
        let pushes = collect_segment(&mut events, n, 1).await;
        elapsed.push(started.elapsed());
        let last = pushes.last().expect("推送");
        assert!(lane_active(last, "a") && !lane_active(last, "b"), "第 {n} 段:{last:?}");
        assert!(last.texts.iter().any(|t| t == "你"));
        assert!(!last.texts.iter().any(|t| t == "霓虹"), "b 没赶上");
    }
    assert!(
        elapsed[0] >= Duration::from_millis(90),
        "淘汰之前等满期限:{elapsed:?}"
    );
    assert!(
        elapsed[3] < Duration::from_millis(60),
        "淘汰之后不再等 b:{elapsed:?}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn resolve_rejects_bad_letters_and_needs_the_event_stream_and_a_session() {
    let mut rig = rig(vec![fake("a", vec![]), fake("b", vec![])]).await;
    let session = open(&mut rig.client).await;

    // 没开事件流:结果没有去处,拒绝。
    let error = resolve(&mut rig.client, &session, 1, 1, "ni", 0)
        .await
        .expect_err("没开事件流");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);

    let _events = open_events(&mut rig.client, &session).await;
    for bad in ["", "n i", "ni'hao", "你好", &"a".repeat(65)] {
        let error = resolve(&mut rig.client, &session, 1, 1, bad, 0)
            .await
            .expect_err("字母不合法");
        assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32, "{bad:?}");
    }
    let error = resolve(&mut rig.client, &session, 1, 0, "ni", 0)
        .await
        .expect_err("修订号从 1 开始");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);

    let error = resolve(&mut rig.client, "nobody", 1, 1, "ni", 0)
        .await
        .expect_err("未知会话");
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
    .expect("传输")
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
        resolve(&mut rig.client, &first, n, 1, "ni", 0).await.expect("第一个会话");
        resolve(&mut rig.client, &second, n, 1, "hao", 0).await.expect("第二个会话");
    }
    for n in 1..=3u64 {
        let ni = collect_segment(&mut first_events, n, 1).await;
        let last = ni.last().expect("推送");
        assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
        assert!(last.texts.iter().any(|t| t == "你"));
        let hao = collect_segment(&mut second_events, n, 1).await;
        let last = hao.last().expect("推送");
        assert!(lane_active(last, "a") && lane_active(last, "b"), "{last:?}");
        assert!(last.texts.iter().any(|t| t == "好"));
    }
    // 全部做完之后后端是空的:同步路径的组合能正常开始。
    let result = type_letters(&mut rig.client, &first, "ni").await;
    assert_eq!(result.preedit, "ni");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 输入上下文重排(决策 0022)
// ---------------------------------------------------------------------------

/// 两台后端对 "ni" 给同样的三个词:融合后的顺序就是它们自己的顺序,便于看出上下文有没有动它。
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

/// 第一个按键带上下文,其余按键不带,返回最后一次的结果。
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
                .unwrap_or_else(|e| panic!("按键 {c} 失败:{e:?}")),
        );
    }
    last.expect("至少一个字母")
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
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc 清空组合");
    // 下一次组合没带上下文:不能沿用上一次的。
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
    let dir = tempfile::tempdir().expect("临时目录");
    std::fs::write(dir.path().join("konsole.txt"), "# 终端常用\n泥巴\n").expect("写应用档案");
    std::fs::write(dir.path().join("secret.txt"), "你们\n").expect("写另一份档案");
    let extra = format!("context_dir = \"{}\"", dir.path().display());
    let mut rig = rig_extra(context_rig(), 150, true, &extra).await;
    let session = open(&mut rig.client).await;

    let ctx = input_context("konsole", pb::InputFieldKind::Terminal, "");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["泥巴", "尼姑", "你们"]);
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc 清空组合");

    // 路径穿越的程序标识不读任何档案;没有别的信号,顺序不变。
    let ctx = input_context("../secret", pb::InputFieldKind::Terminal, "");
    let result = type_with_context(&mut rig.client, &session, "ni", Some(ctx)).await;
    assert_eq!(page_texts(&result), ["尼姑", "你们", "泥巴"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 分段解析的增量追加(决策 0021):后端里保留组合,末尾追加只发新增的字母
// ---------------------------------------------------------------------------

/// 解析一段并等到它的最后一次推送。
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
        .unwrap_or_else(|e| panic!("接受 {letters}:{e:?}"));
    collect_segment(events, segment_id, revision).await.pop().expect("至少一次推送")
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
        // 整段重放要 1+2+3+4+5 = 15 个键;增量只要 5 个。
        assert_eq!(s.keys, word.len() as u64, "后端 {i} 收到的键数");
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some(word), "组合还留在后端里");
    }
    rig.finish().await;
}

#[tokio::test]
async fn segment_results_say_how_many_letters_each_candidate_consumes() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    // 整段对得上:消耗的字母数等于这一段的字母数。
    let whole = resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await;
    assert_eq!(whole.consumed.len(), whole.texts.len(), "{whole:?}");
    let at = whole.texts.iter().position(|t| t == "你好").expect("有你好");
    assert_eq!(whole.consumed[at], 5);

    // 整段对不上、只有前缀有词条:候选只吃前缀,剩下的字母前端接着解析(决策 0047)。
    let prefix = resolve_final(&mut rig.client, &mut events, &session, 2, 1, "nihaowoshi").await;
    assert_eq!(prefix.consumed.len(), prefix.texts.len(), "{prefix:?}");
    let at = prefix.texts.iter().position(|t| t == "你好").unwrap_or_else(|| panic!("有只吃前缀的你好:{prefix:?}"));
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
    // 另一段(段号不同)没有保留的组合,必须整段重放。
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

    resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await; // 5 个键
    let before = stats(&rig)[0].keys;
    assert_eq!(before, 5);

    resolve_final(&mut rig.client, &mut events, &session, 1, 2, "niha").await; // 删了末尾:重放 4 个
    assert_eq!(stats(&rig)[0].keys, before + 4);
    let after_delete = stats(&rig)[0].keys;

    resolve_final(&mut rig.client, &mut events, &session, 1, 3, "nihao").await; // 在已放的 niha 后追加:1 个
    assert_eq!(stats(&rig)[0].keys, after_delete + 1);
    let after_append = stats(&rig)[0].keys;

    let edited = resolve_final(&mut rig.client, &mut events, &session, 1, 4, "nxhao").await; // 中间改了:重放 5 个
    assert_eq!(stats(&rig)[0].keys, after_append + 5);
    assert_eq!(stats(&rig)[0].composing.as_ref().map(|c| c.1.as_str()), Some("nxhao"));
    assert!(!edited.texts.iter().any(|t| t == "你好"), "改过的字母不能带着旧结果:{:?}", edited.texts);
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
    // 第一个会话回来追加:前一个主人换了,必须重放而不是在别人的组合上接着发。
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
    assert!(stats(&rig)[0].composing.is_some(), "分段组合还留在后端");
    // 没有这一步放掉,后端会回 ENGINE_BUSY(假后端和真后端一样一次只持有一个组合)。
    let result = type_letters(&mut rig.client, &second, "ni").await;
    assert_eq!(result.preedit, "ni");
    rig.finish().await;
}

#[tokio::test]
async fn the_held_composition_is_released_when_idle_cancelled_or_the_session_closes() {
    let mut rig = rig(words_rig()).await;
    let session = open(&mut rig.client).await;
    let mut events = open_events(&mut rig.client, &session).await;

    // 取消:很快放掉。
    resolve_final(&mut rig.client, &mut events, &session, 1, 1, "nihao").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    rig.client
        .pinyin_resolve_cancel(pb::PinyinResolveCancelRequest { session_id: session.clone(), segment_id: 1, revision: 1 })
        .await
        .expect("取消");
    // 空闲计时是 2 秒;取消要自己很快放掉,不能靠它。
    wait_until_within(Duration::from_millis(1000), "取消后释放", || stats(&rig).iter().all(|s| s.composing.is_none())).await;

    // 空闲:到点放掉(最多等一个空闲期再加余量)。
    resolve_final(&mut rig.client, &mut events, &session, 2, 1, "woshi").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    wait_until("空闲后释放", || stats(&rig).iter().all(|s| s.composing.is_none())).await;

    // 释放会话:放掉。
    resolve_final(&mut rig.client, &mut events, &session, 3, 1, "nihao").await;
    assert!(stats(&rig).iter().all(|s| s.composing.is_some()));
    let closed = rig.client.close_session(CloseSessionRequest { session_id: session.clone() }).await;
    assert!(closed.is_ok());
    wait_until_within(Duration::from_millis(1000), "关会话后释放", || stats(&rig).iter().all(|s| s.composing.is_none())).await;
    rig.finish().await;
}

async fn wait_until(what: &str, done: impl FnMut() -> bool) {
    wait_until_within(Duration::from_secs(6), what, done).await;
}

async fn wait_until_within(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "没等到:{what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn a_job_cut_off_in_the_middle_leaves_a_state_that_is_replayed_not_trusted() {
    // 每个后端调用固定慢 60 ms:"nihao" 要 300 ms 以上;100 ms 时来了更新的修订,把还在途中的旧任务中止。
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
        assert_eq!(s.composing.map(|c| c.1), Some("nihaoma".to_string()), "后端里正好是新的字母,没有被半截的旧字母污染");
    }
    rig.finish().await;
}

/// 随机的一串编辑(追加、删末尾、中间插入、整段换掉、换段、别的会话插进来):每一步的结果都必须和一个全新后端上的整段重放完全相同。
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

    let mut segments: Vec<(u64, String, u64)> = vec![(1, String::new(), 0)]; // (段号, 字母, 修订)
    let (mut appends, mut replays, mut other_runs) = (0u32, 0u32, 0u32);
    let mut revision = 0u64;
    let mut last_at = 0usize;
    for step in 0..60u32 {
        let pick = next(100);
        // 多数时候接着编辑上一次的那一段(像真的打字),偶尔跳到别的段。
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
            // 别的会话在同一批后端上解析一段:前一个主人必须被放掉。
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

        // 对照:全新的会话在全新的后端上整段重放。
        let fresh_session = open(&mut control.client).await;
        let mut fresh_events = open_events(&mut control.client, &fresh_session).await;
        let want = resolve_final(&mut control.client, &mut fresh_events, &fresh_session, 1, 1, &text).await;
        assert_eq!(got.texts, want.texts, "第 {step} 步({kind}):{letters} -> {text}");
        assert!(lane_active(&got, "a") && lane_active(&got, "b"), "第 {step} 步:{got:?}");
        let _ = control.client.close_session(CloseSessionRequest { session_id: fresh_session }).await;
    }
    // 覆盖:增量和重放都真的发生过,别的会话也插进来过,否则这个测试什么也没证明。
    assert!(appends >= 10, "增量只发生了 {appends} 次");
    assert!(replays >= 5, "重放只发生了 {replays} 次");
    assert!(other_runs >= 1, "别的会话没有插进来过");
    rig.finish().await;
    control.finish().await;
}

// ---------------------------------------------------------------------------
// 进行中的组合遇到登记(决策 0035):组合开始时用的列表,在组合结束前不变
// ---------------------------------------------------------------------------

/// 自动登记的 Gateway:后端是 `dir` 里的套接字,列表由登记表推导,周期重扫每 100 毫秒一次。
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

/// 在 `dir` 里起一台后端(套接字 `<id>.sock`),之后由周期重扫登记。
async fn start_discovered(dir: &Path, spec: &Fake) -> FakeServer {
    let listen = FakeListen::Unix(dir.join(format!("{}.sock", spec.id)));
    bounded("启动假后端", start_fake_server(listen, fake_config(spec)))
        .await
        .expect("假后端应能启动")
}

/// 等周期重扫跑几轮(间隔 100 毫秒),让新登记的后端连上。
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

    // 组合进行中,优先级数字更小(更靠前)的 gamma 登记进来。
    let gamma = start_discovered(dir.path(), &Fake { priority: Some(0), ..fake("gamma", ni("拟")) }).await;
    rig.fakes.push(gamma);
    let_scans_run().await;

    // 同一段组合继续打字:各路和锚定不变,gamma 没有收到任何按键。
    let during = type_letters(&mut rig.client, &session, "h").await;
    assert_eq!(lane_ids(&during), ["alpha", "beta"]);
    assert_eq!(rig.fakes.last().unwrap().pinyin_stats().keys, 0, "进行中的组合不接新后端");

    // 组合结束(Esc 清空)之后,新组合用新的列表:gamma 优先级最高,排在最前面并参与。
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc 应成功");
    let next = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(lane_ids(&next), ["gamma", "alpha", "beta"]);
    assert!(rig.fakes.last().unwrap().pinyin_stats().keys > 0, "新组合里 gamma 收到按键");
    rig.finish().await;
}

#[tokio::test]
async fn a_single_backend_composition_does_not_switch_to_multi_when_one_registers_midway() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![fake("alpha", ni("你"))]).await;
    let session = open(&mut rig.client).await;
    let before = type_letters(&mut rig.client, &session, "ni").await;
    assert!(page_lanes(&before).is_empty(), "单后端组合不带各路信息:{before:?}");

    let beta = start_discovered(dir.path(), &fake("beta", ni("泥"))).await;
    rig.fakes.push(beta);
    let_scans_run().await;

    // 进行中的单后端组合继续走单后端路径:没有各路信息,新后端没有收到按键。
    let during = type_letters(&mut rig.client, &session, "hao").await;
    assert_eq!(during.code, PinyinOutcome::Composing as i32, "组合应仍在进行中:{during:?}");
    assert!(page_lanes(&during).is_empty(), "进行中的组合不切到多后端:{during:?}");
    assert_eq!(rig.fakes.last().unwrap().pinyin_stats().keys, 0);

    // 下一段组合才用两个后端。
    key(&mut rig.client, &session, VK_ESC).await.expect("Esc 应成功");
    let next = type_letters(&mut rig.client, &session, "ni").await;
    assert_eq!(lane_ids(&next), ["alpha", "beta"]);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 个人词库(决策 0037)
// ---------------------------------------------------------------------------

/// 打开词库,只放内存(不碰磁盘)。
const LEX: &str = "lexicon = true\nlexicon_path = \"off\"\n";

/// 一串 5 个字母的拼音 `xiyou`,六个都是两个字的候选,整段消耗。
fn xiyou() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("xiyou", vec!["西游", "喜悠", "细游", "洗油", "西优", "惜有"])]
}

/// 开一段组合:第一个键带上下文和后端偏好,其余是普通按键。返回最后一次的结果。
async fn compose(
    client: &mut Client,
    session: &str,
    letters: &str,
    context: Option<pb::InputContext>,
    prefer: &[&str],
) -> PinyinResult {
    let mut chars = letters.chars();
    let first = chars.next().expect("至少一个字母");
    let mut last = key_full(client, session, letter(first), context, prefer)
        .await
        .unwrap_or_else(|e| panic!("按键 {first} 失败:{e:?}"));
    for c in chars {
        last = key(client, session, letter(c))
            .await
            .unwrap_or_else(|e| panic!("按键 {c} 失败:{e:?}"));
    }
    last
}

/// 用数字键选当前页的第 `n` 个(从 1 起),必须上屏。
async fn choose(client: &mut Client, session: &str, n: u32) -> PinyinResult {
    let result = key(client, session, digit(n))
        .await
        .unwrap_or_else(|e| panic!("选词 {n} 失败:{e:?}"));
    assert_eq!(result.code, PinyinOutcome::Committed as i32, "{result:?}");
    result
}

/// 选同一个词 `times` 次:每次开一段新的组合,在当前页里找到 `word` 再选它(它的位置会随学习前移,不能按固定序号选)。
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
            .unwrap_or_else(|| panic!("当前页里没有 {word}:{result:?}"));
        text = choose(client, session, at as u32 + 1).await.commit_text;
    }
    text
}

#[tokio::test]
async fn lexicon_word_selected_repeatedly_moves_earlier() {
    // 一个词的加分要得分到 2 才够 0022 的最小加分,而得分随时间衰减,所以 2 次是临界、第 3 次起稳定生效。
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
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");

    let text = choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    assert_eq!(text, "洗油");

    // 第 4 次:洗油 排到首项之后(得分 3,不到首位阈值 5,首项不变)。
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "洗油", "喜悠", "细游", "西优"]);
    assert_eq!(total(&after), total(&before), "只换序,不增减候选");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_entry_reaching_the_first_position_threshold_becomes_the_first_candidate() {
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_first_threshold = 3.0\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after)[0], "洗油", "得分到阈值,取代首项:{after:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_disabled_creates_no_file_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lexicon.jsonl");
    // 配了路径但明确关了词库(缺省是开,决策 0042):不学习,不建文件。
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
    assert!(!path.exists(), "没打开词库不该建文件");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "目录里不该有任何东西");
}

#[tokio::test]
async fn lexicon_single_backend_and_resolve_are_unchanged() {
    // 单后端:走原来的路径,词库打开也不改候选顺序,也不学习。
    let mut single = rig_extra(vec![fake("a", xiyou())], 150, true, LEX).await;
    let session = open(&mut single.client).await;
    choose_repeatedly(&mut single.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = type_letters(&mut single.client, &session, "xiyou").await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"]);
    single.finish().await;

    // 多后端:在组合里学到的词,不改 PinyinResolve 的结果(分段解析不走个人词库)。
    let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let mut events = open_events(&mut rig.client, &session).await;
    resolve(&mut rig.client, &session, 1, 1, "xiyou", 0).await.expect("应接受");
    let pushes = collect_segment(&mut events, 1, 1).await;
    let last = pushes.last().expect("推送");
    assert_eq!(last.texts[..5], ["西游", "喜悠", "细游", "洗油", "西优"], "{last:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_prefix_selection_is_keyed_by_consumed_letters() {
    // 预编辑 xiyouji,候选只吃前 5 个字母(xiyou)。学到的键是 xiyou,不是整段 xiyouji。
    let mut rig = rig_extra(vec![fake("a", xiyou()), fake("b", xiyou())], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    for _ in 0..3 {
        let result = compose(&mut rig.client, &session, "xiyouji", None, &[]).await;
        let at = page_texts(&result).iter().position(|t| *t == "洗油").expect("有 洗油");
        let committed = choose(&mut rig.client, &session, at as u32 + 1).await;
        assert_eq!(committed.commit_text, "洗油");
        assert_eq!(committed.preedit, "ji", "剩下没上屏的拼音");
        key(&mut rig.client, &session, VK_ESC).await.expect("取消剩余");
    }
    // 只打 xiyou 也命中,而且排序受益。
    let short = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&short)[1], "洗油", "{short:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");
    // 再打 xiyouji:同一个词同样靠前。
    let long = compose(&mut rig.client, &session, "xiyouji", None, &[]).await;
    assert_eq!(page_texts(&long)[1], "洗油", "{long:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_self_learning_backend_gets_no_boost() {
    // 两个后端都声明了 self-learning:每个候选的来源都是自学习的,系数缺省 0,词库不加分。
    let learning = |id| Fake { self_learning: true, ..fake(id, xiyou()) };
    let mut rig = rig_extra(vec![learning("a"), learning("b")], 150, true, LEX).await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 4, &[]).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"], "{after:?}");
    rig.finish().await;

    // 配置里列出同样有效;只列一个后端时,候选有来源不自学习,仍然加分。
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
    assert_eq!(page_texts(&after)[1], "洗油", "混合来源拿全额加分:{after:?}");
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
    // 敏感输入框里选 4 次:一条也不学。
    for _ in 0..4 {
        compose(&mut rig.client, &session, "xiyou", Some(sensitive_context()), &[]).await;
        choose(&mut rig.client, &session, 4).await;
    }
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after), ["西游", "喜悠", "细游", "洗油", "西优"], "敏感输入框里不该学习:{after:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");

    // 之后的普通组合照常学习:标记只管那一段组合。
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;
    let learned = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&learned)[1], "洗油", "{learned:?}");
    rig.finish().await;
}

/// 刚上屏就退格:前端发一次带撤销标志的 `PinyinReset`。
async fn retract(client: &mut Client, session: &str) {
    client
        .pinyin_reset(pb::PinyinResetRequest {
            session_id: session.to_string(),
            retract_last_commit: true,
        })
        .await
        .expect("撤销");
}

#[tokio::test]
async fn lexicon_retract_rolls_back_and_a_newer_write_blocks_it() {
    // 阈值 3.5:第 4 次选择后洗油排到首位,撤销那一次就回到第二位。
    let mut rig = rig_extra(
        vec![fake("a", xiyou()), fake("b", xiyou())],
        150,
        true,
        &format!("{LEX}lexicon_first_threshold = 3.5\n"),
    )
    .await;
    let session = open(&mut rig.client).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 3, &[]).await;

    // 第 4 次选择,紧接着撤销:这次计数被拿掉。
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 1, &[]).await;
    retract(&mut rig.client, &session).await;
    let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&after)[0], "西游", "撤销后得分回到 3,不到首位阈值:{after:?}");
    assert_eq!(page_texts(&after)[1], "洗油");
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");

    // 同一次上屏只能撤销一次:再撤销没有效果。
    retract(&mut rig.client, &session).await;
    choose_repeatedly(&mut rig.client, &session, "xiyou", "洗油", 1, &[]).await; // 回到 4
    // 上屏之后又开始了新的组合:撤销标志对旧的写入不再有效(且组合中不撤销)。
    compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    retract(&mut rig.client, &session).await;
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");
    retract(&mut rig.client, &session).await;
    let kept = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
    assert_eq!(page_texts(&kept)[0], "洗油", "新组合开始后旧写入不能再撤销:{kept:?}");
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
// 个人词库:候选补入(决策 0037 D6,第 2 档)
// ---------------------------------------------------------------------------

/// 只有两个候选的 `xiyou`:没有 洗油。
fn xiyou_short() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("xiyou", vec!["西游", "喜悠"])]
}

/// 三个假后端:a、b 的 `xiyou` 里没有 洗油,c 有。先偏好 c 把 洗油 选 `times` 次让词库记住,
/// 之后偏好 a、b(c 不参与)时 洗油 只能由词库补入。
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
    let at = texts.iter().position(|t| *t == "洗油").unwrap_or_else(|| panic!("词库该补入 洗油:{page:?}"));
    assert!(page_sources(&page)[at].is_empty(), "补入的候选没有引擎来源:{:?}", page_sources(&page));
    assert!(page_sources(&page).iter().enumerate().all(|(i, s)| i == at || !s.is_empty()));

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let committed = select(&mut rig.client, &session, at as u32, snapshot).await.expect("选补入的候选");
    assert_eq!(committed.commit_text, "洗油");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(committed.preedit.is_empty(), "整段候选上屏后组合结束:{committed:?}");
    assert!(committed.page.is_none() || page_texts(&committed).is_empty());
    rig.finish().await;
}

/// 句内修正(决策 0044):a、b 把 `dongbeihuanyingni` 投成 冬北欢迎你,词库里 dongbei → 东北 选过几次(由 c 给出)。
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
    assert_eq!(&texts[..2], ["冬北欢迎你", "东北欢迎你"], "投票结果不动,修正紧跟其后:{texts:?}");
    assert!(page_sources(&page)[1].is_empty(), "修正候选没有引擎来源:{:?}", page_sources(&page));
    assert!(!page_sources(&page)[0].is_empty());

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let committed = select(&mut rig.client, &session, 1, snapshot).await.expect("选修正候选");
    assert_eq!(committed.commit_text, "东北欢迎你");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(committed.preedit.is_empty(), "整句上屏后组合结束:{committed:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_correction_stays_second_while_the_entry_is_below_the_first_threshold() {
    // 选 4 次得分约 4,低于首位阈值 5:空格上屏的仍是投票结果。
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
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入");
    let resets_before: Vec<u64> = stats(&rig).iter().map(|s| s.resets).collect();
    let snapshot = page.page.as_ref().unwrap().snapshot;
    select(&mut rig.client, &session, at as u32, snapshot).await.expect("选");
    // 参与的 a、b 都被重置,后端里没有残留的组合。
    let after = stats(&rig);
    for i in 0..2 {
        assert!(after[i].composing.is_none(), "后端 {i} 里不该还有组合:{:?}", after[i]);
        assert!(after[i].resets > resets_before[i], "后端 {i} 应被重置");
    }
    // 下一段组合照常。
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
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入");
    let stale = select(&mut rig.client, &session, at as u32, old).await.expect_err("旧快照应被拒绝");
    assert_eq!(stale.code, ClientErrorCode::StaleCandidates as i32);
    // 当前快照仍然可以选。
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let ok = select(&mut rig.client, &session, at as u32, snapshot).await.expect("当前快照");
    assert_eq!(ok.commit_text, "洗油");
    rig.finish().await;
}

/// 第一个键带后端偏好,其余是普通按键。
async fn type_letters_with(client: &mut Client, session: &str, letters: &str, prefer: &[&str]) -> PinyinResult {
    compose(client, session, letters, None, prefer).await
}

const LONG: &str = "xiyounihao";

/// 前缀补入的场景:a、b(可慢、可声明 key-batch)的 `xiyou` 里没有 洗油,c 有。
/// 先偏好 c,在 `xiyounihao` 里选 洗油(只消耗 `xiyou`)4 次,让词库记住 (xiyou, 洗油)。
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
        let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("c 给出 洗油");
        let done = choose(&mut rig.client, &session, at as u32 + 1).await;
        assert_eq!(done.preedit, "nihao", "只消耗了 xiyou:{done:?}");
        key(&mut rig.client, &session, VK_ESC).await.expect("取消");
    }
    (rig, session)
}

#[tokio::test]
async fn lexicon_injected_prefix_candidate_replays_the_remaining_letters() {
    let (mut rig, session) = prefix_rig(fake("a", xiyou_short()), fake("b", xiyou_short())).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("前缀模式补入 洗油");
    assert!(page_sources(&page)[at].is_empty());

    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("选补入的前缀候选");
    assert_eq!(done.commit_text, "洗油");
    assert_eq!(done.preedit, "nihao", "剩余的拼音留在预编辑里:{done:?}");
    // 接下来的候选是剩余拼音 nihao 的,不是 xiyounihao 的。
    assert_eq!(&page_texts(&done)[..2], ["你好", "尼豪"], "{done:?}");
    // a、b 的后端里正好是剩余字母,按顺序重放。
    for s in &stats(&rig)[..2] {
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("nihao"), "{s:?}");
    }
    // 之后可以接着选。
    let next = select(&mut rig.client, &session, 0, done.page.as_ref().unwrap().snapshot).await.expect("接着选");
    assert_eq!(next.commit_text, "你好");
    assert!(next.preedit.is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_injected_prefix_replay_is_batched_where_the_backend_declares_key_batch() {
    let batching = |id| Fake { key_batch: true, ..fake(id, xiyou_short()) };
    let (mut rig, session) = prefix_rig(batching("a"), batching("b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入");
    let batches_before: Vec<u64> = stats(&rig).iter().map(|s| s.batches).collect();
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("选");
    assert_eq!(done.preedit, "nihao");
    for (i, s) in stats(&rig)[..2].iter().enumerate() {
        assert!(s.batches > batches_before[i], "后端 {i} 应收到整批的剩余字母:{s:?}");
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("nihao"));
    }
    rig.finish().await;
}

fn slow_by(ms: u64, id: &'static str) -> Fake {
    Fake { faults: Faults { delay: Duration::from_millis(ms), ..Faults::default() }, ..fake(id, xiyou_short()) }
}

#[tokio::test]
async fn lexicon_slow_secondary_lane_leaves_the_composition() {
    // b 每次调用慢 40 ms:逐个字母敲还赶得上,但重放 5 个字母放不进 150 ms,这一路退出本段组合。
    let (mut rig, session) = prefix_rig(fake("a", xiyou_short()), slow_by(40, "b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("选");
    assert_eq!(done.commit_text, "洗油");
    assert_eq!(done.preedit, "nihao");
    let lanes = page_lanes(&done);
    assert!(lanes.iter().any(|(id, active)| id == "a" && *active), "{lanes:?}");
    assert!(lanes.iter().any(|(id, active)| id == "b" && !*active), "慢的一路退出:{lanes:?}");
    rig.finish().await;
}

#[tokio::test]
async fn lexicon_replay_failing_everywhere_commits_and_ends_the_composition() {
    let (mut rig, session) = prefix_rig(slow_by(40, "a"), slow_by(40, "b")).await;
    let page = compose(&mut rig.client, &session, LONG, None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    let done = select(&mut rig.client, &session, at as u32, snapshot).await.expect("选");
    assert_eq!(done.commit_text, "洗油", "文字照常上屏");
    assert_eq!(done.code, PinyinOutcome::Committed as i32);
    assert!(done.composition_lost, "组合结束并告知前端:{done:?}");
    assert!(done.preedit.is_empty() && done.page.is_none(), "{done:?}");
    // 之后还能继续输入:各路在下一段组合前被重置。
    let again = compose(&mut rig.client, &session, "ni", None, &[]).await;
    assert!(page_texts(&again).contains(&"你"), "{again:?}");
    for s in &stats(&rig)[..2] {
        assert_eq!(s.composing.as_ref().map(|c| c.1.as_str()), Some("ni"), "各路在新组合前被重置,不带旧字母:{s:?}");
    }
    rig.finish().await;
}

/// 选一次补入的 洗油(组合 `xiyou`,只用 a、b)。
async fn select_injected_word(rig: &mut Rig, session: &str) -> PinyinResult {
    let page = compose(&mut rig.client, session, "xiyou", None, &["a", "b"]).await;
    let at = page_texts(&page).iter().position(|t| *t == "洗油").expect("补入 洗油");
    let snapshot = page.page.as_ref().unwrap().snapshot;
    select(&mut rig.client, session, at as u32, snapshot).await.expect("选补入的候选")
}

#[tokio::test]
async fn lexicon_injected_selection_counts_and_rolls_back() {
    // 已经选过 4 次(得分约 4);阈值 4.5:再选一次才够取代首项。
    let (mut rig, session) = injection_rig("lexicon_first_threshold = 4.5\n", false).await;
    let before = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&before)[0], "西游", "{before:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");

    // 选补入的候选并马上撤销:计数回到原来,首项不变。
    select_injected_word(&mut rig, &session).await;
    retract(&mut rig.client, &session).await;
    let rolled = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&rolled)[0], "西游", "撤销后回到选之前:{rolled:?}");
    key(&mut rig.client, &session, VK_ESC).await.expect("取消");

    // 不撤销:计数涨了,洗油 到阈值,取代首项。
    select_injected_word(&mut rig, &session).await;
    let counted = compose(&mut rig.client, &session, "xiyou", None, &["a", "b"]).await;
    assert_eq!(page_texts(&counted)[0], "洗油", "补入的候选选中也计数:{counted:?}");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 管理接口:经 AdminService 改运行中的个人词库(决策 0041)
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
        let addr = rig.server.local_addr().expect("TCP 监听有地址");
        let channel = bounded(
            "连接管理服务",
            Endpoint::from_shared(format!("http://{addr}")).unwrap().connect(),
        )
        .await
        .expect("同一个监听上应有管理服务");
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
            other => panic!("列出应成功:{other:?}"),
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
        .expect("有结果")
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
                // 假后端没有监督程序;没开自动登记也就没有控制 socket 目录。
                assert!(entries.engines.iter().all(|e| e.registered && !e.supervised));
            }
            other => panic!("列出引擎应成功:{other:?}"),
        }

        let restart = |id: &str| EngineRestartRequest { id: id.to_string() };
        for (id, code) in [
            ("a", AdminErrorCode::EngineUnsupervised),
            ("../x", AdminErrorCode::InvalidRequest),
            ("", AdminErrorCode::InvalidRequest),
        ] {
            match bounded("EngineRestart", admin.engine_restart(restart(id))).await.unwrap().into_inner().outcome {
                Some(engine_restart_response::Outcome::Error(error)) => assert_eq!(error.code, code as i32, "{id:?}"),
                other => panic!("{id:?} 应被拒绝:{other:?}"),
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
        key(&mut rig.client, &session, VK_ESC).await.expect("取消");

        // 次数 9:够得上首位门槛,不靠选词学习。
        match upsert(&mut admin, "Xi'You", "洗油", 9).await {
            lexicon_upsert_response::Outcome::Result(done) => {
                assert_eq!(done.letters, "xiyou");
                assert!(done.created);
            }
            other => panic!("{other:?}"),
        }
        let after = compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        assert_eq!(page_texts(&after)[0], "洗油", "{after:?}");
        key(&mut rig.client, &session, VK_ESC).await.expect("取消");

        // 同一条再添加是调整。
        match upsert(&mut admin, "xiyou", "洗油", 3).await {
            lexicon_upsert_response::Outcome::Result(done) => {
                assert!(!done.created);
                assert_eq!(done.previous_count, 9);
            }
            other => panic!("{other:?}"),
        }
        let entries = list(&mut admin).await;
        assert!(!entries.persisted, "lexicon_path = off 只用内存");
        assert_eq!(entries.entries.len(), 1);
        assert_eq!(entries.entries[0].count, 3);

        // 删除后不再起作用;再删一次是 NOT_FOUND。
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
                    assert!(!e.message.contains("洗油"), "错误信息不带词:{}", e.message);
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

/// 决策事件导出(决策 0049):选词记成一条事件,收集服务经 `ExportService.Pull` 拉走。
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
        let path = rig.server.export_socket_path().expect("导出监听是 Unix socket").to_path_buf();
        let channel = bounded(
            "连接导出服务",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
                move |_: tonic::codegen::http::Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                },
            )),
        )
        .await
        .expect("应能连上导出服务");
        ExportServiceClient::new(channel)
    }

    fn request(boot_id: &str, after_seq: u64, max_events: u32, wait_ms: u32) -> PullRequest {
        PullRequest { boot_id: boot_id.to_string(), after_seq, max_events, wait_ms }
    }

    async fn pull(export: &mut ExportServiceClient<Channel>, boot_id: &str, after_seq: u64, wait_ms: u32) -> PullResult {
        match bounded("Pull", export.pull(request(boot_id, after_seq, 100, wait_ms)))
            .await
            .expect("传输应成功")
            .into_inner()
            .outcome
            .expect("有结果")
        {
            pull_response::Outcome::Result(result) => result,
            pull_response::Outcome::Error(error) => panic!("拉取应成功:{error:?}"),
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
        assert!(pulled.boot_changed, "第一次拉取 boot_id 为空,算换了启动");
        assert_eq!((pulled.events.len(), pulled.oldest_seq, pulled.next_seq, pulled.dropped_total), (1, 1, 2, 0));
        assert_eq!(pulled.protocol_version, pinshuo_proto::INGEST_PROTOCOL_VERSION);
        let event = &pulled.events[0];
        assert_eq!(event.seq, 1);
        assert!(event.time_unix_ms > 0);
        let Some(Payload::Pinyin(decision)) = &event.payload else { panic!("应是拼音决策:{event:?}") };
        assert_eq!(
            (decision.letters.as_str(), decision.text.as_str(), decision.consumed, decision.rank, decision.backends_total),
            ("xiyou", "洗油", 5, 3, 2)
        );
        assert_eq!(decision.sources, ["a", "b"]);
        assert!(!decision.from_personal_lexicon);
        assert!(decision.shown.len() >= 4, "{decision:?}");
        assert_eq!(decision.shown[3].text, "洗油", "被选中的在 shown 里,位置就是名次");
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
        assert!(none.events.is_empty(), "敏感输入框里的选词不记:{none:?}");
        // 标记只管那一段组合;而且没记的不占 seq。
        compose(&mut rig.client, &session, "xiyou", None, &[]).await;
        choose(&mut rig.client, &session, 2).await;
        let one = pull(&mut export, &none.boot_id, 0, 0).await;
        assert_eq!(one.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1]);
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
        retract(&mut rig.client, &session).await; // 取走就用掉:同一次决策不会被更正两次

        let pulled = pull(&mut export, "", 0, 0).await;
        assert_eq!(pulled.events.len(), 2, "{pulled:?}");
        let Some(Payload::Correction(correction)) = &pulled.events[1].payload else {
            panic!("第二条应是更正:{:?}", pulled.events[1])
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
        // 从游标之后读:同一个 boot_id,没有 boot_changed。
        let rest = pull(&mut export, &boot, 1, 0).await;
        assert!(!rest.boot_changed);
        assert_eq!(rest.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
        // 追平:空。
        assert!(pull(&mut export, &boot, 3, 0).await.events.is_empty());
        // 别的 boot_id(收集服务记着 Gateway 重启前的那个):从最旧的一条重新给,after_seq 被忽略。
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
                .expect("传输应成功")
                .into_inner()
                .outcome
                .expect("有结果");
            match outcome {
                pull_response::Outcome::Error(error) => {
                    assert_eq!(error.code, ExportErrorCode::InvalidRequest as i32, "{max_events} {wait_ms}")
                }
                other => panic!("{max_events} {wait_ms} 应无效:{other:?}"),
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
        let result = bounded("等待中的拉取", waiter).await.expect("任务不应 panic");
        assert_eq!(result.events.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(5), "决策一到就该返回,不用等满 10 秒");
        rig.finish().await;
    }

    #[tokio::test]
    async fn the_export_socket_is_private_and_removed_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let rig = rig_extra(vec![fake("a", xiyou())], 150, true, &export_config(dir.path())).await;
        let path = rig.server.export_socket_path().expect("Unix socket").to_path_buf();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        rig.finish().await;
        assert!(!path.exists(), "关闭服务后导出 socket 应被删除");
    }
}
