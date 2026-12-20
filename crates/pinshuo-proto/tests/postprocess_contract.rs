//! Frozen list of the completion protocol `protocol/postprocess/postprocess.proto` (decision 0066): the service, its RPCs, message field numbers and types, enum values.
//! Deleting, renaming, renumbering or retyping makes it fail; adding fields, RPCs or enum values does not (see the header of the .proto for the evolution rules).

use std::collections::HashMap;

use pinshuo_proto::postprocess::CompleteStatus;
use pinshuo_proto::{feature, label, FILE_DESCRIPTOR_SET};
use prost::Message;
use prost_types::{field_descriptor_proto, FileDescriptorProto, FileDescriptorSet};

/// (message, [(field, number, type)])
const FROZEN_MESSAGES: &[(&str, &[(&str, i32, &str)])] = &[
    ("CompleteRequest", &[("instruction", 1, "string"), ("text", 2, "string"), ("deadline_ms", 3, "uint32")]),
    ("CompleteResponse", &[("status", 1, "CompleteStatus"), ("text", 2, "string"), ("elapsed_ms", 3, "uint32")]),
];

/// (rpc, input, output). All unary.
const FROZEN_RPCS: &[(&str, &str, &str)] = &[
    ("GetCapabilities", "GetCapabilitiesRequest", "GetCapabilitiesResponse"),
    ("GetHealth", "GetHealthRequest", "GetHealthResponse"),
    ("Complete", "CompleteRequest", "CompleteResponse"),
];

fn file() -> FileDescriptorProto {
    FileDescriptorSet::decode(FILE_DESCRIPTOR_SET)
        .expect("FileDescriptorSet can be decoded")
        .file
        .into_iter()
        .find(|f| f.package.as_deref() == Some("pinshuo.postprocess.v1"))
        .expect("the descriptor has the pinshuo.postprocess.v1 file")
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
fn the_service_has_the_frozen_unary_rpcs() {
    let file = file();
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some("PostprocessService"))
        .expect("service PostprocessService exists");
    for (name, input, output) in FROZEN_RPCS {
        let rpc = service
            .method
            .iter()
            .find(|m| m.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("RPC {name} exists"));
        assert!(!rpc.client_streaming.unwrap_or(false) && !rpc.server_streaming.unwrap_or(false), "{name} is a unary RPC");
        assert_eq!(rpc.input_type.as_deref().map(short), Some(*input), "{name} input");
        assert_eq!(rpc.output_type.as_deref().map(short), Some(*output), "{name} output");
    }
}

#[test]
fn the_declaration_messages_are_the_engine_ones() {
    let file = file();
    let service = file.service.iter().find(|s| s.name.as_deref() == Some("PostprocessService")).expect("service exists");
    for name in ["GetCapabilities", "GetHealth"] {
        let rpc = service.method.iter().find(|m| m.name.as_deref() == Some(name)).expect("RPC exists");
        for ty in [rpc.input_type.as_deref(), rpc.output_type.as_deref()].into_iter().flatten() {
            assert!(ty.starts_with(".pinshuo.engine.v1."), "{name} must reuse the engine message, not copy it: {ty}");
        }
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
fn enum_values_keep_their_numbers() {
    assert_eq!(CompleteStatus::Unspecified as i32, 0);
    assert_eq!(CompleteStatus::Done as i32, 1);
    assert_eq!(CompleteStatus::Refused as i32, 2);
}

#[test]
fn a_translation_container_declares_itself_without_pinyin_or_voice() {
    // The declaration of a postprocess container: kind `postprocess`, the `translation` feature, no pinyin and no voice. It must be valid.
    let declaration = pinshuo_proto::engine::GetCapabilitiesResponse::new("translate")
        .with_engine_version("test")
        .with_label(label::KIND, "postprocess")
        .with_feature(feature::TRANSLATION);
    let errors: Vec<_> = declaration.validate().into_iter().filter(|issue| issue.level == pinshuo_proto::Level::Error).collect();
    assert!(errors.is_empty(), "a translation declaration must validate: {errors:?}");
    assert!(declaration.feature_enabled(feature::TRANSLATION));
}
