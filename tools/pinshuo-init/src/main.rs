//! `pinshuo-init [--control <path>] [--grace-ms N] [--signal INT|TERM] -- <command> [args…]`; see lib.rs for details.

fn main() -> std::process::ExitCode {
    pinshuo_init::main_with_args(std::env::args_os().skip(1).collect())
}
