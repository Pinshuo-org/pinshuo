//! 构建脚本:找到 libime 和 fcitx-utils 的头文件(说明装了 libime-devel、fcitx5-devel)就编译 C++ 薄壳并链接 libime,
//! 打开 `pinshuo_libime`。找不到就不报错,以"没有引擎"的方式构建:服务照常起来,健康状态报告缺少依赖。
//! 头文件目录可用环境变量 `PINSHUO_LIBIME_INCLUDE`(libime 的 `LibIME` 目录)和 `PINSHUO_FCITX_UTILS_INCLUDE` 指定。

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
        println!("cargo:warning=未找到 libime 或 fcitx-utils 的头文件(需要 libime-devel、fcitx5-devel):libime 后端以无引擎方式构建,健康状态会报告缺少依赖");
        return;
    };
    // fcitx-utils 的头文件还会引用同级的 Fcitx5Config 等,取它的上一级一并放进搜索路径。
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
