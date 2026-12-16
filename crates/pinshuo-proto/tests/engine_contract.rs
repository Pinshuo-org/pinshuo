//! 引擎协议(`pinshuo.engine.v1`)的契约测试。
//!
//! 两部分:
//! 1. 冻结清单检查:`protocol/engine/engine.proto` 里的服务、RPC、消息字段、枚举值,
//!    必须与下面写死的清单一致。允许新增;删除、改名、改号、改类型都会失败。
//!    改动已冻结的条目时,要新建协议版本(v2),不能在 v1 里改。
//! 2. 进程内往返:起一个假服务,经本机回环 gRPC 调能力声明、一次拼音按键、
//!    一次语音按下和松开,断言请求和响应的字段无损。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    pinyin_key_response, speech_poll_response, speech_poll_result, speech_press_response,
    CandidateList, EngineError, ErrorCode, GetCapabilitiesRequest,
    GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, KeyEvent, Modifiers,
    PinyinCode, PinyinKeyRequest, PinyinKeyResponse, PinyinResetRequest, PinyinResetResponse,
    PinyinResult, PinyinSelectRequest, PinyinSelectResponse, SpeechAckRequest,
    SpeechAckResponse, SpeechCancelRequest, SpeechCancelResponse, SpeechDraft,
    SpeechLevelRequest, SpeechLevelResponse, SpeechLevelResult, SpeechPollRequest, SpeechPollResponse, SpeechPollResult, SpeechPressRequest,
    SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse,
};
use pinshuo_proto::{feature, label, Capability, ENGINE_PROTOCOL_MAJOR, ENGINE_PROTOCOL_MINOR, FILE_DESCRIPTOR_SET};
use prost::Message;
use prost_types::{
    field_descriptor_proto, DescriptorProto, EnumDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, FileDescriptorSet,
};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

// ---------------------------------------------------------------------------
// 冻结清单。新增条目允许;这里列出的条目不得删除、改名、改号或改类型。
// ---------------------------------------------------------------------------

const PACKAGE: &str = "pinshuo.engine.v1";
const SERVICE: &str = "EngineService";

/// (方法名, 请求消息, 响应消息)
const FROZEN_RPCS: &[(&str, &str, &str)] = &[
    ("GetCapabilities", "GetCapabilitiesRequest", "GetCapabilitiesResponse"),
    ("GetHealth", "GetHealthRequest", "GetHealthResponse"),
    ("PinyinKey", "PinyinKeyRequest", "PinyinKeyResponse"),
    ("PinyinSelect", "PinyinSelectRequest", "PinyinSelectResponse"),
    ("PinyinReset", "PinyinResetRequest", "PinyinResetResponse"),
    ("SpeechPress", "SpeechPressRequest", "SpeechPressResponse"),
    ("SpeechRelease", "SpeechReleaseRequest", "SpeechReleaseResponse"),
    ("SpeechPoll", "SpeechPollRequest", "SpeechPollResponse"),
    ("SpeechAck", "SpeechAckRequest", "SpeechAckResponse"),
    ("SpeechCancel", "SpeechCancelRequest", "SpeechCancelResponse"),
    ("SpeechLevel", "SpeechLevelRequest", "SpeechLevelResponse"),
    ("SetVocabulary", "SetVocabularyRequest", "SetVocabularyResponse"),
    // 决策 0045:双向流,请求和响应都是流。
    ("SpeechAudio", "SpeechAudioIn", "SpeechAudioOut"),
];

