//! Build script: finds the librime header (meaning librime-devel is installed; the `librime.so` symlink used for linking is there too)
//! and then links librime and opens `pinshuo_rime`. The header itself is not compiled: the Rust side declares librime's C structs directly (see `src/rime.rs`).
//! If it is not found, the build does not fail: it proceeds "without an engine", the service still starts, and health reports the missing dependency.
//! This way other commands in the root workspace do not fail to build because librime is missing on this machine.
//! The header directory can be set with the `PINSHUO_RIME_INCLUDE` environment variable; the library directory relies on the linker's default search path (or `RUSTFLAGS=-L`).

use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(pinshuo_rime)");
    println!("cargo:rerun-if-env-changed=PINSHUO_RIME_INCLUDE");

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("PINSHUO_RIME_INCLUDE") {
        dirs.push(PathBuf::from(dir));
    }
    dirs.push(PathBuf::from("/usr/include"));
    dirs.push(PathBuf::from("/usr/local/include"));

    // Re-evaluate when the header is installed or removed; otherwise Cargo keeps using the cached result (if it was built once before librime-devel was installed,
    // the "no engine" warning is replayed, and the real librime tests are not compiled at all).
    // When found, watch that one header; when not found, watch all candidate paths: Cargo treats a nonexistent path as "changed", so this script reruns on every build (it is quick),
    // and the first build after installation re-evaluates.
    let found = dirs.iter().map(|d| d.join("rime_api.h")).find(|p| p.is_file());
    match &found {
        Some(header) => println!("cargo:rerun-if-changed={}", header.display()),
        None => {
            for dir in &dirs {
                println!("cargo:rerun-if-changed={}", dir.join("rime_api.h").display());
            }
        }
    }

    if found.is_some() {
        println!("cargo:rustc-link-lib=rime");
        println!("cargo:rustc-cfg=pinshuo_rime");
    } else {
        println!(
            "cargo:warning=rime_api.h not found (librime-devel is required): the Wanxiang backend is built without an engine, and health will report a missing dependency"
        );
    }
}
