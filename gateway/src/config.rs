//! Gateway 配置:TOML 解析、字段校验和默认值。
//!
//! 规则:
//! - 必填项(`gateway.listen`、每个后端的 `id` 和 `address`)缺失,报错。
//! - 调节项(超时、间隔、重试)缺省时使用这里定义的默认值,并在 `deploy/gateway.example.toml` 里全部列出。
//! - 取值无效(地址格式、范围、重复 id、没有后端)一律报明确错误,不静默改用默认值或其他传输。
//! - 未知字段报错,防止拼错字段名后被忽略。

use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::status::{Hosting, Location};

/// 单次请求超时的默认值(毫秒)。
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 500;
/// 建立连接超时的默认值(毫秒)。
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 1000;
/// 健康检查间隔的默认值(毫秒)。
pub const DEFAULT_HEALTH_INTERVAL_MS: u64 = 1000;
/// 重连首次等待的默认值(毫秒),之后每次翻倍。
pub const DEFAULT_RETRY_INITIAL_MS: u64 = 200;
/// 重连等待上限的默认值(毫秒)。
pub const DEFAULT_RETRY_MAX_MS: u64 = 5000;
/// 松开语音后等待最终结果的上限的默认值(毫秒)。超过即结束本段语音并告知前端(G3)。
pub const DEFAULT_SPEECH_FINAL_TIMEOUT_MS: u64 = 10_000;
/// 多引擎语音:第一个最终结果之后再等其余引擎的默认时间。
pub const DEFAULT_SPEECH_STRAGGLER_WAIT_MS: u64 = 4_000;

/// 自动登记时探测每个后端的超时的默认值(毫秒),连接和读声明各算一次。
pub const DEFAULT_DISCOVER_TIMEOUT_MS: u64 = 2_000;

/// 自动登记的周期重扫间隔的默认值(毫秒)。0 表示关闭周期重扫(决策 0035)。
pub const DEFAULT_DISCOVER_INTERVAL_MS: u64 = 5_000;

/// 任一时长配置项的上限(毫秒):一小时。
pub const MAX_DURATION_MS: u64 = 3_600_000;

/// 后端标识的最大长度。
const MAX_ID_LEN: usize = 32;

/// Gateway 的完整配置。对应 TOML 的 `[gateway]` 表和若干 `[[backend]]` 表。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    pub gateway: GatewaySection,
    #[serde(default)]
    pub backend: Vec<BackendConfig>,
}

