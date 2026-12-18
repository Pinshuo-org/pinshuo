//! 只读的 HTTP API 和静态页面。
//!
//! - `GET /api/health`:`{"ok":true}`。
//! - `GET /api/status`:数据目录里有什么(文件数、决策数、最早和最近的时间、断档次数、读不懂的行数)。
//! - `GET /api/stats/daily?days=30&tz_offset_minutes=480`:结束于"今天"的最近 `days` 天,每天一项,没有决策的天补零。
//! - `GET /api/stats/summary?days=30&tz_offset_minutes=480`:同一窗口的合计,加拼音来源后端和语音引擎的分布。
//! - `GET /api/stats/vocabulary?q=&lang=all&limit=100&offset=0`:全量(不限时间)中英文词汇频率统计,支持搜索与分页。
//!
//! `tz_offset_minutes` 是本地时间相对 UTC 的分钟数(东八区是 480,浏览器的 `-new Date().getTimezoneOffset()`),缺省 0。
//! 没有认证:监听地址默认只在回环上,容器里由 compose 只发布到宿主的回环。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{header, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::dataset::{fingerprint, Dataset, Fingerprint};
use crate::stats::{daily, local_day, summary, Day, Summary, MAX_DAYS};
use crate::vocab::{LangFilter, VocabIndex};

/// 数据目录两次检查之间至少隔多久:页面每次刷新不用都去列目录。
const RECHECK: Duration = Duration::from_secs(2);
const DEFAULT_DAYS: u32 = 30;
const MAX_OFFSET_MINUTES: i32 = 14 * 60;
const DEFAULT_VOCAB_LIMIT: usize = 100;
const MAX_VOCAB_LIMIT: usize = 500;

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

    /// 测试用:固定"现在",日期才不随运行时间变。
    pub fn with_clock(data_dir: PathBuf, web_dir: Option<PathBuf>, clock: Clock) -> Self {
        Self(Arc::new(Inner {
            data_dir,
            web_dir,
            clock,
            cache: Mutex::new(Cache {
                fingerprint: None,
                dataset: Arc::new(Dataset::default()),
                vocab: Arc::new(VocabIndex::default()),
                checked: None,
            }),
        }))
    }

    /// 目录里的文件变了才重读;没变就用缓存。读取放到阻塞线程里,不占着异步的工作线程。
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
        // 不把路径和系统错误原文给页面:里面可能有本机目录。
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "读不了数据目录",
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
            return Err(ApiError::bad("days 要在 1 到 366 之间"));
        }
        let offset = self.tz_offset_minutes.unwrap_or(0);
        if !(-MAX_OFFSET_MINUTES..=MAX_OFFSET_MINUTES).contains(&offset) {
            return Err(ApiError::bad("tz_offset_minutes 要在 -840 到 840 之间"));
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
            .ok_or_else(|| ApiError::bad("lang 只能是 all、zh 或 en"))?;
        let limit = self.limit.unwrap_or(DEFAULT_VOCAB_LIMIT);
        if !(1..=MAX_VOCAB_LIMIT).contains(&limit) {
            return Err(ApiError::bad("limit 要在 1 到 500 之间"));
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

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/stats/daily", get(daily_stats))
        .route("/api/stats/summary", get(summary_stats))
        .route("/api/stats/vocabulary", get(vocabulary_stats))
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

/// 请求路径换成 `web_dir` 下的相对路径;出现 `..`、绝对路径、反斜杠或空字节的一律拒绝。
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
        return (StatusCode::NOT_FOUND, "没有配置页面目录(--web-dir)").into_response();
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
        // 没有扩展名的路径是页面内的路由,回 index.html;缺的资源文件才是 404。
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
}
