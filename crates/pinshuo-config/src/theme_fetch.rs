//! Downloading the theme index (decision 0075). Feature `theme-fetch`, so only the programs that offer the theme site
//! (the command line and the UI helper) carry an HTTP client; the Gateway and the input-method frontends do not.
//!
//! One GET, no cookies, no query string, nothing about the user is sent besides what every HTTP request carries
//! (address, `User-Agent: pinshuo/<version>`). It runs only when the user asks for the list (`pinshuo theme search`,
//! the settings panel's "浏览主题库" button), never in the background.

use std::io::Read;
use std::time::Duration;

use crate::theme_index::{self, Index, MAX_INDEX_BYTES};

/// How long one download may take, connecting included.
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// Reads the text at `source`: an `http://` or `https://` URL, a `file://` URL, or a local path (tests and offline copies).
pub fn fetch_text(source: &str) -> Result<String, String> {
    let source = source.trim();
    if let Some(path) = source.strip_prefix("file://") {
        return read_file(path);
    }
    if !(source.starts_with("http://") || source.starts_with("https://")) {
        return read_file(source);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(TIMEOUT))
        .user_agent(concat!("pinshuo/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut response = agent.get(source).call().map_err(|e| match e {
        ureq::Error::Timeout(_) => format!("{source}: timed out"),
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => format!("{source}: cannot be reached (offline?)"),
        other => format!("{source}: {other}"),
    })?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("{source}: http {status}"));
    }
    let mut body = String::new();
    response
        .body_mut()
        .with_config()
        .limit(MAX_INDEX_BYTES + 1)
        .reader()
        .take(MAX_INDEX_BYTES + 1)
        .read_to_string(&mut body)
        .map_err(|e| format!("{source}: the download was cut off or is not UTF-8 text ({e})"))?;
    Ok(body)
}

fn read_file(path: &str) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if meta.len() > MAX_INDEX_BYTES {
        return Err(format!("{path}: larger than {MAX_INDEX_BYTES} bytes"));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

/// Downloads and parses the index at `source` (usually [`theme_index::index_url`]).
pub fn fetch_index(source: &str) -> Result<Index, String> {
    theme_index::parse(&fetch_text(source)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    const INDEX: &str = r##"{"format": "pinshuo-theme-index", "version": 1, "themes": [{"id": "wechat", "theme": {"name": "微信", "dark": {"surface": "#191919", "text": "#e8eae8", "accent": "#2aae67"}, "light": {"surface": "#f5f7f5", "text": "#191919", "accent": "#07c160"}}}]}"##;

    /// A one-shot HTTP server on localhost answering every request with `status` and `body`.
    fn serve(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = write!(s, "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            }
        });
        format!("http://{addr}/pinshuo/themes.json")
    }

    #[test]
    fn an_index_is_read_over_http_and_from_a_file() {
        let idx = fetch_index(&serve("200 OK", INDEX)).unwrap();
        assert_eq!(idx.entries[0].name, "微信");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("themes.json");
        std::fs::write(&path, INDEX).unwrap();
        assert_eq!(fetch_index(path.to_str().unwrap()).unwrap(), idx);
        assert_eq!(fetch_index(&format!("file://{}", path.display())).unwrap(), idx);
    }

    #[test]
    fn http_errors_and_unreachable_hosts_are_reported() {
        assert!(fetch_text(&serve("404 Not Found", "")).unwrap_err().contains("http 404"));
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // closed again at once
        assert!(fetch_text(&format!("http://127.0.0.1:{port}/x")).unwrap_err().contains("cannot be reached"));
        assert!(fetch_text("/no/such/file.json").is_err());
    }
}
