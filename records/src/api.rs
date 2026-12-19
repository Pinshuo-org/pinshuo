//! Read-only HTTP API and static pages.
//!
//! - `GET /api/health`:`{"ok":true}`。
//! - `GET /api/status`:what the data directory holds (file count, decision count, earliest and latest times, gap count, restart count, unreadable lines).
//! - `GET /api/stats/daily?days=30&tz_offset_minutes=480`: the last `days` days ending today, one item per day, days without decisions zero-filled.
//! - `GET /api/stats/summary?days=30&tz_offset_minutes=480`: totals for the same window, plus the distribution by pinyin source backend and speech engine.
//! - `GET /api/stats/quality?days=30&tz_offset_minutes=480`: pinyin quality over the window: rank distribution, first-choice rate, undo rate, split by lexicon, source backend, fused backends and word length (decision 0053).
//! - `GET /api/stats/speech?days=30&tz_offset_minutes=480`: speech engine comparison over the window: agreement, which engine a person chose when they disagreed, agreement with the majority (decision 0053).
//! - `GET /api/stats/hourly?days=30&tz_offset_minutes=480`: decisions and output characters for each local hour of the day, summed over the window (decision 0053).
//! - `GET /api/stats/vocabulary?q=&lang=all&limit=100&offset=0`: all-time Chinese and English vocabulary frequency counts (no time limit), with search and paging.
//! - `GET /api/utterances?limit=50&offset=0` and `GET /api/utterances/{id}/audio` (decision 0058): the retained utterances with their text, and one utterance's Opus audio (with `Range`).
//!   These are the routes that return text and sound (the others give counts only). They exist only with `--audio-dir`; without it `/api/utterances` says `{"enabled":false}`.
//!
//! `tz_offset_minutes` is the local time's offset from UTC in minutes (480 for UTC+8, from the browser's `-new Date().getTimezoneOffset()`), default 0.
//! No authentication: the listen address defaults to loopback only; in the container, compose publishes the port only to the host's loopback.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::dataset::{fingerprint, Dataset, Fingerprint};
use crate::quality::{hourly, pinyin_quality, Hourly, PinyinQuality};
use crate::speech_report::{speech_report, SpeechReport};
use crate::stats::{daily, local_day, summary, Day, Summary, MAX_DAYS};
use crate::utterances;
use crate::vocab::{LangFilter, VocabIndex};

/// Minimum interval between two data-directory checks, so each page refresh does not list the directory.
const RECHECK: Duration = Duration::from_secs(2);
const DEFAULT_DAYS: u32 = 30;
const MAX_OFFSET_MINUTES: i32 = 14 * 60;
const DEFAULT_VOCAB_LIMIT: usize = 100;
const MAX_VOCAB_LIMIT: usize = 500;
const DEFAULT_UTTERANCES: usize = 50;
const MAX_UTTERANCES: usize = 200;

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

struct Cache {
    fingerprint: Option<Fingerprint>,
    dataset: Arc<Dataset>,
    vocab: Arc<VocabIndex>,
    checked: Option<Instant>,
}

