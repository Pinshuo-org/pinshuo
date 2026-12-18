//! 收集服务对着一个进程内的假导出服务跑:写盘、断点续拉、Gateway 重启、缓冲缺口、先起收集后起 Gateway。

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pinshuo_collector::{run, Config, Endpoint, Stop};
use pinshuo_proto::ingest::export_service_server::{ExportService, ExportServiceServer};
use pinshuo_proto::ingest::{
    decision_event::Payload, pull_response, DecisionEvent, PullRequest, PullResponse, PullResult, SpeechDecision,
    SpeechSelection,
};
use serde_json::Value;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status};

#[derive(Default)]
struct Script {
    responses: VecDeque<PullResult>,
    requests: Vec<PullRequest>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Script>>);

#[tonic::async_trait]
impl ExportService for Fake {
    async fn pull(&self, request: Request<PullRequest>) -> Result<Response<PullResponse>, Status> {
        let request = request.into_inner();
        let next = {
            let mut script = self.0.lock().unwrap();
            script.requests.push(request.clone());
            script.responses.pop_front()
        };
        let result = match next {
            Some(result) => result,
            None => {
                // 脚本用完:像真的 Gateway 一样空等一会儿再回一个"没有新事件"。
                tokio::time::sleep(Duration::from_millis(30)).await;
                PullResult { boot_id: request.boot_id, ..Default::default() }
            }
        };
        Ok(Response::new(PullResponse { outcome: Some(pull_response::Outcome::Result(result)) }))
    }
}

fn event(seq: u64, time_unix_ms: u64, text: &str) -> DecisionEvent {
    DecisionEvent {
        seq,
        time_unix_ms,
        payload: Some(Payload::Speech(SpeechDecision {
            text: text.to_string(),
            selection: SpeechSelection::HumanConfirm as i32,
            ..Default::default()
        })),
    }
}

fn batch(boot: &str, boot_changed: bool, gap: u64, events: Vec<DecisionEvent>) -> PullResult {
    PullResult { boot_id: boot.to_string(), boot_changed, events, gap, ..Default::default() }
}

fn serve(fake: &Fake, socket: &Path) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("绑定假导出服务");
    let service = ExportServiceServer::new(fake.clone());
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(UnixListenerStream::new(listener))
            .await;
    })
}

fn config(socket: &Path, data: &Path) -> Config {
    let mut config = Config::new(Endpoint::Unix(socket.to_path_buf()), data.to_path_buf());
    config.wait_ms = 0;
    config.retry_min = Duration::from_millis(20);
    config.retry_max = Duration::from_millis(40);
    config
}

/// 读出数据目录里所有事件文件的行,按文件名(日期)排序。
fn read_lines(data: &Path) -> Vec<Value> {
    // 收集服务还没建目录时按"没有事件"算,等待条件用它轮询。
    let Ok(entries) = fs::read_dir(data) else { return Vec::new() };
    let mut files: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("events-"))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|path| fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<Value>>())
        .collect()
}

async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("5 秒内没有等到:{what}");
}

/// 启动收集,等 `ok` 成立,停止并等它退出。
async fn run_until(config: Config, what: &str, ok: impl FnMut() -> bool) {
    let stop = Stop::new();
    let task = tokio::spawn(run(config, stop.clone()));
    wait_until(what, ok).await;
    stop.stop();
    task.await.unwrap().expect("正常停止");
}

// 2023-11-14 22:13:20 UTC
const T0: u64 = 1_700_000_000_000;
const DAY: u64 = 86_400_000;

#[tokio::test]
async fn events_are_written_as_json_lines_split_by_utc_day_and_the_cursor_advances() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("export.sock");
    let data = dir.path().join("data");
    let fake = Fake::default();
    fake.0.lock().unwrap().responses.push_back(batch("boot-1", true, 0, vec![event(1, T0, "甲"), event(2, T0 + DAY, "乙")]));
    let _server = serve(&fake, &socket);

    run_until(config(&socket, &data), "两个日期文件", || data.join("events-2023-11-15.jsonl").exists()).await;

    let day1 = fs::read_to_string(data.join("events-2023-11-14.jsonl")).unwrap();
    let first: Value = serde_json::from_str(day1.trim()).unwrap();
    assert_eq!((first["boot_id"].as_str(), first["seq"].as_u64(), first["type"].as_str()), (Some("boot-1"), Some(1), Some("speech")));
    assert_eq!((first["text"].as_str(), first["selection"].as_str()), (Some("甲"), Some("human_confirm")));
    assert_eq!(read_lines(&data).len(), 2, "第一次拉取没有\"上一次的 boot_id\",不记 boot_changed 标记");
    let cursor: Value = serde_json::from_str(&fs::read_to_string(data.join("cursor.json")).unwrap()).unwrap();
    assert_eq!((cursor["boot_id"].as_str(), cursor["after_seq"].as_u64()), (Some("boot-1"), Some(2)));
}

