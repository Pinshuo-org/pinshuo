//! 客户端协议(`pinshuo.client.v1`)的契约测试。
//!
//! 两部分:
//! 1. 冻结清单检查:`protocol/client/client.proto` 里的服务、RPC、消息字段、枚举值,
//!    必须与下面写死的清单一致。允许新增;删除、改名、改号、改类型都会失败。
//!    改动已冻结的条目时,要新建协议版本(v2),不能在 v1 里改。
//! 2. 进程内往返:起一个假 Gateway,经本机回环 gRPC 完成打开会话、一次拼音按键、选词、
//!    一次语音按下和松开,并从事件流收到草稿与最终结果,断言字段无损。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::client_service_server::{ClientService, ClientServiceServer};
use pinshuo_proto::client::{
    close_session_response, open_session_response, pinyin_key_response, pinyin_select_response,
    session_event, speech_press_response, speech_release_response, Capability, CandidatePage,
    CapabilityStatus, ClientError, ClientErrorCode, CloseSessionRequest, CloseSessionResponse,
    GetCapabilitiesRequest, GetCapabilitiesResponse, HostLocation, HostingMode, KeyEvent, Modifiers, OpenSessionRequest,
    OpenSessionResponse, OpenSessionResult, PinyinEvent, PinyinEventsRequest, PinyinKeyRequest, PinyinKeyResponse, PinyinOutcome,
    PinyinPageRequest, PinyinPageResponse, PinyinResetRequest, PinyinResetResponse, PinyinResolveCancelRequest,
    PinyinResolveCancelResponse, PinyinResolveRequest, PinyinResolveResponse, PinyinResult,
    PinyinSelectRequest, PinyinSelectResponse, ServiceState, SessionEvent, SessionEventsRequest,
    SpeechCancelRequest, SpeechCancelResponse, SpeechDraft, SpeechFinal, SpeechPhase,
    SpeechPressRequest, SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse,
    StatusReason, StatusOverview, WatchStatusRequest, BackendStatus,
};
use pinshuo_proto::{CLIENT_PROTOCOL_VERSION, FILE_DESCRIPTOR_SET};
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
use tonic::{Request, Response, Status};

// ---------------------------------------------------------------------------
// 冻结清单。新增条目允许;这里列出的条目不得删除、改名、改号或改类型。
// ---------------------------------------------------------------------------

const PACKAGE: &str = "pinshuo.client.v1";
const SERVICE: &str = "ClientService";

/// (方法名, 请求消息, 响应消息)。SessionEvents 是服务端流,见 FROZEN_SERVER_STREAMING。
const FROZEN_RPCS: &[(&str, &str, &str)] = &[
    ("OpenSession", "OpenSessionRequest", "OpenSessionResponse"),
    ("CloseSession", "CloseSessionRequest", "CloseSessionResponse"),
    ("GetCapabilities", "GetCapabilitiesRequest", "GetCapabilitiesResponse"),
    ("PinyinKey", "PinyinKeyRequest", "PinyinKeyResponse"),
    ("PinyinPage", "PinyinPageRequest", "PinyinPageResponse"),
    ("PinyinSelect", "PinyinSelectRequest", "PinyinSelectResponse"),
    ("PinyinReset", "PinyinResetRequest", "PinyinResetResponse"),
    ("PinyinResolve", "PinyinResolveRequest", "PinyinResolveResponse"),
    ("PinyinResolveCancel", "PinyinResolveCancelRequest", "PinyinResolveCancelResponse"),
    ("SpeechPress", "SpeechPressRequest", "SpeechPressResponse"),
    ("SpeechRelease", "SpeechReleaseRequest", "SpeechReleaseResponse"),
    ("SpeechCancel", "SpeechCancelRequest", "SpeechCancelResponse"),
    ("SpeechReopenChoice", "SpeechReopenChoiceRequest", "SpeechReopenChoiceResponse"),
    ("SessionEvents", "SessionEventsRequest", "SessionEvent"),
];

/// 必须是服务端流的 RPC。
const FROZEN_SERVER_STREAMING: &[&str] = &["SessionEvents"];

const FROZEN_MESSAGES: &[&str] = &[
    "ClientError",
    "CapabilityStatus",
    "StatusOverview",
    "ExportStatus",
    "GetCapabilitiesRequest",
    "GetCapabilitiesResponse",
    "OpenSessionRequest",
    "OpenSessionResult",
    "OpenSessionResponse",
    "CloseSessionRequest",
    "CloseSessionResponse",
    "Modifiers",
    "KeyEvent",
    "CandidatePage",
    "CandidateSources",
    "PinyinLane",
    "PinyinResult",
    "PinyinKeyRequest",
    "PinyinKeyResponse",
    "PinyinPageRequest",
    "PinyinPageResponse",
    "PinyinSelectRequest",
    "PinyinSelectResponse",
    "PinyinResetRequest",
    "PinyinResetResponse",
    "PinyinResolveRequest",
    "PinyinResolveResponse",
    "PinyinResolveCancelRequest",
    "PinyinResolveCancelResponse",
    "PinyinSegmentResolved",
    "SpeechPressRequest",
    "SpeechPressResponse",
    "SpeechReleaseRequest",
    "SpeechReleaseResponse",
    "SpeechCancelRequest",
    "SpeechCancelResponse",
    "SpeechReopenChoiceRequest",
    "SpeechReopenChoiceResponse",
    "SpeechDraft",
    "SpeechFinal",
    "SpeechNoSpeech",
    "SpeechLevel",
    "SessionEventsRequest",
    "SessionEvent",
];

