//! Frozen list of the export protocol `protocol/ingest/ingest.proto` (decision 0049): services, RPCs, message field numbers and types, enum values.
//! Deleting, renaming, renumbering or retyping makes it fail; adding fields, RPCs or enum values does not (see the header of the .proto for the evolution rules).

use std::collections::HashMap;

use pinshuo_proto::ingest::{CorrectionKind, EngineMissReason, ExportErrorCode, SpeechMissKind, SpeechSelection};
use pinshuo_proto::FILE_DESCRIPTOR_SET;
use prost::Message;
use prost_types::{field_descriptor_proto, FileDescriptorProto, FileDescriptorSet};

const FROZEN_MESSAGES: &[(&str, &[(&str, i32, &str)])] = &[
    ("ExportError", &[("code", 1, "ExportErrorCode"), ("message", 2, "string")]),
    (
        "PullRequest",
        &[("boot_id", 1, "string"), ("after_seq", 2, "uint64"), ("max_events", 3, "uint32"), ("wait_ms", 4, "uint32")],
    ),
    ("PullResponse", &[("result", 1, "PullResult"), ("error", 2, "ExportError")]),
    (
        "PullResult",
        &[
            ("boot_id", 1, "string"),
            ("boot_changed", 2, "bool"),
            ("events", 3, "repeated DecisionEvent"),
            ("oldest_seq", 4, "uint64"),
            ("next_seq", 5, "uint64"),
            ("dropped_total", 6, "uint64"),
            ("gap", 7, "uint64"),
            ("gateway_version", 8, "string"),
            ("protocol_version", 9, "uint32"),
        ],
    ),
    (
        "DecisionEvent",
        &[
            ("seq", 1, "uint64"),
            ("time_unix_ms", 2, "uint64"),
            ("pinyin", 10, "PinyinDecision"),
            ("speech", 11, "SpeechDecision"),
            ("correction", 12, "Correction"),
            ("speech_miss", 13, "SpeechMiss"),
        ],
    ),
    (
        "PinyinDecision",
        &[
            ("letters", 1, "string"),
            ("text", 2, "string"),
            ("consumed", 3, "uint32"),
            ("rank", 4, "uint32"),
            ("sources", 5, "repeated string"),
            ("from_personal_lexicon", 6, "bool"),
            ("shown", 7, "repeated PinyinCandidate"),
            ("backends_total", 8, "uint32"),
            ("from_segments", 9, "bool"),
        ],
    ),
    (
        "PinyinCandidate",
        &[("text", 1, "string"), ("consumed", 2, "uint32"), ("sources", 3, "repeated string")],
    ),
    (
        "SpeechDecision",
        &[
            ("lanes", 1, "repeated SpeechLane"),
            ("text", 2, "string"),
            ("chosen_engines", 3, "repeated string"),
            ("selection", 4, "SpeechSelection"),
            ("deliberation_ms", 5, "uint32"),
            ("hold_ms", 6, "uint32"),
            ("wait_ms", 7, "uint32"),
            ("utterance_id", 8, "string"),
            ("forks", 9, "repeated ForkMark"),
        ],
    ),
    ("ForkMark", &[("start", 1, "uint32"), ("len", 2, "uint32"), ("by_hand", 3, "bool"), ("flags", 4, "uint32")]),
    ("SpeechLane", &[("engine_id", 1, "string"), ("text", 2, "string"), ("answered_ms", 3, "uint32")]),
    ("SpeechMiss", &[("kind", 1, "SpeechMissKind"), ("engines", 2, "repeated EngineMiss"), ("hold_ms", 3, "uint32"), ("wait_ms", 4, "uint32"), ("utterance_id", 5, "string")]),
    ("EngineMiss", &[("engine_id", 1, "string"), ("reason", 2, "EngineMissReason")]),
    (
        "Correction",
        &[
            ("target_seq", 1, "uint64"),
            ("kind", 2, "CorrectionKind"),
            ("text", 3, "string"),
            ("chosen_engines", 4, "repeated string"),
        ],
    ),
];

fn file() -> FileDescriptorProto {
    FileDescriptorSet::decode(FILE_DESCRIPTOR_SET)
        .expect("FileDescriptorSet can be decoded")
        .file
        .into_iter()
        .find(|f| f.package.as_deref() == Some("pinshuo.ingest.v1"))
        .expect("the descriptor has the pinshuo.ingest.v1 file")
}

