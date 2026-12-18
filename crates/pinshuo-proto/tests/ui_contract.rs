//! 界面协议(`pinshuo.ui.v1`)的契约测试。
//!
//! 两部分:
//! 1. 冻结清单检查:`protocol/ui/ui.proto` 里的服务、RPC、消息字段、枚举值必须与下面写死的清单一致。
//!    允许新增;删除、改名、改号、改类型都会失败。已冻结的条目要改,就新建 v2。
//! 2. 进程内往返:起一个假辅助进程,经本机回环 gRPC 的双向流完成 Hello、一个带候选页的 Scene 和
//!    一个隐藏的 Scene,并收到 SceneResult 与鼠标点选请求,断言字段无损。

use std::collections::HashMap;

use pinshuo_proto::client::{CandidatePage, PageDirection, SpeechPhase};
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::ui_service_server::{UiService, UiServiceServer};
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, CandidateCard, CandidatePicked, CardSegment, DisplayState,
    ExitStyle, FrontendHello, FrontendMessage, HelperFeatures, HelperHello, HelperMessage,
    LanePicked, Platform, Scene, SceneResult, SegmentPicked, VoiceOutcome, VoicePanel,
};
use pinshuo_proto::{FILE_DESCRIPTOR_SET, UI_PROTOCOL_VERSION};
use prost::Message;
use prost_types::{
    field_descriptor_proto, DescriptorProto, EnumDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, FileDescriptorSet,
};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tokio_stream::StreamExt;
use tonic::transport::Server;
use tonic::{Request, Response, Status, Streaming};

const PACKAGE: &str = "pinshuo.ui.v1";
const SERVICE: &str = "UiService";

/// (消息名, [(字段名, 字段号, 类型)])。类型写短名;repeated 前缀写在类型里。
const FROZEN_MESSAGES: &[(&str, &[(&str, i32, &str)])] = &[
    (
        "FrontendMessage",
        &[
            ("hello", 1, "FrontendHello"),
            ("scene", 2, "Scene"),
            ("placement", 3, "Placement"),
            ("appearance", 4, "Appearance"),
            ("toolbar", 5, "Toolbar"),
            ("open_settings", 6, "OpenSettings"),
        ],
    ),
    ("FrontendHello", &[("protocol_version", 1, "uint32"), ("frontend_id", 2, "string"), ("platform", 3, "Platform")]),
    (
        "Scene",
        &[("seq", 1, "uint64"), ("card", 2, "CandidateCard"), ("voice", 3, "VoicePanel"), ("notice", 4, "Notice"), ("exit", 5, "ExitStyle")],
    ),
    (
        "CandidateCard",
        &[("preedit", 1, "string"), ("cursor", 2, "uint32"), ("page", 3, "CandidatePage"), ("run_text", 4, "string"), ("picked_in_page", 5, "uint32"), ("segments", 6, "repeated CardSegment")],
    ),
    ("CardSegment", &[("text", 1, "string"), ("resolved", 2, "bool"), ("focused", 3, "bool")]),
    ("SegmentPicked", &[("scene_seq", 1, "uint64"), ("index", 2, "uint32")]),
    ("LanePicked", &[("scene_seq", 1, "uint64"), ("index", 2, "uint32")]),
    (
        "VoicePanel",
        &[("phase", 1, "SpeechPhase"), ("level", 2, "float"), ("draft", 3, "string"), ("outcome", 4, "VoiceOutcome"), ("final_text", 5, "string"), ("record", 8, "repeated EngineRecord")],
    ),
    ("Notice", &[("status", 1, "CapabilityStatus")]),
    ("Rect", &[("x", 1, "float"), ("y", 2, "float"), ("width", 3, "float"), ("height", 4, "float")]),
    ("Toolbar", &[("active", 1, "bool"), ("badge", 2, "string"), ("busy_label", 3, "string")]),
    ("OpenSettings", &[("page", 1, "string")]),
    ("Placement", &[("caret_known", 1, "bool"), ("caret", 2, "Rect"), ("output_name", 3, "string")]),
    (
        "Appearance",
        &[
            ("color_scheme", 1, "ColorScheme"),
            ("font_family", 2, "string"),
            ("font_pixel_size", 3, "uint32"),
            ("reduce_motion", 4, "bool"),
            ("fallback_position", 5, "PanelPosition"),
            ("accent_rgb", 6, "uint32"),
        ],
    ),
    (
        "HelperMessage",
        &[
            ("hello", 1, "HelperHello"),
            ("scene_result", 2, "SceneResult"),
            ("candidate_picked", 3, "CandidatePicked"),
            ("page_requested", 4, "PageRequested"),
            ("cancel_requested", 5, "CancelRequested"),
            ("segment_picked", 7, "SegmentPicked"),
            ("lane_picked", 8, "LanePicked"),
        ],
    ),
    ("HelperHello", &[("protocol_version", 1, "uint32"), ("helper_version", 2, "string"), ("features", 3, "HelperFeatures")]),
    (
        "HelperFeatures",
        &[
            ("overlay", 1, "bool"),
            ("caret_follow", 2, "bool"),
            ("mouse_pick", 3, "bool"),
            ("animation", 4, "bool"),
            ("locates_system_popup", 5, "bool"),
            ("toolbar", 6, "bool"),
            ("settings_panel", 7, "bool"),
            ("segment_pick", 9, "bool"),
        ],
    ),
    ("SceneResult", &[("seq", 1, "uint64"), ("state", 2, "DisplayState"), ("failure", 3, "DisplayFailure")]),
    ("CandidatePicked", &[("scene_seq", 1, "uint64"), ("index_in_page", 2, "uint32"), ("snapshot", 3, "uint64")]),
    ("PageRequested", &[("direction", 1, "PageDirection")]),
];

