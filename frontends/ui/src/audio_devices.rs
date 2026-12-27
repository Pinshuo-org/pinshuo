//! The microphone row of the settings panel (decision 0083): the capture devices of this machine, read with `pactl` (PulseAudio or PipeWire).

use std::process::{Command, Stdio};

use pinshuo_config::settings::AUDIO_INPUT_DEFAULT;
use serde_json::{json, Value};

/// The row's key.
pub const KEY: &str = "audio_input";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// PulseAudio source name; what the setting stores.
    pub name: String,
    /// The name people know it by.
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Devices {
    pub list: Vec<Device>,
    /// Source name of the system default microphone; empty when unknown.
    pub default: String,
}

fn pactl(args: &[&str]) -> Option<String> {
    // The C.UTF-8 locale keeps the field names in English (they are translated otherwise) and device names intact.
    let out = Command::new("pactl").args(args).env("LC_ALL", "C.UTF-8").env_remove("LANGUAGE").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The capture devices now. Empty when `pactl` is missing or the sound server does not answer.
pub fn detect() -> Devices {
    Devices {
        list: pactl(&["list", "sources"]).map(|text| parse_sources(&text)).unwrap_or_default(),
        default: pactl(&["get-default-source"]).map(|text| text.trim().to_owned()).unwrap_or_default(),
    }
}

/// Sources from `pactl list sources`, without the monitors (they record what the speakers play, not a microphone).
/// Not `--format=json`: pactl 17 writes `(null)` there for any name with a non-ASCII character, such as "RØDE".
fn parse_sources(text: &str) -> Vec<Device> {
    let mut sources: Vec<(&str, &str)> = Vec::new();
    for line in text.lines() {
        // Fields of a source are indented by one tab; the properties below them by two.
        if let Some(name) = line.strip_prefix("\tName: ") {
            sources.push((name.trim(), ""));
        } else if let (Some(description), Some(source)) = (line.strip_prefix("\tDescription: "), sources.last_mut()) {
            source.1 = description.trim();
        }
    }
    sources
        .into_iter()
        .filter(|(name, _)| !name.is_empty() && !name.ends_with(".monitor") && !name.contains(char::is_whitespace))
        .map(|(name, description)| Device { name: name.to_owned(), description: if description.is_empty() { name } else { description }.to_owned() })
        .collect()
}

/// The row's value: the chosen device and the rows to pick from. "Follow the system" comes first; a chosen device that is not there is listed last, so the choice stays visible.
pub fn value(devices: &Devices, selected: &str) -> Value {
    let row = |value: &str, label: &str, note: &str| json!({ "value": value, "label": label, "note": note });
    let current = devices.list.iter().find(|d| d.name == devices.default).map(|d| format!("现在是：{}", d.description)).unwrap_or_default();
    let mut rows = vec![row(AUDIO_INPUT_DEFAULT, "跟随系统默认", &current)];
    rows.extend(devices.list.iter().map(|d| row(&d.name, &d.description, "")));
    if selected != AUDIO_INPUT_DEFAULT && !devices.list.iter().any(|d| d.name == selected) {
        rows.push(row(selected, selected, "现在没有找到这个设备，录音时用系统默认麦克风"));
    }
    json!({ "selected": selected, "devices": rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: &str = "Source #1\n\tState: IDLE\n\tName: alsa_output.speaker.monitor\n\tDescription: Monitor of Speaker\n\
        Source #2\n\tName: alsa_input.usb-mic\n\tDescription: RØDE VideoMic\n\tProperties:\n\t\tdevice.description = \"other\"\n\
        Source #3\n\tName: alsa_input.builtin\n\tDescription: \n";

    #[test]
    fn monitors_are_left_out() {
        let list = parse_sources(SOURCES);
        assert_eq!(list.iter().map(|d| (d.name.as_str(), d.description.as_str())).collect::<Vec<_>>(), [("alsa_input.usb-mic", "RØDE VideoMic"), ("alsa_input.builtin", "alsa_input.builtin")]);
        assert!(parse_sources("Failed to connect").is_empty());
    }

    #[test]
    fn a_missing_choice_stays_listed() {
        let devices = Devices { list: parse_sources(SOURCES), default: "alsa_input.usb-mic".into() };
        let value = value(&devices, "alsa_input.gone");
        let rows = value["devices"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["note"], "现在是：RØDE VideoMic");
        assert_eq!(rows[3]["value"], "alsa_input.gone");
        assert_eq!(super::value(&devices, "default")["devices"].as_array().unwrap().len(), 3);
    }
}
