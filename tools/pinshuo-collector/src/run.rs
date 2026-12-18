//! Pull loop: long-polls `Pull`, writes to disk, advances the cursor; retries with backoff on errors; after a stop signal, finishes the current batch before exiting.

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
    /// Maximum number of events to pull at once (1 to 1000).
    pub max_events: u32,
    /// When there are no new events, the longest the Gateway waits before replying (maximum 30000).
    pub wait_ms: u32,
    /// How long to wait before the first retry after an error; doubled on each consecutive failure, up to `retry_max`.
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

/// Stop signal: after `stop()`, `run` returns once the current batch has been processed.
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

/// Lazy connection: after a failed connect or a disconnect, the next call reconnects, so a retry only needs to call `pull` again.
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
            .map_err(|err| format!("invalid address: {err}"))?
            .connect_lazy(),
    };
    Ok(ExportServiceClient::new(channel))
}

/// Lines to write for one batch: break markers for Gateway restarts and buffer overwrites come first, events after.
fn lines_for(previous: &Cursor, result: &PullResult, now: u64) -> Vec<Value> {
    let mut lines = Vec::new();
    // A marker belongs to the day of the first event after it (or now, if there are no events), so it lands in the same file as the events after the break, in matching order.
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

/// Writes to disk and advances the cursor. Returns how many events were written. Events first, then the cursor: a crash in between can only duplicate, never lose.
fn apply(store: &mut Store, cursor: &mut Cursor, result: &PullResult) -> std::io::Result<usize> {
    let now = now_ms();
    let lines = lines_for(cursor, result, now);
    // Group by date: a batch usually falls on one day, but across midnight it splits into two files. Events go by their own time; markers by the current time.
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
            // No new events: the cursor stays put within the same startup; after a restart, the new boot_id starts from 0.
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

/// Pulls until `stop`. Returns an error only when local storage fails (directory not writable, cursor corrupt): retrying such errors is pointless, so the process exits and the container restart policy and operators see it.
pub async fn run(config: Config, stop: Stop) -> Result<(), String> {
    let mut store = Store::open(&config.data_dir).map_err(|err| format!("cannot open data directory: {err}"))?;
    let mut cursor = store.cursor().map_err(|err| format!("cannot read cursor: {err}"))?;
    let mut client = connect(&config.endpoint)?;
    let mut stopped = stop.receiver();
    let mut backoff = config.retry_min;
    eprintln!("collector started: data directory {}, cursor boot_id={:?} after_seq={}", config.data_dir.display(), cursor.boot_id, cursor.after_seq);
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
        // The Gateway waits at most wait_ms; allow a little margin for transport. Going past that means the connection is stuck.
        let patience = Duration::from_millis(u64::from(config.wait_ms)) + Duration::from_secs(10);
        let reply = tokio::select! {
            _ = stopped.changed() => return Ok(()),
            reply = tokio::time::timeout(patience, client.pull(request)) => reply,
        };
        let failure = match reply {
            Ok(Ok(response)) => match response.into_inner().outcome {
                Some(pull_response::Outcome::Result(result)) => {
                    let count = apply(&mut store, &mut cursor, &result).map_err(|err| format!("write failed: {err}"))?;
                    if count > 0 || result.gap > 0 || result.boot_changed {
                        eprintln!(
                            "received {count} events (gaps {}, Gateway restarts {}), cursor advanced to seq {}",
                            result.gap, result.boot_changed, cursor.after_seq
                        );
                    }
                    backoff = config.retry_min;
                    // If there is a backlog, pull again right away; once caught up, the Gateway waits wait_ms by itself.
                    continue;
                }
                Some(pull_response::Outcome::Error(error)) => format!("Gateway rejected the request: {}", error.message),
                None => "Gateway returned an empty response".to_string(),
            },
            Ok(Err(status)) => format!("pull failed: {}", status.code()),
            Err(_) => "pull timed out".to_string(),
        };
        eprintln!("{failure}, retrying in {} s", backoff.as_secs_f32());
        tokio::select! {
            _ = stopped.changed() => return Ok(()),
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(config.retry_max);
    }
}