/// `[gateway]` 表。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewaySection {
    /// 前端监听地址。G1 只登记和校验,不监听;G2 起使用。
    #[serde(deserialize_with = "de_listen_address")]
    pub listen: ListenAddress,
    /// 松开语音后等待引擎给出最终结果的上限(毫秒)。超过即结束本段语音,前端收到明确错误(G3 起使用)。
    #[serde(default = "default_speech_final_timeout_ms")]
    pub speech_final_timeout_ms: u64,
    /// 同时使用的语音引擎(后端 id,按优先级排列)。缺省为空:语音由唯一声明了语音能力的后端提供,
    /// 两个后端都声明就报冲突(原有行为)。
    /// - 一项:只用这一个后端的语音,不看别的后端的语音声明(用来在几个语音后端里选一个)。
    /// - 两项以上:多引擎语音。一段语音同时交给每个引擎识别,结果相同就合并上屏,不同就让用户选择
    ///   (决策 0007)。第一项是自动选择的首选。
    #[serde(default)]
    pub speech_engines: Vec<String>,
    /// 同时使用的拼音后端(后端 id,按优先级排列;决策 0009)。缺省为空:拼音由唯一声明了拼音能力的后端提供。
    /// - 一项:只用这一个后端的拼音(用来在几个拼音后端里选一个)。
    /// - 两项以上:多拼音后端。每次按键同时交给每个后端,候选按名次融合(RRF),第一项由第一个有候选的后端锚定。
    #[serde(default)]
    pub pinyin_engines: Vec<String>,
    /// 自动登记(决策 0029):一个目录。Gateway 启动时扫描里面的 `<后端 id>.sock`,连上每个套接字读它的声明,
    /// 把答复了的后端登记进来(文件名就是后端 id,地址就是这个套接字),不用逐个写 `[[backend]]`。
    /// `speech_engines`、`pinyin_engines` 没写时,按声明的能力和优先级(`param.pinshuo.dev/*-priority`)自动生成。
    /// - `[[backend]]` 仍然可写,同 id 的以它为准(用来改超时、托管方式、地址),也不再需要至少写一个。
    /// - 写了 `speech_engines` 或 `pinyin_engines` 的,以写的为准,不自动生成。
    /// - 启动后按 `discover_interval_ms` 周期重扫(决策 0035):新出现的套接字被探测并登记,没有答复的下次再试。
    ///   已登记的后端不会被移除或换位置;套接字消失后后端保持登记、显示为不可用。没有答复的套接字(没有后端在听)被跳过。
    /// 不写则关闭,行为与以前完全相同。必须是绝对路径。
    #[serde(default)]
    pub discover: Option<String>,
    /// 自动登记的后端的托管方式声明,给托盘显示用。不写就是未知。
    #[serde(default)]
    pub discover_hosting: Option<Hosting>,
    /// 自动登记时探测每个后端的超时(毫秒)。连接和读声明各算一次。
    #[serde(default = "default_discover_timeout_ms")]
    pub discover_timeout_ms: u64,
    /// 启动后周期重扫 `discover` 目录的间隔(毫秒),缺省 5000。每次扫描结束后等这么久再扫,扫描不会重叠。
    /// 设为 0 关闭周期重扫:只在启动时扫一次,之后出现的套接字不再登记(与决策 0029 相同)。
    /// 没有写 `discover` 时这个值不起作用。
    #[serde(default = "default_discover_interval_ms")]
    pub discover_interval_ms: u64,
    /// 多拼音后端:一次按键里,等次要后端的时间(毫秒)。第一个后端(锚定)等到它自己的请求超时;
    /// 其余后端超过这个时间还没回答,本次组合里不再使用它,下一段组合开始时重新加入。缺省 150。
    #[serde(default = "default_pinyin_lane_wait_ms")]
    pub pinyin_lane_wait_ms: u64,
    /// 多拼音后端的慢路淘汰(决策 0021 第 10 条):次要后端连续这么多次没赶上(超时或出错)就淘汰出队,
    /// 冷却期内不再被询问。0 为关闭淘汰(只保留 0009 的"这一段组合里退出")。缺省 3。
    #[serde(default = "default_pinyin_evict_after_misses")]
    pub pinyin_evict_after_misses: u32,
    /// 被淘汰后第一次的冷却时间(毫秒);冷却到期放一个试探请求,没成功冷却翻倍,最长 `pinyin_evict_cooldown_max_ms`。缺省 5000。
    #[serde(default = "default_pinyin_evict_cooldown_ms")]
    pub pinyin_evict_cooldown_ms: u64,
    /// 淘汰冷却时间的上限(毫秒)。缺省 60000。
    #[serde(default = "default_pinyin_evict_cooldown_max_ms")]
    pub pinyin_evict_cooldown_max_ms: u64,
    /// 按段解析(决策 0021)里等一个次要后端的时间(毫秒)。按段解析不阻塞按键,所以比 `pinyin_lane_wait_ms` 宽松。缺省 600。
    #[serde(default = "default_pinyin_segment_deadline_ms")]
    pub pinyin_segment_deadline_ms: u64,
    /// 多拼音后端的读深(决策 0018):按键停顿后,向声明了读深能力的后端要的候选页数,在后台逐路整合进候选的第 2 页起。
    /// 小于 2 为关闭读深。缺省 5。融合结果只保留前 3 页,读得更深只是让更多引擎一致的候选有机会升上来。
    #[serde(default = "default_pinyin_depth_pages")]
    pub pinyin_depth_pages: u32,
    /// 多拼音后端的读深:最后一个按键之后停顿多久(毫秒)才开始读深。读深会占用引擎,所以要等用户停下来。缺省 200。
    #[serde(default = "default_pinyin_settle_delay_ms")]
    pub pinyin_settle_delay_ms: u64,
    /// 多拼音后端的读深:等一个后端读深的最长时间(毫秒)。到点没回答的那一路保持原来的(较浅的)候选。缺省 800。
    #[serde(default = "default_pinyin_depth_wait_ms")]
    pub pinyin_depth_wait_ms: u64,
    /// 多引擎结果不一致时,选择卡的倒计时(毫秒)。缺省时按差异多少在 3 到 10 秒之间浮动
    /// (1 个字 3 秒,按对数增长,32 个字以上 10 秒);设为 0 则没有倒计时,一直等用户选择。
    #[serde(default)]
    pub speech_choice_wait_ms: Option<u64>,
    /// 多引擎语音:已经有一个引擎给出最终结果后,再等其余还没出结果的引擎的时间(毫秒)。到点还没出结果的
    /// 那一路记为失败,其余照常汇总,免得一个卡住的引擎把选择卡拖到 `speech_final_timeout_ms`。
    /// 缺省 4000;设为 0 则一直等到所有引擎都有结果或总超时。
    #[serde(default = "default_speech_straggler_wait_ms")]
    pub speech_straggler_wait_ms: u64,
    /// 多引擎选择记录(界面的"选中率"条)的文件。不写:`$XDG_DATA_HOME/pinshuo/speech-history.jsonl`
    /// (没有就用 `$HOME/.local/share/pinshuo/...`);写 `"off"` 关闭,不读不写。
    /// 文件里只有次数和类别,没有识别出的文字;只统计最近 90 天。
    #[serde(default)]
    pub speech_history: Option<String>,
    /// 语音音频的采集命令(决策 0045):"程序 参数…",标准输出是 16 kHz、s16le、单声道的原始音频,读哪个麦克风由命令自己决定。
    /// 只有声明了 `audio-input` 的语音后端在场时才会起它,每段语音一个子进程,松开或取消时结束。
    /// 缺省是 `parec --raw --format=s16le --rate=16000 --channels=1 --latency-msec=20`(经 `PULSE_SERVER` 或默认的 PulseAudio、PipeWire 套接字读麦克风)。
    /// 命令起不来时,声明了 `audio-input` 的引擎这一段不可用,Gateway 不会让它去读别的麦克风。
    #[serde(default = "default_speech_audio_command")]
    pub speech_audio_command: Vec<String>,
    /// 每段语音在内存里缓存的音频秒数上限(决策 0045)。后端重试时可以要回按下以来的音频;超出上限丢最早的。缺省 60,范围 1 到 600。
    #[serde(default = "default_speech_audio_max_secs")]
    pub speech_audio_max_secs: u32,
    /// 评测语料文件(决策 0032),**默认关闭**:不写、写空串或 `"off"` 都不记。写了路径才记:人在选择卡上确认过的段,
    /// 各引擎自己的识别文字和最终上屏的文字,一行一次,只写这个本机文件(权限 0600),不进日志、不外发。
    /// 这是"记录里没有识别出的文字"(决策 0007 第 8 条)的例外,用来离线重放合并和投票算法;
    /// 重放:`pinshuo-gateway --eval-corpus <文件>`。想清空就删文件。
    #[serde(default)]
    pub speech_corpus: Option<String>,
    /// 词表目录(决策 0008):里面的 `voice-terms/*.txt`(`正确写法 | 误识别写法`)和 `hotwords/*.txt`(`词 拼音`)。
    /// 不写:`$XDG_DATA_HOME/pinshuo/vocabulary`,它不存在而台阶输入法的 `…/taijie-ime/vocabulary` 存在时读台阶的;
    /// 写 `"off"` 关闭词表(不替换、不下发)。文件改了下一段语音就生效,不用重启。
    #[serde(default)]
    pub vocabulary_dir: Option<String>,
    /// 识别结果出来后,按词表把误识别写法替换成正确写法,并让含术语的结果在选择卡上靠前。
    /// 替换只在本地,不向引擎提交。设为 false 只关闭这一项,词表仍会下发给声明了词表能力的后端。
    #[serde(default = "default_voice_correction")]
    pub voice_correction: bool,
    /// 在精确替换之后,按读音把识别结果里"读起来像热词"的片段改成热词(决策 0036):不要求词表里写明误识别写法。
    /// 默认 false:门槛是窄的(2 个字只收同音,3 个字及以上最多一半是近音),但还没有真人语音的数据验证,先关着。
    /// 只在 `voice_correction = true` 时有效;只在本地改,不向引擎提交。
    #[serde(default)]
    pub voice_fuzzy_correction: bool,
    /// 输入上下文重排(决策 0022):前端在一次组合的第一个按键里带来程序标识和光标前的文字,Gateway 用它在融合候选里
    /// 把"刚在这里出现过"的候选排前一点。只在本地重排,不转发给任何后端。默认 true;设为 false 则收到也丢弃。
    #[serde(default = "default_voice_correction")]
    pub context_rerank: bool,
    /// 应用档案目录(决策 0022):里面的 `<程序标识>.txt` 每行一个词,这个程序里命中的候选排前。
    /// 不写:`$XDG_DATA_HOME/pinshuo/context/apps`;写 `"off"` 不读应用档案(光标前文字的信号仍然有效)。
    #[serde(default)]
    pub context_dir: Option<String>,
    /// 个人拼音词库(决策 0037)的总开关。**默认 true**(决策 0042):词库只在多拼音后端的融合路径里学习和应用,
    /// 单后端时不学、不改候选,所以没有第二个拼音后端就什么也不会写进词库文件;有了第二个后端,学到的词自动记到本机文件。
    /// 写 `false` 关闭:Gateway 不读、不写、不应用词库,行为与没有这个功能时完全相同。
    #[serde(default = "default_lexicon")]
    pub lexicon: bool,
    /// 词库文件。不写:`$XDG_DATA_HOME/pinshuo/lexicon.jsonl`(没有就用 `$HOME/.local/share/pinshuo/...`);
    /// 写 `"off"` 只放内存、不落盘。目录 0700,文件 0600。
    #[serde(default)]
    pub lexicon_path: Option<String>,
    /// 决策事件导出(决策 0049),**默认关闭**:不写就不绑定导出服务,也不往缓冲里记任何事件。写了地址就开启,
    /// 并视为用户同意收集决策事件里的全部内容(拼音字母、候选和选中的文字、语音各引擎的识别文字)。
    /// 写法同 `listen`:`unix:/绝对路径` 或 `tcp:127.0.0.1:端口`,不能和 `listen` 相同。
    /// Gateway 只提供拉取服务(`protocol/ingest/ingest.proto`),不主动连任何下游;事件先进内存里的有界缓冲。
    #[serde(default, deserialize_with = "de_optional_listen_address")]
    pub export_listen: Option<ListenAddress>,
    /// 导出缓冲最多放多少条事件。写满覆盖最旧的。缺省 5000,范围 100 到 1000000。
    #[serde(default = "default_export_buffer_events")]
    pub export_buffer_events: u32,
    /// 导出缓冲占用的内存上限(字节,按事件的编码长度算)。缺省 16 MiB,范围 1 MiB 到 1 GiB。
    #[serde(default = "default_export_buffer_bytes")]
    pub export_buffer_bytes: u64,
    /// 设置目录(决策 0051):Gateway 只读它里面的 `engine-restart-times`、`engine-restart-engines`,到点让引擎容器里的监督程序
    /// 重启引擎进程。编排把用户的配置目录只读挂到 `/settings`。不写或写 `"off"`:没有定时重启(管理服务里的手动重启不受影响)。
    /// 需要同时写了 `discover`:控制 socket `<id>.ctl` 放在自动登记扫的那个目录里。要按本地时间触发,容器要有 `/etc/localtime`(`--tz=local`)。
    #[serde(default)]
    pub settings_dir: Option<String>,
    /// 词库最多多少条;满了淘汰得分最低的。缺省 5000。
    #[serde(default = "default_lexicon_capacity")]
    pub lexicon_capacity: u32,
    /// 得分的半衰期(天):`得分 = 次数 × 0.5^(距上次使用的天数 / 半衰期)`。缺省 30。
    #[serde(default = "default_lexicon_half_life_days")]
    pub lexicon_half_life_days: u32,
    /// 学习的最大词长(字)。更长的候选不存,长句靠分几次选词累积。缺省 8。
    #[serde(default = "default_lexicon_max_chars")]
    pub lexicon_max_chars: u32,
    /// 个人得分不低于它,词库里的词才可能取代首选(约等于最近选过这么多次)。缺省 5.0。
    #[serde(default = "default_lexicon_first_threshold")]
    pub lexicon_first_threshold: f64,
    /// 补入词库里引擎没给出的词:`"off"` 不补;`"full"` 只补消耗整个预编辑的;`"prefix"` 也补只消耗前缀的
    /// (选中后上屏、再把剩余字母重放给各后端)。缺省 `"full"`。
    #[serde(default)]
    pub lexicon_inject: InjectMode,
    /// 句内修正(决策 0044):整句候选里读音(字母)和词库条目一致、写法不同的一段,换成词库的写法,作为新候选
    /// 放在原候选之后;词库得分不低于首位阈值时取代原候选。`false` 关闭。缺省 `true`。
    #[serde(default = "default_lexicon_correct")]
    pub lexicon_correct: bool,
    /// 自己会学习的拼音后端(后端 id)。它们给出的候选只拿缩小的个人加分,免得引擎和 Gateway 重复抬同一个词。
    /// 后端也可以自己声明可选特性 `feature.pinshuo.dev/self-learning`。缺省为空:没配置的后端按"不学习"处理。
    #[serde(default)]
    pub lexicon_self_learning: Vec<String>,
    /// 自学习后端的个人加分系数,0 到 1;0 为不加。缺省 0。
    #[serde(default)]
    pub lexicon_self_learning_factor: f64,
}

