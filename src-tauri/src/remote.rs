//! Lets a phone use the app over Tailscale: when switched on in the Pair phone dialog, an HTTP server on this Mac's
//! Tailscale address serves the built UI, runs the window's own commands by name, and streams terminals over
//! WebSockets.
//!
//! Anyone holding the pairing token can type into terminals here, so every request is checked in `guard`.
//!
//! The same server also answers on 127.0.0.1, behind `tailscale serve`, which gives it an HTTPS address on this Mac's
//! tailnet name: a phone's browser installs a web app only from HTTPS. Tailscale holds and renews the certificate.
//! The Tailscale app on macOS proxies only to loopback, not to the Tailscale address or a Unix socket, hence the
//! loopback listener. Any process on this Mac can reach it and can send any Host and Origin, so for it those checks
//! only stop web pages (DNS rebinding, other sites); the token is what keeps other processes out.

use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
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
/// The port of the HTTPS address on the tailnet name: not 443, which the user may serve something else on.
const HTTPS_PORT: u16 = 47616;
/// What `tailscale serve` proxies the HTTPS address to.
const BACKEND: &str = "http://127.0.0.1:47615";
/// Where the Tailscale app keeps its command-line tool, for when `tailscale` is not on the PATH.
const TAILSCALE_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
/// Served without the token: Chrome fetches the web app manifest, and the icons it and notifications name, without cookies.
const PUBLIC: &[&str] = &["/manifest.json", "/icon-192.png", "/icon-512.png", "/icon-maskable.png", "/badge-96.png"];
/// How often the Tailscale address is looked up again, so the server follows Tailscale starting, stopping or
/// changing address. The Pair phone dialog also looks it up when it opens and every few seconds while open.
const RECHECK: Duration = Duration::from_secs(10);
/// Keys in the `settings` table.
pub const ON: &str = "remote_access";
pub const TOKEN: &str = "remote_token";
const COOKIE_NAME: &str = "harness_token";

/// Commands a phone may run, through the same handler the window uses. Left out: the terminal commands (the
/// WebSocket in `terminal` does their work), `open_url` and `open_pull_request` (the phone opens the address
/// itself, see src/transport.ts), and what only works at the Mac: the folder picker, the artifact webview, phone
/// access itself and the first-start setup (setup_check, open_setup_terminal, open_gh_login, end_setup). Until that
/// setup is finished, `guard` refuses all of these with `SETTING_UP`. `save_attachment` is not listed: it has a route
/// of its own, `attach`, for its raw body.
const REMOTE: &[&str] = &[
    "list_projects",
    "create_project",
    "rename_project",
    "reorder_projects",
    "archive_project",
    "unarchive_project",
    "delete_project",
    "set_project_session",
    "add_folder",
    "remove_folder",
    "repo_suggestions",
    "folder_options",
    "clone_repo",
    "start_assistant",
    "start_cloud",
    "end_cloud",
    "teleport_repo",
    "repo_folder",
    "checkout_folder",
    "get_settings",
    "save_settings",
    "update_status",
    "health",
    "account_usage",
    "release_history",
    "restart_to_update",
    "restart_app",
    "get_project_settings",
    "save_project_settings",
    "get_project_state",
    "save_project_state",
    // Not add_claude_account, remove_claude_account or set_claude_account_paused: accounts are managed at the Mac only.
    "list_claude_accounts",
    "list_paused_claude_accounts",
    // The phone can paste a secret an agent asked for; it only ever sends one, and reads back names and reasons.
    "secret_requests",
    "save_secret",
    "cancel_secret",
    "list_queue",
    "list_all_queue",
    "start_conversation",
    "queue_ahead",
    "queue_paused",
    "set_queue_paused",
    "add_queue_item",
    "confirm_queue_item",
    "retry_queue_item",
    "retry_work",
    "revise_queue_item",
    "hold_queue_item",
    "move_queue_item_to_project",
    "unhold_queue_item",
    "start_queue_item_now",
    "set_queue_item_overnight",
    "delete_queue_item",
    "queue_brief",
    "queue_image",
    "move_queue_item",
    "select_queue_item",
    "start_queue_item",
    "set_queue_item",
    "set_project_account",
    "set_project_automatic",
    "set_automatic",
    "set_project_production",
    "get_collapsed_groups",
    "save_collapsed_groups",
    "get_seen",
    "save_seen",
    "tmux_sessions",
    "list_remote_sessions",
    "transcript_log",
    "assistant_state",
    "session_artifacts",
    "git_repo",
    "pull_requests",
    "pr_verdicts",
    "swept_pull_requests",
    "commented_pull_requests",
    "pull_request_diff",
    "pull_request_tokens",
    "pull_request_image",
    "pull_request_url",
    "merge_pull_request",
    "ready_pull_request",
    "update_and_merge",
    "update_pull_request_branch",
    "disable_auto_merge",
    "clean_up_merged",
    "add_finishing_item",
    "approve_pull_request",
    "add_reviewer_and_approve",
    "markdown_files",
    "read_markdown",
    "browse_files",
    "add_important_file",
    "remove_important_file",
    "send_to_pane",
    "read_attachment",
    "pane_prompting",
    "pane_dialog",
    "end_teammate",
    "show_pane",
    "app_version",
    // Not push_phones or remove_push_phone: the list of phones is managed at the Mac.
    "push_status",
    "push_subscribe",
    "push_unsubscribe",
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
    /// This Mac's tailnet name while the HTTPS address is set up, and the loopback server behind it.
    https: Option<(String, JoinHandle<()>)>,
    /// Why there is no HTTPS address.
    https_error: Option<String>,
}

