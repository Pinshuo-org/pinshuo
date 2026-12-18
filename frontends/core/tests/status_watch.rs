//! Gateway 状态监视(`StatusWatcher`)和托盘状态转发(`UiClient::set_service_overview`)的测试,不含任何输入法框架。
//! 对应 C++ 的 `frontends/common/tests/status-watch-harness.cpp`(8 个场景一一对应)。
//!
//! Gateway 是 `tests/common/fake_gateway.rs` 的真 tonic 服务端(`WatchStatus` 流可推、可关、可假装是老的 Gateway),
//! 界面辅助进程是 `tests/common/fake_helper.rs` 的真 tonic 服务端,所以走的是和插件一样的流。

#[path = "common/fake_gateway.rs"]
mod fake_gateway;
#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;

use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::status_watcher::StatusWatcher;
use pinshuo_proto::client as pb;
use pinshuo_proto::ui::{GatewayLink, ServiceOverview};

use fake_gateway::FakeGateway;
use fake_helper::FakeHelper;
use ui_rig::{ms, wait_for, RigOptions, UiRig, WAIT};

const FAST_RETRY: Duration = Duration::from_millis(40);
const SLOW_POLL: Duration = Duration::from_secs(5);

fn healthy() -> pb::StatusOverview {
    let mut status = pb::StatusOverview {
        protocol_version: 1,
        capabilities: vec![
            pb::CapabilityStatus {
                capability: pb::Capability::Pinyin as i32,
                state: pb::ServiceState::Available as i32,
                usable: true,
                ..Default::default()
            },
            pb::CapabilityStatus {
                capability: pb::Capability::Speech as i32,
                state: pb::ServiceState::Available as i32,
                usable: true,
                ..Default::default()
            },
        ],
        backends: vec![],
        export: None,
    };
    for id in ["doubao", "funasr"] {
        status.backends.push(pb::BackendStatus {
            backend_id: id.into(),
            engine_id: id.into(),
            connected: true,
            state: pb::ServiceState::Available as i32,
            capabilities: vec![pb::Capability::Speech as i32],
            ..Default::default()
        });
    }
    status
}

/// 收集监视的通知。
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<ServiceOverview>>>);

impl Collector {
    fn sink(&self) -> impl Fn(ServiceOverview) + Send + Sync + 'static {
        let seen = self.0.clone();
        move |overview| seen.lock().unwrap().push(overview)
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn at(&self, i: usize) -> ServiceOverview {
        self.0.lock().unwrap()[i].clone()
    }
    fn last(&self) -> ServiceOverview {
        self.0.lock().unwrap().last().unwrap().clone()
    }
    fn count(&self, link: GatewayLink) -> usize {
        self.0.lock().unwrap().iter().filter(|o| o.gateway == link as i32).count()
    }
}

fn address(target: &str) -> GatewayAddress {
    GatewayAddress { target: target.to_string() }
}

fn watch(target: &str, got: &Collector, retry: Duration, poll: Duration) -> StatusWatcher {
    StatusWatcher::new(&address(target), got.sink(), retry, poll).expect("watcher starts")
}

fn gateway_in(dir: &tempfile::TempDir) -> FakeGateway {
    FakeGateway::start_unix(&dir.path().join("gw.sock")).expect("fake gateway starts")
}

fn backend_ids(overview: &ServiceOverview) -> Vec<String> {
    overview.backends.iter().map(|b| b.backend_id.clone()).collect()
}

/// 状态流里的内容原样变成 CONNECTED 的 ServiceOverview。
#[test]
fn forwards_status() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&dir);
    gateway.push_status(healthy());
    let got = Collector::default();
    let _watcher = watch(gateway.target(), &got, FAST_RETRY, SLOW_POLL);
    assert!(wait_for(|| got.len() >= 1, WAIT), "the first status arrives without any session");
    let first = got.at(0);
    assert_eq!(first.gateway, GatewayLink::Connected as i32, "stream data is reported as CONNECTED");
    assert!(first.capabilities.len() == 2 && first.backends.len() == 2, "capabilities and backends are carried over");
    assert_eq!(backend_ids(&first), ["doubao", "funasr"], "backend ids keep their order");
    assert!(first.detail.is_empty());

    // 变化:funasr 掉了。
    let mut changed = healthy();
    changed.backends[1].connected = false;
    changed.backends[1].state = pb::ServiceState::Unavailable as i32;
    gateway.push_status(changed);
    assert!(wait_for(|| got.len() >= 2, WAIT), "a change is pushed on");
    assert!(!got.last().backends[1].connected, "the changed backend shows as not connected");
    assert!(got.last().backends[0].connected, "the other one is untouched");
    assert!(gateway.count("SessionEvents") == 0 && gateway.count("OpenSession") == 0, "no session is opened for watching");
}

