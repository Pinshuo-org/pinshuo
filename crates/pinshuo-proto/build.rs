//! 由 protocol/ 生成 Rust 代码(客户端和服务端桩)。
//!
//! 协议文件集中在 PROTO_FILES 里。新增一份协议(例如 P2 的 client.proto)
//! 只需在这里追加一行路径,并在 lib.rs 里导出对应模块。

use std::path::PathBuf;

/// 协议根目录:import 路径相对它解析,例如 "engine/engine.proto"。
const PROTO_ROOT: &str = "../../protocol";

const PROTO_FILES: &[&str] = &[
    "../../protocol/engine/engine.proto",
    "../../protocol/client/client.proto",
    "../../protocol/ui/ui.proto",
    "../../protocol/admin/admin.proto",
    "../../protocol/ingest/ingest.proto",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 免装系统 protoc:使用 protoc-bin-vendored 随 crate 分发的可执行文件和 well-known 类型。
    std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?);
    let include = protoc_bin_vendored::include_path()?;
    let include = include.to_string_lossy().into_owned();

    for file in PROTO_FILES {
        println!("cargo:rerun-if-changed={file}");
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    tonic_prost_build::configure()
        .file_descriptor_set_path(out_dir.join("pinshuo_descriptor.bin"))
        .compile_protos(PROTO_FILES, &[PROTO_ROOT, include.as_str()])?;
    Ok(())
}
