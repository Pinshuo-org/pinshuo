//! 构建脚本:找到 librime 的头文件就编译 C 垫片(`csrc/pw_rime.c`)并链接 librime,同时打开 `pinshuo_rime`。
//! 找不到(例如宿主机没装 librime-devel)就不报错,以"没有引擎"的方式构建:服务照常起来,
//! 健康状态报告缺少依赖。这样根工作区的其他命令不会因为本机缺 librime 而无法构建。
//! 头文件目录可用环境变量 `PINSHUO_RIME_INCLUDE` 指定。

use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(pinshuo_rime)");
    println!("cargo:rerun-if-changed=csrc/pw_rime.c");
    println!("cargo:rerun-if-env-changed=PINSHUO_RIME_INCLUDE");

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("PINSHUO_RIME_INCLUDE") {
        dirs.push(PathBuf::from(dir));
    }
    dirs.push(PathBuf::from("/usr/include"));
    dirs.push(PathBuf::from("/usr/local/include"));

    match dirs.iter().find(|d| d.join("rime_api.h").is_file()) {
        Some(dir) => {
            cc::Build::new()
                .file("csrc/pw_rime.c")
                .include(dir)
                .warnings(true)
                .compile("pw_rime");
            println!("cargo:rustc-link-lib=rime");
            println!("cargo:rustc-cfg=pinshuo_rime");
        }
        None => {
            println!(
                "cargo:warning=未找到 rime_api.h(需要 librime-devel):万象后端以无引擎方式构建,健康状态会报告缺少依赖"
            );
        }
    }
}