/// (枚举名, [(值名, 值)])。
const FROZEN_ENUMS: &[(&str, &[(&str, i32)])] = &[
    (
        "Platform",
        &[("PLATFORM_UNSPECIFIED", 0), ("PLATFORM_LINUX_X11", 1), ("PLATFORM_LINUX_WAYLAND", 2), ("PLATFORM_WINDOWS", 3), ("PLATFORM_MACOS", 4)],
    ),
    ("ExitStyle", &[("EXIT_STYLE_UNSPECIFIED", 0), ("EXIT_STYLE_LINGER", 1), ("EXIT_STYLE_IMMEDIATE", 2)]),
    (
        "VoiceOutcome",
        &[("VOICE_OUTCOME_UNSPECIFIED", 0), ("VOICE_OUTCOME_FINAL", 1), ("VOICE_OUTCOME_NO_SPEECH", 2), ("VOICE_OUTCOME_CANCELLED", 3), ("VOICE_OUTCOME_FAILED", 4)],
    ),
    (
        "PanelPosition",
        &[("PANEL_POSITION_UNSPECIFIED", 0), ("PANEL_POSITION_UPPER_MIDDLE", 1), ("PANEL_POSITION_MIDDLE", 2), ("PANEL_POSITION_LOWER_MIDDLE", 3)],
    ),
    ("ColorScheme", &[("COLOR_SCHEME_UNSPECIFIED", 0), ("COLOR_SCHEME_LIGHT", 1), ("COLOR_SCHEME_DARK", 2)]),
    (
        "DisplayState",
        &[("DISPLAY_STATE_UNSPECIFIED", 0), ("DISPLAY_STATE_SHOWN", 1), ("DISPLAY_STATE_HIDDEN", 2), ("DISPLAY_STATE_FAILED", 3)],
    ),
    (
        "DisplayFailure",
        &[
            ("DISPLAY_FAILURE_UNSPECIFIED", 0),
            ("DISPLAY_FAILURE_NO_DISPLAY", 1),
            ("DISPLAY_FAILURE_NO_OVERLAY_SUPPORT", 2),
            ("DISPLAY_FAILURE_RENDER_ERROR", 3),
            ("DISPLAY_FAILURE_UNSUPPORTED_SCENE", 4),
            ("DISPLAY_FAILURE_CARET_UNKNOWN", 5),
        ],
    ),
];

fn ui_file() -> FileDescriptorProto {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("FileDescriptorSet 可以解码");
    set.file
        .into_iter()
        .find(|f| f.package.as_deref() == Some(PACKAGE))
        .expect("描述符中有 pinshuo.ui.v1 文件")
}

fn short(full: &str) -> &str {
    full.rsplit('.').next().unwrap_or(full)
}