/// 词库补入的模式(决策 0037)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectMode {
    /// 不补。
    Off,
    /// 只补消耗整个预编辑的词。
    #[default]
    Full,
    /// 也补只消耗前缀的词。
    Prefix,
}

impl GatewaySection {
    /// 松开后等待最终结果的上限。
    pub fn speech_final_timeout(&self) -> Duration {
        Duration::from_millis(self.speech_final_timeout_ms)
    }

    /// 有引擎出结果后等其余引擎的时间。None:不单独设限,等到总超时。
    pub fn speech_straggler_wait(&self) -> Option<Duration> {
        (self.speech_straggler_wait_ms > 0)
            .then(|| Duration::from_millis(self.speech_straggler_wait_ms))
    }

    /// 多拼音后端里次要后端的等待时间。
    pub fn pinyin_lane_wait(&self) -> Duration {
        Duration::from_millis(self.pinyin_lane_wait_ms)
    }

    /// 慢路淘汰的参数(决策 0021)。
    pub fn pinyin_evict_cooldown(&self) -> Duration {
        Duration::from_millis(self.pinyin_evict_cooldown_ms)
    }

    pub fn pinyin_evict_cooldown_max(&self) -> Duration {
        Duration::from_millis(self.pinyin_evict_cooldown_max_ms.max(self.pinyin_evict_cooldown_ms))
    }

