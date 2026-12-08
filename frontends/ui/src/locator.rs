//! Wayland 下找光标:经 KWin 脚本拿到系统候选窗(输入法框架弹出的那个)的位置,卡片摆在那里。
//!
//! 为什么这样:Wayland 下输入法框架给前端的光标矩形是相对应用窗口的,换算不出全局位置;但合成器(KWin)自己
//! 把输入法的弹出窗摆在光标旁边,并跟着光标移动。`kwin/pinshuo-caret.js` 盯着这个窗口,把几何经 D-Bus
//! 报告给本进程(服务 `org.pinshuo.Ui`,路径 `/caret`,方法 `Locate`)。本进程回 true 表示"卡片已经画在那里了",
//! 脚本才把系统候选窗变透明(见脚本里的安全规则)。
//!
//! 本文件分两层:`State` 是不依赖 D-Bus 和 Qt 的纯逻辑(最近一次位置、有没有卡片在等、等不到时超时),
//! `start` 是 D-Bus 一侧(占服务名、导出方法、给 KWin 装载脚本)。契约见 `protocol/ui/ui.proto` 的 `locates_system_popup`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;

/// 脚本的源码,随二进制发行;启动时写到运行时目录再交给 KWin 装载。
const SCRIPT: &str = include_str!("../kwin/pinshuo-caret.js");
const BUS_NAME: &str = "org.pinshuo.Ui";
const SCRIPT_NAME: &str = "pinshuo-caret";

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Output {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// 系统候选窗的几何(全局逻辑坐标)和它所在的屏幕。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Located {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default)]
    pub out: Option<Output>,
}

impl Located {
    /// 解析脚本报告的 JSON。数值缺失、不是有限数、宽高非正,一律当作没有报告。
    pub fn parse(json: &str) -> Option<Located> {
        let l: Located = serde_json::from_str(json).ok()?;
        let finite = [l.x, l.y, l.w, l.h].iter().all(|v| v.is_finite());
        (finite && l.w > 0.0 && l.h > 0.0).then_some(l)
    }
}

type Waiter = Box<dyn FnOnce(Option<Located>) + Send>;
type Listener = Box<dyn Fn(Located) + Send + Sync>;
type Rescan = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    last: Option<Located>,
    /// 此刻有卡片靠这个位置显示:Locate 回 true(让脚本隐藏系统候选窗)。
    wanted: bool,
    waiting: Option<(u64, Waiter)>,
    ticket: u64,
}

/// 位置的共享状态。D-Bus 线程(报告)和界面协议的服务线程(要位置)都用它。
#[derive(Default)]
pub struct State {
    inner: Mutex<Inner>,
    listener: OnceLock<Listener>,
    rescan: OnceLock<Rescan>,
}

impl State {
    pub fn new() -> Arc<State> {
        Arc::new(State::default())
    }

    /// 位置变了(窗口动了)时调用的回调,只设一次。
    pub fn on_moved(&self, f: impl Fn(Located) + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(f));
    }

    /// 让脚本重新报告所有候选窗的回调,只设一次。脚本只在窗口几何变化时报告;卡片用已知位置立刻显示时,
    /// 候选窗可能已经报告过(当时没有卡片,回了 false),之后几何不再变,它就一直可见。此时要叫脚本再报告一次。
    pub fn on_rescan(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.rescan.set(Box::new(f));
    }

    /// 此刻是否有卡片靠系统候选窗的位置显示。
    pub fn set_wanted(&self, wanted: bool) {
        self.inner.lock().unwrap().wanted = wanted;
    }

    #[cfg(test)]
    pub fn wanted(&self) -> bool {
        self.inner.lock().unwrap().wanted
    }

    /// 要一个位置。已经有就立刻调用 `f(Some(..))`;没有就等脚本报告,等不到(`timeout`)调用 `f(None)`。
    /// 新的请求会顶掉还在等的旧请求(旧的以 `None` 结束:它对应的 Scene 已经过期)。
    pub fn locate(self: &Arc<Self>, runtime: &tokio::runtime::Handle, timeout: Duration, f: impl FnOnce(Option<Located>) + Send + 'static) {
        let (superseded, ticket) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(l) = inner.last.clone() {
                // 卡片从没靠这个位置显示过(wanted 为假):脚本上一次的回答是 false,候选窗还可见。显示卡片之后叫脚本再报告。
                let needs_rescan = !inner.wanted;
                drop(inner);
                f(Some(l));
                if needs_rescan {
                    if let Some(rescan) = self.rescan.get() {
                        rescan();
                    }
                }
                return;
            }
            inner.ticket += 1;
            let ticket = inner.ticket;
            let old = inner.waiting.replace((ticket, Box::new(f) as Waiter));
            (old.map(|(_, w)| w), ticket)
        };
        if let Some(old) = superseded {
            old(None);
        }
        let me = self.clone();
        runtime.spawn(async move {
            tokio::time::sleep(timeout).await;
            let expired = {
                let mut inner = me.inner.lock().unwrap();
                match inner.waiting.take() {
                    Some((t, w)) if t == ticket => Some(w),
                    other => {
                        inner.waiting = other; // 已经换成了更新的请求,别动它
                        None
                    }
                }
            };
            if let Some(w) = expired {
                w(None);
            }
        });
    }

    /// 脚本报告了系统候选窗的位置。返回 true 表示"卡片已在这个位置显示",脚本可以隐藏系统候选窗。
    pub fn report(&self, located: Located) -> bool {
        let (waiter, wanted) = {
            let mut inner = self.inner.lock().unwrap();
            inner.last = Some(located.clone());
            (inner.waiting.take().map(|(_, w)| w), inner.wanted)
        };
        if let Some(w) = waiter {
            // 在等的 Scene 随这次位置一起显示;它显示出来之后候选窗才该被隐藏,所以这一次回 true。
            w(Some(located.clone()));
            self.inner.lock().unwrap().wanted = true;
            return true;
        }
        if wanted {
            if let Some(l) = self.listener.get() {
                l(located);
            }
        }
        wanted
    }
}

