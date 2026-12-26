//! End-to-end tests of the command line: they run the real `pinshuo` binary, with the config and vocabulary directories in temporary directories, never touching the real ones.

use std::path::Path;
use std::process::{Command, Output};

struct Env {
    _tmp: tempfile::TempDir,
    config: std::path::PathBuf,
    vocab: std::path::PathBuf,
    lexicon: std::path::PathBuf,
    audio: std::path::PathBuf,
    images: std::path::PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let vocab = tmp.path().join("vocab");
        let lexicon = tmp.path().join("data/lexicon.jsonl");
        let audio = tmp.path().join("audio");
        let images = tmp.path().join("images");
        Env {
            _tmp: tmp,
            config,
            vocab,
            lexicon,
            audio,
            images,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_stdin(args, None)
    }

    /// Like `run`, with `stdin` written to the program's standard input (closed at once when `None`).
    fn run_with_stdin(&self, args: &[&str], stdin: Option<&str>) -> Output {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new(env!("CARGO_BIN_EXE_pinshuo"))
            .arg("--config-dir")
            .arg(&self.config)
            .arg("--vocabulary-dir")
            .arg(&self.vocab)
            .arg("--lexicon-file")
            .arg(&self.lexicon)
            .arg("--audio-dir")
            .arg(&self.audio)
            .arg("--images-dir")
            .arg(&self.images)
            .args(args)
            // Keep the real directories from the environment from leaking in.
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("PINSHUO_VOCABULARY_DIR")
            .env_remove("PINSHUO_AUDIO_DIR")
            .env_remove("PINSHUO_IMAGES_DIR")
            .env_remove("XDG_DATA_HOME")
            // Must never connect to a real Gateway running on this machine: without --gateway, lexicon commands look for it through these variables.
            .env_remove("PINSHUO_GATEWAY_ADDR")
            .env_remove("PINSHUO_RUN_DIR")
            .env_remove("XDG_RUNTIME_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        if let Some(text) = stdin {
            pipe.write_all(text.as_bytes()).unwrap();
        }
        drop(pipe);
        child.wait_with_output().unwrap()
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(o)))
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

