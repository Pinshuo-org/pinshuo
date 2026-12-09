//! `pinshuo-probe`:校验一个拼音或语音后端是否符合引擎协议。
//!
//! 退出码:0 没有失败;1 有失败(`--strict` 时有警告也算);2 参数无效或连不上后端。

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use pinshuo_probe::{connect, run, Expectation, Options, Profile, Target};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProfileArg {
    /// 按后端声明的能力检查
    Auto,
    /// 只查声明和健康
    Declaration,
    /// 声明、健康和拼音(后端必须声明拼音)
    Pinyin,
    /// 声明、健康和语音(后端必须声明语音)
    Speech,
    /// 拼音和语音都要求
    Full,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FormatArg {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-probe",
    version,
    about = "拼说后端校验程序:检查后端的声明和行为是否符合引擎协议(protocol/engine)"
)]
struct Cli {
    /// 后端地址:unix:/绝对路径,或 tcp:主机:端口
    #[arg(value_name = "ADDR")]
    address: Target,

    /// 校验哪些部分
    #[arg(long, value_enum, default_value_t = ProfileArg::Auto)]
    profile: ProfileArg,

    /// 声明里必须有的注解或标签,`键` 或 `键=值`,可重复。例如 feature.pinshuo.dev/candidate-depth=1
    #[arg(long = "require", value_name = "KEY[=VALUE]")]
    require: Vec<Expectation>,

    /// 内容检查:`拼音=文字`,输入这串拼音后候选里应该有这段文字,可重复。缺省检查 nihao=你好
    #[arg(long = "expect-candidate", value_name = "PINYIN=TEXT", value_parser = parse_content)]
    expect_candidates: Vec<(String, String)>,

    /// 警告也算失败
    #[arg(long)]
    strict: bool,

    /// 输出格式
    #[arg(long, value_enum, default_value_t = FormatArg::Text)]
    format: FormatArg,

    /// 每个 RPC 的等待上限,毫秒
    #[arg(long, value_name = "MS", default_value_t = 3000)]
    timeout_ms: u64,

    /// 语音:松开后等待 final 或 no_speech 的上限,毫秒
    #[arg(long, value_name = "MS", default_value_t = 10000)]
    speech_timeout_ms: u64,

    /// 语音:按下后按住多久再松开,毫秒(真实引擎连麦克风要一百多毫秒,太短会录不到音频)
    #[arg(long, value_name = "MS", default_value_t = 400)]
    speech_hold_ms: u64,

    /// 在输出里带上候选、上屏文字的明文(默认只给数量,识别和输入内容不进日志)
    #[arg(long)]
    show_text: bool,
}

fn parse_content(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((p, t)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()) && !t.is_empty() => {
            Ok((p.to_ascii_lowercase(), t.to_string()))
        }
        _ => Err("写成 拼音=文字,拼音只含字母".to_string()),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let options = Options {
        profile: match cli.profile {
            ProfileArg::Auto => Profile::Auto,
            ProfileArg::Declaration => Profile::Declaration,
            ProfileArg::Pinyin => Profile::Pinyin,
            ProfileArg::Speech => Profile::Speech,
            ProfileArg::Full => Profile::Full,
        },
        timeout: Duration::from_millis(cli.timeout_ms),
        speech_timeout: Duration::from_millis(cli.speech_timeout_ms),
        speech_hold: Duration::from_millis(cli.speech_hold_ms),
        require: cli.require,
        expect_candidates: cli.expect_candidates,
        show_text: cli.show_text,
    };
    let channel = match connect(&cli.address).await {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let report = run(channel, &cli.address.to_string(), &options).await;
    match cli.format {
        FormatArg::Text => print!("{}", report.render_text()),
        FormatArg::Json => println!("{}", report.render_json()),
    }
    if report.passed(cli.strict) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
