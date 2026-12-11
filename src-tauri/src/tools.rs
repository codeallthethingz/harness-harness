//! The Harness tools: an MCP server (JSON-RPC over HTTP, plain JSON answers) on 127.0.0.1 only, on a port and with
//! a bearer token kept from the last app start, for the Claude Code session `start_assistant` runs and for every
//! conversation (queue.rs `talk`). A tool runs only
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
pub const MAX_TEXT: usize = 20_000;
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
const TASK: (&str, &str, &str) = ("task", "integer", "The task's number, from list_tasks.");
/// The states `set_task_status` may set, as the queue page lets the user: on hold, or back in the queue.
const STATUSES: [&str; 2] = ["hold", "queued"];

const TOOLS: &[Tool] = &[
    Tool { name: "list_projects", ask: false, description: "Lists every project: id, name, whether archived, whether set to production quality, whether its queue is paused, and its folders.", args: &[] },
    Tool { name: "create_project", ask: false, description: "Creates a project and returns its id.", args: &[("name", "string", "The project's name.")] },
    Tool { name: "rename_project", ask: false, description: "Renames a project.", args: &[ID, ("name", "string", "The new name.")] },
    Tool { name: "set_project_production", ask: false, description: "Sets a project to production quality (true) or prototype (false). Queue workers already running keep the rules they started with.", args: &[ID, ("production", "boolean", "True for production quality.")] },
    Tool { name: "add_repository", ask: false, description: "Adds a folder to a project: a GitHub repository as owner/name is cloned into the project's folder first; an absolute path to an existing folder on this Mac is added as it is. A folder that does not exist yet, as an absolute path or a plain name (no slashes, meaning a folder of that name directly in the folders location), is created first, but only inside the folders location set in Harness's Settings and only one level deep: its parent folder must exist.", args: &[ID, ("repository", "string", "owner/name; an absolute folder path; or a plain folder name for a new folder in the folders location.")] },
    Tool { name: "add_task", ask: false, description: "Adds a task to a project's queue, where a worker picks it up. Add the project's folders first.", args: &[ID, ("text", "string", "The task, in the user's words.")] },
    Tool { name: "list_tasks", ask: false, description: "Lists a project's queue in order: each task's number, state and first line. States: triaging, queued, hold, failed, working, checks, work_failed, stopped, proposed.", args: &[ID] },
    Tool { name: "move_task", ask: false, description: "Moves a queued or held task to the bottom of another project's queue, on hold. A task a worker has taken cannot be moved.", args: &[TASK, ("id", "string", "The id of the project to move it to, from list_projects.")] },
    Tool { name: "set_task_status", ask: false, description: "Puts a queued task on hold (hold), or a held task back in the queue in the same place (queued).", args: &[TASK, ("status", "string", "hold or queued.")] },
    Tool { name: "set_queue_paused", ask: false, description: "Pauses (true) or resumes (false) a project's queue: while paused no new worker starts in it; workers already running carry on.", args: &[ID, ("paused", "boolean", "True to pause.")] },
    Tool { name: "start_conversation", ask: false, description: "Starts a conversation in a project: a Claude session the user talks to on the project's page, for research or questions.", args: &[ID, ("text", "string", "The first message, in the user's words.")] },
    Tool { name: "unarchive_project", ask: false, description: "Brings an archived project back to the project list.", args: &[ID] },
    Tool { name: "archive_project", ask: true, description: "Archives a project: it leaves the project list and its queue workers, conversations and cloud sessions are stopped; nothing on disk changes.", args: &[ID] },
    Tool { name: "create_repository", ask: true, description: "Creates a new private GitHub repository, clones it into the project's folder and adds it to the project.", args: &[ID, ("repository", "string", "owner/name of the new repository.")] },
    Tool { name: "request_feature", ask: true, description: "Files a feature request for the Harness app itself as a GitHub issue.", args: &[("title", "string", "A short title."), ("body", "string", "What the user wants, in plain words.")] },
];

