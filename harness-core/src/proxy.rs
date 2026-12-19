//! The prompt-trimming proxy: a local server that Claude sessions send their API requests to (`ANTHROPIC_BASE_URL`).
//! It cuts what `trim` removes from each Messages request and passes everything else to the Anthropic API as it came,
//! the reply streamed back unchanged.
//!
//! It runs as its own process, `harness-command proxy`, so it keeps serving the sessions that outlive the app across
//! a restart. `ensure` starts it, or restarts it when the app was updated, and a session goes straight to the API
//! when it cannot.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::db;

mod app_db;
mod http;
mod trim;
pub use trim::trim;
use app_db::*;
use http::*;

/// Settings key of the Trim prompts switch: "false" off; on when never saved.
pub const TRIM_PROMPTS: &str = "trim_prompts";

/// The path the proxy answers with its build, and the path that asks it to stop.
const STATUS_PATH: &str = "/harness-proxy";
const QUIT_PATH: &str = "/harness-proxy/quit";

/// The proxy's port on this Mac; a debug build's differs, so it never meets the installed app's proxy.
pub fn port() -> u16 {
    if cfg!(debug_assertions) { 47818 } else { 47817 }
}

/// Whether the Trim prompts switch is on.
pub fn enabled(c: &Connection) -> Result<bool, String> {
    Ok(db::get_setting(c, TRIM_PROMPTS)?.as_deref() != Some("false"))
}

/// Turns the Trim prompts switch on or off. A running session follows it from its next request; one started while it
/// was off goes straight to the API until it starts again.
pub fn set_enabled(c: &Connection, on: bool) -> Result<(), String> {
    db::set_setting(c, TRIM_PROMPTS, &on.to_string())
}

/// The proxy's base URL once it runs the build of `harness-command` next to this binary: started, or restarted when
/// another build answers. None when it cannot run, as when that binary is missing or the port is someone else's.
pub fn ensure() -> Option<String> {
    ensure_beside(std::env::current_exe().ok()?, port(), Duration::from_secs(5))
}

/// `ensure` for the binary `exe` on `port`, waiting up to `wait` for a proxy it starts.
fn ensure_beside(exe: PathBuf, port: u16, wait: Duration) -> Option<String> {
    let binary = crate::command_binary(exe);
    (binary.file_name()? == "harness-command").then_some(())?;
    ensure_with(port, &build_of(&binary)?, wait, || spawn(&binary))
}

/// `ensure` on `port` for the build `build`, starting the proxy with `start` and waiting up to `wait` for it to answer.
fn ensure_with(port: u16, build: &str, wait: Duration, start: impl FnOnce() -> Option<()>) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}");
    match local_request(port, "GET", STATUS_PATH) {
        Some(answer) if answer == build => return Some(url),
        Some(answer) if answer.is_empty() => return None,
        Some(_) => {
            local_request(port, "POST", QUIT_PATH);
        }
        None => {}
    }
    start()?;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if local_request(port, "GET", STATUS_PATH).as_deref() == Some(build) {
            return Some(url);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Starts `harness-command proxy` in a process group of its own, so it outlives whoever started it.
fn spawn(binary: &Path) -> Option<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child =
        Command::new(binary).arg(crate::PROXY_COMMAND).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn().ok()?;
    // Reaped here should it end while this process still runs.
    std::thread::spawn(move || child.wait());
    Some(())
}

/// What tells one build of `binary` from another: its size and the time it was written.
fn build_of(binary: &Path) -> Option<String> {
    let meta = std::fs::metadata(binary).ok()?;
    let written = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}-{}", meta.len(), written.as_nanos()))
}

/// The body of a request to the proxy on this Mac; empty when something else answers on `port`, None when nothing does.
fn local_request(port: u16, method: &str, path: &str) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(stream, "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").ok()?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    Some(reply.strip_prefix("HTTP/1.1 200 OK\r\n").and_then(|r| r.split_once("\r\n\r\n")).map_or("", |(_, body)| body).to_string())
}

/// `harness-command proxy`: serves on `port` until asked to stop, then lets the requests it is relaying finish.
pub fn serve_cli() -> i32 {
    serve_as(std::env::current_exe().ok(), port(), Duration::from_secs(5))
}

