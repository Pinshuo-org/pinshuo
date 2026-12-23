//! The settings panel's deployment row (decision 0076, Linux only): whether the Gateway and the Wanxiang backend run in containers or as systemd user
//! services, and a button that switches to the other mode. Pure logic, no Qt: what the row shows (its JSON for QML) and the command the button runs.
//!
//! The switch is `pinshuo-install install --mode <other> --with-ui`, run in a terminal window the button opens, not inside the panel: it installs
//! packages with sudo (the password prompt needs a terminal), takes minutes, and stops input while the services restart. `--with-ui` keeps
//! `pinshuo-ui` (this panel) installed; the script never removes packages, so a voice package already installed stays.
//!
//! Only an install made with `deploy/pinshuo-install.sh` can switch: its copy in `~/.local/bin/pinshuo-install` (`PINSHUO_BIN_DIR`) and its config
//! `~/.config/pinshuo-install/config`, whose `MODE=` line is the current mode (no line, or no file: `container`, the script's default). A machine
//! that runs the services some other way (`deploy/pinshuo.sh` from the source tree, containers started by hand) is shown as such and offers no switch.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// The row's key: its value is the JSON of [`State::json`].
pub const KEY: &str = "deployment";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Container,
    Host,
}

impl Mode {
    /// The word the install script takes after `--mode` and writes after `MODE=`.
    pub fn word(self) -> &'static str {
        match self {
            Mode::Container => "container",
            Mode::Host => "host",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Container => "容器",
            Mode::Host => "宿主机服务",
        }
    }

    pub fn other(self) -> Mode {
        match self {
            Mode::Container => Mode::Host,
            Mode::Host => Mode::Container,
        }
    }

    pub fn parse(word: &str) -> Option<Mode> {
        match word {
            "container" => Some(Mode::Container),
            "host" => Some(Mode::Host),
            _ => None,
        }
    }
}

/// Where the install script keeps its copy and its config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub installer: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    /// The script's own rule: `PINSHUO_BIN_DIR` or `~/.local/bin`, and `$XDG_CONFIG_HOME` or `~/.config`. `None` without a home directory.
    pub fn resolve(home: Option<&Path>, config_home: Option<&Path>, bin_dir: Option<&Path>) -> Option<Paths> {
        let home = home.filter(|h| !h.as_os_str().is_empty());
        let nonempty = |p: Option<&Path>| p.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
        let bin = nonempty(bin_dir).or_else(|| home.map(|h| h.join(".local/bin")))?;
        let config = nonempty(config_home).or_else(|| home.map(|h| h.join(".config")))?;
        Some(Paths { installer: bin.join("pinshuo-install"), config: config.join("pinshuo-install/config") })
    }

    /// From the process environment.
    pub fn from_env() -> Option<Paths> {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        Paths::resolve(var("HOME").as_deref(), var("XDG_CONFIG_HOME").as_deref(), var("PINSHUO_BIN_DIR").as_deref())
    }
}

/// The mode the config records, read as the script reads it: each line split at the first `=`, the last `MODE` line wins. `None` without one
/// (the script then uses `container`); an unknown word is returned as an error, since the script refuses to run with it.
pub fn saved_mode(config: &str) -> Result<Option<Mode>, String> {
    let mut found = None;
    for line in config.lines() {
        if let Some(word) = line.strip_prefix("MODE=") {
            found = Some(word);
        }
    }
    match found {
        None | Some("") => Ok(None),
        Some(word) => Mode::parse(word).map(Some).ok_or_else(|| word.to_owned()),
    }
}

/// What the row shows, read afresh each time the panel opens (`read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The installer's copy, when it is there and executable.
    pub installer: Option<PathBuf>,
    /// The mode in effect: the saved one, or `container` when nothing is saved.
    pub mode: Mode,
    /// Whether the config names the mode (false: the script's default applies).
    pub saved: bool,
    /// The config's `MODE=` word when the script would refuse it.
    pub bad_word: Option<String>,
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Reads the installer's state. Without paths (no home directory) nothing can switch.
pub fn read(paths: Option<&Paths>) -> State {
    let Some(paths) = paths else { return State { installer: None, mode: Mode::Container, saved: false, bad_word: None } };
    let installer = executable(&paths.installer).then(|| paths.installer.clone());
    let text = std::fs::read_to_string(&paths.config).unwrap_or_default();
    let (mode, saved, bad_word) = match saved_mode(&text) {
        Ok(Some(mode)) => (mode, true, None),
        Ok(None) => (Mode::Container, false, None),
        Err(word) => (Mode::Container, false, Some(word)),
    };
    State { installer, mode, saved, bad_word }
}