impl Remote {
    pub fn cut_off(&self) {
        self.epoch.send_replace(());
    }
}

/// What the Pair phone dialog shows.
#[derive(serde::Serialize)]
pub struct Status {
    on: bool,
    /// The address to open on the phone; None while the server is not running.
    url: Option<String>,
    /// The HTTPS address, from which the phone can install the app; None when it could not be set up.
    https_url: Option<String>,
    https_error: Option<String>,
    token: String,
    error: Option<String>,
}

fn read(c: &Connection) -> Result<(bool, String), String> {
    Ok((db::get_setting(c, ON)?.as_deref() == Some("true"), db::get_setting(c, TOKEN)?.unwrap_or_default()))
}

/// Phone access is switched on but the server is not listening, so the phone cannot connect (the status orb).
pub fn phone_cut_off(app: &AppHandle) -> bool {
    with_db(&app.state::<Db>(), read).is_ok_and(|(on, _)| on) && app.state::<Remote>().server.lock().is_ok_and(|s| s.ip.is_none())
}

/// 128 bits from the OS random source, as hex.
// The token is the phone server's only access control: never make it shorter.
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Starts, stops or moves the server to match the setting and the Tailscale address, and returns the result.
pub fn refresh(app: &AppHandle) -> Result<Status, String> {
    let (on, token) = with_db(&app.state::<Db>(), read)?;
    let remote = app.state::<Remote>();
    let mut server = remote.server.lock().map_err(|e| e.to_string())?;
    let (ip, ip_error) = match if on { tailscale_ip(server.ip) } else { Ok(None) } {
        Ok(ip) => (ip, None),
        Err(e) => (None, Some(e)),
    };
    if server.ip != ip {
        restart(app, &remote, &mut server, ip);
    }
    if ip.is_none() {
        server.error = ip_error;
    }
    Ok(Status {
        on,
        url: server.ip.map(|ip| format!("http://{ip}:{PORT}/")),
        https_url: server.https.as_ref().map(|(name, _)| format!("https://{name}:{HTTPS_PORT}/")),
        https_error: server.https_error.clone(),
        token: if on { token } else { String::new() },
        error: server.error.clone(),
    })
}

