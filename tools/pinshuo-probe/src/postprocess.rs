//! Checks for a completion container (`pinshuo.postprocess.v1`, the translation container; decision 0066). Profile `postprocess`.
//!
//! The same shape as the engine checks: declarations (D), health (H), and behavior (C). IDs are stable.
//! Behavior is checked with the one instruction the container declares (`Flow::translate`) and short fixed sentences, so a real model is asked for two words at a time. No text is printed unless `show_text` is on.
//!
//! - C1 MUST   a translation request is answered `DONE` with a text (only when the container is ready).
//! - C2 MUST   an instruction the container did not declare is `REFUSED`, and quickly.
//! - C3 MUST   an empty text is `REFUSED`.
//! - C4 SHOULD a request whose deadline is shorter than any model can answer comes back before the call's own limit, as a refusal, a deadline error or an answer, and never as a hang.

use std::time::{Duration, Instant};

use pinshuo_proto::engine::{GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, HealthReason, HealthState};
use pinshuo_proto::postprocess::postprocess_service_client::PostprocessServiceClient;
use pinshuo_proto::postprocess::{CompleteRequest, CompleteStatus};
use pinshuo_proto::{feature, label, Level, ENGINE_PROTOCOL_MAJOR};
use tonic::transport::Channel;

use crate::checks::join_issues;
use crate::reply::describe_status;
use crate::{Check, Expectation, Options, Report, Requirement, Status};

/// The instruction `Flow::translate("…", "English")` writes. A container declares exactly this one.
const TRANSLATE: &str = "Translate the text into English. Keep the meaning, names and numbers. Answer with the translation only, no explanation.";
const SAMPLE: &str = "你好,今天天气很好。";

pub async fn run(channel: Channel, target: &str, options: &Options) -> Report {
    let mut probe = Probe { client: PostprocessServiceClient::new(channel), options: options.clone(), checks: Vec::new() };
    let mut report = Report { target: target.to_string(), engine_id: String::new(), engine_version: String::new(), protocol: String::new(), checks: Vec::new() };
    if let Some(declaration) = probe.declaration(&mut report).await {
        let ready = probe.health(&declaration).await;
        if ready {
            probe.behavior().await;
        } else {
            probe.push("C0", Requirement::Must, Status::Skip, "behavior checks", "the container is not ready; skipping the completion checks".into());
        }
    }
    report.checks = probe.checks;
    report
}

struct Probe {
    client: PostprocessServiceClient<Channel>,
    options: Options,
    checks: Vec<Check>,
}

impl Probe {
    fn push(&mut self, id: &'static str, requirement: Requirement, status: Status, title: &'static str, detail: String) {
        self.checks.push(Check { id, requirement, status, title, detail });
    }

    fn expect(&mut self, id: &'static str, requirement: Requirement, title: &'static str, ok: bool, detail: impl Into<String>) {
        let status = match (ok, requirement) {
            (true, _) => Status::Pass,
            (false, Requirement::Must) => Status::Fail,
            (false, _) => Status::Warn,
        };
        let detail = if ok { String::new() } else { detail.into() };
        self.push(id, requirement, status, title, detail);
    }

    /// Display of content: by default only the character count.
    fn text(&self, text: &str) -> String {
        if self.options.show_text {
            format!("{text:?}")
        } else {
            format!("{} chars", text.chars().count())
        }
    }

