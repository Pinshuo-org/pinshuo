//! The online translation services behind voice translation (decision 0068): Azure AI Translator and the free Google web endpoint.
//!
//! A [`Provider`] translates one short text between two languages of the table in `pinshuo-config` and says how it went in a [`CallError`] that carries a short reason and never the text, the key or what the service
//! answered. The calls are blocking (`ureq`, rustls with the bundled web PKI roots, so the Gateway image needs no certificate package): the finalizer that holds a provider runs on a blocking thread, outside
//! any lock (`frontend/finalize.rs`). The deadline is the whole call, connect and TLS included.
//!
//! - **Azure** (`/translate?api-version=3.0`, JSON in and out): the key comes from the settings page (the file `voice-translate-azure-key` in the settings directory), else from the key file of `gateway.toml`, else from the
//!   environment, and is read on every call, so a key that is put in place later, or replaced, is used without restarting.
//! - **Google** (`translate_a/single?client=gtx`): the endpoint the web page uses. It takes no key, it is not a product with a contract: it can be rate limited or blocked at any time, and then every call fails
//!   with the status the service gave. Use it as a free try-out; Azure is the one to depend on.
//!
//! What leaves the machine is the source text, the two language codes and (Azure) the key and region. Nothing is cached and nothing is logged.

use std::io::Read;
use std::time::Duration;

use pinshuo_config::translate::Language;

use crate::config::{GatewaySection, TranslateNow, TranslateProvider};

const AZURE_ENDPOINT: &str = "https://api.cognitive.microsofttranslator.com";
const GOOGLE_ENDPOINT: &str = "https://translate.googleapis.com/translate_a/single";
const KEY_ENV: &str = "PINSHUO_TRANSLATE_AZURE_KEY";
const REGION_ENV: &str = "PINSHUO_TRANSLATE_AZURE_REGION";
/// A translation of at most 175 characters is a few hundred bytes; an answer larger than this is not one.
const MAX_ANSWER_BYTES: u64 = 64 * 1024;

/// Why a call gave no translation. The reason is a short fixed phrase or a status code: never the text, the key or the body of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallError {
    /// Nothing was tried or nothing could be reached: no key, no network, the host does not resolve, the connection was refused.
    Unavailable(String),
    /// The deadline passed.
    TimedOut,
    /// The service was reached and it went wrong: a refusal (bad key, quota, blocked), a server error, an answer that is not a translation.
    Failed(String),
}

/// An online service that translates one text.
pub(crate) trait Provider: Send + Sync + 'static {
    /// For the log: `azure`, `google`.
    fn name(&self) -> &'static str;

    /// Translates `text` from `from` into `to`, all in `deadline` at most.
    fn translate(&self, from: &Language, to: &Language, text: &str, deadline: Duration) -> Result<String, CallError>;
}

/// The provider for the settings in force now (decision 0069: the settings page wins over `gateway.toml`, read on every call). `None` when translation is off or no service is named.
pub(crate) fn provider_now(section: &GatewaySection) -> Option<Box<dyn Provider>> {
    section.translate_now().map(|now| build(section, now))
}

fn build(section: &GatewaySection, now: TranslateNow) -> Box<dyn Provider> {
    let endpoint = now.endpoint.as_deref().map(|e| e.trim_end_matches('/').to_string());
    match now.provider {
        TranslateProvider::Azure => Box::new(Azure {
            http: agent(),
            endpoint: endpoint.unwrap_or_else(|| AZURE_ENDPOINT.to_string()),
            key: now.azure_key,
            key_file: section.voice_translate_azure_key_file.clone(),
            region: now.azure_region,
        }),
        TranslateProvider::Google => Box::new(Google { http: agent(), endpoint: endpoint.unwrap_or_else(|| GOOGLE_ENDPOINT.to_string()) }),
    }
}

fn agent() -> ureq::Agent {
    // The status is read by the caller (it is the reason in the log), so a 4xx or 5xx is a response and not an error.
    ureq::Agent::config_builder().http_status_as_error(false).user_agent("pinshuo-gateway").build().into()
}