/// Stops the server, and starts it again on `ip` when there is one.
fn restart(app: &AppHandle, remote: &Remote, server: &mut Running, ip: Option<Ipv4Addr>) {
    if let Some(task) = server.task.take() {
        task.abort();
    }
    stop_https(server);
    remote.cut_off();
    server.ip = None;
    server.error = None;
    server.https_error = None;
    if let Some(ip) = ip {
        start(app, server, ip);
    }
}

/// Listens on `ip`, then sets up the HTTPS address.
fn start(app: &AppHandle, server: &mut Running, ip: Ipv4Addr) {
    let host = format!("{ip}:{PORT}");
    let listener = match listen((ip, PORT)) {
        Ok(listener) => listener,
        // `ip` stays None, so the next refresh tries again.
        Err(e) => {
            server.error = Some(format!("Could not listen on {host}: {e}"));
            return;
        }
    };
    server.task = Some(tauri::async_runtime::spawn(serve(app.clone(), host.clone(), format!("http://{host}"), listener)));
    server.ip = Some(ip);
    // shortcut: tried only when the server starts; a fix made in Tailscale needs phone access
    // switched off and on, as the message says. Retry on each refresh if that proves a nuisance.
    match start_https(app) {
        Ok(https) => server.https = Some(https),
        Err(e) => server.https_error = Some(e),
    }
}

/// Takes the HTTPS address down as the app quits. After a crash it stays in Tailscale, pointing at nothing (a phone
/// gets an error page from Tailscale), until Harness next runs with phone access on and takes it back.
pub fn stop(app: &AppHandle) {
    if let Ok(mut server) = app.state::<Remote>().server.lock() {
        stop_https(&mut server);
    }
}

fn listen(addr: (Ipv4Addr, u16)) -> std::io::Result<std::net::TcpListener> {
    std::net::TcpListener::bind(addr).and_then(|l| l.set_nonblocking(true).map(|()| l))
}

