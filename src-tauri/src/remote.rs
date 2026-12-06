//! Lets a phone use the app over Tailscale: when switched on in Settings, an HTTP server on this Mac's Tailscale
//! address serves the built UI, runs the window's own commands by name, and streams terminals over WebSockets.
//!
//! Anyone holding the pairing token can type into terminals here, so every request is checked in `guard`.
// shortcut: plain HTTP, since Tailscale encrypts the tunnel; add TLS if traffic ever goes through a relay of ours.

use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::Connection;
use tauri::async_runtime::JoinHandle;
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponse, InvokeResponseBody};
use tauri::webview::InvokeRequest;
use tauri::{AppHandle, Manager};
use tokio::sync::watch;

use crate::terminal::Terminals;
use crate::{db, with_db, Db};

pub const PORT: u16 = 47615;
/// How often the Tailscale address is looked up again, so the server follows Tailscale starting, stopping or
/// changing address. Settings also looks it up each time it shows the phone section.
const RECHECK: Duration = Duration::from_secs(10);
/// Keys in the `settings` table.
pub const ON: &str = "remote_access";
pub const TOKEN: &str = "remote_token";
const COOKIE_NAME: &str = "harness_token";

/// Commands a phone may run, through the same handler the window uses. Left out: the terminal commands (the
/// WebSocket in `terminal` does their work), `open_url` and `open_pull_request` (the phone opens the address
/// itself, see src/transport.ts), and what only works at the Mac: the folder picker, the artifact webview and
/// phone access itself.
const REMOTE: &[&str] = &[
    "list_projects",
    "create_project",
    "rename_project",
    "archive_project",
    "unarchive_project",
    "delete_project",
    "set_project_session",
    "add_folder",
    "remove_folder",
    "repo_suggestions",
    "clone_repo",
    "start_orchestrator",
    "start_cloud",
    "end_cloud",
    "teleport_repo",
    "repo_folder",
    "checkout_folder",
    "get_settings",
    "save_settings",
    "get_project_settings",
    "save_project_settings",
    "get_collapsed_groups",
    "save_collapsed_groups",
    "tmux_sessions",
    "list_remote_sessions",
    "transcript_log",
    "session_artifacts",
    "git_repo",
    "pull_requests",
    "dependabot_open",
    "commented_pull_requests",
    "pull_request_diff",
    "pull_request_url",
    "merge_pull_request",
    "ready_pull_request",
    "update_and_merge",
    "update_pull_request_branch",
    "disable_auto_merge",
    "clean_up_merged",
    "approve_pull_request",
    "add_reviewer_and_approve",
    "markdown_files",
    "read_markdown",
    "send_to_pane",
];

pub struct Remote {
    server: Mutex<Running>,
    /// Bumped to close every open terminal socket: on a new token, and when the server stops.
    epoch: watch::Sender<()>,
}

impl Default for Remote {
    fn default() -> Self {
        Remote { server: Mutex::default(), epoch: watch::channel(()).0 }
    }
}

#[derive(Default)]
struct Running {
    /// The address the server listens on; None when it is not running.
    ip: Option<Ipv4Addr>,
    task: Option<JoinHandle<()>>,
    error: Option<String>,
}

impl Remote {
    pub fn cut_off(&self) {
        self.epoch.send_replace(());
    }
}

/// What the Settings dialog shows.
#[derive(serde::Serialize)]
pub struct Status {
    on: bool,
    /// The address to open on the phone; None while the server is not running.
    url: Option<String>,
    token: String,
    error: Option<String>,
}

fn read(c: &Connection) -> Result<(bool, String), String> {
    Ok((db::get_setting(c, ON)?.as_deref() == Some("true"), db::get_setting(c, TOKEN)?.unwrap_or_default()))
}

