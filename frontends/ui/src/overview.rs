//! 托盘显示的服务状态模型:把前端发来的 `ServiceOverview`(协议见 `protocol/ui/ui.proto`)整理成
//! 图标级别、悬停提示和菜单行。不依赖 Qt,有单元测试。
//!
//! 三种互相独立的"不在线":
//! - 前端不在线:辅助进程没有会话(前端没拉起它、已退出或崩溃)。辅助进程自己知道,此时它也不知道 Gateway 的情况。
//! - Gateway 不在线:前端连不上 Gateway(`GatewayLink::Unreachable`)。能力和后端数据此时一律当未知,不显示旧数据。
//! - 后端不在线:Gateway 在线,但某个引擎没连上或不可用,逐个后端列出。
//!
//! 隐私:状态里只有能力、后端标识和 Gateway 给的简短说明,没有识别文字或拼音内容。

use pinshuo_proto::client::{BackendResources, BackendStatus, BackendTraffic, ExportStatus, Capability, CapabilityStatus, HostLocation, HostingMode, ServiceState, StatusReason};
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

/// 一行状态属于哪一环:面板据此把它画在链路的什么位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Frontend,
    Gateway,
    Capability,
    Backend,
}

/// 面板里的一行状态。`text` 和 `level` 是整行文字和颜色(托盘提示、辅助技术、测试都读它们);
/// 其余是同一行拆开的结构,给面板画链路用,只增不改。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub text: String,
    pub level: Level,
    pub kind: Kind,
    /// 这一环的名字:"前端"、"Gateway"、"拼音"、"豆包"。
    pub name: String,
    /// 一个词的状态:"在线"、"降级"、"未运行"。
    pub state: String,
    /// 原因和说明,可能为空:"连不上:拒绝连接"。
    pub detail: String,
    /// 能力的标识("pinyin"、"speech"),或后端的标识。
    pub key: String,
    /// 后端的引擎色 `#rrggbb`,其他行为空。
    pub color: String,
    /// 后端声明的能力标识,面板据此把它挂在对应能力下面。
    pub caps: Vec<&'static str>,
    /// 后端的托管方式:"容器"、"进程"、"未知"(Gateway 没声明或太旧)。其他行为空。
    pub hosting: &'static str,
    /// 后端的位置:"本地"、"远程"、"未知"。其他行为空。
    pub location: &'static str,
    /// 后端自报的资源占用,已排成一行字:"CPU 12% · 内存 180 MiB / 512 MiB · 数据 8 MiB · 4 个进程"。
    /// 后端没声明(或还没有读数)时为空。只有后端行可能非空。内存、磁盘是后端容器里量得到的,不含镜像。
    pub usage: String,
    /// 同一份资源占用拆成数字,给面板画计量条用(`usage` 是它排成的一行字)。后端没报告任何一项时为空。
    pub meters: Option<Meters>,
    /// Gateway 量到的调用统计,排成一行字:"吞吐 1.2 次/秒 · 延迟 中位 18 ms / P95 40 ms · 超时 1 · 在途 2"。
    /// 后端还没被调用过时为空。只有后端行可能非空。这是 Gateway 自己量的(含排队),不是后端自报的。
    pub traffic: String,
    /// 决策事件导出的缓冲占用,排成一行字:"缓冲 123 / 5000 条 · 212 KiB / 16 MiB · 累计 480 条 · 丢弃 3 条 · 收集服务在线"。
    /// 只有 Gateway 行可能非空:Gateway 没开导出(或太旧)时为空。数字取自 Gateway 的状态,最多滞后几秒(决策 0049)。
    pub export: String,
}

/// 后端资源占用的结构化形式。读不到的项是 `None`,不是 0:面板按有没有值决定画不画那一行。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Meters {
    /// CPU 占用,以单个核为 100(两个核满载是 200)。
    pub cpu: Option<u32>,
    /// 当前内存占用(字节)。
    pub memory: Option<u64>,
    /// 内存上限(字节),0 表示没有上限。
    pub memory_limit: u64,
    /// 内存那一格的字:"180 MiB / 512 MiB",没有上限时是 "180 MiB";没有读数时为空。
    pub memory_text: String,
    /// 数据目录那一项的字:"8 MiB";没有读数时为空。
    pub disk_text: String,
    /// 进程和线程数,0 表示未知。
    pub pids: u32,
}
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

