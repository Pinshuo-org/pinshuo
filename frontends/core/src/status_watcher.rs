//! Resident Gateway status watch: reads the Gateway's `WatchStatus` stream (no session needed), and turns "whether the Gateway is online, and the state of each capability and each backend"
//! into the UI protocol's `ServiceOverview`, handed to subscribers (usually [`UiClient::set_service_overview`], which forwards it to the helper process's tray).
//! Corresponds to the C++ `status-watcher.*`.
//!
//! Rules:
//! - Stream open and status received: gateway = CONNECTED, with the latest complete capability and backend state.
//! - Cannot connect, stream broken, or read error: gateway = UNREACHABLE, without capabilities or backends (old data must not be shown as new); reconnects after a short wait.
//!   Repeated failures for the same reason are notified only once; they do not refresh on every retry.
//! - Old Gateways have no `WatchStatus` (UNIMPLEMENTED): falls back to calling `GetCapabilities` at an interval. The state obtained that way may have no backend list.
//! - Logs and notifications contain no recognized text; `detail` is a fixed phrase.
//!
//! Threading: on construction, starts a task on the process-shared tokio runtime; `sink` is called on that thread, and subscribers decide for themselves whether to switch threads.
//! On drop, the task is aborted, and a blocked read is cancelled with it (the stream ends on the server side).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pinshuo_proto::client::{GetCapabilitiesRequest, StatusOverview, WatchStatusRequest};
use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
use tonic::Code;

use crate::address::GatewayAddress;
use crate::connection::{request_with_deadline, runtime, Connection};
use crate::ui_client::UiClient;

/// Default wait before reconnecting after a failure.
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Default interval when falling back to `GetCapabilities` polling.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Deadline for a single `GetCapabilities` call while polling.
const POLL_CALL_TIMEOUT: Duration = Duration::from_secs(2);

const DETAIL_UNREACHABLE: &str = "连不上 Gateway";
const DETAIL_CANCELLED: &str = "状态流已取消";

/// Where notifications are delivered. Called on the watch's background thread.
pub type Sink = Arc<dyn Fn(ServiceOverview) + Send + Sync>;

/// Converts a message from the Gateway status stream into the UI protocol's message (gateway = CONNECTED).
pub fn to_service_overview(status: &StatusOverview) -> ServiceOverview {
    ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: status.capabilities.clone(),
        backends: status.backends.clone(),
        detail: String::new(),
        export: status.export.clone(),
        lifecycle_hooks: status.lifecycle_hooks.clone(),
    }
}

/// Message when the Gateway cannot be reached (gateway = UNREACHABLE, no capabilities or backends).
pub fn unreachable_overview(detail: &str) -> ServiceOverview {
    ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: detail.to_string(), ..Default::default() }
}

fn env_off(name: &str) -> bool {
    matches!(std::env::var(name).ok().as_deref(), Some("off" | "0" | "false" | "no"))
}

/// Turns the Gateway side's account of why a stream read ended into a fixed phrase for the tray.
fn detail_for(code: Option<Code>) -> String {
    match code {
        Some(Code::Unavailable) => DETAIL_UNREACHABLE.to_string(),
        Some(Code::Cancelled) => DETAIL_CANCELLED.to_string(),
        // A normal server-side stream close (no error code) is also an interruption: the Gateway is shutting down. gRPC status OK is recorded as 0.
        Some(other) => format!("状态流中断(gRPC {})", other as i32),
        None => "状态流中断(gRPC 0)".to_string(),
    }
}

/// Resident Gateway status watch. Stops when dropped.
pub struct StatusWatcher {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StatusWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StatusWatcher {
    /// Starts watching. `retry_delay` is the wait before reconnecting after a failure; `poll_interval` is used only when falling back to `GetCapabilities` polling.
    /// Returns an explanation if the address cannot form a channel (e.g. the current platform does not support `unix:`).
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

    /// The process-shared watch. The first call decides the address (from the environment variable `PINSHUO_GATEWAY_ADDR`; an invalid one returns `None`),
    /// later calls return the same one. Status goes to `UiClient::shared(frontend_id)`, and the helper process is launched on the first notification (so the tray appears).
    /// With the environment variable `PINSHUO_UI_TRAY=off` or `PINSHUO_UI=off`, it does not start and returns `None`.
    pub fn start_shared(frontend_id: &str) -> Option<&'static StatusWatcher> {
        static HOLDER: OnceLock<Option<StatusWatcher>> = OnceLock::new();
        if env_off("PINSHUO_UI") || env_off("PINSHUO_UI_TRAY") {
            return None;
        }
        // Build UiClient first, then the watch: the watch's task uses UiClient, and its closure holds an Arc to it, so the drop order will not be reversed.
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
    /// Summary of the last notification's content, used to merge duplicate UNREACHABLE notifications.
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
            // Stream ended or never connected: the Gateway is not online at this moment (same for a normal server-side close, which means it is shutting down).
            self.notify(unreachable_overview(&detail));
            tokio::time::sleep(self.retry_delay).await;
        }
    }

    /// Merges duplicates: when unreachable, every retry reaches here; if the content is unchanged it is not notified again. CONNECTED is always notified (every message in the stream is a change).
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

    /// Reads the stream once, until it ends. Returns `(the Gateway has no WatchStatus, the reason it ended)`.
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
        // Old Gateway: only GetCapabilities. The backend list may be empty; the tray still shows the capabilities.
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
            export: None, // GetCapabilities carries no export status; only WatchStatus does
            lifecycle_hooks: None,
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
            lifecycle_hooks: None,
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
        let hooks = pinshuo_proto::client::LifecycleHooksStatus {
            export_configured: true,
            voice_postprocess_enabled: true,
            settings_dir_configured: true,
            ..Default::default()
        };
        let status = StatusOverview { export: Some(export.clone()), lifecycle_hooks: Some(hooks.clone()), ..Default::default() };
        assert_eq!(to_service_overview(&status).export, Some(export));
        assert_eq!(to_service_overview(&status).lifecycle_hooks, Some(hooks));
        assert_eq!(to_service_overview(&StatusOverview::default()).export, None);
        assert_eq!(to_service_overview(&StatusOverview::default()).lifecycle_hooks, None);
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
