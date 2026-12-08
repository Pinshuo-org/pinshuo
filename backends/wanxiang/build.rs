//! 构建脚本:找到 librime 的头文件(说明装了 librime-devel,链接用的 `librime.so` 符号链接也在)
//! 就链接 librime 并打开 `pinshuo_rime`。头文件本身不参与编译:Rust 一侧直接声明 librime 的 C 结构体(见 `src/rime.rs`)。
//! 找不到就不报错,以"没有引擎"的方式构建:服务照常起来,健康状态报告缺少依赖。
//! 这样根工作区的其他命令不会因为本机缺 librime 而无法构建。
//! 头文件目录可用环境变量 `PINSHUO_RIME_INCLUDE` 指定;库目录靠链接器的默认搜索路径(或 `RUSTFLAGS=-L`)。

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

    if dirs.iter().any(|d| d.join("rime_api.h").is_file()) {
        println!("cargo:rustc-link-lib=rime");
        println!("cargo:rustc-cfg=pinshuo_rime");
    } else {
        println!(
            "cargo:warning=未找到 rime_api.h(需要 librime-devel):万象后端以无引擎方式构建,健康状态会报告缺少依赖"
        );
    }
}
