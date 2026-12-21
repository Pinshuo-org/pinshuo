//! Generated code for the Pinshuo protocol.
//!
//! Only generation and export, no business logic. The protocol text is in the `.proto` files under `protocol/`.

/// Major version of the engine protocol. The backend reports it in `protocol.major` of `GetCapabilities`; the Gateway only routes to backends with the same major version.
pub const ENGINE_PROTOCOL_MAJOR: u32 = 1;

/// Minor version of the engine protocol. Incremented when adding features or optional fields; for recording only, not used in compatibility checks.
pub const ENGINE_PROTOCOL_MINOR: u32 = 5;

mod declaration;
pub use declaration::{
    feature, label, param, software, Capability, Issue, Level, MAX_NAME_CHARS, MAX_PREFIX_CHARS, MAX_TOTAL_BYTES,
    MAX_VALUE_BYTES, RESERVED_DOMAIN,
};

/// Client protocol version (frontend and Gateway). The Gateway reports it in `OpenSession` and `GetCapabilities`.
pub const CLIENT_PROTOCOL_VERSION: u32 = 1;

/// UI protocol version (frontend and UI helper process). Both sides report it to each other in Hello.
pub const UI_PROTOCOL_VERSION: u32 = 1;

/// Export protocol version (collection service and Gateway, decision 0049). The Gateway reports it in `PullResult.protocol_version`.
pub const INGEST_PROTOCOL_VERSION: u32 = 1;

// Generated code is nested by protobuf package name (pinshuo::<name>::v1): the UI protocol references types from the client protocol,
// and prost generates relative paths like `super::super::client::v1::..`, which only resolve with the nested layout.
// Externally it still uses the short paths `pinshuo_proto::engine`, `client`, `ui`.
mod pinshuo {
    pub mod engine {
        pub mod v1 {
            tonic::include_proto!("pinshuo.engine.v1");
        }
    }
    pub mod client {
        pub mod v1 {
            tonic::include_proto!("pinshuo.client.v1");
        }
    }
    pub mod ui {
        pub mod v1 {
            tonic::include_proto!("pinshuo.ui.v1");
        }
    }
    pub mod admin {
        pub mod v1 {
            tonic::include_proto!("pinshuo.admin.v1");
        }
    }
    pub mod ingest {
        pub mod v1 {
            tonic::include_proto!("pinshuo.ingest.v1");
        }
    }
    pub mod postprocess {
        pub mod v1 {
            tonic::include_proto!("pinshuo.postprocess.v1");
        }
    }
}

/// Engine protocol between the Gateway and backends (`pinshuo.engine.v1`).
pub use pinshuo::engine::v1 as engine;

/// Client protocol between the frontend and the Gateway (`pinshuo.client.v1`).
pub use pinshuo::client::v1 as client;

/// UI protocol between the frontend and the UI helper process (`pinshuo.ui.v1`).
pub use pinshuo::ui::v1 as ui;

/// Admin protocol between the command line and the Gateway (`pinshuo.admin.v1`).
pub use pinshuo::admin::v1 as admin;

/// Export protocol between the collection service and the Gateway (`pinshuo.ingest.v1`, decision 0049).
pub use pinshuo::ingest::v1 as ingest;

/// Completion protocol between the Gateway and a model container (`pinshuo.postprocess.v1`, decision 0066).
pub use pinshuo::postprocess::v1 as postprocess;

/// FileDescriptorSet of all protocols (serialized form). Contract tests use it to check field numbers, names and evolution rules.
pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pinshuo_descriptor.bin"));

/// Placeholder stream type for `SpeechAudio` in backends that do not declare `audio-input` (decision 0045).
pub type NoSpeechAudio = tokio_stream::Empty<Result<engine::SpeechAudioOut, tonic::Status>>;

/// Backends that do not declare `audio-input` return this directly when implementing `SpeechAudio`: gRPC UNIMPLEMENTED; the Gateway will not call it.
///
/// Usage: `type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;`, with method body `pinshuo_proto::speech_audio_unimplemented()`.
pub fn speech_audio_unimplemented() -> Result<tonic::Response<NoSpeechAudio>, tonic::Status> {
    Err(tonic::Status::unimplemented("backend does not declare audio input"))
}
