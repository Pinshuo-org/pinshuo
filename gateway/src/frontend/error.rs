//! 前端服务的错误:两类。
//!
//! - [`FrontendError`]:启动和运行时的传输层错误(绑定失败、服务异常结束)。对应 Gateway 进程的退出码 1。
//! - [`Failure`]:业务错误,即 `client.proto` 的 `ClientError`。它进入响应的 error 分支,
//!   不会变成 gRPC 状态。`invalidates` 表示这次失败之后,会话的拼音组合不再可信,需要丢弃。

use std::io;
use std::path::PathBuf;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode;

/// 前端监听和服务的错误。信息只说明地址和原因。
#[derive(Debug, thiserror::Error)]
pub enum FrontendError {
    /// 监听地址已被占用(端口已被别的进程使用)。
    #[error("监听地址 {address} 已被占用")]
    AddressInUse { address: String },

    /// Unix socket 路径已存在。Gateway 不覆盖、不删除已有文件,由使用者处理。
    #[error("unix socket 路径已存在,不会覆盖: {}", path.display())]
    SocketPathExists { path: PathBuf },

    /// Unix socket 路径的父目录不存在。
    #[error("unix socket 路径的父目录不存在: {}", path.display())]
    SocketParentMissing { path: PathBuf },

    /// 其他绑定失败。
    #[error("监听 {address} 失败: {source}")]
    Bind {
        address: String,
        #[source]
        source: io::Error,
    },

    /// 服务运行时的传输错误。
    #[error("前端服务运行失败: {0}")]
    Serve(#[from] tonic::transport::Error),

    /// 服务任务异常结束(例如 panic)。
    #[error("前端服务任务异常结束: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// 业务失败:对应 `ClientError`。`message` 是固定的简短说明,不含识别文字或拼音内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Failure {
    pub code: ClientErrorCode,
    pub message: &'static str,
    /// 为真:会话的拼音组合不可信(后端可能仍持有它),需要丢弃,并在下次使用前重置后端。
    pub invalidates: bool,
}

impl Failure {
    pub const fn new(code: ClientErrorCode, message: &'static str, invalidates: bool) -> Self {
        Self {
            code,
            message,
            invalidates,
        }
    }

    /// 能力不可用:后端不可用、降级到不可用、调用超时或断开。前端应把按键交还应用。
    pub const fn unavailable() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "拼音能力不可用,按键已交还应用",
            true,
        )
    }

    /// 组合已丢弃(后端断开、换代或不可用)。用于 PinyinEvents 的 `composition_lost` 事件,告知前端清空预编辑。
    pub const fn composition_lost() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "拼音组合已丢弃,请清空预编辑",
            false,
        )
    }

    pub const fn unknown_session() -> Self {
        Self::new(ClientErrorCode::UnknownSession, "会话不存在或已关闭", false)
    }

    pub const fn invalid_request(message: &'static str) -> Self {
        Self::new(ClientErrorCode::InvalidRequest, message, false)
    }

    pub const fn stale_candidates() -> Self {
        Self::new(
            ClientErrorCode::StaleCandidates,
            "候选已过期或当前没有候选",
            false,
        )
    }

    pub const fn invalid_candidate() -> Self {
        Self::new(
            ClientErrorCode::InvalidCandidate,
            "候选下标超出当前页",
            false,
        )
    }

    pub const fn internal(message: &'static str) -> Self {
        Self::new(ClientErrorCode::Internal, message, true)
    }

    // -- 语音(G3)。语音的失败不丢弃拼音组合,所以 invalidates 一律为假。

    /// 语音能力不可用:后端不可用、超时或断开。拼音不受影响。
    pub const fn speech_unavailable() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "语音能力不可用,拼音照常可用",
            false,
        )
    }

    /// 语音会话在后端侧已经不存在(后端重启或断开之后)。会话仍然可用,可以重新按下。
    pub const fn speech_lost() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "语音会话已丢失,请重新按下",
            false,
        )
    }

    /// 松开后等待最终结果超时。
    pub const fn speech_timeout() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "语音识别超时,未得到最终结果",
            false,
        )
    }

    /// 同一会话的语音仍在进行中,拼音请求和重复按下都返回这个。
    pub const fn speech_in_progress() -> Self {
        Self::new(
            ClientErrorCode::SpeechInProgress,
            "语音仍在进行中,请先松开或取消",
            false,
        )
    }

    /// 拼音组合非空时不能开始语音。组合不被丢弃,前端应先选词或重置。
    pub const fn pinyin_composing() -> Self {
        Self::new(
            ClientErrorCode::PinyinComposing,
            "拼音组合未空,不能开始语音,请先选词或重置",
            false,
        )
    }

    /// 没有进行中的语音时松开。
    pub const fn not_in_speech() -> Self {
        Self::new(ClientErrorCode::NotInSpeech, "没有进行中的语音", false)
    }

    /// 没有可重新打开的上一次选择(`SpeechReopenChoice`)。
    pub const fn no_previous_choice() -> Self {
        Self::new(
            ClientErrorCode::NoPreviousChoice,
            "没有可重新打开的上一次选择",
            false,
        )
    }

    /// 引擎正被另一个会话占用。两个会话互不丢弃对方的组合或语音。
    pub const fn engine_busy() -> Self {
        Self::new(
            ClientErrorCode::EngineBusy,
            "引擎正被另一个会话占用,请稍后再试",
            false,
        )
    }

    /// 语音必须先打开事件流:结果只经 SessionEvents 送达,没有流就无处可送。
    pub const fn speech_needs_event_stream() -> Self {
        Self::new(
            ClientErrorCode::InvalidRequest,
            "语音需要先打开 SessionEvents 事件流",
            false,
        )
    }

    /// 转成协议消息。
    pub fn to_proto(self) -> pb::ClientError {
        pb::ClientError {
            code: self.code as i32,
            message: self.message.to_string(),
        }
    }
}