struct Endpoint {
    state: Arc<State>,
}

#[zbus::interface(name = "org.pinshuo.Ui")]
impl Endpoint {
    /// KWin 脚本报告系统候选窗的位置(一个 JSON 字符串)。
    async fn locate(&self, json: String) -> bool {
        match Located::parse(&json) {
            Some(l) => self.state.report(l),
            None => false,
        }
    }
}

/// 在会话总线上占服务名、导出 `Locate`,并让 KWin 装载脚本。成功时返回连接(丢掉它就断开),失败返回原因
/// (不是 KDE、没有 KWin、没有会话总线等),调用方此时不声明 `locates_system_popup`。
pub async fn start(state: Arc<State>) -> Result<zbus::Connection, String> {
    let script = write_script()?;
    let conn = zbus::connection::Builder::session()
        .map_err(|e| format!("没有会话总线: {e}"))?
        .name(BUS_NAME)
        .map_err(|e| format!("无法占用 {BUS_NAME}: {e}"))?
        .serve_at("/caret", Endpoint { state: state.clone() })
        .map_err(|e| format!("无法导出 /caret: {e}"))?
        .build()
        .await
        .map_err(|e| format!("无法连接会话总线或占用 {BUS_NAME}: {e}"))?;
    let kwin = zbus::Proxy::new(&conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")
        .await
        .map_err(|e| format!("没有 KWin: {e}"))?;
    // 上一个没有正常退出的进程可能留下了同名脚本。
    let _: Result<bool, _> = kwin.call("unloadScript", &(SCRIPT_NAME,)).await;
    let id: i32 = kwin
        .call("loadScript", &(script.to_string_lossy().as_ref(), SCRIPT_NAME))
        .await
        .map_err(|e| format!("KWin 拒绝装载脚本: {e}"))?;
    if id < 0 {
        return Err("KWin 装载脚本失败".into());
    }
    kwin.call_noreply("start", &()).await.map_err(|e| format!("KWin 无法运行脚本: {e}"))?;
    install_rescan(&state, &conn, script);
    Ok(conn)
}

/// 重新装载脚本:它启动时会对每个已有的窗口报告一次,此时 `wanted` 已经是真,候选窗随即被隐藏。
/// 同一时刻只重装一次(重装期间又来的请求并进去)。
fn install_rescan(state: &Arc<State>, conn: &zbus::Connection, script: std::path::PathBuf) {
    let busy = Arc::new(AtomicBool::new(false));
    let conn = conn.clone();
    let runtime = tokio::runtime::Handle::current();
    state.on_rescan(move || {
        if busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (conn, busy, script) = (conn.clone(), busy.clone(), script.clone());
        runtime.spawn(async move {
            let _ = reload(&conn, &script).await;
            busy.store(false, Ordering::SeqCst);
        });
    });
}

async fn reload(conn: &zbus::Connection, script: &std::path::Path) -> Result<(), zbus::Error> {
    let kwin = zbus::Proxy::new(conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await?;
    let _: bool = kwin.call("unloadScript", &(SCRIPT_NAME,)).await.unwrap_or(false);
    let id: i32 = kwin.call("loadScript", &(script.to_string_lossy().as_ref(), SCRIPT_NAME)).await?;
    if id >= 0 {
        kwin.call_noreply("start", &()).await?;
    }
    Ok(())
}

/// 退出前让 KWin 卸载脚本(之后新的系统候选窗不再被隐藏)。
pub async fn stop(conn: &zbus::Connection) {
    if let Ok(kwin) = zbus::Proxy::new(conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting").await {
        let _: Result<bool, _> = kwin.call("unloadScript", &(SCRIPT_NAME,)).await;
    }
}

fn write_script() -> Result<std::path::PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("没有 XDG_RUNTIME_DIR")?;
    let path = std::path::PathBuf::from(dir).join("pinshuo-ui-caret.js");
    std::fs::write(&path, SCRIPT).map_err(|e| format!("无法写 {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn located(x: f64) -> Located {
        Located { x, y: 100.0, w: 200.0, h: 150.0, out: None }
    }

    #[test]
    fn parse_accepts_the_script_report() {
        let l = Located::parse(r#"{"x":10,"y":20.5,"w":300,"h":120,"out":{"name":"DP-1","x":0,"y":0,"w":1920,"h":1080}}"#).unwrap();
        assert_eq!((l.x, l.y, l.w, l.h), (10.0, 20.5, 300.0, 120.0));
        assert_eq!(l.out.unwrap().name, "DP-1");
        assert!(Located::parse(r#"{"x":1,"y":2,"w":3,"h":4,"out":null}"#).is_some());
    }

    #[test]
    fn parse_rejects_bad_reports() {
        for bad in ["", "not json", "{}", r#"{"x":1,"y":2,"w":0,"h":4}"#, r#"{"x":1,"y":2,"w":3,"h":-1}"#, r#"{"x":"a","y":2,"w":3,"h":4}"#] {
            assert!(Located::parse(bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn locate_waits_for_the_first_report_and_hides_the_popup_after_it() {
        let state = State::new();
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), move |l| *g.lock().unwrap() = Some(l));
        assert!(got.lock().unwrap().is_none(), "还没有报告,不能先显示");
        assert!(state.report(located(1.0)), "有 Scene 在等:显示它,所以脚本可以隐藏系统候选窗");
        assert_eq!(got.lock().unwrap().clone().unwrap().unwrap().x, 1.0);
        assert!(state.wanted());
    }

    #[tokio::test]
    async fn locate_answers_at_once_when_a_position_is_known() {
        let state = State::new();
        state.report(located(7.0)); // 没有卡片在等:不隐藏
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), move |l| *g.lock().unwrap() = Some(l));
        assert_eq!(got.lock().unwrap().clone().unwrap().unwrap().x, 7.0);
    }

    #[tokio::test]
    async fn report_without_a_card_never_hides_the_popup() {
        let state = State::new();
        assert!(!state.report(located(1.0)));
        state.set_wanted(true);
        assert!(state.report(located(2.0)));
        state.set_wanted(false);
        assert!(!state.report(located(3.0)), "卡片收起后,脚本必须让系统候选窗恢复");
    }

    #[tokio::test]
    async fn moves_are_forwarded_only_while_a_card_is_wanted() {
        let state = State::new();
        let moved = Arc::new(AtomicUsize::new(0));
        let m = moved.clone();
        state.on_moved(move |_| {
            m.fetch_add(1, Ordering::SeqCst);
        });
        state.report(located(1.0));
        assert_eq!(moved.load(Ordering::SeqCst), 0);
        state.set_wanted(true);
        state.report(located(2.0));
        assert_eq!(moved.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn locate_gives_up_when_no_report_comes() {
        let state = State::new();
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *g.lock().unwrap() = Some(l));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(got.lock().unwrap().clone(), Some(None), "超时后以 None 结束,Scene 回 FAILED");
        // 迟到的报告不会再触发已经结束的请求。
        assert!(!state.report(located(1.0)));
    }

    #[tokio::test]
    async fn a_card_shown_from_a_known_position_asks_the_script_to_report_again() {
        let state = State::new();
        let rescans = Arc::new(AtomicUsize::new(0));
        let r = rescans.clone();
        state.on_rescan(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        state.report(located(7.0)); // 候选窗报告过位置,当时没有卡片:脚本得到的回答是 false
        let rt = tokio::runtime::Handle::current();
        let wanted = state.clone();
        state.locate(&rt, Duration::from_secs(5), move |l| {
            assert!(l.is_some());
            wanted.set_wanted(true);
        });
        assert_eq!(rescans.load(Ordering::SeqCst), 1, "位置是缓存的,脚本不会自己再报告,必须叫它报告");
        state.locate(&rt, Duration::from_secs(5), |_| {});
        assert_eq!(rescans.load(Ordering::SeqCst), 1, "卡片已经靠这个位置显示着:脚本的每次报告都会回 true,不用再叫");
    }

    #[tokio::test]
    async fn a_card_that_waited_for_the_report_needs_no_rescan() {
        let state = State::new();
        let rescans = Arc::new(AtomicUsize::new(0));
        let r = rescans.clone();
        state.on_rescan(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        state.locate(&tokio::runtime::Handle::current(), Duration::from_secs(5), |_| {});
        assert!(state.report(located(1.0)), "这次报告本身就回 true");
        assert_eq!(rescans.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_request_supersedes_the_waiting_one() {
        let state = State::new();
        let first = Arc::new(Mutex::new(None));
        let second = Arc::new(Mutex::new(None));
        let (f, s) = (first.clone(), second.clone());
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *f.lock().unwrap() = Some(l));
        state.locate(&tokio::runtime::Handle::current(), Duration::from_millis(150), move |l| *s.lock().unwrap() = Some(l));
        assert_eq!(first.lock().unwrap().clone(), Some(None), "旧请求被顶掉");
        state.report(located(4.0));
        assert_eq!(second.lock().unwrap().clone().unwrap().unwrap().x, 4.0);
        // 第一个请求的定时器到点时不能碰第二个请求(它已经完成了)。
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}
