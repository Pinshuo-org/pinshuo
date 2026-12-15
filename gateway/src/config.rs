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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    pub gateway: GatewaySection,
    #[serde(default)]
    pub backend: Vec<BackendConfig>,
}

/// `[gateway]` 表。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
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
    /// 输入上下文重排(决策 0022):前端在一次组合的第一个按键里带来程序标识和光标前的文字,Gateway 用它在融合候选里
    /// 把"刚在这里出现过"的候选排前一点。只在本地重排,不转发给任何后端。默认 true;设为 false 则收到也丢弃。
    #[serde(default = "default_voice_correction")]
    pub context_rerank: bool,
    /// 应用档案目录(决策 0022):里面的 `<程序标识>.txt` 每行一个词,这个程序里命中的候选排前。
    /// 不写:`$XDG_DATA_HOME/pinshuo/context/apps`;写 `"off"` 不读应用档案(光标前文字的信号仍然有效)。
    #[serde(default)]
    pub context_dir: Option<String>,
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