/// Runs the Tailscale command-line tool: from the PATH, else from the Tailscale app.
fn tailscale(args: &[&str]) -> Result<String, String> {
    // The Tailscale app's binary starts its GUI instead of answering unless it sees a terminal variable, and an app
    // started by macOS has none.
    let run = |program| {
        std::process::Command::new(program).args(args).env("TERM", "dumb").stdin(std::process::Stdio::null()).output()
    };
    let out = match run("tailscale") {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => run(TAILSCALE_APP),
        r => r,
    }
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            "Harness cannot find Tailscale's command-line tool: `tailscale` is not on the PATH and Tailscale is not in \
             the Applications folder."
                .to_string()
        }
        _ => format!("Could not run Tailscale's command-line tool: {e}"),
    })?;
    if !out.status.success() {
        return Err(format!("Tailscale answered: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether the HTTPS port of `name` is set up in `tailscale serve`: None when free, Some(true) when as Harness sets
/// it up, Some(false) when the user has put something else there.
fn serve_entry(name: &str) -> Result<Option<bool>, String> {
    let status: serde_json::Value = serde_json::from_str(&tailscale(&["serve", "status", "--json"])?).map_err(|e| e.to_string())?;
    if status["TCP"][HTTPS_PORT.to_string()].is_null() {
        return Ok(None);
    }
    let handlers = &status["Web"][format!("{name}:{HTTPS_PORT}")]["Handlers"];
    Ok(Some(handlers.as_object().is_some_and(|h| h.len() == 1) && handlers["/"]["Proxy"] == BACKEND))
}

/// Gives the server an HTTPS address on this Mac's tailnet name, through `tailscale serve` (tailnet only, never
/// funnel). `--bg` keeps it in Tailscale's settings until `stop_https` removes it; only Harness's own entry is
/// added or removed. Returns the name and the loopback server.
fn start_https(app: &AppHandle) -> Result<(String, JoinHandle<()>), String> {
    let status: serde_json::Value = serde_json::from_str(&tailscale(&["status", "--json"])?).map_err(|e| e.to_string())?;
    let name = status["Self"]["DNSName"].as_str().unwrap_or_default().trim_end_matches('.').to_string();
    let certs = status["CertDomains"].as_array().is_some_and(|d| d.iter().any(|d| d == name.as_str()));
    if name.is_empty() || !certs {
        return Err("Turn on MagicDNS and HTTPS certificates in the DNS page of the Tailscale admin console, then \
                    switch phone access off and on here."
            .to_string());
    }
    // Before `serve`, so a failure here leaves nothing behind in Tailscale.
    let listener = listen((Ipv4Addr::LOCALHOST, PORT)).map_err(|e| format!("Could not listen on 127.0.0.1:{PORT}: {e}"))?;
    let port = HTTPS_PORT.to_string();
    match serve_entry(&name)? {
        Some(false) => {
            return Err(format!(
                "Port {port} of {name} is already used by another `tailscale serve` setting. Remove it, then switch \
                 phone access off and on here."
            ))
        }
        Some(true) => {}
        None => drop(tailscale(&["serve", "--bg", "--yes", &format!("--https={port}"), BACKEND])?),
    }
    let host = format!("{name}:{port}");
    let task = tauri::async_runtime::spawn(serve(app.clone(), host.clone(), format!("https://{host}"), listener));
    Ok((name, task))
}

fn stop_https(server: &mut Running) {
    let Some((name, task)) = server.https.take() else { return };
    task.abort();
    if serve_entry(&name) == Ok(Some(true)) {
        let _ = tailscale(&["serve", &format!("--https={HTTPS_PORT}"), "off"]);
    }
}

/// Calls `refresh` every `RECHECK` for as long as the app runs. While phone access is off that is one database read.
pub fn watch(app: AppHandle) {
    std::thread::spawn(move || loop {
        let _ = refresh(&app);
        std::thread::sleep(RECHECK);
    });
}

/// This Mac's Tailscale address. None when Tailscale is not up; an error when it cannot be confirmed.
/// Other VPNs (NetBird, for one) also put 100.64.0.0/10 addresses on `utun` interfaces, so a candidate found there
/// is bound only once Tailscale's command-line tool names it. `confirmed`, the address already listened on, is
/// kept without asking again, since the tool takes about a second and this runs every `RECHECK`.
fn tailscale_ip(confirmed: Option<Ipv4Addr>) -> Result<Option<Ipv4Addr>, String> {
    let candidates = utun_cgnat_ips();
    if candidates.is_empty() {
        return Ok(None);
    }
    if confirmed.is_some_and(|ip| candidates.contains(&ip)) {
        return Ok(confirmed);
    }
    let out = tailscale(&["ip", "-4"]).map_err(|e| format!("Harness is not listening for the phone: it could not confirm this Mac's Tailscale address. {e}"))?;
    let ip: Ipv4Addr = out.trim().parse().map_err(|_| format!("Tailscale's command-line tool gave no IPv4 address: {}", out.trim()))?;
    // Not on an interface: Tailscale is stopped and the candidates belong to another VPN.
    Ok(candidates.contains(&ip).then_some(ip))
}

/// The IPv4 addresses in 100.64.0.0/10 on `utun` interfaces.
fn utun_cgnat_ips() -> Vec<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is only read here and freed once, after the last read.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return Vec::new();
        }
        let mut found = Vec::new();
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
                found.push(ip);
            }
        }
        libc::freeifaddrs(list);
        found
    }
}

#[derive(Clone)]
struct Server {
    app: AppHandle,
    /// `ip:port` or `name:port`, the only Host a request may name.
    host: String,
    /// The only Origin a request may name: the scheme and `host`.
    origin: String,
}

async fn serve(app: AppHandle, host: String, origin: String, listener: std::net::TcpListener) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    let state = Server { app, host, origin };
    let router = Router::new()
        .route("/pair", post(pair))
        // Before `/call/{cmd}` in effect: axum prefers the fixed path.
        .route("/call/save_attachment", post(attach).layer(DefaultBodyLimit::max(crate::attachments::MAX)))
        .route("/call/{cmd}", post(call))
        .route("/terminal", get(terminal))
        .fallback(page)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state);
    let _ = axum::serve(listener, router).await;
}

