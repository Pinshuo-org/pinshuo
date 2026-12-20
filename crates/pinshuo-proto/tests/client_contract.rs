//! Contract tests for the client protocol (`pinshuo.client.v1`).
//!
//! Two parts:
//! 1. Frozen-list check: the services, RPCs, message fields and enum values in `protocol/client/client.proto`,
//!    must match the list hard-coded below. Additions are allowed; deletions, renames, renumbering and type changes all fail.
//!    To change a frozen entry, create a new protocol version (v2); do not change v1.
//! 2. In-process round trip: start a fake Gateway, and over local loopback gRPC open a session, press one pinyin key, select a candidate,
//!    press and release voice once, and receive the draft and final result from the event stream; assert the fields survive losslessly.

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
    PinyinReportSelectionsRequest, PinyinReportSelectionsResponse, PinyinResolveCancelResponse, PinyinResolveRequest, PinyinResolveResponse, PinyinResult,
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
// Frozen list. Additions are allowed; entries listed here must not be deleted, renamed, renumbered or retyped.
// ---------------------------------------------------------------------------

const PACKAGE: &str = "pinshuo.client.v1";
const SERVICE: &str = "ClientService";

/// (method name, request message, response message). SessionEvents is a server stream; see FROZEN_SERVER_STREAMING.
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
    ("PinyinReportSelections", "PinyinReportSelectionsRequest", "PinyinReportSelectionsResponse"),
    ("SpeechPress", "SpeechPressRequest", "SpeechPressResponse"),
    ("SpeechRelease", "SpeechReleaseRequest", "SpeechReleaseResponse"),
    ("SpeechCancel", "SpeechCancelRequest", "SpeechCancelResponse"),
    ("SpeechReopenChoice", "SpeechReopenChoiceRequest", "SpeechReopenChoiceResponse"),
    ("SpeechOutcome", "SpeechOutcomeRequest", "SpeechOutcomeResponse"),
    ("SessionEvents", "SessionEventsRequest", "SessionEvent"),
];

/// RPCs that must be server streams.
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
    "PinyinReportSelectionsRequest",
    "PinyinReportSelectionsResponse",
    "SelectedSegment",
    "SegmentCandidate",
    "PinyinSegmentResolved",
    "SpeechPressRequest",
    "SpeechPressResponse",
    "SpeechReleaseRequest",
    "SpeechReleaseResponse",
    "SpeechCancelRequest",
    "SpeechCancelResponse",
    "SpeechReopenChoiceRequest",
    "SpeechReopenChoiceResponse",
    "SpeechOutcomeRequest",
    "SpeechOutcomeResponse",
    "SpeechDraft",
    "SpeechFinal",
    "SpeechNoSpeech",
    "SpeechLevel",
    "SessionEventsRequest",
    "SessionEvent",
];

/// (message, field name, field number, type). The type is a scalar name, a message or an enum name; the repeated prefix is "repeated ".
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
    ("CandidatePage", "picture_ids", 11, "repeated string"),
    ("CandidateSources", "engine_ids", 1, "repeated string"),
    ("PinyinLane", "engine_id", 1, "string"),
    ("PinyinLane", "state", 2, "PinyinLaneState"),
("PinyinResult", "composition_lost", 6, "bool"),
    ("PinyinResult", "commit_image", 7, "string"),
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
    ("PinyinReportSelectionsRequest", "session_id", 1, "string"),
    ("PinyinReportSelectionsRequest", "segments", 2, "repeated SelectedSegment"),
    ("SelectedSegment", "letters", 1, "string"),
    ("SelectedSegment", "text", 2, "string"),
    ("SelectedSegment", "consumed", 3, "uint32"),
    ("SelectedSegment", "rank", 4, "uint32"),
    ("SelectedSegment", "shown", 5, "repeated SegmentCandidate"),
    ("SegmentCandidate", "text", 1, "string"),
    ("SegmentCandidate", "consumed", 2, "uint32"),
    ("PinyinReportSelectionsResponse", "result", 1, "Empty"),
    ("PinyinReportSelectionsResponse", "error", 2, "ClientError"),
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
    ("SpeechPressRequest", "field_kind", 3, "InputFieldKind"),
    ("SpeechPressRequest", "translate", 4, "string"),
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
    ("SpeechOutcomeRequest", "session_id", 1, "string"),
    ("SpeechOutcomeRequest", "kind", 2, "SpeechOutcomeKind"),
    ("SpeechOutcomeRequest", "decision_seq", 3, "uint64"),
    ("SpeechOutcomeResponse", "result", 1, "Empty"),
    ("SpeechOutcomeResponse", "error", 2, "ClientError"),
    ("SpeechDraft", "text", 1, "string"),
    ("SpeechFinal", "text", 1, "string"),
    ("SpeechFinal", "decision_seq", 2, "uint64"),
    ("SpeechFinal", "translation", 3, "TranslationStatus"),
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

