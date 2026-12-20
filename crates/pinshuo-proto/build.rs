//! Generates Rust code (client and server stubs) from protocol/.
//!
//! The protocol files are listed in PROTO_FILES. To add a protocol (for example P2's client.proto)
//! only append its path here, and export the matching module in lib.rs.

use std::path::PathBuf;

/// Protocol root directory: import paths are resolved relative to it, e.g. "engine/engine.proto".
const PROTO_ROOT: &str = "../../protocol";

const PROTO_FILES: &[&str] = &[
    "../../protocol/engine/engine.proto",
    "../../protocol/client/client.proto",
    "../../protocol/ui/ui.proto",
    "../../protocol/admin/admin.proto",
    "../../protocol/ingest/ingest.proto",
    "../../protocol/postprocess/postprocess.proto",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Avoid requiring a system protoc: use the executable and well-known types distributed with the crate via protoc-bin-vendored.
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