fn describe_field(field: &FieldDescriptorProto) -> String {
    let ty = match field.type_name.as_deref() {
        Some(name) => short(name).to_string(),
        None => {
            let t = field_descriptor_proto::Type::try_from(field.r#type.unwrap_or(0)).expect("标量类型已知");
            t.as_str_name().trim_start_matches("TYPE_").to_lowercase()
        }
    };
    if field.label == Some(field_descriptor_proto::Label::Repeated as i32) {
        format!("repeated {ty}")
    } else {
        ty
    }
}

fn messages(file: &FileDescriptorProto) -> HashMap<&str, &DescriptorProto> {
    file.message_type.iter().map(|m| (m.name.as_deref().unwrap_or(""), m)).collect()
}

fn enums(file: &FileDescriptorProto) -> HashMap<&str, &EnumDescriptorProto> {
    file.enum_type.iter().map(|e| (e.name.as_deref().unwrap_or(""), e)).collect()
}

fn assert_no_problems(problems: Vec<String>, what: &str) {
    assert!(problems.is_empty(), "{what} 与冻结清单不一致(删除、改名、改号或改类型都不允许):\n{}", problems.join("\n"));
}

#[test]
fn session_is_a_bidirectional_stream() {
    let file = ui_file();
    let service = file.service.iter().find(|s| s.name.as_deref() == Some(SERVICE)).expect("服务 UiService 存在");
    let m = service.method.iter().find(|m| m.name.as_deref() == Some("Session")).expect("RPC Session 存在");
    assert_eq!(m.input_type.as_deref().map(short), Some("FrontendMessage"));
    assert_eq!(m.output_type.as_deref().map(short), Some("HelperMessage"));
    assert_eq!(m.client_streaming, Some(true), "Session 的请求必须是流");
    assert_eq!(m.server_streaming, Some(true), "Session 的响应必须是流");
}

#[test]
fn message_fields_are_frozen() {
    let file = ui_file();
    let by_name = messages(&file);
    let mut problems = Vec::new();
    for (msg, fields) in FROZEN_MESSAGES {
        let Some(desc) = by_name.get(msg) else {
            problems.push(format!("消息缺失: {msg}"));
            continue;
        };
        for (name, number, ty) in *fields {
            match desc.field.iter().find(|f| f.name.as_deref() == Some(name)) {
                None => problems.push(format!("字段缺失: {msg}.{name}")),
                Some(f) => {
                    if f.number != Some(*number) {
                        problems.push(format!("字段号改变: {msg}.{name} 应为 {number},实际 {:?}", f.number));
                    }
                    let got = describe_field(f);
                    if got != *ty {
                        problems.push(format!("字段类型改变: {msg}.{name} 应为 {ty},实际 {got}"));
                    }
                }
            }
        }
    }
    assert_no_problems(problems, "消息字段");
}

#[test]
fn enum_values_are_frozen_and_zero_is_unspecified() {
    let file = ui_file();
    let by_name = enums(&file);
    let mut problems = Vec::new();
    for (en, values) in FROZEN_ENUMS {
        let Some(desc) = by_name.get(en) else {
            problems.push(format!("枚举缺失: {en}"));
            continue;
        };
        for (name, number) in *values {
            match desc.value.iter().find(|v| v.name.as_deref() == Some(name)) {
                None => problems.push(format!("枚举值缺失: {en}.{name}")),
                Some(v) if v.number != Some(*number) => {
                    problems.push(format!("枚举值改变: {en}.{name} 应为 {number},实际 {:?}", v.number));
                }
                Some(_) => {}
            }
        }
        let zero = desc.value.iter().find(|v| v.number == Some(0)).and_then(|v| v.name.as_deref());
        if !zero.map(|n| n.ends_with("_UNSPECIFIED")).unwrap_or(false) {
            problems.push(format!("{en} 的 0 值必须是 *_UNSPECIFIED,实际 {zero:?}"));
        }
    }
    assert_no_problems(problems, "枚举");
}

// ---------------------------------------------------------------------------
// 进程内往返
// ---------------------------------------------------------------------------

/// 假辅助进程:回 Hello;每个 Scene 回一条 SceneResult(有面板 SHOWN,没有 HIDDEN);
/// 看到带候选页的 Scene 后,额外发一条鼠标点选。
struct FakeHelper;

#[tonic::async_trait]
impl UiService for FakeHelper {
    type SessionStream = ReceiverStream<Result<HelperMessage, Status>>;

    async fn session(&self, request: Request<Streaming<FrontendMessage>>) -> Result<Response<Self::SessionStream>, Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(Ok(msg)) = inbound.next().await {
                match msg.message {
                    Some(frontend_message::Message::Hello(h)) => {
                        assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
                        let hello = HelperHello {
                            protocol_version: UI_PROTOCOL_VERSION,
                            helper_version: "test".into(),
                            features: Some(HelperFeatures { overlay: true, caret_follow: true, mouse_pick: true, animation: true, locates_system_popup: true, toolbar: true, settings_panel: true, tray: true, segment_pick: true }),
                        };
                        let _ = tx.send(Ok(HelperMessage { message: Some(helper_message::Message::Hello(hello)) })).await;
                    }
                    Some(frontend_message::Message::Scene(scene)) => {
                        let shown = scene.card.is_some() || scene.voice.is_some() || scene.notice.is_some();
                        let state = if shown { DisplayState::Shown } else { DisplayState::Hidden };
                        let result = SceneResult { seq: scene.seq, state: state as i32, failure: 0 };
                        let _ = tx.send(Ok(HelperMessage { message: Some(helper_message::Message::SceneResult(result)) })).await;
                        if let Some(page) = scene.card.and_then(|c| c.page) {
                            // 来源信息经界面协议无损到达(决策 0014)。
                            assert_eq!(page.sources.len(), 2);
                            assert_eq!(page.sources[0].engine_ids, ["doubao", "sogou"]);
                            assert_eq!(page.preferred, pinshuo_proto::client::PreferredReason::Anchor as i32);
                            let picked = CandidatePicked { scene_seq: scene.seq, index_in_page: 1, snapshot: page.snapshot };
                            let _ = tx.send(Ok(HelperMessage { message: Some(helper_message::Message::CandidatePicked(picked)) })).await;
                        }
                    }
                    _ => {}
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[tokio::test]
async fn scene_roundtrip_over_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定回环端口");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        Server::builder().add_service(UiServiceServer::new(FakeHelper)).serve_with_incoming(TcpListenerStream::new(listener)).await.unwrap();
    });

    let mut client = UiServiceClient::connect(format!("http://{addr}")).await.expect("连接假辅助进程");
    let (tx, rx) = mpsc::channel::<FrontendMessage>(16);
    let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("打开会话流").into_inner();

    let hello = FrontendHello { protocol_version: UI_PROTOCOL_VERSION, frontend_id: "test".into(), platform: Platform::LinuxWayland as i32 };
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Hello(hello)) }).await.unwrap();
    let first = inbound.next().await.expect("有回话").expect("无错误");
    let Some(helper_message::Message::Hello(h)) = first.message else { panic!("第一条应是 HelperHello") };
    assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
    assert!(h.features.expect("带能力").overlay);

    // 带候选页的 Scene:语音阶段、picked 等可选字段无损。
    let page = CandidatePage {
        snapshot: 7,
        page_index: 0,
        page_count: 2,
        page_size: 5,
        total: 8,
        texts: vec!["你好".into(), "拟好".into()],
        highlight_in_page: 1,
        sources: vec![
            pinshuo_proto::client::CandidateSources { engine_ids: vec!["doubao".into(), "sogou".into()] },
            pinshuo_proto::client::CandidateSources { engine_ids: vec!["sogou".into()] },
        ],
        lanes: vec![pinshuo_proto::client::PinyinLane { engine_id: "doubao".into(), state: pinshuo_proto::client::PinyinLaneState::Active as i32 }],
        preferred: pinshuo_proto::client::PreferredReason::Anchor as i32,
    };
    let card = CandidateCard { preedit: "ni'hao".into(), cursor: 6, page: Some(page), run_text: "今天".into(), picked_in_page: Some(0), segments: vec![] };
    let voice = VoicePanel {
        phase: SpeechPhase::Recognizing as i32,
        level: 0.5,
        draft: "草稿".into(),
        outcome: VoiceOutcome::Unspecified as i32,
        final_text: String::new(),
        lanes: Vec::new(),
        choice: None,
        record: Vec::new(),
    };
    let scene = Scene { seq: 1, card: Some(card), voice: Some(voice), notice: None, exit: ExitStyle::Linger as i32 };
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Scene(scene)) }).await.unwrap();

    let result = inbound.next().await.unwrap().unwrap();
    let Some(helper_message::Message::SceneResult(r)) = result.message else { panic!("应是 SceneResult") };
    assert_eq!((r.seq, r.state), (1, DisplayState::Shown as i32));

    let picked = inbound.next().await.unwrap().unwrap();
    let Some(helper_message::Message::CandidatePicked(p)) = picked.message else { panic!("应是 CandidatePicked") };
    assert_eq!((p.scene_seq, p.index_in_page, p.snapshot), (1, 1, 7));

    // 没有任何面板的 Scene = 隐藏。
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Scene(Scene { seq: 2, exit: ExitStyle::Immediate as i32, ..Default::default() })) })
        .await
        .unwrap();
    let hidden = inbound.next().await.unwrap().unwrap();
    let Some(helper_message::Message::SceneResult(r)) = hidden.message else { panic!("应是 SceneResult") };
    assert_eq!((r.seq, r.state), (2, DisplayState::Hidden as i32));
}