    /// 按段解析里等次要后端的时间。
    pub fn pinyin_segment_deadline(&self) -> Duration {
        Duration::from_millis(self.pinyin_segment_deadline_ms)
    }

    /// 读深前的停顿。
    pub fn pinyin_settle_delay(&self) -> Duration {
        Duration::from_millis(self.pinyin_settle_delay_ms)
    }

    /// 等一个后端读深的最长时间。
    pub fn pinyin_depth_wait(&self) -> Duration {
        Duration::from_millis(self.pinyin_depth_wait_ms)
    }
}

/// 一个 `[[backend]]` 登记项。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendConfig {
    /// 后端标识,在配置内唯一。
    pub id: String,
    /// 后端地址:`unix:/绝对路径` 或 `tcp:主机:端口`。
    #[serde(deserialize_with = "de_backend_address")]
    pub address: BackendAddress,
    /// 托管方式声明:`container` 或 `process`。不写就是未知,托盘显示"未知"。Gateway 不探测。
    #[serde(default)]
    pub hosting: Option<Hosting>,
    /// 位置声明:`local` 或 `remote`。不写时,`unix:` 和回环 `tcp:` 推为本地,其余未知。
    #[serde(default)]
    pub location: Option<Location>,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_health_interval_ms")]
    pub health_interval_ms: u64,
    #[serde(default = "default_retry_initial_ms")]
    pub retry_initial_ms: u64,
    #[serde(default = "default_retry_max_ms")]
    pub retry_max_ms: u64,
}

/// 地址字段的反序列化:先取字符串,再用同一套解析规则校验。错误信息原样进入配置错误。
fn de_listen_address<'de, D>(deserializer: D) -> Result<ListenAddress, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    ListenAddress::try_from(text).map_err(serde::de::Error::custom)
}

fn de_optional_listen_address<'de, D>(deserializer: D) -> Result<Option<ListenAddress>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        None => Ok(None),
        Some(text) => ListenAddress::try_from(text).map(Some).map_err(serde::de::Error::custom),
    }
}

fn de_backend_address<'de, D>(deserializer: D) -> Result<BackendAddress, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    BackendAddress::try_from(text).map_err(serde::de::Error::custom)
}

fn default_request_timeout_ms() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_MS
}

fn default_connect_timeout_ms() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_MS
}

fn default_health_interval_ms() -> u64 {
    DEFAULT_HEALTH_INTERVAL_MS
}

fn default_retry_initial_ms() -> u64 {
    DEFAULT_RETRY_INITIAL_MS
}

fn default_retry_max_ms() -> u64 {
    DEFAULT_RETRY_MAX_MS
}

fn default_discover_timeout_ms() -> u64 {
    DEFAULT_DISCOVER_TIMEOUT_MS
}

fn default_discover_interval_ms() -> u64 {
    DEFAULT_DISCOVER_INTERVAL_MS
}

/// 缺省的音频采集命令。16 kHz 单声道 s16le 是引擎协议 `AUDIO_FORMAT_PCM_S16LE_16K_MONO` 的格式。
pub const DEFAULT_SPEECH_AUDIO_COMMAND: &[&str] = &[
    "parec",
    "--raw",
    "--format=s16le",
    "--rate=16000",
    "--channels=1",
    "--latency-msec=20",
];

/// 音频缓存秒数的缺省值和上限。
pub const DEFAULT_SPEECH_AUDIO_MAX_SECS: u32 = 60;
pub const MAX_SPEECH_AUDIO_MAX_SECS: u32 = 600;

fn default_speech_audio_command() -> Vec<String> {
    DEFAULT_SPEECH_AUDIO_COMMAND.iter().map(|s| s.to_string()).collect()
}

fn default_speech_audio_max_secs() -> u32 {
    DEFAULT_SPEECH_AUDIO_MAX_SECS
}

fn default_speech_straggler_wait_ms() -> u64 {
    DEFAULT_SPEECH_STRAGGLER_WAIT_MS
}