/// The one answer to a phone while the Mac's first-start setup is not finished; src/transport.ts knows it by its status.
const SETTING_UP: &str = "Harness on the Mac is still being set up. Try again once that is done.";

/// Whether the Mac's setup is finished. Until it is, this runs the Mac window's own check, one at a time and at most
/// every 2 seconds, so the answer does not depend on the window polling (it stops when hidden to the tray or before
/// it first loads). A request that arrives during a check waits for it, so only a check that found something missing
/// refuses the phone; the phone page sends several requests at once as it loads.
async fn setup_done(app: &AppHandle) -> bool {
    // When the last check finished.
    static LAST: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);
    if crate::setup::done() {
        return true;
    }
    let mut last = LAST.lock().await;
    // Found by the check this request waited for, or by the Mac window's.
    if crate::setup::done() {
        return true;
    }
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
        return false;
    }
    let _ = crate::setup_check(app.state::<Db>()).await;
    *last = Some(Instant::now());
    crate::setup::done()
}

fn reply(status: StatusCode, message: &str) -> Response {
    (status, [(CONTENT_TYPE, "application/json")], serde_json::Value::from(message).to_string()).into_response()
}

/// Constant time for equal lengths; the length is not secret.
pub(crate) fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn sent_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE_NAME)?.strip_prefix('='))
}

/// Runs before every request. A page on another name that resolves to this address (DNS rebinding) sends that name
/// as Host, and a page on another site sends its own Origin, so both are refused. Then only a request carrying the
/// token gets through, apart from `/pair`, which checks the token itself, the pairing page at `/`, and `PUBLIC`.
async fn guard(State(s): State<Server>, req: Request, next: Next) -> Response {
    if let Some(refused) = refused_origin(&s, req.headers()) {
        return refused;
    }
    let (on, token) = match with_db(&s.app.state::<Db>(), read) {
        Ok(v) => v,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    // The server stops when switched off, but a connection opened before may still be kept alive.
    if !on {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "Phone access is switched off on the Mac.");
    }
    let sent = sent_token(req.headers()).map(|t| same(t.as_bytes(), token.as_bytes()) && !token.is_empty());
    let path = req.uri().path().to_string();
    if allowed(sent, req.method(), &path) {
        // The page itself and /sw.js still load, so the phone can say so instead of "Can't connect".
        if sent == Some(true) && (path.starts_with("/call/") || path == "/terminal") && !setup_done(&s.app).await {
            return reply(StatusCode::LOCKED, SETTING_UP);
        }
        return next.run(req).await;
    }
    if req.method() == Method::GET && path == "/" {
        let note = if sent.is_some() { REFUSED_NOTE } else { "" };
        return ([(CONTENT_TYPE, "text/html; charset=utf-8")], PAIR_PAGE.replace("{note}", note)).into_response();
    }
    reply(StatusCode::UNAUTHORIZED, "This phone is not paired, or its pairing token was replaced. Reload the page.")
}

/// The refusal for a request whose Host is not this server or whose Origin is another site. A plain function, so no
/// borrow of the request is held across `next.run` in `guard`, which would make its future not Send.
fn refused_origin(s: &Server, headers: &HeaderMap) -> Option<Response> {
    let header = |name| headers.get(name).map(|v| v.to_str().ok());
    if header(HOST) != Some(Some(s.host.as_str())) {
        return Some(reply(StatusCode::FORBIDDEN, "Open the address shown under Pair phone in Harness on the Mac."));
    }
    if header(ORIGIN).is_some_and(|o| o != Some(s.origin.as_str())) {
        return Some(reply(StatusCode::FORBIDDEN, "Requests from other sites are refused."));
    }
    None
}

/// Whether `guard` lets a request through to its route: it carries the token, or it is `/pair` or a `PUBLIC` file.
fn allowed(sent: Option<bool>, method: &Method, path: &str) -> bool {
    sent == Some(true) || path == "/pair" || (method == Method::GET && PUBLIC.contains(&path))
}