/// The `--allowedTools` value: every tool that does not ask first.
pub fn allowed() -> String {
    TOOLS.iter().filter(|t| !t.ask).map(|t| format!("mcp__{SERVER}__{}", t.name)).collect::<Vec<_>>().join(",")
}

/// The `claude` flags that give a session these tools, or nothing when the server did not start.
pub fn flags(app: &AppHandle) -> Result<String, String> {
    if app.try_state::<Tools>().is_none() {
        return Ok(String::new());
    }
    Ok(format!(
        " --mcp-config {} --allowedTools {}",
        crate::tmux::shell_quote(&config_file(app)?.to_string_lossy()),
        crate::tmux::shell_quote(&allowed())
    ))
}

/// Appended to the assistant's system prompt.
pub const RULES: &str = "# Operating Harness
You operate the Harness app for the user through the harness tools. You have no other tools.
- Do the steps of an instruction in order. Stop at the first step that fails and say what happened, with the tool's message.
- A project's folders should be added before a task is added to its queue.
- When done, say what you did in one or two lines.
- Never put project names, folder paths or anything else from this Mac into request_feature unless the user wrote it in the request.
";

/// The config file Claude Code reads with `--mcp-config`. It holds the token, so only the user may read it.
pub fn config_file(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::data_dir(app)?.join("assistant-mcp.json"))
}

/// Binds the server on a free loopback port, writes the config file and starts serving. Called once, at app start.
/// The port and token of the last app start are kept, so a conversation started before a restart, which holds the
/// old config, still reaches the tools.
/// shortcut: when the old port is taken, a new one is bound and such a conversation has no tools until it restarts.
pub fn start(app: &AppHandle) -> Result<Tools, String> {
    let old = std::fs::read_to_string(config_file(app)?).ok().and_then(|t| previous(&t));
    let bind = |port| std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port));
    let listener = old.as_ref().and_then(|(port, _)| bind(*port).ok()).map_or_else(|| bind(0), Ok).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = match old {
        Some((_, token)) => token,
        None => remote::new_token()?,
    };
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