fn default_pinyin_lane_wait_ms() -> u64 {
    150
}

fn default_pinyin_evict_after_misses() -> u32 {
    3
}

fn default_pinyin_evict_cooldown_ms() -> u64 {
    5000
}

fn default_pinyin_evict_cooldown_max_ms() -> u64 {
    60_000
}

fn default_pinyin_segment_deadline_ms() -> u64 {
    600
}

fn default_pinyin_depth_pages() -> u32 {
    5
}

fn default_pinyin_settle_delay_ms() -> u64 {
    200
}

fn default_pinyin_depth_wait_ms() -> u64 {
    800
}

fn default_voice_correction() -> bool {
    true
}

fn default_lexicon() -> bool {
    true
}

fn default_lexicon_correct() -> bool {
    true
}

/// 导出缓冲的取值范围(决策 0049)。
pub const MIN_EXPORT_BUFFER_EVENTS: u32 = 100;
pub const MAX_EXPORT_BUFFER_EVENTS: u32 = 1_000_000;
pub const MIN_EXPORT_BUFFER_BYTES: u64 = 1 << 20;
pub const MAX_EXPORT_BUFFER_BYTES: u64 = 1 << 30;

fn default_export_buffer_events() -> u32 {
    5000
}

fn default_export_buffer_bytes() -> u64 {
    16 << 20
}

fn default_lexicon_capacity() -> u32 {
    5000
}

fn default_lexicon_half_life_days() -> u32 {
    30
}

fn default_lexicon_max_chars() -> u32 {
    8
}

fn default_lexicon_first_threshold() -> f64 {
    5.0
}

fn default_speech_final_timeout_ms() -> u64 {
    DEFAULT_SPEECH_FINAL_TIMEOUT_MS
}

impl BackendConfig {
    /// 自动登记出来的后端:地址是它的套接字,调节项都用默认值。
    pub(crate) fn discovered(id: String, socket: PathBuf, hosting: Option<Hosting>) -> Self {
        Self {
            id,
            address: BackendAddress::Unix(socket),
            hosting,
            location: None,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            health_interval_ms: DEFAULT_HEALTH_INTERVAL_MS,
            retry_initial_ms: DEFAULT_RETRY_INITIAL_MS,
            retry_max_ms: DEFAULT_RETRY_MAX_MS,
        }
    }

    /// 托管方式:只看声明,没声明是未知。
    pub fn hosting(&self) -> Hosting {
        self.hosting.unwrap_or_default()
    }

    /// 位置:声明优先;没声明时 unix 套接字和回环地址推为本地,其余(包括容器服务名)未知。
    pub fn location(&self) -> Location {
        self.location
            .unwrap_or_else(|| self.address.inferred_location())
    }

    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    pub fn connect_timeout(&self) -> Duration {
        Duration::from_millis(self.connect_timeout_ms)
    }

    pub fn health_interval(&self) -> Duration {
        Duration::from_millis(self.health_interval_ms)
    }

    pub fn retry_initial(&self) -> Duration {
        Duration::from_millis(self.retry_initial_ms)
    }

    pub fn retry_max(&self) -> Duration {
        Duration::from_millis(self.retry_max_ms)
    }
}

/// 前端监听地址。只接受 `unix:/绝对路径` 和 `tcp:127.0.0.1:端口`(回环地址,端口不为 0)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddress {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

/// 后端地址。`unix:/绝对路径`,或 `tcp:主机:端口`。主机可以是容器服务名,不限于回环地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendAddress {
    Unix(PathBuf),
    Tcp { host: String, port: u16 },
}

impl BackendAddress {
    /// 只凭地址能确定的位置:unix 套接字一定在本机;tcp 主机是回环地址或 `localhost` 也在本机。
    /// 其余(容器服务名、局域网地址、域名)可能是同机容器也可能是远程,不猜,返回未知。
    pub fn inferred_location(&self) -> Location {
        match self {
            BackendAddress::Unix(_) => Location::Local,
            BackendAddress::Tcp { host, .. } => {
                let loopback = host.eq_ignore_ascii_case("localhost")
                    || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
                if loopback {
                    Location::Local
                } else {
                    Location::Unknown
                }
            }
        }
    }
}

impl TryFrom<String> for ListenAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if let Some(path) = text.strip_prefix("unix:") {
            return Ok(ListenAddress::Unix(absolute_unix_path(path, &text)?));
        }
        if let Some(sock) = text.strip_prefix("tcp:") {
            let addr: SocketAddr = sock.parse().map_err(|_| {
                format!("监听地址无效,tcp 需要写成 tcp:127.0.0.1:端口,收到: {text}")
            })?;
            if !addr.ip().is_loopback() {
                return Err(format!("监听地址只允许回环地址,收到 {}: {text}", addr.ip()));
            }
            if addr.port() == 0 {
                return Err(format!("监听端口不能为 0: {text}"));
            }
            return Ok(ListenAddress::Tcp(addr));
        }
        Err(format!(
            "监听地址无效,只接受 unix:/绝对路径 或 tcp:127.0.0.1:端口,收到: {text}"
        ))
    }
}

impl TryFrom<String> for BackendAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if let Some(path) = text.strip_prefix("unix:") {
            return Ok(BackendAddress::Unix(absolute_unix_path(path, &text)?));
        }
        if let Some(sock) = text.strip_prefix("tcp:") {
            let invalid = || {
                format!("后端地址无效,tcp 需要写成 tcp:主机:端口(IPv6 写成 tcp:[地址]:端口),收到: {text}")
            };
            let (host, port) = sock.rsplit_once(':').ok_or_else(invalid)?;
            let host = match host.strip_prefix('[') {
                Some(inner) => inner.strip_suffix(']').ok_or_else(invalid)?,
                None => host,
            };
            if host.is_empty() {
                return Err(invalid());
            }
            let port: u16 = port.parse().map_err(|_| invalid())?;
            if port == 0 {
                return Err(format!("后端端口不能为 0: {text}"));
            }
            return Ok(BackendAddress::Tcp {
                host: host.to_string(),
                port,
            });
        }
        Err(format!(
            "后端地址无效,只接受 unix:/绝对路径 或 tcp:主机:端口,收到: {text}"
        ))
    }
}

