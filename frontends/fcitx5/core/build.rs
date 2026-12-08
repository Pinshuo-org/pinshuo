// 给 cdylib 加两个链接参数:
// - soname:C++ 壳按这个名字找库(两个插件 dlopen 到同一个实例,进程里只有一份会话表)。
// - nodelete:库不随最后一个 dlclose 卸载。tokio 运行时线程和线程局部变量的析构函数在库代码里,
//   卸载后再运行会崩溃(glibc 会固定带 TLS 析构函数的库,这里显式写出来,不依赖那个行为)。
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libpinshuo_fcitx5_core.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
    println!("cargo:rerun-if-changed=build.rs");
}
