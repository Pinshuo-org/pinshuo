//! 个人词库的离线命令(决策 0037):`pinshuo-gateway --lexicon-forget <文字>`、`--lexicon-clear`。
//! 跑真的二进制,对着临时文件;检查文件内容、退出码和输出里只有条数。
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
    assert!(stdout.contains("删除了 1 条") && stdout.contains("剩 1 条"), "{stdout}");
    assert!(!stdout.contains("拼说") && !stdout.contains("pinshuo"), "输出里只有条数:{stdout}");
    let left = fs::read_to_string(&file).unwrap();
    assert!(!left.contains("拼说") && left.contains("输入法"), "{left}");

    let out = run(&["--config", config, "--lexicon-clear"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("删除了 1 条,剩 0 条"));
    let left = fs::read_to_string(&file).unwrap();
    assert_eq!(left.lines().count(), 1, "只剩版本头:{left}");
    assert!(!left.contains("输入法"));
}

#[test]
fn lexicon_cli_refuses_while_the_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lexicon.jsonl");
    seed(&file);
    let config = write_config(dir.path(), &file);
    // 模拟 Gateway 持有建议锁。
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
    assert!(stderr.contains("正被 Gateway 使用"), "{stderr}");
    assert_eq!(fs::read_to_string(&file).unwrap(), before, "拒绝时一个字都不能改");
    drop(lock);

    let out = run(&["--config", config.to_str().unwrap(), "--lexicon-clear"]);
    assert!(out.status.success(), "放开锁之后可以:{}", text(&out.stderr));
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
    assert!(text(&out.stderr).contains("没有词库文件可用"));
}