/// 没有 Gateway:报"连不上",而且重试多次也只报一次。
#[test]
fn gateway_down() {
    let dir = tempfile::tempdir().unwrap();
    let got = Collector::default();
    {
        let _watcher = watch(&format!("unix:{}/nobody.sock", dir.path().display()), &got, FAST_RETRY, SLOW_POLL);
        assert!(wait_for(|| got.len() >= 1, WAIT), "an unreachable Gateway is reported");
        std::thread::sleep(ms(400)); // 约 10 次重试
    }
    assert_eq!(got.len(), 1, "repeated failures with the same reason are reported once");
    let o = got.at(0);
    assert_eq!(o.gateway, GatewayLink::Unreachable as i32, "gateway = UNREACHABLE");
    assert!(o.capabilities.is_empty() && o.backends.is_empty(), "no stale capabilities or backends are carried");
    assert!(!o.detail.is_empty(), "there is a short reason");
}

/// Gateway 来了又走又回来:CONNECTED、UNREACHABLE、CONNECTED。
#[test]
fn gateway_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&dir);
    gateway.push_status(healthy());
    let got = Collector::default();
    let _watcher = watch(gateway.target(), &got, FAST_RETRY, SLOW_POLL);
    assert!(wait_for(|| got.count(GatewayLink::Connected) >= 1, WAIT), "connected at first");
    gateway.close_status(); // 服务端关流:Gateway 在关闭
    assert!(wait_for(|| got.count(GatewayLink::Unreachable) >= 1, WAIT), "the stream ending is reported as unreachable");
    let mut after = healthy();
    after.backends[0].connected = false;
    gateway.push_status(after);
    assert!(wait_for(|| got.count(GatewayLink::Connected) >= 2, WAIT), "the watcher reconnects by itself");
    let last = got.last();
    assert!(last.gateway == GatewayLink::Connected as i32 && !last.backends[0].connected, "and shows the new state, not the old one");
}

/// 老的 Gateway 没有 WatchStatus:退回轮询 GetCapabilities,能力照样显示。
#[test]
fn old_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&dir);
    gateway.watch_unimplemented.store(true, SeqCst);
    let got = Collector::default();
    let _watcher = watch(gateway.target(), &got, FAST_RETRY, ms(50));
    assert!(wait_for(|| got.len() >= 2, WAIT), "capabilities are polled repeatedly");
    let o = got.at(0);
    assert!(o.gateway == GatewayLink::Connected as i32 && o.capabilities.len() == 2, "the polled capabilities are shown");
    assert!(o.backends.is_empty(), "an old Gateway has no backend list");
    assert!(gateway.capability_requests() >= 2, "GetCapabilities was used");
}

/// 析构时流还堵着也要很快返回。
#[test]
fn stops_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&dir);
    gateway.push_status(healthy());
    let got = Collector::default();
    let watcher = watch(gateway.target(), &got, FAST_RETRY, SLOW_POLL);
    assert!(wait_for(|| got.len() >= 1, WAIT), "the stream is open");
    assert_eq!(gateway.watch_streams(), 1);
    let start = Instant::now();
    drop(watcher);
    assert!(start.elapsed() < Duration::from_secs(2), "destroying the watcher cancels the blocked read");
    assert!(wait_for(|| gateway.watch_streams() == 0, WAIT), "the server side stream ends");
    let seen = got.len();
    std::thread::sleep(ms(200));
    assert_eq!(got.len(), seen, "nothing is reported after the watcher is gone");
}

