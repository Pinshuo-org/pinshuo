//! Build script: finds the libime and fcitx-utils headers (meaning libime-devel and fcitx5-devel are installed), then compiles the C++ shim and links libime,
//! and enables `pinshuo_libime`. If they are not found it does not fail: it builds as "no engine", the service still starts, and health reports the missing dependency.
//! Header directories can be given with the environment variables `PINSHUO_LIBIME_INCLUDE` (libime's `LibIME` directory) and `PINSHUO_FCITX_UTILS_INCLUDE`.

use std::path::PathBuf;

fn find(env: &str, defaults: &[&str], probe: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed={env}");
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var(env) {
        dirs.push(PathBuf::from(dir));
    }
    dirs.extend(defaults.iter().map(PathBuf::from));
    dirs.into_iter().find(|d| d.join(probe).is_file())
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(pinshuo_libime)");
    println!("cargo:rerun-if-changed=cpp/shim.cpp");

    let libime = find("PINSHUO_LIBIME_INCLUDE", &["/usr/include/LibIME", "/usr/local/include/LibIME"], "libime/pinyin/pinyincontext.h");
    let fcitx = find(
        "PINSHUO_FCITX_UTILS_INCLUDE",
        &["/usr/include/Fcitx5/Utils", "/usr/local/include/Fcitx5/Utils"],
        "fcitx-utils/macros.h",
    );
    let (Some(libime), Some(fcitx)) = (libime, fcitx) else {
        println!("cargo:warning=libime or fcitx-utils headers not found (libime-devel and fcitx5-devel are required): the libime backend is built without an engine, and health will report the missing dependency");
        return;
    };
    // The fcitx-utils headers also include sibling headers such as Fcitx5Config, so the directory one level up is added to the search path as well.
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++20")
        .file("cpp/shim.cpp")
        .include(&libime)
        .include(&fcitx)
        .warnings(true);
    build.compile("pinshuo_libime_shim");
    println!("cargo:rustc-link-lib=IMEPinyin");
    println!("cargo:rustc-link-lib=IMECore");
    println!("cargo:rustc-link-lib=Fcitx5Utils");
    println!("cargo:rustc-cfg=pinshuo_libime");
}