/// 128 bits from the OS random source, as hex.
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Starts, stops or moves the server to match the setting and the Tailscale address, and returns the result.
pub fn refresh(app: &AppHandle) -> Result<Status, String> {
    let (on, token) = with_db(&app.state::<Db>(), read)?;
    let ip = if on { tailscale_ip() } else { None };
    let remote = app.state::<Remote>();
    let mut server = remote.server.lock().map_err(|e| e.to_string())?;
    if server.ip != ip {
        if let Some(task) = server.task.take() {
            task.abort();
        }
        remote.cut_off();
        server.ip = None;
        server.error = None;
        if let Some(ip) = ip {
            match std::net::TcpListener::bind((ip, PORT)).and_then(|l| l.set_nonblocking(true).map(|()| l)) {
                Ok(listener) => {
                    server.task = Some(tauri::async_runtime::spawn(serve(app.clone(), ip, listener)));
                    server.ip = Some(ip);
                }
                // `ip` stays None, so the next refresh tries again.
                Err(e) => server.error = Some(format!("Could not listen on {ip}:{PORT}: {e}")),
            }
        }
    }
    Ok(Status {
        on,
        url: server.ip.map(|ip| format!("http://{ip}:{PORT}/")),
        token: if on { token } else { String::new() },
        error: server.error.clone(),
    })
}

/// Calls `refresh` every `RECHECK` for as long as the app runs. While phone access is off that is one database read.
pub fn watch(app: AppHandle) {
    std::thread::spawn(move || loop {
        let _ = refresh(&app);
        std::thread::sleep(RECHECK);
    });
}

/// This Mac's Tailscale address: an IPv4 address in 100.64.0.0/10 on a `utun` interface. None when Tailscale is not up.
fn tailscale_ip() -> Option<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is only read here and freed once, after the last read.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut found = None;
        let mut p = list;
        while let Some(ifa) = p.as_ref() {
            p = ifa.ifa_next;
            if ifa.ifa_addr.is_null()
                || i32::from((*ifa.ifa_addr).sa_family) != libc::AF_INET
                || !std::ffi::CStr::from_ptr(ifa.ifa_name).to_bytes().starts_with(b"utun")
            {
                continue;
            }
            let ip = Ipv4Addr::from(u32::from_be((*(ifa.ifa_addr as *const libc::sockaddr_in)).sin_addr.s_addr));
            let [a, b, ..] = ip.octets();
            if a == 100 && b & 0xc0 == 64 {
                found = Some(ip);
                break;
            }
        }
        libc::freeifaddrs(list);
        found
    }
}

#[derive(Clone)]
struct Server {
    app: AppHandle,
    /// `ip:port`, the only Host a request may name.
    host: String,
}

async fn serve(app: AppHandle, ip: Ipv4Addr, listener: std::net::TcpListener) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    let state = Server { app, host: format!("{ip}:{PORT}") };
    let router = Router::new()
        .route("/pair", post(pair))
        .route("/call/{cmd}", post(call))
        .route("/terminal", get(terminal))
        .fallback(page)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state);
    let _ = axum::serve(listener, router).await;
}

fn reply(status: StatusCode, message: &str) -> Response {
    (status, [(CONTENT_TYPE, "application/json")], serde_json::Value::from(message).to_string()).into_response()
}

/// Constant time for equal lengths; the length is not secret.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn sent_token(req: &Request) -> Option<&str> {
    req.headers()
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE_NAME)?.strip_prefix('='))
}

/// Runs before every request. A page on another name that resolves to this address (DNS rebinding) sends that name
/// as Host, and a page on another site sends its own Origin, so both are refused. Then only a request carrying the
/// token gets through, apart from `/pair`, which checks the token itself, and the pairing page at `/`.
async fn guard(State(s): State<Server>, req: Request, next: Next) -> Response {
    // A block, so no borrow of `req` is held across `next.run`, which would make the future not Send.
    {
        let header = |name| req.headers().get(name).map(|v| v.to_str().ok());
        if header(HOST) != Some(Some(s.host.as_str())) {
            return reply(StatusCode::FORBIDDEN, "Open the address shown in the Mac's Settings.");
        }
        if header(ORIGIN).is_some_and(|o| o != Some(format!("http://{}", s.host).as_str())) {
            return reply(StatusCode::FORBIDDEN, "Requests from other sites are refused.");
        }
    }
    let (on, token) = match with_db(&s.app.state::<Db>(), read) {
        Ok(v) => v,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    // The server stops when switched off, but a connection opened before may still be kept alive.
    if !on {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "Phone access is switched off on the Mac.");
    }
    let sent = sent_token(&req).map(|t| same(t.as_bytes(), token.as_bytes()) && !token.is_empty());
    let path = req.uri().path().to_string();
    if sent == Some(true) || path == "/pair" {
        return next.run(req).await;
    }
    if req.method() == Method::GET && path == "/" {
        let note = if sent.is_some() { REFUSED_NOTE } else { "" };
        return ([(CONTENT_TYPE, "text/html; charset=utf-8")], PAIR_PAGE.replace("{note}", note)).into_response();
    }
    reply(StatusCode::UNAUTHORIZED, "This phone is not paired, or its pairing token was replaced. Reload the page.")
}