/// Checks the token typed on the pairing page and keeps it in a cookie, which the browser then sends with every
/// request, the WebSocket included, so the token never goes in an address. HttpOnly keeps it from page scripts,
/// Secure on the HTTPS address from plain HTTP. Max-Age is the most browsers allow.
///
/// SameSite=Lax, not Strict: Chrome on Android treats opening the installed app from the home screen as arriving
/// from another app, and sends no Strict cookie with that first page load, so the phone would be asked to pair
/// again. Lax cookies also go with that load, but still not with requests other sites' pages make here (fetches,
/// form posts, frames, WebSockets); a link from another site can only open the app in the paired phone's own tab.
///
/// An empty body takes the token from the cookie instead: the pairing page sends one when it loads, since a cookie
/// held back from the page load still goes with the page's own requests. That pairs a phone whose cookie was set
/// before it was Lax without asking for the token, and gives it the cookie as it is now.
async fn pair(State(s): State<Server>, headers: HeaderMap, body: String) -> Response {
    let token = match with_db(&s.app.state::<Db>(), read) {
        Ok((_, t)) => t,
        Err(e) => return reply(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let typed = typed_token(&body, &headers);
    if token.is_empty() || !same(typed.as_bytes(), token.as_bytes()) {
        return reply(StatusCode::UNAUTHORIZED, "The Mac refused this token.");
    }
    if !setup_done(&s.app).await {
        return reply(StatusCode::LOCKED, SETTING_UP);
    }
    (StatusCode::NO_CONTENT, [(SET_COOKIE, pairing_cookie(typed, &s.origin))]).into_response()
}

/// The token in the body, or from the cookie when the body is empty.
fn typed_token<'a>(body: &'a str, headers: &'a HeaderMap) -> &'a str {
    match body.trim() {
        "" => sent_token(headers).unwrap_or_default(),
        t => t,
    }
}

fn pairing_cookie(typed: &str, origin: &str) -> String {
    let secure = if origin.starts_with("https:") { "; Secure" } else { "" };
    format!("{COOKIE_NAME}={typed}; Path=/; HttpOnly; SameSite=Lax; Max-Age=34560000{secure}")
}

async fn call(State(s): State<Server>, Path(cmd): Path<String>, body: Bytes) -> Response {
    if !REMOTE.contains(&cmd.as_str()) {
        return reply(StatusCode::FORBIDDEN, &format!("{cmd} cannot be used from a phone."));
    }
    let args: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return reply(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match invoke(&s.app, cmd, args).await {
        Ok(InvokeResponse::Ok(InvokeResponseBody::Json(json))) => ([(CONTENT_TYPE, "application/json")], json).into_response(),
        Ok(InvokeResponse::Ok(InvokeResponseBody::Raw(bytes))) => bytes.into_response(),
        Ok(InvokeResponse::Err(e)) => {
            (StatusCode::BAD_REQUEST, [(CONTENT_TYPE, "application/json")], e.0.to_string()).into_response()
        }
        Err((status, e)) => reply(status, &e),
    }
}

/// `save_attachment` for the phone: the body is the image's bytes, read only up to `attachments::MAX`, so an
/// oversized upload is cut off at that size and never held whole in memory or written to disk.
async fn attach(State(s): State<Server>, body: Result<Bytes, BytesRejection>) -> Response {
    let body = match body {
        Ok(b) => b,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return reply(e.status(), crate::attachments::TOO_LARGE),
        Err(e) => return reply(e.status(), &e.body_text()),
    };
    match tauri::async_runtime::spawn_blocking(move || crate::attachments::save(&s.app, &body)).await {
        Ok(Ok(path)) => reply(StatusCode::OK, &path),
        Ok(Err(e)) => reply(StatusCode::BAD_REQUEST, &e),
        Err(e) => reply(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// Runs a command through the main window's own invoke handler, so arguments, state and errors are handled exactly
/// as for the window. The request names the window's own address, so Tauri treats it as the window's call. Callers
/// decide which commands may be run: the phone's `call` and the assistant's tools (tools.rs).
pub(crate) async fn invoke(app: &AppHandle, cmd: String, args: serde_json::Value) -> Result<InvokeResponse, (StatusCode, String)> {
    let Some(webview) = app.get_webview_window("main") else {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "The app's window is closed.".into()));
    };
    let invoke_key = app.invoke_key().to_string();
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
        return Err((StatusCode::INTERNAL_SERVER_ERROR, e));
    }
    rx.await.map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "The command gave no answer.".into()))
}

#[derive(serde::Deserialize)]
struct Open {
    session: String,
    rows: u16,
    cols: u16,
}

/// Input from the phone's terminal: typed text, a new size, or a ping the page sends on becoming visible to learn
/// whether the socket still reaches the Mac (answered with `{"pong":true}`).
#[derive(serde::Deserialize)]
struct Input {
    data: Option<String>,
    ping: Option<bool>,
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
    let (tx, output) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let opened = terms.open(&id, &open.session, open.rows, open.cols, move |bytes| drop(tx.send(bytes)));
    let first = match &opened {
        Ok(()) => serde_json::json!({}),
        Err(e) => serde_json::json!({ "error": e }),
    };
    let epoch = app.state::<Remote>().epoch.subscribe();
    if socket.send(Message::Text(first.to_string().into())).await.is_ok() && opened.is_ok() {
        pump(&terms, &id, &mut socket, output, epoch).await;
    }
    let _ = terms.close(&id);
}

/// Sends the terminal's output to the socket and the socket's input to the terminal, until either ends or the
/// epoch changes.
async fn pump(
    terms: &Terminals,
    id: &str,
    socket: &mut WebSocket,
    mut output: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    mut epoch: watch::Receiver<()>,
) {
    loop {
        tokio::select! {
            bytes = output.recv() => match bytes {
                Some(b) => if socket.send(Message::Binary(b.into())).await.is_err() { break },
                None => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(text))) => if !handle_input(terms, id, socket, &text).await { break },
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = epoch.changed() => break,
        }
    }
}

