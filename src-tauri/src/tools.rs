//! The assistant's tools: an MCP server (JSON-RPC over HTTP, plain JSON answers) on 127.0.0.1 only, on a port and with
//! a bearer token both made at each app start, for the one Claude Code session `start_assistant` runs. A tool runs only
//! the commands named in `TOOLS`, through the same handler as the phone (`remote::invoke`), never the phone's `REMOTE`.
//!
//! Any process on this Mac can reach the port, so the token is what keeps them out; the Host and Origin checks stop
//! web pages (DNS rebinding, other sites).

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tauri::ipc::{InvokeResponse, InvokeResponseBody};
use tauri::{AppHandle, Manager};

use crate::{db, git, remote, with_db, Db};

/// Kept as app state; absent when the server could not start.
pub struct Tools {
    /// Made at each app start and kept in the assistant's tmux session, so a session started before the app last
    /// started, which holds an old port and token, is found and restarted. Not secret.
    pub start: String,
}

/// The MCP server's name in the config file, so tool names are `mcp__harness__<tool>`.
const SERVER: &str = "harness";
/// Where `request_feature` files issues; never taken from the model.
const FEATURE_REPO: &str = "codeallthethingz/harness-harness";
/// The most bytes of free text a tool takes.
const MAX_TEXT: usize = 20_000;
const MAX_TITLE: usize = 200;

struct Tool {
    name: &'static str,
    /// Left out of `--allowedTools`, so Claude Code asks the user in the terminal before each call.
    ask: bool,
    description: &'static str,
    /// Name, JSON type and description of each argument; all are required.
    args: &'static [(&'static str, &'static str, &'static str)],
}

const ID: (&str, &str, &str) = ("id", "string", "The project's id, from list_projects.");

const TOOLS: &[Tool] = &[
    Tool { name: "list_projects", ask: false, description: "Lists every project: id, name, whether archived, whether set to production quality, its folders, and whether its Orchestrator runs.", args: &[] },
    Tool { name: "create_project", ask: false, description: "Creates a project and returns its id.", args: &[("name", "string", "The project's name.")] },
    Tool { name: "rename_project", ask: false, description: "Renames a project.", args: &[ID, ("name", "string", "The new name.")] },
    Tool { name: "set_project_production", ask: false, description: "Sets a project to production quality (true) or prototype (false). Refused while its Orchestrator runs.", args: &[ID, ("production", "boolean", "True for production quality.")] },
    Tool { name: "add_repository", ask: false, description: "Adds a folder to a project: a GitHub repository as owner/name is cloned into the project's folder first; an absolute path to an existing folder on this Mac is added as it is. A folder that does not exist yet, as an absolute path or a plain name (no slashes, meaning a folder of that name directly in the folders location), is created first, but only inside the folders location set in Harness's Settings and only one level deep: its parent folder must exist.", args: &[ID, ("repository", "string", "owner/name; an absolute folder path; or a plain folder name for a new folder in the folders location.")] },
    Tool { name: "start_orchestrator", ask: false, description: "Starts a project's Orchestrator. Add the project's folders first.", args: &[ID] },
    Tool { name: "send_task", ask: false, description: "Gives a project's Orchestrator a task, starting it if it is not running.", args: &[ID, ("kind", "string", "bug, feature or research."), ("text", "string", "The task, in the user's words.")] },
    Tool { name: "unarchive_project", ask: false, description: "Brings an archived project back to the project list.", args: &[ID] },
    Tool { name: "archive_project", ask: true, description: "Archives a project: it leaves the project list and its Orchestrator, sub-agents and cloud sessions are stopped; nothing on disk changes.", args: &[ID] },
    Tool { name: "create_repository", ask: true, description: "Creates a new private GitHub repository, clones it into the project's folder and adds it to the project.", args: &[ID, ("repository", "string", "owner/name of the new repository.")] },
    Tool { name: "request_feature", ask: true, description: "Files a feature request for the Harness app itself as a GitHub issue.", args: &[("title", "string", "A short title."), ("body", "string", "What the user wants, in plain words.")] },
];

