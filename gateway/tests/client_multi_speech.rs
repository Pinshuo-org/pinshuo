//! 多引擎语音(同时识别、合并或选择)的测试:`cargo test -p pinshuo-gateway --test client_multi_speech`。
//!
//! 真的 Gateway 前端加几台假后端(每台说不同的最终文字),客户端经回环 TCP 走完整的 gRPC 路径。
//! 覆盖:相同结果合并直接上屏、不同结果出选择卡、MOVE 停倒计时、CONFIRM 确认、倒计时自动选首选、
//! 一路失败不影响其余、取消、越界和过期的选择请求、能力状态聚合。所有等待都有上限。

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen, SpeechConfig,
};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, session_event, speech_choose_response,
    speech_press_response, speech_release_response, speech_reopen_choice_response, ChooseAction,
    ClientErrorCode, CloseSessionRequest,
    GetCapabilitiesRequest, LaneState, OpenSessionRequest, SessionEventsRequest,
    SpeechCancelRequest, SpeechChooseRequest, SpeechPhase, SpeechPressRequest,
    SpeechReleaseRequest, SpeechReopenChoiceRequest,
};
use pinshuo_proto::Capability as EngineCapability;
use tonic::transport::{Channel, Endpoint};
use tonic::Streaming;

const WAIT: Duration = Duration::from_secs(10);

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

fn speech(text: &str) -> SpeechConfig {
    SpeechConfig {
        final_text: text.to_string(),
        ..SpeechConfig::default()
    }
}

async fn start_fake(speech: SpeechConfig, health: FakeHealth) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        speech,
        health: HealthConfig {
            state: health,
            detail: "测试注入".to_string(),
        },
        faults: Faults::default(),
        ..FakeConfig::default()
    };
    let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    bounded("启动假后端", start_fake_server(listen, config))
        .await
        .expect("假后端应能启动")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    addr.port()
}

struct Rig {
    server: FrontendServer,
    client: Client,
    fakes: Vec<FakeServer>,
}

const DEFAULT_WAIT: u64 = u64::MAX;

/// 同 [`rig`],但不配置选择倒计时,用默认的按差异字数浮动的倒计时(决策 0007、0027)。
async fn rig_default_wait(engines: Vec<(&str, SpeechConfig, FakeHealth)>) -> Rig {
    rig_full(engines, DEFAULT_WAIT, 4000, "off", "off", true).await
}

/// `engines`:(id, 脚本, 健康状态),按优先级顺序。`choice_wait_ms` 缩短选择倒计时。
async fn rig(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64) -> Rig {
    rig_with(engines, choice_wait_ms, 4000).await
}

/// 同 [`rig`],另外指定落后引擎的等待时间(`speech_straggler_wait_ms`)。
async fn rig_with(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
) -> Rig {
    // 其余测试不碰选择记录:关掉,免得往运行测试的人的家目录里写。
    rig_history(engines, choice_wait_ms, straggler_ms, "off").await
}

/// 同 [`rig_with`],另外指定选择记录文件(`speech_history`),"off" 为关闭。
async fn rig_history(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
) -> Rig {
    // 词表同样默认关闭:不读运行测试的人的家目录里的词表。
    rig_full(engines, choice_wait_ms, straggler_ms, history, "off", true).await
}

/// 同 [`rig_history`],另外指定词表目录(`vocabulary_dir`)和是否本地替换(`voice_correction`)。
async fn rig_full(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
    vocabulary: &str,
    correction: bool,
) -> Rig {
    rig_full_extra(engines, choice_wait_ms, straggler_ms, history, vocabulary, correction, "").await
}

/// 同 [`rig_full`],`extra` 是追加在 `[gateway]` 里的几行配置(以换行结尾)。
async fn rig_full_extra(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
    vocabulary: &str,
    correction: bool,
    extra: &str,
) -> Rig {
    // `DEFAULT_WAIT` 表示不写这一项,走默认的按差异字数浮动的倒计时。
    let wait_line = if choice_wait_ms == DEFAULT_WAIT {
        String::new()
    } else {
        format!("speech_choice_wait_ms = {choice_wait_ms}\n")
    };
    let mut text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nspeech_final_timeout_ms = 3000\n\
         {wait_line}speech_straggler_wait_ms = {straggler_ms}\n\
         speech_history = {history:?}\nvocabulary_dir = {vocabulary:?}\nvoice_correction = {correction}\nlexicon_path = \"off\"\n{extra}\
         speech_engines = [{}]\n",
        engines
            .iter()
            .map(|(id, ..)| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut fakes = Vec::new();
    for (id, script, health) in engines {
        let fake = start_fake(script, health).await;
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"tcp:127.0.0.1:{}\"\n\
             request_timeout_ms = 500\nconnect_timeout_ms = 500\n\
             health_interval_ms = 100\nretry_initial_ms = 50\nretry_max_ms = 200\n",
            port_of(&fake)
        ));
        fakes.push(fake);
    }
    start_text(&text, fakes).await
}

/// 用现成的配置文本启动 Gateway 和前端,并等语音能力可用。
async fn start_text(text: &str, fakes: Vec<FakeServer>) -> Rig {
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
    // 等语音能力可用。
    let deadline = Instant::now() + WAIT;
    loop {
        let status = speech_status(&mut client).await;
        if status.usable {
            break;
        }
        assert!(Instant::now() < deadline, "语音能力迟迟不可用:{status:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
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
            bounded("关闭假后端", fake.shutdown())
                .await
                .expect("假后端应能关闭");
        }
        bounded("关闭前端服务", self.server.shutdown())
            .await
            .expect("前端服务应能关闭");
    }
}

async fn speech_status(client: &mut Client) -> pb::CapabilityStatus {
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
        .find(|status| status.capability == pb::Capability::Speech as i32)
        .expect("应有语音能力")
}

async fn open(client: &mut Client) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: "multi-test".to_string(),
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

/// 按下时带上引擎偏好(`speech_engines`);空切片表示没有偏好。
async fn press_preferring(
    client: &mut Client,
    session: &str,
    engines: &[&str],
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest {
            session_id: session.to_string(),
            speech_engines: engines.iter().map(|id| id.to_string()).collect(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_press_response::Outcome::Result(()) => Ok(()),
        speech_press_response::Outcome::Error(error) => Err(error),
    }
}

async fn release(client: &mut Client, session: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_release_response::Outcome::Result(()) => Ok(()),
        speech_release_response::Outcome::Error(error) => Err(error),
    }
}