/// A value from a file (first line, trimmed) or, without a file, from the environment. `None` when it is not there or empty.
fn secret(file: Option<&str>, env: &str) -> Option<String> {
    let text = match file {
        Some(path) => std::fs::read_to_string(path).ok()?,
        None => std::env::var(env).ok()?,
    };
    let line = text.lines().next().unwrap_or("").trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// The outcome of a request, as the provider code wants it: the status and the body, or why there was none.
fn send(request: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<(u16, String), CallError> {
    match request {
        Ok(mut response) => {
            let status = response.status().as_u16();
            let mut body = String::new();
            // A body that stops half way is a failed call, not a short answer.
            let read = response.body_mut().as_reader().take(MAX_ANSWER_BYTES).read_to_string(&mut body);
            match read {
                Ok(_) => Ok((status, body)),
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(CallError::TimedOut),
                Err(_) => Err(CallError::Failed("the answer was cut off".into())),
            }
        }
        Err(ureq::Error::Timeout(_)) => Err(CallError::TimedOut),
        Err(ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_)) => Err(CallError::Unavailable("the service cannot be reached".into())),
        Err(_) => Err(CallError::Failed("the request could not be made".into())),
    }
}

fn status_error(status: u16) -> CallError {
    CallError::Failed(format!("http {status}"))
}

// ---------------------------------------------------------------------------
// Azure AI Translator
// ---------------------------------------------------------------------------

struct Azure {
    http: ureq::Agent,
    endpoint: String,
    /// The key the settings page wrote (decision 0069). Wins over the file of `gateway.toml` and the environment variable. Never logged.
    key: Option<String>,
    key_file: Option<String>,
    region: Option<String>,
}

/// The URL of one translation: the endpoint, API version 3.0, the two codes, plain text.
fn azure_url(endpoint: &str, from: &str, to: &str) -> String {
    format!("{endpoint}/translate?api-version=3.0&from={from}&to={to}&textType=plain")
}

/// The body of the request: a list of one text.
fn azure_body(text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!([{ "Text": text }])).expect("a JSON value serializes")
}

/// The translation in an answer: `[{"translations":[{"text":"...","to":"en"}]}]`.
fn parse_azure(body: &str) -> Result<String, CallError> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| CallError::Failed("the answer is not JSON".into()))?;
    value
        .get(0)
        .and_then(|item| item.get("translations"))
        .and_then(|list| list.get(0))
        .and_then(|translation| translation.get("text"))
        .and_then(|text| text.as_str())
        .map(str::to_string)
        .ok_or_else(|| CallError::Failed("the answer has no translation".into()))
}

impl Provider for Azure {
    fn name(&self) -> &'static str {
        "azure"
    }

    fn translate(&self, from: &Language, to: &Language, text: &str, deadline: Duration) -> Result<String, CallError> {
        let Some(key) = self.key.clone().or_else(|| secret(self.key_file.as_deref(), KEY_ENV)) else {
            return Err(CallError::Unavailable("no Azure Translator key".into()));
        };
        let mut request = self
            .http
            .post(azure_url(&self.endpoint, from.azure, to.azure))
            .header("Ocp-Apim-Subscription-Key", key)
            .header("Content-Type", "application/json; charset=UTF-8");
        let region = self.region.clone().filter(|r| !r.trim().is_empty()).or_else(|| std::env::var(REGION_ENV).ok().filter(|r| !r.trim().is_empty()));
        if let Some(region) = region {
            request = request.header("Ocp-Apim-Subscription-Region", region.trim());
        }
        let (status, body) = send(request.config().timeout_global(Some(deadline)).build().send(&azure_body(text)[..]))?;
        match status {
            200 => parse_azure(&body),
            other => Err(status_error(other)),
        }
    }
}

// ---------------------------------------------------------------------------
// The free Google endpoint
// ---------------------------------------------------------------------------

struct Google {
    http: ureq::Agent,
    endpoint: String,
}

