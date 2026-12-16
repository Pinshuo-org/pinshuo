//! 对真后端的冒烟测试(决策 0045):`#[ignore]`,手动跑。
//!
//! 环境变量:`PINSHUO_AT_BACKEND` 是一个声明了 `audio-input` 的真后端的 unix socket(例如带 `--audio-input` 的本地识别容器),
//! `PINSHUO_AT_RAW` 是 16 kHz s16le 单声道的原始音频文件。采集命令用 `cat` 代替麦克风,于是 Gateway 把这个文件当作"麦克风内容"推给后端,
//! 再按下、等一会、松开,打印并检查最终识别文字(`PINSHUO_AT_EXPECT` 里以逗号分隔的词至少出现一个,不分大小写)。
//!
//! `PINSHUO_AT_BACKEND=/run/user/1000/pinshuo-at/sensevoice.sock PINSHUO_AT_RAW=/path/speech.raw PINSHUO_AT_EXPECT=hello,weather \
//!  cargo test -p pinshuo-gateway --test real_engine_audio -- --ignored --nocapture`

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_gateway::{FrontendListener, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, open_session_response, session_event, OpenSessionRequest, SessionEventsRequest, SpeechPhase,
    SpeechPressRequest, SpeechReleaseRequest,
};
use tonic::transport::Endpoint;

#[tokio::test]
#[ignore]
async fn real_backend_recognises_audio_pushed_by_the_gateway() {
    let backend = std::env::var("PINSHUO_AT_BACKEND").expect("PINSHUO_AT_BACKEND");
    let raw = std::env::var("PINSHUO_AT_RAW").expect("PINSHUO_AT_RAW");
    let expect = std::env::var("PINSHUO_AT_EXPECT").unwrap_or_default().to_lowercase();
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n\
         speech_final_timeout_ms = 20000\nspeech_audio_command = [\"sh\", \"-c\", \"cat '{raw}'; exec sleep 60\"]\n\
         [[backend]]\nid = \"real\"\naddress = \"unix:{backend}\"\nrequest_timeout_ms = 5000\nconnect_timeout_ms = 2000\n\
         health_interval_ms = 500\nretry_initial_ms = 100\nretry_max_ms = 500\n"
    );
    let gateway = Gateway::start(GatewayConfig::from_toml_str(&text).expect("配置有效"))
        .await
        .expect("Gateway 启动");
    let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("绑定前端");
    let addr = listener.local_addr().unwrap();
    let server = listener.serve(Arc::new(gateway));
    let channel = Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut client = ClientServiceClient::new(channel);

    // 等语音能力可用(后端要先就绪)。
    for _ in 0..200 {
        let caps = client.get_capabilities(pb::GetCapabilitiesRequest {}).await.unwrap().into_inner();
        if caps.capabilities.iter().any(|c| c.capability == pb::Capability::Speech as i32 && c.usable) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let session = match client
        .open_session(OpenSessionRequest { frontend_id: "real-smoke".into() })
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap()
    {
        open_session_response::Outcome::Result(r) => r.session_id,
        open_session_response::Outcome::Error(e) => panic!("{e:?}"),
    };
    let mut events = client
        .session_events(SessionEventsRequest { session_id: session.clone() })
        .await
        .unwrap()
        .into_inner();
    client
        .speech_press(SpeechPressRequest { session_id: session.clone(), speech_engines: Vec::new() })
        .await
        .unwrap();
    // 让 cat 把文件灌完(Gateway 缓存起来、推给后端),再松开。
    tokio::time::sleep(Duration::from_secs(2)).await;
    client.speech_release(SpeechReleaseRequest { session_id: session.clone() }).await.unwrap();

    let mut final_text = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while tokio::time::Instant::now() < deadline {
        let message = tokio::time::timeout(Duration::from_secs(40), events.message())
            .await
            .expect("事件超时")
            .unwrap()
            .expect("事件流结束");
        match message.event {
            Some(session_event::Event::FinalResult(f)) => final_text = Some(f.text),
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Ended as i32 => break,
            _ => {}
        }
    }
    let final_text = final_text.expect("没有最终结果");
    println!("最终识别文字: {final_text}");
    if !expect.is_empty() {
        let lower = final_text.to_lowercase();
        assert!(expect.split(',').any(|w| lower.contains(w.trim())), "识别文字里没有期望的词: {final_text}");
    }
    let _ = server.shutdown().await;
}