/// The `--allowedTools` value: every tool that does not ask first.
pub fn allowed() -> String {
    TOOLS.iter().filter(|t| !t.ask).map(|t| format!("mcp__{SERVER}__{}", t.name)).collect::<Vec<_>>().join(",")
}

/// Appended to the assistant's system prompt.
pub const RULES: &str = "# Operating Harness
You operate the Harness app for the user through the harness tools. You have no other tools.
- Do the steps of an instruction in order. Stop at the first step that fails and say what happened, with the tool's message.
- A project's folders should be added before its Orchestrator is started.
- When done, say what you did in one or two lines.
- Never put project names, folder paths or anything else from this Mac into request_feature unless the user wrote it in the request.
";

/// The config file Claude Code reads with `--mcp-config`. It holds the token, so only the user may read it.
pub fn config_file(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::data_dir(app)?.join("assistant-mcp.json"))
}

/// Binds the server on a free loopback port, writes the config file and starts serving. Called once, at app start.
pub fn start(app: &AppHandle) -> Result<Tools, String> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = remote::new_token()?;
    let config = json!({ "mcpServers": { (SERVER): {
        "type": "http",
        "url": format!("http://127.0.0.1:{port}/mcp"),
        "headers": { "Authorization": format!("Bearer {token}") },
    }}});
    write_private(&config_file(app)?, &config.to_string())?;
    let server = Server { app: app.clone(), hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")], token };
    tauri::async_runtime::spawn(serve(server, listener));
    Ok(Tools { start: uuid::Uuid::new_v4().to_string() })
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("Could not write the assistant's settings file: {e}");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path).map_err(fail)?;
    // `mode` applies only to a new file.
    f.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(fail)?;
    f.write_all(text.as_bytes()).map_err(fail)
}

#[derive(Clone)]
struct Server {
    app: AppHandle,
    hosts: [String; 2],
    token: String,
}

async fn serve(server: Server, listener: std::net::TcpListener) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    let router = Router::new()
        .route("/mcp", post(mcp))
        .layer(middleware::from_fn_with_state(server.clone(), guard))
        .with_state(server);
    let _ = axum::serve(listener, router).await;
}

async fn guard(State(s): State<Server>, req: Request, next: Next) -> Response {
    {
        let headers = req.headers();
        let host = headers.get(HOST).and_then(|v| v.to_str().ok());
        if !host.is_some_and(|h| s.hosts.iter().any(|a| a == h)) || headers.contains_key(ORIGIN) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let sent = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        if !sent.is_some_and(|t| remote::same(t.as_bytes(), s.token.as_bytes())) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    next.run(req).await
}

/// One JSON-RPC message. Notifications get 202 and no body; no event stream is offered.
async fn mcp(State(s): State<Server>, body: Bytes) -> Response {
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return answer(Value::Null, Err((-32700, "Not JSON.".into())));
    };
    let Some(id) = msg.get("id").cloned() else { return StatusCode::ACCEPTED.into_response() };
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER, "version": s.app.package_info().version.to_string() },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": TOOLS.iter().map(schema).collect::<Vec<_>>() })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let (text, error) = match run(&s.app, name, &params["arguments"]).await {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            };
            Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": error }))
        }
        m => Err((-32601, format!("Unknown method {m}."))),
    };
    answer(id, result)
}