/// (消息, 字段名, 字段号, 类型)。类型为标量名、消息或枚举名;repeated 前缀 "repeated "。
const FROZEN_FIELDS: &[(&str, &str, i32, &str)] = &[
    ("ClientError", "code", 1, "ClientErrorCode"),
    ("ClientError", "message", 2, "string"),
    ("CapabilityStatus", "capability", 1, "Capability"),
    ("CapabilityStatus", "state", 2, "ServiceState"),
    ("CapabilityStatus", "reason", 3, "StatusReason"),
    ("CapabilityStatus", "detail", 4, "string"),
    ("CapabilityStatus", "usable", 5, "bool"),
    ("StatusOverview", "export", 4, "ExportStatus"),
    ("ExportStatus", "buffered_events", 1, "uint32"),
    ("ExportStatus", "capacity_events", 2, "uint32"),
    ("ExportStatus", "buffered_bytes", 3, "uint64"),
    ("ExportStatus", "capacity_bytes", 4, "uint64"),
    ("ExportStatus", "total_events", 5, "uint64"),
    ("ExportStatus", "dropped_total", 6, "uint64"),
    ("ExportStatus", "collector_seen", 7, "bool"),
    ("ExportStatus", "collector_active", 8, "bool"),
    ("GetCapabilitiesResponse", "protocol_version", 1, "uint32"),
    ("GetCapabilitiesResponse", "capabilities", 2, "repeated CapabilityStatus"),
    ("OpenSessionRequest", "frontend_id", 1, "string"),
    ("OpenSessionResult", "session_id", 1, "string"),
    ("OpenSessionResult", "protocol_version", 2, "uint32"),
    ("OpenSessionResponse", "result", 1, "OpenSessionResult"),
    ("OpenSessionResponse", "error", 2, "ClientError"),
    ("CloseSessionRequest", "session_id", 1, "string"),
    ("CloseSessionResponse", "result", 1, "Empty"),
    ("CloseSessionResponse", "error", 2, "ClientError"),
    ("Modifiers", "shift", 1, "bool"),
    ("Modifiers", "control", 2, "bool"),
    ("Modifiers", "alt", 3, "bool"),
    ("Modifiers", "meta", 4, "bool"),
    ("KeyEvent", "virtual_key", 1, "uint32"),
    ("KeyEvent", "modifiers", 2, "Modifiers"),
    ("CandidatePage", "snapshot", 1, "uint64"),
    ("CandidatePage", "page_index", 2, "uint32"),
    ("CandidatePage", "page_count", 3, "uint32"),
    ("CandidatePage", "page_size", 4, "uint32"),
    ("CandidatePage", "total", 5, "uint32"),
    ("CandidatePage", "texts", 6, "repeated string"),
("CandidatePage", "highlight_in_page", 7, "uint32"),
    ("CandidatePage", "sources", 8, "repeated CandidateSources"),
    ("CandidatePage", "lanes", 9, "repeated PinyinLane"),
    ("CandidatePage", "preferred", 10, "PreferredReason"),
    ("CandidateSources", "engine_ids", 1, "repeated string"),
    ("PinyinLane", "engine_id", 1, "string"),
    ("PinyinLane", "state", 2, "PinyinLaneState"),
("PinyinResult", "composition_lost", 6, "bool"),
    ("PinyinResult", "code", 1, "PinyinOutcome"),
    ("PinyinResult", "commit_text", 2, "string"),
    ("PinyinResult", "preedit", 3, "string"),
    ("PinyinResult", "cursor", 4, "uint32"),
    ("PinyinResult", "page", 5, "CandidatePage"),
    ("PinyinKeyRequest", "session_id", 1, "string"),
    ("PinyinKeyRequest", "key", 2, "KeyEvent"),
    ("PinyinKeyResponse", "result", 1, "PinyinResult"),
    ("PinyinKeyResponse", "error", 2, "ClientError"),
    ("PinyinPageRequest", "session_id", 1, "string"),
    ("PinyinPageRequest", "direction", 2, "PageDirection"),
    ("PinyinPageResponse", "page", 1, "CandidatePage"),
    ("PinyinPageResponse", "error", 2, "ClientError"),
    ("PinyinSelectRequest", "session_id", 1, "string"),
    ("PinyinSelectRequest", "index_in_page", 2, "uint32"),
    ("PinyinSelectRequest", "snapshot", 3, "uint64"),
    ("PinyinSelectResponse", "result", 1, "PinyinResult"),
    ("PinyinSelectResponse", "error", 2, "ClientError"),
    ("PinyinResetRequest", "session_id", 1, "string"),
    ("PinyinResetRequest", "retract_last_commit", 2, "bool"),
    ("PinyinResetResponse", "result", 1, "Empty"),
    ("PinyinResetResponse", "error", 2, "ClientError"),
    ("PinyinResolveRequest", "session_id", 1, "string"),
    ("PinyinResolveRequest", "segment_id", 2, "uint64"),
    ("PinyinResolveRequest", "revision", 3, "uint64"),
    ("PinyinResolveRequest", "letters", 4, "string"),
    ("PinyinResolveRequest", "supersedes", 5, "uint64"),
    ("PinyinResolveResponse", "accepted", 1, "Empty"),
    ("PinyinResolveResponse", "error", 2, "ClientError"),
    ("PinyinResolveCancelRequest", "session_id", 1, "string"),
    ("PinyinResolveCancelRequest", "segment_id", 2, "uint64"),
    ("PinyinResolveCancelRequest", "revision", 3, "uint64"),
    ("PinyinResolveCancelResponse", "result", 1, "Empty"),
    ("PinyinResolveCancelResponse", "error", 2, "ClientError"),
    ("PinyinSegmentResolved", "segment_id", 1, "uint64"),
    ("PinyinSegmentResolved", "revision", 2, "uint64"),
    ("PinyinSegmentResolved", "snapshot", 3, "uint64"),
    ("PinyinSegmentResolved", "texts", 4, "repeated string"),
    ("PinyinSegmentResolved", "lanes", 5, "repeated PinyinLane"),
    ("PinyinSegmentResolved", "done", 6, "bool"),
    ("PinyinSegmentResolved", "consumed", 7, "repeated uint32"),
    ("PinyinEvent", "segment_resolved", 5, "PinyinSegmentResolved"),
    ("SpeechPressRequest", "session_id", 1, "string"),
    ("SpeechPressRequest", "speech_engines", 2, "repeated string"),
    ("SpeechPressResponse", "result", 1, "Empty"),
    ("SpeechPressResponse", "error", 2, "ClientError"),
    ("SpeechReleaseRequest", "session_id", 1, "string"),
    ("SpeechReleaseResponse", "result", 1, "Empty"),
    ("SpeechReleaseResponse", "error", 2, "ClientError"),
    ("SpeechCancelRequest", "session_id", 1, "string"),
    ("SpeechCancelResponse", "result", 1, "Empty"),
    ("SpeechCancelResponse", "error", 2, "ClientError"),
    ("SpeechReopenChoiceRequest", "session_id", 1, "string"),
    ("SpeechReopenChoiceResponse", "result", 1, "Empty"),
    ("SpeechReopenChoiceResponse", "error", 2, "ClientError"),
    ("SpeechDraft", "text", 1, "string"),
    ("SpeechFinal", "text", 1, "string"),
    ("SessionEventsRequest", "session_id", 1, "string"),
    ("SessionEvent", "seq", 1, "uint64"),
    ("SessionEvent", "status", 2, "CapabilityStatus"),
    ("SessionEvent", "speech_phase", 3, "SpeechPhase"),
    ("SessionEvent", "draft", 4, "SpeechDraft"),
    ("SessionEvent", "final_result", 5, "SpeechFinal"),
    ("SessionEvent", "no_speech", 6, "SpeechNoSpeech"),
    ("SessionEvent", "speech_error", 7, "ClientError"),
    ("SessionEvent", "speech_level", 9, "SpeechLevel"),
    ("SpeechLevel", "level", 1, "float"),
];

