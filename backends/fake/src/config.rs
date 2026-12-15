//! 假后端的配置:能力、健康、语音脚本和故障注入。库 API 与命令行共用这一份结构体。

use std::fmt;
use std::time::Duration;

use pinshuo_proto::Capability;

use crate::error::FakeError;

/// 健康状态。原因由状态推出:就绪为 NONE,降级为 SLOW_RESPONSE,不可用为 FAILED。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    Ready,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthConfig {
    pub state: HealthState,
    /// 给人看的简短说明,不含识别文字。
    pub detail: String,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            state: HealthState::Ready,
            detail: String::new(),
        }
    }
}

/// 语音脚本:按住说话、松开后依次返回的内容。
///
/// 一次会话的轮询顺序:松开前和松开后的前 `pending_polls` 次返回 pending;
/// 之后返回 `draft_count` 次草稿(逐步变长的前缀);再之后返回 final。
/// `no_speech` 为真时,pending 之后直接返回 no_speech,不出草稿和最终结果。
#[derive(Clone, PartialEq, Eq)]
pub struct SpeechConfig {
    /// 松开后最终返回的文字。固定不变,且不写入日志。
    pub final_text: String,
    pub no_speech: bool,
    pub pending_polls: u32,
    pub draft_count: u32,
    /// 声明并提供输入电平(SpeechLevel):录音中依次返回 0.2、0.4、0.6、0.8,再从 0.2 重新开始。
    pub level: bool,
}

impl Default for SpeechConfig {
    fn default() -> Self {
        Self {
            final_text: "你好".to_string(),
            no_speech: false,
            pending_polls: 1,
            draft_count: 2,
            level: false,
        }
    }
}

impl fmt::Debug for SpeechConfig {
    // 调试输出不带文字内容,只给字数,避免识别文字进入日志。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeechConfig")
            .field("final_text_chars", &self.final_text.chars().count())
            .field("no_speech", &self.no_speech)
            .field("pending_polls", &self.pending_polls)
            .field("draft_count", &self.draft_count)
            .field("level", &self.level)
            .finish()
    }
}

/// 故障注入。计数针对所有 RPC,从 1 开始。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    /// 每个 RPC 在处理前固定等待的时长。
    pub delay: Duration,
    /// 第 N 次调用(含)之后的每次调用返回 gRPC UNAVAILABLE。前 N 次正常。
    pub fail_after_calls: Option<u64>,
    /// 引擎不可用:会话类 RPC 返回 ENGINE_UNAVAILABLE 业务错误,健康状态也报告不可用。
    pub engine_unavailable: bool,
    /// 服务启动后经过这段时间就断开:关闭监听和全部连接。
    pub disconnect_after: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeConfig {
    /// 引擎标识,用于配置和日志,例如 "fake"。
    pub engine_id: String,
    /// 声明的能力。至少一项;未声明的能力调用返回 gRPC UNIMPLEMENTED。
    pub capabilities: Vec<Capability>,
    pub health: HealthConfig,
    pub speech: SpeechConfig,
    pub faults: Faults,
    /// 声明接受词表(SetVocabulary)。为假时 SetVocabulary 返回 gRPC UNIMPLEMENTED。
    pub supports_vocabulary: bool,
    /// 自定义拼音词条(拼音, 候选文字),替换内置词表里同一拼音的词条。缺省为空。
    /// 测试用:让几台假后端对同一串拼音给出不同候选(决策 0009)。
    pub pinyin_lexicon: Vec<(String, Vec<String>)>,
    /// 预编辑用撇号分音节(`ni'hao`),像真实的豆包引擎那样;`consumed_lens` 也按带撇号的预编辑计数。
    /// 缺省为假:预编辑就是输入的字母。测试用:让几台假后端的预编辑写法不同(决策 0009)。
    pub apostrophe_preedit: bool,
    /// 声明接受读深(PinyinCandidates,决策 0018),值是读深时返回的候选页数上限;0 为不声明。
    /// 声明后:按键只返回第一页候选,读深才返回后面的页。测试用。
    pub candidate_depth_pages: u32,
    /// 声明特性 `resource-usage` 并在健康检查里报告这份占用(决策 0026)。`None` 为不声明。测试用。
    pub resource_usage: Option<FakeResources>,
    /// 声明各能力的优先级参数(`param.pinshuo.dev/<能力>-priority`,决策 0028)。缺省为空:不声明。测试用。
    pub priorities: Vec<(Capability, u32)>,
    /// 声明特性 `self-learning`(后端自己会学习,决策 0037)。测试用。
    pub self_learning: bool,
    /// 声明特性 `key-batch` 并处理 `PinyinKeyRequest.more_keys`(决策 0033)。测试用。
    pub key_batch: bool,
}

/// 假后端报告的资源占用。CPU 累计时间随墙钟走,恒为 50% 的单核占用,好让折算结果可预期。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeResources {
    pub memory_bytes: u64,
    pub memory_limit_bytes: u64,
    pub pids: u32,
    pub disk_bytes: u64,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            engine_id: "fake".to_string(),
            capabilities: vec![Capability::Pinyin, Capability::Speech],
            health: HealthConfig::default(),
            speech: SpeechConfig::default(),
            faults: Faults::default(),
            supports_vocabulary: false,
            pinyin_lexicon: Vec::new(),
            apostrophe_preedit: false,
            candidate_depth_pages: 0,
            resource_usage: None,
            priorities: Vec::new(),
            self_learning: false,
            key_batch: false,
        }
    }
}

impl FakeConfig {
    /// 检查取值。无效取值直接报错,不静默改成默认值。
    pub fn validate(&self) -> Result<(), FakeError> {
        if self.engine_id.trim().is_empty() {
            return Err(FakeError::Config("engine_id 不能为空".to_string()));
        }
        if self.capabilities.is_empty() {
            return Err(FakeError::Config("至少要声明一项能力".to_string()));
        }
        if self.speech.final_text.is_empty() {
            return Err(FakeError::Config("语音最终文字不能为空".to_string()));
        }
        Ok(())
    }

    pub fn declares(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}
