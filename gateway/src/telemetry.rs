//! OpenTelemetry metrics of backend calls (decision 0087), sent with OTLP over HTTP.
//!
//! Off unless an endpoint is configured: the settings `otel-endpoint` and `otel-headers` (written by the settings page or
//! `pinshuo config`), else `OTEL_EXPORTER_OTLP_ENDPOINT` (or `..._METRICS_ENDPOINT`). `otel-enabled = off` turns it off.
//! The settings are read again every few seconds. The other standard `OTEL_*` variables (export interval, resource
//! attributes) are read by the SDK. Like [`crate::traffic`], only backend ids, outcomes and durations leave the process:
//! never pinyin, recognized text or audio.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::RwLock;
use std::thread::JoinHandle;
use std::time::Duration;

use opentelemetry::metrics::{Histogram, MeterProvider as _};
use opentelemetry::KeyValue;
use opentelemetry_otlp::{ExporterBuildError, MetricExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::Resource;
use pinshuo_config::settings::{Source, Store, OTEL_ENABLED, OTEL_ENDPOINT, OTEL_HEADERS};

/// Bucket boundaries in seconds: keystrokes take milliseconds, speech takes seconds (the SDK default assumes milliseconds).
const BOUNDARIES: [f64; 14] = [0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0];

struct Active {
    provider: SdkMeterProvider,
    call: Histogram<f64>,
    speech_audio: Histogram<f64>,
    speech_wait: Histogram<f64>,
}

static ACTIVE: RwLock<Option<Active>> = RwLock::new(None);

fn replace_active(next: Option<Active>) {
    let previous = std::mem::replace(&mut *ACTIVE.write().unwrap_or_else(|poisoned| poisoned.into_inner()), next);
    // Sends what is still buffered; outside the lock, so calls are never held up by the network.
    if let Some(previous) = previous {
        let _ = previous.provider.shutdown();
    }
}

/// Where to export. `None` in a field leaves it to the SDK, which reads the `OTEL_*` variables.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    endpoint: Option<String>,
    headers: Option<String>,
}

fn target(settings_dir: Option<&Path>, env: impl Fn(&str) -> Option<String>) -> Option<Target> {
    let file = |setting| {
        let value = Store::new(settings_dir?).get(&setting).ok()?;
        (value.source == Source::File).then_some(value.value)
    };
    if file(OTEL_ENABLED).as_deref() == Some("off") {
        return None;
    }
    let endpoint = file(OTEL_ENDPOINT);
    let from_env = ["OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"]
        .iter()
        .any(|name| env(name).is_some_and(|value| !value.is_empty()));
    (endpoint.is_some() || from_env).then(|| Target { endpoint, headers: file(OTEL_HEADERS) })
}

/// `Name=value` pairs separated by commas, as in `OTEL_EXPORTER_OTLP_HEADERS`; `%20` stands for a space.
fn parse_headers(text: &str) -> HashMap<String, String> {
    text.split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().replace("%20", " ")))
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

fn build(target: &Target) -> Result<Active, ExporterBuildError> {
    let mut exporter = MetricExporter::builder().with_http();
    if let Some(endpoint) = &target.endpoint {
        // Unlike the environment variable, a programmatic endpoint is used as it is.
        exporter = exporter.with_endpoint(format!("{}/v1/metrics", endpoint.trim_end_matches('/')));
    }
    if let Some(headers) = &target.headers {
        exporter = exporter.with_headers(parse_headers(headers));
    }
    let exporter = exporter.build()?;
    let mut resource = Resource::builder().with_attribute(KeyValue::new("service.version", env!("CARGO_PKG_VERSION")));
    if std::env::var_os("OTEL_SERVICE_NAME").is_none() {
        resource = resource.with_service_name("pinshuo-gateway");
    }
    let provider = SdkMeterProvider::builder()
        .with_resource(resource.build())
        .with_periodic_exporter(exporter)
        .build();
    let meter = provider.meter("pinshuo-gateway");
    let seconds = |name: &'static str| meter.f64_histogram(name).with_unit("s").with_boundaries(BOUNDARIES.to_vec()).build();
    Ok(Active {
        call: seconds("pinshuo.backend.call.duration"),
        speech_audio: seconds("pinshuo.speech.audio.duration"),
        speech_wait: seconds("pinshuo.speech.final_wait.duration"),
        provider,
    })
}