fn absolute_unix_path(path: &str, text: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("unix 地址必须是绝对路径(unix:/路径): {text}"))
    }
}

impl fmt::Display for BackendAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendAddress::Unix(path) => write!(f, "unix:{}", path.display()),
            BackendAddress::Tcp { host, port } if host.contains(':') => {
                write!(f, "tcp:[{host}]:{port}")
            }
            BackendAddress::Tcp { host, port } => write!(f, "tcp:{host}:{port}"),
        }
    }
}

/// 配置错误。信息只说明原因和配置项,不含识别文字或拼音内容。
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("读取配置文件失败 {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("配置文件解析失败: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("配置项 {field} 无效:{message}")]
    Invalid { field: String, message: String },
    #[error("后端 id 重复: {0}")]
    DuplicateBackend(String),
    #[error("至少要登记一个后端(需要 [[backend]] 表)")]
    NoBackends,
}

impl GatewayConfig {
    /// 读取并校验配置文件。
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&text)
    }

    /// 解析并校验 TOML 文本。
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        let config: GatewayConfig = toml::from_str(text)?;
        config.validate_with(false)?;
        Ok(config)
    }

    /// 校验。`after_discovery` 为真是自动登记之后的第二遍:这时登记表才完整,后端引用和"至少一个后端"按完整的表查。
    pub(crate) fn validate_with(&self, after_discovery: bool) -> Result<(), ConfigError> {
        let discovering = self.gateway.discover.is_some() && !after_discovery;
        if let Some(dir) = &self.gateway.discover {
            if !Path::new(dir).is_absolute() {
                return Err(invalid(
                    "gateway.discover".to_string(),
                    format!("必须是绝对路径,收到 {dir:?}"),
                ));
            }
        }
        check_duration("gateway", "discover_timeout_ms", self.gateway.discover_timeout_ms)?;
        // 0 表示关闭周期重扫(决策 0035);其他值和其他时长项一样受上限约束。
        if self.gateway.discover_interval_ms != 0 {
            check_duration(
                "gateway",
                "discover_interval_ms",
                self.gateway.discover_interval_ms,
            )?;
        }
        if self.backend.is_empty() && !discovering {
            return Err(ConfigError::NoBackends);
        }
        check_duration(
            "gateway",
            "speech_final_timeout_ms",
            self.gateway.speech_final_timeout_ms,
        )?;
        if let Some(wait) = self.gateway.speech_choice_wait_ms {
            if wait > MAX_DURATION_MS {
                return Err(invalid(
                    "gateway.speech_choice_wait_ms".to_string(),
                    format!("必须在 0 到 {MAX_DURATION_MS} 毫秒之间,收到 {wait}"),
                ));
            }
        }
        if !(1..=MAX_SPEECH_AUDIO_MAX_SECS).contains(&self.gateway.speech_audio_max_secs) {
            return Err(invalid(
                "gateway.speech_audio_max_secs".to_string(),
                format!(
                    "必须在 1 到 {MAX_SPEECH_AUDIO_MAX_SECS} 之间,收到 {}",
                    self.gateway.speech_audio_max_secs
                ),
            ));
        }
        if self.gateway.speech_audio_command.first().map_or(true, |program| program.is_empty()) {
            return Err(invalid(
                "gateway.speech_audio_command".to_string(),
                "不能为空,第一项是程序".to_string(),
            ));
        }
        if self.gateway.speech_straggler_wait_ms > MAX_DURATION_MS {
            return Err(invalid(
                "gateway.speech_straggler_wait_ms".to_string(),
                format!(
                    "必须在 0 到 {MAX_DURATION_MS} 毫秒之间,收到 {}",
                    self.gateway.speech_straggler_wait_ms
                ),
            ));
        }
        let mut seen = HashSet::new();
        for (index, backend) in self.backend.iter().enumerate() {
            let label = format!("backend[{index}]");
            if !valid_id(&backend.id) {
                return Err(invalid(
                    format!("{label}.id"),
                    format!(
                        "后端标识必须是 1 到 {MAX_ID_LEN} 个字母、数字、短横线或下划线,收到 {:?}",
                        backend.id
                    ),
                ));
            }
            if !seen.insert(backend.id.as_str()) {
                return Err(ConfigError::DuplicateBackend(backend.id.clone()));
            }
            if backend.location == Some(Location::Remote)
                && backend.address.inferred_location() == Location::Local
            {
                return Err(invalid(
                    format!("{label}.location"),
                    format!(
                        "地址 {} 在本机,不能声明为 remote;远程后端请用 tcp:主机:端口",
                        backend.address
                    ),
                ));
            }
            check_duration(&label, "request_timeout_ms", backend.request_timeout_ms)?;
            check_duration(&label, "connect_timeout_ms", backend.connect_timeout_ms)?;
            check_duration(&label, "health_interval_ms", backend.health_interval_ms)?;
            check_duration(&label, "retry_initial_ms", backend.retry_initial_ms)?;
            check_duration(&label, "retry_max_ms", backend.retry_max_ms)?;
            if backend.retry_initial_ms > backend.retry_max_ms {
                return Err(invalid(
                    format!("{label}.retry_initial_ms"),
                    format!(
                        "不能大于 retry_max_ms({} > {})",
                        backend.retry_initial_ms, backend.retry_max_ms
                    ),
                ));
            }
        }
        for (field, list) in [
            ("gateway.speech_engines", &self.gateway.speech_engines),
            ("gateway.pinyin_engines", &self.gateway.pinyin_engines),
        ] {
            let mut engines = HashSet::new();
            for id in list {
                if !discovering && !self.backend.iter().any(|backend| &backend.id == id) {
                    return Err(invalid(
                        field.to_string(),
                        format!("引用了没有登记的后端 {id:?}"),
                    ));
                }
                if !engines.insert(id.as_str()) {
                    return Err(invalid(
                        field.to_string(),
                        format!("后端 {id:?} 重复出现"),
                    ));
                }
            }
        }
        check_duration("gateway", "pinyin_lane_wait_ms", self.gateway.pinyin_lane_wait_ms)?;
        check_duration("gateway", "pinyin_evict_cooldown_ms", self.gateway.pinyin_evict_cooldown_ms)?;
        check_duration("gateway", "pinyin_evict_cooldown_max_ms", self.gateway.pinyin_evict_cooldown_max_ms)?;
        check_duration("gateway", "pinyin_segment_deadline_ms", self.gateway.pinyin_segment_deadline_ms)?;
        check_duration("gateway", "pinyin_settle_delay_ms", self.gateway.pinyin_settle_delay_ms)?;
        check_duration("gateway", "pinyin_depth_wait_ms", self.gateway.pinyin_depth_wait_ms)?;
        if self.gateway.pinyin_depth_pages > 20 {
            return Err(invalid(
                "gateway.pinyin_depth_pages".to_string(),
                format!("必须在 0 到 20 之间,收到 {}", self.gateway.pinyin_depth_pages),
            ));
        }
        self.validate_lexicon()?;
        self.validate_export()?;
        Ok(())
    }
}

