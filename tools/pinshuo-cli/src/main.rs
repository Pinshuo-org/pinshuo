//! `pinshuo`: the Pinshuo command-line tool (decision 0038). Manages voice hotwords, voice terms, settings and the personal pinyin lexicon. It reads and writes the same files the frontend and Gateway read,
//! so a change takes effect on the next keystroke or voice input, with no restart, and the Gateway does not need to be running.
//! The exception is the personal pinyin lexicon (decision 0041): the Gateway keeps it in memory and writes it back to the file periodically, so the command line first hands changes to the running Gateway through the management service,
//! and edits the file directly only when the Gateway cannot be reached (or has the lexicon disabled). That path takes the file lock and is refused while the Gateway holds it.
//! `lexicon export` and `lexicon merge --dry-run` (ADR 0061, phase 2) work on the files only, never connect to the Gateway, and never change the lexicon file.
//!
//! Engine commands (decision 0051) go only through the management service, with no file fallback: if the Gateway cannot be reached, the command says so.
//!
//! Retained speech audio (decision 0056): `voice-audio list|export|clear|path` work on the Gateway's audio store as files, with no Gateway needed.
//!
//! Exit codes: 0 success; 1 operation refused (invalid value, no such word, directory unavailable, lexicon held by the Gateway); 2 command-line usage error (clap).
//! With `--json`, standard output holds a single JSON value; errors go to standard error as `{"error": "..."}`.

mod engine;
mod image_cmd;
mod lexicon_store;
mod remote;
mod sync_cmd;
mod theme_cmd;
mod voice_audio;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use lexicon_store::{FileStore, LexiconStore, StoreError};
use pinshuo_config::lexicon::{self, Added, Lexicon};
use pinshuo_config::paths;
use pinshuo_config::settings::{self, Source, Store};
use pinshuo_config::vocabulary::{Hotword, HotwordAdded, Vocabulary};
use pinshuo_config::ConfigError;
use remote::Remote;
use serde_json::{json, Value};