fn capability_key(value: i32) -> &'static str {
    match Capability::try_from(value) {
        Ok(Capability::Pinyin) => "pinyin",
        Ok(Capability::Speech) => "speech",
        _ => "unknown",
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

fn hosting_name(value: i32) -> &'static str {
    match HostingMode::try_from(value) {
        Ok(HostingMode::Container) => "容器",
        Ok(HostingMode::Process) => "进程",
        _ => "未知",
    }
}

fn location_name(value: i32) -> &'static str {
    match HostLocation::try_from(value) {
        Ok(HostLocation::Local) => "本地",
        Ok(HostLocation::Remote) => "远程",
        _ => "未知",
    }
}

/// 整行文字末尾的一段:"容器 · 本地";没声明的写成"托管方式未知"、"位置未知",不留含糊的"未知 · 未知"。
/// 字节数写成人看的样子:1 MiB 以下写 KiB,1 GiB 以上保留一位小数。
fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KIB * KIB * KIB {
        format!("{:.1} GiB", value / (KIB * KIB * KIB))
    } else if value >= KIB * KIB {
        format!("{:.0} MiB", value / (KIB * KIB))
    } else {
        format!("{:.0} KiB", value / KIB)
    }
}

/// 决策导出的缓冲占用排成一行字。丢弃数为 0 时不写;收集服务的三种情况各一句。
fn export_text(export: &ExportStatus) -> String {
    let mut parts = vec![
        format!("缓冲 {} / {} 条", export.buffered_events, export.capacity_events),
        format!("{} / {}", format_bytes(export.buffered_bytes), format_bytes(export.capacity_bytes)),
        format!("累计 {} 条", export.total_events),
    ];
    if export.dropped_total > 0 {
        parts.push(format!("丢弃 {} 条", export.dropped_total));
    }
    parts.push(
        match (export.collector_active, export.collector_seen) {
            (true, _) => "收集服务在线",
            (false, true) => "收集服务已离线",
            (false, false) => "还没有收集服务来取",
        }
        .to_string(),
    );
    parts.join(" · ")
}

/// 资源占用排成一行字。读不到的项不写,不写成 0。一项都没有就是空字符串。
fn usage_text(resources: &BackendResources) -> String {
    let mut parts = Vec::new();
    if resources.has_cpu {
        parts.push(format!("CPU {}%", resources.cpu_percent));
    }
    if resources.has_memory {
        parts.push(if resources.memory_limit_bytes > 0 {
            format!("内存 {} / {}", format_bytes(resources.memory_bytes), format_bytes(resources.memory_limit_bytes))
        } else {
            format!("内存 {}", format_bytes(resources.memory_bytes))
        });
    }
    if resources.has_disk {
        parts.push(format!("数据 {}", format_bytes(resources.disk_bytes)));
    }
    if resources.pids > 0 {
        parts.push(format!("{} 个进程", resources.pids));
    }
    parts.join(" · ")
}

/// 资源占用的结构化形式;一项都没有报告时是 `None`。
fn meters_of(resources: &BackendResources) -> Option<Meters> {
    let memory = resources.has_memory.then_some(resources.memory_bytes);
    let meters = Meters {
        cpu: resources.has_cpu.then_some(resources.cpu_percent),
        memory,
        memory_limit: resources.memory_limit_bytes,
        memory_text: match memory {
            Some(bytes) if resources.memory_limit_bytes > 0 => format!("{} / {}", format_bytes(bytes), format_bytes(resources.memory_limit_bytes)),
            Some(bytes) => format_bytes(bytes),
            None => String::new(),
        },
        disk_text: if resources.has_disk { format_bytes(resources.disk_bytes) } else { String::new() },
        pids: resources.pids,
    };
    let empty = meters.cpu.is_none() && meters.memory.is_none() && meters.disk_text.is_empty() && meters.pids == 0;
    (!empty).then_some(meters)
}