#[test]
fn config_set_get_unset_round_trip() {
    let e = Env::new();
    let o = e.run(&["config", "set", "symbol-width", "Full"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(read(&e.config, "symbol-width"), "full\n");

    let o = e.run(&["--json", "config", "get", "symbol-width"]);
    let v = json(&o);
    assert_eq!(v["value"], "full");
    assert_eq!(v["source"], "file");
    assert_eq!(v["default"], "half");

    let o = e.run(&["config", "unset", "symbol-width"]);
    assert!(o.status.success());
    assert!(!e.config.join("symbol-width").exists());
    assert_eq!(
        json(&e.run(&["--json", "config", "get", "symbol-width"]))["source"],
        "default"
    );
}

#[test]
fn config_set_refuses_bad_values_and_unknown_keys_with_exit_1() {
    let e = Env::new();
    let o = e.run(&["config", "set", "symbol-width", "wide"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("is invalid"), "{}", err(&o));
    assert!(!e.config.exists(), "do not create the directory when refused");

    let o = e.run(&["config", "set", "no-such-key", "x"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("no such setting"));

    // With --json, errors are JSON too.
    let o = e.run(&["--json", "config", "set", "voice-size", "huge"]);
    assert_eq!(o.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert!(v["error"].as_str().unwrap().contains("voice-size"));
}

#[test]
fn config_set_joins_a_list_written_as_separate_words() {
    let e = Env::new();
    let o = e.run(&["config", "set", "speech-engines", "doubao", "local"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(read(&e.config, "speech-engines"), "doubao,sensevoice\n");
}

#[test]
fn config_list_covers_every_setting() {
    let e = Env::new();
    let v = json(&e.run(&["--json", "config", "list"]));
    let keys: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    for key in [
        "voice-key",
        "symbol-width",
        "punctuation",
        "candidate-ui",
        "speech-engines",
        "speech-engines-continuous",
        "pinyin-engines",
        "toolbar",
    ] {
        assert!(keys.contains(&key), "{key}");
    }
    assert!(out(&e.run(&["config", "list"])).contains("symbol-width"));
}

#[test]
fn the_pinyin_shaping_settings_are_listed_set_and_refused_by_the_command_line() {
    // Decision 0072, F9: the same files the settings page writes.
    let e = Env::new();
    let v = json(&e.run(&["--json", "config", "list"]));
    let row = |key: &str| v.as_array().unwrap().iter().find(|r| r["key"] == key).unwrap_or_else(|| panic!("{key} is not listed")).clone();
    assert_eq!(row("pinyin-fusion")["default"], "coverage-majority");
    assert!(row("pinyin-fusion")["expected"].as_str().unwrap().contains("anchor"));
    assert!(row("pinyin-fusion")["expected"].as_str().unwrap().contains("weighted"));
    for key in ["pinyin-fusion-weights", "pinyin-lexicon", "pinyin-lexicon-inject", "pinyin-lexicon-correct", "pinyin-context-rerank"] {
        row(key);
    }
    let o = e.run(&["config", "set", "pinyin-fusion", "Anchor"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(read(&e.config, "pinyin-fusion"), "anchor\n");
    assert_eq!(json(&e.run(&["--json", "config", "get", "pinyin-fusion"]))["value"], "anchor");

    let o = e.run(&["config", "set", "pinyin-lexicon-inject", "everything"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("is invalid"), "{}", err(&o));
    assert!(!e.config.join("pinyin-lexicon-inject").exists(), "a refused value leaves no file");
    assert!(e.run(&["config", "set", "pinyin-lexicon-inject", "prefix"]).status.success());
    assert_eq!(read(&e.config, "pinyin-lexicon-inject"), "prefix\n");
    assert!(e.run(&["config", "unset", "pinyin-fusion"]).status.success());
    assert!(!e.config.join("pinyin-fusion").exists());

    // The weights of the `weighted` strategy: `engine=number`, canonical on write, refused when malformed or out of range.
    let o = e.run(&["config", "set", "pinyin-fusion-weights", "wanxiang=2.0, doubao=0.5"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(read(&e.config, "pinyin-fusion-weights"), "wanxiang=2,doubao=0.5\n");
    for bad in ["wanxiang", "wanxiang=0", "wanxiang=11", "wanxiang=1,wanxiang=2"] {
        let o = e.run(&["config", "set", "pinyin-fusion-weights", bad]);
        assert_eq!(o.status.code(), Some(1), "{bad}");
    }
    assert_eq!(read(&e.config, "pinyin-fusion-weights"), "wanxiang=2,doubao=0.5\n", "a refused value keeps the file");
    assert!(e.run(&["config", "set", "pinyin-fusion", "weighted"]).status.success());
    assert_eq!(read(&e.config, "pinyin-fusion"), "weighted\n");
}

#[test]
fn voice_hotword_add_list_remove() {
    let e = Env::new();
    assert!(e.run(&["voice-hotword", "add", "拼说"]).status.success());
    assert_eq!(read(&e.vocab, "hotwords/cli.txt"), "拼说\n");

    let again = e.run(&["--json", "voice-hotword", "add", "拼说"]);
    assert!(again.status.success());
    assert_eq!(json(&again)["changed"], false);

    let list = json(&e.run(&["--json", "voice-hotword", "list"]));
    assert_eq!(list[0]["word"], "拼说");

    assert!(e.run(&["voice-hotword", "remove", "拼说"]).status.success());
    assert_eq!(read(&e.vocab, "hotwords/cli.txt"), "");
    let missing = e.run(&["voice-hotword", "remove", "拼说"]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn voice_hotword_with_a_space_is_refused() {
    let e = Env::new();
    let o = e.run(&["voice-hotword", "add", "两 个"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(!e.vocab.exists());
}

#[test]
fn voice_hotwords_and_terms_are_kept_apart() {
    let e = Env::new();
    assert!(e.run(&["voice-hotword", "add", "拼说"]).status.success());
    assert!(e
        .run(&["voice-term", "add", "拼说", "频说"])
        .status
        .success());
    assert_eq!(read(&e.vocab, "hotwords/cli.txt"), "拼说\n");
    assert_eq!(read(&e.vocab, "voice-terms/cli.txt"), "拼说 | 频说\n");
    assert!(e.run(&["voice-hotword", "remove", "拼说"]).status.success());
    assert_eq!(read(&e.vocab, "voice-terms/cli.txt"), "拼说 | 频说\n");
}

#[test]
fn term_add_warns_about_ambiguity_and_removes() {
    let e = Env::new();
    assert!(e
        .run(&["voice-term", "add", "HagiCode", "哈基扣"])
        .status
        .success());
    let o = e.run(&["--json", "voice-term", "add", "哈基码", "哈基扣"]);
    assert!(o.status.success());
    assert_eq!(json(&o)["ambiguous"][0]["also_maps_to"], "HagiCode");
    assert!(out(&e.run(&["voice-term", "add", "哈基码", "哈基扣x"])).contains("added"));

    let list = json(&e.run(&["--json", "voice-term", "list"]));
    assert_eq!(list.as_array().unwrap().len(), 3);

    assert!(e
        .run(&["voice-term", "remove", "HagiCode"])
        .status
        .success());
    assert!(e
        .run(&["voice-term", "remove", "哈基码", "哈基扣"])
        .status
        .success());
    assert_eq!(read(&e.vocab, "voice-terms/cli.txt"), "哈基码 | 哈基扣x\n");
    assert_eq!(
        e.run(&["voice-term", "remove", "没有"]).status.code(),
        Some(1)
    );
}

#[test]
fn paths_reports_the_given_directories() {
    let e = Env::new();
    let v = json(&e.run(&["--json", "paths"]));
    assert_eq!(v["config"], e.config.display().to_string());
    assert_eq!(v["vocabulary"], e.vocab.display().to_string());
    assert_eq!(v["lexicon"], e.lexicon.display().to_string());
    assert_eq!(v["audio"], e.audio.display().to_string());
    assert_eq!(v["images"], e.images.display().to_string());
    assert_eq!(v["themes"], e.config.join("themes").display().to_string());
}

/// Custom colour themes (decision 0073): files in `<config>/themes/` are listed and accepted by `config set` as soon as they exist, no restart.
#[test]
fn custom_theme_files_are_listed_and_accepted_by_config_set() {
    let e = Env::new();
    let v = json(&e.run(&["--json", "theme", "list"]));
    let ids = |v: &serde_json::Value| v["themes"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(ids(&v), ["dai", "indigo", "amber", "rouge", "moss"]);
    assert_eq!(v["themes"][0]["dark"]["surface"], "#1b2628");
    assert_eq!(e.run(&["config", "set", "candidate-theme", "nord"]).status.code(), Some(1), "no such theme yet");

    let dir = e.config.join("themes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("nord.json"),
        r##"{"name": "北境", "dark": {"surface": "#2e3440", "text": "#eceff4", "accent": "#88c0d0"}, "light": {"surface": "#eceff4", "text": "#2e3440", "accent": "#5e81ac"}}"##,
    )
    .unwrap();
    std::fs::write(dir.join("dai.json"), "{}").unwrap();
    let v = json(&e.run(&["--json", "theme", "list"]));
    assert_eq!(ids(&v).last().map(String::as_str), Some("nord"));
    assert_eq!(v["themes"][5]["builtin"], false);
    assert_eq!(v["themes"][5]["name"], "北境");
    let problems = v["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "a file that reuses a built-in id is skipped: {problems:?}");
    assert!(problems[0]["file"].as_str().unwrap().ends_with("dai.json"));

    assert!(e.run(&["config", "set", "candidate-theme", "nord"]).status.success());
    assert_eq!(std::fs::read_to_string(e.config.join("candidate-theme")).unwrap().trim(), "nord");
}

/// The theme site's index (decision 0075), read from a local file so the test needs no network.
#[test]
fn themes_from_the_theme_index_are_searched_installed_used_and_removed() {
    let e = Env::new();
    let index = e.config.parent().unwrap().join("themes-index.json");
    std::fs::write(
        &index,
        r##"{"format": "pinshuo-theme-index", "version": 1, "site": "https://example.test/", "themes": [
            {"id": "wechat", "name": "微信", "nameEn": "WeChat", "hue": "green", "theme": {"name": "微信", "dark": {"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}, "light": {"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}},
            {"id": "qq", "name": "QQ", "nameEn": "QQ", "hue": "blue", "theme": {"name": "QQ", "dark": {"surface": "#141a22", "text": "#e6edf5", "accent": "#3aa0ff"}, "light": {"surface": "#f3f7fb", "text": "#141a22", "accent": "#0b7ad6"}}},
            {"id": "dai", "theme": {}}
        ]}"##,
    )
    .unwrap();
    let idx = index.to_str().unwrap();
    let v = json(&e.run(&["--json", "theme", "search", "绿", "--index", idx]));
    assert_eq!(v["total"], 2);
    assert_eq!(v["themes"].as_array().unwrap().len(), 1);
    assert_eq!((v["themes"][0]["id"].as_str(), v["themes"][0]["status"].as_str()), (Some("wechat"), Some("available")));
    assert_eq!(v["skipped"][0]["id"], "dai", "a built-in id in the index is skipped");

    assert_eq!(e.run(&["theme", "install", "nope", "--index", idx]).status.code(), Some(1));
    assert_eq!(e.run(&["theme", "install", "wechat", "qq", "--use", "--index", idx]).status.code(), Some(1), "--use takes one id");
    assert!(!e.config.join("themes").exists(), "a refused install writes nothing");

    let v = json(&e.run(&["--json", "theme", "install", "wechat", "--use", "--index", idx]));
    assert_eq!(v["candidateTheme"], "wechat");
    let file = std::fs::read_to_string(e.config.join("themes/wechat.json")).unwrap();
    assert!(file.starts_with("{\n  \"name\": \"微信\",\n  \"dark\": { \"surface\": \"#191919\""), "{file}");
    assert_eq!(std::fs::read_to_string(e.config.join("candidate-theme")).unwrap().trim(), "wechat");
    let v = json(&e.run(&["--json", "theme", "search", "--index", idx]));
    assert_eq!(v["themes"][0]["status"], "installed");
    assert_eq!(v["themes"][1]["status"], "available");

    let v = json(&e.run(&["--json", "theme", "remove", "wechat"]));
    assert_eq!(v["wasCurrent"], true);
    assert!(!e.config.join("themes/wechat.json").exists());
    assert_eq!(e.run(&["theme", "remove", "wechat"]).status.code(), Some(1));
    assert_eq!(e.run(&["theme", "remove", "dai"]).status.code(), Some(1));
}

/// Retained speech audio (decision 0056). The files are stand-ins: the commands only need the layout the Gateway writes.
mod voice_audio {
    use super::*;

    fn put(e: &Env, day: &str, id: &str, bytes: usize) {
        let dir = e.audio.join(day);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.opus")), vec![0u8; bytes]).unwrap();
    }

    fn filled() -> Env {
        let e = Env::new();
        put(&e, "2026-12-17", "20261217T100000Z-11111111", 1024);
        put(&e, "2026-12-18", "20261218T100000Z-22222222", 2048);
        put(&e, "2026-12-19", "20261219T100000Z-33333333", 4096);
        e
    }

    #[test]
    fn an_empty_or_missing_store_lists_nothing() {
        let e = Env::new();
        let o = e.run(&["--json", "voice-audio", "list"]);
        assert!(o.status.success(), "{}", err(&o));
        let v = json(&o);
        assert_eq!(v["summary"]["utterances"], 0);
        assert_eq!(v["entries"].as_array().unwrap().len(), 0);
        let o = e.run(&["--json", "voice-audio", "path"]);
        assert_eq!(json(&o)["exists"], false);
    }

    #[test]
    fn list_shows_each_utterance_and_a_summary() {
        let e = filled();
        let v = json(&e.run(&["--json", "voice-audio", "list"]));
        let ids: Vec<_> = v["entries"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["20261217T100000Z-11111111", "20261218T100000Z-22222222", "20261219T100000Z-33333333"]);
        assert_eq!((v["summary"]["utterances"].as_u64(), v["summary"]["bytes"].as_u64()), (Some(3), Some(7168)));
        assert_eq!(v["entries"][0]["bytes"], 1024);
        // Not Ogg Opus, so there is no length to read.
        assert!(v["entries"][0]["duration_ms"].is_null());

        let text = out(&e.run(&["voice-audio", "list", "--since", "2026-12-18"]));
        assert!(text.contains("20261219T100000Z-33333333	?	4.0 KiB"), "{text}");
        assert!(!text.contains("20261217"), "{text}");
        assert_eq!(text.lines().last(), Some("2 retained, 0.0s of speech, 6.0 KiB"), "{text}");

        let v = json(&e.run(&["--json", "voice-audio", "list", "--limit", "1"]));
        assert_eq!(v["entries"].as_array().unwrap().len(), 1);
        assert_eq!(v["entries"][0]["id"], "20261219T100000Z-33333333", "the newest is kept");
        assert_eq!(v["summary"]["utterances"], 3, "the summary counts all that match");
    }

    #[test]
    fn a_bad_day_is_refused() {
        let e = filled();
        let o = e.run(&["voice-audio", "list", "--day", "yesterday"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("--day must be a day like 2026-12-19"), "{}", err(&o));
    }

    #[test]
    fn export_copies_and_leaves_the_store_alone() {
        let e = filled();
        let dest = e._tmp.path().join("out");
        let o = e.run(&["--json", "voice-audio", "export", dest.to_str().unwrap(), "--day", "2026-12-19"]);
        assert!(o.status.success(), "{}", err(&o));
        assert_eq!(json(&o)["copied"], 1);
        assert_eq!(std::fs::read(dest.join("2026-12-19/20261219T100000Z-33333333.opus")).unwrap().len(), 4096);
        assert!(!dest.join("2026-12-18").exists());
        assert_eq!(json(&e.run(&["--json", "voice-audio", "list"]))["summary"]["utterances"], 3);
    }

    #[test]
    fn clear_needs_a_target_and_yes_and_then_only_removes_what_was_asked() {
        let e = filled();
        // Nothing named.
        let o = e.run(&["voice-audio", "clear", "--yes"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("say what to clear"), "{}", err(&o));
        // Both a selection and --all.
        assert_eq!(e.run(&["voice-audio", "clear", "--all", "--day", "2026-12-19", "--yes"]).status.code(), Some(1));
        // No --yes: says what would happen and deletes nothing.
        let o = e.run(&["voice-audio", "clear", "--before", "2026-12-19"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("would delete 2 utterances (3.0 KiB); add --yes"), "{}", err(&o));
        assert_eq!(json(&e.run(&["--json", "voice-audio", "list"]))["summary"]["utterances"], 3);
        // With --yes.
        let o = e.run(&["--json", "voice-audio", "clear", "--before", "2026-12-19", "--yes"]);
        assert!(o.status.success(), "{}", err(&o));
        assert_eq!((json(&o)["deleted"].as_u64(), json(&o)["bytes"].as_u64()), (Some(2), Some(3072)));
        assert!(!e.audio.join("2026-12-17").exists());
        assert_eq!(json(&e.run(&["--json", "voice-audio", "list"]))["summary"]["utterances"], 1);
        let o = e.run(&["--json", "voice-audio", "clear", "--all", "--yes"]);
        assert_eq!(json(&o)["deleted"], 1);
        assert_eq!(json(&e.run(&["--json", "voice-audio", "list"]))["summary"]["utterances"], 0);
    }

    #[test]
    fn clear_leaves_files_that_are_not_the_stores() {
        let e = filled();
        std::fs::create_dir_all(e.audio.join("notes")).unwrap();
        std::fs::write(e.audio.join("notes/keep.opus"), b"x").unwrap();
        std::fs::write(e.audio.join("2026-12-19/readme.txt"), b"x").unwrap();
        assert!(e.run(&["voice-audio", "clear", "--all", "--yes"]).status.success());
        assert!(e.audio.join("notes/keep.opus").exists());
        assert!(e.audio.join("2026-12-19/readme.txt").exists());
    }
}

#[test]
fn lexicon_add_list_adjust_remove() {
    let e = Env::new();
    assert_eq!(out(&e.run(&["lexicon", "list"])).trim(), "");
    let o = e.run(&["--json", "lexicon", "add", "Pin'Shuo", "拼说"]);
    assert!(o.status.success(), "{}", err(&o));
    let v = json(&o);
    assert_eq!(v["letters"], "pinshuo");
    assert_eq!(v["count"], 5);
    assert_eq!(v["created"], true);

    // Adding the same entry again adjusts its count.
    let v = json(&e.run(&[
        "--json", "lexicon", "add", "pinshuo", "拼说", "--count", "9",
    ]));
    assert_eq!(v["created"], false);
    assert_eq!(v["previous_count"], 5);
    e.run(&["lexicon", "add", "ceshi", "测试", "--count", "2"]);

    let v = json(&e.run(&["--json", "lexicon", "list"]));
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["letters"], "ceshi");
    assert_eq!(rows[1]["text"], "拼说");
    assert_eq!(rows[1]["count"], 9);
    assert!(out(&e.run(&["lexicon", "list"])).contains("pinshuo\t拼说\t9\t"));
    // The file header is the version line the Gateway recognizes.
    assert!(read(e.lexicon.parent().unwrap(), "lexicon.jsonl").starts_with("{\"v\":1}\n"));

    let o = e.run(&["lexicon", "remove", "拼说", "--letters", "pinsuo"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(e.run(&["lexicon", "remove", "拼说"]).status.success());
    assert_eq!(
        json(&e.run(&["--json", "lexicon", "list"]))
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn lexicon_import_adds_new_raises_low_and_keeps_higher_counts() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说", "--count", "9"]);
    e.run(&["lexicon", "add", "ceshi", "测试", "--count", "1"]);
    let file = e._tmp.path().join("words.txt");
    std::fs::write(&file, "# 来自仓库\n拼说 pin shuo\n测试 ce'shi\n热词 reci\n").unwrap();
    let f = file.to_str().unwrap();

    // A dry run writes nothing.
    let v = json(&e.run(&["--json", "lexicon", "import", f, "--dry-run"]));
    assert_eq!(
        (
            v["created"].as_u64(),
            v["raised"].as_u64(),
            v["unchanged"].as_u64()
        ),
        (Some(1), Some(1), Some(1))
    );
    assert_eq!(v["dry_run"], true);
    assert_eq!(
        json(&e.run(&["--json", "lexicon", "list"]))
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let v = json(&e.run(&["--json", "lexicon", "import", f]));
    assert_eq!(v["count"], 3);
    assert_eq!(v["via"], "file");
    let rows = json(&e.run(&["--json", "lexicon", "list"]));
    let count = |t: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["text"] == t)
            .unwrap()["count"]
            .as_u64()
    };
    assert_eq!(count("拼说"), Some(9), "用户的次数不被改低");
    assert_eq!(count("测试"), Some(3));
    assert_eq!(count("热词"), Some(3));

    // Import again: nothing changes.
    let v = json(&e.run(&["--json", "lexicon", "import", f]));
    assert_eq!(
        (
            v["created"].as_u64(),
            v["raised"].as_u64(),
            v["unchanged"].as_u64()
        ),
        (Some(0), Some(0), Some(3))
    );
}

#[test]
fn lexicon_import_refuses_the_whole_file_on_a_bad_line_or_count() {
    let e = Env::new();
    let file = e._tmp.path().join("bad.txt");
    std::fs::write(&file, "拼说 pinshuo\n只有词\n").unwrap();
    let f = file.to_str().unwrap();
    let o = e.run(&["lexicon", "import", f]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("line 2"), "{}", err(&o));
    assert!(!e.lexicon.exists(), "一条都不写");
    for count in ["0", "5"] {
        let o = e.run(&["lexicon", "import", f, "--count", count]);
        assert_eq!(o.status.code(), Some(1), "{count}");
    }
    assert_eq!(
        e.run(&["lexicon", "import", "/nonexistent/x.txt"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn lexicon_refuses_bad_entries_and_clear_needs_yes() {
    let e = Env::new();
    for args in [
        ["lexicon", "add", "pinshuo", "pinshuo"],
        ["lexicon", "add", "pinshuo", "拼"],
        ["lexicon", "add", "pin1shuo", "拼说"],
    ] {
        let o = e.run(&args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
    }
    assert_eq!(
        e.run(&["lexicon", "add", "pinshuo", "拼说", "--count", "0"])
            .status
            .code(),
        Some(1)
    );
    assert!(!e.lexicon.exists());

    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let o = e.run(&["lexicon", "clear"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--yes"));
    assert!(e.run(&["lexicon", "clear", "--yes"]).status.success());
    assert!(out(&e.run(&["lexicon", "list"])).trim().is_empty());
}

#[test]
fn lexicon_writes_are_refused_while_the_gateway_holds_the_lock() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let mut lock = e.lexicon.as_os_str().to_owned();
    lock.push(".lock");
    let gateway = std::fs::File::open(&lock).unwrap();
    gateway.lock().unwrap();
    let before = std::fs::read_to_string(&e.lexicon).unwrap();
    for args in [
        vec!["lexicon", "add", "ceshi", "测试"],
        vec!["lexicon", "remove", "拼说"],
        vec!["lexicon", "clear", "--yes"],
    ] {
        let o = e.run(&args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(err(&o).contains("Gateway"), "{}", err(&o));
    }
    // Reads are unaffected; the file did not change.
    assert!(out(&e.run(&["lexicon", "list"])).contains("拼说"));
    assert_eq!(std::fs::read_to_string(&e.lexicon).unwrap(), before);
    drop(gateway);
    assert!(e.run(&["lexicon", "clear", "--yes"]).status.success());
}

#[test]
fn without_any_directory_the_error_says_what_to_set() {
    let o = Command::new(env!("CARGO_BIN_EXE_pinshuo"))
        .args(["config", "get", "toolbar"])
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .env_remove("APPDATA")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--config-dir"), "{}", err(&o));
}

// ---------------------------------------------------------------------------
// The personal pinyin lexicon is handed to the Gateway through the management service (decision 0041). The Gateway side is covered by the gateway tests,
// here a fake management service checks the command-line side: whether it goes through the Gateway, how it falls back, and what it prints.
// ---------------------------------------------------------------------------

mod gateway {
    use super::*;
    use pinshuo_proto::admin::admin_service_server::{AdminService, AdminServiceServer};
    use pinshuo_proto::admin::{
        engine_list_response, engine_restart_response, EngineEntries, EngineEntry,
        EngineListRequest, EngineListResponse, EngineRestartRequest, EngineRestartResponse,
        EngineRestarted,
    };
    use pinshuo_proto::admin::{
        lexicon_clear_response, lexicon_list_response, lexicon_remove_response,
        lexicon_upsert_response, AdminError, AdminErrorCode, LexiconClearRequest,
        LexiconClearResponse, LexiconEntries, LexiconEntry, LexiconListRequest,
        LexiconListResponse, LexiconRemoveRequest, LexiconRemoveResponse, LexiconRemoved,
        LexiconUpsertRequest, LexiconUpsertResponse, LexiconUpserted,
    };
    use std::sync::{Arc, Mutex};
    use tonic::{Request, Response, Status};

    type Rows = Arc<Mutex<Vec<(String, String, u32)>>>;

    #[derive(Clone)]
    struct Fake {
        enabled: bool,
        rows: Rows,
    }

    fn disabled() -> AdminError {
        AdminError {
            code: AdminErrorCode::LexiconDisabled as i32,
            message: "off".into(),
        }
    }

    #[tonic::async_trait]
    impl AdminService for Fake {
        async fn lexicon_list(
            &self,
            _: Request<LexiconListRequest>,
        ) -> Result<Response<LexiconListResponse>, Status> {
            let outcome = if self.enabled {
                lexicon_list_response::Outcome::Result(LexiconEntries {
                    entries: self
                        .rows
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(l, t, c)| LexiconEntry {
                            letters: l.clone(),
                            text: t.clone(),
                            count: *c,
                            last_used: 0,
                        })
                        .collect(),
                    persisted: true,
                })
            } else {
                lexicon_list_response::Outcome::Error(disabled())
            };
            Ok(Response::new(LexiconListResponse {
                outcome: Some(outcome),
            }))
        }

        async fn lexicon_upsert(
            &self,
            request: Request<LexiconUpsertRequest>,
        ) -> Result<Response<LexiconUpsertResponse>, Status> {
            let r = request.into_inner();
            let outcome = if self.enabled {
                let mut rows = self.rows.lock().unwrap();
                let previous = rows
                    .iter_mut()
                    .find(|(l, t, _)| *l == r.letters && *t == r.text);
                let result = match previous {
                    Some(row) => {
                        let old = row.2;
                        row.2 = r.count;
                        LexiconUpserted {
                            letters: r.letters,
                            created: false,
                            previous_count: old,
                        }
                    }
                    None => {
                        rows.push((r.letters.clone(), r.text, r.count));
                        LexiconUpserted {
                            letters: r.letters,
                            created: true,
                            previous_count: 0,
                        }
                    }
                };
                lexicon_upsert_response::Outcome::Result(result)
            } else {
                lexicon_upsert_response::Outcome::Error(disabled())
            };
            Ok(Response::new(LexiconUpsertResponse {
                outcome: Some(outcome),
            }))
        }

        async fn lexicon_remove(
            &self,
            request: Request<LexiconRemoveRequest>,
        ) -> Result<Response<LexiconRemoveResponse>, Status> {
            let r = request.into_inner();
            let outcome = if self.enabled {
                let mut rows = self.rows.lock().unwrap();
                let before = rows.len();
                rows.retain(|(l, t, _)| {
                    !(*t == r.text && r.letters.as_ref().is_none_or(|w| w == l))
                });
                match before - rows.len() {
                    0 => lexicon_remove_response::Outcome::Error(AdminError {
                        code: AdminErrorCode::NotFound as i32,
                        message: "none".into(),
                    }),
                    n => lexicon_remove_response::Outcome::Result(LexiconRemoved {
                        removed: n as u32,
                    }),
                }
            } else {
                lexicon_remove_response::Outcome::Error(disabled())
            };
            Ok(Response::new(LexiconRemoveResponse {
                outcome: Some(outcome),
            }))
        }

        // Engines: wanxiang is wired to the supervisor; qingjian is registered but not wired.
        async fn engine_list(
            &self,
            _: Request<EngineListRequest>,
        ) -> Result<Response<EngineListResponse>, Status> {
            let engine = |id: &str, supervised: bool| EngineEntry {
                id: id.into(),
                registered: true,
                healthy: true,
                supervised,
                restarts: if supervised { 2 } else { 0 },
                uptime_s: if supervised { 3 * 3600 + 5 * 60 } else { 0 },
            };
            Ok(Response::new(EngineListResponse {
                outcome: Some(engine_list_response::Outcome::Result(EngineEntries {
                    engines: vec![engine("qingjian", false), engine("wanxiang", true)],
                })),
            }))
        }

        async fn engine_restart(
            &self,
            request: Request<EngineRestartRequest>,
        ) -> Result<Response<EngineRestartResponse>, Status> {
            let outcome = match request.into_inner().id.as_str() {
                "wanxiang" => {
                    engine_restart_response::Outcome::Result(EngineRestarted { restarts: 3 })
                }
                "qingjian" => engine_restart_response::Outcome::Error(AdminError {
                    code: AdminErrorCode::EngineUnsupervised as i32,
                    message: "引擎 qingjian 没有接入监督程序".into(),
                }),
                _ => engine_restart_response::Outcome::Error(AdminError {
                    code: AdminErrorCode::EngineNotFound as i32,
                    message: "没有这个引擎".into(),
                }),
            };
            Ok(Response::new(EngineRestartResponse {
                outcome: Some(outcome),
            }))
        }

        async fn lexicon_clear(
            &self,
            _: Request<LexiconClearRequest>,
        ) -> Result<Response<LexiconClearResponse>, Status> {
            let outcome = if self.enabled {
                let mut rows = self.rows.lock().unwrap();
                let n = rows.len();
                rows.clear();
                lexicon_clear_response::Outcome::Result(LexiconRemoved { removed: n as u32 })
            } else {
                lexicon_clear_response::Outcome::Error(disabled())
            };
            Ok(Response::new(LexiconClearResponse {
                outcome: Some(outcome),
            }))
        }
    }

    /// Starts a fake management service on a Unix socket in a temporary directory and returns the address `--gateway` needs. The service runs on a background thread until the process ends.
    fn serve(e: &Env, enabled: bool) -> (String, Rows) {
        let socket = e._tmp.path().join("gateway.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let rows = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            enabled,
            rows: rows.clone(),
        };
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                    tonic::transport::Server::builder()
                        .add_service(AdminServiceServer::new(fake))
                        .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(
                            listener,
                        ))
                        .await
                        .unwrap();
                });
        });
        (format!("unix:{}", socket.display()), rows)
    }

    #[test]
    fn engine_list_shows_what_the_gateway_reports() {
        let e = Env::new();
        let (addr, _) = serve(&e, true);
        let v = json(&e.run(&["--gateway", &addr, "--json", "engine", "list"]));
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert_eq!(v[1]["id"], "wanxiang");
        assert_eq!(v[1]["supervised"], true);
        assert_eq!(v[1]["restarts"], 2);
        assert_eq!(v[1]["uptime_s"], 3 * 3600 + 5 * 60);
        assert_eq!(v[0]["supervised"], false);
        let o = e.run(&["--gateway", &addr, "engine", "list"]);
        assert!(o.status.success(), "{}", err(&o));
        let text = out(&o);
        assert!(
            text.contains("wanxiang\tyes\tyes\tyes\t2\t3 h 5 min"),
            "{text}"
        );
        assert!(text.contains("qingjian\tyes\tyes\tno\t-\t-"), "{text}");
    }

    #[test]
    fn engine_restart_reports_the_count_and_refuses_with_the_reason() {
        let e = Env::new();
        let (addr, _) = serve(&e, true);
        let run = |args: &[&str]| {
            let mut all = vec!["--gateway", addr.as_str(), "--json"];
            all.extend_from_slice(args);
            e.run(&all)
        };
        let v = json(&run(&["engine", "restart", "wanxiang"]));
        assert_eq!(
            (v["restarted"].as_bool(), v["restarts"].as_u64()),
            (Some(true), Some(3))
        );
        let o = run(&["engine", "restart", "qingjian"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("没有接入监督程序"), "{}", err(&o));
        assert!(err(&o).contains("image rebuilt"), "{}", err(&o));
        let o = run(&["engine", "restart", "nope"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("没有这个引擎"), "{}", err(&o));
    }

    #[test]
    fn engine_commands_need_a_reachable_gateway_and_refuse_offline() {
        let e = Env::new();
        let dead = format!("unix:{}", e._tmp.path().join("nobody.sock").display());
        let o = e.run(&["--gateway", &dead, "engine", "list"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("cannot connect to the Gateway"), "{}", err(&o));
        let o = e.run(&["--offline", "engine", "restart", "wanxiang"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("--offline"), "{}", err(&o));
        // Also say so clearly when there is no address to find, rather than falling back to editing the file.
        let o = e.run(&["engine", "list"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("cannot find the Gateway address"), "{}", err(&o));
    }

    #[test]
    fn commands_go_to_the_running_gateway_and_never_touch_the_file() {
        let e = Env::new();
        let (addr, rows) = serve(&e, true);
        let run = |args: &[&str]| {
            let mut all = vec!["--gateway", addr.as_str(), "--json"];
            all.extend_from_slice(args);
            e.run(&all)
        };
        let v = json(&run(&["lexicon", "add", "Pin'Shuo", "拼说"]));
        assert_eq!(
            (v["via"].as_str(), v["created"].as_bool()),
            (Some("gateway"), Some(true))
        );
        assert_eq!(
            rows.lock().unwrap().as_slice(),
            [("pinshuo".to_string(), "拼说".to_string(), 5)]
        );
        let v = json(&run(&["lexicon", "add", "pinshuo", "拼说", "--count", "9"]));
        assert_eq!(
            (v["created"].as_bool(), v["previous_count"].as_u64()),
            (Some(false), Some(5))
        );
        let list = json(&run(&["lexicon", "list"]));
        assert_eq!(list[0]["text"], "拼说");
        assert_eq!(list[0]["count"], 9);
        let o = run(&["lexicon", "remove", "不存在"]);
        assert_eq!(o.status.code(), Some(1));
        assert_eq!(json(&run(&["lexicon", "remove", "拼说"]))["removed"], 1);
        run(&["lexicon", "add", "ceshi", "测试"]);
        assert_eq!(json(&run(&["lexicon", "clear", "--yes"]))["removed"], 1);
        // The lexicon file was never touched throughout.
        assert!(!e.lexicon.exists());
    }

    #[test]
    fn a_gateway_without_the_lexicon_falls_back_to_the_file_and_says_so() {
        let e = Env::new();
        let (addr, rows) = serve(&e, false);
        let v = json(&e.run(&[
            "--gateway",
            &addr,
            "--json",
            "lexicon",
            "add",
            "pinshuo",
            "拼说",
        ]));
        assert_eq!(v["via"], "file");
        assert!(v["note"].as_str().unwrap().contains("lexicon"), "{v}");
        assert!(rows.lock().unwrap().is_empty());
        assert!(read(e.lexicon.parent().unwrap(), "lexicon.jsonl").contains("拼说"));
        let text = out(&e.run(&["--gateway", &addr, "lexicon", "remove", "拼说"]));
        assert!(text.contains("using the lexicon file"), "{text}");
    }

    #[test]
    fn an_unreachable_gateway_falls_back_to_the_file_and_offline_skips_it() {
        let e = Env::new();
        let dead = format!("unix:{}", e._tmp.path().join("nobody.sock").display());
        let v = json(&e.run(&[
            "--gateway",
            &dead,
            "--json",
            "lexicon",
            "add",
            "pinshuo",
            "拼说",
        ]));
        assert_eq!(v["via"], "file");
        let (addr, rows) = serve(&e, true);
        let v = json(&e.run(&[
            "--gateway",
            &addr,
            "--offline",
            "--json",
            "lexicon",
            "add",
            "ceshi",
            "测试",
        ]));
        assert_eq!(v["via"], "file");
        assert!(rows.lock().unwrap().is_empty(), "--offline 不连 Gateway");
    }

    #[test]
    fn a_badly_written_gateway_address_is_an_error_not_a_silent_fallback() {
        let e = Env::new();
        let o = e.run(&[
            "--gateway",
            "localhost:1",
            "lexicon",
            "add",
            "pinshuo",
            "拼说",
        ]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("127.0.0.1"), "{}", err(&o));
        assert!(!e.lexicon.exists());
    }
}

/// Exports `e`'s lexicon to a file beside its lexicon file (ADR 0061, phase 2) and returns the path.
fn export_file(e: &Env, name: &str) -> std::path::PathBuf {
    let path = e.lexicon.with_file_name(name);
    let o = e.run(&["lexicon", "export", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    path
}

#[test]
fn export_then_dry_run_merge_of_a_second_device_reports_counts_only() {
    let a = Env::new();
    assert!(a
        .run(&["lexicon", "add", "pinshuo", "拼说", "--count", "3"])
        .status
        .success());
    let file = export_file(&a, "a.export.json");

    let b = Env::new();
    assert!(b
        .run(&["lexicon", "add", "ceshi", "测试", "--count", "2"])
        .status
        .success());
    let before = std::fs::read(&b.lexicon).unwrap();

    let o = b.run(&["--json", "lexicon", "merge", "--dry-run", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let v = json(&o);
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["written"], false);
    assert_eq!(v["files"], 1);
    assert_eq!(v["added"], 1);
    assert_eq!(v["raised"], 0);
    assert_eq!(v["added_back"], 0);
    assert_eq!(v["rejected"], 0);
    assert_eq!(v["evicted"], 0);
    assert_eq!(v["capacity"], 5000);
    // Counts only: no learned word, letters or device text on either stream.
    for text in [out(&o), err(&o)] {
        for word in ["拼说", "pinshuo", "测试", "ceshi"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
    }
    // Nothing written: not the view, and no sync state file either.
    assert_eq!(std::fs::read(&b.lexicon).unwrap(), before);
    assert!(!b.lexicon.with_file_name("lexicon.sync.json").exists());

    // Text mode: one line of counts.
    let o = b.run(&["lexicon", "merge", "--dry-run", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).starts_with("Dry run, nothing written: from 1 file(s), 1 rows added, 0 added back, 0 raised"),
        "{}",
        out(&o)
    );
}

#[test]
fn a_row_removed_here_comes_back_from_a_peer_that_still_holds_it() {
    // The removal is recorded when this device exports (the sync state learns the row then).
    let a = Env::new();
    a.run(&["lexicon", "add", "pinshuo", "拼说"]);
    export_file(&a, "a0.export.json");
    let b = Env::new();
    b.run(&["lexicon", "add", "pinshuo", "拼说"]);
    assert!(a.run(&["lexicon", "remove", "拼说"]).status.success());
    let a_file = export_file(&a, "a.export.json");
    let b_file = export_file(&b, "b.export.json");

    // b still holds the word, so merging b's export on a adds it back, and it is counted once.
    let o = a.run(&["--json", "lexicon", "merge", "--dry-run", b_file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let v = json(&o);
    assert_eq!(
        (v["added"].as_u64(), v["added_back"].as_u64(), v["raised"].as_u64()),
        (Some(0), Some(1), Some(0))
    );
    // a's own export carries its deletion but no copy of the word: merging it back changes nothing.
    let o = a.run(&["--json", "lexicon", "merge", "--dry-run", a_file.to_str().unwrap()]);
    let v = json(&o);
    assert_eq!((v["added"].as_u64(), v["added_back"].as_u64()), (Some(0), Some(0)));
    // A dry run applies nothing: a still has no row.
    assert!(!out(&a.run(&["lexicon", "list"])).contains("拼说"));
}

#[test]
fn a_peers_removal_is_not_applied_by_a_dry_run() {
    let a = Env::new();
    a.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let b = Env::new();
    b.run(&["lexicon", "add", "pinshuo", "拼说"]);
    // b deletes the word and exports its deletion; a still holds the word.
    export_file(&b, "b0.export.json");
    assert!(b.run(&["lexicon", "remove", "拼说"]).status.success());
    let b_file = export_file(&b, "b.export.json");

    let o = a.run(&["--json", "lexicon", "merge", "--dry-run", b_file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let v = json(&o);
    assert_eq!(
        (v["added"].as_u64(), v["added_back"].as_u64(), v["raised"].as_u64()),
        (Some(0), Some(0), Some(0))
    );
    assert!(out(&a.run(&["lexicon", "list"])).contains("拼说"));
}

#[test]
fn a_row_removed_before_the_first_export_is_not_recorded_as_deleted() {
    // Known gap (ADR 0061 phase 2, gap 1): the sync state learns a row at export. A word added and removed before this device's
    // first export leaves no deletion record, so a peer's copy counts as added, not added back, and a bulk import adds it again.
    // These tests pin that until every local change writes the sync state.
    let a = Env::new();
    a.run(&["lexicon", "add", "pinshuo", "拼说"]);
    assert!(a.run(&["lexicon", "remove", "拼说"]).status.success());
    let b = Env::new();
    b.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let b_file = export_file(&b, "b.export.json");
    let o = a.run(&["--json", "lexicon", "merge", "--dry-run", b_file.to_str().unwrap()]);
    let v = json(&o);
    assert_eq!((v["added"].as_u64(), v["added_back"].as_u64()), (Some(1), Some(0)));

    let words = a.lexicon.with_file_name("daily.txt");
    std::fs::write(&words, "拼说 pin shuo\n").unwrap();
    let v = json(&a.run(&["--json", "lexicon", "import", words.to_str().unwrap()]));
    assert_eq!((v["created"].as_u64(), v["deleted_here"].as_u64()), (Some(1), Some(0)));
}

#[test]
fn a_local_import_does_not_bring_back_a_word_deleted_here_until_it_is_added_again() {
    let a = Env::new();
    a.run(&["lexicon", "add", "pinshuo", "拼说"]);
    // The export records the row; the removal after it is recorded by the next export or import.
    export_file(&a, "a0.export.json");
    assert!(a.run(&["lexicon", "remove", "拼说"]).status.success());
    let words = a.lexicon.with_file_name("daily.txt");
    std::fs::write(&words, "拼说 pin shuo\n测试 ce'shi\n").unwrap();
    let f = words.to_str().unwrap();

    // The daily job's import (dry run first): the deleted word is left out, the other one is added.
    let v = json(&a.run(&["--json", "lexicon", "import", f, "--dry-run"]));
    assert_eq!((v["created"].as_u64(), v["deleted_here"].as_u64()), (Some(1), Some(1)));
    let v = json(&a.run(&["--json", "lexicon", "import", f]));
    assert_eq!((v["created"].as_u64(), v["deleted_here"].as_u64()), (Some(1), Some(1)));
    let list = out(&a.run(&["lexicon", "list"]));
    assert!(!list.contains("拼说"), "{list}");
    assert!(list.contains("测试"), "{list}");

    // A manual add after the deletion brings the word back (a learn revives it).
    assert!(a.run(&["lexicon", "add", "pinshuo", "拼说"]).status.success());
    assert!(out(&a.run(&["lexicon", "list"])).contains("拼说"));
}

#[test]
fn export_and_dry_run_never_change_the_view_file() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说", "--count", "3"]);
    e.run(&["lexicon", "add", "ceshi", "测试"]);
    let before = std::fs::read(&e.lexicon).unwrap();

    // Export to standard output: the document is the output, so it must be valid JSON.
    let o = e.run(&["lexicon", "export"]);
    assert!(o.status.success(), "{}", err(&o));
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["format"], "pinshuo-lexicon-export");
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["rows"].as_array().unwrap().len(), 2);
    assert_eq!(std::fs::read(&e.lexicon).unwrap(), before);

    // Merging this device's own export changes nothing and reports nothing new.
    let file = export_file(&e, "self.export.json");
    assert_eq!(std::fs::read(&e.lexicon).unwrap(), before);
    let o = e.run(&["--json", "lexicon", "merge", "--dry-run", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let v = json(&o);
    assert_eq!((v["added"].as_u64(), v["added_back"].as_u64(), v["raised"].as_u64()), (Some(0), Some(0), Some(0)));
    assert_eq!(std::fs::read(&e.lexicon).unwrap(), before);
}

#[test]
fn an_export_file_is_private_and_is_never_replaced_without_force() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let file = e.lexicon.with_file_name("x.export.json");
    let o = e.run(&["lexicon", "export", file.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).starts_with("exported 1 rows (1 live, 0 with a tombstone)"),
        "{}",
        out(&o)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let first = std::fs::read(&file).unwrap();

    let o = e.run(&["lexicon", "export", file.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--force"), "{}", err(&o));
    assert_eq!(std::fs::read(&file).unwrap(), first);

    let o = e.run(&["lexicon", "export", file.to_str().unwrap(), "--force"]);
    assert!(o.status.success(), "{}", err(&o));

    // The view file and the sync state file are never export targets.
    let view = e.lexicon.display().to_string();
    let o = e.run(&["lexicon", "export", &view, "--force"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("refusing"), "{}", err(&o));
    let sidecar = e.lexicon.with_file_name("lexicon.sync.json");
    let o = e.run(&["lexicon", "export", sidecar.to_str().unwrap(), "--force"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("refusing"), "{}", err(&o));
}

#[test]
fn a_corrupt_sync_state_file_leaves_the_view_intact_and_is_rebuilt() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let sidecar = e.lexicon.with_file_name("lexicon.sync.json");
    std::fs::write(&sidecar, "{ not json").unwrap();
    let before = std::fs::read(&e.lexicon).unwrap();

    let o = e.run(&["lexicon", "export"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("rebuilt"), "{}", err(&o));
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(doc["rows"].as_array().unwrap().len(), 1);

    // The view is byte-identical, and the damaged file was kept aside, not deleted.
    assert_eq!(std::fs::read(&e.lexicon).unwrap(), before);
    let bak = e.lexicon.with_file_name("lexicon.sync.json.bak");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), "{ not json");
    assert!(out(&e.run(&["lexicon", "list"])).contains("拼说"));
}

#[test]
fn export_works_while_the_gateway_holds_the_lexicon_lock() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let mut lock = e.lexicon.as_os_str().to_owned();
    lock.push(".lock");
    let gateway = std::fs::File::open(&lock).unwrap();
    gateway.lock().unwrap();

    let o = e.run(&["lexicon", "export"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = e.run(&["lexicon", "merge", "--dry-run", "--capacity", "10", "/nonexistent/none.json"]);
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn export_refuses_with_in_use_while_another_process_holds_the_sync_lock() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let sidecar = e.lexicon.with_file_name("lexicon.sync.json");
    let mut lock = sidecar.as_os_str().to_owned();
    lock.push(".lock");
    let holder = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    holder.lock().unwrap();

    let o = e.run(&["lexicon", "export"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("in use"), "{}", err(&o));
    assert!(out(&o).is_empty());
}

#[test]
fn merge_applies_nothing_yet_and_checks_its_arguments() {
    let e = Env::new();
    e.run(&["lexicon", "add", "pinshuo", "拼说"]);
    let file = export_file(&e, "m.export.json");
    let before = std::fs::read(&e.lexicon).unwrap();

    // Without --dry-run the merge is refused, and nothing is written.
    let o = e.run(&["lexicon", "merge", file.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--dry-run"), "{}", err(&o));

    for capacity in ["0", "100001"] {
        let o = e.run(&[
            "lexicon",
            "merge",
            "--dry-run",
            "--capacity",
            capacity,
            file.to_str().unwrap(),
        ]);
        assert_eq!(o.status.code(), Some(1), "{capacity}");
        assert!(err(&o).contains("capacity must be between"), "{}", err(&o));
    }

    // A file that is not an export is refused as a whole.
    let bogus = e.lexicon.with_file_name("bogus.json");
    std::fs::write(&bogus, r#"{"format":"something-else","version":1}"#).unwrap();
    let o = e.run(&["lexicon", "merge", "--dry-run", bogus.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(std::fs::read(&e.lexicon).unwrap(), before);
}

/// The picture gallery (decision 0067).
mod image {
    use super::*;

    fn png(e: &Env, name: &str, rgb: [u8; 3]) -> std::path::PathBuf {
        let path = e._tmp.path().join(name);
        ::image::RgbImage::from_pixel(24, 16, ::image::Rgb(rgb)).save_with_format(&path, ::image::ImageFormat::Png).unwrap();
        path
    }

    #[test]
    fn add_list_edit_swap_and_remove() {
        let e = Env::new();
        let cat = png(&e, "晚安猫.png", [200, 10, 10]);
        let dog = png(&e, "dog.png", [10, 200, 10]);
        let o = e.run(&["--json", "image", "add", cat.to_str().unwrap()]);
        assert!(o.status.success(), "{}", err(&o));
        let v = json(&o);
        assert_eq!(v["added"][0]["number"], 1);
        assert_eq!(v["added"][0]["title"], "晚安猫");
        assert!(std::path::Path::new(v["added"][0]["thumbnail"].as_str().unwrap()).is_file());
        let o = e.run(&["--json", "image", "add", dog.to_str().unwrap()]);
        assert_eq!(json(&o)["added"][0]["number"], 2);

        // keywords, by one word and as a whole list; pinyin comes with them
        let o = e.run(&["--json", "image", "edit", "1", "--keyword", "晚安", "--keyword", "猫=maomi"]);
        assert!(o.status.success(), "{}", err(&o));
        let v = json(&o);
        let kw = &v["picture"]["keywords"];
        assert_eq!(kw[0]["word"], "晚安");
        assert!(kw[0]["pinyin"].as_array().unwrap().iter().any(|p| p == "wanan"));
        assert!(kw[1]["pinyin"].as_array().unwrap().iter().any(|p| p == "maomi"));
        assert!(e.run(&["image", "edit", "1", "--add-keyword", "ok"]).status.success());
        assert!(e.run(&["image", "edit", "1", "--remove-keyword", "晚安"]).status.success());
        let listed = json(&e.run(&["--json", "image", "list", "--keyword", "OK"]));
        assert_eq!(listed["pictures"].as_array().unwrap().len(), 1);
        assert_eq!(listed["pictures"][0]["keywords"].as_array().unwrap().len(), 2);

        // a number in use is refused with a way out; swapping exchanges them
        let o = e.run(&["image", "edit", "2", "--number", "1"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("swap"), "{}", err(&o));
        assert!(e.run(&["image", "swap", "1", "2"]).status.success());
        assert_eq!(json(&e.run(&["--json", "image", "list"]))["pictures"][0]["title"], "dog");

        // removing deletes the files; a wrong name deletes nothing
        let before = json(&e.run(&["--json", "image", "list"]));
        let o = e.run(&["image", "rm", "1", "9"]);
        assert_eq!(o.status.code(), Some(1));
        assert_eq!(json(&e.run(&["--json", "image", "list"])), before);
        let file = before["pictures"][0]["path"].as_str().unwrap().to_owned();
        assert!(e.run(&["image", "rm", "1"]).status.success());
        assert!(!std::path::Path::new(&file).exists());
    }

    #[test]
    fn a_duplicate_and_a_wrong_file_are_refused_with_a_reason() {
        let e = Env::new();
        let a = png(&e, "a.png", [1, 2, 3]);
        assert!(e.run(&["image", "add", a.to_str().unwrap()]).status.success());
        let o = e.run(&["--json", "image", "add", a.to_str().unwrap()]);
        assert_eq!(o.status.code(), Some(1));
        assert!(err(&o).contains("already in the gallery"), "{}", err(&o));
        let text = e._tmp.path().join("note.txt");
        std::fs::write(&text, "hello").unwrap();
        let b = png(&e, "b.png", [9, 9, 9]);
        // one good and one bad file: the good one is added, the bad one reported
        let o = e.run(&["--json", "image", "add", text.to_str().unwrap(), b.to_str().unwrap()]);
        assert!(o.status.success(), "{}", err(&o));
        let v = json(&o);
        assert_eq!(v["added"].as_array().unwrap().len(), 1);
        assert_eq!(v["refused"][0]["reason"], "unsupported-type");
        // details with several files are a usage mistake
        let o = e.run(&["image", "add", a.to_str().unwrap(), b.to_str().unwrap(), "--title", "x"]);
        assert_eq!(o.status.code(), Some(1));
    }

    #[test]
    fn a_bad_keyword_on_add_leaves_no_picture_behind() {
        let e = Env::new();
        let a = png(&e, "a.png", [4, 5, 6]);
        let o = e.run(&["image", "add", a.to_str().unwrap(), "--keyword", "two words"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(json(&e.run(&["--json", "image", "list"]))["pictures"].as_array().unwrap().is_empty());
    }
}

#[test]
fn a_secret_can_be_set_from_standard_input_and_is_not_echoed() {
    let e = Env::new();
    let o = e.run_with_stdin(&["config", "set", "voice-translate-azure-key", "-"], Some("  s3cret key \r\n"));
    assert!(o.status.success(), "{}", err(&o));
    assert!(!out(&o).contains("s3cret"), "the key is not printed back: {}", out(&o));
    assert_eq!(read(&e.config, "voice-translate-azure-key"), "s3cret key\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(e.config.join("voice-translate-azure-key")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // The settings page reads the same file back, and `get` prints it on request.
    assert_eq!(out(&e.run(&["config", "get", "voice-translate-azure-key"])).trim(), "s3cret key");
    // `--json` does not carry the value either.
    let o = e.run_with_stdin(&["--json", "config", "set", "voice-translate-azure-key", "-"], Some("another\n"));
    assert!(!out(&o).contains("another"), "{}", out(&o));
    assert_eq!(read(&e.config, "voice-translate-azure-key"), "another\n");
    // An empty input and a second line are refused and change nothing.
    for bad in ["", "\n", "a\nb\n"] {
        let o = e.run_with_stdin(&["config", "set", "voice-translate-azure-key", "-"], Some(bad));
        assert_eq!(o.status.code(), Some(1), "{bad:?}: {}", err(&o));
    }
    assert_eq!(read(&e.config, "voice-translate-azure-key"), "another\n");
    // Any other setting takes `-` too, and is echoed as before.
    let o = e.run_with_stdin(&["config", "set", "symbol-width", "-"], Some("Full\n"));
    assert!(out(&o).contains("symbol-width = full"), "{}", out(&o));
    // Without `-` the value is the argument, as before.
    assert!(e.run(&["config", "set", "voice-translate-azure-key", "viaarg"]).status.success());
    assert_eq!(read(&e.config, "voice-translate-azure-key"), "viaarg\n");
}