/// The port and token in a config file `start` wrote.
fn previous(config: &str) -> Option<(u16, String)> {
    let server = &serde_json::from_str::<Value>(config).ok()?["mcpServers"][SERVER];
    let port = server["url"].as_str()?.strip_prefix("http://127.0.0.1:")?.strip_suffix("/mcp")?.parse().ok()?;
    let token = server["headers"]["Authorization"].as_str()?.strip_prefix("Bearer ")?;
    (!token.is_empty()).then(|| (port, token.to_string()))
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

/// The `task` argument as a number; whether it names a task is for the database to say.
fn task_number(args: &Value) -> Result<i64, String> {
    args["task"].as_i64().filter(|n| *n > 0).ok_or("task must be a task's number, from list_tasks.".into())
}

/// The `task` argument, refused unless it names a task in a queue (a conversation is not one).
fn task(app: &AppHandle, args: &Value) -> Result<db::QueueItem, String> {
    let n = task_number(args)?;
    let item = with_db(&app.state::<Db>(), |c| db::queue_item(c, n)).map_err(|_| format!("No task {n}."))?;
    if item.state == "talking" {
        return Err(format!("No task {n}."));
    }
    Ok(item)
}

/// The `status` argument, one of `STATUSES`, and the state a task must be in to take it.
fn status(args: &Value) -> Result<(&'static str, &'static str), String> {
    match args["status"].as_str() {
        Some("hold") => Ok(("hold", "queued")),
        Some("queued") => Ok(("queued", "hold")),
        _ => Err(format!("status must be one of {}.", STATUSES.join(", "))),
    }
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
                let paused = with_db(&app.state::<Db>(), crate::queue::paused)?;
                let list: Vec<Value> = projects
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "name": p.name,
                            "archived": p.archived,
                            "production": p.production,
                            "paused": paused.contains(&p.id),
                            "folders": p.folders.iter().map(|f| &f.path).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                Ok(Value::from(list).to_string())
            })
            .await
        }
        "list_tasks" => {
            let p = project(app, args)?;
            let items = with_db(&app.state::<Db>(), |c| db::queue_items(c, &p.id))?;
            let list: Vec<Value> = items
                .iter()
                .map(|i| json!({ "task": i.id, "state": i.state, "first_line": i.text.lines().next().unwrap_or_default() }))
                .collect();
            Ok(Value::from(list).to_string())
        }
        "move_task" => {
            let item = task(app, args)?;
            let p = project(app, args)?;
            if item.project_id == p.id {
                return Err(format!("Task {} is already in {}.", item.id, p.name));
            }
            if !STATUSES.contains(&item.state.as_str()) {
                return Err(format!("Task {} is {}: only a queued or held task can be moved.", item.id, item.state));
            }
            command(app, "move_queue_item_to_project", json!({ "id": item.id, "project": p.id })).await?;
            Ok(format!("Moved task {} to the bottom of {}'s queue, on hold.", item.id, p.name))
        }
        "set_task_status" => {
            let item = task(app, args)?;
            let (to, from) = status(args)?;
            if item.state == to {
                return Ok(format!("Task {} is already {to}.", item.id));
            }
            if item.state != from {
                return Err(format!("Task {} is {}: only a {from} task can be set to {to}.", item.id, item.state));
            }
            let cmd = if to == "hold" { "hold_queue_item" } else { "unhold_queue_item" };
            command(app, cmd, json!({ "id": item.id })).await?;
            Ok(format!("Task {} is now {to}.", item.id))
        }
        "set_queue_paused" => {
            let p = project(app, args)?;
            let paused = args["paused"].as_bool().ok_or("paused must be true or false.")?;
            command(app, "set_queue_paused", json!({ "project": p.id, "on": paused })).await?;
            Ok(String::from(if paused { "Paused the queue." } else { "Resumed the queue." }))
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
            crate::set_project_production(app.state::<Db>(), p.id, production)?;
            Ok(String::from(if production { "Set to production quality." } else { "Set to prototype." }))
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
        "add_task" | "start_conversation" => {
            let p = project(app, args)?;
            let task = text(args, "text", MAX_TEXT)?;
            let cmd = if name == "add_task" { "add_queue_item" } else { "start_conversation" };
            command(app, cmd, json!({ "project": p.id, "text": task, "images": [] })).await?;
            Ok(String::from(if name == "add_task" { "Added to the queue." } else { "Started the conversation." }))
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
    Ok(if added.as_bool() == Some(true) { format!("Added {path}.") } else { format!("{path} was already in the project.") })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_number_takes_a_positive_integer_only() {
        assert_eq!(task_number(&json!({ "task": 12 })), Ok(12));
        for bad in [json!({}), json!({ "task": "12" }), json!({ "task": 0 }), json!({ "task": -3 }), json!({ "task": 1.5 })] {
            assert!(task_number(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn status_takes_hold_or_queued_and_the_state_it_comes_from() {
        assert_eq!(status(&json!({ "status": "hold" })), Ok(("hold", "queued")));
        assert_eq!(status(&json!({ "status": "queued" })), Ok(("queued", "hold")));
        for bad in [json!({}), json!({ "status": "working" }), json!({ "status": "Hold" }), json!({ "status": true })] {
            assert!(status(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn previous_reads_back_the_port_and_token_start_wrote() {
        let config = json!({ "mcpServers": { (SERVER): {
            "type": "http", "url": "http://127.0.0.1:4321/mcp", "headers": { "Authorization": "Bearer abc" },
        }}});
        assert_eq!(previous(&config.to_string()), Some((4321, "abc".into())));
        assert_eq!(previous("not json"), None);
        assert_eq!(previous(&json!({ "mcpServers": { (SERVER): { "url": "http://example.com:1/mcp", "headers": { "Authorization": "Bearer abc" } } } }).to_string()), None);
        assert_eq!(previous(&json!({ "mcpServers": { (SERVER): { "url": "http://127.0.0.1:1/mcp", "headers": { "Authorization": "Bearer " } } } }).to_string()), None);
    }
}
