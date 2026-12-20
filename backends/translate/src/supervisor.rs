//! Starts `llama-server` as a child of the adapter, on the loopback address, with one slot and the web page off.
//!
//! The adapter and the model server are one unit in the container (one entry point, `pinshuo-init`): when the server exits, the adapter exits too, and the container is restarted.

use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;

use tokio::process::{Child, Command};

/// Settings of the model server process.
#[derive(Debug, Clone)]
pub struct Server<'a> {
    pub program: &'a Path,
    pub model: &'a Path,
    pub addr: SocketAddr,
    pub threads: u32,
    /// Context size in tokens: the instruction and the text and the answer must fit.
    pub context: u32,
}

impl Server<'_> {
    /// The arguments, in the form measured in `tools/translate-eval`. `--log-disable` keeps the server from writing prompts to its log (the text is the person's).
    pub fn args(&self) -> Vec<String> {
        vec![
            "-m".into(),
            self.model.display().to_string(),
            "-t".into(),
            self.threads.to_string(),
            "-c".into(),
            self.context.to_string(),
            "--host".into(),
            self.addr.ip().to_string(),
            "--port".into(),
            self.addr.port().to_string(),
            "-np".into(),
            "1".into(),
            "--no-webui".into(),
            "--log-disable".into(),
        ]
    }

    pub fn spawn(&self) -> std::io::Result<Child> {
        Command::new(self.program).args(self.args()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_one_slot_on_loopback_with_no_log_of_prompts() {
        let server = Server { program: Path::new("/usr/local/bin/llama-server"), model: Path::new("/models/m.gguf"), addr: "127.0.0.1:18080".parse().unwrap(), threads: 4, context: 2048 };
        let args = server.args();
        let joined = args.join(" ");
        assert!(joined.contains("-m /models/m.gguf") && joined.contains("-t 4") && joined.contains("-c 2048"));
        assert!(joined.contains("--host 127.0.0.1 --port 18080") && joined.contains("-np 1"));
        assert!(args.iter().any(|a| a == "--no-webui") && args.iter().any(|a| a == "--log-disable"));
    }
}
