//! End-to-end tests of the command line: they run the real `pinshuo` binary, with the config and vocabulary directories in temporary directories, never touching the real ones.

use std::path::Path;
use std::process::{Command, Output};

struct Env {
    _tmp: tempfile::TempDir,
    config: std::path::PathBuf,
    vocab: std::path::PathBuf,
    lexicon: std::path::PathBuf,
    audio: std::path::PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let vocab = tmp.path().join("vocab");
        let lexicon = tmp.path().join("data/lexicon.jsonl");
        let audio = tmp.path().join("audio");
        Env {
            _tmp: tmp,
            config,
            vocab,
            lexicon,
            audio,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_pinshuo"))
            .arg("--config-dir")
            .arg(&self.config)
            .arg("--vocabulary-dir")
            .arg(&self.vocab)
            .arg("--lexicon-file")
            .arg(&self.lexicon)
            .arg("--audio-dir")
            .arg(&self.audio)
            .args(args)
            // Keep the real directories from the environment from leaking in.
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("PINSHUO_VOCABULARY_DIR")
            .env_remove("PINSHUO_AUDIO_DIR")
            .env_remove("XDG_DATA_HOME")
            // Must never connect to a real Gateway running on this machine: without --gateway, lexicon commands look for it through these variables.
            .env_remove("PINSHUO_GATEWAY_ADDR")
            .env_remove("PINSHUO_RUN_DIR")
            .env_remove("XDG_RUNTIME_DIR")
            .output()
            .unwrap()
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
        "pinyin-engines",
        "toolbar",
    ] {
        assert!(keys.contains(&key), "{key}");
    }
    assert!(out(&e.run(&["config", "list"])).contains("symbol-width"));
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
