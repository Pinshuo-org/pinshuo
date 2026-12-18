// Two link arguments for the cdylib:
// - soname: the C++ shell looks the library up by this name (both plugins dlopen the same instance, so the
//   process has only one session table).
// - nodelete: the library is not unloaded when the last dlclose runs. The destructors of tokio runtime threads
//   and thread-local variables live in the library code, and running them after unload crashes (glibc pins
//   libraries that carry TLS destructors; this is spelled out here instead of relying on that behaviour).
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libpinshuo_fcitx5_core.so");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
    println!("cargo:rerun-if-changed=build.rs");
}