/// 调用统计排成一行字。吞吐总写;延迟只在有成功的调用时写;出错、超时、放弃、在途为 0 时不写。
/// 一次调用都没有的后端没有统计,返回空字符串(不写成 0)。窗口里没有调用但以前有过,写"吞吐 0 次/秒 · 累计 N 次"。
fn traffic_text(traffic: &BackendTraffic) -> String {
    let mut parts = vec![format!("吞吐 {} 次/秒", rate_text(traffic.requests_per_second_tenths))];
    if traffic.has_latency {
        parts.push(format!("延迟 中位 {} ms / P95 {} ms", traffic.latency_p50_ms, traffic.latency_p95_ms));
    }
    if traffic.has_per_key {
        parts.push(format!("每键 {} ms", tenths_text(traffic.per_key_micros / 100)));
    }
    if traffic.speech_segments > 0 {
        let mut speech = format!("语音 {} 段", traffic.speech_segments);
        if traffic.has_realtime_factor {
            speech.push_str(&format!(" · 实时率 {}×", milli_text(traffic.realtime_factor_milli)));
        }
        speech.push_str(&format!(" · 出字等待 {} ms", traffic.final_wait_p50_ms));
        parts.push(speech);
    }
    for (label, count) in [("出错", traffic.errors), ("超时", traffic.timeouts), ("放弃", traffic.abandoned), ("在途", traffic.in_flight)] {
        if count > 0 {
            parts.push(format!("{label} {count}"));
        }
    }
    if traffic.requests == 0 && traffic.total_requests > 0 {
        parts.push(format!("累计 {} 次", traffic.total_requests));
    }
    parts.join(" · ")
}

/// 十倍的整数写成一位小数,整数时不带小数点:12 → "1.2",30 → "3",0 → "0"。
fn rate_text(tenths: u32) -> String {
    tenths_text(tenths)
}

