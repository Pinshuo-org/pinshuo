//! 独立的假 Gateway,给桌面测试用:监听 127.0.0.1 的临时端口,把地址写进第一个参数指定的文件,然后一直运行到被结束。
//! 预置脚本:输入 n i h a o 依次得到预编辑 n、ni、nih、niha、nihao 和一页候选,数字 1 选第一个("你好"上屏)。可重复三轮。
use pinshuo_tsf_desktop_test::fake_gateway::FakeGateway;

fn main() {
    let gw = match FakeGateway::start() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("fake gateway did not start: {e}");
            std::process::exit(1);
        }
    };
    gw.script_desktop_rounds(3);
    if let Some(path) = std::env::args().nth(1) {
        if let Err(e) = std::fs::write(&path, gw.target()) {
            eprintln!("cannot write {path}: {e}");
            std::process::exit(1);
        }
    }
    println!("listening {}", gw.target());
    // 一直运行到被结束。
    loop {
        std::thread::park();
    }
}