/// (枚举, 值名, 值号)
const FROZEN_ENUM_VALUES: &[(&str, &str, i32)] = &[
    ("ClientErrorCode", "CLIENT_ERROR_CODE_UNSPECIFIED", 0),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_INVALID_REQUEST", 1),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_UNKNOWN_SESSION", 2),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE", 3),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_PINYIN_COMPOSING", 4),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_SPEECH_IN_PROGRESS", 5),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_ENGINE_BUSY", 6),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_NOT_IN_SPEECH", 7),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_STALE_CANDIDATES", 8),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_INVALID_CANDIDATE", 9),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_INTERNAL", 10),
    ("ClientErrorCode", "CLIENT_ERROR_CODE_NO_PREVIOUS_CHOICE", 11),
    ("Capability", "CAPABILITY_UNSPECIFIED", 0),
    ("Capability", "CAPABILITY_PINYIN", 1),
    ("Capability", "CAPABILITY_SPEECH", 2),
    ("ServiceState", "SERVICE_STATE_UNSPECIFIED", 0),
    ("ServiceState", "SERVICE_STATE_AVAILABLE", 1),
    ("ServiceState", "SERVICE_STATE_DEGRADED", 2),
    ("ServiceState", "SERVICE_STATE_UNAVAILABLE", 3),
    ("StatusReason", "STATUS_REASON_UNSPECIFIED", 0),
    ("StatusReason", "STATUS_REASON_NONE", 1),
    ("StatusReason", "STATUS_REASON_STARTING", 2),
    ("StatusReason", "STATUS_REASON_RESTARTING", 3),
    ("StatusReason", "STATUS_REASON_FAILED", 4),
    ("StatusReason", "STATUS_REASON_DEPENDENCY_MISSING", 5),
    ("StatusReason", "STATUS_REASON_SLOW_RESPONSE", 6),
    ("StatusReason", "STATUS_REASON_UNREACHABLE", 7),
    ("StatusReason", "STATUS_REASON_NOT_CONFIGURED", 8),
    ("StatusReason", "STATUS_REASON_OTHER", 9),
    ("PinyinOutcome", "PINYIN_OUTCOME_UNSPECIFIED", 0),
    ("PinyinOutcome", "PINYIN_OUTCOME_UNHANDLED", 1),
    ("PinyinOutcome", "PINYIN_OUTCOME_COMPOSING", 2),
    ("PinyinOutcome", "PINYIN_OUTCOME_CANCELLED", 3),
    ("PinyinOutcome", "PINYIN_OUTCOME_COMMITTED", 4),
    ("PageDirection", "PAGE_DIRECTION_UNSPECIFIED", 0),
    ("PageDirection", "PAGE_DIRECTION_PREVIOUS", 1),
    ("PageDirection", "PAGE_DIRECTION_NEXT", 2),
    ("PinyinLaneState", "PINYIN_LANE_STATE_UNSPECIFIED", 0),
    ("PinyinLaneState", "PINYIN_LANE_STATE_ACTIVE", 1),
    ("PinyinLaneState", "PINYIN_LANE_STATE_DROPPED", 2),
    ("PreferredReason", "PREFERRED_REASON_UNSPECIFIED", 0),
    ("PreferredReason", "PREFERRED_REASON_ANCHOR", 1),
    ("PreferredReason", "PREFERRED_REASON_CONSENSUS", 2),
    ("SpeechPhase", "SPEECH_PHASE_UNSPECIFIED", 0),
    ("SpeechPhase", "SPEECH_PHASE_LISTENING", 1),
    ("SpeechPhase", "SPEECH_PHASE_RECOGNIZING", 2),
    ("SpeechPhase", "SPEECH_PHASE_ENDED", 3),
];

// ---------------------------------------------------------------------------
// 描述符辅助函数
// ---------------------------------------------------------------------------

