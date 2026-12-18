//! `pinshuo`:拼说的命令行(决策 0038)。管理语音热词、语音术语、设置和个人拼音词库,读写的就是前端和 Gateway 读的
//! 那些文件,所以改了下一次按键或下一段语音就生效,不用重启,也不需要 Gateway 在运行。
//! 例外是个人拼音词库(决策 0041):Gateway 把它放在内存里并定时写回文件,所以命令行先经管理服务交给运行中的 Gateway,
//! 连不上(或它没开词库)才直接改文件,那时要拿文件锁,Gateway 占着就拒绝。
//!
//! 引擎命令(决策 0051)只经管理服务做,没有改文件的退路:连不上 Gateway 就报连不上。
//!
//! 退出码:0 成功;1 操作被拒绝(值不合法、没有这个词、目录不可用、词库被 Gateway 占用);2 命令行用法错误(clap)。
//! `--json` 时标准输出只有一个 JSON 值,错误以 `{"error": "..."}` 写到标准错误。

mod engine;
mod lexicon_store;
mod remote;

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
    about = "拼说命令行:管理语音热词、语音术语、设置和个人拼音词库"
)]
struct Cli {
    /// 配置目录(默认 $XDG_CONFIG_HOME/pinshuo,Windows 是 %APPDATA%\pinshuo)
    #[arg(long, global = true, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    /// 词表目录(默认同 Gateway:环境变量 PINSHUO_VOCABULARY_DIR,否则 $XDG_DATA_HOME/pinshuo/vocabulary)
    #[arg(long, global = true, value_name = "DIR")]
    vocabulary_dir: Option<PathBuf>,
    /// 个人拼音词库文件(默认 $XDG_DATA_HOME/pinshuo/lexicon.jsonl;Gateway 配置了 lexicon_path 时要指向同一个文件)
    #[arg(long, global = true, value_name = "FILE")]
    lexicon_file: Option<PathBuf>,
    /// Gateway 的地址,`unix:/绝对路径` 或 `127.0.0.1:端口`(默认读 PINSHUO_GATEWAY_ADDR,再找 deploy/pinshuo.sh 的默认 socket)
    #[arg(long, global = true, value_name = "ADDR")]
    gateway: Option<String>,
    /// 个人拼音词库不连 Gateway,直接改文件(Gateway 在运行时会被文件锁拒绝)
    #[arg(long, global = true)]
    offline: bool,
    /// 输出 JSON(给脚本和 agent 用)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 设置项:前端和界面辅助进程读的单词文件
    #[command(subcommand)]
    Config(ConfigCommand),
    /// 语音热词(hotwords/*.txt):语音识别时偏向的词
    #[command(subcommand)]
    VoiceHotword(VoiceHotwordCommand),
    /// 语音术语(voice-terms/*.txt):把常见的误识别写法替换成正确写法
    #[command(subcommand)]
    VoiceTerm(TermCommand),
    /// 个人拼音词库(lexicon.jsonl):Gateway 从你选过的词里学到的记录,影响拼音候选的排序和补词
    #[command(subcommand)]
    Lexicon(LexiconCommand),
    /// 引擎:列出、立即重启一个引擎的进程(要连运行中的 Gateway,决策 0051)
    #[command(subcommand)]
    Engine(EngineCommand),
    /// 显示配置目录、词表目录和个人拼音词库文件
    Paths,
}

