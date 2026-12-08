//! 托盘显示的服务状态模型:把前端发来的 `ServiceOverview`(协议见 `protocol/ui/ui.proto`)整理成
//! 图标级别、悬停提示和菜单行。不依赖 Qt,有单元测试。
//!
//! 三种互相独立的"不在线":
//! - 前端不在线:辅助进程没有会话(前端没拉起它、已退出或崩溃)。辅助进程自己知道,此时它也不知道 Gateway 的情况。
//! - Gateway 不在线:前端连不上 Gateway(`GatewayLink::Unreachable`)。能力和后端数据此时一律当未知,不显示旧数据。
//! - 后端不在线:Gateway 在线,但某个引擎没连上或不可用,逐个后端列出。
//!
//! 隐私:状态里只有能力、后端标识和 Gateway 给的简短说明,没有识别文字或拼音内容。

use pinshuo_proto::client::{BackendStatus, Capability, CapabilityStatus, ServiceState, StatusReason};
use pinshuo_proto::ui::{GatewayLink, ServiceOverview};
use serde::Serialize;

use crate::engines;

/// 状态级别,决定托盘图标和菜单项图标的颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// 不知道(前端不在线、还没检查过)。
    Unknown,
    /// 一切正常。
    Ok,
    /// 能用,但有降级或有后端没运行。
    Warn,
    /// 不可用:Gateway 连不上,或某种能力不可用。
    Down,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Unknown => "unknown",
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Down => "down",
        }
    }
}

/// 辅助进程眼里的前端。
#[derive(Clone, Debug, PartialEq)]
pub enum Presence {
    /// 没有前端的会话。
    NoFrontend,
    /// 前端连着。里面是它最近一次发来的状态;还没发过时是默认值(`gateway` 为 UNSPECIFIED)。
    Frontend(ServiceOverview),
}

/// 菜单里的一行状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub text: String,
    pub level: Level,
}

/// 托盘要显示的全部内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Model {
    pub level: Level,
    pub tooltip: String,
    pub rows: Vec<Row>,
}

impl Model {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// 说明文字的长度上限(字符数)。Gateway 的 detail 是它自己写的简短说明,这里再兜一层,免得撑宽菜单。
const DETAIL_LIMIT: usize = 48;

fn capability_name(value: i32) -> &'static str {
    match Capability::try_from(value) {
        Ok(Capability::Pinyin) => "拼音",
        Ok(Capability::Speech) => "语音",
        _ => "未知能力",
    }
}

fn reason_text(reason: i32) -> &'static str {
    match StatusReason::try_from(reason) {
        Ok(StatusReason::Starting) => "启动中",
        Ok(StatusReason::Restarting) => "重启中",
        Ok(StatusReason::Failed) => "失败",
        Ok(StatusReason::DependencyMissing) => "缺少依赖",
        Ok(StatusReason::SlowResponse) => "响应变慢",
        Ok(StatusReason::Unreachable) => "连不上",
        Ok(StatusReason::NotConfigured) => "未配置",
        Ok(StatusReason::Other) => "其他原因",
        _ => "",
    }
}

fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= DETAIL_LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(DETAIL_LIMIT - 1).collect();
    format!("{head}…")
}

/// 原因和说明合成一小段:"响应变慢"、"连不上:拒绝连接"。两者都没有时是空串。
fn why(reason: i32, detail: &str) -> String {
    let reason = reason_text(reason);
    let detail = clip(detail);
    match (reason.is_empty(), detail.is_empty()) {
        (true, true) => String::new(),
        (false, true) => reason.to_string(),
        (true, false) => detail,
        (false, false) if detail.contains(reason) => detail,
        (false, false) => format!("{reason}:{detail}"),
    }
}

fn with_why(head: String, why: String) -> String {
    if why.is_empty() {
        head
    } else {
        format!("{head}({why})")
    }
}

fn state_of(value: i32) -> ServiceState {
    ServiceState::try_from(value).unwrap_or(ServiceState::Unspecified)
}

fn capability_row(status: &CapabilityStatus) -> Row {
    let name = capability_name(status.capability);
    let (text, level) = match state_of(status.state) {
        ServiceState::Available => (format!("{name}:可用"), Level::Ok),
        ServiceState::Degraded => (with_why(format!("{name}:降级"), why(status.reason, &status.detail)), Level::Warn),
        ServiceState::Unavailable => (with_why(format!("{name}:不可用"), why(status.reason, &status.detail)), Level::Down),
        ServiceState::Unspecified => (format!("{name}:未知"), Level::Unknown),
    };
    Row { text, level }
}

/// 后端是否在运行:连着,并且它自己没报不可用。
fn backend_running(backend: &BackendStatus) -> bool {
    backend.connected && state_of(backend.state) != ServiceState::Unavailable
}