#[tokio::test]
async fn a_restart_resumes_from_the_saved_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("export.sock");
    let data = dir.path().join("data");
    let fake = Fake::default();
    fake.0.lock().unwrap().responses.push_back(batch("boot-1", true, 0, vec![event(1, T0, "甲"), event(2, T0, "乙")]));
    let _server = serve(&fake, &socket);
    run_until(config(&socket, &data), "第一批写盘", || data.join("cursor.json").exists()).await;

    // 第二次启动:请求里必须带上上次的游标,新的事件接在后面。
    fake.0.lock().unwrap().requests.clear();
    fake.0.lock().unwrap().responses.push_back(batch("boot-1", false, 0, vec![event(3, T0, "丙")]));
    run_until(config(&socket, &data), "第二批写盘", || read_lines(&data).len() == 3).await;

    let first_request = fake.0.lock().unwrap().requests[0].clone();
    assert_eq!((first_request.boot_id.as_str(), first_request.after_seq), ("boot-1", 2));
    let seqs: Vec<u64> = read_lines(&data).iter().map(|l| l["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3]);
}

#[tokio::test]
async fn a_gateway_restart_and_a_buffer_gap_leave_markers_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("export.sock");
    let data = dir.path().join("data");
    let fake = Fake::default();
    {
        let mut script = fake.0.lock().unwrap();
        script.responses.push_back(batch("boot-1", true, 0, vec![event(1, T0, "甲")]));
        // 缓冲覆盖了 seq 2 到 4:下一条是 5。
        script.responses.push_back(batch("boot-1", false, 3, vec![event(5, T0, "戊")]));
        // Gateway 重启:新的 boot_id,seq 从头来。
        script.responses.push_back(batch("boot-2", true, 0, vec![event(1, T0, "新甲")]));
    }
    let _server = serve(&fake, &socket);
    run_until(config(&socket, &data), "三批写盘", || read_lines(&data).len() == 5).await;

    let lines = read_lines(&data);
    let kinds: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["speech", "gap", "speech", "boot_changed", "speech"]);
    assert_eq!(lines[1]["missed"], 3);
    assert_eq!((lines[3]["previous_boot_id"].as_str(), lines[3]["boot_id"].as_str()), (Some("boot-1"), Some("boot-2")));
    assert_eq!(lines[3]["previous_after_seq"], 5);
    let last_request = fake.0.lock().unwrap().requests.last().cloned().unwrap();
    assert_eq!((last_request.boot_id.as_str(), last_request.after_seq), ("boot-2", 1));
}

#[tokio::test]
async fn a_gateway_that_starts_later_is_picked_up_by_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("export.sock");
    let data = dir.path().join("data");
    let fake = Fake::default();
    fake.0.lock().unwrap().responses.push_back(batch("boot-1", true, 0, vec![event(1, T0, "甲")]));

    let stop = Stop::new();
    let task = tokio::spawn(run(config(&socket, &data), stop.clone()));
    tokio::time::sleep(Duration::from_millis(150)).await; // 这时还没有 Gateway:收集服务不退出,在重试
    assert!(!task.is_finished());
    let _server = serve(&fake, &socket);
    wait_until("连上后拿到事件", || read_lines(&data).len() == 1).await;
    stop.stop();
    task.await.unwrap().expect("正常停止");
}

#[tokio::test]
async fn a_corrupt_cursor_stops_the_collector_instead_of_guessing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("cursor.json"), "不是 JSON").unwrap();
    let error = run(config(&dir.path().join("none.sock"), &data), Stop::new()).await.expect_err("损坏的游标要报错");
    assert!(error.contains("游标"), "{error}");
}