    async fn declaration(&mut self, report: &mut Report) -> Option<GetCapabilitiesResponse> {
        let limit = self.options.timeout;
        let mut client = self.client.clone();
        let declaration = match tokio::time::timeout(limit, client.get_capabilities(GetCapabilitiesRequest {})).await {
            Err(_) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities replies", format!("no reply within {} ms", limit.as_millis()));
                return None;
            }
            Ok(Err(status)) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities replies", describe_status(&status));
                return None;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        self.expect("D1", Requirement::Must, "GetCapabilities replies", true, "");
        report.engine_id = declaration.engine_id.clone();
        report.engine_version = declaration.engine_version.clone();
        report.protocol = format!("{}.{}", declaration.protocol_major(), declaration.protocol_minor());
        let major = declaration.protocol_major();
        self.expect("D2", Requirement::Must, "protocol major version matches", major == ENGINE_PROTOCOL_MAJOR, format!("container major version {major}, this program checks major version {ENGINE_PROTOCOL_MAJOR}"));
        let issues = declaration.validate();
        let errors: Vec<_> = issues.iter().filter(|i| i.level == Level::Error).collect();
        let warnings: Vec<_> = issues.iter().filter(|i| i.level == Level::Warn).collect();
        self.expect("D3", Requirement::Must, "declarations conform to the spec", errors.is_empty(), join_issues(&errors));
        self.expect("D4", Requirement::Should, "declarations have nothing suspicious", warnings.is_empty(), join_issues(&warnings));
        let kind = declaration.labels.get(label::KIND).map(String::as_str);
        self.expect("D5", Requirement::Must, "declared as a postprocess container", kind == Some("postprocess"), format!("{} is {kind:?}, not \"postprocess\"", label::KIND));
        self.expect("D6", Requirement::Must, "translation declared", declaration.feature_enabled(feature::TRANSLATION), format!("{} is not declared", feature::TRANSLATION));
        let wanted: Vec<Expectation> = self.options.require.clone();
        for Expectation { key, value } in wanted {
            let actual = declaration.annotations.get(&key).or_else(|| declaration.labels.get(&key));
            let ok = match (&value, actual) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(v), Some(a)) => v == a,
            };
            self.expect("D7", Requirement::Must, "declarations satisfy --require", ok, format!("{key} is missing or different"));
        }
        Some(declaration)
    }

    /// Returns whether the container can serve a request now.
    async fn health(&mut self, declaration: &GetCapabilitiesResponse) -> bool {
        let limit = self.options.timeout;
        let mut client = self.client.clone();
        let response = match tokio::time::timeout(limit, client.get_health(GetHealthRequest {})).await {
            Err(_) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth returns a valid state", format!("no reply within {} ms", limit.as_millis()));
                return false;
            }
            Ok(Err(status)) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth returns a valid state", describe_status(&status));
                return false;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        let state = HealthState::try_from(response.state).unwrap_or(HealthState::Unspecified);
        let reason = HealthReason::try_from(response.reason).unwrap_or(HealthReason::Unspecified);
        let valid = state != HealthState::Unspecified && reason != HealthReason::Unspecified;
        self.expect("H1", Requirement::Must, "GetHealth returns a valid state", valid, "state or reason is UNSPECIFIED");
        if state == HealthState::Ready {
            self.expect("H2", Requirement::Should, "reason is NONE when ready", reason == HealthReason::None, format!("reason when ready is {}", reason.as_str_name()));
        } else {
            self.push("H2", Requirement::Should, Status::Warn, "container ready", format!("state {}, reason {}", state.as_str_name(), reason.as_str_name()));
        }
        if declaration.feature_enabled(feature::RESOURCE_USAGE) {
            let readable = response.resources.as_ref().is_some_and(|r| r.sampled_at_unix_ms > 0 && r.memory_bytes > 0);
            self.expect("H3", Requirement::Should, "if resource-usage is declared, resource readings are included (reading time and memory)", readable, "GetHealth did not include resources, or the reading time or memory is 0");
        }
        valid && state == HealthState::Ready
    }

    async fn complete(&mut self, instruction: &str, text: &str, deadline_ms: u32, limit: Duration) -> Result<(CompleteStatus, String, Duration), String> {
        let began = Instant::now();
        let mut client = self.client.clone();
        let request = CompleteRequest { instruction: instruction.to_string(), text: text.to_string(), deadline_ms };
        match tokio::time::timeout(limit, client.complete(request)).await {
            Err(_) => Err(format!("no reply within {} ms", limit.as_millis())),
            Ok(Err(status)) => Err(describe_status(&status)),
            Ok(Ok(r)) => {
                let r = r.into_inner();
                let status = CompleteStatus::try_from(r.status).unwrap_or(CompleteStatus::Unspecified);
                Ok((status, r.text, began.elapsed()))
            }
        }
    }

    async fn behavior(&mut self) {
        // C1: the translation itself. A real model needs about a second, so the call gets the deadline the Gateway would give and a little more.
        let limit = self.options.timeout.max(Duration::from_secs(5));
        let deadline = u32::try_from(limit.as_millis() - 500).unwrap_or(4500);
        match self.complete(TRANSLATE, SAMPLE, deadline, limit).await {
            Ok((CompleteStatus::Done, text, took)) => {
                let detail = format!("{} in {} ms", self.text(&text), took.as_millis());
                self.expect("C1", Requirement::Must, "a translation request is answered DONE with a text", !text.trim().is_empty(), "DONE with an empty text");
                if let Some(last) = self.checks.last_mut() {
                    if last.status == Status::Pass {
                        last.detail = detail;
                    }
                }
            }
            Ok((status, ..)) => self.expect("C1", Requirement::Must, "a translation request is answered DONE with a text", false, format!("status {}", status.as_str_name())),
            Err(detail) => self.expect("C1", Requirement::Must, "a translation request is answered DONE with a text", false, detail),
        }
        // C2: what was not declared is refused at once.
        let short = Duration::from_secs(2);
        match self.complete("Rewrite the text in a formal tone.", SAMPLE, 5000, short).await {
            Ok((status, text, took)) => {
                let ok = status == CompleteStatus::Refused && text.is_empty() && took < short;
                self.expect("C2", Requirement::Must, "an instruction that was not declared is REFUSED at once", ok, format!("status {}, {} ms", status.as_str_name(), took.as_millis()));
            }
            Err(detail) => self.expect("C2", Requirement::Must, "an instruction that was not declared is REFUSED at once", false, detail),
        }
        // C3: an empty text.
        match self.complete(TRANSLATE, "  ", 5000, short).await {
            Ok((status, ..)) => self.expect("C3", Requirement::Must, "an empty text is REFUSED", status == CompleteStatus::Refused, format!("status {}", status.as_str_name())),
            Err(detail) => self.expect("C3", Requirement::Must, "an empty text is REFUSED", false, detail),
        }
        // C4: a deadline no model can meet must not hang. Refused, a deadline error and a very fast answer are all fine.
        let began = Instant::now();
        let outcome = self.complete(TRANSLATE, SAMPLE, 100, Duration::from_secs(2)).await;
        let hung = outcome.as_ref().is_err_and(|detail| detail.starts_with("no reply within"));
        self.expect("C4", Requirement::Should, "a request that cannot meet its deadline comes back instead of hanging", !hung, format!("no reply within {} ms", began.elapsed().as_millis()));
    }
}
