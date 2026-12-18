//! 拼说协议的生成代码。
//!
//! 只做生成和导出,不含业务逻辑。协议正文在 `protocol/` 下的 `.proto` 文件里。

/// 引擎协议的主版本。后端在 `GetCapabilities` 的 `protocol.major` 里报告它,Gateway 只路由给主版本相同的后端。
pub const ENGINE_PROTOCOL_MAJOR: u32 = 1;

/// 引擎协议的次版本。增加特性或可选字段时加一,只用于记录,不参与兼容判断。
pub const ENGINE_PROTOCOL_MINOR: u32 = 4;

mod declaration;
pub use declaration::{
    feature, label, param, software, Capability, Issue, Level, MAX_NAME_CHARS, MAX_PREFIX_CHARS, MAX_TOTAL_BYTES,
    MAX_VALUE_BYTES, RESERVED_DOMAIN,
};

/// 客户端协议版本(前端与 Gateway)。Gateway 在 `OpenSession` 和 `GetCapabilities` 里回报它。
pub const CLIENT_PROTOCOL_VERSION: u32 = 1;

/// 界面协议版本(前端与界面辅助进程)。双方在 Hello 里互报它。
pub const UI_PROTOCOL_VERSION: u32 = 1;

/// 导出协议版本(收集服务与 Gateway,决策 0049)。Gateway 在 `PullResult.protocol_version` 里回报它。
pub const INGEST_PROTOCOL_VERSION: u32 = 1;

// 生成代码按 protobuf 包名嵌套(pinshuo::<名>::v1):界面协议引用了客户端协议的类型,
// prost 生成的是 `super::super::client::v1::..` 这样的相对路径,只有嵌套布局才能解析。
// 对外仍然用短路径 `pinshuo_proto::engine`、`client`、`ui`。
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
}

/// Gateway 与后端之间的引擎协议(`pinshuo.engine.v1`)。
pub use pinshuo::engine::v1 as engine;

/// 前端与 Gateway 之间的客户端协议(`pinshuo.client.v1`)。
pub use pinshuo::client::v1 as client;

/// 前端与界面辅助进程之间的界面协议(`pinshuo.ui.v1`)。
pub use pinshuo::ui::v1 as ui;

/// 命令行与 Gateway 之间的管理协议(`pinshuo.admin.v1`)。
pub use pinshuo::admin::v1 as admin;

/// 收集服务与 Gateway 之间的导出协议(`pinshuo.ingest.v1`,决策 0049)。
pub use pinshuo::ingest::v1 as ingest;

/// 所有协议的 FileDescriptorSet(序列化形式)。契约测试用它检查字段号、名字和演进规则。
pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pinshuo_descriptor.bin"));

/// 没有声明 `audio-input` 的后端用的 `SpeechAudio` 占位流类型(决策 0045)。
pub type NoSpeechAudio = tokio_stream::Empty<Result<engine::SpeechAudioOut, tonic::Status>>;

/// 没有声明 `audio-input` 的后端实现 `SpeechAudio` 时直接返回它:gRPC UNIMPLEMENTED,Gateway 不会调用。
///
/// 用法:`type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;`,方法体 `pinshuo_proto::speech_audio_unimplemented()`。
pub fn speech_audio_unimplemented() -> Result<tonic::Response<NoSpeechAudio>, tonic::Status> {
    Err(tonic::Status::unimplemented("后端未声明音频输入"))
}