impl GatewayConfig {
    /// 导出缓冲的取值范围和地址(决策 0049)。关着的时候也检查缓冲大小。
    fn validate_export(&self) -> Result<(), ConfigError> {
        let g = &self.gateway;
        if !(MIN_EXPORT_BUFFER_EVENTS..=MAX_EXPORT_BUFFER_EVENTS).contains(&g.export_buffer_events) {
            return Err(invalid(
                "gateway.export_buffer_events".to_string(),
                format!(
                    "必须在 {MIN_EXPORT_BUFFER_EVENTS} 到 {MAX_EXPORT_BUFFER_EVENTS} 之间,收到 {}",
                    g.export_buffer_events
                ),
            ));
        }
        if !(MIN_EXPORT_BUFFER_BYTES..=MAX_EXPORT_BUFFER_BYTES).contains(&g.export_buffer_bytes) {
            return Err(invalid(
                "gateway.export_buffer_bytes".to_string(),
                format!(
                    "必须在 {MIN_EXPORT_BUFFER_BYTES} 到 {MAX_EXPORT_BUFFER_BYTES} 字节之间,收到 {}",
                    g.export_buffer_bytes
                ),
            ));
        }
        if g.export_listen.as_ref() == Some(&g.listen) {
            return Err(invalid(
                "gateway.export_listen".to_string(),
                "不能和 listen 相同:导出服务单独监听".to_string(),
            ));
        }
        Ok(())
    }

    /// 个人词库的取值范围(决策 0037)。关着的时候也检查:写错的值不该等到打开才发现。
    fn validate_lexicon(&self) -> Result<(), ConfigError> {
        let g = &self.gateway;
        let range = |field: &str, ok: bool, message: &str| -> Result<(), ConfigError> {
            if ok {
                Ok(())
            } else {
                Err(invalid(format!("gateway.{field}"), message.to_string()))
            }
        };
        range(
            "lexicon_capacity",
            (1..=100_000).contains(&g.lexicon_capacity),
            &format!("必须在 1 到 100000 之间,收到 {}", g.lexicon_capacity),
        )?;
        range(
            "lexicon_half_life_days",
            (1..=3650).contains(&g.lexicon_half_life_days),
            &format!("必须在 1 到 3650 天之间,收到 {}", g.lexicon_half_life_days),
        )?;
        range(
            "lexicon_max_chars",
            (2..=32).contains(&g.lexicon_max_chars),
            &format!("必须在 2 到 32 个字之间(单字不学),收到 {}", g.lexicon_max_chars),
        )?;
        range(
            "lexicon_first_threshold",
            g.lexicon_first_threshold.is_finite() && g.lexicon_first_threshold > 0.0,
            &format!("必须是大于 0 的数,收到 {}", g.lexicon_first_threshold),
        )?;
        range(
            "lexicon_self_learning_factor",
            (0.0..=1.0).contains(&g.lexicon_self_learning_factor),
            &format!("必须在 0 到 1 之间,收到 {}", g.lexicon_self_learning_factor),
        )?;
        let mut seen = HashSet::new();
        for id in &g.lexicon_self_learning {
            if !valid_id(id) {
                return Err(invalid(
                    "gateway.lexicon_self_learning".to_string(),
                    format!("后端标识必须是 1 到 {MAX_ID_LEN} 个字母、数字、短横线或下划线,收到 {id:?}"),
                ));
            }
            if !seen.insert(id.as_str()) {
                return Err(invalid(
                    "gateway.lexicon_self_learning".to_string(),
                    format!("后端 {id:?} 重复出现"),
                ));
            }
        }
        Ok(())
    }
}