/// The install script's arguments that switch to `target`.
pub fn switch_args(target: Mode) -> [&'static str; 4] {
    ["install", "--mode", target.word(), "--with-ui"]
}

/// The command as the row shows it (with `~` for the home directory), for someone who wants to run it themselves.
pub fn command_text(installer: &str, target: Mode) -> String {
    format!("{installer} {}", switch_args(target).join(" "))
}

/// The shell text the terminal runs: the install script with its arguments (`"$@"`), then the outcome, then a wait so the window stays open to be read.
const WRAPPER: &str = r#""$@"; s=$?; echo; if [ "$s" -eq 0 ]; then echo "切换完成。输入法连不上时，注销后重新登录一次。"; else echo "切换没有完成（退出码 $s），出错的地方在上面。"; fi; printf '按回车关闭这个窗口 '; read -r _"#;

/// Terminals tried in order, with the arguments that come before the command. `xdg-terminal-exec` first (it opens the terminal the user picked);
/// the desktop's own terminal is moved to the front by `terminal_argv`.
const TERMINALS: [(&str, &[&str]); 12] = [
    ("xdg-terminal-exec", &[]),
    ("konsole", &["-e"]),
    ("ptyxis", &["--new-window", "--"]),
    ("kgx", &["--"]),
    ("gnome-terminal", &["--"]),
    ("xfce4-terminal", &["-x"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("foot", &[]),
    ("wezterm", &["start", "--"]),
    ("x-terminal-emulator", &["-e"]),
    ("xterm", &["-e"]),
];

/// The terminals in the order to try them for a desktop (`XDG_CURRENT_DESKTOP`): KDE's Konsole or GNOME's terminals right after `xdg-terminal-exec`.
fn terminal_order(desktop: &str) -> Vec<(&'static str, &'static [&'static str])> {
    let desktop = desktop.to_ascii_uppercase();
    let first: &[&str] = if desktop.contains("KDE") {
        &["konsole"]
    } else if desktop.contains("GNOME") {
        &["ptyxis", "kgx", "gnome-terminal"]
    } else if desktop.contains("XFCE") {
        &["xfce4-terminal"]
    } else {
        &[]
    };
    let names = std::iter::once("xdg-terminal-exec").chain(first.iter().copied()).chain(TERMINALS.iter().map(|(name, _)| *name));
    let mut list: Vec<(&'static str, &'static [&'static str])> = Vec::new();
    for name in names {
        if let Some(t) = TERMINALS.iter().copied().find(|(n, _)| *n == name).filter(|(n, _)| !list.iter().any(|(m, _)| m == n)) {
            list.push(t);
        }
    }
    list
}

/// The full command line that opens a terminal running the switch, and the terminal's name; `None` when no known terminal is installed.
/// `find` looks a program up on `PATH`.
pub fn terminal_argv(installer: &Path, target: Mode, desktop: &str, find: impl Fn(&str) -> Option<PathBuf>) -> Option<(Vec<String>, &'static str)> {
    let (name, prefix, program) = terminal_order(desktop).into_iter().find_map(|(name, prefix)| find(name).map(|p| (name, prefix, p)))?;
    let mut argv = vec![program.to_string_lossy().into_owned()];
    argv.extend(prefix.iter().map(|s| s.to_string()));
    argv.extend(["bash".to_owned(), "-c".to_owned(), WRAPPER.to_owned(), "pinshuo-switch".to_owned(), installer.to_string_lossy().into_owned()]);
    argv.extend(switch_args(target).iter().map(|s| s.to_string()));
    Some((argv, name))
}

/// Looks a program up on `PATH` (an executable file).
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| executable(p))
}

impl State {
    /// The row's JSON. `display` turns a path into the text shown (`~` for the home directory); `launched` is the mode a terminal was opened for
    /// in this panel session (the row then says the switch is running there).
    pub fn json(&self, display: impl Fn(&Path) -> String, paths: Option<&Paths>, launched: Option<Mode>) -> Value {
        let target = self.mode.other();
        let installer = self.installer.as_deref().map(&display);
        let expected = paths.map(|p| display(&p.installer)).unwrap_or_else(|| "~/.local/bin/pinshuo-install".into());
        let reason = if self.installer.is_some() {
            String::new()
        } else {
            format!("没有找到 {expected}：这台电脑上的服务不是用一键安装脚本 pinshuo-install.sh 装的（比如用源码里的 deploy/pinshuo.sh 运行），这里不能切换。")
        };
        let mode_note = match (&self.bad_word, self.saved) {
            (Some(word), _) => format!("配置里的 MODE={word} 不是 container 或 host，安装脚本会拒绝运行；按回默认的容器显示"),
            (None, true) => String::new(),
            (None, false) => "配置里没有记录，按安装脚本的默认值".into(),
        };
        json!({
            "available": self.installer.is_some(),
            "reason": reason,
            "mode": self.mode.word(),
            "modeLabel": self.mode.label(),
            "modeNote": mode_note,
            "target": target.word(),
            "targetLabel": target.label(),
            "command": command_text(installer.as_deref().unwrap_or(&expected), target),
            "config": paths.map(|p| display(&p.config)).unwrap_or_default(),
            "launched": launched.map(Mode::word).unwrap_or(""),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saved_mode_reads_like_the_script() {
        assert_eq!(saved_mode(""), Ok(None));
        assert_eq!(saved_mode("# comment\nVERSION=1.0\nMODE=\n"), Ok(None));
        assert_eq!(saved_mode("MODE=host\n"), Ok(Some(Mode::Host)));
        assert_eq!(saved_mode("MODE=host\nMODE=container\n"), Ok(Some(Mode::Container)), "the last line wins, as with read in a loop");
        assert_eq!(saved_mode("XMODE=host\n MODE=host\n"), Ok(None), "only a line that starts with MODE= is the key");
        assert_eq!(saved_mode("MODE=Host\n"), Err("Host".to_owned()));
    }

    #[test]
    fn paths_follow_the_script() {
        let p = Paths::resolve(Some(Path::new("/home/u")), None, None).unwrap();
        assert_eq!(p.installer, PathBuf::from("/home/u/.local/bin/pinshuo-install"));
        assert_eq!(p.config, PathBuf::from("/home/u/.config/pinshuo-install/config"));
        let p = Paths::resolve(Some(Path::new("/home/u")), Some(Path::new("/x/cfg")), Some(Path::new("/x/bin"))).unwrap();
        assert_eq!(p.installer, PathBuf::from("/x/bin/pinshuo-install"));
        assert_eq!(p.config, PathBuf::from("/x/cfg/pinshuo-install/config"));
        let p = Paths::resolve(Some(Path::new("/home/u")), Some(Path::new("")), Some(Path::new(""))).unwrap();
        assert_eq!(p.installer, PathBuf::from("/home/u/.local/bin/pinshuo-install"), "an empty variable counts as unset");
        assert_eq!(Paths::resolve(None, None, None), None);
    }

    fn fixture(mode_line: Option<&str>, installer: bool) -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(Some(dir.path()), None, None).unwrap();
        if let Some(line) = mode_line {
            std::fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
            std::fs::write(&paths.config, format!("VERSION=1.2.3\n{line}\n")).unwrap();
        }
        if installer {
            std::fs::create_dir_all(paths.installer.parent().unwrap()).unwrap();
            std::fs::write(&paths.installer, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&paths.installer, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (dir, paths)
    }

    fn show(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn no_installer_offers_no_switch() {
        let (_dir, paths) = fixture(None, false);
        let state = read(Some(&paths));
        assert_eq!(state, State { installer: None, mode: Mode::Container, saved: false, bad_word: None });
        let v = state.json(show, Some(&paths), None);
        assert_eq!(v["available"], false);
        assert!(v["reason"].as_str().unwrap().contains("deploy/pinshuo.sh"));
        assert!(v["reason"].as_str().unwrap().contains(&show(&paths.installer)));
        assert_eq!(read(None).installer, None);
    }

    #[test]
    fn a_file_that_is_not_executable_is_not_the_installer() {
        let (_dir, paths) = fixture(Some("MODE=host"), true);
        std::fs::set_permissions(&paths.installer, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read(Some(&paths)).installer, None);
    }

    #[test]
    fn container_install_offers_host() {
        let (_dir, paths) = fixture(Some("MODE=container"), true);
        let state = read(Some(&paths));
        assert_eq!(state.mode, Mode::Container);
        assert!(state.saved);
        let v = state.json(show, Some(&paths), None);
        assert_eq!(v["available"], true);
        assert_eq!(v["reason"], "");
        assert_eq!(v["mode"], "container");
        assert_eq!(v["target"], "host");
        assert_eq!(v["targetLabel"], "宿主机服务");
        assert_eq!(v["modeNote"], "");
        assert_eq!(v["command"], format!("{} install --mode host --with-ui", show(&paths.installer)));
        assert_eq!(v["launched"], "");
    }

    #[test]
    fn host_install_offers_container_and_unsaved_means_container() {
        let (_dir, paths) = fixture(Some("MODE=host"), true);
        let v = read(Some(&paths)).json(show, Some(&paths), Some(Mode::Container));
        assert_eq!(v["mode"], "host");
        assert_eq!(v["target"], "container");
        assert_eq!(v["launched"], "container");

        let (_dir, paths) = fixture(None, true);
        let v = read(Some(&paths)).json(show, Some(&paths), None);
        assert_eq!(v["mode"], "container");
        assert_eq!(v["modeNote"], "配置里没有记录，按安装脚本的默认值");

        let (_dir, paths) = fixture(Some("MODE=podman"), true);
        let v = read(Some(&paths)).json(show, Some(&paths), None);
        assert_eq!(v["mode"], "container");
        assert!(v["modeNote"].as_str().unwrap().contains("MODE=podman"));
    }

    fn only(names: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |name| names.contains(&name).then(|| PathBuf::from(format!("/usr/bin/{name}")))
    }

    #[test]
    fn terminal_runs_the_installer_with_its_arguments() {
        let installer = Path::new("/home/u/.local/bin/pinshuo-install");
        let (argv, name) = terminal_argv(installer, Mode::Host, "KDE", only(&["konsole", "xterm"])).unwrap();
        assert_eq!(name, "konsole");
        assert_eq!(&argv[..4], ["/usr/bin/konsole", "-e", "bash", "-c"]);
        assert_eq!(argv[4], WRAPPER);
        assert_eq!(&argv[5..], ["pinshuo-switch", "/home/u/.local/bin/pinshuo-install", "install", "--mode", "host", "--with-ui"]);
    }

    #[test]
    fn terminal_order_prefers_the_desktops_own() {
        let installer = Path::new("/i");
        let pick = |desktop: &str, have: &'static [&'static str]| terminal_argv(installer, Mode::Container, desktop, only(have)).map(|(_, n)| n);
        assert_eq!(pick("GNOME", &["konsole", "kgx", "ptyxis"]), Some("ptyxis"));
        assert_eq!(pick("ubuntu:GNOME", &["konsole", "gnome-terminal"]), Some("gnome-terminal"));
        assert_eq!(pick("KDE", &["ptyxis", "konsole"]), Some("konsole"));
        assert_eq!(pick("KDE", &["konsole", "xdg-terminal-exec"]), Some("xdg-terminal-exec"), "the user's own choice comes first");
        assert_eq!(pick("sway", &["foot", "xterm"]), Some("foot"));
        assert_eq!(pick("", &[]), None);
        let (argv, _) = terminal_argv(installer, Mode::Container, "GNOME", only(&["ptyxis"])).unwrap();
        assert_eq!(&argv[..3], ["/usr/bin/ptyxis", "--new-window", "--"]);
    }

    #[test]
    fn wrapper_passes_the_exit_code_through() {
        // The wrapper itself, run by bash with a stand-in for the installer: it reports the code and waits for Enter (stdin gives it one).
        let run = |code: i32| {
            let out = std::process::Command::new("bash")
                .args(["-c", WRAPPER, "pinshuo-switch", "sh", "-c", &format!("echo ran \"$0\"; exit {code}"), "x"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child.stdin.take().unwrap().write_all(b"\n")?;
                    child.wait_with_output()
                })
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let ok = run(0);
        assert!(ok.contains("ran x") && ok.contains("切换完成"), "{ok}");
        let bad = run(3);
        assert!(bad.contains("退出码 3"), "{bad}");
    }
}
