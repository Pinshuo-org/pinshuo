//! 拼说协议的生成代码。
//!
//! 只做生成和导出,不含业务逻辑。协议正文在 `protocol/` 下的 `.proto` 文件里。

/// 引擎协议版本。后端在 `GetCapabilities` 里报告它,Gateway 据此判断兼容性。
pub const ENGINE_PROTOCOL_VERSION: u32 = 1;

/// 客户端协议版本(前端与 Gateway)。Gateway 在 `OpenSession` 和 `GetCapabilities` 里回报它。
pub const CLIENT_PROTOCOL_VERSION: u32 = 1;

/// 界面协议版本(前端与界面辅助进程)。双方在 Hello 里互报它。
pub const UI_PROTOCOL_VERSION: u32 = 1;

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
}

/// Gateway 与后端之间的引擎协议(`pinshuo.engine.v1`)。
pub use pinshuo::engine::v1 as engine;

/// 前端与 Gateway 之间的客户端协议(`pinshuo.client.v1`)。
pub use pinshuo::client::v1 as client;

/// 前端与界面辅助进程之间的界面协议(`pinshuo.ui.v1`)。
pub use pinshuo::ui::v1 as ui;

/// 所有协议的 FileDescriptorSet(序列化形式)。契约测试用它检查字段号、名字和演进规则。
pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pinshuo_descriptor.bin"));