const FROZEN_MESSAGES: &[&str] = &[
    "GetCapabilitiesRequest",
    "ProtocolVersion",
    "GetCapabilitiesResponse",
    "GetHealthRequest",
    "GetHealthResponse",
    "Modifiers",
    "KeyEvent",
    "CandidateList",
    "PinyinResult",
    "PinyinKeyRequest",
    "PinyinKeyResponse",
    "PinyinSelectRequest",
    "PinyinSelectResponse",
    "PinyinResetRequest",
    "PinyinResetResponse",
    "SpeechPressRequest",
    "SpeechPressResponse",
    "SpeechReleaseRequest",
    "SpeechReleaseResponse",
    "SpeechPollRequest",
    "SpeechPending",
    "SpeechDraft",
    "SpeechFinal",
    "SpeechNoSpeech",
    "SpeechPollResult",
    "SpeechPollResponse",
    "SpeechAckRequest",
    "SpeechAckResponse",
    "SpeechCancelRequest",
    "SpeechCancelResponse",
    "SpeechLevelRequest",
    "SpeechLevelResult",
    "SpeechLevelResponse",
    "SetVocabularyRequest",
    "SetVocabularyResult",
    "SetVocabularyResponse",
    "SpeechAudioOpen",
    "SpeechAudioChunk",
    "SpeechAudioEnd",
    "SpeechAudioIn",
    "SpeechAudioReplay",
    "SpeechAudioOut",
    "EngineError",
];

/// (消息, 字段名, 字段号, 类型)。类型为标量名、消息或枚举名;repeated 前缀 "repeated "。
const FROZEN_FIELDS: &[(&str, &str, i32, &str)] = &[
    ("ProtocolVersion", "major", 1, "uint32"),
    ("ProtocolVersion", "minor", 2, "uint32"),
    ("GetCapabilitiesResponse", "protocol", 1, "ProtocolVersion"),
    ("GetCapabilitiesResponse", "engine_id", 2, "string"),
    ("GetCapabilitiesResponse", "engine_version", 3, "string"),
    ("GetCapabilitiesResponse", "labels", 4, "repeated LabelsEntry"),
    ("GetCapabilitiesResponse", "annotations", 5, "repeated AnnotationsEntry"),
    ("GetHealthResponse", "state", 1, "HealthState"),
    ("GetHealthResponse", "reason", 2, "HealthReason"),
    ("GetHealthResponse", "detail", 3, "string"),
    ("Modifiers", "shift", 1, "bool"),
    ("Modifiers", "control", 2, "bool"),
    ("Modifiers", "alt", 3, "bool"),
    ("Modifiers", "meta", 4, "bool"),
    ("KeyEvent", "virtual_key", 1, "uint32"),
    ("KeyEvent", "modifiers", 2, "Modifiers"),
    ("CandidateList", "snapshot", 1, "uint64"),
    ("CandidateList", "texts", 2, "repeated string"),
    ("CandidateList", "page_size", 3, "uint32"),
    ("PinyinResult", "code", 1, "PinyinCode"),
    ("PinyinResult", "commit_text", 2, "string"),
    ("PinyinResult", "preedit", 3, "string"),
    ("PinyinResult", "cursor", 4, "uint32"),
    ("PinyinResult", "candidates", 5, "CandidateList"),
    ("PinyinKeyRequest", "session_id", 1, "string"),
    ("PinyinKeyRequest", "key", 2, "KeyEvent"),
    ("PinyinKeyRequest", "candidate_page_size", 3, "uint32"),
    ("PinyinKeyResponse", "result", 1, "PinyinResult"),
    ("PinyinKeyResponse", "error", 2, "EngineError"),
    ("PinyinSelectRequest", "session_id", 1, "string"),
    ("PinyinSelectRequest", "snapshot", 2, "uint64"),
    ("PinyinSelectRequest", "index", 3, "uint32"),
    ("PinyinSelectRequest", "select_key", 4, "SelectKey"),
    ("PinyinSelectResponse", "result", 1, "PinyinResult"),
    ("PinyinSelectResponse", "error", 2, "EngineError"),
    ("PinyinResetRequest", "session_id", 1, "string"),
    ("PinyinResetResponse", "result", 1, "Empty"),
    ("PinyinResetResponse", "error", 2, "EngineError"),
    ("SpeechPressRequest", "session_id", 1, "string"),
    ("SpeechPressResponse", "result", 1, "Empty"),
    ("SpeechPressResponse", "error", 2, "EngineError"),
    ("SpeechReleaseRequest", "session_id", 1, "string"),
    ("SpeechReleaseResponse", "result", 1, "Empty"),
    ("SpeechReleaseResponse", "error", 2, "EngineError"),
    ("SpeechPollRequest", "session_id", 1, "string"),
    ("SpeechDraft", "text", 1, "string"),
    ("SpeechFinal", "text", 1, "string"),
    ("SpeechPollResult", "pending", 1, "SpeechPending"),
    ("SpeechPollResult", "draft", 2, "SpeechDraft"),
    ("SpeechPollResult", "final_result", 3, "SpeechFinal"),
    ("SpeechPollResult", "no_speech", 4, "SpeechNoSpeech"),
    ("SpeechPollResponse", "result", 1, "SpeechPollResult"),
    ("SpeechPollResponse", "error", 2, "EngineError"),
    ("SpeechAckRequest", "session_id", 1, "string"),
    ("SpeechAckResponse", "result", 1, "Empty"),
    ("SpeechAckResponse", "error", 2, "EngineError"),
    ("SpeechCancelRequest", "session_id", 1, "string"),
    ("SpeechCancelResponse", "result", 1, "Empty"),
    ("SpeechCancelResponse", "error", 2, "EngineError"),
    ("SpeechLevelRequest", "session_id", 1, "string"),
    ("SpeechLevelResult", "level", 1, "float"),
    ("SpeechLevelResponse", "result", 1, "SpeechLevelResult"),
    ("SpeechLevelResponse", "error", 2, "EngineError"),
    ("SetVocabularyRequest", "phrases", 1, "repeated string"),
    ("SetVocabularyResult", "accepted", 1, "uint32"),
    ("SetVocabularyResponse", "result", 1, "SetVocabularyResult"),
    ("SetVocabularyResponse", "error", 2, "EngineError"),
    ("SpeechAudioOpen", "session_id", 1, "string"),
    ("SpeechAudioOpen", "format", 2, "AudioFormat"),
    ("SpeechAudioOpen", "start_offset", 3, "uint64"),
    ("SpeechAudioChunk", "offset", 1, "uint64"),
    ("SpeechAudioChunk", "pcm", 2, "bytes"),
    ("SpeechAudioEnd", "total", 1, "uint64"),
    ("SpeechAudioIn", "open", 1, "SpeechAudioOpen"),
    ("SpeechAudioIn", "chunk", 2, "SpeechAudioChunk"),
    ("SpeechAudioIn", "end", 3, "SpeechAudioEnd"),
    ("SpeechAudioReplay", "from_offset", 1, "uint64"),
    ("SpeechAudioOut", "replay", 1, "SpeechAudioReplay"),
    ("EngineError", "code", 1, "ErrorCode"),
    ("EngineError", "message", 2, "string"),
];

