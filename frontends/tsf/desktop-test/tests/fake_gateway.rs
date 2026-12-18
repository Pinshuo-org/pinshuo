//! Scripted answers of the fake Gateway: the desktop test's assertions (candidates, digit 1 commit) rely on it, so the script itself needs tests.
use std::time::{Duration, Instant};

use pinshuo_proto::client as cpb;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_tsf_desktop_test::fake_gateway::FakeGateway;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

async fn connect(target: &str) -> ClientServiceClient<tonic::transport::Channel> {
    ClientServiceClient::connect(format!("http://{target}")).await.expect("connect")
}

async fn open(c: &mut ClientServiceClient<tonic::transport::Channel>) -> Result<String, tonic::Status> {
    let r = c.open_session(cpb::OpenSessionRequest::default()).await?.into_inner();
    match r.outcome {
        Some(cpb::open_session_response::Outcome::Result(res)) => Ok(res.session_id),
        other => panic!("unexpected outcome {other:?}"),
    }
}

async fn key(c: &mut ClientServiceClient<tonic::transport::Channel>, sid: &str) -> cpb::PinyinResult {
    let r = c.pinyin_key(cpb::PinyinKeyRequest { session_id: sid.into(), ..Default::default() }).await.expect("pinyin_key").into_inner();
    match r.outcome {
        Some(cpb::pinyin_key_response::Outcome::Result(res)) => res,
        other => panic!("unexpected outcome {other:?}"),
    }
}

#[test]
fn a_round_walks_through_nihao_and_commits_the_first_candidate() {
    let gw = FakeGateway::start().unwrap();
    gw.script_desktop_rounds(3);
    rt().block_on(async {
        let mut c = connect(&gw.target()).await;
        let sid = open(&mut c).await.unwrap();
        assert_eq!(sid, "desktop-0");
        for (i, preedit) in ["n", "ni", "nih", "niha", "nihao"].iter().enumerate() {
            let res = key(&mut c, &sid).await;
            assert_eq!(res.code, cpb::PinyinOutcome::Composing as i32);
            assert_eq!(res.preedit, *preedit);
            assert_eq!(res.cursor as usize, preedit.len());
            let page = res.page.expect("page");
            assert_eq!(page.texts, vec!["你好", "你", "尼", "泥", "拟"]);
            assert_eq!((page.page_count, page.page_size, page.total), (1, 5, 5));
            assert_eq!(page.snapshot, i as u64 + 1);
        }
        let sel = c.pinyin_select(cpb::PinyinSelectRequest { session_id: sid.clone(), index_in_page: 0, snapshot: 5 }).await.unwrap().into_inner();
        match sel.outcome {
            Some(cpb::pinyin_select_response::Outcome::Result(r)) => {
                assert_eq!(r.code, cpb::PinyinOutcome::Committed as i32);
                assert_eq!(r.commit_text, "你好");
            }
            other => panic!("unexpected outcome {other:?}"),
        }
        c.pinyin_reset(cpb::PinyinResetRequest { session_id: sid.clone(), ..Default::default() }).await.unwrap();
        c.close_session(cpb::CloseSessionRequest { session_id: sid.clone() }).await.unwrap();
        // The second round is a new session, starting from scratch.
        assert_eq!(open(&mut c).await.unwrap(), "desktop-1");
        assert_eq!(key(&mut c, "desktop-1").await.preedit, "n");
    });
    // Calls are recorded in arrival order; candidate selection carries the index and the snapshot number.
    let calls = gw.calls();
    let select = calls.iter().find(|c| c.method == "PinyinSelect").unwrap();
    assert_eq!((select.index_in_page, select.snapshot, select.session_id.as_str()), (0, 5, "desktop-0"));
    let order: Vec<&str> = calls.iter().take(9).map(|c| c.method).collect();
    assert_eq!(order, ["OpenSession", "PinyinKey", "PinyinKey", "PinyinKey", "PinyinKey", "PinyinKey", "PinyinSelect", "PinyinReset", "CloseSession"]);
    assert!(calls.windows(2).all(|w| w[0].seq < w[1].seq));
}

#[test]
fn after_the_scripted_rounds_run_out_the_gateway_answers_unimplemented() {
    let gw = FakeGateway::start().unwrap();
    gw.script_desktop_rounds(1);
    rt().block_on(async {
        let mut c = connect(&gw.target()).await;
        assert_eq!(open(&mut c).await.unwrap(), "desktop-0");
        let err = open(&mut c).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unimplemented);
    });
}

#[test]
fn capabilities_say_pinyin_is_usable() {
    let gw = FakeGateway::start().unwrap();
    rt().block_on(async {
        let mut c = connect(&gw.target()).await;
        let r = c.get_capabilities(cpb::GetCapabilitiesRequest::default()).await.unwrap().into_inner();
        let pinyin = r.capabilities.iter().find(|s| s.capability == cpb::Capability::Pinyin as i32).expect("pinyin capability");
        assert!(pinyin.usable);
        assert_eq!(pinyin.state, cpb::ServiceState::Available as i32);
    });
}

/// Binary interface: `fake-gateway <address-file>` writes `127.0.0.1:port` into the file; desktop-test.ps1 uses it to get the address.
#[test]
fn the_binary_writes_its_address_into_the_file_and_serves_the_script() {
    let dir = std::env::temp_dir().join(format!("pinshuo-fake-gateway-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("gateway.txt");
    let _ = std::fs::remove_file(&file);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_fake-gateway")).arg(&file).stdout(std::process::Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let addr = loop {
        if let Ok(s) = std::fs::read_to_string(&file) {
            if !s.is_empty() {
                break s;
            }
        }
        assert!(Instant::now() < deadline, "the address file never appeared");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(addr.starts_with("127.0.0.1:") && addr[10..].parse::<u16>().is_ok(), "address was {addr:?}");
    let sid = rt().block_on(async {
        let mut c = connect(&addr).await;
        open(&mut c).await.unwrap()
    });
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(sid, "desktop-0");
}
