//! Contract tests for the engine protocol (`pinshuo.engine.v1`).
//!
//! Two parts:
//! 1. Frozen-list check: the services, RPCs, message fields and enum values in `protocol/engine/engine.proto`,
//!    must match the list hard-coded below. Additions are allowed; deletions, renames, renumbering and type changes all fail.
//!    To change a frozen entry, create a new protocol version (v2); do not change v1.
//! 2. In-process round trip: start a fake service, and over local loopback gRPC call the capability declaration, one pinyin keypress,
//!    one voice press and release, and assert that the request and response fields survive losslessly.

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
// Frozen list. Additions are allowed; entries listed here must not be deleted, renamed, renumbered or retyped.
// ---------------------------------------------------------------------------

const PACKAGE: &str = "pinshuo.engine.v1";
const SERVICE: &str = "EngineService";

/// (method name, request message, response message)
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
    // Decision 0045: bidirectional stream; both request and response are streams.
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

/// (message, field name, field number, type). The type is a scalar name, a message or an enum name; the repeated prefix is "repeated ".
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
    ("SpeechPressRequest", "utterance_id", 2, "string"),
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
    ("SpeechPollResult", "utterance_id", 5, "string"),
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

/// (enum, value name, value number)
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
// Descriptor helper functions
// ---------------------------------------------------------------------------

fn engine_file() -> FileDescriptorProto {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("FileDescriptorSet can be decoded");
    set.file
        .into_iter()
        .find(|f| f.package.as_deref() == Some(PACKAGE))
        .expect("the descriptor has the pinshuo.engine.v1 file")
}

/// Takes the last segment of a type name, e.g. ".pinshuo.engine.v1.Modifiers" -> "Modifiers".
fn short(full: &str) -> &str {
    full.rsplit('.').next().unwrap_or(full)
}

