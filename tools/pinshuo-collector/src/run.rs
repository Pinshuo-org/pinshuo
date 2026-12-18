//! 拉取循环:长轮询 `Pull`,写盘,推进游标;出错退避重试;收到停止信号后做完手头的一批再退出。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
use pinshuo_proto::ingest::{pull_response, PullRequest, PullResult};
use serde_json::{json, Value};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tonic::transport::{Channel, Endpoint as TonicEndpoint};
use tower::service_fn;

use crate::addr::Endpoint;
use crate::json::event_to_json;
use crate::store::{utc_date, Cursor, Store};

#[derive(Debug, Clone)]
pub struct Config {
    pub endpoint: Endpoint,
    pub data_dir: std::path::PathBuf,
    /// 一次最多拉多少条(1 到 1000)。
    pub max_events: u32,
    /// 没有新事件时 Gateway 最多等多久再回(最大 30000)。
    pub wait_ms: u32,
    /// 出错后第一次重试前等多久;连续失败时翻倍,最多 `retry_max`。
    pub retry_min: Duration,
    pub retry_max: Duration,
}

impl Config {
    pub fn new(endpoint: Endpoint, data_dir: std::path::PathBuf) -> Self {
        Self {
            endpoint,
            data_dir,
            max_events: 500,
            wait_ms: 20_000,
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
        }
    }
}

/// 停止信号:`stop()` 之后 `run` 在当前这一批处理完后返回。
#[derive(Clone)]
pub struct Stop(watch::Sender<bool>);

impl Stop {
    pub fn new() -> Self {
        Self(watch::channel(false).0)
    }

    pub fn stop(&self) {
        let _ = self.0.send(true);
    }

    fn receiver(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }
}

impl Default for Stop {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// 懒连接:建立失败或断开后,下一次调用会重连,所以重试只需要重新 `pull`。
fn connect(endpoint: &Endpoint) -> Result<ExportServiceClient<Channel>, String> {
    let channel = match endpoint {
        Endpoint::Unix(path) => {
            let path = path.clone();
            TonicEndpoint::from_static("http://[::]:50051").connect_with_connector_lazy(service_fn(
                move |_: tonic::codegen::http::Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(hyper_util::rt::TokioIo::new) }
                },
            ))
        }
        Endpoint::Tcp(address) => TonicEndpoint::from_shared(format!("http://{address}"))
            .map_err(|err| format!("地址无效: {err}"))?
            .connect_lazy(),
    };
    Ok(ExportServiceClient::new(channel))
}

/// 一批结果要写的行:Gateway 重启和缓冲覆盖的断档标记在前,事件在后。
fn lines_for(previous: &Cursor, result: &PullResult, now: u64) -> Vec<Value> {
    let mut lines = Vec::new();
    // 标记归在它后面第一条事件的那一天(没有事件时是现在),这样它和断档之后的事件在同一个文件里、顺序对得上。
    let now = result.events.first().map_or(now, |e| e.time_unix_ms);
    if result.boot_changed && !previous.boot_id.is_empty() {
        lines.push(json!({
            "type": "boot_changed",
            "time_unix_ms": now,
            "previous_boot_id": previous.boot_id,
            "boot_id": result.boot_id,
            "previous_after_seq": previous.after_seq,
            "gateway_version": result.gateway_version,
        }));
    }
    if result.gap > 0 {
        lines.push(json!({
            "type": "gap",
            "time_unix_ms": now,
            "boot_id": result.boot_id,
            "missed": result.gap,
            "dropped_total": result.dropped_total,
        }));
    }
    lines.extend(result.events.iter().map(|e| event_to_json(&result.boot_id, e)));
    lines
}

/// 写盘并推进游标。返回写了多少条事件。先事件后游标:中途崩溃只会重复,不会丢。
fn apply(store: &mut Store, cursor: &mut Cursor, result: &PullResult) -> std::io::Result<usize> {
    let now = now_ms();
    let lines = lines_for(cursor, result, now);
    // 按日期分组:同一批通常在同一天,跨午夜时分两个文件。事件按自己的时间归天,标记按当前时间。
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for line in lines {
        let time = line["time_unix_ms"].as_u64().unwrap_or(now);
        let date = utc_date(time);
        match groups.last_mut() {
            Some((d, batch)) if *d == date => batch.push(line),
            _ => groups.push((date, vec![line])),
        }
    }
    for (date, batch) in &groups {
        store.append(date, batch)?;
    }
    let next = Cursor {
        boot_id: result.boot_id.clone(),
        after_seq: match result.events.last() {
            Some(last) => last.seq,
            // 没有新事件:同一次启动里游标不动;换了启动,新的 boot_id 从 0 起。
            None if result.boot_changed || cursor.boot_id != result.boot_id => 0,
            None => cursor.after_seq,
        },
    };
    if next != *cursor {
        store.save_cursor(&next)?;
        *cursor = next;
    }
    Ok(result.events.len())
}

/// 一直拉,直到 `stop`。只有本地存储出问题(目录写不了、游标损坏)才返回错误:这类错误重试没用,让进程退出、由容器重启策略和运维看见。
pub async fn run(config: Config, stop: Stop) -> Result<(), String> {
    let mut store = Store::open(&config.data_dir).map_err(|err| format!("打不开数据目录: {err}"))?;
    let mut cursor = store.cursor().map_err(|err| format!("读不了游标: {err}"))?;
    let mut client = connect(&config.endpoint)?;
    let mut stopped = stop.receiver();
    let mut backoff = config.retry_min;
    eprintln!("收集服务启动:数据目录 {},游标 boot_id={:?} after_seq={}", config.data_dir.display(), cursor.boot_id, cursor.after_seq);
    loop {
        if *stopped.borrow() {
            return Ok(());
        }
        let request = PullRequest {
            boot_id: cursor.boot_id.clone(),
            after_seq: cursor.after_seq,
            max_events: config.max_events,
            wait_ms: config.wait_ms,
        };
        // Gateway 最多等 wait_ms,再留一点余量给传输;超过说明连接卡住了。
        let patience = Duration::from_millis(u64::from(config.wait_ms)) + Duration::from_secs(10);
        let reply = tokio::select! {
            _ = stopped.changed() => return Ok(()),
            reply = tokio::time::timeout(patience, client.pull(request)) => reply,
        };
        let failure = match reply {
            Ok(Ok(response)) => match response.into_inner().outcome {
                Some(pull_response::Outcome::Result(result)) => {
                    let count = apply(&mut store, &mut cursor, &result).map_err(|err| format!("写盘失败: {err}"))?;
                    if count > 0 || result.gap > 0 || result.boot_changed {
                        eprintln!(
                            "收到 {count} 条事件(缺口 {},Gateway 重启 {}),游标推进到 seq {}",
                            result.gap, result.boot_changed, cursor.after_seq
                        );
                    }
                    backoff = config.retry_min;
                    // 还有积压就马上再拉;追平了 Gateway 会自己等 wait_ms。
                    continue;
                }
                Some(pull_response::Outcome::Error(error)) => format!("Gateway 拒绝了请求:{}", error.message),
                None => "Gateway 回了空响应".to_string(),
            },
            Ok(Err(status)) => format!("拉取失败:{}", status.code()),
            Err(_) => "拉取超时".to_string(),
        };
        eprintln!("{failure},{} 秒后重试", backoff.as_secs_f32());
        tokio::select! {
            _ = stopped.changed() => return Ok(()),
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(config.retry_max);
    }
}