fn short(full: &str) -> &str {
    full.rsplit('.').next().unwrap_or(full)
}

fn describe(field: &prost_types::FieldDescriptorProto) -> String {
    let ty = match field.type_name.as_deref() {
        Some(name) => short(name).to_string(),
        None => field_descriptor_proto::Type::try_from(field.r#type.unwrap_or(0))
            .expect("scalar type is known")
            .as_str_name()
            .trim_start_matches("TYPE_")
            .to_lowercase(),
    };
    if field.label == Some(field_descriptor_proto::Label::Repeated as i32) {
        format!("repeated {ty}")
    } else {
        ty
    }
}

#[test]
fn the_service_has_pull_as_a_unary_call() {
    let file = file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some("ExportService"))
        .expect("service ExportService exists");
    let pull = service
        .method
        .iter()
        .find(|m| m.name.as_deref() == Some("Pull"))
        .expect("RPC Pull exists");
    assert!(!pull.client_streaming.unwrap_or(false) && !pull.server_streaming.unwrap_or(false), "Pull is a unary RPC");
    assert_eq!(pull.input_type.as_deref().map(short), Some("PullRequest"));
    assert_eq!(pull.output_type.as_deref().map(short), Some("PullResponse"));
}

#[test]
fn message_fields_are_frozen() {
    let file = file();
    let by_name: HashMap<&str, _> = file.message_type.iter().map(|m| (m.name.as_deref().unwrap_or(""), m)).collect();
    let mut problems = Vec::new();
    for (msg, fields) in FROZEN_MESSAGES {
        let Some(desc) = by_name.get(msg) else {
            problems.push(format!("message {msg} is missing"));
            continue;
        };
        for (name, number, ty) in *fields {
            match desc.field.iter().find(|f| f.name.as_deref() == Some(name)) {
                None => problems.push(format!("{msg}.{name} is missing")),
                Some(f) if f.number != Some(*number) => problems.push(format!("{msg}.{name} field number changed:{:?}", f.number)),
                Some(f) if describe(f) != *ty => problems.push(format!("{msg}.{name} type changed:{}", describe(f))),
                Some(_) => {}
            }
        }
    }
    assert!(problems.is_empty(), "does not match the frozen list:\n{}", problems.join("\n"));
}

#[test]
fn enum_values_keep_their_numbers() {
    assert_eq!(ExportErrorCode::Unspecified as i32, 0);
    assert_eq!(ExportErrorCode::InvalidRequest as i32, 1);
    assert_eq!(ExportErrorCode::Internal as i32, 2);

    assert_eq!(SpeechSelection::Unspecified as i32, 0);
    assert_eq!(SpeechSelection::HumanConfirm as i32, 1);
    assert_eq!(SpeechSelection::AutoAgreed as i32, 2);
    assert_eq!(SpeechSelection::AutoCountdown as i32, 3);
    assert_eq!(SpeechSelection::PickLane as i32, 4);
    assert_eq!(SpeechSelection::SingleEngine as i32, 5);

    assert_eq!(CorrectionKind::Unspecified as i32, 0);
    assert_eq!(CorrectionKind::UndoneByBackspace as i32, 1);
    assert_eq!(CorrectionKind::Rechosen as i32, 2);
}

#[test]
fn speech_miss_enum_values_keep_their_numbers() {
    assert_eq!(SpeechMissKind::Unspecified as i32, 0);
    assert_eq!(SpeechMissKind::NoSpeech as i32, 1);
    assert_eq!(SpeechMissKind::AllFailed as i32, 2);
    assert_eq!(SpeechMissKind::Cancelled as i32, 3);
    assert_eq!(SpeechMissKind::Partial as i32, 4);

    assert_eq!(EngineMissReason::Unspecified as i32, 0);
    assert_eq!(EngineMissReason::NoSpeech as i32, 1);
    assert_eq!(EngineMissReason::Failed as i32, 2);
    assert_eq!(EngineMissReason::Empty as i32, 3);
    assert_eq!(EngineMissReason::Pending as i32, 4);
    assert_eq!(EngineMissReason::Timeout as i32, 5);
}