struct Inner {
    data_dir: PathBuf,
    web_dir: Option<PathBuf>,
    audio_dir: Option<PathBuf>,
    clock: Clock,
    cache: Mutex<Cache>,
}

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl AppState {
    pub fn new(data_dir: PathBuf, web_dir: Option<PathBuf>) -> Self {
        let clock: Clock = Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64)
        });
        Self::with_clock(data_dir, web_dir, clock)
    }

    /// For tests: fixes "now" so the dates do not change with run time.
    pub fn with_clock(data_dir: PathBuf, web_dir: Option<PathBuf>, clock: Clock) -> Self {
        Self(Arc::new(Inner {
            data_dir,
            web_dir,
            audio_dir: None,
            clock,
            cache: Mutex::new(Cache {
                fingerprint: None,
                dataset: Arc::new(Dataset::default()),
                vocab: Arc::new(VocabIndex::default()),
                checked: None,
            }),
        }))
    }

    /// Turns on the utterances routes (decision 0058): the audio store directory, read-only. Call it right after construction, before the state is cloned.
    pub fn with_audio_dir(mut self, dir: Option<PathBuf>) -> Self {
        Arc::get_mut(&mut self.0).expect("with_audio_dir is called before the state is shared").audio_dir = dir;
        self
    }

    /// Re-read only when the files in the directory change; otherwise use the cache. Reads run on a blocking thread so they do not tie up an async worker thread.
    async fn snapshot(&self) -> Result<(Arc<Dataset>, Arc<VocabIndex>), ApiError> {
        let mut cache = self.0.cache.lock().await;
        if cache.checked.is_some_and(|at| at.elapsed() < RECHECK) {
            return Ok((cache.dataset.clone(), cache.vocab.clone()));
        }
        let dir = self.0.data_dir.clone();
        let print = tokio::task::spawn_blocking(move || fingerprint(&dir))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|_| ApiError::internal())?;
        if cache.fingerprint.as_ref() != Some(&print) {
            let dir = self.0.data_dir.clone();
            let (dataset, vocab) = tokio::task::spawn_blocking(move || {
                let dataset = Dataset::load(&dir)?;
                let vocab = VocabIndex::build(&dataset);
                Ok::<_, std::io::Error>((dataset, vocab))
            })
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|_| ApiError::internal())?;
            cache.dataset = Arc::new(dataset);
            cache.vocab = Arc::new(vocab);
            cache.fingerprint = Some(print);
        }
        cache.checked = Some(Instant::now());
        Ok((cache.dataset.clone(), cache.vocab.clone()))
    }

    async fn dataset(&self) -> Result<Arc<Dataset>, ApiError> {
        Ok(self.snapshot().await?.0)
    }

    async fn vocab(&self) -> Result<Arc<VocabIndex>, ApiError> {
        Ok(self.snapshot().await?.1)
    }

    fn now_ms(&self) -> u64 {
        (self.0.clock)()
    }
}

pub struct ApiError {
    status: StatusCode,
    message: &'static str,
}

impl ApiError {
    fn internal() -> Self {
        // Do not pass the raw path or system error to the page: it may contain local directories.
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "Cannot read the data directory",
        }
    }
    fn bad(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            no_store(),
            Json(serde_json::json!({"error": self.message})),
        )
            .into_response()
    }
}