#[derive(Subcommand)]
enum EngineCommand {
    /// 列出引擎:是否登记、健康、接入了监督程序,以及重启次数和当前进程已运行多久
    List,
    /// 立即重启一个引擎的进程(容器不重建)。要引擎接入了监督程序;返回时新进程已拉起,但不等它就绪
    Restart {
        /// 引擎 id,见 `engine list`
        id: String,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// 列出全部设置项和此刻的值
    List,
    /// 显示一个设置项
    Get { key: String },
    /// 设置一个值(不合法就拒绝,不改文件)。列表类的值可以分开写,如 `config set speech-engines doubao sensevoice`
    Set {
        key: String,
        #[arg(required = true, num_args = 1..)]
        value: Vec<String>,
    },
    /// 删除设置文件,回到默认值
    Unset { key: String },
}

#[derive(Subcommand)]
enum VoiceHotwordCommand {
    List,
    /// 添加语音热词;已经有了不重复添加
    Add {
        word: String,
    },
    /// 删除语音热词(精确匹配,可能改多个文件,别的行原样保留)
    Remove {
        word: String,
    },
}

#[derive(Subcommand)]
enum TermCommand {
    List,
    /// 添加术语:正确写法,和一个或多个误识别写法
    Add {
        correct: String,
        #[arg(required = true, num_args = 1..)]
        wrong: Vec<String>,
    },
    /// 删除术语:只给正确写法删掉它的全部行,再给误识别写法只去掉那一个
    Remove {
        correct: String,
        wrong: Option<String>,
    },
}

#[derive(Subcommand)]
enum LexiconCommand {
    /// 列出全部条目(这是你的输入记录,只在你要看的时候才打印)
    List,
    /// 添加一条;已有同一条就把次数改成新值。两种情况最近使用时间都记成现在
    Add {
        /// 消耗的拼音,如 pinshuo 或 pin'shuo(大小写、撇号、空格不影响)
        letters: String,
        /// 词,至少两个字,不能全是 ASCII
        text: String,
        /// 次数。Gateway 只让次数不少于 2 的条目参与排名;得分随时间减半衰减
        #[arg(long, default_value_t = lexicon::DEFAULT_COUNT, value_name = "N")]
        count: u32,
    },
    /// 批量导入:读一个文件(`-` 是标准输入),每行 `词 拼音`,和语音热词文件同一个写法;`#` 开头和空行跳过。
    /// 有一行不合法就整个文件都不导入。已有且次数不低于导入次数的条目不动,不会把用户选出来的次数改低
    Import {
        file: PathBuf,
        /// 导入条目的次数。默认 3,最大 4:不越过首位阈值,导入的词能参与排序和补词,但不会一次就排到第一
        #[arg(long, default_value_t = lexicon::IMPORT_COUNT, value_name = "N")]
        count: u32,
        /// 只报告会做什么,不写入
        #[arg(long)]
        dry_run: bool,
    },
    /// 删掉这个词的条目;给了拼音就只删那一条
    Remove {
        text: String,
        #[arg(long, value_name = "LETTERS")]
        letters: Option<String>,
    },
    /// 清空词库(不能撤销,要加 --yes)
    Clear {
        #[arg(long)]
        yes: bool,
    },
    /// 显示词库文件的位置
    Path,
}

/// 一次运行要的上下文。
struct Ctx {
    config_dir: Option<PathBuf>,
    vocabulary_dir: Option<PathBuf>,
    lexicon_file: Option<PathBuf>,
    gateway: Option<String>,
    offline: bool,
}

impl Ctx {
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

/// 失败:消息和退出码 1。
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
        Failure(format!("没有这个设置项:{key}。可用:{}", keys.join("、")))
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
                    Some("") => "(空)",
                    Some(x) => x,
                    None => "",
                };
                let note = match v["source"].as_str() {
                    Some("default") => " [默认]",
                    Some("invalid-file") => " [文件内容认不出,按默认]",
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
            let written = store.set(s, &value.join(" "))?;
            let text = format!("{key} = {written}");
            Ok((json!({"key": key, "value": written, "changed": true}), text))
        }
        ConfigCommand::Unset { key } => {
            let s = setting(&key)?;
            let removed = store.unset(s)?;
            let text = if removed {
                format!("{key} 已恢复默认({})", s.default_value())
            } else {
                format!("{key} 本来就是默认")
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
            format!("已添加语音热词 {word}"),
        ),
        HotwordAdded::AlreadyPresent { file } => (
            json!({"word": word, "changed": false, "file": file}),
            format!("语音热词 {word} 已经在 {file} 里,没有改动"),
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
                return Err(Failure(format!("没有语音热词 {word}")));
            }
            Ok((
                json!({"word": word, "changed": true, "files": files}),
                format!("已删除语音热词 {word}({})", files.join("、")),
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
                format!("{correct} 的这些误识别写法已经有了,没有改动")
            } else {
                format!("已添加术语 {correct} ← {}", out.added.join("、"))
            };
            for (w, other) in &out.ambiguous {
                text.push_str(&format!(
                    "\n注意:{w} 也映射到 {other},有歧义的写法 Gateway 不会替换"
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
                    Some(w) => format!("没有术语 {correct} ← {w}"),
                    None => format!("没有术语 {correct}"),
                }));
            }
            Ok((
                json!({"correct": correct, "wrong": wrong, "changed": true, "files": files}),
                format!("已删除术语 {correct}({})", files.join("、")),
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

/// 个人拼音词库的命令。先经管理服务交给运行中的 Gateway(决策 0041),连不上或它没开词库再直接改文件(决策 0038)。
fn lexicon(ctx: &Ctx, cmd: LexiconCommand) -> Output {
    if let LexiconCommand::Path = cmd {
        let lex = ctx.lexicon()?;
        let path = lex.path().display().to_string();
        return Ok((json!({"path": path, "exists": lex.path().exists()}), path));
    }
    // 不用连 Gateway 就能拒绝的,先拒绝。
    match &cmd {
        LexiconCommand::Clear { yes: false } => {
            return Err(Failure("清空词库不能撤销,确认要清空请加 --yes".into()))
        }
        LexiconCommand::Add {
            letters,
            text,
            count,
        } => {
            lexicon::normalize_letters(letters)?;
            lexicon::check_text(text)?;
            if *count == 0 {
                return Err(Failure("次数必须大于 0(要删除用 remove)".into()));
            }
        }
        _ => {}
    }
    // 导入:先读完、解析完、检查完,什么都不写。
    let import = match &cmd {
        LexiconCommand::Import { file, count, .. } => Some((read_import(file, *count)?, *count)),
        _ => None,
    };
    let dry_run = matches!(&cmd, LexiconCommand::Import { dry_run: true, .. });
    let run = |store: &dyn LexiconStore, via: &str| match &import {
        Some((items, count)) => import_items(store, via, items, *count, dry_run),
        None => apply(store, via, &cmd),
    };
    let mut note = None;
    if !ctx.offline {
        if let Some(target) = remote::target(ctx.gateway.as_deref()).map_err(Failure)? {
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
            "\n注意:{why},用的是词库文件;Gateway 重启并开启词库后才读它"
        ));
    }
    Ok((value, text))
}

/// 在一条路上执行命令。`via` 是这条路的名字(`gateway` 或 `file`),写进结果里让人和脚本知道改的是哪里。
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
                        "{}\t{}\t{}\t{:.0} 天前",
                        r.letters,
                        r.text,
                        r.count,
                        age(r.last_used)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !persisted {
                text.push_str("\n注意:Gateway 配置成只用内存(lexicon_path = off),退出后这些就没了");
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
                    format!("已添加 {letters} → {text}(次数 {count})"),
                ),
                Added::Updated { count: old, .. } => (
                    json!({"letters": letters, "text": text, "count": count, "created": false, "previous_count": old, "via": via}),
                    format!("已调整 {letters} → {text}:次数 {old} → {count}"),
                ),
            })
        }
        LexiconCommand::Remove { text, letters } => {
            let removed = store.remove(text, letters.as_deref())?;
            if removed == 0 {
                return Err(StoreError::Failed(format!("词库里没有 {text}")));
            }
            Ok((
                json!({"text": text, "removed": removed, "via": via}),
                format!("已删除 {text}({removed} 条)"),
            ))
        }
        LexiconCommand::Clear { .. } => {
            let removed = store.clear()?;
            Ok((
                json!({"removed": removed, "via": via}),
                format!("已清空词库({removed} 条)"),
            ))
        }
        LexiconCommand::Path => unreachable!("path 在 lexicon() 里先处理了"),
        LexiconCommand::Import { .. } => unreachable!("import 在 lexicon() 里单独处理"),
    }
}