fn invalid(field: String, message: String) -> ConfigError {
    ConfigError::Invalid { field, message }
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn check_duration(label: &str, name: &str, value: u64) -> Result<(), ConfigError> {
    if value == 0 || value > MAX_DURATION_MS {
        return Err(invalid(
            format!("{label}.{name}"),
            format!("必须在 1 到 {MAX_DURATION_MS} 毫秒之间,收到 {value}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[gateway]
listen = "unix:/tmp/pinshuo-test.sock"
__EXTRA__
[[backend]]
id = "a"
address = "unix:/tmp/a.sock"
"#;

    fn parse(extra: &str) -> Result<GatewayConfig, ConfigError> {
        GatewayConfig::from_toml_str(&BASE.replace("__EXTRA__", extra))
    }

    #[test]
    fn lexicon_defaults() {
        let g = parse("").unwrap().gateway;
        assert!(g.lexicon, "词库默认打开(决策 0042):只在多拼音后端的融合路径里学习");
        assert_eq!(g.lexicon_path, None);
        assert_eq!(g.lexicon_capacity, 5000);
        assert_eq!(g.lexicon_half_life_days, 30);
        assert_eq!(g.lexicon_max_chars, 8);
        assert_eq!(g.lexicon_first_threshold, 5.0);
        assert_eq!(g.lexicon_inject, InjectMode::Full);
        assert!(g.lexicon_self_learning.is_empty());
        assert_eq!(g.lexicon_self_learning_factor, 0.0);
    }

    #[test]
    fn export_is_off_by_default() {
        let g = parse("").unwrap().gateway;
        assert_eq!(g.export_listen, None);
        assert_eq!((g.export_buffer_events, g.export_buffer_bytes), (5000, 16 << 20));
    }

    #[test]
    fn export_values_are_read() {
        let g = parse(
            r#"export_listen = "unix:/tmp/pinshuo-export.sock"
export_buffer_events = 200
export_buffer_bytes = 2097152"#,
        )
        .unwrap()
        .gateway;
        assert_eq!(g.export_listen, Some(ListenAddress::Unix("/tmp/pinshuo-export.sock".into())));
        assert_eq!((g.export_buffer_events, g.export_buffer_bytes), (200, 2 << 20));
    }

    #[test]
    fn export_invalid_values_are_rejected() {
        for (extra, field) in [
            ("export_buffer_events = 99", "export_buffer_events"),
            ("export_buffer_events = 1000001", "export_buffer_events"),
            ("export_buffer_bytes = 1048575", "export_buffer_bytes"),
            ("export_buffer_bytes = 1073741825", "export_buffer_bytes"),
            // 和前端监听相同(测试夹具里 listen 是 unix:/tmp/pinshuo-test.sock)。
            (r#"export_listen = "unix:/tmp/pinshuo-test.sock""#, "export_listen"),
        ] {
            match parse(extra) {
                Err(ConfigError::Invalid { field: got, .. }) => assert_eq!(got, format!("gateway.{field}"), "{extra}"),
                other => panic!("{extra} 应该无效,得到 {other:?}"),
            }
        }
        assert!(parse(r#"export_listen = "http://x""#).is_err());
        assert!(parse(r#"export_listen = "tcp:0.0.0.0:9""#).is_err());
    }

    #[test]
    fn lexicon_can_be_switched_off() {
        assert!(!parse("lexicon = false").unwrap().gateway.lexicon);
    }

    #[test]
    fn lexicon_values_are_read() {
        let g = parse(
            r#"lexicon = true
lexicon_path = "/tmp/x/lexicon.jsonl"
lexicon_capacity = 100
lexicon_half_life_days = 7
lexicon_max_chars = 6
lexicon_first_threshold = 3.5
lexicon_inject = "prefix"
lexicon_self_learning = ["wanxiang", "rime-frost"]
lexicon_self_learning_factor = 0.25"#,
        )
        .unwrap()
        .gateway;
        assert!(g.lexicon);
        assert_eq!(g.lexicon_path.as_deref(), Some("/tmp/x/lexicon.jsonl"));
        assert_eq!((g.lexicon_capacity, g.lexicon_half_life_days, g.lexicon_max_chars), (100, 7, 6));
        assert_eq!(g.lexicon_first_threshold, 3.5);
        assert_eq!(g.lexicon_inject, InjectMode::Prefix);
        assert_eq!(g.lexicon_self_learning, ["wanxiang", "rime-frost"]);
        assert_eq!(g.lexicon_self_learning_factor, 0.25);
        assert_eq!(parse(r#"lexicon_inject = "off""#).unwrap().gateway.lexicon_inject, InjectMode::Off);
    }

    #[test]
    fn lexicon_invalid_values_are_rejected() {
        for (extra, field) in [
            ("lexicon_capacity = 0", "lexicon_capacity"),
            ("lexicon_capacity = 100001", "lexicon_capacity"),
            ("lexicon_half_life_days = 0", "lexicon_half_life_days"),
            ("lexicon_half_life_days = 4000", "lexicon_half_life_days"),
            ("lexicon_max_chars = 1", "lexicon_max_chars"),
            ("lexicon_max_chars = 33", "lexicon_max_chars"),
            ("lexicon_first_threshold = 0.0", "lexicon_first_threshold"),
            ("lexicon_first_threshold = -1.0", "lexicon_first_threshold"),
            ("lexicon_self_learning_factor = 1.5", "lexicon_self_learning_factor"),
            ("lexicon_self_learning_factor = -0.1", "lexicon_self_learning_factor"),
            (r#"lexicon_self_learning = ["bad id"]"#, "lexicon_self_learning"),
            (r#"lexicon_self_learning = ["a", "a"]"#, "lexicon_self_learning"),
        ] {
            match parse(extra) {
                Err(ConfigError::Invalid { field: got, .. }) => {
                    assert_eq!(got, format!("gateway.{field}"), "{extra}");
                }
                other => panic!("{extra} 应被拒绝,实际 {other:?}"),
            }
        }
        // 未知的补入模式是解析错误,不是静默改用默认值。
        assert!(parse(r#"lexicon_inject = "everything""#).is_err());
    }

    #[test]
    fn lexicon_path_off_keeps_it_in_memory() {
        let g = parse(r#"lexicon = true
lexicon_path = "off""#)
            .unwrap()
            .gateway;
        assert_eq!(g.lexicon_path.as_deref(), Some("off"));
        assert_eq!(crate::lexicon::path_from_setting(g.lexicon_path.as_deref()), None);
    }
}