fn ui_rig(tray: bool) -> UiRig {
    let rig = UiRig::with(RigOptions::default());
    rig.helper().tray.store(tray, SeqCst);
    rig
}

fn overview_with(gateway: GatewayLink, backends: Vec<pb::BackendStatus>, detail: &str) -> ServiceOverview {
    ServiceOverview { gateway: gateway as i32, backends, detail: detail.into(), ..Default::default() }
}

/// 监视的通知经 UiClient 到达辅助进程;辅助进程还没连上时先记着,连上就补发。
#[test]
fn reaches_the_helper() {
    let mut rig = ui_rig(true);
    let before = overview_with(GatewayLink::Unreachable, vec![], "连不上 Gateway");
    rig.client().set_service_overview(&before); // 首条状态会主动连接辅助进程
    assert!(wait_for(|| rig.client().usable(), WAIT), "the helper connects");
    assert!(wait_for(|| rig.helper().overviews().len() == 1, WAIT), "the remembered overview is sent on connect");
    assert_eq!(rig.helper().overviews()[0].gateway, GatewayLink::Unreachable as i32, "it is the unreachable one");
    assert_eq!(rig.helper().overviews()[0].detail, "连不上 Gateway");
    assert!(rig.client().supports_tray(), "the helper reported the tray feature");

    let now = overview_with(GatewayLink::Connected, vec![healthy().backends[0].clone()], "");
    rig.client().set_service_overview(&now);
    assert!(wait_for(|| rig.helper().overviews().len() == 2, WAIT), "a new overview is sent at once while connected");
    let last = rig.helper().overviews()[1].clone();
    assert!(last.gateway == GatewayLink::Connected as i32 && last.backend_ids == ["doubao"], "with its backends");

    rig.helper = None;
    assert!(wait_for(|| !rig.client().usable(), WAIT), "the stopped helper disconnects");
    rig.helper = FakeHelper::start(&rig.socket);
    assert!(rig.helper.is_some(), "the helper restarts");
    assert!(
        wait_for(|| !rig.helper().overviews().is_empty(), Duration::from_secs(10)),
        "the last overview is resent without a Gateway change or input event"
    );
    let restored = rig.helper().overviews();
    assert_eq!(restored.last().unwrap().backend_ids, last.backend_ids, "the restarted helper receives the current backends");
}

/// 辅助进程不报告 tray(老的或关掉了托盘):什么也不发。
#[test]
fn helper_without_tray() {
    let rig = ui_rig(false);
    let overview = overview_with(GatewayLink::Connected, vec![], "");
    rig.client().set_service_overview(&overview);
    rig.client().warm_up();
    assert!(wait_for(|| rig.client().usable(), WAIT), "the helper connects");
    rig.client().set_service_overview(&overview);
    std::thread::sleep(ms(300));
    assert!(!rig.client().supports_tray(), "no tray feature reported");
    assert!(rig.helper().overviews().is_empty(), "no overview is sent to a helper without the tray feature");
}

/// 整条链:Gateway -> StatusWatcher -> UiClient -> 辅助进程,Gateway 掉了辅助进程也得知。
#[test]
fn end_to_end() {
    let gateway_dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&gateway_dir);
    gateway.push_status(healthy());
    let rig = ui_rig(true);
    rig.client().warm_up();
    assert!(wait_for(|| rig.client().usable(), WAIT), "the helper connects");
    let client = rig.client().clone();
    let _watcher = StatusWatcher::new(&address(gateway.target()), move |o| client.set_service_overview(&o), FAST_RETRY, SLOW_POLL)
        .expect("watcher starts");
    assert!(wait_for(|| !rig.helper().overviews().is_empty(), WAIT), "the helper gets the Gateway's state");
    let last = rig.helper().overviews().pop().unwrap();
    assert!(last.gateway == GatewayLink::Connected as i32 && last.backend_ids.len() == 2, "CONNECTED with both backends");
    gateway.close_status();
    assert!(
        wait_for(|| rig.helper().overviews().last().is_some_and(|o| o.gateway == GatewayLink::Unreachable as i32), WAIT),
        "when the Gateway goes away the tray is told it is unreachable"
    );
}