fn describe_field(field: &FieldDescriptorProto) -> String {
    let ty = match field.type_name.as_deref() {
        Some(name) => short(name).to_string(),
        None => {
            let t = field_descriptor_proto::Type::try_from(field.r#type.unwrap_or(0))
                .expect("scalar type is known");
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
        "{what} does not match the frozen list (deleting, renaming, renumbering or changing a type is not allowed):\n{}",
        problems.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Contract checks
// ---------------------------------------------------------------------------

#[test]
fn service_and_rpc_names_are_frozen() {
    let file = engine_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("service EngineService exists");

    let mut problems = Vec::new();
    for (method, input, output) in FROZEN_RPCS {
        match service.method.iter().find(|m| m.name.as_deref() == Some(method)) {
            None => problems.push(format!("RPC missing: {SERVICE}.{method}")),
            Some(m) => {
                let got_in = m.input_type.as_deref().map(short).unwrap_or("");
                let got_out = m.output_type.as_deref().map(short).unwrap_or("");
                if got_in != *input || got_out != *output {
                    problems.push(format!(
                        "RPC signature changed: {SERVICE}.{method} should be ({input}) -> {output}, actual ({got_in}) -> {got_out}"
                    ));
                }
            }
        }
    }
    assert_no_problems(problems, "service and RPCs");
}

/// Decision 0045: SpeechAudio is a bidirectional stream; all other RPCs are unary.
#[test]
fn speech_audio_is_the_only_streaming_rpc() {
    let file = engine_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("service EngineService exists");
    for m in &service.method {
        let name = m.name.as_deref().unwrap_or("");
        let streaming = (m.client_streaming(), m.server_streaming());
        let want = if name == "SpeechAudio" { (true, true) } else { (false, false) };
        assert_eq!(streaming, want, "{name} streaming property (client stream, server stream)");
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
        .map(|name| format!("message missing or renamed: {name}"))
        .collect();

    for (msg, field, number, ty) in FROZEN_FIELDS {
        let Some(message) = messages.get(msg) else {
            problems.push(format!("message missing: {msg}"));
            continue;
        };
        match message.field.iter().find(|f| f.name.as_deref() == Some(field)) {
            None => problems.push(format!("field missing or renamed: {msg}.{field}")),
            Some(f) => {
                if f.number != Some(*number) {
                    problems.push(format!(
                        "field number changed: {msg}.{field} should be {number}, actual {:?}",
                        f.number
                    ));
                }
                let actual = describe_field(f);
                if actual != *ty {
                    problems.push(format!("field type changed: {msg}.{field} should be {ty}, actual {actual}"));
                }
            }
        }
    }
    assert_no_problems(problems, "messages and fields");
}

#[test]
fn frozen_enum_values_are_kept() {
    let file = engine_file();
    let enums = enums_by_name(&file);
    let mut problems = Vec::new();
    for (enum_name, value, number) in FROZEN_ENUM_VALUES {
        let Some(e) = enums.get(enum_name) else {
            problems.push(format!("enum missing: {enum_name}"));
            continue;
        };
        match e.value.iter().find(|v| v.name.as_deref() == Some(value)) {
            None => problems.push(format!("enum value missing or renamed: {enum_name}.{value}")),
            Some(v) if v.number != Some(*number) => problems.push(format!(
                "enum value number changed: {enum_name}.{value} should be {number}, actual {:?}",
                v.number
            )),
            Some(_) => {}
        }
    }
    assert_no_problems(problems, "enums");
}

#[test]
fn every_enum_zero_value_is_unspecified() {
    let file = engine_file();
    let mut problems = Vec::new();
    for e in &file.enum_type {
        let name = e.name.as_deref().unwrap_or("?");
        match e.value.iter().find(|v| v.number == Some(0)) {
            None => problems.push(format!("enum {name} has no 0 value")),
            Some(v) => {
                let value = v.name.as_deref().unwrap_or("");
                if !value.ends_with("_UNSPECIFIED") {
                    problems.push(format!("enum {name}'s 0 value is {value}, should be *_UNSPECIFIED"));
                }
            }
        }
    }
    assert!(!file.enum_type.is_empty(), "the protocol should contain enums");
    assert!(problems.is_empty(), "0-value convention broken:\n{}", problems.join("\n"));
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
                problems.push(format!("field number {number} of message {name} is duplicated"));
            }
            // 19000 to 19999 are reserved for the protobuf implementation.
            if (19000..=19999).contains(&number) || number < 1 {
                problems.push(format!("field number {number} of message {name} is unusable"));
            }
        }
    }
    assert!(problems.is_empty(), "field number problems:\n{}", problems.join("\n"));
}

#[test]
fn capabilities_are_features_not_an_enum() {
    let file = engine_file();
    assert!(
        !enums_by_name(&file).contains_key("Capability"),
        "pinyin and voice are features in annotations; there is no capability enumeration anymore"
    );
    let response = messages_by_name(&file)["GetCapabilitiesResponse"].clone();
    let names: HashSet<&str> = response.field.iter().filter_map(|f| f.name.as_deref()).collect();
    assert_eq!(
        names,
        HashSet::from(["protocol", "engine_id", "engine_version", "labels", "annotations"]),
        "new capabilities go into annotations, not new GetCapabilitiesResponse fields"
    );
}

// ---------------------------------------------------------------------------
// In-process gRPC round trip
// ---------------------------------------------------------------------------

/// Fake engine for tests: records the requests it receives, and echoes the request fields back in the response.
#[derive(Default)]
struct CallLog {
    pinyin_keys: Mutex<Vec<PinyinKeyRequest>>,
    speech: Mutex<Vec<(&'static str, String)>>,
    utterance: Mutex<String>,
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
        Err(Status::unimplemented("backend did not declare the candidate depth capability"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("backend did not declare the vocabulary capability"))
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
        Err(Status::unimplemented("the round-trip test does not call GetHealth"))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        self.log.pinyin_keys.lock().unwrap().push(req.clone());

        // Agreed session ID, used to trigger the occupancy-conflict error branch.
        if req.session_id == "held-by-speech" {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(engine_error(
                    ErrorCode::EngineHeldBySpeech,
                    "engine is occupied by a voice session",
                ))),
            }));
        }
        let Some(key) = req.key.as_ref() else {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(engine_error(
                    ErrorCode::InvalidRequest,
                    "missing key",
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
        Err(Status::unimplemented("the round-trip test does not call PinyinSelect"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinReset"))
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        let req = request.into_inner();
        self.log.speech.lock().unwrap().push(("press", req.session_id));
        *self.log.utterance.lock().unwrap() = req.utterance_id;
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
                utterance_id: self.log.utterance.lock().unwrap().clone(),
            })),
        }))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call SpeechAck"))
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
        Err(Status::unimplemented("the round-trip test does not call SpeechCancel"))
    }
}