/// (枚举, 值名, 值号)
const FROZEN_ENUM_VALUES: &[(&str, &str, i32)] = &[
    ("HealthState", "HEALTH_STATE_UNSPECIFIED", 0),
    ("HealthState", "HEALTH_STATE_READY", 1),
    ("HealthState", "HEALTH_STATE_DEGRADED", 2),
    ("HealthState", "HEALTH_STATE_UNAVAILABLE", 3),
    ("HealthReason", "HEALTH_REASON_UNSPECIFIED", 0),
    ("HealthReason", "HEALTH_REASON_NONE", 1),
    ("HealthReason", "HEALTH_REASON_STARTING", 2),
    ("HealthReason", "HEALTH_REASON_RESTARTING", 3),
    ("HealthReason", "HEALTH_REASON_FAILED", 4),
    ("HealthReason", "HEALTH_REASON_DEPENDENCY_MISSING", 5),
    ("HealthReason", "HEALTH_REASON_SLOW_RESPONSE", 6),
    ("HealthReason", "HEALTH_REASON_OTHER", 7),
    ("PinyinCode", "PINYIN_CODE_UNSPECIFIED", 0),
    ("PinyinCode", "PINYIN_CODE_UNHANDLED", 1),
    ("PinyinCode", "PINYIN_CODE_COMPOSING", 2),
    ("PinyinCode", "PINYIN_CODE_CANCELLED", 3),
    ("PinyinCode", "PINYIN_CODE_COMMITTED", 4),
    ("AudioFormat", "AUDIO_FORMAT_UNSPECIFIED", 0),
    ("AudioFormat", "AUDIO_FORMAT_PCM_S16LE_16K_MONO", 1),
    ("SelectKey", "SELECT_KEY_UNSPECIFIED", 0),
    ("SelectKey", "SELECT_KEY_SPACE", 1),
    ("SelectKey", "SELECT_KEY_DIGIT", 2),
    ("ErrorCode", "ERROR_CODE_UNSPECIFIED", 0),
    ("ErrorCode", "ERROR_CODE_INVALID_REQUEST", 1),
    ("ErrorCode", "ERROR_CODE_INVALID_KEY", 2),
    ("ErrorCode", "ERROR_CODE_INVALID_CANDIDATE", 3),
    ("ErrorCode", "ERROR_CODE_STALE_SNAPSHOT", 4),
    ("ErrorCode", "ERROR_CODE_UNKNOWN_SESSION", 5),
    ("ErrorCode", "ERROR_CODE_FINAL_NOT_READY", 6),
    ("ErrorCode", "ERROR_CODE_ENGINE_UNAVAILABLE", 7),
    ("ErrorCode", "ERROR_CODE_ENGINE_HELD_BY_PINYIN", 8),
    ("ErrorCode", "ERROR_CODE_ENGINE_HELD_BY_SPEECH", 9),
    ("ErrorCode", "ERROR_CODE_SESSION_SPEECH_IN_PROGRESS", 10),
];