fn client_file() -> FileDescriptorProto {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("FileDescriptorSet 可以解码");
    set.file
        .into_iter()
        .find(|f| f.package.as_deref() == Some(PACKAGE))
        .expect("描述符中有 pinshuo.client.v1 文件")
}

/// 取类型名的最后一段,例如 ".pinshuo.client.v1.Modifiers" -> "Modifiers"。
fn short(full: &str) -> &str {
    full.rsplit('.').next().unwrap_or(full)
}

fn describe_field(field: &FieldDescriptorProto) -> String {
    let ty = match field.type_name.as_deref() {
        Some(name) => short(name).to_string(),
        None => {
            let t = field_descriptor_proto::Type::try_from(field.r#type.unwrap_or(0))
                .expect("标量类型已知");
            t.as_str_name().trim_start_matches("TYPE_").to_lowercase()
        }
    };
    if field.label == Some(field_descriptor_proto::Label::Repeated as i32) {
        format!("repeated {ty}")
    } else {
        ty
    }
}

fn messages_by_name(file: &FileDescriptorProto) -> std::collections::HashMap<&str, &DescriptorProto> {
    file.message_type
        .iter()
        .map(|m| (m.name.as_deref().unwrap_or(""), m))
        .collect()
}

fn enums_by_name(file: &FileDescriptorProto) -> std::collections::HashMap<&str, &EnumDescriptorProto> {
    file.enum_type
        .iter()
        .map(|e| (e.name.as_deref().unwrap_or(""), e))
        .collect()
}

fn assert_no_problems(problems: Vec<String>, what: &str) {
    assert!(
        problems.is_empty(),
        "{what} 与冻结清单不一致(删除、改名、改号或改类型都不允许):\n{}",
        problems.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 契约检查
// ---------------------------------------------------------------------------

#[test]
fn service_and_rpc_names_are_frozen() {
    let file = client_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("服务 ClientService 存在");

    let mut problems = Vec::new();
    for (method, input, output) in FROZEN_RPCS {
        match service.method.iter().find(|m| m.name.as_deref() == Some(method)) {
            None => problems.push(format!("RPC 缺失: {SERVICE}.{method}")),
            Some(m) => {
                let got_in = m.input_type.as_deref().map(short).unwrap_or("");
                let got_out = m.output_type.as_deref().map(short).unwrap_or("");
                if got_in != *input || got_out != *output {
                    problems.push(format!(
                        "RPC 签名改变: {SERVICE}.{method} 应为 ({input}) -> {output},实际 ({got_in}) -> {got_out}"
                    ));
                }
            }
        }
    }
    assert_no_problems(problems, "服务与 RPC");
}

#[test]
fn session_events_is_a_server_streaming_rpc() {
    let file = client_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("服务 ClientService 存在");
    let mut problems = Vec::new();
    for name in FROZEN_SERVER_STREAMING {
        match service.method.iter().find(|m| m.name.as_deref() == Some(name)) {
            None => problems.push(format!("流式 RPC 缺失: {name}")),
            Some(m) => {
                if m.server_streaming != Some(true) {
                    problems.push(format!("{name} 必须是服务端流(returns stream)"));
                }
                if m.client_streaming == Some(true) {
                    problems.push(format!("{name} 不应是客户端流"));
                }
            }
        }
    }
    assert_no_problems(problems, "流式 RPC");
}

#[test]
fn package_name_is_pinshuo_client_v1() {
    assert_eq!(client_file().package.as_deref(), Some(PACKAGE));
}

#[test]
fn protocol_version_is_one() {
    assert_eq!(CLIENT_PROTOCOL_VERSION, 1, "客户端协议 v1 的版本号固定为 1");
}

#[test]
fn frozen_messages_are_kept() {
    let file = client_file();
    let messages = messages_by_name(&file);
    let mut problems: Vec<String> = FROZEN_MESSAGES
        .iter()
        .filter(|name| !messages.contains_key(*name))
        .map(|name| format!("消息缺失或改名: {name}"))
        .collect();

    for (msg, field, number, ty) in FROZEN_FIELDS {
        let Some(message) = messages.get(msg) else {
            problems.push(format!("消息缺失: {msg}"));
            continue;
        };
        match message.field.iter().find(|f| f.name.as_deref() == Some(field)) {
            None => problems.push(format!("字段缺失或改名: {msg}.{field}")),
            Some(f) => {
                if f.number != Some(*number) {
                    problems.push(format!(
                        "字段号改变: {msg}.{field} 应为 {number},实际 {:?}",
                        f.number
                    ));
                }
                let actual = describe_field(f);
                if actual != *ty {
                    problems.push(format!("字段类型改变: {msg}.{field} 应为 {ty},实际 {actual}"));
                }
            }
        }
    }
    assert_no_problems(problems, "消息与字段");
}

#[test]
fn frozen_enum_values_are_kept() {
    let file = client_file();
    let enums = enums_by_name(&file);
    let mut problems = Vec::new();
    for (enum_name, value, number) in FROZEN_ENUM_VALUES {
        let Some(e) = enums.get(enum_name) else {
            problems.push(format!("枚举缺失: {enum_name}"));
            continue;
        };
        match e.value.iter().find(|v| v.name.as_deref() == Some(value)) {
            None => problems.push(format!("枚举值缺失或改名: {enum_name}.{value}")),
            Some(v) if v.number != Some(*number) => problems.push(format!(
                "枚举值号改变: {enum_name}.{value} 应为 {number},实际 {:?}",
                v.number
            )),
            Some(_) => {}
        }
    }
    assert_no_problems(problems, "枚举");
}

#[test]
fn every_enum_zero_value_is_unspecified() {
    let file = client_file();
    let mut problems = Vec::new();
    for e in &file.enum_type {
        let name = e.name.as_deref().unwrap_or("?");
        match e.value.iter().find(|v| v.number == Some(0)) {
            None => problems.push(format!("枚举 {name} 没有 0 值")),
            Some(v) => {
                let value = v.name.as_deref().unwrap_or("");
                if !value.ends_with("_UNSPECIFIED") {
                    problems.push(format!("枚举 {name} 的 0 值是 {value},应为 *_UNSPECIFIED"));
                }
            }
        }
    }
    assert!(!file.enum_type.is_empty(), "协议里应有枚举");
    assert!(problems.is_empty(), "0 值约定被破坏:\n{}", problems.join("\n"));
}

#[test]
fn no_field_number_is_duplicated_within_a_message() {
    let file = client_file();
    let mut problems = Vec::new();
    for m in &file.message_type {
        let name = m.name.as_deref().unwrap_or("?");
        let mut seen = HashSet::new();
        for f in &m.field {
            let number = f.number.unwrap_or(0);
            if !seen.insert(number) {
                problems.push(format!("消息 {name} 的字段号 {number} 重复"));
            }
            // 19000 到 19999 为 protobuf 实现保留。
            if (19000..=19999).contains(&number) || number < 1 {
                problems.push(format!("消息 {name} 的字段号 {number} 不可用"));
            }
        }
    }
    assert!(problems.is_empty(), "字段号问题:\n{}", problems.join("\n"));
}

#[test]
fn capability_and_state_enums_cover_pinyin_and_speech() {
    let file = client_file();
    let enums = enums_by_name(&file);

    let capability: HashSet<&str> = enums
        .get("Capability")
        .expect("枚举 Capability 存在")
        .value
        .iter()
        .filter_map(|v| v.name.as_deref())
        .collect();
    assert!(capability.contains("CAPABILITY_PINYIN"), "能力枚举必须包含 PINYIN");
    assert!(capability.contains("CAPABILITY_SPEECH"), "能力枚举必须包含 SPEECH");

    // 状态按能力分开报告:每种能力各有一条 CapabilityStatus,状态枚举要有可用、降级、不可用三档。
    let states: HashSet<&str> = enums
        .get("ServiceState")
        .expect("枚举 ServiceState 存在")
        .value
        .iter()
        .filter_map(|v| v.name.as_deref())
        .collect();
    for want in ["SERVICE_STATE_AVAILABLE", "SERVICE_STATE_DEGRADED", "SERVICE_STATE_UNAVAILABLE"] {
        assert!(states.contains(want), "状态枚举必须包含 {want}");
    }
}

// ---------------------------------------------------------------------------
// 进程内 gRPC 往返:假 Gateway
// ---------------------------------------------------------------------------

/// 假 Gateway 的候选页内容(每页 5 个)。页大小由 Gateway 决定,这里固定为 5 并回显。
const FAKE_PAGE: [&str; 5] = ["你", "尼", "拟", "泥", "逆"];

#[derive(Default)]
struct CallLog {
    /// 每次调用记一条,例如 "key:sess-1"。只含会话标识和动作,不含输入内容。
    calls: Mutex<Vec<String>>,
    /// 收到的按键请求原样保存,用于断言字段无损。
    pinyin_keys: Mutex<Vec<PinyinKeyRequest>>,
}

struct FakeGateway {
    log: Arc<CallLog>,
    /// 当前事件流的发送端。SessionEvents 时创建,之后语音调用往里推事件。
    events: Mutex<Option<mpsc::Sender<Result<SessionEvent, Status>>>>,
    /// 同一流内的事件序号。
    seq: AtomicU64,
}

impl FakeGateway {
    fn new(log: Arc<CallLog>) -> Self {
        Self {
            log,
            events: Mutex::new(None),
            seq: AtomicU64::new(0),
        }
    }

    fn record(&self, entry: String) {
        self.log.calls.lock().unwrap().push(entry);
    }

    /// 推一个事件到当前流,seq 从 1 递增。
    async fn push(&self, event: session_event::Event) -> Result<(), Status> {
        let tx = self
            .events
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| Status::failed_precondition("尚未订阅事件流"))?;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        tx.send(Ok(SessionEvent {
            seq,
            event: Some(event),
        }))
        .await
        .map_err(|_| Status::internal("事件流已关闭"))
    }
}

fn error(code: ClientErrorCode, message: &str) -> ClientError {
    ClientError {
        code: code as i32,
        message: message.to_string(),
    }
}

fn status_of(capability: Capability, state: ServiceState, reason: StatusReason, detail: &str) -> CapabilityStatus {
    CapabilityStatus {
        capability: capability as i32,
        state: state as i32,
        reason: reason as i32,
        detail: detail.to_string(),
        usable: matches!(state, ServiceState::Available | ServiceState::Degraded),
    }
}

fn fake_backend() -> BackendStatus {
    BackendStatus {
        backend_id: "doubao".to_string(),
        engine_id: "doubao".to_string(),
        capabilities: vec![Capability::Pinyin as i32, Capability::Speech as i32],
        connected: true,
        state: ServiceState::Available as i32,
        reason: StatusReason::None as i32,
        detail: String::new(),
        hosting: HostingMode::Container as i32,
        location: HostLocation::Local as i32,
        resources: None,
        traffic: None,
    }
}

#[tonic::async_trait]
impl ClientService for FakeGateway {
    type SessionEventsStream = ReceiverStream<Result<SessionEvent, Status>>;
    type PinyinEventsStream = ReceiverStream<Result<PinyinEvent, Status>>;
    type WatchStatusStream = ReceiverStream<Result<StatusOverview, Status>>;

    async fn open_session(
        &self,
        request: Request<OpenSessionRequest>,
    ) -> Result<Response<OpenSessionResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("open:{}", req.frontend_id));
        if req.frontend_id.is_empty() {
            return Ok(Response::new(OpenSessionResponse {
                outcome: Some(open_session_response::Outcome::Error(error(
                    ClientErrorCode::InvalidRequest,
                    "缺少前端标识",
                ))),
            }));
        }
        Ok(Response::new(OpenSessionResponse {
            outcome: Some(open_session_response::Outcome::Result(OpenSessionResult {
                session_id: "sess-1".to_string(),
                protocol_version: CLIENT_PROTOCOL_VERSION,
            })),
        }))
    }

    async fn close_session(
        &self,
        request: Request<CloseSessionRequest>,
    ) -> Result<Response<CloseSessionResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("close:{}", req.session_id));
        Ok(Response::new(CloseSessionResponse {
            outcome: Some(close_session_response::Outcome::Result(Default::default())),
        }))
    }

    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        Ok(Response::new(GetCapabilitiesResponse {
            protocol_version: CLIENT_PROTOCOL_VERSION,
            capabilities: vec![
                status_of(Capability::Pinyin, ServiceState::Available, StatusReason::None, ""),
                status_of(
                    Capability::Speech,
                    ServiceState::Degraded,
                    StatusReason::SlowResponse,
                    "响应变慢",
                ),
            ],
            backends: vec![fake_backend()],
        }))
    }

    async fn watch_status(
        &self,
        _request: Request<WatchStatusRequest>,
    ) -> Result<Response<Self::WatchStatusStream>, Status> {
        let (tx, rx) = mpsc::channel(4);
        tx.send(Ok(StatusOverview {
            protocol_version: CLIENT_PROTOCOL_VERSION,
            capabilities: vec![status_of(Capability::Pinyin, ServiceState::Available, StatusReason::None, "")],
            backends: vec![fake_backend()],
            export: None,
        }))
        .await
        .map_err(|_| Status::internal("通道已关闭"))?;
        // 发送端随后丢弃:流在一条状态之后结束。
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("key:{}", req.session_id));
        self.log.pinyin_keys.lock().unwrap().push(req.clone());

        // 约定的会话标识,用来触发"拼音不可用"的错误分支:前端应交还按键,会话保持有效。
        if req.session_id == "sess-down" {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(error(
                    ClientErrorCode::CapabilityUnavailable,
                    "拼音后端不可用",
                ))),
            }));
        }
        let Some(key) = req.key.as_ref() else {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(error(
                    ClientErrorCode::InvalidRequest,
                    "缺少按键",
                ))),
            }));
        };
        let letter = char::from_u32(key.virtual_key)
            .unwrap_or('?')
            .to_ascii_lowercase()
            .to_string();
        Ok(Response::new(PinyinKeyResponse {
            outcome: Some(pinyin_key_response::Outcome::Result(PinyinResult {
                code: PinyinOutcome::Composing as i32,
                commit_text: String::new(),
                preedit: letter,
                cursor: 1,
                page: Some(CandidatePage {
                    snapshot: 3,
                    page_index: 0,
                    page_count: 2,
                    page_size: 5,
                    total: 7,
                    texts: FAKE_PAGE.iter().map(|s| s.to_string()).collect(),
                    highlight_in_page: 0,
                    sources: FAKE_PAGE
                        .iter()
                        .map(|_| pinshuo_proto::client::CandidateSources { engine_ids: vec!["a".into(), "b".into()] })
                        .collect(),
                    lanes: vec![
                        pinshuo_proto::client::PinyinLane { engine_id: "a".into(), state: pinshuo_proto::client::PinyinLaneState::Active as i32 },
                        pinshuo_proto::client::PinyinLane { engine_id: "b".into(), state: pinshuo_proto::client::PinyinLaneState::Dropped as i32 },
                    ],
                    preferred: pinshuo_proto::client::PreferredReason::Consensus as i32,
                }),
                composition_lost: false,
            })),
        }))
    }

    async fn pinyin_page(
        &self,
        _request: Request<PinyinPageRequest>,
    ) -> Result<Response<PinyinPageResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinPage"))
    }

    async fn pinyin_select(
        &self,
        request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("select:{}:{}", req.session_id, req.index_in_page));
        // 快照不一致时返回过期错误;0 表示不校验。
        if req.snapshot != 0 && req.snapshot != 3 {
            return Ok(Response::new(PinyinSelectResponse {
                outcome: Some(pinyin_select_response::Outcome::Error(error(
                    ClientErrorCode::StaleCandidates,
                    "候选已变化",
                ))),
            }));
        }
        let Some(text) = FAKE_PAGE.get(req.index_in_page as usize) else {
            return Ok(Response::new(PinyinSelectResponse {
                outcome: Some(pinyin_select_response::Outcome::Error(error(
                    ClientErrorCode::InvalidCandidate,
                    "选词下标超出当前页",
                ))),
            }));
        };
        Ok(Response::new(PinyinSelectResponse {
            outcome: Some(pinyin_select_response::Outcome::Result(PinyinResult {
                code: PinyinOutcome::Committed as i32,
                commit_text: text.to_string(),
                preedit: String::new(),
                cursor: 0,
                page: None,
                composition_lost: false,
            })),
        }))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinReset"))
    }

    async fn pinyin_resolve(
        &self,
        _request: Request<PinyinResolveRequest>,
    ) -> Result<Response<PinyinResolveResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinResolve"))
    }

    async fn pinyin_resolve_cancel(
        &self,
        _request: Request<PinyinResolveCancelRequest>,
    ) -> Result<Response<PinyinResolveCancelResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinResolveCancel"))
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("press:{}", req.session_id));
        self.push(session_event::Event::SpeechPhase(SpeechPhase::Listening as i32))
            .await?;
        Ok(Response::new(SpeechPressResponse {
            outcome: Some(speech_press_response::Outcome::Result(Default::default())),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("release:{}", req.session_id));
        // 松开后依次推送:识别中、草稿、最终结果。
        self.push(session_event::Event::SpeechPhase(SpeechPhase::Recognizing as i32))
            .await?;
        self.push(session_event::Event::Draft(SpeechDraft {
            text: "你好".to_string(),
        }))
        .await?;
        self.push(session_event::Event::FinalResult(SpeechFinal {
            text: "你好世界。".to_string(),
        }))
        .await?;
        Ok(Response::new(SpeechReleaseResponse {
            outcome: Some(speech_release_response::Outcome::Result(Default::default())),
        }))
    }

    async fn speech_choose(
        &self,
        request: Request<pinshuo_proto::client::SpeechChooseRequest>,
    ) -> Result<Response<pinshuo_proto::client::SpeechChooseResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("choose:{}", req.session_id));
        Ok(Response::new(pinshuo_proto::client::SpeechChooseResponse {
            outcome: Some(pinshuo_proto::client::speech_choose_response::Outcome::Result(Default::default())),
        }))
    }

    async fn speech_reopen_choice(
        &self,
        request: Request<pinshuo_proto::client::SpeechReopenChoiceRequest>,
    ) -> Result<Response<pinshuo_proto::client::SpeechReopenChoiceResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("reopen:{}", req.session_id));
        Ok(Response::new(pinshuo_proto::client::SpeechReopenChoiceResponse {
            outcome: Some(pinshuo_proto::client::speech_reopen_choice_response::Outcome::Result(Default::default())),
        }))
    }

    async fn speech_cancel(
        &self,
        request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("cancel:{}", req.session_id));
        Ok(Response::new(SpeechCancelResponse {
            outcome: Some(pinshuo_proto::client::speech_cancel_response::Outcome::Result(
                Default::default(),
            )),
        }))
    }

    async fn pinyin_events(
        &self,
        _request: Request<PinyinEventsRequest>,
    ) -> Result<Response<Self::PinyinEventsStream>, Status> {
        Err(Status::unimplemented("PinyinEvents"))
    }

    async fn session_events(
        &self,
        request: Request<SessionEventsRequest>,
    ) -> Result<Response<Self::SessionEventsStream>, Status> {
        let req = request.into_inner();
        self.record(format!("events:{}", req.session_id));
        let (tx, rx) = mpsc::channel(16);
        *self.events.lock().unwrap() = Some(tx);
        // 开流时先推一次全部能力的状态:拼音可用,语音降级。
        self.push(session_event::Event::Status(status_of(
            Capability::Pinyin,
            ServiceState::Available,
            StatusReason::None,
            "",
        )))
        .await?;
        self.push(session_event::Event::Status(status_of(
            Capability::Speech,
            ServiceState::Degraded,
            StatusReason::SlowResponse,
            "响应变慢",
        )))
        .await?;
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[tokio::test]
async fn loopback_grpc_round_trip_keeps_fields() {
    let log = Arc::new(CallLog::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定回环端口");
    let addr = listener.local_addr().expect("本地地址");
    let server = tokio::spawn(
        Server::builder()
            .add_service(ClientServiceServer::new(FakeGateway::new(log.clone())))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );

    let mut client = ClientServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("连接假 Gateway");

    // 打开会话:前端标识经请求回到 Gateway,会话 ID 和协议版本经响应回到前端。
    let opened = client
        .open_session(OpenSessionRequest {
            frontend_id: "fcitx5".to_string(),
        })
        .await
        .expect("OpenSession")
        .into_inner();
    let session = match opened.outcome {
        Some(open_session_response::Outcome::Result(r)) => r,
        other => panic!("期望打开会话成功,实际 {other:?}"),
    };
    assert_eq!(session.session_id, "sess-1");
    assert_eq!(session.protocol_version, CLIENT_PROTOCOL_VERSION);

    // 能力查询:拼音可用,语音降级(仍可用),按能力分开报告。
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    assert_eq!(caps.protocol_version, CLIENT_PROTOCOL_VERSION);
    assert_eq!(caps.capabilities.len(), 2, "每种能力一条状态");
    assert_eq!(caps.capabilities[0].capability, Capability::Pinyin as i32);
    assert_eq!(caps.capabilities[0].state, ServiceState::Available as i32);
    assert_eq!(caps.capabilities[1].capability, Capability::Speech as i32);
    assert_eq!(caps.capabilities[1].state, ServiceState::Degraded as i32);
    // 后端状态(新增字段):每个登记的后端一条,声明的能力无损。
    assert_eq!(caps.backends, vec![fake_backend()]);

    // 状态监视不需要会话:流里是完整的能力和后端状态,之后流结束(服务端关掉了通道)。
    let mut watch = client.watch_status(WatchStatusRequest {}).await.expect("WatchStatus").into_inner();
    let overview = watch.message().await.expect("读状态").expect("至少一条状态");
    assert_eq!(overview.protocol_version, CLIENT_PROTOCOL_VERSION);
    assert_eq!(overview.capabilities.len(), 1);
    assert_eq!(overview.backends, vec![fake_backend()]);
    assert!(watch.message().await.expect("流正常结束").is_none());

    // 订阅事件流:开流时先收到能力状态的全量推送。之后的语音事件都经它到达。
    let mut events = client
        .session_events(SessionEventsRequest {
            session_id: session.session_id.clone(),
        })
        .await
        .expect("SessionEvents")
        .into_inner();

    // 一次拼音按键:请求的修饰键、虚拟键和响应的候选页字段无损。
    let sent = PinyinKeyRequest {
        session_id: session.session_id.clone(),
        key: Some(KeyEvent {
            virtual_key: 0x4E, // 'N'
            modifiers: Some(Modifiers {
                shift: true,
                control: false,
                alt: false,
                meta: true,
            }),
        }),
        ..Default::default()
    };
    let reply = client
        .pinyin_key(sent.clone())
        .await
        .expect("PinyinKey")
        .into_inner();
    let result = match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(r)) => r,
        other => panic!("期望拼音结果,实际 {other:?}"),
    };
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    assert_eq!(result.preedit, "n");
    assert_eq!(result.cursor, 1);
    assert!(result.commit_text.is_empty(), "组词中不带上屏文字");
    let page = result.page.expect("仍有候选时必须带 page");
    assert_eq!(page.snapshot, 3);
    assert_eq!(page.page_index, 0);
    assert_eq!(page.page_count, 2);
    assert_eq!(page.page_size, 5, "页大小由 Gateway 决定并回显");
    assert_eq!(page.total, 7);
    assert_eq!(
        page.texts,
        FAKE_PAGE.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        "候选文字原样到达"
    );
    assert_eq!(page.sources.len(), page.texts.len(), "来源信息与候选一一对应");
    assert_eq!(page.sources[0].engine_ids, ["a", "b"]);
    assert_eq!(page.lanes.len(), 2);
    assert_eq!(page.lanes[1].state, pinshuo_proto::client::PinyinLaneState::Dropped as i32);
    assert_eq!(page.preferred, pinshuo_proto::client::PreferredReason::Consensus as i32);
    assert_eq!(
        log.pinyin_keys.lock().unwrap().as_slice(),
        std::slice::from_ref(&sent),
        "Gateway 收到的按键请求与发出的一致"
    );

    // 选词:页内下标 1 经请求到达,上屏文字经响应回到前端。
    let picked = client
        .pinyin_select(PinyinSelectRequest {
            session_id: session.session_id.clone(),
            index_in_page: 1,
            snapshot: 3,
        })
        .await
        .expect("PinyinSelect")
        .into_inner();
    match picked.outcome {
        Some(pinyin_select_response::Outcome::Result(r)) => {
            assert_eq!(r.code, PinyinOutcome::Committed as i32);
            assert_eq!(r.commit_text, "尼", "下标 1 对应当前页第二个候选");
            assert!(r.preedit.is_empty(), "上屏后预编辑为空");
        }
        other => panic!("期望选词结果,实际 {other:?}"),
    }

    // 后端不可用:返回能力不可用的错误分支,而不是中断会话。
    let down = client
        .pinyin_key(PinyinKeyRequest {
            session_id: "sess-down".to_string(),
            key: Some(KeyEvent {
                virtual_key: 0x41,
                modifiers: None,
            }),
            ..Default::default()
        })
        .await
        .expect("PinyinKey 后端不可用")
        .into_inner();
    match down.outcome {
        Some(pinyin_key_response::Outcome::Error(e)) => {
            assert_eq!(e.code, ClientErrorCode::CapabilityUnavailable as i32);
            assert!(!e.message.is_empty());
        }
        other => panic!("期望能力不可用错误,实际 {other:?}"),
    }

    // 一次语音按下和松开:两次调用都返回结果分支。
    let press = client
        .speech_press(SpeechPressRequest {
            session_id: session.session_id.clone(),
            speech_engines: Vec::new(),
        })
        .await
        .expect("SpeechPress")
        .into_inner();
    assert!(
        matches!(press.outcome, Some(speech_press_response::Outcome::Result(_))),
        "按下成功应返回结果分支"
    );
    let release = client
        .speech_release(SpeechReleaseRequest {
            session_id: session.session_id.clone(),
        })
        .await
        .expect("SpeechRelease")
        .into_inner();
    assert!(
        matches!(release.outcome, Some(speech_release_response::Outcome::Result(_))),
        "松开成功应返回结果分支"
    );

    // 事件流:按顺序收到状态全量、录音中、识别中、草稿、最终结果。seq 从 1 连续递增。
    let mut received: Vec<SessionEvent> = Vec::new();
    for _ in 0..6 {
        let event = events
            .next()
            .await
            .expect("事件流未结束")
            .expect("事件没有错误");
        received.push(event);
    }
    let seqs: Vec<u64> = received.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6], "事件序号连续递增");

    match received[0].event.as_ref() {
        Some(session_event::Event::Status(s)) => {
            assert_eq!(s.capability, Capability::Pinyin as i32);
            assert_eq!(s.state, ServiceState::Available as i32);
            assert!(s.usable, "可用时 usable 为真");
        }
        other => panic!("第 1 个事件应为拼音状态,实际 {other:?}"),
    }
    match received[1].event.as_ref() {
        Some(session_event::Event::Status(s)) => {
            assert_eq!(s.capability, Capability::Speech as i32, "状态按能力分开报告");
            assert_eq!(s.state, ServiceState::Degraded as i32);
            assert_eq!(s.reason, StatusReason::SlowResponse as i32);
            assert_eq!(s.detail, "响应变慢");
            assert!(s.usable, "降级仍可用");
        }
        other => panic!("第 2 个事件应为语音状态,实际 {other:?}"),
    }
    assert!(
        matches!(
            received[2].event,
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Listening as i32
        ),
        "第 3 个事件应为录音中"
    );
    assert!(
        matches!(
            received[3].event,
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Recognizing as i32
        ),
        "第 4 个事件应为识别中"
    );
    match received[4].event.as_ref() {
        Some(session_event::Event::Draft(d)) => assert_eq!(d.text, "你好", "草稿文字无损"),
        other => panic!("第 5 个事件应为草稿,实际 {other:?}"),
    }
    match received[5].event.as_ref() {
        Some(session_event::Event::FinalResult(f)) => {
            assert_eq!(f.text, "你好世界。", "最终文字无损(含中文标点)")
        }
        other => panic!("第 6 个事件应为最终结果,实际 {other:?}"),
    }

    // 调用顺序和会话标识无损:整段交互按发出的顺序到达 Gateway。
    assert_eq!(
        log.calls.lock().unwrap().as_slice(),
        [
            "open:fcitx5",
            "events:sess-1",
            "key:sess-1",
            "select:sess-1:1",
            "key:sess-down",
            "press:sess-1",
            "release:sess-1",
        ],
        "Gateway 收到的调用顺序与会话标识无损"
    );

    server.abort();
}