/// 读导入文件(`-` 是标准输入)并解析。有不合法的行就整体拒绝,把所有问题行一次列出来。
fn read_import(file: &std::path::Path, count: u32) -> Result<Vec<lexicon::ImportItem>, Failure> {
    if count == 0 || count > lexicon::IMPORT_MAX_COUNT {
        return Err(Failure(format!(
            "导入的次数要在 1 到 {} 之间(再大就越过首位阈值了,要那样请用 add --count)",
            lexicon::IMPORT_MAX_COUNT
        )));
    }
    let text = if file == std::path::Path::new("-") {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(file)
    }
    .map_err(|e| Failure(format!("读不了 {}:{e}", file.display())))?;
    lexicon::parse_import(&text).map_err(|problems| {
        let lines: Vec<String> = problems
            .iter()
            .map(|p| format!("第 {} 行:{}", p.line, p.reason))
            .collect();
        Failure(format!(
            "导入文件有不合法的行,一条都没导入:\n{}",
            lines.join("\n")
        ))
    })
}

/// 导入:新条目添加;已有的只在次数低于导入次数时调高,不把用户选出来的次数改低。
fn import_items(
    store: &dyn LexiconStore,
    via: &str,
    items: &[lexicon::ImportItem],
    count: u32,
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
        "试运行,没有写入:"
    } else {
        "已导入:"
    };
    Ok((
        json!({"created": created, "raised": raised, "unchanged": unchanged,
               "count": count, "dry_run": dry_run, "via": via}),
        format!(
            "{head}新增 {created} 条,调高 {raised} 条,已有且不低于 {count} 次的 {unchanged} 条没动"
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
    let line = |name: &str, p: &Option<String>| {
        format!(
            "{name}\t{}",
            p.as_deref().unwrap_or("(找不到,需要用参数指定)")
        )
    };
    let text = format!(
        "{}\n{}\n{}",
        line("config", &config),
        line("vocabulary", &vocabulary),
        line("lexicon", &lexicon_file)
    );
    Ok((
        json!({"config": config, "vocabulary": vocabulary, "lexicon": lexicon_file}),
        text,
    ))
}

fn run(cli: Cli) -> Output {
    let ctx = Ctx {
        config_dir: cli.config_dir,
        vocabulary_dir: cli.vocabulary_dir,
        lexicon_file: cli.lexicon_file,
        gateway: cli.gateway,
        offline: cli.offline,
    };
    match cli.command {
        Command::Config(c) => config(&ctx, c),
        Command::VoiceHotword(c) => voice_hotword(&ctx, c),
        Command::VoiceTerm(c) => term(&ctx, c),
        Command::Lexicon(c) => lexicon(&ctx, c),
        Command::Engine(EngineCommand::List) => engine::list(&ctx),
        Command::Engine(EngineCommand::Restart { id }) => engine::restart(&ctx, &id),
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
