//! Offline commands for the personal lexicon (decision 0037): `pinshuo-gateway --lexicon-forget <text>`, `--lexicon-clear`.
//! Runs the real binary against temporary files; checks the file contents, the exit code, and that the output has only counts.
//! `cargo test -p pinshuo-gateway --test lexicon_cli`

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_pinshuo-gateway");

fn write_config(dir: &Path, lexicon: &Path) -> std::path::PathBuf {
    let config = dir.join("gateway.toml");
    fs::write(
        &config,
        format!(
            "[gateway]\nlisten = \"unix:{}/g.sock\"\nlexicon = true\nlexicon_path = \"{}\"\n\n[[backend]]\nid = \"a\"\naddress = \"unix:{}/a.sock\"\n",
            dir.display(),
            lexicon.display(),
            dir.display()
        ),
    )
    .unwrap();
    config
}

fn seed(path: &Path) {
    fs::write(
        path,
        "{\"v\":1}\n\
         {\"l\":\"pinshuo\",\"t\":\"拼说\",\"c\":3,\"u\":1800000000}\n\
         {\"l\":\"shurufa\",\"t\":\"输入法\",\"c\":2,\"u\":1800000000}\n",
    )
    .unwrap();
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).to_string()
}

#[test]
fn lexicon_cli_forget_and_clear_edit_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lexicon.jsonl");
    seed(&file);
    let config = write_config(dir.path(), &file);
    let config = config.to_str().unwrap();

    let out = run(&["--config", config, "--lexicon-forget", "拼说"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("removed 1 entries") && stdout.contains("1 left"), "{stdout}");
    assert!(!stdout.contains("拼说") && !stdout.contains("pinshuo"), "the output has only counts:{stdout}");
    let left = fs::read_to_string(&file).unwrap();
    assert!(!left.contains("拼说") && left.contains("输入法"), "{left}");

    let out = run(&["--config", config, "--lexicon-clear"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("removed 1 entries, 0 left"));
    let left = fs::read_to_string(&file).unwrap();
    assert_eq!(left.lines().count(), 1, "only the version header is left:{left}");
    assert!(!left.contains("输入法"));
}

#[test]
fn lexicon_cli_refuses_while_the_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lexicon.jsonl");
    seed(&file);
    let config = write_config(dir.path(), &file);
    // Simulates the Gateway holding the advisory lock.
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join("lexicon.jsonl.lock"))
        .unwrap();
    lock.try_lock().unwrap();

    let before = fs::read_to_string(&file).unwrap();
    let out = run(&["--config", config.to_str().unwrap(), "--lexicon-clear"]);
    assert!(!out.status.success());
    let stderr = text(&out.stderr);
    assert!(stderr.contains("in use by the Gateway"), "{stderr}");
    assert_eq!(fs::read_to_string(&file).unwrap(), before, "nothing may be changed when refused");
    drop(lock);

    let out = run(&["--config", config.to_str().unwrap(), "--lexicon-clear"]);
    assert!(out.status.success(), "allowed once the lock is released:{}", text(&out.stderr));
}

#[test]
fn lexicon_cli_with_the_path_off_has_no_file_to_edit() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("gateway.toml");
    fs::write(
        &config,
        format!(
            "[gateway]\nlisten = \"unix:{0}/g.sock\"\nlexicon_path = \"off\"\n\n[[backend]]\nid = \"a\"\naddress = \"unix:{0}/a.sock\"\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let out = run(&["--config", config.to_str().unwrap(), "--lexicon-clear"]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("no lexicon file available"));
}