fn answer(id: Value, result: Result<Value, (i64, String)>) -> Response {
    let body = match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    };
    ([(CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

fn schema(t: &Tool) -> Value {
    let properties: serde_json::Map<String, Value> =
        t.args.iter().map(|(n, ty, d)| (n.to_string(), json!({ "type": ty, "description": d }))).collect();
    let required: Vec<&str> = t.args.iter().map(|a| a.0).collect();
    json!({ "name": t.name, "description": t.description, "inputSchema": { "type": "object", "properties": properties, "required": required } })
}

/// A string argument, trimmed; refused when missing, empty, longer than `max` bytes or holding control characters
/// other than line breaks and tabs.
fn text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, String> {
    let t = args[key].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or(format!("{key} is missing."))?;
    if t.len() > max {
        return Err(format!("{key} is longer than {max} bytes."));
    }
    if t.chars().any(|c| c.is_control() && !"\n\t".contains(c)) {
        return Err(format!("{key} holds control characters."));
    }
    Ok(t)
}

/// The `id` argument, refused unless it names a project.
fn project(app: &AppHandle, args: &Value) -> Result<db::Project, String> {
    let id = args["id"].as_str().unwrap_or_default();
    uuid::Uuid::parse_str(id).map_err(|_| format!("No project with id {id}."))?;
    let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true))?;
    projects.into_iter().find(|p| p.id == id).ok_or(format!("No project with id {id}."))
}

/// A GitHub `owner/name`, never a URL.
fn github_repo<'a>(args: &'a Value) -> Result<&'a str, String> {
    let repo = text(args, "repository", 200)?;
    if repo.contains(':') || git::repo_name(repo).is_err() {
        return Err(format!("Give the repository as owner/name, not \"{repo}\"."));
    }
    Ok(repo)
}

/// Runs a window command by name and gives back its answer, or its own error message.
async fn command(app: &AppHandle, cmd: &str, args: Value) -> Result<Value, String> {
    match remote::invoke(app, cmd.to_string(), args).await {
        Ok(InvokeResponse::Ok(InvokeResponseBody::Json(j))) => serde_json::from_str(&j).map_err(|e| e.to_string()),
        Ok(InvokeResponse::Ok(InvokeResponseBody::Raw(_))) => Ok(Value::Null),
        Ok(InvokeResponse::Err(e)) => Err(e.0.as_str().map_or_else(|| e.0.to_string(), String::from)),
        Err((_, e)) => Err(e),
    }
}

/// Runs `f` off the async runtime, as `git`, `gh` and tmux block.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