/// (enum, value name, value number)
const FROZEN_ENUM_VALUES: &[(&str, &str, i32)] = &[
    ("SpeechOutcomeKind", "SPEECH_OUTCOME_KIND_UNSPECIFIED", 0),
    ("SpeechOutcomeKind", "SPEECH_OUTCOME_KIND_SETTLED", 1),
    ("SpeechOutcomeKind", "SPEECH_OUTCOME_KIND_UNDONE", 2),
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
    ("ClientErrorCode", "CLIENT_ERROR_CODE_SPEECH_NOT_ALLOWED", 12),
    ("TranslationStatus", "TRANSLATION_STATUS_UNSPECIFIED", 0),
    ("TranslationStatus", "TRANSLATION_STATUS_APPLIED", 1),
    ("TranslationStatus", "TRANSLATION_STATUS_SKIPPED", 2),
    ("TranslationStatus", "TRANSLATION_STATUS_TIMED_OUT", 3),
    ("TranslationStatus", "TRANSLATION_STATUS_FAILED", 4),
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
// Descriptor helper functions
// ---------------------------------------------------------------------------

fn client_file() -> FileDescriptorProto {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("FileDescriptorSet can be decoded");
    set.file
        .into_iter()
        .find(|f| f.package.as_deref() == Some(PACKAGE))
        .expect("the descriptor has the pinshuo.client.v1 file")
}

/// Takes the last segment of a type name, e.g. ".pinshuo.client.v1.Modifiers" -> "Modifiers".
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
    let file = client_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("service ClientService exists");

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

#[test]
fn session_events_is_a_server_streaming_rpc() {
    let file = client_file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some(SERVICE))
        .expect("service ClientService exists");
    let mut problems = Vec::new();
    for name in FROZEN_SERVER_STREAMING {
        match service.method.iter().find(|m| m.name.as_deref() == Some(name)) {
            None => problems.push(format!("streaming RPC missing: {name}")),
            Some(m) => {
                if m.server_streaming != Some(true) {
                    problems.push(format!("{name} must be a server stream (returns stream)"));
                }
                if m.client_streaming == Some(true) {
                    problems.push(format!("{name} should not be a client stream"));
                }
            }
        }
    }
    assert_no_problems(problems, "streaming RPC");
}

#[test]
fn package_name_is_pinshuo_client_v1() {
    assert_eq!(client_file().package.as_deref(), Some(PACKAGE));
}

#[test]
fn protocol_version_is_one() {
    assert_eq!(CLIENT_PROTOCOL_VERSION, 1, "the client protocol v1 version number is fixed at 1");
}