/// `serve_cli` as the binary `exe` on `port`, waiting up to `wait` for the port to come free.
fn serve_as(exe: Option<PathBuf>, port: u16, wait: Duration) -> i32 {
    let Some(build) = exe.and_then(|exe| build_of(&exe)) else { return 1 };
    let (settings, sizes) = (settings_db(), settings_db());
    let proxy = Proxy {
        build,
        upstream: Upstream::anthropic(),
        trims: Box::new(move || trims(&settings)),
        prompt_size: Box::new(move |bytes_in, bytes_out| record_size(&sizes, bytes_in, bytes_out)),
    };
    match bind(port, wait) {
        Some(listener) => {
            serve(listener, Arc::new(proxy));
            0
        }
        None => 1,
    }
}

/// Binds `port` on 127.0.0.1, trying again for up to `wait` while an older proxy lets it go.
fn bind(port: u16, wait: Duration) -> Option<TcpListener> {
    let deadline = Instant::now() + wait;
    loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => return Some(listener),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => return None,
        }
    }
}

/// A running proxy: its build, where it sends requests, whether to trim them now, and what it does with the body size
/// in bytes, as it came in and as it was sent on, of a conversation's first Messages request (one message).
struct Proxy {
    build: String,
    upstream: Upstream,
    trims: Box<dyn Fn() -> bool + Send + Sync>,
    prompt_size: Box<dyn Fn(usize, usize) + Send + Sync>,
}

/// Serves each connection on a thread of its own until one asks to stop; then waits for the others to end.
fn serve(listener: TcpListener, proxy: Arc<Proxy>) {
    let stopping = Arc::new(AtomicBool::new(false));
    let open = Arc::new(AtomicUsize::new(0));
    let address = listener.local_addr().ok();
    for stream in listener.incoming() {
        if stopping.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let (proxy, stopping, open) = (proxy.clone(), stopping.clone(), open.clone());
        open.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            if handle(stream, &proxy) == Handled::Quit {
                stopping.store(true, Ordering::SeqCst);
                // Wakes the accept loop, which then stops.
                address.map(TcpStream::connect);
            }
            open.fetch_sub(1, Ordering::SeqCst);
        });
    }
    drop(listener);
    while open.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(PartialEq, Debug)]
enum Handled {
    Served,
    Quit,
}

/// Answers one connection's request: the proxy's own paths here, anything else relayed (`relay`).
fn handle(mut client: TcpStream, proxy: &Proxy) -> Handled {
    let _ = client.set_read_timeout(Some(Duration::from_secs(60)));
    let Ok(request) = read_request(&mut client) else {
        let _ = client.write_all(&plain_reply(400, "Bad Request", ""));
        return Handled::Served;
    };
    let handled = match request.target.as_str() {
        STATUS_PATH => {
            let _ = client.write_all(&plain_reply(200, "OK", &proxy.build));
            Handled::Served
        }
        QUIT_PATH => {
            let _ = client.write_all(&plain_reply(200, "OK", ""));
            Handled::Quit
        }
        _ => {
            let size_in = is_first_prompt(&request).then_some(request.body.len());
            let request = if (proxy.trims)() { trimmed(request) } else { request };
            if relay(&request, &proxy.upstream, &mut client).is_err() {
                let _ = client.write_all(&plain_reply(502, "Bad Gateway", "The Harness proxy could not reach the API."));
            }
            if let Some(size_in) = size_in {
                (proxy.prompt_size)(size_in, request.body.len());
            }
            Handled::Served
        }
    };
    let _ = client.shutdown(Shutdown::Both);
    handled
}

/// `request` with its body trimmed when it is a Messages or token-count request whose body reads as JSON.
fn trimmed(mut request: Request) -> Request {
    if !is_trimmed(&request) {
        return request;
    }
    if let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(&request.body) {
        trim(&mut body);
        if let Ok(bytes) = serde_json::to_vec(&body) {
            request.body = bytes;
        }
    }
    request
}

/// Whether `request` is one `trim` cuts: a Messages or token-count POST.
fn is_trimmed(request: &Request) -> bool {
    request.method == "POST" && ["/v1/messages", "/v1/messages/count_tokens"].contains(&api_path(request))
}

/// Whether `request` sends a conversation's first prompt to the model: a Messages POST, not a token count, whose
/// body's `messages` holds exactly one message. Later turns resend the whole conversation and are not counted.
fn is_first_prompt(request: &Request) -> bool {
    request.method == "POST" && api_path(request) == "/v1/messages" && has_one_message(&request.body)
}

/// Whether `body` reads as JSON whose `messages` is an array of one.
fn has_one_message(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|b| b["messages"].as_array().is_some_and(|m| m.len() == 1))
}

/// `request`'s path without its query.
fn api_path(request: &Request) -> &str {
    request.target.split('?').next().unwrap_or_default()
}

#[cfg(test)]
mod tests;