fn backend_row(backend: &BackendStatus) -> Row {
    let id = if backend.backend_id.is_empty() { backend.engine_id.as_str() } else { backend.backend_id.as_str() };
    let (name, _) = engines::describe(id);
    let caps: Vec<&str> = backend.capabilities.iter().map(|c| capability_name(*c)).collect();
    let caps = if caps.is_empty() { String::new() } else { format!("(用于{})", caps.join("、")) };
    let (text, level) = if !backend.connected {
        (with_why(format!("{name}:未运行"), why(backend.reason, &backend.detail)), Level::Down)
    } else {
        match state_of(backend.state) {
            ServiceState::Unavailable => (with_why(format!("{name}:不可用"), why(backend.reason, &backend.detail)), Level::Down),
            ServiceState::Degraded => (with_why(format!("{name}:降级"), why(backend.reason, &backend.detail)), Level::Warn),
            _ => (format!("{name}:运行中{caps}"), Level::Ok),
        }
    };
    Row { text, level }
}

fn row(level: Level, text: impl Into<String>) -> Row {
    Row { text: text.into(), level }
}

/// 把辅助进程眼里的状态整理成托盘内容。
pub fn build(presence: &Presence) -> Model {
    let overview = match presence {
        Presence::NoFrontend => {
            return Model {
                level: Level::Unknown,
                tooltip: "拼说:前端未连接".to_string(),
                rows: vec![row(Level::Unknown, "前端:未连接(输入法没有运行,或还没有激活)"), row(Level::Unknown, "Gateway:未知")],
            };
        }
        Presence::Frontend(overview) => overview,
    };
    let mut rows = vec![row(Level::Ok, "前端:已连接")];
    match GatewayLink::try_from(overview.gateway).unwrap_or(GatewayLink::Unspecified) {
        GatewayLink::Unreachable => {
            rows.push(row(Level::Down, with_why("Gateway:连不上,正在重连".to_string(), clip(&overview.detail))));
            return Model { level: Level::Down, tooltip: "拼说:Gateway 连不上".to_string(), rows };
        }
        GatewayLink::Unspecified => {
            rows.push(row(Level::Unknown, "Gateway:检查中"));
            return Model { level: Level::Unknown, tooltip: "拼说:正在检查 Gateway".to_string(), rows };
        }
        GatewayLink::Connected => rows.push(row(Level::Ok, "Gateway:在线")),
    }

    let capabilities: Vec<Row> = overview.capabilities.iter().map(capability_row).collect();
    let backends: Vec<Row> = overview.backends.iter().map(backend_row).collect();
    let running = overview.backends.iter().filter(|b| backend_running(b)).count();
    let total = overview.backends.len();

    // 某种能力不可用才是 Down;降级、后端没运行只是 Warn(别的后端可能还在顶着)。
    let capability_down = capabilities.iter().any(|r| r.level == Level::Down);
    let any_trouble = capabilities.iter().chain(backends.iter()).any(|r| matches!(r.level, Level::Warn | Level::Down));
    let level = if capabilities.is_empty() && backends.is_empty() {
        Level::Unknown
    } else if capability_down {
        Level::Down
    } else if any_trouble {
        Level::Warn
    } else {
        Level::Ok
    };

    let tooltip = match level {
        Level::Down => {
            let down: Vec<&str> = overview
                .capabilities
                .iter()
                .filter(|c| state_of(c.state) == ServiceState::Unavailable)
                .map(|c| capability_name(c.capability))
                .collect();
            format!("拼说:{}不可用", down.join("、"))
        }
        _ if total > 0 && running < total => format!("拼说:{running}/{total} 个后端在运行"),
        Level::Warn => "拼说:部分降级".to_string(),
        Level::Unknown => "拼说:状态未知".to_string(),
        Level::Ok if total > 0 => format!("拼说:正常,{running} 个后端在运行"),
        Level::Ok => "拼说:正常".to_string(),
    };

    if !capabilities.is_empty() {
        rows.extend(capabilities);
    }
    if !backends.is_empty() {
        rows.extend(backends);
    }
    Model { level, tooltip, rows }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(capability: Capability, state: ServiceState, reason: StatusReason, detail: &str) -> CapabilityStatus {
        CapabilityStatus {
            capability: capability as i32,
            state: state as i32,
            reason: reason as i32,
            detail: detail.into(),
            usable: state != ServiceState::Unavailable,
        }
    }

    fn backend(id: &str, caps: &[Capability], connected: bool, state: ServiceState, reason: StatusReason, detail: &str) -> BackendStatus {
        BackendStatus {
            backend_id: id.into(),
            engine_id: id.into(),
            capabilities: caps.iter().map(|c| *c as i32).collect(),
            connected,
            state: state as i32,
            reason: reason as i32,
            detail: detail.into(),
        }
    }

    fn healthy() -> ServiceOverview {
        ServiceOverview {
            gateway: GatewayLink::Connected as i32,
            capabilities: vec![
                cap(Capability::Pinyin, ServiceState::Available, StatusReason::None, ""),
                cap(Capability::Speech, ServiceState::Available, StatusReason::None, ""),
            ],
            backends: vec![
                backend("doubao", &[Capability::Pinyin, Capability::Speech], true, ServiceState::Available, StatusReason::None, ""),
                backend("funasr", &[Capability::Speech], true, ServiceState::Available, StatusReason::None, ""),
            ],
            detail: String::new(),
        }
    }

    fn texts(model: &Model) -> Vec<&str> {
        model.rows.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn no_frontend_is_unknown_and_says_so() {
        let model = build(&Presence::NoFrontend);
        assert_eq!(model.level, Level::Unknown);
        assert_eq!(model.tooltip, "拼说:前端未连接");
        assert!(texts(&model)[0].contains("前端:未连接"));
        assert!(texts(&model)[1].contains("Gateway:未知"), "前端不在线时不知道 Gateway 的情况,不能说在线或不在线");
    }

    #[test]
    fn everything_running_is_ok_and_lists_gateway_capabilities_and_backends() {
        let model = build(&Presence::Frontend(healthy()));
        assert_eq!(model.level, Level::Ok);
        assert_eq!(model.tooltip, "拼说:正常,2 个后端在运行");
        assert_eq!(
            texts(&model),
            vec![
                "前端:已连接",
                "Gateway:在线",
                "拼音:可用",
                "语音:可用",
                "豆包:运行中(用于拼音、语音)",
                "Fun-ASR:运行中(用于语音)",
            ]
        );
    }

    #[test]
    fn gateway_unreachable_hides_stale_data_and_is_down() {
        // 前端在重连时,协议规定 capabilities 和 backends 当未知:即使里面还带着旧数据也不能显示。
        let mut overview = healthy();
        overview.gateway = GatewayLink::Unreachable as i32;
        overview.detail = "连接被拒绝".into();
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Down);
        assert_eq!(model.tooltip, "拼说:Gateway 连不上");
        assert_eq!(texts(&model), vec!["前端:已连接", "Gateway:连不上,正在重连(连接被拒绝)"]);
    }

    #[test]
    fn link_not_tried_yet_is_unknown_not_down() {
        let model = build(&Presence::Frontend(ServiceOverview::default()));
        assert_eq!(model.level, Level::Unknown);
        assert_eq!(texts(&model)[1], "Gateway:检查中");
    }

    #[test]
    fn a_backend_that_is_not_running_is_listed_with_its_reason_and_warns() {
        let mut overview = healthy();
        overview.backends[1] = backend("funasr", &[Capability::Speech], false, ServiceState::Unavailable, StatusReason::Unreachable, "拒绝连接");
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Warn, "语音仍有别的后端可用,整体只是警告");
        assert_eq!(model.tooltip, "拼说:1/2 个后端在运行");
        assert!(texts(&model).contains(&"Fun-ASR:未运行(连不上:拒绝连接)"), "{:?}", texts(&model));
        assert!(texts(&model).contains(&"语音:可用"));
    }

    #[test]
    fn an_unusable_capability_is_down_and_named_in_the_tooltip() {
        let mut overview = healthy();
        overview.capabilities[1] = cap(Capability::Speech, ServiceState::Unavailable, StatusReason::NotConfigured, "没有登记语音后端");
        overview.backends.truncate(0);
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Down);
        assert_eq!(model.tooltip, "拼说:语音不可用");
        assert!(texts(&model).contains(&"语音:不可用(未配置:没有登记语音后端)"));
    }

    #[test]
    fn a_degraded_capability_warns_with_its_reason() {
        let mut overview = healthy();
        overview.capabilities[1] = cap(Capability::Speech, ServiceState::Degraded, StatusReason::SlowResponse, "响应变慢");
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Warn);
        // 说明里已经带了原因文字时不重复。
        assert!(texts(&model).contains(&"语音:降级(响应变慢)"), "{:?}", texts(&model));
    }

    #[test]
    fn an_older_gateway_without_backend_data_still_shows_capabilities() {
        let mut overview = healthy();
        overview.backends.clear();
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Ok);
        assert_eq!(model.tooltip, "拼说:正常");
        assert_eq!(model.rows.len(), 4);
    }

    #[test]
    fn long_details_are_clipped_and_unknown_engines_keep_their_id() {
        let mut overview = healthy();
        overview.backends = vec![backend("mystery", &[Capability::Speech], false, ServiceState::Unavailable, StatusReason::Other, &"很长".repeat(60))];
        let model = build(&Presence::Frontend(overview));
        let line = model.rows.iter().find(|r| r.text.contains("mystery")).expect("不认识的引擎原样显示标识");
        assert!(line.text.chars().count() < 90, "说明被截断:{}", line.text);
        assert!(line.text.contains('…'));
    }

    #[test]
    fn json_carries_level_tooltip_and_rows_for_qml() {
        let json: serde_json::Value = serde_json::from_str(&build(&Presence::Frontend(healthy())).to_json()).unwrap();
        assert_eq!(json["level"], "ok");
        assert_eq!(json["rows"][1]["text"], "Gateway:在线");
        assert_eq!(json["rows"][1]["level"], "ok");
    }
}
