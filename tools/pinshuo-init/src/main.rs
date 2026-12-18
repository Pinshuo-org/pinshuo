//! `pinshuo-init [--control <路径>] [--grace-ms N] [--signal INT|TERM] -- <命令> [参数…]`,说明见 lib.rs。

fn main() -> std::process::ExitCode {
    pinshuo_init::main_with_args(std::env::args_os().skip(1).collect())
}