fn tenths_text(tenths: u32) -> String {
    if tenths % 10 == 0 {
        (tenths / 10).to_string()
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

/// 千倍的整数写成两位小数:350 → "0.35",1200 → "1.2",2000 → "2"。去掉末尾的 0。
fn milli_text(milli: u32) -> String {
    let text = format!("{}.{:02}", milli / 1000, (milli % 1000 + 5) / 10 % 100);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    text.to_string()
}

fn place_text(hosting: &str, location: &str) -> String {
    let hosting = if hosting == "未知" { "托管方式未知" } else { hosting };
    let location = if location == "未知" { "位置未知" } else { location };
    format!("{hosting} · {location}")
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
        (false, false) => format!("{reason}：{detail}"),
    }
}

fn with_why(head: String, why: String) -> String {
    if why.is_empty() {
        head
    } else {
        format!("{head}（{why}）")
    }
}

fn state_of(value: i32) -> ServiceState {
    ServiceState::try_from(value).unwrap_or(ServiceState::Unspecified)
}

fn capability_row(status: &CapabilityStatus) -> Row {
    let name = capability_name(status.capability);
    let (text, level, state, detail) = match state_of(status.state) {
        ServiceState::Available => (format!("{name}：可用"), Level::Ok, "可用", String::new()),
        ServiceState::Degraded => {
            let detail = why(status.reason, &status.detail);
            (with_why(format!("{name}：降级"), detail.clone()), Level::Warn, "降级", detail)
        }
        ServiceState::Unavailable => {
            let detail = why(status.reason, &status.detail);
            (with_why(format!("{name}：不可用"), detail.clone()), Level::Down, "不可用", detail)
        }
        ServiceState::Unspecified => (format!("{name}：未知"), Level::Unknown, "未知", String::new()),
    };
    Row { key: capability_key(status.capability).to_string(), ..node(Kind::Capability, level, name, state, detail, text) }
}

/// 后端是否在运行:连着,并且它自己没报不可用。
fn backend_running(backend: &BackendStatus) -> bool {
    backend.connected && state_of(backend.state) != ServiceState::Unavailable
}

fn backend_row(backend: &BackendStatus) -> Row {
    let id = if backend.backend_id.is_empty() { backend.engine_id.as_str() } else { backend.backend_id.as_str() };
    let (name, color) = engines::describe(id);
    let caps: Vec<&str> = backend.capabilities.iter().map(|c| capability_name(*c)).collect();
    let caps = if caps.is_empty() { String::new() } else { format!("（用于{}）", caps.join("、")) };
    let (text, level, state, detail) = if !backend.connected {
        let detail = why(backend.reason, &backend.detail);
        (with_why(format!("{name}：未运行"), detail.clone()), Level::Down, "未运行", detail)
    } else {
        let detail = why(backend.reason, &backend.detail);
        match state_of(backend.state) {
            ServiceState::Unavailable => (with_why(format!("{name}：不可用"), detail.clone()), Level::Down, "不可用", detail),
            ServiceState::Degraded => (with_why(format!("{name}：降级"), detail.clone()), Level::Warn, "降级", detail),
            _ => (format!("{name}：运行中{caps}"), Level::Ok, "运行中", String::new()),
        }
    };
    let keys = backend.capabilities.iter().map(|c| capability_key(*c)).filter(|k| *k != "unknown").collect();
    let (hosting, location) = (hosting_name(backend.hosting), location_name(backend.location));
    let usage = backend.resources.as_ref().map(usage_text).unwrap_or_default();
    let meters = backend.resources.as_ref().and_then(meters_of);
    let mut text = format!("{text} · {}", place_text(hosting, location));
    if !usage.is_empty() {
        text = format!("{text} · {usage}");
    }
    let traffic = backend.traffic.as_ref().map(traffic_text).unwrap_or_default();
    if !traffic.is_empty() {
        text = format!("{text} · {traffic}");
    }
    Row { key: id.to_string(), color: color.to_string(), caps: keys, hosting, location, usage, meters, traffic, ..node(Kind::Backend, level, name, state, detail, text) }
}

/// 一行状态的公共部分;能力和后端再补上自己的标识、颜色。
fn node(kind: Kind, level: Level, name: &str, state: &str, detail: String, text: String) -> Row {
    Row { text, level, kind, name: name.to_string(), state: state.to_string(), detail, key: String::new(), color: String::new(), caps: Vec::new(), hosting: "", location: "", usage: String::new(), meters: None, traffic: String::new(), export: String::new() }
}

/// 把辅助进程眼里的状态整理成托盘内容。
pub fn build(presence: &Presence) -> Model {
    let overview = match presence {
        Presence::NoFrontend => {
            return Model {
                level: Level::Unknown,
                tooltip: "拼说：前端未连接".to_string(),
                rows: vec![
                    node(Kind::Frontend, Level::Unknown, "前端", "未连接", "输入法没有运行，或还没有激活".to_string(), "前端：未连接（输入法没有运行，或还没有激活）".to_string()),
                    node(Kind::Gateway, Level::Unknown, "Gateway", "未知", String::new(), "Gateway：未知".to_string()),
                ],
            };
        }
        Presence::Frontend(overview) => overview,
    };
    let mut rows = vec![node(Kind::Frontend, Level::Ok, "前端", "已连接", String::new(), "前端：已连接".to_string())];
    match GatewayLink::try_from(overview.gateway).unwrap_or(GatewayLink::Unspecified) {
        GatewayLink::Unreachable => {
            let detail = clip(&overview.detail);
            let text = with_why("Gateway：连不上，正在重连".to_string(), detail.clone());
            let detail = if detail.is_empty() { "正在重连".to_string() } else { format!("正在重连：{detail}") };
            rows.push(node(Kind::Gateway, Level::Down, "Gateway", "连不上", detail, text));
            return Model { level: Level::Down, tooltip: "拼说：Gateway 连不上".to_string(), rows };
        }
        GatewayLink::Unspecified => {
            rows.push(node(Kind::Gateway, Level::Unknown, "Gateway", "检查中", String::new(), "Gateway：检查中".to_string()));
            return Model { level: Level::Unknown, tooltip: "拼说：正在检查 Gateway".to_string(), rows };
        }
        GatewayLink::Connected => {
            let export = overview.export.as_ref().map(export_text).unwrap_or_default();
            let text = if export.is_empty() { "Gateway：在线".to_string() } else { format!("Gateway：在线 · 决策导出 {export}") };
            rows.push(Row { export, ..node(Kind::Gateway, Level::Ok, "Gateway", "在线", String::new(), text) });
        }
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
            format!("拼说：{}不可用", down.join("、"))
        }
        _ if total > 0 && running < total => format!("拼说：{running}/{total} 个后端在运行"),
        Level::Warn => "拼说：部分降级".to_string(),
        Level::Unknown => "拼说：状态未知".to_string(),
        Level::Ok if total > 0 => format!("拼说：正常，{running} 个后端在运行"),
        Level::Ok => "拼说：正常".to_string(),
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
            hosting: HostingMode::Container as i32,
            location: HostLocation::Local as i32,
            resources: None,
            traffic: None,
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
            export: None,
        }
    }

    fn texts(model: &Model) -> Vec<&str> {
        model.rows.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn no_frontend_is_unknown_and_says_so() {
        let model = build(&Presence::NoFrontend);
        assert_eq!(model.level, Level::Unknown);
        assert_eq!(model.tooltip, "拼说：前端未连接");
        assert!(texts(&model)[0].contains("前端：未连接"));
        assert!(texts(&model)[1].contains("Gateway：未知"), "前端不在线时不知道 Gateway 的情况，不能说在线或不在线");
    }

    #[test]
    fn everything_running_is_ok_and_lists_gateway_capabilities_and_backends() {
        let model = build(&Presence::Frontend(healthy()));
        assert_eq!(model.level, Level::Ok);
        assert_eq!(model.tooltip, "拼说：正常，2 个后端在运行");
        assert_eq!(
            texts(&model),
            vec![
                "前端：已连接",
                "Gateway：在线",
                "拼音：可用",
                "语音：可用",
                "豆包：运行中（用于拼音、语音） · 容器 · 本地",
                "Fun-ASR：运行中（用于语音） · 容器 · 本地",
            ]
        );
    }

    #[test]
    fn export_occupancy_shows_on_the_gateway_row_only_when_the_gateway_reports_it() {
        let plain = build(&Presence::Frontend(healthy()));
        assert_eq!(plain.rows[1].export, "", "没开导出就没有这一项");

        let mut overview = healthy();
        overview.export = Some(ExportStatus {
            buffered_events: 123,
            capacity_events: 5000,
            buffered_bytes: 212 * 1024,
            capacity_bytes: 16 << 20,
            total_events: 480,
            dropped_total: 0,
            collector_seen: true,
            collector_active: true,
        });
        let model = build(&Presence::Frontend(overview.clone()));
        let gateway = &model.rows[1];
        assert_eq!(gateway.export, "缓冲 123 / 5000 条 · 212 KiB / 16 MiB · 累计 480 条 · 收集服务在线");
        assert_eq!(gateway.text, format!("Gateway：在线 · 决策导出 {}", gateway.export));
        assert_eq!(gateway.level, Level::Ok, "展示用,不影响整体状态");
        assert_eq!(model.level, Level::Ok);

        // 丢了数据、收集服务不在:都如实写出来。
        let export = overview.export.as_mut().unwrap();
        export.dropped_total = 3;
        export.collector_active = false;
        let text = build(&Presence::Frontend(overview.clone())).rows[1].export.clone();
        assert!(text.contains("丢弃 3 条") && text.ends_with("收集服务已离线"), "{text}");
        let export = overview.export.as_mut().unwrap();
        export.collector_seen = false;
        assert!(build(&Presence::Frontend(overview)).rows[1].export.ends_with("还没有收集服务来取"));
    }

    #[test]
    fn gateway_unreachable_hides_stale_data_and_is_down() {
        // 前端在重连时,协议规定 capabilities 和 backends 当未知:即使里面还带着旧数据也不能显示。
        let mut overview = healthy();
        overview.gateway = GatewayLink::Unreachable as i32;
        overview.detail = "连接被拒绝".into();
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Down);
        assert_eq!(model.tooltip, "拼说：Gateway 连不上");
        assert_eq!(texts(&model), vec!["前端：已连接", "Gateway：连不上，正在重连（连接被拒绝）"]);
    }

    #[test]
    fn link_not_tried_yet_is_unknown_not_down() {
        let model = build(&Presence::Frontend(ServiceOverview::default()));
        assert_eq!(model.level, Level::Unknown);
        assert_eq!(texts(&model)[1], "Gateway：检查中");
    }

    #[test]
    fn a_backend_that_is_not_running_is_listed_with_its_reason_and_warns() {
        let mut overview = healthy();
        overview.backends[1] = backend("funasr", &[Capability::Speech], false, ServiceState::Unavailable, StatusReason::Unreachable, "拒绝连接");
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Warn, "语音仍有别的后端可用，整体只是警告");
        assert_eq!(model.tooltip, "拼说：1/2 个后端在运行");
        assert!(texts(&model).contains(&"Fun-ASR：未运行（连不上：拒绝连接） · 容器 · 本地"), "{:?}", texts(&model));
        assert!(texts(&model).contains(&"语音：可用"));
    }

    #[test]
    fn an_unusable_capability_is_down_and_named_in_the_tooltip() {
        let mut overview = healthy();
        overview.capabilities[1] = cap(Capability::Speech, ServiceState::Unavailable, StatusReason::NotConfigured, "没有登记语音后端");
        overview.backends.truncate(0);
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Down);
        assert_eq!(model.tooltip, "拼说：语音不可用");
        assert!(texts(&model).contains(&"语音：不可用（未配置：没有登记语音后端）"));
    }

    #[test]
    fn a_degraded_capability_warns_with_its_reason() {
        let mut overview = healthy();
        overview.capabilities[1] = cap(Capability::Speech, ServiceState::Degraded, StatusReason::SlowResponse, "响应变慢");
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Warn);
        // 说明里已经带了原因文字时不重复。
        assert!(texts(&model).contains(&"语音：降级（响应变慢）"), "{:?}", texts(&model));
    }

    #[test]
    fn an_older_gateway_without_backend_data_still_shows_capabilities() {
        let mut overview = healthy();
        overview.backends.clear();
        let model = build(&Presence::Frontend(overview));
        assert_eq!(model.level, Level::Ok);
        assert_eq!(model.tooltip, "拼说：正常");
        assert_eq!(model.rows.len(), 4);
    }

    #[test]
    fn long_details_are_clipped_and_unknown_engines_keep_their_id() {
        let mut overview = healthy();
        overview.backends = vec![backend("mystery", &[Capability::Speech], false, ServiceState::Unavailable, StatusReason::Other, &"很长".repeat(60))];
        let model = build(&Presence::Frontend(overview));
        let line = model.rows.iter().find(|r| r.text.contains("mystery")).expect("不认识的引擎原样显示标识");
        assert!(line.text.chars().count() < 90, "说明被截断：{}", line.text);
        assert!(line.text.contains('…'));
    }

    #[test]
    fn json_carries_level_tooltip_and_rows_for_qml() {
        let json: serde_json::Value = serde_json::from_str(&build(&Presence::Frontend(healthy())).to_json()).unwrap();
        assert_eq!(json["level"], "ok");
        assert_eq!(json["rows"][1]["text"], "Gateway：在线");
        assert_eq!(json["rows"][1]["level"], "ok");
    }

    #[test]
    fn rows_carry_the_structure_the_panel_draws_the_chain_from() {
        let mut overview = healthy();
        overview.backends[1] = backend("funasr", &[Capability::Speech], false, ServiceState::Unavailable, StatusReason::Unreachable, "拒绝连接");
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        let rows = json["rows"].as_array().unwrap();
        let kinds: Vec<&str> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["frontend", "gateway", "capability", "capability", "backend", "backend"], "顺序固定：前端、Gateway、能力、后端");
        assert_eq!((rows[2]["key"].as_str(), rows[2]["name"].as_str(), rows[2]["state"].as_str()), (Some("pinyin"), Some("拼音"), Some("可用")));
        let doubao = &rows[4];
        assert_eq!((doubao["name"].as_str(), doubao["color"].as_str(), doubao["state"].as_str()), (Some("豆包"), Some(engines::describe("doubao").1), Some("运行中")));
        assert_eq!(doubao["caps"], serde_json::json!(["pinyin", "speech"]), "一个后端可以挂在不止一种能力下面");
        let funasr = &rows[5];
        assert_eq!((funasr["state"].as_str(), funasr["level"].as_str(), funasr["detail"].as_str()), (Some("未运行"), Some("down"), Some("连不上：拒绝连接")));
        assert_eq!(funasr["text"], "Fun-ASR：未运行（连不上：拒绝连接） · 容器 · 本地", "整行文字末尾带托管方式和位置，托盘提示和测试照读");
        assert_eq!((doubao["hosting"].as_str(), doubao["location"].as_str()), (Some("容器"), Some("本地")), "面板的胶囊读这两个字段");
        assert_eq!((rows[2]["hosting"].as_str(), rows[2]["location"].as_str()), (Some(""), Some("")), "只有后端行带托管方式和位置");
        assert_eq!(doubao["usage"], "", "后端没有报告资源占用就是空的，不写成 0");
    }

    #[test]
    fn backend_rows_carry_the_resource_usage_the_backend_reported() {
        const MIB: u64 = 1024 * 1024;
        let mut overview = healthy();
        overview.backends[0].resources = Some(BackendResources {
            has_cpu: true,
            cpu_percent: 12,
            has_memory: true,
            memory_bytes: 180 * MIB,
            memory_limit_bytes: 512 * MIB,
            pids: 4,
            has_disk: true,
            disk_bytes: 8 * MIB,
        });
        // 没有上限、没有 CPU 读数、磁盘未知:只写读得到的项。
        overview.backends[1].resources = Some(BackendResources { has_memory: true, memory_bytes: 3 * 1024 * MIB / 2, ..Default::default() });
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        let rows = json["rows"].as_array().unwrap();
        assert_eq!(rows[4]["usage"], "CPU 12% · 内存 180 MiB / 512 MiB · 数据 8 MiB · 4 个进程");
        assert_eq!(rows[5]["usage"], "内存 1.5 GiB");
        assert!(rows[4]["text"].as_str().unwrap().ends_with("容器 · 本地 · CPU 12% · 内存 180 MiB / 512 MiB · 数据 8 MiB · 4 个进程"), "整行文字末尾带资源占用，托盘提示照读");
        assert_eq!(rows[2]["usage"], "", "只有后端行带资源占用");
    }

    #[test]
    fn backend_rows_carry_the_call_traffic_the_gateway_measured() {
        let mut overview = healthy();
        overview.backends[1].traffic = Some(BackendTraffic {
            window_seconds: 30,
            requests: 36,
            requests_per_second_tenths: 12,
            timeouts: 1,
            has_latency: true,
            latency_p50_ms: 18,
            latency_p95_ms: 40,
            in_flight: 2,
            total_requests: 500,
            ..Default::default()
        });
        let json: serde_json::Value = serde_json::from_str(&build(&Presence::Frontend(overview)).to_json()).unwrap();
        let rows = &json["rows"];
        let row = rows.as_array().unwrap().iter().find(|row| row["traffic"] != "").expect("有统计的后端行");
        assert_eq!(row["traffic"], "吞吐 1.2 次/秒 · 延迟 中位 18 ms / P95 40 ms · 超时 1 · 在途 2");
        assert!(row["text"].as_str().unwrap().ends_with("吞吐 1.2 次/秒 · 延迟 中位 18 ms / P95 40 ms · 超时 1 · 在途 2"), "整行文字末尾带统计,托盘提示照读");
        assert_eq!(rows.as_array().unwrap().iter().filter(|row| row["traffic"] != "").count(), 1, "没统计的行是空的,不写成 0");
    }

    #[test]
    fn traffic_text_covers_idle_and_failed_only_windows() {
        assert_eq!(traffic_text(&BackendTraffic { requests_per_second_tenths: 30, requests: 90, has_latency: true, latency_p50_ms: 5, latency_p95_ms: 9, ..Default::default() }), "吞吐 3 次/秒 · 延迟 中位 5 ms / P95 9 ms");
        assert_eq!(
            traffic_text(&BackendTraffic {
                requests_per_second_tenths: 5,
                has_per_key: true,
                per_key_micros: 18_400,
                ..Default::default()
            }),
            "吞吐 0.5 次/秒 · 每键 18.4 ms"
        );
        assert_eq!(
            traffic_text(&BackendTraffic {
                speech_segments: 3,
                has_realtime_factor: true,
                realtime_factor_milli: 350,
                final_wait_p50_ms: 820,
                ..Default::default()
            }),
            "吞吐 0 次/秒 · 语音 3 段 · 实时率 0.35× · 出字等待 820 ms"
        );
        assert_eq!(
            traffic_text(&BackendTraffic { speech_segments: 1, final_wait_p50_ms: 400, ..Default::default() }),
            "吞吐 0 次/秒 · 语音 1 段 · 出字等待 400 ms",
            "音频时长为 0 时没有实时率,不写成 0"
        );
        assert_eq!((milli_text(2000), milli_text(1200), milli_text(350), milli_text(5)), ("2".into(), "1.2".into(), "0.35".into(), "0.01".into()));
        assert_eq!(traffic_text(&BackendTraffic { total_requests: 42, ..Default::default() }), "吞吐 0 次/秒 · 累计 42 次");
        assert_eq!(traffic_text(&BackendTraffic { requests: 4, requests_per_second_tenths: 1, timeouts: 3, errors: 1, abandoned: 2, ..Default::default() }), "吞吐 0.1 次/秒 · 出错 1 · 超时 3 · 放弃 2");
    }

    #[test]
    fn meters_keep_the_numbers_and_leave_unread_items_null() {
        const MIB: u64 = 1024 * 1024;
        let mut overview = healthy();
        overview.backends[0].resources = Some(BackendResources {
            has_cpu: true,
            cpu_percent: 230,
            has_memory: true,
            memory_bytes: 180 * MIB,
            memory_limit_bytes: 512 * MIB,
            pids: 4,
            has_disk: true,
            disk_bytes: 8 * MIB,
        });
        // 只有内存读数、没有上限:CPU 和数据是 null,不是 0。
        overview.backends[1].resources = Some(BackendResources { has_memory: true, memory_bytes: 3 * 1024 * MIB / 2, ..Default::default() });
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        let rows = json["rows"].as_array().unwrap();
        let full = &rows[4]["meters"];
        assert_eq!(full["cpu"], 230, "CPU 以单核为 100,多核可以超过 100");
        assert_eq!(full["memory"], 180 * MIB);
        assert_eq!(full["memory_limit"], 512 * MIB);
        assert_eq!(full["memory_text"], "180 MiB / 512 MiB");
        assert_eq!(full["disk_text"], "8 MiB");
        assert_eq!(full["pids"], 4);
        let partial = &rows[5]["meters"];
        assert!(partial["cpu"].is_null(), "没有读数的 CPU 是 null");
        assert_eq!(partial["memory_text"], "1.5 GiB", "没有上限就只写占用");
        assert_eq!(partial["memory_limit"], 0);
        assert_eq!(partial["disk_text"], "");
        assert!(rows[2]["meters"].is_null(), "非后端行没有计量");
    }

    #[test]
    fn a_backend_that_reported_nothing_has_no_meters() {
        let mut overview = healthy();
        overview.backends[0].resources = Some(BackendResources::default());
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        assert!(json["rows"][4]["meters"].is_null(), "空的资源消息和没有消息一样，面板不画计量");
        assert!(json["rows"][5]["meters"].is_null());
    }

    #[test]
    fn an_empty_resources_message_adds_nothing() {
        let mut overview = healthy();
        overview.backends[0].resources = Some(BackendResources::default());
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        assert_eq!(json["rows"][4]["usage"], "");
        assert!(json["rows"][4]["text"].as_str().unwrap().ends_with("容器 · 本地"));
    }

    #[test]
    fn backend_rows_say_how_they_are_hosted_and_where() {
        let mut overview = healthy();
        overview.backends[0].hosting = HostingMode::Process as i32;
        overview.backends[0].location = HostLocation::Remote as i32;
        // 没声明(或 Gateway 太旧、不带这两个字段):写"未知",不当成容器或本地。
        overview.backends[1].hosting = HostingMode::Unspecified as i32;
        overview.backends[1].location = HostLocation::Unspecified as i32;
        let model = build(&Presence::Frontend(overview));
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        let rows = json["rows"].as_array().unwrap();
        assert_eq!((rows[4]["hosting"].as_str(), rows[4]["location"].as_str()), (Some("进程"), Some("远程")));
        assert_eq!(rows[4]["text"], "豆包：运行中（用于拼音、语音） · 进程 · 远程");
        assert_eq!((rows[5]["hosting"].as_str(), rows[5]["location"].as_str()), (Some("未知"), Some("未知")));
        assert_eq!(rows[5]["text"], "Fun-ASR：运行中（用于语音） · 托管方式未知 · 位置未知");
        // 状态不受影响:托管方式和位置只是标注。
        assert_eq!(model.level, Level::Ok);
    }

    #[test]
    fn gateway_and_frontend_rows_have_a_name_a_state_and_the_reconnect_note() {
        let mut overview = healthy();
        overview.gateway = GatewayLink::Unreachable as i32;
        overview.detail = "连接被拒绝".into();
        let model = build(&Presence::Frontend(overview));
        let gateway = &model.rows[1];
        assert_eq!((gateway.kind, gateway.name.as_str(), gateway.state.as_str()), (Kind::Gateway, "Gateway", "连不上"));
        assert_eq!(gateway.detail, "正在重连：连接被拒绝");

        let idle = build(&Presence::NoFrontend);
        assert_eq!((idle.rows[0].kind, idle.rows[0].state.as_str()), (Kind::Frontend, "未连接"));
        assert_eq!(idle.rows[1].state, "未知");
    }
}