// ---------------------------------------------------------------------------
// 描述符辅助函数
// ---------------------------------------------------------------------------

fn engine_file() -> FileDescriptorProto {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("FileDescriptorSet 可以解码");
    set.file
        .into_iter()
        .find(|f| f.package.as_deref() == Some(PACKAGE))
        .expect("描述符中有 pinshuo.engine.v1 文件")
}

/// 取类型名的最后一段,例如 ".pinshuo.engine.v1.Modifiers" -> "Modifiers"。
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
    let file = engine_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("服务 EngineService 存在");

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

/// 决策 0045:SpeechAudio 是双向流;其余 RPC 都是一元的。
#[test]
fn speech_audio_is_the_only_streaming_rpc() {
    let file = engine_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("服务 EngineService 存在");
    for m in &service.method {
        let name = m.name.as_deref().unwrap_or("");
        let streaming = (m.client_streaming(), m.server_streaming());
        let want = if name == "SpeechAudio" { (true, true) } else { (false, false) };
        assert_eq!(streaming, want, "{name} 的流式属性(客户端流, 服务端流)");
    }
}

#[test]
fn package_name_is_pinshuo_engine_v1() {
    assert_eq!(engine_file().package.as_deref(), Some(PACKAGE));
}

#[test]
fn frozen_messages_are_kept() {
    let file = engine_file();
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
    let file = engine_file();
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
    let file = engine_file();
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
    let file = engine_file();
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
fn capabilities_are_features_not_an_enum() {
    let file = engine_file();
    assert!(
        !enums_by_name(&file).contains_key("Capability"),
        "拼音和语音是注解里的特性,不再有能力枚举"
    );
    let response = messages_by_name(&file)["GetCapabilitiesResponse"].clone();
    let names: HashSet<&str> = response.field.iter().filter_map(|f| f.name.as_deref()).collect();
    assert_eq!(
        names,
        HashSet::from(["protocol", "engine_id", "engine_version", "labels", "annotations"]),
        "新能力放进注解,不新增 GetCapabilitiesResponse 字段"
    );
}

// ---------------------------------------------------------------------------
// 进程内 gRPC 往返
// ---------------------------------------------------------------------------

/// 测试用假引擎:记录收到的请求,并把请求里的字段回显到响应里。
#[derive(Default)]
struct CallLog {
    pinyin_keys: Mutex<Vec<PinyinKeyRequest>>,
    speech: Mutex<Vec<(&'static str, String)>>,
}

struct FakeEngine {
    log: Arc<CallLog>,
}

fn engine_error(code: ErrorCode, message: &str) -> EngineError {
    EngineError {
        code: code as i32,
        message: message.to_string(),
    }
}

#[tonic::async_trait]
impl EngineService for FakeEngine {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("后端没有声明词表能力"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        Ok(Response::new(
            GetCapabilitiesResponse::new("fake-engine")
                .with_engine_version("1.2.3")
                .with_label(label::KIND, "fake")
                .with_capability(Capability::Pinyin)
                .with_capability(Capability::Speech)
                .with_feature(feature::EXCLUSIVE)
                .with_feature(feature::SPEECH_LEVEL)
                .with_feature(feature::VOCABULARY)
                .with_annotation("vendor.example.com/note", "kept"),
        ))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 GetHealth"))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        self.log.pinyin_keys.lock().unwrap().push(req.clone());

        // 约定的会话标识,用来触发占用冲突的错误分支。
        if req.session_id == "held-by-speech" {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(engine_error(
                    ErrorCode::EngineHeldBySpeech,
                    "引擎正被语音会话占用",
                ))),
            }));
        }
        let Some(key) = req.key.as_ref() else {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(engine_error(
                    ErrorCode::InvalidRequest,
                    "缺少按键",
                ))),
            }));
        };
        let letter = char::from_u32(key.virtual_key)
            .unwrap_or('?')
            .to_ascii_lowercase()
            .to_string();
        let page_size = if req.candidate_page_size == 0 {
            5
        } else {
            req.candidate_page_size
        };
        Ok(Response::new(PinyinKeyResponse {
            outcome: Some(pinyin_key_response::Outcome::Result(PinyinResult {
                code: PinyinCode::Composing as i32,
                commit_text: String::new(),
                preedit: letter,
                cursor: 1,
                candidates: Some(CandidateList {
                    snapshot: 7,
                    texts: vec!["你".to_string(), "尼".to_string()],
                    page_size,
                    consumed_lens: Vec::new(),
                }),
            })),
        }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinSelect"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 PinyinReset"))
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        let req = request.into_inner();
        self.log.speech.lock().unwrap().push(("press", req.session_id));
        Ok(Response::new(SpeechPressResponse {
            outcome: Some(speech_press_response::Outcome::Result(Default::default())),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        let req = request.into_inner();
        self.log.speech.lock().unwrap().push(("release", req.session_id));
        Ok(Response::new(SpeechReleaseResponse {
            outcome: Some(pinshuo_proto::engine::speech_release_response::Outcome::Result(
                Default::default(),
            )),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        let req = request.into_inner();
        self.log.speech.lock().unwrap().push(("poll", req.session_id));
        Ok(Response::new(SpeechPollResponse {
            outcome: Some(speech_poll_response::Outcome::Result(SpeechPollResult {
                state: Some(speech_poll_result::State::Draft(SpeechDraft {
                    text: "草稿样例".to_string(),
                })),
            })),
        }))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 SpeechAck"))
    }

    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(
        &self,
        request: Request<SpeechLevelRequest>,
    ) -> Result<Response<SpeechLevelResponse>, Status> {
        let req = request.into_inner();
        self.log.speech.lock().unwrap().push(("level", req.session_id));
        Ok(Response::new(SpeechLevelResponse {
            outcome: Some(pinshuo_proto::engine::speech_level_response::Outcome::Result(SpeechLevelResult { level: 0.625 })),
        }))
    }

    async fn speech_cancel(
        &self,
        _request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        Err(Status::unimplemented("往返测试不调用 SpeechCancel"))
    }
}

#[tokio::test]
async fn loopback_grpc_round_trip_keeps_fields() {
    let log = Arc::new(CallLog::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定回环端口");
    let addr = listener.local_addr().expect("本地地址");
    let server = tokio::spawn(
        Server::builder()
            .add_service(EngineServiceServer::new(FakeEngine { log: log.clone() }))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );

    let mut client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("连接假引擎");

    // 能力声明
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    let protocol = caps.protocol.expect("声明带协议版本");
    assert_eq!((protocol.major, protocol.minor), (ENGINE_PROTOCOL_MAJOR, ENGINE_PROTOCOL_MINOR));
    assert_eq!(
        caps.capabilities(),
        vec![Capability::Pinyin, Capability::Speech],
        "一个后端同时声明拼音与语音"
    );
    assert!(caps.feature_enabled(feature::EXCLUSIVE), "拼音与语音共用引擎,必须声明互斥");
    assert!(caps.feature_enabled(feature::SPEECH_LEVEL), "特性声明无损");
    assert!(!caps.feature_enabled(feature::CANDIDATE_DEPTH), "没声明的特性读出来是没有");
    assert_eq!(caps.annotations["vendor.example.com/note"], "kept", "自定义注解无损");
    assert_eq!(caps.labels[label::KIND], "fake");
    assert_eq!(caps.engine_version, "1.2.3");
    assert_eq!(caps.validate(), vec![], "声明符合规范");
    assert_eq!(caps.engine_id, "fake-engine");

    // 一次拼音按键:请求带修饰键和自定义页大小,响应带候选和快照。
    let sent = PinyinKeyRequest {
        session_id: "front-1".to_string(),
        key: Some(KeyEvent {
            virtual_key: 0x4E, // 'N'
            modifiers: Some(Modifiers {
                shift: true,
                control: false,
                alt: false,
                meta: true,
            }),
        }),
        candidate_page_size: 3,
        more_keys: Vec::new(),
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
    assert_eq!(result.code, PinyinCode::Composing as i32);
    assert_eq!(result.preedit, "n");
    assert_eq!(result.cursor, 1);
    assert!(result.commit_text.is_empty(), "组词中不带提交文本");
    let candidates = result.candidates.expect("有候选时必须带 candidates");
    assert_eq!(candidates.snapshot, 7);
    assert_eq!(candidates.texts, vec!["你".to_string(), "尼".to_string()]);
    assert_eq!(candidates.page_size, 3, "页大小按请求回显");
    assert_eq!(
        log.pinyin_keys.lock().unwrap().as_slice(),
        std::slice::from_ref(&sent),
        "假引擎收到的请求与发出的一致"
    );

    // 占用冲突:拼音会话遇到语音占用,返回明确的错误码而不是结果。
    let busy = client
        .pinyin_key(PinyinKeyRequest {
            session_id: "held-by-speech".to_string(),
            key: Some(KeyEvent {
                virtual_key: 0x41,
                modifiers: None,
            }),
            candidate_page_size: 0,
            more_keys: Vec::new(),
        })
        .await
        .expect("PinyinKey 占用冲突")
        .into_inner();
    match busy.outcome {
        Some(pinyin_key_response::Outcome::Error(e)) => {
            assert_eq!(e.code, ErrorCode::EngineHeldBySpeech as i32);
            assert!(!e.message.is_empty());
        }
        other => panic!("期望占用错误,实际 {other:?}"),
    }

    // 一次语音按下和松开,再轮询到草稿。
    let press = client
        .speech_press(SpeechPressRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect("SpeechPress")
        .into_inner();
    assert!(
        matches!(press.outcome, Some(speech_press_response::Outcome::Result(_))),
        "按下成功应返回结果分支"
    );
    // 录音中取输入电平:数值无损。
    let level = client
        .speech_level(SpeechLevelRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect("SpeechLevel")
        .into_inner();
    match level.outcome {
        Some(pinshuo_proto::engine::speech_level_response::Outcome::Result(r)) => assert_eq!(r.level, 0.625),
        other => panic!("期望电平,实际 {other:?}"),
    }
    client
        .speech_release(SpeechReleaseRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect("SpeechRelease");
    let polled = client
        .speech_poll(SpeechPollRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect("SpeechPoll")
        .into_inner();
    match polled.outcome {
        Some(speech_poll_response::Outcome::Result(SpeechPollResult {
            state: Some(speech_poll_result::State::Draft(draft)),
        })) => assert_eq!(draft.text, "草稿样例"),
        other => panic!("期望草稿,实际 {other:?}"),
    }
    assert_eq!(
        log.speech.lock().unwrap().as_slice(),
        [
            ("press", "voice-1".to_string()),
            ("level", "voice-1".to_string()),
            ("release", "voice-1".to_string()),
            ("poll", "voice-1".to_string()),
        ],
        "语音调用顺序和会话标识无损"
    );

    server.abort();
}