async fn run(app: &AppHandle, name: &str, args: &Value) -> Result<String, String> {
    match name {
        "list_projects" => {
            let app = app.clone();
            blocking(move || {
                let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true))?;
                let list: Vec<Value> = projects
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "name": p.name,
                            "archived": p.archived,
                            "production": p.production,
                            "folders": p.folders.iter().map(|f| &f.path).collect::<Vec<_>>(),
                            "orchestrator_running": crate::running_orchestrator(&projects, p).is_some(),
                        })
                    })
                    .collect();
                Ok(Value::from(list).to_string())
            })
            .await
        }
        "create_project" => {
            let name = db::validate_name(text(args, "name", MAX_TITLE)?)?;
            let p = command(app, "create_project", json!({ "name": name })).await?;
            Ok(json!({ "id": p["id"], "name": p["name"] }).to_string())
        }
        "rename_project" => {
            let p = project(app, args)?;
            let name = db::validate_name(text(args, "name", MAX_TITLE)?)?;
            command(app, "rename_project", json!({ "id": p.id, "name": name })).await?;
            Ok(format!("Renamed to {name}."))
        }
        "set_project_production" => {
            let p = project(app, args)?;
            let production = args["production"].as_bool().ok_or("production must be true or false.")?;
            let app = app.clone();
            blocking(move || {
                // Held so an Orchestrator cannot start between the check and the change.
                let _starting = crate::STARTING.lock().unwrap_or_else(|e| e.into_inner());
                let projects = with_db(&app.state::<Db>(), |c| db::list_projects(c, true))?;
                if crate::running_orchestrator(&projects, &p).is_some() {
                    return Err("This project's Orchestrator is running and would not be told. Change the quality switch in the Harness app instead.".into());
                }
                crate::set_project_production(app.state::<Db>(), p.id, production)?;
                Ok(String::from(if production { "Set to production quality." } else { "Set to prototype." }))
            })
            .await
        }
        "add_repository" => {
            let p = project(app, args)?;
            let given = text(args, "repository", 4096)?;
            let path = if given.starts_with('/') || !given.contains('/') {
                let given = given.to_string();
                let home = app.path().home_dir().map_err(|e| e.to_string())?;
                // As Settings shows it, the default included.
                let saved = with_db(&app.state::<Db>(), crate::folders_location)?;
                let path = blocking(move || crate::workspace::folder(&home, &saved, &given)).await?;
                path.to_string_lossy().into_owned()
            } else {
                let repo = github_repo(args)?;
                let cloned = command(app, "clone_repo", json!({ "id": p.id, "repo": repo })).await?;
                cloned.as_str().ok_or("The clone gave no folder.")?.to_string()
            };
            add_folder(app, &p, &path).await
        }
        "start_orchestrator" => {
            let p = project(app, args)?;
            command(app, "start_orchestrator", json!({ "id": p.id })).await?;
            Ok("Started the Orchestrator.".into())
        }
        "send_task" => {
            let p = project(app, args)?;
            let kind = text(args, "kind", 20)?;
            let task = text(args, "text", MAX_TEXT)?;
            command(app, "send_task", json!({ "id": p.id, "kind": kind, "text": task })).await?;
            Ok("Sent.".into())
        }
        "unarchive_project" | "archive_project" => {
            let p = project(app, args)?;
            command(app, name, json!({ "id": p.id })).await?;
            Ok("Done.".into())
        }
        "create_repository" => {
            let p = project(app, args)?;
            let repo = github_repo(args)?.to_string();
            let home = app.path().home_dir().map_err(|e| e.to_string())?;
            let id = p.id.clone();
            let path = blocking(move || {
                let dir = crate::workspace::ensure(&home, &id)?;
                let dest = dir.join(git::repo_name(&repo)?);
                if dest.exists() {
                    return Err(format!("{} already exists.", dest.display()));
                }
                // Always private; `--clone` clones into a folder named for the repository, in `dir`.
                gh(&dir, &["repo", "create", &repo, "--private", "--clone"])?;
                Ok(dest.to_string_lossy().into_owned())
            })
            .await?;
            add_folder(app, &p, &path).await
        }
        "request_feature" => {
            let title = format!("--title={}", text(args, "title", MAX_TITLE)?);
            let body = format!("--body={}", text(args, "body", MAX_TEXT)?);
            let home = app.path().home_dir().map_err(|e| e.to_string())?;
            let url = blocking(move || gh(&home, &["issue", "create", "--repo", FEATURE_REPO, &title, &body])).await?;
            Ok(format!("Filed {}", url.trim()))
        }
        _ => Err(format!("There is no tool named {name}.")),
    }
}

async fn add_folder(app: &AppHandle, p: &db::Project, path: &str) -> Result<String, String> {
    let added = command(app, "add_folder", json!({ "id": p.id, "path": path })).await?;
    let app2 = app.clone();
    let p2 = p.clone();
    let running = blocking(move || {
        let projects = with_db(&app2.state::<Db>(), |c| db::list_projects(c, true))?;
        Ok(crate::running_orchestrator(&projects, &p2).is_some())
    })
    .await?;
    Ok(match (added.as_bool() == Some(true), running) {
        (false, _) => format!("{path} was already in the project."),
        (true, true) => format!("Added {path}. The Orchestrator is running and gets it as a working folder the next time it starts."),
        (true, false) => format!("Added {path}."),
    })
}

/// Runs `gh` in `cwd` with the arguments as given, never through a shell and never waiting for input.
fn gh(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("gh")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "`gh` is not installed or not on the app's PATH.".to_string(),
            _ => e.to_string(),
        })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("gh failed.").trim().to_string())
}