/// The thread that follows the configuration. It is a plain thread because the blocking HTTP client of the exporter
/// must not be created or dropped on an async runtime thread.
pub struct Telemetry {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
}

impl Telemetry {
    pub fn start(settings_dir: Option<PathBuf>) -> Telemetry {
        Self::start_every(settings_dir, Duration::from_secs(10))
    }

    fn start_every(settings_dir: Option<PathBuf>, every: Duration) -> Telemetry {
        let (stop, stopped) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut applied = None;
            loop {
                let next = target(settings_dir.as_deref(), |name| std::env::var(name).ok());
                if next != applied {
                    match next.as_ref().map(build).transpose() {
                        Ok(active) => {
                            let state = if active.is_some() { "on (backend ids, outcomes and durations only)" } else { "off" };
                            eprintln!("OpenTelemetry metrics export {state}");
                            replace_active(active);
                        }
                        // A bad setting disables the export; it never stops input from working.
                        Err(err) => {
                            eprintln!("OpenTelemetry export cannot be set up: {err}");
                            replace_active(None);
                        }
                    }
                    applied = next;
                }
                if stopped.recv_timeout(every) != Err(RecvTimeoutError::Timeout) {
                    break;
                }
            }
            replace_active(None);
        });
        Telemetry { stop, thread }
    }

    /// Blocks until the last export finished or timed out.
    pub fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.thread.join();
    }
}

/// `keystroke` separates pinyin keystrokes from selection, reset and candidate-read calls.
pub(crate) fn call(backend: &str, outcome: &'static str, keystroke: bool, elapsed: Duration) {
    if let Some(active) = ACTIVE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
        let attributes = [
            KeyValue::new("backend", backend.to_owned()),
            KeyValue::new("outcome", outcome),
            KeyValue::new("keystroke", keystroke),
        ];
        active.call.record(elapsed.as_secs_f64(), &attributes);
    }
}

pub(crate) fn speech_segment(backend: &str, audio: Duration, wait: Duration) {
    if let Some(active) = ACTIVE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
        let attributes = [KeyValue::new("backend", backend.to_owned())];
        active.speech_audio.record(audio.as_secs_f64(), &attributes);
        active.speech_wait.record(wait.as_secs_f64(), &attributes);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn the_settings_win_over_the_environment_and_off_wins_over_both() {
        let dir = tempfile::tempdir().unwrap();
        let env = |_: &str| Some("http://env:4318".to_owned());
        let none = |_: &str| None;
        assert_eq!(target(Some(dir.path()), none), None);
        assert_eq!(target(Some(dir.path()), env), Some(Target { endpoint: None, headers: None }));
        std::fs::write(dir.path().join("otel-endpoint"), "http://file:4318\n").unwrap();
        assert_eq!(target(Some(dir.path()), env).unwrap().endpoint.as_deref(), Some("http://file:4318"));
        std::fs::write(dir.path().join("otel-enabled"), "off\n").unwrap();
        assert_eq!(target(Some(dir.path()), env), None);
    }

    #[test]
    fn a_setting_written_while_running_starts_the_export() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = Telemetry::start_every(Some(dir.path().to_owned()), Duration::from_millis(20));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut head).unwrap() > 0);
            }
            let head = head.to_lowercase();
            let length: usize = head.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap().parse().unwrap();
            reader.read_exact(&mut vec![0; length]).unwrap();
            reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            head
        });
        std::fs::write(dir.path().join("otel-headers"), "Authorization=Basic%20dXNlcjpwYXNz==\n").unwrap();
        std::fs::write(dir.path().join("otel-endpoint"), format!("http://{address}/api/default\n")).unwrap();
        while ACTIVE.read().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        call("test", "ok", true, Duration::from_millis(3));
        telemetry.shutdown();

        let head = server.join().unwrap();
        assert!(head.starts_with("post /api/default/v1/metrics "), "{head}");
        assert!(head.contains("authorization: basic dxnlcjpwyxnz=="), "{head}");
    }
}