#[test]
fn optional_fields_distinguish_unset_from_default() {
    // proto3 optional:没设置和设置为 0 要能分开(Appearance 只传覆盖项)。
    let a = Appearance { reduce_motion: Some(false), accent_rgb: None, ..Default::default() };
    // 工具栏和设置入口:不是 Scene,字段无损;旧版本(不认识 5、6 号)读到时当未知字段略过,不出错。
    let toolbar = FrontendMessage {
        message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active: true, badge: "EN".into(), busy_label: "识别中".into() })),
    };
    let decoded = FrontendMessage::decode(toolbar.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded, toolbar);
    let open = FrontendMessage { message: Some(frontend_message::Message::OpenSettings(pinshuo_proto::ui::OpenSettings { page: "voice".into() })) };
    assert_eq!(FrontendMessage::decode(open.encode_to_vec().as_slice()).unwrap(), open);
    let caps = HelperFeatures { toolbar: true, settings_panel: true, tray: true, ..Default::default() };
    let decoded = HelperFeatures::decode(caps.encode_to_vec().as_slice()).unwrap();
    assert!(decoded.toolbar && decoded.settings_panel && decoded.tray && !decoded.overlay);

    // 托盘状态:Gateway 连接、能力和后端无损往返;没设置 gateway 就是 UNSPECIFIED(前端还没试过)。
    use pinshuo_proto::client::{BackendStatus, Capability, CapabilityStatus, ServiceState};
    use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
    let overview = FrontendMessage {
        message: Some(frontend_message::Message::Overview(ServiceOverview {
            gateway: GatewayLink::Connected as i32,
            capabilities: vec![CapabilityStatus {
                capability: Capability::Speech as i32,
                state: ServiceState::Degraded as i32,
                usable: true,
                ..Default::default()
            }],
            backends: vec![BackendStatus {
                backend_id: "doubao".into(),
                engine_id: "doubao".into(),
                capabilities: vec![Capability::Pinyin as i32, Capability::Speech as i32],
                connected: true,
                state: ServiceState::Available as i32,
                ..Default::default()
            }],
            detail: String::new(),
            export: Some(pinshuo_proto::client::ExportStatus {
                buffered_events: 3,
                capacity_events: 5000,
                dropped_total: 1,
                collector_active: true,
                ..Default::default()
            }),
        })),
    };
    assert_eq!(FrontendMessage::decode(overview.encode_to_vec().as_slice()).unwrap(), overview);
    assert_eq!(ServiceOverview::default().gateway, GatewayLink::Unspecified as i32);
    assert_eq!(ServiceOverview::default().export, None, "旧的前端不带导出状态");

    let decoded = Appearance::decode(a.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded.reduce_motion, Some(false));
    assert_eq!(decoded.accent_rgb, None);

    let card = CandidateCard { picked_in_page: Some(0), ..Default::default() };
    let decoded = CandidateCard::decode(card.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded.picked_in_page, Some(0));
    assert_eq!(CandidateCard::default().picked_in_page, None);

    // 流式分段输入的分段条:旧卡片没有分段(解码出空),带分段的卡片原样往返。
    assert!(CandidateCard::default().segments.is_empty());
    let card = CandidateCard {
        preedit: "ni hao".into(),
        segments: vec![
            CardSegment { text: "你".into(), resolved: true, focused: false },
            CardSegment { text: "hao".into(), resolved: false, focused: true },
        ],
        ..Default::default()
    };
    let decoded = CandidateCard::decode(card.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded.segments, card.segments);
    let msg = HelperMessage { message: Some(helper_message::Message::SegmentPicked(SegmentPicked { scene_seq: 7, index: 1 })) };
    let decoded = HelperMessage::decode(msg.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded, msg);
    let msg = HelperMessage { message: Some(helper_message::Message::LanePicked(LanePicked { scene_seq: 9, index: 1 })) };
    let decoded = HelperMessage::decode(msg.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded, msg);
    assert!(!HelperFeatures::default().segment_pick);
    let _ = PageDirection::Next;
}
