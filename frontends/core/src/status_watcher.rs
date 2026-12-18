//! 常驻的 Gateway 状态监视:读 Gateway 的 `WatchStatus` 流(不需要会话),把"Gateway 是否在线、各能力和各后端的状态"
//! 整理成界面协议的 `ServiceOverview`,交给订阅者(通常是 [`UiClient::set_service_overview`],由它转给辅助进程的托盘)。
//! 对应 C++ 的 `status-watcher.*`。
//!
//! 规则:
//! - 流在读、收到状态:gateway = CONNECTED,带最近一次完整的能力和后端状态。
//! - 连不上、流中断或读出错:gateway = UNREACHABLE,不带能力和后端(旧数据不能当新的显示);短暂等待后重连。
//!   同一个原因反复失败只通知一次,不会每次重试都刷一遍。
//! - 老的 Gateway 没有 `WatchStatus`(UNIMPLEMENTED):退回按间隔调用 `GetCapabilities`。那时拿到的状态可能没有后端列表。
//! - 日志和通知里不含识别文字;`detail` 是固定短语。
//!
//! 线程:构造时在进程共用的 tokio 运行时上起一个任务;`sink` 在那个线程里被调用,订阅者自己决定要不要换线程。
//! 销毁时中止任务,正在阻塞的读随之取消(服务端那一侧的流结束)。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pinshuo_proto::client::{GetCapabilitiesRequest, StatusOverview, WatchStatusRequest};
use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
use tonic::Code;

use crate::address::GatewayAddress;
use crate::connection::{request_with_deadline, runtime, Connection};
use crate::ui_client::UiClient;

/// 失败后重连前的默认等待。
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(2);
/// 退回 `GetCapabilities` 轮询时的默认间隔。
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// 轮询时单次 `GetCapabilities` 的期限。
const POLL_CALL_TIMEOUT: Duration = Duration::from_secs(2);

const DETAIL_UNREACHABLE: &str = "连不上 Gateway";
const DETAIL_CANCELLED: &str = "状态流已取消";

/// 收到通知的地方。在监视的后台线程里被调用。
pub type Sink = Arc<dyn Fn(ServiceOverview) + Send + Sync>;

/// Gateway 状态流的消息转成界面协议的消息(gateway = CONNECTED)。
pub fn to_service_overview(status: &StatusOverview) -> ServiceOverview {
    ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: status.capabilities.clone(),
        backends: status.backends.clone(),
        detail: String::new(),
        export: status.export.clone(),
    }
}

/// Gateway 连不上时的消息(gateway = UNREACHABLE,没有能力和后端)。
pub fn unreachable_overview(detail: &str) -> ServiceOverview {
    ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: detail.to_string(), ..Default::default() }
}

fn env_off(name: &str) -> bool {
    matches!(std::env::var(name).ok().as_deref(), Some("off" | "0" | "false" | "no"))
}

/// 一次流读完之后 Gateway 那一侧的说法,转成给托盘看的固定短语。
fn detail_for(code: Option<Code>) -> String {
    match code {
        Some(Code::Unavailable) => DETAIL_UNREACHABLE.to_string(),
        Some(Code::Cancelled) => DETAIL_CANCELLED.to_string(),
        // 服务端正常关流(没有错误码)也是中断:Gateway 在关闭。gRPC 状态 OK 记作 0。
        Some(other) => format!("状态流中断(gRPC {})", other as i32),
        None => "状态流中断(gRPC 0)".to_string(),
    }
}

/// 常驻的 Gateway 状态监视。销毁即停止。
pub struct StatusWatcher {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StatusWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StatusWatcher {
    /// 开始监视。`retry_delay` 是失败后重连前的等待;`poll_interval` 只在退回 `GetCapabilities` 轮询时用。
    /// 地址不能建立 channel(例如当前平台不支持 `unix:`)时返回说明。
    pub fn new(
        address: &GatewayAddress,
        sink: impl Fn(ServiceOverview) + Send + Sync + 'static,
        retry_delay: Duration,
        poll_interval: Duration,
    ) -> Result<StatusWatcher, String> {
        let connection = Connection::new(address)?;
        let worker = Worker { connection, sink: Arc::new(sink), retry_delay, poll_interval, last_key: None };
        Ok(StatusWatcher { task: runtime().spawn(worker.run()) })
    }

    /// 进程内共用的监视。第一次调用决定地址(来自环境变量 `PINSHUO_GATEWAY_ADDR`,不合法返回 `None`),
    /// 之后的调用返回同一个。状态交给 `UiClient::shared(frontend_id)`,并在第一次通知时拉起辅助进程(托盘才会出现)。
    /// 环境变量 `PINSHUO_UI_TRAY=off` 或 `PINSHUO_UI=off` 时不启动,返回 `None`。
    pub fn start_shared(frontend_id: &str) -> Option<&'static StatusWatcher> {
        static HOLDER: OnceLock<Option<StatusWatcher>> = OnceLock::new();
        if env_off("PINSHUO_UI") || env_off("PINSHUO_UI_TRAY") {
            return None;
        }
        // 先建 UiClient、后建监视:监视的任务会用 UiClient,闭包里持有它的 Arc,销毁顺序不会倒。
        let ui = UiClient::shared(frontend_id)?;
        HOLDER
            .get_or_init(|| {
                let address = GatewayAddress::from_env().ok()?;
                StatusWatcher::new(&address, move |overview| ui.set_service_overview(&overview), DEFAULT_RETRY_DELAY, DEFAULT_POLL_INTERVAL)
                    .ok()
            })
            .as_ref()
    }
}