fn no_store() -> [(header::HeaderName, HeaderValue); 1] {
    [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

#[derive(Deserialize)]
struct Window {
    days: Option<u32>,
    tz_offset_minutes: Option<i32>,
}

impl Window {
    fn parse(&self) -> Result<(u32, i32), ApiError> {
        let days = self.days.unwrap_or(DEFAULT_DAYS);
        if !(1..=MAX_DAYS).contains(&days) {
            return Err(ApiError::bad("days must be between 1 and 366"));
        }
        let offset = self.tz_offset_minutes.unwrap_or(0);
        if !(-MAX_OFFSET_MINUTES..=MAX_OFFSET_MINUTES).contains(&offset) {
            return Err(ApiError::bad("tz_offset_minutes must be between -840 and 840"));
        }
        Ok((days, offset))
    }
}

#[derive(Serialize)]
struct DailyResponse {
    days: Vec<Day>,
}

#[derive(Serialize)]
struct StatusResponse {
    files: usize,
    decisions: usize,
    rows: u64,
    skipped_lines: u64,
    boot_changes: u64,
    gaps: u64,
    missed_events: u64,
    first_ms: Option<u64>,
    last_ms: Option<u64>,
}

async fn health() -> impl IntoResponse {
    (no_store(), Json(serde_json::json!({"ok": true})))
}

async fn status(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let d = state.dataset().await?;
    Ok((
        no_store(),
        Json(StatusResponse {
            files: d.files,
            decisions: d.decisions.len(),
            rows: d.rows,
            skipped_lines: d.skipped_lines,
            boot_changes: d.boot_changes,
            gaps: d.gaps,
            missed_events: d.missed_events,
            first_ms: d.first_ms,
            last_ms: d.last_ms,
        }),
    ))
}

async fn daily_stats(
    State(state): State<AppState>,
    Query(window): Query<Window>,
) -> Result<impl IntoResponse, ApiError> {
    let (days, offset) = window.parse()?;
    let data = state.dataset().await?;
    let today = local_day(state.now_ms(), offset);
    Ok((
        no_store(),
        Json(DailyResponse {
            days: daily(&data, today, days, offset),
        }),
    ))
}

async fn summary_stats(
    State(state): State<AppState>,
    Query(window): Query<Window>,
) -> Result<Json<Summary>, ApiError> {
    let (days, offset) = window.parse()?;
    let data = state.dataset().await?;
    let today = local_day(state.now_ms(), offset);
    Ok(Json(summary(&data, today, days, offset)))
}

async fn quality_stats(
    State(state): State<AppState>,
    Query(window): Query<Window>,
) -> Result<Json<PinyinQuality>, ApiError> {
    let (days, offset) = window.parse()?;
    let data = state.dataset().await?;
    let today = local_day(state.now_ms(), offset);
    Ok(Json(pinyin_quality(&data, today, days, offset)))
}

async fn speech_stats(
    State(state): State<AppState>,
    Query(window): Query<Window>,
) -> Result<Json<SpeechReport>, ApiError> {
    let (days, offset) = window.parse()?;
    let data = state.dataset().await?;
    let today = local_day(state.now_ms(), offset);
    Ok(Json(speech_report(&data, today, days, offset)))
}

async fn hourly_stats(
    State(state): State<AppState>,
    Query(window): Query<Window>,
) -> Result<Json<Hourly>, ApiError> {
    let (days, offset) = window.parse()?;
    let data = state.dataset().await?;
    let today = local_day(state.now_ms(), offset);
    Ok(Json(hourly(&data, today, days, offset)))
}

#[derive(Deserialize)]
struct VocabQuery {
    q: Option<String>,
    lang: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

impl VocabQuery {
    fn parse(&self) -> Result<(&str, LangFilter, usize, usize), ApiError> {
        let lang = LangFilter::parse(self.lang.as_deref())
            .ok_or_else(|| ApiError::bad("lang must be all, zh or en"))?;
        let limit = self.limit.unwrap_or(DEFAULT_VOCAB_LIMIT);
        if !(1..=MAX_VOCAB_LIMIT).contains(&limit) {
            return Err(ApiError::bad("limit must be between 1 and 500"));
        }
        let offset = self.offset.unwrap_or(0);
        let q = self.q.as_deref().unwrap_or("");
        Ok((q, lang, limit, offset))
    }
}

async fn vocabulary_stats(
    State(state): State<AppState>,
    Query(query): Query<VocabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let (q, lang, limit, offset) = query.parse()?;
    let vocab = state.vocab().await?;
    Ok((no_store(), Json(vocab.query(q, lang, limit, offset))))
}

#[derive(Deserialize)]
struct UtteranceQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn utterance_list(
    State(state): State<AppState>,
    Query(query): Query<UtteranceQuery>,
) -> Result<Response, ApiError> {
    let Some(audio_dir) = state.0.audio_dir.clone() else {
        return Ok((no_store(), Json(serde_json::json!({"enabled": false}))).into_response());
    };
    let limit = query.limit.unwrap_or(DEFAULT_UTTERANCES);
    if !(1..=MAX_UTTERANCES).contains(&limit) {
        return Err(ApiError::bad("limit must be between 1 and 200"));
    }
    let offset = query.offset.unwrap_or(0);
    let data_dir = state.0.data_dir.clone();
    let page = tokio::task::spawn_blocking(move || utterances::page(&data_dir, &audio_dir, limit, offset))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| ApiError::internal())?;
    Ok((no_store(), Json(page)).into_response())
}

/// One `Range: bytes=a-b` (or `a-` or `-n`) against a file of `len` bytes: the inclusive byte range, or `None` when it cannot be satisfied.
fn byte_range(value: &str, len: usize) -> Option<(usize, usize)> {
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (from, to) = spec.split_once('-')?;
    let (start, end) = match (from.trim(), to.trim()) {
        ("", n) => {
            let n: usize = n.parse().ok().filter(|n| *n > 0)?;
            (len.saturating_sub(n), len - 1)
        }
        (a, "") => (a.parse().ok()?, len - 1),
        (a, b) => (a.parse().ok()?, b.parse::<usize>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

async fn utterance_audio(
    State(state): State<AppState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let Some(audio_dir) = state.0.audio_dir.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || utterances::read_audio(&audio_dir, &id)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let common = [
        (header::CONTENT_TYPE, HeaderValue::from_static("audio/ogg")),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
    ];
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match range {
        None => (common, bytes).into_response(),
        Some(value) => match byte_range(value, bytes.len()) {
            Some((start, end)) => {
                let content_range = HeaderValue::from_str(&format!("bytes {start}-{end}/{}", bytes.len())).expect("ascii");
                (StatusCode::PARTIAL_CONTENT, common, [(header::CONTENT_RANGE, content_range)], bytes[start..=end].to_vec()).into_response()
            }
            None => {
                let content_range = HeaderValue::from_str(&format!("bytes */{}", bytes.len())).expect("ascii");
                (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, content_range)]).into_response()
            }
        },
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/stats/daily", get(daily_stats))
        .route("/api/stats/summary", get(summary_stats))
        .route("/api/stats/quality", get(quality_stats))
        .route("/api/stats/speech", get(speech_stats))
        .route("/api/stats/hourly", get(hourly_stats))
        .route("/api/stats/vocabulary", get(vocabulary_stats))
        .route("/api/utterances", get(utterance_list))
        .route("/api/utterances/{id}/audio", get(utterance_audio))
        .fallback(static_file)
        .with_state(state)
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Maps the request path to a relative path under `web_dir`; paths containing `..`, absolute paths, backslashes or NUL bytes are always rejected.
fn safe_relative(uri_path: &str) -> Option<PathBuf> {
    if uri_path.contains('\\') || uri_path.contains('\0') || uri_path.contains('%') {
        return None;
    }
    let mut out = PathBuf::new();
    for component in Path::new(uri_path.trim_start_matches('/')).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

async fn static_file(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let Some(root) = state.0.web_dir.as_deref() else {
        return (StatusCode::NOT_FOUND, "No web directory configured (--web-dir)").into_response();
    };
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if uri.path().starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(relative) = safe_relative(uri.path()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut path = root.join(&relative);
    let is_asset = relative.extension().is_some();
    if relative.as_os_str().is_empty()
        || tokio::fs::metadata(&path)
            .await
            .map_or(true, |m| !m.is_file())
    {
        // A path without an extension is a route inside the page: serve index.html. Only a missing asset file is a 404.
        if is_asset && !relative.as_os_str().is_empty() {
            return StatusCode::NOT_FOUND.into_response();
        }
        path = root.join("index.html");
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let hashed = path.starts_with(root.join("assets"));
            let cache = if hashed {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            let body = if method == Method::HEAD {
                Vec::new()
            } else {
                bytes
            };
            (
                [
                    (header::CONTENT_TYPE, content_type(&path)),
                    (header::CACHE_CONTROL, cache),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    (header::CONTENT_SECURITY_POLICY, "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:"),
                ],
                body,
            )
                .into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_reject_traversal_and_odd_characters() {
        assert_eq!(
            safe_relative("/assets/app.js"),
            Some(PathBuf::from("assets/app.js"))
        );
        assert_eq!(safe_relative("/"), Some(PathBuf::new()));
        assert_eq!(safe_relative("/../etc/passwd"), None);
        assert_eq!(safe_relative("/a/../../b"), None);
        assert_eq!(safe_relative("/a\\b"), None);
        assert_eq!(safe_relative("/%2e%2e/x"), None);
    }

    #[test]
    fn byte_ranges() {
        assert_eq!(byte_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(byte_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(byte_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(byte_range("bytes=50-500", 100), Some((50, 99)));
        for bad in ["bytes=100-", "bytes=9-3", "bytes=0-1,5-6", "items=0-1", "bytes=-0", "bytes=x-y"] {
            assert_eq!(byte_range(bad, 100), None, "{bad}");
        }
        assert_eq!(byte_range("bytes=0-0", 0), None);
    }
}