/// The translation in an answer: `[[["Hello","你好",...],["world",...]],null,"zh-CN",...]`, the pieces of the first list joined.
fn parse_google(body: &str) -> Result<String, CallError> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| CallError::Failed("the answer is not JSON".into()))?;
    let pieces = value.get(0).and_then(|list| list.as_array()).ok_or_else(|| CallError::Failed("the answer has no translation".into()))?;
    let text: String = pieces.iter().filter_map(|piece| piece.get(0).and_then(|t| t.as_str())).collect();
    if text.is_empty() {
        Err(CallError::Failed("the answer has no translation".into()))
    } else {
        Ok(text)
    }
}

impl Provider for Google {
    fn name(&self) -> &'static str {
        "google"
    }

    fn translate(&self, from: &Language, to: &Language, text: &str, deadline: Duration) -> Result<String, CallError> {
        let request = self
            .http
            .get(&self.endpoint)
            .query("client", "gtx")
            .query("sl", from.google)
            .query("tl", to.google)
            .query("dt", "t")
            .query("ie", "UTF-8")
            .query("oe", "UTF-8")
            .query("q", text);
        let (status, body) = send(request.config().timeout_global(Some(deadline)).build().call())?;
        match status {
            200 => parse_google(&body),
            other => Err(status_error(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_azure_request_names_the_two_codes_and_carries_one_text() {
        assert_eq!(azure_url("https://x.example", "zh-Hans", "en"), "https://x.example/translate?api-version=3.0&from=zh-Hans&to=en&textType=plain");
        assert_eq!(String::from_utf8(azure_body("你\"好")).unwrap(), r#"[{"Text":"你\"好"}]"#);
    }

    #[test]
    fn the_azure_answer_is_the_first_translation() {
        let body = r#"[{"detectedLanguage":{"language":"zh-Hans","score":1.0},"translations":[{"text":"Hello, world.","to":"en"}]}]"#;
        assert_eq!(parse_azure(body).unwrap(), "Hello, world.");
        for bad in ["", "{}", "[]", r#"[{"translations":[]}]"#, r#"{"error":{"code":401000,"message":"x"}}"#, "not json"] {
            assert!(matches!(parse_azure(bad), Err(CallError::Failed(_))), "{bad:?}");
        }
    }

    #[test]
    fn the_google_answer_joins_the_pieces_of_the_first_list() {
        let body = r#"[[["Hello, ","你好，",null,null,10],["world.","世界。",null,null,10]],null,"zh-CN",null,null,null,1.0,[],[["zh-CN"],null,[1.0],["zh-CN"]]]"#;
        assert_eq!(parse_google(body).unwrap(), "Hello, world.");
        for bad in ["", "[]", "[null]", "[[]]", "{}", "<html>blocked</html>"] {
            assert!(matches!(parse_google(bad), Err(CallError::Failed(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_secret_comes_from_the_file_first_line_or_the_environment_and_empty_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("azure.key");
        std::fs::write(&file, "  abc123  \nsecond line\n").unwrap();
        assert_eq!(secret(file.to_str(), "PINSHUO_TEST_NO_SUCH_VARIABLE").as_deref(), Some("abc123"));
        std::fs::write(&file, "\n").unwrap();
        assert_eq!(secret(file.to_str(), "PINSHUO_TEST_NO_SUCH_VARIABLE"), None);
        assert_eq!(secret(Some("/nonexistent/azure.key"), "PINSHUO_TEST_NO_SUCH_VARIABLE"), None);
        assert_eq!(secret(None, "PINSHUO_TEST_NO_SUCH_VARIABLE"), None);
    }

    #[test]
    fn only_a_switched_on_and_named_provider_is_built() {
        let section = |toml: &str| crate::GatewayConfig::from_toml_str(&format!("[gateway]\nlisten = \"tcp:127.0.0.1:1\"\n{toml}\n[[backend]]\nid = \"a\"\naddress = \"unix:/run/pinshuo/a.sock\"\n")).unwrap().gateway;
        assert!(provider_now(&section("")).is_none());
        assert!(provider_now(&section("voice_translate_provider = \"azure\"")).is_none(), "named but switched off");
        let google = provider_now(&section("voice_translate = true\nvoice_translate_provider = \"google\"")).unwrap();
        assert_eq!(google.name(), "google");
        let azure = provider_now(&section("voice_translate = true\nvoice_translate_provider = \"azure\"")).unwrap();
        assert_eq!(azure.name(), "azure");
    }
}