struct Worker {
    connection: Connection,
    sink: Sink,
    retry_delay: Duration,
    poll_interval: Duration,
    /// 上次通知的内容的摘要,用来合并重复的 UNREACHABLE。
    last_key: Option<String>,
}

impl Worker {
    async fn run(mut self) {
        let mut polling = false;
        loop {
            if polling {
                self.poll_once().await;
                tokio::time::sleep(self.poll_interval).await;
                continue;
            }
            let (unimplemented, detail) = self.watch_once().await;
            if unimplemented {
                polling = true;
                continue;
            }
            // 流结束或没连上:Gateway 在这一刻不在线(服务端正常关流也一样,它在关闭)。
            self.notify(unreachable_overview(&detail));
            tokio::time::sleep(self.retry_delay).await;
        }
    }

    /// 合并重复:连不上时每次重试都会走到这里,内容不变就不再通知。CONNECTED 总是通知(流里每条都是变化)。
    fn notify(&mut self, overview: ServiceOverview) {
        if overview.gateway == GatewayLink::Unreachable as i32 {
            let key = format!("unreachable:{}", overview.detail);
            if self.last_key.as_deref() == Some(key.as_str()) {
                return;
            }
            self.last_key = Some(key);
        } else {
            self.last_key = None;
        }
        (self.sink)(overview);
    }

    /// 读一次流直到它结束。返回 `(Gateway 没有 WatchStatus, 结束的原因)`。
    async fn watch_once(&mut self) -> (bool, String) {
        let mut stub = self.connection.stub();
        let mut stream = match stub.watch_status(WatchStatusRequest::default()).await {
            Ok(response) => response.into_inner(),
            Err(status) => return (status.code() == Code::Unimplemented, detail_for(Some(status.code()))),
        };
        loop {
            match stream.message().await {
                Ok(Some(status)) => self.notify(to_service_overview(&status)),
                Ok(None) => return (false, detail_for(None)),
                Err(status) => return (status.code() == Code::Unimplemented, detail_for(Some(status.code()))),
            }
        }
    }

    async fn poll_once(&mut self) {
        // 老的 Gateway:只有 GetCapabilities。后端列表可能为空,托盘照样能显示能力。
        let mut stub = self.connection.stub();
        let request = request_with_deadline(GetCapabilitiesRequest::default(), POLL_CALL_TIMEOUT);
        let result = tokio::time::timeout(POLL_CALL_TIMEOUT, stub.get_capabilities(request)).await;
        let Ok(Ok(response)) = result else {
            self.notify(unreachable_overview(DETAIL_UNREACHABLE));
            return;
        };
        let response = response.into_inner();
        let status = StatusOverview {
            protocol_version: response.protocol_version,
            capabilities: response.capabilities,
            backends: response.backends,
            export: None, // GetCapabilities 不带导出状态,只有 WatchStatus 有
        };
        self.notify(to_service_overview(&status));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_proto::client::{BackendStatus, CapabilityStatus, ExportStatus};

    #[test]
    fn overview_from_status_is_connected_and_carries_the_lists_in_order() {
        let status = StatusOverview {
            protocol_version: 1,
            capabilities: vec![CapabilityStatus::default(), CapabilityStatus::default()],
            backends: vec![
                BackendStatus { backend_id: "doubao".into(), ..Default::default() },
                BackendStatus { backend_id: "funasr".into(), ..Default::default() },
            ],
            export: None,
        };
        let overview = to_service_overview(&status);
        assert_eq!(overview.gateway, GatewayLink::Connected as i32);
        assert_eq!(overview.capabilities.len(), 2);
        assert_eq!(overview.backends.iter().map(|b| b.backend_id.as_str()).collect::<Vec<_>>(), ["doubao", "funasr"]);
        assert!(overview.detail.is_empty());
    }

    #[test]
    fn the_export_section_is_passed_through_and_absent_stays_absent() {
        let export = ExportStatus { buffered_events: 7, capacity_events: 5000, dropped_total: 2, collector_active: true, ..Default::default() };
        let status = StatusOverview { export: Some(export.clone()), ..Default::default() };
        assert_eq!(to_service_overview(&status).export, Some(export));
        assert_eq!(to_service_overview(&StatusOverview::default()).export, None);
    }

    #[test]
    fn unreachable_overview_has_no_stale_data() {
        let overview = unreachable_overview("连不上 Gateway");
        assert_eq!(overview.gateway, GatewayLink::Unreachable as i32);
        assert!(overview.capabilities.is_empty() && overview.backends.is_empty());
        assert_eq!(overview.detail, "连不上 Gateway");
    }

    #[test]
    fn details_are_fixed_phrases_per_status_code() {
        assert_eq!(detail_for(Some(Code::Unavailable)), "连不上 Gateway");
        assert_eq!(detail_for(Some(Code::Cancelled)), "状态流已取消");
        assert_eq!(detail_for(Some(Code::Internal)), "状态流中断(gRPC 13)");
        assert_eq!(detail_for(None), "状态流中断(gRPC 0)");
    }
}