/// Acts on one input message from the phone; false when the socket should close.
async fn handle_input(terms: &Terminals, id: &str, socket: &mut WebSocket, text: &str) -> bool {
    let Ok(input) = serde_json::from_str::<Input>(text) else { return false };
    if let Some(data) = input.data {
        let _ = terms.write(id, data.as_bytes());
    }
    if let (Some(rows), Some(cols)) = (input.rows, input.cols) {
        let _ = terms.resize(id, rows, cols);
    }
    input.ping != Some(true) || socket.send(Message::Text(r#"{"pong":true}"#.into())).await.is_ok()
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
const PAIR_PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="dark">
<meta name="theme-color" content="#1c1c1e">
<link rel="manifest" href="/manifest.json">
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
<label for=token>Pairing token, from Pair phone in Harness on the Mac</label>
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
    if (res.ok) {
      // A new pairing (not the empty cookie check) shows the welcome steps again; the key is read by PhoneWelcome in src/App.tsx.
      if (token) localStorage.removeItem("phoneWelcomeDone");
      return location.reload();
    }
    if (!token) return;
    message.textContent = res.status === 401
      ? "The Mac refused this token. Check it against Pair phone in Harness on the Mac."
      : "The Mac answered: " + (await res.json());
  } catch {
    message.textContent = "Cannot reach the Mac. Check that Tailscale is on, on this phone and on the Mac, and that Harness is open there with phone access switched on.";
  }
}
document.querySelector("form").onsubmit = (e) => {
  e.preventDefault();
  pair(document.getElementById("token").value);
};
// The QR code in the Pair phone dialog opens this address with the token after the # sign. Take it out of the address
// at once, so it is not left in the address bar, history or a bookmark, and send it as if typed. Only sent, never put
// in the page.
const fromLink = location.hash.slice(1);
if (fromLink) {
  history.replaceState(null, "", location.pathname + location.search);
  pair(fromLink);
} else {
  // An empty token asks the Mac to check the cookie this phone may already hold; see `pair` in remote.rs.
  pair("");
}
</script>
</body>
</html>
"##;
