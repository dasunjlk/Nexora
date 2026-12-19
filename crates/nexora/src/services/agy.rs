//! Antigravity's `agy.exe`, run on Windows for the AI tab (`nexora_usage::Cli`).
//!
//! Matches the macOS runner (`mac/services/agy.rs`): runs only the two fixed
//! command lines of [`Cli`], hidden (no console window), below normal priority,
//! with bounded wait and output size, and never opens a browser.

use nexora_usage::{Cli, NetFail, Reply};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const OUTPUT_MAX: u64 = 512 * 1024;
const SIGN_IN: &str = "Authentication required. Please visit the URL";
const POLL: Duration = Duration::from_millis(50);

fn command(cli: Cli) -> (&'static [&'static str], Duration) {
    match cli {
        Cli::AgyVersion => (&["--version"], Duration::from_secs(5)),
        Cli::AgyUsage => (&["-p", "/usage", "--output-format", "json", "--print-timeout", "20s"], Duration::from_secs(30)),
    }
}

/// Find `agy.exe` where its Windows installer puts it, or on `PATH`.
fn program(home: &Path) -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("agy").join("bin").join("agy.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    let user_local = home.join(".local").join("bin").join("agy.exe");
    if user_local.is_file() {
        return Some(user_local);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join("agy.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn run(cli: Cli, home: &Path) -> Result<Reply, NetFail> {
    let exe = program(home).ok_or_else(|| NetFail::Other("agy.exe not found".into()))?;
    let (args, limit) = command(cli);

    let mut child = Command::new(&exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("BROWSER", "cmd /c exit 1")
        .env("AGY_DISABLE_AUTO_UPDATE", "1")
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .spawn()
        .map_err(|e| NetFail::Other(format!("failed to start agy: {e}")))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();

    if let Some(mut out) = stdout {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut out).take(OUTPUT_MAX).read_to_end(&mut buf);
            let _ = tx_out.send(String::from_utf8_lossy(&buf).into_owned());
        });
    } else {
        let _ = tx_out.send(String::new());
    }
    if let Some(mut err) = stderr {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut err).take(OUTPUT_MAX).read_to_end(&mut buf);
            let _ = tx_err.send(String::from_utf8_lossy(&buf).into_owned());
        });
    } else {
        let _ = tx_err.send(String::new());
    }

    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(NetFail::Timeout);
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => {
                let _ = child.kill();
                return Err(NetFail::Other(format!("agy wait failed: {e}")));
            }
        }
    };

    let out = rx_out.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
    let err = rx_err.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
    if out.contains(SIGN_IN) || err.contains(SIGN_IN) {
        return Ok(Reply { status: 401, body: String::new(), retry_after_s: None });
    }
    if status.success() {
        Ok(Reply { status: 200, body: out, retry_after_s: None })
    } else {
        Ok(Reply { status: 500, body: String::new(), retry_after_s: None })
    }
}
