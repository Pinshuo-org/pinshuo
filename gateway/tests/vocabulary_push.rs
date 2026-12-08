//! 词表下发(决策 0008)的测试:`cargo test -p pinshuo-gateway --test vocabulary_push`。
//!
//! 真的 Gateway 加假后端(声明或不声明词表能力)。覆盖:新连接上先下发一次、词表文件改了再下发、
//! 改成空表时下发空表、没有词表不下发、没有声明词表能力的后端不被调用。所有等待都有上限。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen,
};
use pinshuo_gateway::{Capability, Gateway, GatewayConfig, ServiceState};
use pinshuo_proto::engine::Capability as EngineCapability;

const WAIT: Duration = Duration::from_secs(10);

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinshuo-push-test-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("voice-terms")).unwrap();
    std::fs::create_dir_all(dir.join("hotwords")).unwrap();
    dir
}

fn write(dir: &Path, kind: &str, text: &str) {
    std::fs::write(dir.join(kind).join("test.txt"), text).unwrap();
}

async fn start_fake(supports_vocabulary: bool) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        supports_vocabulary,
        ..FakeConfig::default()
    };
    let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    tokio::time::timeout(WAIT, start_fake_server(listen, config))
        .await
        .expect("启动假后端超时")
        .expect("假后端应能启动")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    addr.port()
}

async fn start_gateway(fake: &FakeServer, vocabulary_dir: &Path) -> Gateway {
    let text = format!(
        "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\nvocabulary_dir = {:?}\n\
         \n[[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:{}\"\n\
         request_timeout_ms = 500\nconnect_timeout_ms = 500\n\
         health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n",
        vocabulary_dir.to_str().unwrap(),
        port_of(fake)
    );
    let config = GatewayConfig::from_toml_str(&text).expect("测试配置应有效");
    let gateway = tokio::time::timeout(WAIT, Gateway::start(config))
        .await
        .expect("Gateway 启动超时")
        .expect("Gateway 应能启动");
    let deadline = Instant::now() + WAIT;
    while gateway.capability(Capability::Speech).state != ServiceState::Available {
        assert!(Instant::now() < deadline, "语音能力迟迟不可用");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    gateway
}

/// 等到假后端收到词表的次数达到 `calls`,返回最近一次的词表。
async fn wait_for_calls(fake: &FakeServer, calls: u32) -> Vec<String> {
    let deadline = Instant::now() + WAIT;
    loop {
        let (phrases, got) = fake.vocabulary();
        if got >= calls {
            return phrases;
        }
        assert!(
            Instant::now() < deadline,
            "{WAIT:?} 内假后端只收到 {got} 次词表,期望 {calls} 次"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_vocabulary_is_pushed_once_on_a_new_connection_with_terms_first() {
    let dir = unique_dir("connect");
    write(&dir, "voice-terms", "HagiCode | Hegic Code\n");
    write(&dir, "hotwords", "热词 reci\nHagiCode hagicode\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    let phrases = wait_for_calls(&fake, 1).await;
    assert_eq!(phrases, vec!["HagiCode", "热词"], "术语的正确写法在前,去重");
    // 内容没变,不再重发。
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(fake.vocabulary().1, 1, "词表没变就不再下发");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn editing_the_files_pushes_the_new_vocabulary_without_a_restart() {
    let dir = unique_dir("edit");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    assert_eq!(wait_for_calls(&fake, 1).await, vec!["热词"]);
    let edited = Instant::now();
    write(&dir, "hotwords", "热词 reci\n新词 xinci\n");
    assert_eq!(wait_for_calls(&fake, 2).await, vec!["热词", "新词"]);
    // 成功下发之后,词表变化要很快再发(只有失败之后才有重试间隔)。
    assert!(
        edited.elapsed() < Duration::from_secs(3),
        "改文件后 {:?} 才重发",
        edited.elapsed()
    );
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn emptying_the_vocabulary_pushes_an_empty_list_so_the_backend_forgets() {
    let dir = unique_dir("empty");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    assert_eq!(wait_for_calls(&fake, 1).await, vec!["热词"]);
    write(&dir, "hotwords", "# 都删了\n");
    assert!(wait_for_calls(&fake, 2).await.is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn nothing_is_pushed_when_there_is_no_vocabulary() {
    let dir = unique_dir("none");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(fake.vocabulary().1, 0, "新连接上的后端本来就没有词表,空表不用发");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_backend_that_does_not_declare_vocabulary_is_never_called() {
    let dir = unique_dir("undeclared");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(false).await;
    let _gateway = start_gateway(&fake, &dir).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        fake.vocabulary().1,
        0,
        "没有声明 supports_vocabulary,Gateway 不会调用 SetVocabulary"
    );
    std::fs::remove_dir_all(dir).ok();
}