#[test]
fn frozen_messages_are_kept() {
    let file = client_file();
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
    let file = client_file();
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
    let file = client_file();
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
    let file = client_file();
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
fn capability_and_state_enums_cover_pinyin_and_speech() {
    let file = client_file();
    let enums = enums_by_name(&file);

    let capability: HashSet<&str> = enums
        .get("Capability")
        .expect("enum Capability exists")
        .value
        .iter()
        .filter_map(|v| v.name.as_deref())
        .collect();
    assert!(capability.contains("CAPABILITY_PINYIN"), "the capability enum must include PINYIN");
    assert!(capability.contains("CAPABILITY_SPEECH"), "the capability enum must include SPEECH");

    // status is reported separately per capability: each capability has one CapabilityStatus, and the state enum needs three levels: available, degraded, unavailable.
    let states: HashSet<&str> = enums
        .get("ServiceState")
        .expect("enum ServiceState exists")
        .value
        .iter()
        .filter_map(|v| v.name.as_deref())
        .collect();
    for want in ["SERVICE_STATE_AVAILABLE", "SERVICE_STATE_DEGRADED", "SERVICE_STATE_UNAVAILABLE"] {
        assert!(states.contains(want), "the state enum must include {want}");
    }
}

// ---------------------------------------------------------------------------
// In-process gRPC round trip: fake Gateway
// ---------------------------------------------------------------------------

/// Fake Gateway candidate page contents (5 per page). The Gateway decides the page size; here it is fixed at 5 and echoed.
const FAKE_PAGE: [&str; 5] = ["你", "尼", "拟", "泥", "逆"];

#[derive(Default)]
struct CallLog {
    /// Records one entry per call, e.g. "key:sess-1". Contains only the session ID and the action, not the input content.
    calls: Mutex<Vec<String>>,
    /// Saves the received key requests as they are, for asserting that fields survive losslessly.
    pinyin_keys: Mutex<Vec<PinyinKeyRequest>>,
}

struct FakeGateway {
    log: Arc<CallLog>,
    /// Sender of the current event stream. Created on SessionEvents; voice calls push events into it afterwards.
    events: Mutex<Option<mpsc::Sender<Result<SessionEvent, Status>>>>,
    /// Event sequence number within the same stream.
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

    /// Pushes one event to the current stream; seq increments from 1.
    async fn push(&self, event: session_event::Event) -> Result<(), Status> {
        let tx = self
            .events
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| Status::failed_precondition("the event stream has not been subscribed to yet"))?;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        tx.send(Ok(SessionEvent {
            seq,
            event: Some(event),
        }))
        .await
        .map_err(|_| Status::internal("the event stream is closed"))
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
                    "missing frontend ID",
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
            lifecycle_hooks: None,
        }))
        .await
        .map_err(|_| Status::internal("channel is closed"))?;
        // The sender is dropped afterwards: the stream ends after one status.
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("key:{}", req.session_id));
        self.log.pinyin_keys.lock().unwrap().push(req.clone());

        // Agreed session ID, used to trigger the "pinyin unavailable" error branch: the frontend hands the key back, and the session stays valid.
        if req.session_id == "sess-down" {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(error(
                    ClientErrorCode::CapabilityUnavailable,
                    "pinyin backend unavailable",
                ))),
            }));
        }
        let Some(key) = req.key.as_ref() else {
            return Ok(Response::new(PinyinKeyResponse {
                outcome: Some(pinyin_key_response::Outcome::Error(error(
                    ClientErrorCode::InvalidRequest,
                    "missing key",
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
                    picture_ids: vec![],
                }),
                composition_lost: false,
                commit_image: String::new(),
            })),
        }))
    }

    async fn pinyin_page(
        &self,
        _request: Request<PinyinPageRequest>,
    ) -> Result<Response<PinyinPageResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinPage"))
    }

    async fn pinyin_select(
        &self,
        request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("select:{}:{}", req.session_id, req.index_in_page));
        // Returns a stale error when the snapshot does not match; 0 means no check.
        if req.snapshot != 0 && req.snapshot != 3 {
            return Ok(Response::new(PinyinSelectResponse {
                outcome: Some(pinyin_select_response::Outcome::Error(error(
                    ClientErrorCode::StaleCandidates,
                    "candidates have changed",
                ))),
            }));
        }
        let Some(text) = FAKE_PAGE.get(req.index_in_page as usize) else {
            return Ok(Response::new(PinyinSelectResponse {
                outcome: Some(pinyin_select_response::Outcome::Error(error(
                    ClientErrorCode::InvalidCandidate,
                    "selection index is outside the current page",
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
                commit_image: String::new(),
            })),
        }))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinReset"))
    }

    async fn pinyin_resolve(
        &self,
        _request: Request<PinyinResolveRequest>,
    ) -> Result<Response<PinyinResolveResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinResolve"))
    }

    async fn pinyin_resolve_cancel(
        &self,
        _request: Request<PinyinResolveCancelRequest>,
    ) -> Result<Response<PinyinResolveCancelResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinResolveCancel"))
    }

    async fn pinyin_report_selections(
        &self,
        _request: Request<PinyinReportSelectionsRequest>,
    ) -> Result<Response<PinyinReportSelectionsResponse>, Status> {
        Err(Status::unimplemented("the round-trip test does not call PinyinReportSelections"))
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
        // After release, pushes in order: recognizing, draft, final result.
        self.push(session_event::Event::SpeechPhase(SpeechPhase::Recognizing as i32))
            .await?;
        self.push(session_event::Event::Draft(SpeechDraft {
            text: "你好".to_string(),
        }))
        .await?;
        self.push(session_event::Event::FinalResult(SpeechFinal {
            text: "你好世界。".to_string(),
            decision_seq: 0,
            translation: 0,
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

    async fn speech_outcome(
        &self,
        request: Request<pinshuo_proto::client::SpeechOutcomeRequest>,
    ) -> Result<Response<pinshuo_proto::client::SpeechOutcomeResponse>, Status> {
        let req = request.into_inner();
        self.record(format!("outcome:{}:{}", req.session_id, req.kind));
        Ok(Response::new(pinshuo_proto::client::SpeechOutcomeResponse {
            outcome: Some(pinshuo_proto::client::speech_outcome_response::Outcome::Result(Default::default())),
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
        // On stream open, first push the status of all capabilities once: pinyin available, voice degraded.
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
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback port");
    let addr = listener.local_addr().expect("local address");
    let server = tokio::spawn(
        Server::builder()
            .add_service(ClientServiceServer::new(FakeGateway::new(log.clone())))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );

    let mut client = ClientServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("connect to fake Gateway");

    // Open a session: the frontend ID goes to the Gateway in the request; the session ID and protocol version come back to the frontend in the response.
    let opened = client
        .open_session(OpenSessionRequest {
            frontend_id: "fcitx5".to_string(),
        })
        .await
        .expect("OpenSession")
        .into_inner();
    let session = match opened.outcome {
        Some(open_session_response::Outcome::Result(r)) => r,
        other => panic!("expected session open to succeed, actual {other:?}"),
    };
    assert_eq!(session.session_id, "sess-1");
    assert_eq!(session.protocol_version, CLIENT_PROTOCOL_VERSION);

    // Capability query: pinyin available, voice degraded (still usable), reported separately per capability.
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    assert_eq!(caps.protocol_version, CLIENT_PROTOCOL_VERSION);
    assert_eq!(caps.capabilities.len(), 2, "one status per capability");
    assert_eq!(caps.capabilities[0].capability, Capability::Pinyin as i32);
    assert_eq!(caps.capabilities[0].state, ServiceState::Available as i32);
    assert_eq!(caps.capabilities[1].capability, Capability::Speech as i32);
    assert_eq!(caps.capabilities[1].state, ServiceState::Degraded as i32);
    // Backend status (new field): one entry per registered backend; declared capabilities survive losslessly.
    assert_eq!(caps.backends, vec![fake_backend()]);

    // Status watch needs no session: the stream carries the full capability and backend status, then the stream ends (the server closed the channel).
    let mut watch = client.watch_status(WatchStatusRequest {}).await.expect("WatchStatus").into_inner();
    let overview = watch.message().await.expect("read status").expect("at least one status");
    assert_eq!(overview.protocol_version, CLIENT_PROTOCOL_VERSION);
    assert_eq!(overview.capabilities.len(), 1);
    assert_eq!(overview.backends, vec![fake_backend()]);
    assert!(watch.message().await.expect("stream ended normally").is_none());

    // Subscribe to the event stream: the full capability status is pushed first on open. Later voice events arrive through it.
    let mut events = client
        .session_events(SessionEventsRequest {
            session_id: session.session_id.clone(),
        })
        .await
        .expect("SessionEvents")
        .into_inner();

    // One pinyin keypress: the request's modifiers and virtual key, and the response's candidate page fields, survive losslessly.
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
        other => panic!("expected pinyin result, actual {other:?}"),
    };
    assert_eq!(result.code, PinyinOutcome::Composing as i32);
    assert_eq!(result.preedit, "n");
    assert_eq!(result.cursor, 1);
    assert!(result.commit_text.is_empty(), "no commit text while composing");
    let page = result.page.expect("page must be present while candidates remain");
    assert_eq!(page.snapshot, 3);
    assert_eq!(page.page_index, 0);
    assert_eq!(page.page_count, 2);
    assert_eq!(page.page_size, 5, "page size is decided by the Gateway and echoed");
    assert_eq!(page.total, 7);
    assert_eq!(
        page.texts,
        FAKE_PAGE.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        "candidate text arrives unchanged"
    );
    assert_eq!(page.sources.len(), page.texts.len(), "source information matches candidates one-to-one");
    assert_eq!(page.sources[0].engine_ids, ["a", "b"]);
    assert_eq!(page.lanes.len(), 2);
    assert_eq!(page.lanes[1].state, pinshuo_proto::client::PinyinLaneState::Dropped as i32);
    assert_eq!(page.preferred, pinshuo_proto::client::PreferredReason::Consensus as i32);
    assert_eq!(
        log.pinyin_keys.lock().unwrap().as_slice(),
        std::slice::from_ref(&sent),
        "the key request received by the Gateway matches the one sent"
    );

    // Selection: page index 1 arrives in the request; the committed text comes back to the frontend in the response.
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
            assert_eq!(r.commit_text, "尼", "index 1 is the second candidate on the current page");
            assert!(r.preedit.is_empty(), "pre-edit is empty after commit");
        }
        other => panic!("expected selection result, actual {other:?}"),
    }

    // Backend unavailable: returns the capability-unavailable error branch rather than breaking the session.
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
        .expect("PinyinKey backend unavailable")
        .into_inner();
    match down.outcome {
        Some(pinyin_key_response::Outcome::Error(e)) => {
            assert_eq!(e.code, ClientErrorCode::CapabilityUnavailable as i32);
            assert!(!e.message.is_empty());
        }
        other => panic!("expected capability-unavailable error, actual {other:?}"),
    }

    // One voice press and release: both calls return the result branch.
    let press = client
        .speech_press(SpeechPressRequest {
            session_id: session.session_id.clone(),
            speech_engines: Vec::new(),
            field_kind: 0,
            translate: String::new(),
        })
        .await
        .expect("SpeechPress")
        .into_inner();
    assert!(
        matches!(press.outcome, Some(speech_press_response::Outcome::Result(_))),
        "a successful press should return the result branch"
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
        "a successful release should return the result branch"
    );

    // Event stream: in order, receives the full status, recording, recognizing, draft, and final result. seq increments continuously from 1.
    let mut received: Vec<SessionEvent> = Vec::new();
    for _ in 0..6 {
        let event = events
            .next()
            .await
            .expect("event stream did not end")
            .expect("event had no error");
        received.push(event);
    }
    let seqs: Vec<u64> = received.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6], "event sequence numbers increase continuously");

    match received[0].event.as_ref() {
        Some(session_event::Event::Status(s)) => {
            assert_eq!(s.capability, Capability::Pinyin as i32);
            assert_eq!(s.state, ServiceState::Available as i32);
            assert!(s.usable, "usable is true when available");
        }
        other => panic!("event 1 should be the pinyin status, actual {other:?}"),
    }
    match received[1].event.as_ref() {
        Some(session_event::Event::Status(s)) => {
            assert_eq!(s.capability, Capability::Speech as i32, "status is reported separately per capability");
            assert_eq!(s.state, ServiceState::Degraded as i32);
            assert_eq!(s.reason, StatusReason::SlowResponse as i32);
            assert_eq!(s.detail, "响应变慢");
            assert!(s.usable, "degraded is still usable");
        }
        other => panic!("event 2 should be the voice status, actual {other:?}"),
    }
    assert!(
        matches!(
            received[2].event,
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Listening as i32
        ),
        "event 3 should be recording"
    );
    assert!(
        matches!(
            received[3].event,
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Recognizing as i32
        ),
        "event 4 should be recognizing"
    );
    match received[4].event.as_ref() {
        Some(session_event::Event::Draft(d)) => assert_eq!(d.text, "你好", "draft text survives losslessly"),
        other => panic!("event 5 should be the draft, actual {other:?}"),
    }
    match received[5].event.as_ref() {
        Some(session_event::Event::FinalResult(f)) => {
            assert_eq!(f.text, "你好世界。", "final text survives losslessly (including Chinese punctuation)")
        }
        other => panic!("event 6 should be the final result, actual {other:?}"),
    }

    // Call order and session ID survive losslessly: the whole interaction arrives at the Gateway in the order sent.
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
        "call order and session ID received by the Gateway survive losslessly"
    );

    server.abort();
}
