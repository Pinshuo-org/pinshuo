//! Frozen list of the admin protocol `protocol/admin/admin.proto` (decision 0041): services, RPCs, message field numbers and types, error codes.
//! Deleting, renaming, renumbering or retyping makes it fail; adding fields, RPCs or enum values does not (see the header of the .proto for the evolution rules).

use std::collections::HashMap;

use pinshuo_proto::admin::AdminErrorCode;
use pinshuo_proto::FILE_DESCRIPTOR_SET;
use prost::Message;
use prost_types::{field_descriptor_proto, FileDescriptorProto, FileDescriptorSet};

const RPCS: &[&str] = &["LexiconList", "LexiconUpsert", "LexiconRemove", "LexiconClear", "EngineList", "EngineRestart"];

const FROZEN_MESSAGES: &[(&str, &[(&str, i32, &str)])] = &[
    ("AdminError", &[("code", 1, "AdminErrorCode"), ("message", 2, "string")]),
    (
        "LexiconEntry",
        &[("letters", 1, "string"), ("text", 2, "string"), ("count", 3, "uint32"), ("last_used", 4, "uint64")],
    ),
    ("LexiconListResponse", &[("result", 1, "LexiconEntries"), ("error", 2, "AdminError")]),
    ("LexiconEntries", &[("entries", 1, "repeated LexiconEntry"), ("persisted", 2, "bool")]),
    ("LexiconUpsertRequest", &[("letters", 1, "string"), ("text", 2, "string"), ("count", 3, "uint32")]),
    ("LexiconUpsertResponse", &[("result", 1, "LexiconUpserted"), ("error", 2, "AdminError")]),
    ("LexiconUpserted", &[("letters", 1, "string"), ("created", 2, "bool"), ("previous_count", 3, "uint32")]),
    ("LexiconRemoveRequest", &[("text", 1, "string"), ("letters", 2, "string")]),
    ("LexiconRemoveResponse", &[("result", 1, "LexiconRemoved"), ("error", 2, "AdminError")]),
    ("LexiconRemoved", &[("removed", 1, "uint32")]),
    ("LexiconClearResponse", &[("result", 1, "LexiconRemoved"), ("error", 2, "AdminError")]),
    ("EngineListResponse", &[("result", 1, "EngineEntries"), ("error", 2, "AdminError")]),
    ("EngineEntries", &[("engines", 1, "repeated EngineEntry")]),
    (
        "EngineEntry",
        &[
            ("id", 1, "string"),
            ("registered", 2, "bool"),
            ("healthy", 3, "bool"),
            ("supervised", 4, "bool"),
            ("restarts", 5, "uint64"),
            ("uptime_s", 6, "uint64"),
        ],
    ),
    ("EngineRestartRequest", &[("id", 1, "string")]),
    ("EngineRestartResponse", &[("result", 1, "EngineRestarted"), ("error", 2, "AdminError")]),
    ("EngineRestarted", &[("restarts", 1, "uint64")]),
];

fn file() -> FileDescriptorProto {
    FileDescriptorSet::decode(FILE_DESCRIPTOR_SET)
        .expect("FileDescriptorSet can be decoded")
        .file
        .into_iter()
        .find(|f| f.package.as_deref() == Some("pinshuo.admin.v1"))
        .expect("the descriptor has the pinshuo.admin.v1 file")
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
fn the_service_has_its_rpcs_as_unary_calls() {
    let file = file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some("AdminService"))
        .expect("service AdminService exists");
    for name in RPCS {
        let m = service
            .method
            .iter()
            .find(|m| m.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("RPC {name} exists"));
        assert!(!m.client_streaming.unwrap_or(false) && !m.server_streaming.unwrap_or(false), "{name} is a unary RPC");
        assert_eq!(m.input_type.as_deref().map(short), Some(format!("{name}Request").as_str()));
        assert_eq!(m.output_type.as_deref().map(short), Some(format!("{name}Response").as_str()));
    }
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
fn error_codes_keep_their_numbers() {
    assert_eq!(AdminErrorCode::Unspecified as i32, 0);
    assert_eq!(AdminErrorCode::InvalidRequest as i32, 1);
    assert_eq!(AdminErrorCode::LexiconDisabled as i32, 2);
    assert_eq!(AdminErrorCode::NotFound as i32, 3);
    assert_eq!(AdminErrorCode::Internal as i32, 4);
    assert_eq!(AdminErrorCode::EngineNotFound as i32, 5);
    assert_eq!(AdminErrorCode::EngineUnsupervised as i32, 6);
    assert_eq!(AdminErrorCode::RestartFailed as i32, 7);
}