/// Checks the token typed on the pairing page and keeps it in a cookie, which the browser then sends with every
/// request, the WebSocket included, so the token never goes in an address. HttpOnly keeps it from page scripts,
/// SameSite=Strict from other sites. Max-Age is the most browsers allow.
async fn pair(State(s): State<Server>, body: String) -> Response {
    let token = match with_db(&s.app.state::<Db>(), read) {
        Ok((_, t)) => t,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let typed = body.trim();
    if token.is_empty() || !same(typed.as_bytes(), token.as_bytes()) {
        return reply(StatusCode::UNAUTHORIZED, "The Mac refused this token.");
    }
    let cookie = format!("{COOKIE_NAME}={typed}; Path=/; HttpOnly; SameSite=Strict; Max-Age=34560000");
    (StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response()
}

/// Runs a command through the main window's own invoke handler, so arguments, state and errors are handled exactly
/// as for the window. The request names the window's own address, so Tauri treats it as the window's call.
async fn call(State(s): State<Server>, Path(cmd): Path<String>, body: Bytes) -> Response {
    if !REMOTE.contains(&cmd.as_str()) {
        return reply(StatusCode::FORBIDDEN, &format!("{cmd} cannot be used from a phone."));
    }
    let args: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return reply(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    let Some(webview) = s.app.get_webview_window("main") else {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "The app's window is closed.");
    };
    let invoke_key = s.app.invoke_key().to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Blocking: `url` waits on the main thread, and commands that are not async run on the calling thread.
    let started = tauri::async_runtime::spawn_blocking(move || {
        let url = webview.url().map_err(|e| e.to_string())?;
        let request = InvokeRequest {
            cmd,
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url,
            body: InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key,
        };
        webview.on_message(request, Box::new(move |_, _, response, _, _| drop(tx.send(response))));
        Ok::<(), String>(())
    })
    .await;
    if let Err(e) = started.map_err(|e| e.to_string()).and_then(|r| r) {
        return reply(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    match rx.await {
        Ok(InvokeResponse::Ok(InvokeResponseBody::Json(json))) => ([(CONTENT_TYPE, "application/json")], json).into_response(),
        Ok(InvokeResponse::Ok(InvokeResponseBody::Raw(bytes))) => bytes.into_response(),
        Ok(InvokeResponse::Err(e)) => {
            (StatusCode::BAD_REQUEST, [(CONTENT_TYPE, "application/json")], e.0.to_string()).into_response()
        }
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, "The command gave no answer."),
    }
}

#[derive(serde::Deserialize)]
struct Open {
    session: String,
    rows: u16,
    cols: u16,
}

/// Input from the phone's terminal: typed text, or a new size.
#[derive(serde::Deserialize)]
struct Input {
    data: Option<String>,
    rows: Option<u16>,
    cols: Option<u16>,
}

async fn terminal(State(s): State<Server>, Query(open): Query<Open>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| run_terminal(s.app, open, socket))
}

/// Does what `open_terminal`, `write_terminal`, `resize_terminal` and `close_terminal` do for the window, over one
/// socket: the first message is `{}` or `{"error": ...}`, then output arrives as binary messages and input is sent
/// as JSON text. The terminal closes with the socket.
// shortcut: write and resize errors after opening are dropped, where the window shows them; send them back if missed.
async fn run_terminal(app: AppHandle, open: Open, mut socket: WebSocket) {
    // An id of its own, so a phone can never reach a terminal the window opened.
    let id = format!("remote-{}", uuid::Uuid::new_v4());
    let terms = app.state::<Terminals>();
    let (tx, mut output) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let opened = terms.open(&id, &open.session, open.rows, open.cols, move |bytes| drop(tx.send(bytes)));
    let first = match &opened {
        Ok(()) => serde_json::json!({}),
        Err(e) => serde_json::json!({ "error": e }),
    };
    let mut epoch = app.state::<Remote>().epoch.subscribe();
    if socket.send(Message::Text(first.to_string().into())).await.is_ok() && opened.is_ok() {
        loop {
            tokio::select! {
                bytes = output.recv() => match bytes {
                    Some(b) => if socket.send(Message::Binary(b.into())).await.is_err() { break },
                    None => break,
                },
                msg = socket.recv() => match msg {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(input) = serde_json::from_str::<Input>(&text) else { break };
                        if let Some(data) = input.data {
                            let _ = terms.write(&id, data.as_bytes());
                        }
                        if let (Some(rows), Some(cols)) = (input.rows, input.cols) {
                            let _ = terms.resize(&id, rows, cols);
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
                _ = epoch.changed() => break,
            }
        }
    }
    let _ = terms.close(&id);
}

/// The built UI, embedded in the app at build time, as the window loads it.
async fn page(State(s): State<Server>, uri: Uri) -> Response {
    if let Some(asset) = s.app.asset_resolver().get(uri.path().to_string()) {
        return ([(CONTENT_TYPE, asset.mime_type)], asset.bytes).into_response();
    }
    #[cfg(debug_assertions)]
    if let Some((bytes, mime)) = dev_file(uri.path()) {
        return ([(CONTENT_TYPE, mime)], bytes).into_response();
    }
    reply(StatusCode::NOT_FOUND, "No such page. In a development build, run `npm run build` so there is a page to serve.")
}

/// A development build embeds no UI (the window loads it from the Vite dev server), so it serves what
/// `npm run build` last wrote to the repository's dist/ folder. Never compiled into a release build.
#[cfg(debug_assertions)]
fn dev_file(path: &str) -> Option<(Vec<u8>, String)> {
    let root = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../dist")).ok()?;
    let relative = match path.trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    // The path comes from the network: canonicalize resolves `..` and symlinks, so anything outside dist/ fails here.
    let file = std::fs::canonicalize(root.join(relative)).ok().filter(|f| f.starts_with(&root) && f.is_file())?;
    let bytes = std::fs::read(&file).ok()?;
    let mime = tauri::utils::mime_type::MimeType::parse(&bytes, &file.to_string_lossy());
    Some((bytes, mime))
}

const REFUSED_NOTE: &str =
    "<p class=error>The token this phone had was refused. A new token may have been made on the Mac.</p>";

/// The one page served without the token: it asks for it.
const PAIR_PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="dark">
<title>Pair with Harness</title>
<style>
body { font: 16px system-ui, sans-serif; background: #1e1e1e; color: #ddd; margin: 2rem 1.25rem; max-width: 30rem; }
input, button { font: inherit; padding: .6rem; border-radius: 6px; border: 1px solid #555; }
input { width: 100%; box-sizing: border-box; background: #111; color: inherit; margin: .5rem 0 1rem; }
button { background: #2d5fa0; color: white; border: 0; }
.error { color: #f88; }
</style>
</head>
<body>
<h1>Pair with Harness</h1>
{note}
<form>
<label for=token>Pairing token, from Settings in Harness on the Mac</label>
<input id=token autocomplete=off autocapitalize=off spellcheck=false required>
<button>Pair</button>
</form>
<p id=message class=error role=alert></p>
<script>
const message = document.getElementById("message");
async function pair(token) {
  message.textContent = "";
  try {
    const res = await fetch("/pair", { method: "POST", body: token });
    if (res.ok) return location.reload();
    message.textContent = res.status === 401
      ? "The Mac refused this token. Check it against Settings on the Mac."
      : "The Mac answered: " + (await res.json());
  } catch {
    message.textContent = "Cannot reach the Mac. Check that Tailscale is on, on this phone and on the Mac, and that Harness is open there with phone access switched on.";
  }
}
document.querySelector("form").onsubmit = (e) => {
  e.preventDefault();
  pair(document.getElementById("token").value);
};
// The QR code in Settings opens this address with the token after the # sign. Take it out of the address at once,
// so it is not left in the address bar, history or a bookmark, and send it as if typed. Only sent, never put in the page.
const fromLink = location.hash.slice(1);
if (fromLink) {
  history.replaceState(null, "", location.pathname + location.search);
  pair(fromLink);
}
</script>
</body>
</html>
"#;
