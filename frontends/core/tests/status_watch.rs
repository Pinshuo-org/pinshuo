//! Tests for Gateway status watching (`StatusWatcher`) and tray status forwarding (`UiClient::set_service_overview`); no input method framework is involved.
//! Corresponds to C++ `frontends/common/tests/status-watch-harness.cpp` (8 scenarios, one to one).
//!
//! The Gateway is the real tonic server in `tests/common/fake_gateway.rs` (its `WatchStatus` stream can push, close, and pretend to be an older Gateway);
//! the UI helper process is the real tonic server in `tests/common/fake_helper.rs`, so the path is the same stream the plugin uses.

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
        lifecycle_hooks: None,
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

/// Collects the watch notifications.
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

/// Content of the status stream becomes a CONNECTED ServiceOverview unchanged.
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

    // Change: funasr went down.
    let mut changed = healthy();
    changed.backends[1].connected = false;
    changed.backends[1].state = pb::ServiceState::Unavailable as i32;
    gateway.push_status(changed);
    assert!(wait_for(|| got.len() >= 2, WAIT), "a change is pushed on");
    assert!(!got.last().backends[1].connected, "the changed backend shows as not connected");
    assert!(got.last().backends[0].connected, "the other one is untouched");
    assert!(gateway.count("SessionEvents") == 0 && gateway.count("OpenSession") == 0, "no session is opened for watching");
}

/// No Gateway: reports "unreachable", and even after several retries it reports only once.
#[test]
fn gateway_down() {
    let dir = tempfile::tempdir().unwrap();
    let got = Collector::default();
    {
        let _watcher = watch(&format!("unix:{}/nobody.sock", dir.path().display()), &got, FAST_RETRY, SLOW_POLL);
        assert!(wait_for(|| got.len() >= 1, WAIT), "an unreachable Gateway is reported");
        std::thread::sleep(ms(400)); // about 10 retries
    }
    assert_eq!(got.len(), 1, "repeated failures with the same reason are reported once");
    let o = got.at(0);
    assert_eq!(o.gateway, GatewayLink::Unreachable as i32, "gateway = UNREACHABLE");
    assert!(o.capabilities.is_empty() && o.backends.is_empty(), "no stale capabilities or backends are carried");
    assert!(!o.detail.is_empty(), "there is a short reason");
}

/// The Gateway comes, goes, and comes back: CONNECTED, UNREACHABLE, CONNECTED.
#[test]
fn gateway_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&dir);
    gateway.push_status(healthy());
    let got = Collector::default();
    let _watcher = watch(gateway.target(), &got, FAST_RETRY, SLOW_POLL);
    assert!(wait_for(|| got.count(GatewayLink::Connected) >= 1, WAIT), "connected at first");
    gateway.close_status(); // server side closes the stream: the Gateway is shutting down
    assert!(wait_for(|| got.count(GatewayLink::Unreachable) >= 1, WAIT), "the stream ending is reported as unreachable");
    let mut after = healthy();
    after.backends[0].connected = false;
    gateway.push_status(after);
    // The reconnect can beat the push above and first receive the old state, so wait for the new one rather than count connections.
    assert!(
        wait_for(|| got.last().backends.first().is_some_and(|b| !b.connected), WAIT),
        "the watcher reconnects by itself and shows the new state"
    );
    assert_eq!(got.last().gateway, GatewayLink::Connected as i32);
}

/// An older Gateway has no WatchStatus: falls back to polling GetCapabilities, and the capabilities are still shown.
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

/// Even when the stream is still blocked on destruction, it must return quickly.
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

/// Watch notifications reach the helper process through UiClient; if the helper is not connected yet they are kept, and sent once it connects.
#[test]
fn reaches_the_helper() {
    let mut rig = ui_rig(true);
    let before = overview_with(GatewayLink::Unreachable, vec![], "连不上 Gateway");
    rig.client().set_service_overview(&before); // the first status proactively connects to the helper process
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

/// The helper process does not report a tray (an old one, or one with the tray turned off): sends nothing.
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

/// The whole chain: Gateway -> StatusWatcher -> UiClient -> helper process; if the Gateway goes down, the helper process also learns of it.
#[test]
fn end_to_end() {
    let gateway_dir = tempfile::tempdir().unwrap();
    let gateway = gateway_in(&gateway_dir);
    gateway.push_status(healthy());
    let rig = ui_rig(true);
    rig.client().warm_up();
    assert!(wait_for(|| rig.client().usable(), WAIT), "the helper connects");
    let client = rig.client().clone();
    // A slow retry, so that "unreachable" stays the latest state after the stream closes below.
    let _watcher = StatusWatcher::new(&address(gateway.target()), move |o| client.set_service_overview(&o), SLOW_POLL, SLOW_POLL)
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
