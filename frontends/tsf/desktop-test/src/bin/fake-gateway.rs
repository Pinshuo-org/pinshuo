//! Standalone fake Gateway for the desktop test: listens on a temporary port on 127.0.0.1, writes the address into the file given as the first argument, then runs until killed.
//! Scripted behavior: typing n i h a o yields the preedits n, ni, nih, niha, nihao and one page of candidates; digit 1 selects the first ("你好" is committed). Repeats for three rounds.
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
    // Keep running until killed.
    loop {
        std::thread::park();
    }
}