#[tokio::test]
async fn loopback_grpc_round_trip_keeps_fields() {
    let log = Arc::new(CallLog::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback port");
    let addr = listener.local_addr().expect("local address");
    let server = tokio::spawn(
        Server::builder()
            .add_service(EngineServiceServer::new(FakeEngine { log: log.clone() }))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );

    let mut client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("connect to fake engine");

    // Capability declaration
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    let protocol = caps.protocol.expect("declaration carries protocol version");
    assert_eq!((protocol.major, protocol.minor), (ENGINE_PROTOCOL_MAJOR, ENGINE_PROTOCOL_MINOR));
    assert_eq!(
        caps.capabilities(),
        vec![Capability::Pinyin, Capability::Speech],
        "one backend declares both pinyin and voice"
    );
    assert!(caps.feature_enabled(feature::EXCLUSIVE), "pinyin and voice share the engine, so exclusivity must be declared");
    assert!(caps.feature_enabled(feature::SPEECH_LEVEL), "feature declaration survives losslessly");
    assert!(!caps.feature_enabled(feature::CANDIDATE_DEPTH), "a feature that was not declared reads back as absent");
    assert_eq!(caps.annotations["vendor.example.com/note"], "kept", "custom annotation survives losslessly");
    assert_eq!(caps.labels[label::KIND], "fake");
    assert_eq!(caps.engine_version, "1.2.3");
    assert_eq!(caps.validate(), vec![], "declaration conforms to the spec");
    assert_eq!(caps.engine_id, "fake-engine");

    // One pinyin keypress: the request carries modifiers and a custom page size; the response carries candidates and a snapshot.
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
        other => panic!("expected pinyin result, actual {other:?}"),
    };
    assert_eq!(result.code, PinyinCode::Composing as i32);
    assert_eq!(result.preedit, "n");
    assert_eq!(result.cursor, 1);
    assert!(result.commit_text.is_empty(), "no commit text while composing");
    let candidates = result.candidates.expect("candidates must be present when there are candidates");
    assert_eq!(candidates.snapshot, 7);
    assert_eq!(candidates.texts, vec!["你".to_string(), "尼".to_string()]);
    assert_eq!(candidates.page_size, 3, "page size is echoed as requested");
    assert_eq!(
        log.pinyin_keys.lock().unwrap().as_slice(),
        std::slice::from_ref(&sent),
        "the request received by the fake engine matches the one sent"
    );

    // Occupancy conflict: a pinyin session meets a voice occupancy, and returns an explicit error code rather than a result.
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
        .expect("PinyinKey occupancy conflict")
        .into_inner();
    match busy.outcome {
        Some(pinyin_key_response::Outcome::Error(e)) => {
            assert_eq!(e.code, ErrorCode::EngineHeldBySpeech as i32);
            assert!(!e.message.is_empty());
        }
        other => panic!("expected occupancy error, actual {other:?}"),
    }

    // One voice press and release, then poll until the draft.
    let press = client
        .speech_press(SpeechPressRequest {
            session_id: "voice-1".to_string(),
            utterance_id: "0b9d3c5e-1111-4222-8333-444455556666".to_string(),
        })
        .await
        .expect("SpeechPress")
        .into_inner();
    assert!(
        matches!(press.outcome, Some(speech_press_response::Outcome::Result(_))),
        "a successful press should return the result branch"
    );
    // Get the input level while recording: the value survives losslessly.
    let level = client
        .speech_level(SpeechLevelRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect("SpeechLevel")
        .into_inner();
    match level.outcome {
        Some(pinshuo_proto::engine::speech_level_response::Outcome::Result(r)) => assert_eq!(r.level, 0.625),
        other => panic!("expected level, actual {other:?}"),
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
            utterance_id,
        })) => {
            assert_eq!(draft.text, "草稿样例");
            assert_eq!(utterance_id, "0b9d3c5e-1111-4222-8333-444455556666", "the press id comes back in the poll result");
        }
        other => panic!("expected draft, actual {other:?}"),
    }
    assert_eq!(
        log.speech.lock().unwrap().as_slice(),
        [
            ("press", "voice-1".to_string()),
            ("level", "voice-1".to_string()),
            ("release", "voice-1".to_string()),
            ("poll", "voice-1".to_string()),
        ],
        "voice call order and session ID survive losslessly"
    );

    server.abort();
}