#[derive(Parser)]
#[command(
    name = "pinshuo",
    version,
    about = "Pinshuo command line: manages voice hotwords, voice terms, settings and the personal pinyin lexicon"
)]
struct Cli {
    /// Config directory (default $XDG_CONFIG_HOME/pinshuo; on Windows %APPDATA%\pinshuo)
    #[arg(long, global = true, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    /// Vocabulary directory (default same as the Gateway: the PINSHUO_VOCABULARY_DIR environment variable, otherwise $XDG_DATA_HOME/pinshuo/vocabulary)
    #[arg(long, global = true, value_name = "DIR")]
    vocabulary_dir: Option<PathBuf>,
    /// Personal pinyin lexicon file (default $XDG_DATA_HOME/pinshuo/lexicon.jsonl; if the Gateway sets lexicon_path, point this at the same file)
    #[arg(long, global = true, value_name = "FILE")]
    lexicon_file: Option<PathBuf>,
    /// Retained speech audio directory (default: the PINSHUO_AUDIO_DIR environment variable, otherwise $XDG_DATA_HOME/pinshuo/history/audio, where deploy/ keeps it; decision 0056)
    #[arg(long, global = true, value_name = "DIR")]
    audio_dir: Option<PathBuf>,
    /// Picture gallery directory (default: the PINSHUO_IMAGES_DIR environment variable, otherwise $XDG_DATA_HOME/pinshuo/images; decision 0067)
    #[arg(long, global = true, value_name = "DIR")]
    images_dir: Option<PathBuf>,
    /// Gateway address, `unix:/absolute/path` or `127.0.0.1:port` (default: read PINSHUO_GATEWAY_ADDR, then gateway-addr in the config directory, then the default socket used by deploy/pinshuo.sh)
    #[arg(long, global = true, value_name = "ADDR")]
    gateway: Option<String>,
    /// Do not connect to the Gateway for the personal pinyin lexicon; edit the file directly (refused by the file lock while the Gateway runs)
    #[arg(long, global = true)]
    offline: bool,
    /// Output JSON (for scripts and agents)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Settings: the settings file read by the frontend and the UI helper processes
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Voice hotwords (hotwords/*.txt): words that voice recognition is biased toward
    #[command(subcommand)]
    VoiceHotword(VoiceHotwordCommand),
    /// Voice terms (voice-terms/*.txt): replace common misrecognized spellings with the correct form
    #[command(subcommand)]
    VoiceTerm(TermCommand),
    /// Personal pinyin lexicon (lexicon.jsonl): records the Gateway learns from the words you have picked; they affect the ranking and completion of pinyin candidates
    #[command(subcommand)]
    Lexicon(LexiconCommand),
    /// Retained speech audio (decision 0056): list, copy out or clear the small Opus files the Gateway keeps when `speech_audio_retain_dir` is set
    #[command(subcommand)]
    VoiceAudio(voice_audio::VoiceAudioCommand),
    /// Picture gallery (decision 0067): pictures with a fixed number, a title and keywords, offered while typing pinyin
    #[command(subcommand)]
    Image(image_cmd::ImageCommand),
    /// Engines: list them, or restart one engine's process immediately (needs the running Gateway; decision 0051)
    #[command(subcommand)]
    Engine(EngineCommand),
    /// Colour themes (decision 0073): the five built-in ones plus the custom `<id>.json` files in the `themes` folder of the config directory
    #[command(subcommand)]
    Theme(ThemeCommand),
    /// Show the config directory, vocabulary directory and personal pinyin lexicon file
    Paths,
}

#[derive(Subcommand)]
enum ThemeCommand {
    /// List the themes `candidate-theme` accepts (built-in first, then custom ones by file name) and the theme files that were skipped, with the reason
    List,
    /// Search the theme site's index (decision 0075; downloads it now, from PINSHUO_THEME_INDEX_URL or https://rime-themes.hagicode.com/pinshuo/themes.json).
    /// Every word must occur in the id, the name, the English name or the colour family; no words lists every theme. Shows whether each is installed
    Search {
        query: Vec<String>,
        /// Index to read instead: an http(s) URL, a file:// URL or a local path
        #[arg(long)]
        index: Option<String>,
    },
    /// Install themes from the theme site's index as custom theme files (`<config>/themes/<id>.json`); an installed theme of the same id is replaced
    Install {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Also set `candidate-theme` to it (one id only)
        #[arg(long = "use")]
        use_it: bool,
        /// Index to read instead: an http(s) URL, a file:// URL or a local path
        #[arg(long)]
        index: Option<String>,
    },
    /// Delete a custom theme file (built-in themes cannot be removed). If the candidate card used it, it follows the system colours until a file of that id comes back
    Remove { id: String },
}

#[derive(Subcommand)]
enum EngineCommand {
    /// List engines: whether each is registered, healthy and wired to the supervisor, plus its restart count and how long the current process has run
    List,
    /// Restart one engine's process immediately (the container is not rebuilt). The engine must be wired to the supervisor. On return the new process has started, but this does not wait for it to become ready
    Restart {
        /// Engine id; see `engine list`
        id: String,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// List all settings and their current values
    List,
    /// Show one setting
    Get { key: String },
    /// Set a value (an invalid value is refused and the file is not changed). List values can be given as separate arguments, e.g. `config set speech-engines doubao sensevoice`.
    /// A single `-` as the value reads it from standard input (one line), so a secret such as the translation key stays out of the shell history and the process list: `pinshuo config set voice-translate-azure-key -`
    Set {
        key: String,
        #[arg(required = true, num_args = 1..)]
        value: Vec<String>,
    },
    /// Delete the settings file and return to the defaults
    Unset { key: String },
}

#[derive(Subcommand)]
enum VoiceHotwordCommand {
    List,
    /// Add a voice hotword; if it is already present, it is not added again
    Add {
        word: String,
    },
    /// Remove a voice hotword (exact match; may change several files; other lines are kept as they are)
    Remove {
        word: String,
    },
}

#[derive(Subcommand)]
enum TermCommand {
    List,
    /// Add a term: the correct form, and one or more misrecognized forms
    Add {
        correct: String,
        #[arg(required = true, num_args = 1..)]
        wrong: Vec<String>,
    },
    /// Remove a term: given only the correct form, removes all its lines; if a misrecognized form is also given, removes only that one
    Remove {
        correct: String,
        wrong: Option<String>,
    },
}

#[derive(Subcommand)]
enum LexiconCommand {
    /// List all entries (these are your input records; they are printed only when you ask to see them)
    List,
    /// Add an entry; if the same entry exists, its count is changed to the new value. In both cases the last-used time is recorded as now
    Add {
        /// The pinyin consumed, e.g. pinshuo or pin'shuo (case, apostrophes and spaces do not matter)
        letters: String,
        /// The word; at least two characters, not all ASCII
        text: String,
        /// Count. The Gateway only ranks entries whose count is at least 2; the score halves over time
        #[arg(long, default_value_t = lexicon::DEFAULT_COUNT, value_name = "N")]
        count: u32,
    },
    /// Bulk import: reads a file (`-` is standard input), one `word pinyin` per line, the same format as the voice hotword files; lines starting with `#` and blank lines are skipped.
    /// If any line is invalid, nothing from the file is imported. Existing entries whose count is not below the import count are left alone, so a count you chose is never lowered. A word you deleted on this machine is left out, and stays out until you add it again (a peer that still has it brings it back on a sync merge)
    Import {
        file: PathBuf,
        /// Count for imported entries. Default 3, maximum 4: they stay below the top-rank threshold, so imported words take part in ranking and completion but do not jump straight to first place
        #[arg(long, default_value_t = lexicon::IMPORT_COUNT, value_name = "N")]
        count: u32,
        /// Only report what would be done; do not write
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete this word's entries; if a pinyin is given, delete only that entry
    Remove {
        text: String,
        #[arg(long, value_name = "LETTERS")]
        letters: Option<String>,
    },
    /// Clear the lexicon (cannot be undone; requires --yes)
    Clear {
        #[arg(long)]
        yes: bool,
    },
    /// Export this machine's lexicon state (counts and deletions) for another device, as JSON to a file or to standard output (no file, or `-`).
    /// Writes the sync state file `lexicon.sync.json` next to the lexicon (this machine's device id and tombstones), never the lexicon file.
    /// Works without the Gateway; the Gateway's learns reach the file within about two seconds
    Export {
        /// Output file; refused if it exists unless --force, and never the lexicon file
        file: Option<PathBuf>,
        /// Replace the output file if it exists
        #[arg(long)]
        force: bool,
    },
    /// Compare other devices' exports (made by `lexicon export`) with this lexicon. Only --dry-run exists so far: it reports counts (rows added, added back after a local delete, raised, rejected, evicted) and writes nothing
    Merge {
        /// Export files from other devices
        #[arg(required = true, value_name = "FILE")]
        files: Vec<PathBuf>,
        /// Only report the counts (required for now; applying a merge comes later)
        #[arg(long)]
        dry_run: bool,
        /// Capacity to apply when comparing; the Gateway's `capacity` (1 to 100000, default 5000)
        #[arg(long, default_value_t = pinshuo_config::lexicon_merge::DEFAULT_CAPACITY, value_name = "N")]
        capacity: usize,
    },
    /// Show the location of the lexicon file (the sync state file is next to it)
    Path,
}

/// Context needed for one run.
struct Ctx {
    config_dir: Option<PathBuf>,
    vocabulary_dir: Option<PathBuf>,
    lexicon_file: Option<PathBuf>,
    audio_dir: Option<PathBuf>,
    images_dir: Option<PathBuf>,
    gateway: Option<String>,
    offline: bool,
}

impl Ctx {
    fn gateway_target(&self) -> Result<Option<remote::Target>, String> {
        let dir = self.config_dir.clone().or_else(paths::config_dir);
        remote::target(self.gateway.as_deref(), dir.as_deref())
    }

    fn store(&self) -> Result<Store, ConfigError> {
        match &self.config_dir {
            Some(dir) => Ok(Store::new(dir)),
            None => Store::from_env(),
        }
    }

    fn vocabulary(&self) -> Result<Vocabulary, ConfigError> {
        match &self.vocabulary_dir {
            Some(dir) => Ok(Vocabulary::new(dir)),
            None => Vocabulary::from_env(),
        }
    }

    fn lexicon(&self) -> Result<Lexicon, ConfigError> {
        match &self.lexicon_file {
            Some(file) => Ok(Lexicon::new(file)),
            None => Lexicon::from_env(),
        }
    }
}

/// Failure: a message and exit code 1.
struct Failure(String);

impl From<ConfigError> for Failure {
    fn from(e: ConfigError) -> Self {
        Failure(e.to_string())
    }
}

type Output = Result<(Value, String), Failure>;

fn source_word(s: Source) -> &'static str {
    match s {
        Source::File => "file",
        Source::Default => "default",
        Source::InvalidFile => "invalid-file",
    }
}

fn setting(key: &str) -> Result<&'static settings::Setting, Failure> {
    settings::find(key).ok_or_else(|| {
        let keys: Vec<&str> = settings::SETTINGS.iter().map(|s| s.key).collect();
        Failure(format!(
            "no such setting: {key}. Available: {}",
            keys.join(", ")
        ))
    })
}

fn setting_json(store: &Store, s: &settings::Setting) -> Result<Value, Failure> {
    let e = store.get(s)?;
    Ok(json!({
        "key": s.key,
        "value": e.value,
        "source": source_word(e.source),
        "default": s.default_value(),
        "env": s.env,
        "summary": s.summary,
        "expected": s.expected(),
    }))
}

fn config(ctx: &Ctx, cmd: ConfigCommand) -> Output {
    let store = ctx.store()?;
    match cmd {
        ConfigCommand::List => {
            let mut rows = Vec::new();
            let mut text = String::new();
            for s in settings::SETTINGS {
                let v = setting_json(&store, s)?;
                let shown = match v["value"].as_str() {
                    Some("") => "(empty)",
                    Some(x) => x,
                    None => "",
                };
                let note = match v["source"].as_str() {
                    Some("default") => " [default]",
                    Some("invalid-file") => " [file contents not recognized; using default]",
                    _ => "",
                };
                text.push_str(&format!("{:<20} {shown}{note}\n", s.key));
                rows.push(v);
            }
            Ok((Value::Array(rows), text.trim_end().to_string()))
        }
        ConfigCommand::Get { key } => {
            let s = setting(&key)?;
            let v = setting_json(&store, s)?;
            let text = v["value"].as_str().unwrap_or("").to_string();
            Ok((v, text))
        }
        ConfigCommand::Set { key, value } => {
            let s = setting(&key)?;
            let input = if value == ["-"] { read_value_from_stdin()? } else { value.join(" ") };
            let written = store.set(s, &input)?;
            // A secret is not echoed back: the point of taking it from standard input is that it stays off the screen and out of the transcript.
            if s.is_secret() {
                return Ok((json!({"key": key, "changed": true}), format!("{key} saved (not shown; `config get {key}` prints it)")));
            }
            let text = format!("{key} = {written}");
            Ok((json!({"key": key, "value": written, "changed": true}), text))
        }
        ConfigCommand::Unset { key } => {
            let s = setting(&key)?;
            let removed = store.unset(s)?;
            let text = if removed {
                format!("{key} restored to default ({})", s.default_value())
            } else {
                format!("{key} is already the default")
            };
            Ok((json!({"key": key, "changed": removed}), text))
        }
    }
}

fn hotword_rows(list: &[Hotword]) -> (Value, String) {
    let text = list
        .iter()
        .map(|h| {
            format!(
                "{}\t{}\t({})",
                h.word,
                h.pinyin.as_deref().unwrap_or(""),
                h.file
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let rows = list
        .iter()
        .map(|h| json!({"word": h.word, "pinyin": h.pinyin, "file": h.file}))
        .collect();
    (Value::Array(rows), text)
}

fn added(word: &str, outcome: HotwordAdded) -> (Value, String) {
    match outcome {
        HotwordAdded::Added => (
            json!({"word": word, "changed": true}),
            format!("added voice hotword {word}"),
        ),
        HotwordAdded::AlreadyPresent { file } => (
            json!({"word": word, "changed": false, "file": file}),
            format!("voice hotword {word} is already in {file}; nothing changed"),
        ),
    }
}

fn voice_hotword(ctx: &Ctx, cmd: VoiceHotwordCommand) -> Output {
    let vocab = ctx.vocabulary()?;
    match cmd {
        VoiceHotwordCommand::List => Ok(hotword_rows(&vocab.voice_hotwords()?)),
        VoiceHotwordCommand::Add { word } => {
            let outcome = vocab.add_voice_hotword(&word)?;
            Ok(added(&word, outcome))
        }
        VoiceHotwordCommand::Remove { word } => {
            let files = vocab.remove_voice_hotword(&word)?;
            if files.is_empty() {
                return Err(Failure(format!("no voice hotword {word}")));
            }
            Ok((
                json!({"word": word, "changed": true, "files": files}),
                format!("removed voice hotword {word} ({})", files.join(", ")),
            ))
        }
    }
}

fn term(ctx: &Ctx, cmd: TermCommand) -> Output {
    let vocab = ctx.vocabulary()?;
    match cmd {
        TermCommand::List => {
            let list = vocab.terms()?;
            let text = list
                .iter()
                .map(|t| format!("{} | {}\t({})", t.correct, t.wrong.join(" | "), t.file))
                .collect::<Vec<_>>()
                .join("\n");
            let rows = list
                .iter()
                .map(|t| json!({"correct": t.correct, "wrong": t.wrong, "file": t.file}))
                .collect();
            Ok((Value::Array(rows), text))
        }
        TermCommand::Add { correct, wrong } => {
            let out = vocab.add_term(&correct, &wrong)?;
            let mut text = if out.added.is_empty() {
                format!("these misrecognized forms of {correct} already exist; nothing changed")
            } else {
                format!("added term {correct} ← {}", out.added.join(", "))
            };
            for (w, other) in &out.ambiguous {
                text.push_str(&format!(
                    "\nNote: {w} also maps to {other}; the Gateway does not replace ambiguous forms"
                ));
            }
            let ambiguous: Vec<Value> = out
                .ambiguous
                .iter()
                .map(|(w, o)| json!({"wrong": w, "also_maps_to": o}))
                .collect();
            Ok((
                json!({
                    "correct": correct,
                    "added": out.added,
                    "existing": out.existing,
                    "ambiguous": ambiguous,
                    "changed": !out.added.is_empty(),
                }),
                text,
            ))
        }
        TermCommand::Remove { correct, wrong } => {
            let files = vocab.remove_term(&correct, wrong.as_deref())?;
            if files.is_empty() {
                return Err(Failure(match &wrong {
                    Some(w) => format!("no term {correct} ← {w}"),
                    None => format!("no term {correct}"),
                }));
            }
            Ok((
                json!({"correct": correct, "wrong": wrong, "changed": true, "files": files}),
                format!("removed term {correct} ({})", files.join(", ")),
            ))
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Fallback(why) => Failure(why.to_string()),
            StoreError::Failed(why) => Failure(why),
        }
    }
}

/// Personal pinyin lexicon commands. They are handed to the running Gateway through the management service first (decision 0041); if that fails or the lexicon is disabled, the file is edited directly (decision 0038).
fn lexicon(ctx: &Ctx, cmd: LexiconCommand) -> Output {
    if let LexiconCommand::Path = cmd {
        let lex = ctx.lexicon()?;
        let path = lex.path().display().to_string();
        return Ok((json!({"path": path, "exists": lex.path().exists()}), path));
    }
    // Export and merge work on the files only (no RPC yet), so they never go through the Gateway.
    match &cmd {
        LexiconCommand::Export { file, force } => {
            return sync_cmd::export(&ctx.lexicon()?, file.as_deref(), *force, now())
                .map_err(Failure)
        }
        LexiconCommand::Merge {
            files,
            dry_run,
            capacity,
        } => {
            return sync_cmd::merge(&ctx.lexicon()?, files, *dry_run, *capacity, now())
                .map_err(Failure)
        }
        _ => {}
    }
    // Refuse first whatever can be refused without connecting to the Gateway.
    match &cmd {
        LexiconCommand::Clear { yes: false } => {
            return Err(Failure(
                "clearing the lexicon cannot be undone; add --yes to confirm".into(),
            ))
        }
        LexiconCommand::Add {
            letters,
            text,
            count,
        } => {
            lexicon::normalize_letters(letters)?;
            lexicon::check_text(text)?;
            if *count == 0 {
                return Err(Failure(
                    "count must be greater than 0 (use remove to delete)".into(),
                ));
            }
        }
        _ => {}
    }
    // Import: read, parse and check everything first; write nothing. A word this device deleted, and that no device holds, is
    // left out: an import never brings back a row its own device deleted (ADR 0061). The state is read from the view and the
    // sync state file, reconciled; nothing is written.
    let import = match &cmd {
        LexiconCommand::Import { file, count, .. } => {
            let items = read_import(file, *count)?;
            let local = pinshuo_config::lexicon_sync::load(&ctx.lexicon()?, now())
                .map_err(|e| Failure(e.to_string()))?;
            let (kept, left_out): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| {
                !local
                    .state
                    .import_blocked(&local.device, &item.letters, &item.text)
            });
            Some((kept, *count, left_out.len()))
        }
        _ => None,
    };
    let dry_run = matches!(&cmd, LexiconCommand::Import { dry_run: true, .. });
    let run = |store: &dyn LexiconStore, via: &str| match &import {
        Some((items, count, left_out)) => {
            import_items(store, via, items, *count, *left_out, dry_run)
        }
        None => apply(store, via, &cmd),
    };
    let mut note = None;
    if !ctx.offline {
        if let Some(target) = ctx.gateway_target().map_err(Failure)? {
            if let Some(remote) = Remote::connect(&target) {
                match run(&remote, "gateway") {
                    Err(StoreError::Fallback(why)) => note = Some(why),
                    other => return other.map_err(Failure::from),
                }
            }
        }
    }
    let (value, mut text) = run(&FileStore(ctx.lexicon()?), "file").map_err(Failure::from)?;
    let value = match (value, note) {
        (Value::Object(mut map), Some(why)) => {
            map.insert("note".into(), json!(why));
            Value::Object(map)
        }
        (value, _) => value,
    };
    if let Some(why) = note {
        text.push_str(&format!(
            "\nNote: {why}, using the lexicon file; the Gateway reads it only after it restarts with the lexicon enabled"
        ));
    }
    Ok((value, text))
}

/// Runs the command on one path. `via` is the name of the path (`gateway` or `file`), recorded in the result so people and scripts know where the change was made.
fn apply(
    store: &dyn LexiconStore,
    via: &str,
    cmd: &LexiconCommand,
) -> Result<(Value, String), StoreError> {
    match cmd {
        LexiconCommand::List => {
            let (rows, persisted) = store.list()?;
            let now = now();
            let age = |last: u64| now.saturating_sub(last) as f64 / 86_400.0;
            let mut text = rows
                .iter()
                .map(|r| {
                    format!(
                        "{}\t{}\t{}\t{:.0} days ago",
                        r.letters,
                        r.text,
                        r.count,
                        age(r.last_used)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !persisted {
                text.push_str("\nNote: the Gateway is configured to use memory only (lexicon_path = off); these are lost on exit");
            }
            let json_rows = rows
                .iter()
                .map(|r| {
                    json!({
                        "letters": r.letters,
                        "text": r.text,
                        "count": r.count,
                        "last_used": r.last_used,
                        "age_days": (age(r.last_used) * 10.0).round() / 10.0,
                    })
                })
                .collect();
            Ok((Value::Array(json_rows), text))
        }
        LexiconCommand::Add {
            letters,
            text,
            count,
        } => {
            let letters = lexicon::normalize_letters(letters)?;
            let outcome = store.add(&letters, text, *count)?;
            Ok(match outcome {
                Added::Created => (
                    json!({"letters": letters, "text": text, "count": count, "created": true, "via": via}),
                    format!("added {letters} → {text} (count {count})"),
                ),
                Added::Updated { count: old, .. } => (
                    json!({"letters": letters, "text": text, "count": count, "created": false, "previous_count": old, "via": via}),
                    format!("adjusted {letters} → {text}: count {old} → {count}"),
                ),
            })
        }
        LexiconCommand::Remove { text, letters } => {
            let removed = store.remove(text, letters.as_deref())?;
            if removed == 0 {
                return Err(StoreError::Failed(format!("no {text} in the lexicon")));
            }
            Ok((
                json!({"text": text, "removed": removed, "via": via}),
                format!("removed {text} ({removed} entries)"),
            ))
        }
        LexiconCommand::Clear { .. } => {
            let removed = store.clear()?;
            Ok((
                json!({"removed": removed, "via": via}),
                format!("cleared the lexicon ({removed} entries)"),
            ))
        }
        LexiconCommand::Path => unreachable!("path is handled first in lexicon()"),
        LexiconCommand::Import { .. } => unreachable!("import is handled separately in lexicon()"),
        LexiconCommand::Export { .. } | LexiconCommand::Merge { .. } => {
            unreachable!("export and merge are handled first in lexicon()")
        }
    }
}

/// The value of `config set <key> -`: standard input, one line; the final line break is not part of the value.
fn read_value_from_stdin() -> Result<String, Failure> {
    let text = std::io::read_to_string(std::io::stdin()).map_err(|e| Failure(format!("cannot read the value from standard input: {e}")))?;
    Ok(text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&text).to_string())
}

/// Reads the import file (`-` is standard input) and parses it. If any line is invalid, the whole import is refused and all problem lines are listed at once.
fn read_import(file: &std::path::Path, count: u32) -> Result<Vec<lexicon::ImportItem>, Failure> {
    if count == 0 || count > lexicon::IMPORT_MAX_COUNT {
        return Err(Failure(format!(
            "import count must be between 1 and {} (a larger count would cross the top-rank threshold; for that, use add --count)",
            lexicon::IMPORT_MAX_COUNT
        )));
    }
    let text = if file == std::path::Path::new("-") {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(file)
    }
    .map_err(|e| Failure(format!("cannot read {}: {e}", file.display())))?;
    lexicon::parse_import(&text).map_err(|problems| {
        let lines: Vec<String> = problems
            .iter()
            .map(|p| format!("line {}: {}", p.line, p.reason))
            .collect();
        Failure(format!(
            "the import file has invalid lines; nothing was imported:\n{}",
            lines.join("\n")
        ))
    })
}

/// Import: new entries are added; existing ones are raised only when their count is below the import count, so a count you chose is never lowered.
fn import_items(
    store: &dyn LexiconStore,
    via: &str,
    items: &[lexicon::ImportItem],
    count: u32,
    left_out: usize,
    dry_run: bool,
) -> Result<(Value, String), StoreError> {
    let (rows, _) = store.list()?;
    let existing: std::collections::HashMap<(&str, &str), u32> = rows
        .iter()
        .map(|r| ((r.letters.as_str(), r.text.as_str()), r.count))
        .collect();
    let (mut created, mut raised, mut unchanged) = (0usize, 0usize, 0usize);
    for item in items {
        match existing.get(&(item.letters.as_str(), item.text.as_str())) {
            Some(&old) if old >= count => unchanged += 1,
            Some(_) => {
                raised += 1;
                if !dry_run {
                    store.add(&item.letters, &item.text, count)?;
                }
            }
            None => {
                created += 1;
                if !dry_run {
                    store.add(&item.letters, &item.text, count)?;
                }
            }
        }
    }
    let head = if dry_run {
        "Dry run, nothing written:"
    } else {
        "Imported:"
    };
    Ok((
        json!({"created": created, "raised": raised, "unchanged": unchanged,
               "deleted_here": left_out, "count": count, "dry_run": dry_run, "via": via}),
        format!(
            "{head}{created} added, {raised} raised, {unchanged} already at or above {count} left unchanged, {left_out} deleted here left out"
        ),
    ))
}

fn show_paths(ctx: &Ctx) -> Output {
    let config = ctx
        .config_dir
        .clone()
        .or_else(paths::config_dir)
        .map(|p| p.display().to_string());
    let vocabulary = ctx
        .vocabulary_dir
        .clone()
        .or_else(paths::vocabulary_dir)
        .map(|p| p.display().to_string());
    let lexicon_file = ctx
        .lexicon_file
        .clone()
        .or_else(lexicon::default_path)
        .map(|p| p.display().to_string());
    let audio = ctx
        .audio_dir
        .clone()
        .or_else(pinshuo_config::audio_store::default_dir)
        .map(|p| p.display().to_string());
    let images = ctx.images_dir.clone().or_else(pinshuo_config::gallery::images_dir).map(|p| p.display().to_string());
    let themes = ctx
        .config_dir
        .clone()
        .or_else(paths::config_dir)
        .map(|p| pinshuo_config::themes::themes_dir(&p).display().to_string());
    let line = |name: &str, p: &Option<String>| {
        format!(
            "{name}\t{}",
            p.as_deref()
                .unwrap_or("(not found; specify it with a parameter)")
        )
    };
    let text = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        line("config", &config),
        line("themes", &themes),
        line("vocabulary", &vocabulary),
        line("lexicon", &lexicon_file),
        line("audio", &audio),
        line("images", &images)
    );
    Ok((
        json!({"config": config, "themes": themes, "vocabulary": vocabulary, "lexicon": lexicon_file, "audio": audio, "images": images}),
        text,
    ))
}

/// `pinshuo theme list`: the same catalog the settings table checks `candidate-theme` against and the UI draws from (`pinshuo_config::themes::Catalog`).
fn theme_list(ctx: &Ctx) -> Output {
    use pinshuo_config::themes::{Origin, Variant};
    let catalog = ctx.store()?.themes();
    let hex = |c: u32| format!("#{c:06x}");
    let variant = |v: &Variant| json!({"surface": hex(v.surface), "text": hex(v.text), "accent": hex(v.accent)});
    let dir = catalog.dir().map(|d| d.display().to_string());
    let themes: Vec<Value> = catalog
        .themes()
        .iter()
        .map(|t| {
            let file = match &t.origin {
                Origin::Builtin => None,
                Origin::Custom(path) => Some(path.display().to_string()),
            };
            json!({"id": t.id, "name": t.name, "builtin": t.is_builtin(), "file": file, "dark": variant(&t.dark), "light": variant(&t.light)})
        })
        .collect();
    let problems: Vec<Value> = catalog.problems().iter().map(|p| json!({"file": p.file.display().to_string(), "reason": p.reason})).collect();
    let mut lines: Vec<String> = catalog
        .themes()
        .iter()
        .map(|t| format!("{}\t{}\t{}", t.id, t.name, if t.is_builtin() { "built-in" } else { "custom" }))
        .collect();
    lines.push(format!("custom themes folder\t{}", dir.as_deref().unwrap_or("(none)")));
    lines.extend(catalog.problems().iter().map(|p| format!("skipped\t{}\t{}", p.file.display(), p.reason)));
    Ok((json!({"dir": dir, "themes": themes, "problems": problems}), lines.join("\n")))
}

fn run(cli: Cli) -> Output {
    let ctx = Ctx {
        config_dir: cli.config_dir,
        vocabulary_dir: cli.vocabulary_dir,
        lexicon_file: cli.lexicon_file,
        audio_dir: cli.audio_dir,
        images_dir: cli.images_dir,
        gateway: cli.gateway,
        offline: cli.offline,
    };
    match cli.command {
        Command::Config(c) => config(&ctx, c),
        Command::VoiceHotword(c) => voice_hotword(&ctx, c),
        Command::VoiceTerm(c) => term(&ctx, c),
        Command::Lexicon(c) => lexicon(&ctx, c),
        Command::VoiceAudio(c) => voice_audio::run(&ctx, c),
        Command::Image(c) => image_cmd::run(&ctx, c),
        Command::Engine(EngineCommand::List) => engine::list(&ctx),
        Command::Engine(EngineCommand::Restart { id }) => engine::restart(&ctx, &id),
        Command::Theme(ThemeCommand::List) => theme_list(&ctx),
        Command::Theme(ThemeCommand::Search { query, index }) => theme_cmd::search(&ctx, &query, index.as_deref()),
        Command::Theme(ThemeCommand::Install { ids, use_it, index }) => theme_cmd::install(&ctx, &ids, index.as_deref(), use_it),
        Command::Theme(ThemeCommand::Remove { id }) => theme_cmd::remove(&ctx, &id),
        Command::Paths => show_paths(&ctx),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let as_json = cli.json;
    match run(cli) {
        Ok((value, text)) => {
            if as_json {
                println!("{value}");
            } else if !text.is_empty() {
                println!("{text}");
            }
            ExitCode::SUCCESS
        }
        Err(Failure(message)) => {
            if as_json {
                eprintln!("{}", json!({ "error": message }));
            } else {
                eprintln!("pinshuo: {message}");
            }
            ExitCode::from(1)
        }
    }
}