async fn choose(
    client: &mut Client,
    session: &str,
    choice_id: u64,
    action: ChooseAction,
    index: u32,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechChoose",
        client.speech_choose(SpeechChooseRequest {
            session_id: session.to_string(),
            choice_id,
            action: action as i32,
            index,
            engine_id: String::new(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_choose_response::Outcome::Result(()) => Ok(()),
        speech_choose_response::Outcome::Error(error) => Err(error),
    }
}

/// 重新打开上一次的选择卡(SpeechReopenChoice)。
async fn reopen(client: &mut Client, session: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechReopenChoice",
        client.speech_reopen_choice(SpeechReopenChoiceRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_reopen_choice_response::Outcome::Result(()) => Ok(()),
        speech_reopen_choice_response::Outcome::Error(error) => Err(error),
    }
}

async fn cancel(client: &mut Client, session: &str) {
    bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("传输应成功");
}

/// 识别还在进行时点了某一路通道(PICK_LANE)。
async fn pick_lane(
    client: &mut Client,
    session: &str,
    engine_id: &str,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechChoose(PICK_LANE)",
        client.speech_choose(SpeechChooseRequest {
            session_id: session.to_string(),
            choice_id: 0,
            action: ChooseAction::PickLane as i32,
            index: 0,
            engine_id: engine_id.to_string(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_choose_response::Outcome::Result(()) => Ok(()),
        speech_choose_response::Outcome::Error(error) => Err(error),
    }
}

struct Events {
    stream: Streaming<pb::SessionEvent>,
    last_seq: u64,
    seen: Vec<session_event::Event>,
}

async fn subscribe(client: &mut Client, session: &str) -> Events {
    let stream = bounded(
        "SessionEvents",
        client.session_events(SessionEventsRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("SessionEvents 应开始")
    .into_inner();
    Events {
        stream,
        last_seq: 0,
        seen: Vec::new(),
    }
}

impl Events {
    async fn next(&mut self) -> session_event::Event {
        let message = bounded("读取事件", self.stream.message())
            .await
            .expect("事件流不应出错")
            .expect("事件流不应提前结束");
        assert_eq!(message.seq, self.last_seq + 1, "事件序号必须逐条连续");
        self.last_seq = message.seq;
        let event = message.event.expect("事件应有内容");
        self.seen.push(event.clone());
        event
    }

    /// 读到满足条件的事件为止并返回它;沿途事件记在 `seen` 里。
    async fn until<T>(
        &mut self,
        what: &str,
        pick: impl Fn(&session_event::Event) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "{WAIT:?} 内没有等到:{what}");
            let event = self.next().await;
            if let Some(value) = pick(&event) {
                return value;
            }
        }
    }

    async fn choice(&mut self) -> pb::SpeechChoice {
        self.until("SpeechChoice", |event| match event {
            session_event::Event::SpeechChoice(choice) => Some(choice.clone()),
            _ => None,
        })
        .await
    }

    /// 下一份 SpeechLanes 的 record(不管通道什么状态)。
    async fn lanes_record(&mut self) -> Vec<(String, u32, u32)> {
        self.until("SpeechLanes", |event| match event {
            session_event::Event::SpeechLanes(lanes) => Some(record_of(&lanes.record)),
            _ => None,
        })
        .await
    }

    async fn final_text(&mut self) -> String {
        self.until("FinalResult", |event| match event {
            session_event::Event::FinalResult(fin) => Some(fin.text.clone()),
            _ => None,
        })
        .await
    }

    async fn ended(&mut self) {
        self.until("ENDED", |event| match event {
            session_event::Event::SpeechPhase(phase) if *phase == SpeechPhase::Ended as i32 => {
                Some(())
            }
            _ => None,
        })
        .await
    }

    fn saw_choice(&self) -> bool {
        self.seen
            .iter()
            .any(|event| matches!(event, session_event::Event::SpeechChoice(_)))
    }

    fn saw_final(&self) -> bool {
        self.seen
            .iter()
            .any(|event| matches!(event, session_event::Event::FinalResult(_)))
    }
}

/// 按住、说话、松开,事件流已打开。
async fn speak(client: &mut Client, session: &str) {
    speak_preferring(client, session, &[]).await;
}

/// 同 [`speak`],按下时带上引擎偏好。
async fn speak_preferring(client: &mut Client, session: &str, engines: &[&str]) {
    press_preferring(client, session, engines)
        .await
        .expect("按下应成功");
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(client, session).await.expect("松开应成功");
}

/// 等到每一路都有最终文字的 SpeechLanes,返回引擎标识(按出现顺序)。
async fn ready_lane_ids(events: &mut Events) -> Vec<String> {
    events
        .until("全部通道都有最终文字的 SpeechLanes", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if !lanes.lanes.is_empty()
                    && lanes
                        .lanes
                        .iter()
                        .all(|lane| lane.state == LaneState::Ready as i32) =>
            {
                Some(lanes.lanes.iter().map(|lane| lane.engine_id.clone()).collect())
            }
            _ => None,
        })
        .await
}

#[tokio::test]
async fn identical_results_are_merged_without_a_choice() {
    let mut rig = rig(
        vec![
            ("a", speech("你好,世界。"), FakeHealth::Ready),
            ("b", speech("你好世界"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    // 标点不同不算不同:合并后直接上屏首选引擎的文字。
    assert_eq!(events.final_text().await, "你好,世界。");
    events.ended().await;
    assert!(!events.saw_choice(), "相同结果不应出现选择卡");
    rig.finish().await;
}

#[tokio::test]
async fn lanes_are_reported_for_every_engine_in_configured_order() {
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let lanes = events
        .until("两路都有最终文字的 SpeechLanes", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes.lanes.len() == 2
                    && lanes
                        .lanes
                        .iter()
                        .all(|lane| lane.state == LaneState::Ready as i32) =>
            {
                Some(lanes.clone())
            }
            _ => None,
        })
        .await;
    assert_eq!(lanes.lanes[0].engine_id, "a");
    assert_eq!(lanes.lanes[1].engine_id, "b");
    assert_eq!(lanes.lanes[0].text, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn different_results_open_a_choice_and_confirm_picks_the_chosen_one() {
    // 配置 0:不倒计时,等用户确认。
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "今天天气很好");
    assert_eq!(choice.items[0].engine_ids, vec!["a".to_string()]);
    assert_eq!(choice.items[1].text, "今天天空很坏");
    assert_eq!(choice.highlight, 0);
    assert_eq!(choice.auto_index, 0);
    assert!(choice.differences >= 1, "应报告有不同之处");
    assert_eq!(choice.countdown_total_ms, 0, "配置 0 时没有倒计时");

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("确认应成功");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    // 选择已结束:再确认应被拒绝。
    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect_err("选择已结束");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    rig.finish().await;
}

#[tokio::test]
async fn move_highlight_is_echoed_and_out_of_range_is_rejected() {
    let mut rig = rig(
        vec![
            ("a", speech("我想吃苹果"), FakeHealth::Ready),
            ("b", speech("我想吃平果"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        1,
    )
    .await
    .expect("移动应成功");
    let moved = events.choice().await;
    assert_eq!(moved.choice_id, choice.choice_id);
    assert_eq!(moved.highlight, 1);

    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        9,
    )
    .await
    .expect_err("越界应被拒绝");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id + 7,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect_err("过期的 choice_id 应被拒绝");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("确认应成功");
    assert_eq!(events.final_text().await, "我想吃平果");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn countdown_without_input_selects_the_first_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.countdown_total_ms, 300);
    assert!(choice.countdown_ms > 0 && choice.countdown_ms <= 300);
    // 不操作,到点自动选用首选引擎(a)的文字。
    assert_eq!(events.final_text().await, "会议在三点开始");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn moving_the_highlight_stops_the_countdown() {
    let mut rig = rig(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        400,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        1,
    )
    .await
    .expect("移动应成功");
    let moved = events.choice().await;
    assert_eq!(moved.countdown_ms, 0, "移动高亮后倒计时应停止");
    // 倒计时原定 400 ms:等过了它,仍不应有结果。
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(!events.saw_final(), "倒计时停止后不得自动选择");
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("确认应成功");
    assert_eq!(events.final_text().await, "会议在山点开始");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn one_failed_lane_does_not_stop_the_others() {
    // b 不可用:只有 a 的结果,直接上屏,不出选择卡。
    let mut rig = rig(
        vec![
            ("a", speech("只有一路"), FakeHealth::Ready),
            ("b", speech("不会出现"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    // 停掉 b 的假后端,等 Gateway 发现它不可用(语音降级)。
    let b = rig.fakes.pop().expect("有两台假后端");
    bounded("关闭 b", b.shutdown()).await.expect("应能关闭");
    let deadline = Instant::now() + WAIT;
    while speech_status(&mut rig.client).await.state != pb::ServiceState::Degraded as i32 {
        assert!(Instant::now() < deadline, "语音能力应降级");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "只有一路");
    events.ended().await;
    assert!(!events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn a_lane_with_no_speech_leaves_the_other_result() {
    let mut rig = rig(
        vec![
            (
                "a",
                SpeechConfig {
                    no_speech: true,
                    ..speech("无")
                },
                FakeHealth::Ready,
            ),
            ("b", speech("另一路听到了"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "另一路听到了");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn all_lanes_without_speech_end_as_no_speech() {
    let silent = || SpeechConfig {
        no_speech: true,
        ..speech("无")
    };
    let mut rig = rig(
        vec![
            ("a", silent(), FakeHealth::Ready),
            ("b", silent(), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("NoSpeech", |event| match event {
            session_event::Event::NoSpeech(_) => Some(()),
            _ => None,
        })
        .await;
    events.ended().await;
    assert!(!events.saw_final());
    rig.finish().await;
}

#[tokio::test]
async fn cancel_discards_the_choice_and_frees_every_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("北京欢迎你"), FakeHealth::Ready),
            ("b", speech("背景欢迎你"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let _ = events.choice().await;
    let response = bounded(
        "SpeechCancel",
        rig.client.speech_cancel(SpeechCancelRequest {
            session_id: session.clone(),
        }),
    )
    .await
    .expect("传输应成功")
    .into_inner();
    assert!(matches!(
        response.outcome,
        Some(pb::speech_cancel_response::Outcome::Result(()))
    ));
    events.ended().await;
    assert!(!events.saw_final(), "取消后不得上屏");

    // 两台引擎都已释放:马上能再来一段。
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect("确认应成功");
    assert_eq!(events.final_text().await, "北京欢迎你");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn capability_is_available_when_every_configured_engine_is_ready() {
    let mut rig = rig(
        vec![
            ("a", speech("x"), FakeHealth::Ready),
            ("b", speech("x"), FakeHealth::Ready),
            ("c", speech("x"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let status = speech_status(&mut rig.client).await;
    assert_eq!(status.state, pb::ServiceState::Available as i32);
    assert!(status.usable);
    rig.finish().await;
}

#[tokio::test]
async fn three_engines_group_by_text_and_merge_the_equal_ones() {
    let mut rig = rig(
        vec![
            ("a", speech("打开设置页面"), FakeHealth::Ready),
            ("b", speech("打开设置页面。"), FakeHealth::Ready),
            ("c", speech("打开设置点面"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "a 与 b 只差标点,应合并为一项");
    let merged = choice
        .items
        .iter()
        .find(|item| item.engine_ids.len() == 2)
        .expect("应有一项由两个引擎共同给出");
    assert!(merged.engine_ids.contains(&"a".to_string()));
    assert!(merged.engine_ids.contains(&"b".to_string()));
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect("确认应成功");
    events.final_text().await;
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn punctuation_only_results_count_as_no_speech() {
    let mut rig = rig(
        vec![
            ("a", speech("。"), FakeHealth::Ready),
            ("b", speech(" ,"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("NoSpeech", |event| match event {
            session_event::Event::NoSpeech(_) => Some(()),
            _ => None,
        })
        .await;
    events.ended().await;
    assert!(!events.saw_final() && !events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn a_hung_engine_does_not_hold_back_the_others_for_the_whole_timeout() {
    // b 松开后一直不出结果:第一个最终结果之后只再等 300 毫秒,而不是等到 3 秒的总超时。
    let hung = SpeechConfig {
        pending_polls: u32::MAX,
        ..speech("永远不会出现")
    };
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung, FakeHealth::Ready),
        ],
        300,
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    let started = Instant::now();
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "先到的结果");
    assert!(
        started.elapsed() < Duration::from_millis(2000),
        "卡住的引擎不应把结果拖到总超时,实际 {:?}",
        started.elapsed()
    );
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn preference_narrows_the_engines_and_keeps_configured_order() {
    // 配置顺序 a、b、c;偏好 c、a(顺序不影响结果)。只用 a 和 c,按配置顺序排列。
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
            ("c", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["c", "a"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "c"]);
    // a 和 c 结果相同,合并直接上屏;b 没有参与,它的"乙"不出现。
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    assert!(!events.saw_choice(), "被选中的两路结果相同,不应出现选择卡");
    rig.finish().await;
}

#[tokio::test]
async fn preference_of_one_engine_finishes_without_a_choice() {
    // 两台引擎配置,偏好只选 b。只有一路参与,结果直接上屏,没有选择卡,段正常结束。
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["b"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["b"]);
    assert_eq!(events.final_text().await, "乙");
    events.ended().await;
    assert!(!events.saw_choice(), "只有一路时不应出现选择卡");
    rig.finish().await;
}

#[tokio::test]
async fn preference_with_no_configured_match_falls_back_to_every_engine() {
    // 偏好里的 zzz 不在配置里,交集为空:忽略偏好,两路都用。
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["zzz"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn no_preference_uses_every_configured_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
            ("c", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "b", "c"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn automatic_pick_takes_the_majority_even_when_the_first_engine_is_in_the_minority() {
    // a(优先级最高)单独说了甲;b、c、d 都说乙。自动选用票数最多的乙(决策 0027),不是 a 所在的甲。
    let mut rig = rig(
        vec![
            ("a", speech("今天天空很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
            ("c", speech("今天天气很好"), FakeHealth::Ready),
            ("d", speech("今天天气很好"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].engine_ids.len(), 3);
    assert_eq!(choice.auto_index, 0, "多数在第 0 项");
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn a_majority_shortens_the_default_countdown() {
    // 不写 speech_choice_wait_ms(默认按差异字数 3 到 10 秒):多数一致时封顶 1.5 秒,没有多数时不缩短。
    let mut rig = rig_default_wait(vec![
        ("a", speech("今天天空很好"), FakeHealth::Ready),
        ("b", speech("今天天气很好"), FakeHealth::Ready),
        ("c", speech("今天天气很好"), FakeHealth::Ready),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.countdown_total_ms, 1500, "2/3 是多数");
    rig.finish().await;

    let mut rig = rig_default_wait(vec![
        ("a", speech("今天天空很好"), FakeHealth::Ready),
        ("b", speech("今天天气很好"), FakeHealth::Ready),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert!(choice.countdown_total_ms >= 3000, "各一票不是多数,不缩短");
    rig.finish().await;
}

#[tokio::test]
async fn automatic_pick_uses_the_first_selected_engine_in_configured_order() {
    // 偏好 c、b(不含 a)。两种结果不同,倒计时到点自动选用的应是选中的引擎里优先级最高的 b,不是未选中的 a。
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
            ("c", speech("丙"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["c", "b"]).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "b 与 c 结果不同,应出现两项");
    assert_eq!(events.final_text().await, "乙");
    events.ended().await;
    rig.finish().await;
}


// ---------------------------------------------------------------------------
// 选中率记录(界面的"选中率 近 90 天"条)
// ---------------------------------------------------------------------------

fn record_of(record: &[pb::EngineRecord]) -> Vec<(String, u32, u32)> {
    record
        .iter()
        .map(|r| (r.engine_id.clone(), r.picks, r.won))
        .collect()
}

fn rec(list: &[(&str, u32, u32)]) -> Vec<(String, u32, u32)> {
    list.iter()
        .map(|(id, picks, won)| (id.to_string(), *picks, *won))
        .collect()
}

/// 等记录文件里有 `lines` 行(写文件在后台线程里,不挡语音流程)。
async fn wait_for_lines(path: &std::path::Path, lines: usize) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.lines().count() >= lines {
            return text;
        }
        assert!(Instant::now() < deadline, "{WAIT:?} 内记录文件没有 {lines} 行:{text:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 开着评测语料(决策 0032)的试验台。
async fn rig_corpus(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64, corpus: &str) -> Rig {
    rig_full_extra(engines, choice_wait_ms, 4000, "off", "off", true, &format!("speech_corpus = {corpus:?}\n")).await
}

#[tokio::test]
async fn the_corpus_records_only_what_a_human_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corpus.jsonl");
    let mut rig = rig_corpus(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    // 选择卡还没被人确认:什么也不记。
    assert!(!path.exists());
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1).await.expect("确认应成功");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let written = wait_for_lines(&path, 1).await;
    assert!(written.contains("今天天气很好") && written.contains("今天天空很坏"), "各路原文都在:{written}");
    let row: serde_json::Value = serde_json::from_str(written.lines().next().unwrap()).unwrap();
    assert_eq!(row["chosen"], serde_json::json!(["b"]));
    assert_eq!(row["text"], "今天天空很坏");
    assert_eq!(row["lanes"].as_array().unwrap().len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    rig.finish().await;
}

#[tokio::test]
async fn the_corpus_ignores_an_automatic_pick_and_stays_off_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corpus.jsonl");
    // 开着,但倒计时到点自动选用:不是人的判断,不记。
    let mut with_corpus = rig_corpus(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        150,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut with_corpus.client).await;
    let mut events = subscribe(&mut with_corpus.client, &session).await;
    speak(&mut with_corpus.client, &session).await;
    let _ = events.choice().await;
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!path.exists(), "自动选用不记");
    with_corpus.finish().await;

    // 默认(不写 speech_corpus):人确认了也不记。
    let mut plain = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut plain.client).await;
    let mut events = subscribe(&mut plain.client, &session).await;
    speak(&mut plain.client, &session).await;
    let choice = events.choice().await;
    choose(&mut plain.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("确认应成功");
    assert_eq!(events.final_text().await, "今天天气很好");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!path.exists());
    plain.finish().await;
}

#[tokio::test]
async fn a_human_confirm_is_counted_and_shown_on_the_next_lanes_and_choice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    // 第一次:还没有历史,通道和选择卡都不带记录。人选了 b。
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[]));
    let choice = events.choice().await;
    assert!(choice.record.is_empty());
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("确认应成功");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let written = wait_for_lines(&path, 1).await;
    assert!(
        !written.contains("天气") && !written.contains("天空"),
        "记录里不能有识别出的文字:{written}"
    );

    // 第二次:每个配置的引擎一项,按配置顺序;b 被选中过一次,a 出现过一次没被选中。
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 1, 0), ("b", 1, 1)]));
    let choice = events.choice().await;
    assert_eq!(record_of(&choice.record), rec(&[("a", 1, 0), ("b", 1, 1)]));
    rig.finish().await;
}

#[tokio::test]
async fn the_countdown_auto_select_is_not_counted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        200,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let _ = events.choice().await;
    assert_eq!(events.final_text().await, "会议在三点开始");
    events.ended().await;
    // 后台写入有足够的时间落盘:自动选用不该留下任何记录。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !path.exists() || std::fs::read_to_string(&path).unwrap().trim().is_empty(),
        "自动选用不算人的选择"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_merged_item_counts_every_engine_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
            ("c", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "a 和 b 合并成一项");
    assert_eq!(choice.items[0].engine_ids, vec!["a".to_string(), "b".to_string()]);
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("确认应成功");
    events.final_text().await;
    events.ended().await;
    wait_for_lines(&path, 1).await;

    speak(&mut rig.client, &session).await;
    assert_eq!(
        events.lanes_record().await,
        rec(&[("a", 1, 1), ("b", 1, 1), ("c", 1, 0)])
    );
    rig.finish().await;
}

#[tokio::test]
async fn damaged_lines_and_lines_older_than_ninety_days_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let row = |t: u64, who: &str, agree: bool| {
        format!(
            "{{\"v\":1,\"t\":{t},\"card\":true,\"how\":\"pick\",\"end\":\"commit\",\"engines\":[{{\"who\":\"{who}\",\"card\":true,\"out\":\"final\",\"agree\":{agree}}}]}}"
        )
    };
    let text = [
        "this is not json but says pick".to_string(),
        row(now - 91 * 86_400, "a", true), // 窗口之外
        row(now - 3600, "a", true),
        "{\"v\":1,\"t\":".to_string(), // 写到一半
        row(now - 7200, "b", false),
    ]
    .join("\n");
    std::fs::write(&path, text + "\n").unwrap();
    let mut rig = rig_history(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 1, 1), ("b", 1, 0)]));
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 词表:本地替换和排序(决策 0008)
// ---------------------------------------------------------------------------

/// 建一个词表目录:`terms` 写进 `voice-terms/test.txt`,`hotwords` 写进 `hotwords/test.txt`。
fn vocabulary_dir(tag: &str, terms: &str, hotwords: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinshuo-vocab-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("voice-terms")).unwrap();
    std::fs::create_dir_all(dir.join("hotwords")).unwrap();
    std::fs::write(dir.join("voice-terms/test.txt"), terms).unwrap();
    std::fs::write(dir.join("hotwords/test.txt"), hotwords).unwrap();
    dir
}

async fn vocabulary_rig(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    dir: &std::path::Path,
    correction: bool,
) -> Rig {
    rig_full(engines, 300, 4000, "off", dir.to_str().unwrap(), correction).await
}

#[tokio::test]
async fn vocabulary_replacement_makes_differing_results_agree() {
    let dir = vocabulary_dir("agree", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "我在用 HagiCode 写代码");
    events.ended().await;
    assert!(!events.saw_choice(), "替换之后相同,不应出现选择卡");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn without_the_vocabulary_the_same_results_still_open_a_choice() {
    // 对照:词表关闭时,同样的两路文字不同,要出选择卡。
    let mut rig = rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "我在用 Hegic Code 写代码", "没有词表:保持引擎顺序");
    rig.finish().await;
}

#[tokio::test]
async fn voice_correction_off_leaves_texts_alone() {
    let dir = vocabulary_dir("off", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        false,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items[0].text, "我在用 Hegic Code 写代码");
    assert_eq!(choice.items[1].text, "我在用 HagiCode 写代码");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_result_holding_a_term_is_listed_first_but_not_auto_picked() {
    let dir = vocabulary_dir("order", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我用别的工具写代码"), FakeHealth::Ready),
            ("b", speech("我用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "我用 HagiCode 写代码", "含术语的靠前");
    assert_eq!(choice.items[0].engine_ids, vec!["b"]);
    assert_eq!(
        choice.auto_index, 1,
        "倒计时自动选用的规则不变:第一个配置的引擎(a)所在的项"
    );
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_single_engine_final_is_corrected_but_its_drafts_are_not() {
    let dir = vocabulary_dir("single", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![("only", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready)],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "我在用 HagiCode 写代码");
    events.ended().await;
    for event in &events.seen {
        if let session_event::Event::Draft(draft) = event {
            assert!(
                !draft.text.contains("HagiCode"),
                "草稿保持引擎原样,界面据此显示已校正:{}",
                draft.text.chars().count()
            );
        }
    }
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

/// 读音模糊匹配(决策 0036)打开的词表台:热词 `锁文件`。
async fn fuzzy_rig(engines: Vec<(&str, SpeechConfig, FakeHealth)>, dir: &std::path::Path, fuzzy: bool) -> Rig {
    let extra = if fuzzy { "voice_fuzzy_correction = true\n" } else { "" };
    rig_full_extra(engines, 300, 4000, "off", dir.to_str().unwrap(), true, extra).await
}

#[tokio::test]
async fn fuzzy_correction_waits_for_peers_and_fixes_when_engines_disagree() {
    let dir = vocabulary_dir("fuzzy-disagree", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("这个所文件很大"), FakeHealth::Ready),
            ("b", speech("这个锁文件很大"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "这个锁文件很大");
    events.ended().await;
    assert!(!events.saw_choice(), "a 按读音改成热词之后两路相同,不应出现选择卡");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn fuzzy_correction_leaves_a_window_alone_when_the_engines_agree_on_it() {
    // 两路都写 `压缩文件`:单独看会按读音改成 `压锁文件`,有对照就不改。
    let dir = vocabulary_dir("fuzzy-agree", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("打开压缩文件"), FakeHealth::Ready),
            ("b", speech("打开压缩文件"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "打开压缩文件");
    events.ended().await;
    assert!(!events.saw_choice());
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn fuzzy_correction_is_off_by_default() {
    let dir = vocabulary_dir("fuzzy-off", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("这个所文件很大"), FakeHealth::Ready),
            ("b", speech("这个锁文件很大"), FakeHealth::Ready),
        ],
        &dir,
        false,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "默认不做模糊匹配,两路不同要出选择卡");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

fn hung() -> SpeechConfig {
    SpeechConfig {
        pending_polls: u32::MAX,
        ..speech("永远不会出现")
    }
}

#[tokio::test]
async fn picking_a_lane_that_still_has_only_a_draft_uses_the_draft_at_once() {
    // a 松开后先给很多份草稿才给最终文字;b 一直没有文字。a 有了草稿就点它:立即上屏草稿,不等最终结果。
    let full = "今天天气很好";
    let a = SpeechConfig {
        pending_polls: 0,
        draft_count: 50,
        ..speech(full)
    };
    let mut rig = rig_with(
        vec![("a", a, FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("a 通道有了草稿", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes.lanes.iter().any(|lane| {
                    lane.engine_id == "a"
                        && lane.state == LaneState::Recognizing as i32
                        && !lane.text.is_empty()
                }) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("点 a 应成功");
    let text = events.final_text().await;
    assert!(!text.is_empty() && full.starts_with(&text), "上屏的是 a 此刻的文字,实际 {text:?}");
    events.ended().await;
    assert!(!events.saw_choice(), "点选之后不应再出现选择卡");
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_lane_while_the_key_is_held_is_refused_until_it_has_text() {
    // 按住期间引擎还没有文字:点选被拒绝,这一段照常,松开键仍然成功。
    let mut rig = rig_with(
        vec![
            ("a", speech("甲乙丙"), FakeHealth::Ready),
            ("b", speech("甲乙丁"), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    press_preferring(&mut rig.client, &session, &[])
        .await
        .expect("按下应成功");
    let error = pick_lane(&mut rig.client, &session, "a")
        .await
        .expect_err("按住期间还没有文字");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    release(&mut rig.client, &session).await.expect("松开应成功");
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_ready_lane_after_release_does_not_wait_for_the_others() {
    // a 已有最终文字,b 一直不出结果:点 a 立即上屏,不等 b,也不等倒计时。
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung(), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("a 通道有最终文字", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes
                    .lanes
                    .iter()
                    .any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let started = Instant::now();
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("点 a 应成功");
    assert_eq!(events.final_text().await, "先到的结果");
    events.ended().await;
    assert!(started.elapsed() < Duration::from_secs(5), "不应等落后的通道");
    assert!(!events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn picking_an_empty_or_unknown_lane_is_rejected_and_the_segment_goes_on() {
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung(), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("a 通道有最终文字", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes
                    .lanes
                    .iter()
                    .any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let empty = pick_lane(&mut rig.client, &session, "b")
        .await
        .expect_err("b 还没有文字");
    assert_eq!(empty.code, ClientErrorCode::InvalidRequest as i32);
    let unknown = pick_lane(&mut rig.client, &session, "nobody")
        .await
        .expect_err("没有这一路");
    assert_eq!(unknown.code, ClientErrorCode::InvalidRequest as i32);
    // 被拒绝之后这一段还在:点 a 照样成功。
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("点 a 应成功");
    assert_eq!(events.final_text().await, "先到的结果");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_lane_is_refused_once_the_choice_card_is_open() {
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    let error = pick_lane(&mut rig.client, &session, "a")
        .await
        .expect_err("选择卡已出现,用选择卡选");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("选择卡照常可用");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    rig.finish().await;
}

/// 两个引擎的结果不同、不倒计时的一台:等用户选。
async fn disagreeing_rig() -> Rig {
    rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await
}

#[tokio::test]
async fn reopen_shows_the_previous_comparison_and_confirm_inserts_the_other_text() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("第一次确认");
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("重新打开应成功");
    let again = events.choice().await;
    assert!(again.choice_id > first.choice_id, "重新打开是一次新的选择");
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].text, "今天天气很好");
    assert_eq!(again.items[1].text, "今天天空很坏");
    assert_eq!(again.items[1].engine_ids, vec!["b".to_string()]);
    assert_eq!(again.highlight, 0, "高亮在上次选用的那一项");
    assert_eq!(again.countdown_ms, 0);
    assert_eq!(again.countdown_total_ms, 0, "重新打开没有倒计时");
    assert_eq!(again.differences, first.differences);

    // 旧的 choice_id 已经过期。
    let stale = choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect_err("旧的选择已经结束");
    assert_eq!(stale.code, ClientErrorCode::UnknownSession as i32);

    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Move, 1)
        .await
        .expect("移动高亮");
    let moved = events.choice().await;
    assert_eq!((moved.choice_id, moved.highlight), (again.choice_id, 1));
    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("重新选择");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let done = choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect_err("重新打开的选择已经结束");
    assert_eq!(done.code, ClientErrorCode::UnknownSession as i32);

    // 再打开一次:高亮在最近选用的那一项。
    reopen(&mut rig.client, &session).await.expect("可以反复打开");
    assert_eq!(events.choice().await.highlight, 1);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_without_a_previous_choice_is_refused() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let _events = subscribe(&mut rig.client, &session).await;
    let error = reopen(&mut rig.client, &session).await.expect_err("还没有选择");
    assert_eq!(error.code, ClientErrorCode::NoPreviousChoice as i32);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_needs_the_event_stream() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let error = reopen(&mut rig.client, &session).await.expect_err("没有事件流");
    // 没有事件流时先于"没有上一次选择"之前报它,前端可以据此知道要先开流。
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_ends_the_tap_segment_first_and_cancel_closes_the_card() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("第一次确认");
    events.ended().await;

    // 双击的第一下:按下就开了一段语音,还没松开。
    press_preferring(&mut rig.client, &session, &[]).await.expect("按下");
    let mark = events.seen.len();
    reopen(&mut rig.client, &session).await.expect("进行中的一段让位");
    let again = events.choice().await;
    let order: Vec<&session_event::Event> = events.seen[mark..].iter().collect();
    let ended_at = order
        .iter()
        .position(|event| matches!(event, session_event::Event::SpeechPhase(p) if *p == SpeechPhase::Ended as i32))
        .expect("进行中的一段应先收尾");
    let choice_at = order
        .iter()
        .position(|event| matches!(event, session_event::Event::SpeechChoice(_)))
        .expect("随后是选择卡");
    assert!(ended_at < choice_at, "ENDED 在 SpeechChoice 之前");
    // 这一段让位了:松开不再有语音可松。
    let release_error = release(&mut rig.client, &session).await.expect_err("没有进行中的语音");
    assert_eq!(release_error.code, ClientErrorCode::NotInSpeech as i32);

    // Esc:SpeechCancel 关掉重新打开的选择卡,不上屏。
    cancel(&mut rig.client, &session).await;
    let error = choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect_err("已取消");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    assert!(
        !events.seen[mark..]
            .iter()
            .any(|event| matches!(event, session_event::Event::FinalResult(_))),
        "取消不上屏"
    );
    // 取消没有丢掉保存的选择。
    reopen(&mut rig.client, &session).await.expect("取消后仍能重新打开");
    rig.finish().await;
}

#[tokio::test]
async fn reopen_works_in_a_new_session_after_the_old_one_was_closed() {
    // 前端失去焦点就关会话,下一次按键开新会话:上一次的对比要跨会话留得住。
    let mut rig = disagreeing_rig().await;
    let first_session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &first_session).await;
    speak(&mut rig.client, &first_session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &first_session, first.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("第一次确认第二项");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let closed = bounded(
        "CloseSession",
        rig.client.close_session(CloseSessionRequest {
            session_id: first_session.clone(),
        }),
    )
    .await
    .expect("CloseSession 传输应成功")
    .into_inner();
    assert!(matches!(
        closed.outcome.expect("应有 outcome"),
        close_session_response::Outcome::Result(())
    ));

    let second_session = open(&mut rig.client).await;
    let mut second_events = subscribe(&mut rig.client, &second_session).await;
    reopen(&mut rig.client, &second_session).await.expect("新会话也能重新打开");
    let again = second_events.choice().await;
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].text, "今天天气很好");
    assert_eq!(again.highlight, 1, "高亮在上次选用的那一项");
    choose(&mut rig.client, &second_session, again.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("在新会话里重新选择");
    assert_eq!(second_events.final_text().await, "今天天气很好");
    second_events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn an_engine_that_is_not_running_is_left_out_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // b 以前被选过,但这一段它没有启动:选中率条里不该有它。
    let row = |who: &str, agree: bool| {
        format!(
            "{{\"v\":1,\"t\":{},\"card\":true,\"how\":\"pick\",\"end\":\"commit\",\"engines\":[{{\"who\":\"{who}\",\"card\":true,\"out\":\"final\",\"agree\":{agree}}}]}}",
            now - 3600
        )
    };
    let text = [row("a", true), row("b", true), row("c", false)].join("\n");
    std::fs::write(&path, text + "\n").unwrap();
    let mut rig = rig_history(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Unavailable),
            ("c", speech("丙"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 1, 1), ("c", 1, 0)]));
    rig.finish().await;
}

#[tokio::test]
async fn reopen_lists_every_engines_own_result_even_when_they_agreed() {
    // 三路里 a、b 一致(差一个标点),c 不同:当时合并成两项,重新打开要是一路一项的原始列表。
    let mut rig = rig(
        vec![
            ("a", speech("打开设置页面"), FakeHealth::Ready),
            ("b", speech("打开设置页面。"), FakeHealth::Ready),
            ("c", speech("打开设置点面"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    assert_eq!(first.items.len(), 2, "当时 a 与 b 合并成一项");
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("第一次确认");
    assert_eq!(events.final_text().await, "打开设置页面");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("重新打开");
    let again = events.choice().await;
    let engines: Vec<Vec<String>> = again.items.iter().map(|item| item.engine_ids.clone()).collect();
    assert_eq!(
        engines,
        vec![vec!["a".to_string()], vec!["b".to_string()], vec!["c".to_string()]],
        "一路一项,按引擎顺序,不合并"
    );
    assert_eq!(again.items[1].text, "打开设置页面。");
    assert_eq!(again.highlight, 0, "高亮在当时选用的那一路");
    // 在原始列表里改选 c。
    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 2)
        .await
        .expect("改选 c");
    assert_eq!(events.final_text().await, "打开设置点面");
    events.ended().await;
    reopen(&mut rig.client, &session).await.expect("再打开");
    assert_eq!(events.choice().await.highlight, 2, "高亮在最近选用的那一路");
    rig.finish().await;
}

#[tokio::test]
async fn reopen_works_after_every_engine_agreed_and_no_card_was_shown() {
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "今天天气很好", "一致时直接上屏,没有选择卡");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("一致时也能重新打开");
    let again = events.choice().await;
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].engine_ids, vec!["a".to_string()]);
    assert_eq!(again.items[1].engine_ids, vec!["b".to_string()]);
    assert_eq!(again.differences, 0);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// 进行中的段遇到登记(决策 0035):段开始时用的引擎,在段结束前不变
// ---------------------------------------------------------------------------

/// 自动登记的前端:语音后端是 `dir` 里的套接字,列表由登记表推导,周期重扫每 100 毫秒一次。
async fn discovering_rig(dir: &Path, engines: Vec<(&str, SpeechConfig)>) -> Rig {
    let mut fakes = Vec::new();
    for (id, script) in engines {
        fakes.push(start_discovered(dir, id, script).await);
    }
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\n\
         discover_interval_ms = 100\nspeech_final_timeout_ms = 3000\nspeech_straggler_wait_ms = 4000\n\
         speech_choice_wait_ms = 300\nspeech_history = \"off\"\nvocabulary_dir = \"off\"\nvoice_correction = true\nlexicon_path = \"off\"\n",
        dir.display().to_string()
    );
    start_text(&text, fakes).await
}

/// 在 `dir` 里起一台语音后端(套接字 `<id>.sock`),之后由周期重扫登记。
async fn start_discovered(dir: &Path, id: &str, speech: SpeechConfig) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        speech,
        health: HealthConfig {
            state: FakeHealth::Ready,
            detail: "测试注入".to_string(),
        },
        ..FakeConfig::default()
    };
    let listen = FakeListen::Unix(dir.join(format!("{id}.sock")));
    bounded("启动假后端", start_fake_server(listen, config))
        .await
        .expect("假后端应能启动")
}

/// 等周期重扫跑几轮(间隔 100 毫秒),让新登记的后端连上。
async fn let_scans_run() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[tokio::test]
async fn an_engine_registered_while_the_key_is_held_is_left_out_of_that_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![("a", speech("甲")), ("b", speech("甲"))]).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press_preferring(&mut rig.client, &session, &[]).await.expect("按下应成功");
    // 按住期间登记第三个引擎。
    rig.fakes.push(start_discovered(dir.path(), "c", speech("甲")).await);
    let_scans_run().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(&mut rig.client, &session).await.expect("松开应成功");

    // 这一段只有按下时的两个引擎,段正常结束。
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;

    // 下一次按下用上三个。
    speak(&mut rig.client, &session).await;
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b", "c"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn a_single_engine_segment_stays_on_its_engine_when_another_registers_mid_press() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![("a", speech("甲"))]).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press_preferring(&mut rig.client, &session, &[]).await.expect("按下应成功");
    // 按住期间登记第二个引擎:这一段仍是单引擎,结果来自 a。
    rig.fakes.push(start_discovered(dir.path(), "b", speech("甲")).await);
    let_scans_run().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(&mut rig.client, &session).await.expect("松开应成功");

    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    assert!(!events.saw_choice(), "单引擎段不应出现选择卡");

    // 下一段用两个引擎。
    speak(&mut rig.client, &session).await;
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}


/// 决策事件导出(决策 0049)的语音部分:人确认、倒计时自动选用、各路一致、点通道。
mod export_rpc {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::{
        decision_event::Payload, pull_response, Correction, CorrectionKind, PullRequest, SpeechDecision, SpeechSelection,
    };
    use tokio::net::UnixStream;
    use tower::service_fn;

    async fn rig_export(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64, dir: &Path) -> (Rig, ExportServiceClient<Channel>) {
        let extra = format!("export_listen = \"unix:{}\"\n", dir.join("export.sock").display());
        let rig = rig_full_extra(engines, choice_wait_ms, 4000, "off", "off", true, &extra).await;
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
        (rig, ExportServiceClient::new(channel))
    }

    /// 拉到至少 `count` 条语音决策(语音的事件在选定之后异步进缓冲,但同一个任务里记,通常已经在了)。
    async fn speech_events(export: &mut ExportServiceClient<Channel>, count: usize) -> Vec<SpeechDecision> {
        let deadline = Instant::now() + WAIT;
        loop {
            let response = bounded(
                "Pull",
                export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
            )
            .await
            .expect("传输应成功")
            .into_inner();
            let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("拉取应成功") };
            let found: Vec<SpeechDecision> = result
                .events
                .into_iter()
                .filter_map(|e| match e.payload {
                    Some(Payload::Speech(d)) => Some(d),
                    _ => None,
                })
                .collect();
            if found.len() >= count {
                return found;
            }
            assert!(Instant::now() < deadline, "{WAIT:?} 内没有 {count} 条语音决策,现有 {}", found.len());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn lane_pairs(decision: &SpeechDecision) -> Vec<(&str, &str)> {
        decision.lanes.iter().map(|l| (l.engine_id.as_str(), l.text.as_str())).collect()
    }

    #[tokio::test]
    async fn a_human_confirm_is_recorded_with_all_lanes_and_the_thinking_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1).await.expect("确认应成功");
        assert_eq!(events.final_text().await, "今天天空很坏");

        let decisions = speech_events(&mut export, 1).await;
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::HumanConfirm as i32);
        assert_eq!((d.text.as_str(), d.chosen_engines.as_slice()), ("今天天空很坏", ["b".to_string()].as_slice()));
        assert_eq!(lane_pairs(d), [("a", "今天天气很好"), ("b", "今天天空很坏")]);
        assert!(d.deliberation_ms >= 50, "人看了至少 60 毫秒:{}", d.deliberation_ms);
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_countdown_pick_is_recorded_as_automatic() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            150,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let _ = events.choice().await;
        assert_eq!(events.final_text().await, "今天天气很好");

        let decisions = speech_events(&mut export, 1).await;
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::AutoCountdown as i32, "不是人的判断,标签要区分开:{d:?}");
        assert_eq!(d.chosen_engines, ["a"]);
        assert_eq!(lane_pairs(d).len(), 2);
        rig.finish().await;
    }

    #[tokio::test]
    async fn lanes_that_agree_are_recorded_as_one_automatic_decision() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天气很好"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, "今天天气很好");

        let decisions = speech_events(&mut export, 1).await;
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::AutoAgreed as i32);
        assert_eq!(lane_pairs(d), [("a", "今天天气很好"), ("b", "今天天气很好")]);
        assert_eq!(d.chosen_engines, ["a", "b"]);
        assert_eq!(d.deliberation_ms, 0);
        rig.finish().await;
    }

    #[tokio::test]
    async fn rechoosing_in_a_reopened_card_adds_a_correction_pointing_at_the_original_decision() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let first = events.choice().await;
        choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0).await.expect("第一次确认");
        assert_eq!(events.final_text().await, "今天天气很好");
        events.ended().await;

        reopen(&mut rig.client, &session).await.expect("重新打开");
        let again = events.choice().await;
        // 只移动高亮不是决策,不记事件。
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Move, 1).await.expect("移动");
        let _ = events.choice().await;
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1).await.expect("改选");
        assert_eq!(events.final_text().await, "今天天空很坏");

        let deadline = Instant::now() + WAIT;
        let (original_seq, corrections) = loop {
            let response = bounded(
                "Pull",
                export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
            )
            .await
            .expect("传输应成功")
            .into_inner();
            let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("拉取应成功") };
            let original = result.events.iter().find(|e| matches!(e.payload, Some(Payload::Speech(_)))).map(|e| e.seq);
            let corrections: Vec<Correction> = result
                .events
                .iter()
                .filter_map(|e| match &e.payload {
                    Some(Payload::Correction(c)) => Some(c.clone()),
                    _ => None,
                })
                .collect();
            if let (Some(seq), false) = (original, corrections.is_empty()) {
                break (seq, corrections);
            }
            assert!(Instant::now() < deadline, "{WAIT:?} 内没有更正事件");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(corrections.len(), 1, "{corrections:?}");
        let c = &corrections[0];
        assert_eq!(c.kind, CorrectionKind::Rechosen as i32);
        assert_eq!(c.target_seq, original_seq);
        assert_eq!((c.text.as_str(), c.chosen_engines.as_slice()), ("今天天空很坏", ["b".to_string()].as_slice()));
        rig.finish().await;
    }
}
