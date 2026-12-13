//! 对一个正在运行的万象后端(真实 librime 加真实万象数据)的冒烟测试。默认忽略。
//!
//! 用 `backends/wanxiang/tests/smoke-real-wanxiang.sh <万象数据目录>` 运行:脚本起容器、等就绪、跑这个测试。
//! 也可以手动:`PINSHUO_WANXIANG_SOCKET=/run/pinshuo/wanxiang.sock cargo test -p pinshuo-backend-wanxiang
//! --test smoke_live -- --ignored --nocapture`。
//!
//! 它验证的是自动测试覆盖不到的事:真实万象方案(Lua、语法模型)在容器里能部署、能打字、延迟在 Gateway 的超时之内。
//! 断言只依赖万象最稳定的行为;候选的排序会随万象版本和用户词库(它会学习选择)变,所以只断言存在和大致位置。

use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    pinyin_key_response, pinyin_select_response, GetHealthRequest, HealthState, KeyEvent,
    PinyinCode, PinyinKeyRequest, PinyinResult, PinyinSelectRequest, SelectKey,
};
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

type Client = EngineServiceClient<Channel>;

/// Gateway 对拼音后端的单次请求超时上限参考(`deploy/gateway.toml` 里 doubao 用 2000,其余 500)。
const LATENCY_BUDGET: Duration = Duration::from_millis(500);

async fn connect(path: String) -> Client {
    let channel = Endpoint::try_from("http://[::]:50051")
        .expect("端点")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
        }))
        .await
        .expect("连接万象后端的 socket");
    EngineServiceClient::new(channel)
}

async fn press(client: &mut Client, vk: u32, worst: &mut Duration) -> PinyinResult {
    let started = Instant::now();
    let response = client
        .pinyin_key(PinyinKeyRequest {
            session_id: "smoke".to_string(),
            key: Some(KeyEvent {
                virtual_key: vk,
                modifiers: None,
            }),
            candidate_page_size: 0,
            more_keys: Vec::new(),
        })
        .await
        .expect("PinyinKey")
        .into_inner();
    *worst = (*worst).max(started.elapsed());
    match response.outcome.expect("outcome") {
        pinyin_key_response::Outcome::Result(r) => r,
        pinyin_key_response::Outcome::Error(e) => panic!("按键被拒绝:{e:?}"),
    }
}

async fn type_text(client: &mut Client, text: &str, worst: &mut Duration) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(press(client, c.to_ascii_uppercase() as u32, worst).await);
    }
    last.expect("至少一个字母")
}

async fn select(client: &mut Client, result: &PinyinResult, index: usize) -> PinyinResult {
    let list = result.candidates.as_ref().expect("候选");
    let response = client
        .pinyin_select(PinyinSelectRequest {
            session_id: "smoke".to_string(),
            snapshot: list.snapshot,
            index: index as u32,
            select_key: SelectKey::Space as i32,
        })
        .await
        .expect("PinyinSelect")
        .into_inner();
    match response.outcome.expect("outcome") {
        pinyin_select_response::Outcome::Result(r) => r,
        pinyin_select_response::Outcome::Error(e) => panic!("选词被拒绝:{e:?}"),
    }
}

fn index_of(result: &PinyinResult, text: &str) -> usize {
    let texts = &result.candidates.as_ref().expect("候选").texts;
    texts
        .iter()
        .position(|t| t == text)
        .unwrap_or_else(|| panic!("候选里应有 {text}:{texts:?}"))
}

#[tokio::test]
#[ignore = "需要运行中的万象后端,见文件头"]
async fn real_wanxiang_types_chinese() {
    let path = std::env::var("PINSHUO_WANXIANG_SOCKET")
        .expect("请设置 PINSHUO_WANXIANG_SOCKET 为万象后端的 socket 路径");
    let ready_timeout = Duration::from_secs(
        std::env::var("PINSHUO_WANXIANG_READY_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(240),
    );
    let mut client = connect(path).await;

    // 等就绪:首次要部署万象方案(编译词典),可能要十几秒到几分钟。
    let started = Instant::now();
    loop {
        let health = client.get_health(GetHealthRequest {}).await.expect("GetHealth").into_inner();
        if health.state == HealthState::Ready as i32 {
            println!("就绪,等了 {:.1} 秒", started.elapsed().as_secs_f32());
            break;
        }
        assert!(
            started.elapsed() < ready_timeout,
            "等了 {:?} 还没就绪:状态 {} 原因 {} 说明 {}",
            ready_timeout,
            health.state,
            health.reason,
            health.detail
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    let mut worst = Duration::ZERO;

    // 全拼:nihao → 你好。
    let result = type_text(&mut client, "nihao", &mut worst).await;
    assert_eq!(PinyinCode::try_from(result.code).unwrap(), PinyinCode::Composing);
    let texts = &result.candidates.as_ref().unwrap().texts;
    println!("nihao 的候选共 {} 个,前 5 个 {:?}", texts.len(), &texts[..texts.len().min(5)]);
    assert!(texts.len() >= 3 && texts.len() <= 100, "候选数应在 3 到 100 之间(上限 100)");
    // 万象会学习用户的选择(用户词库),所以首选不固定;只断言 你好 排在第一页之前。
    let index = index_of(&result, "你好");
    assert!(index < 5, "你好 应排在前 5 个里,实际第 {} 个", index + 1);
    let done = select(&mut client, &result, index).await;
    assert_eq!(PinyinCode::try_from(done.code).unwrap(), PinyinCode::Committed);
    assert_eq!(done.commit_text, "你好");

    // 整句:zhongguo → 中国。
    let result = type_text(&mut client, "zhongguo", &mut worst).await;
    let done = select(&mut client, &result, index_of(&result, "中国")).await;
    assert_eq!(done.commit_text, "中国");

    // 部分选词当场上屏已选的文字,预编辑只剩拼音;Esc 取消剩下的。
    let result = type_text(&mut client, "nihaoma", &mut worst).await;
    let partial = select(&mut client, &result, index_of(&result, "你好")).await;
    assert_eq!(PinyinCode::try_from(partial.code).unwrap(), PinyinCode::Committed);
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(partial.preedit.replace('\'', ""), "ma", "预编辑只剩拼音:{:?}", partial.preedit);
    assert!(
        partial.preedit.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\''),
        "预编辑只能有字母和撇号(Gateway 重放时要求),实际 {:?}",
        partial.preedit
    );
    let cancelled = press(&mut client, 0x1B, &mut worst).await;
    assert_eq!(PinyinCode::try_from(cancelled.code).unwrap(), PinyinCode::Cancelled);

    // 预编辑里音节之间是撇号,没有空格。
    let result = type_text(&mut client, "nihao", &mut worst).await;
    assert!(!result.preedit.contains(' '), "预编辑不应含空格:{:?}", result.preedit);
    assert_eq!(result.preedit.replace('\'', ""), "nihao");
    press(&mut client, 0x1B, &mut worst).await;

    // 回车上屏原始拼音。
    type_text(&mut client, "hello", &mut worst).await;
    let raw = press(&mut client, 0x0D, &mut worst).await;
    assert_eq!(raw.commit_text, "hello");

    println!("单次按键最慢 {:?}(预算 {:?})", worst, LATENCY_BUDGET);
    assert!(worst < LATENCY_BUDGET, "按键延迟 {worst:?} 超过预算 {LATENCY_BUDGET:?}");
}
