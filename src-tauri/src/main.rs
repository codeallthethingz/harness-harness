mod db;
mod git;
mod sessions;
mod terminal;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use db::Project;
use rusqlite::Connection;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, RunEvent, State};
use terminal::Terminals;

type Db = Mutex<Connection>;

fn with_db<T>(db: &Db, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    f(&*db.lock().map_err(|e| e.to_string())?)
}

fn home(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().home_dir().map_err(|e| e.to_string())
}

#[tauri::command]
fn list_projects(db: State<Db>, include_archived: bool) -> Result<Vec<Project>, String> {
    with_db(&db, |c| db::list_projects(c, include_archived))
}

#[tauri::command]
fn create_project(app: AppHandle, db: State<Db>, name: String) -> Result<Project, String> {
    let project = with_db(&db, |c| db::create_project(c, &name))?;
    // Best effort, as at startup: the project is saved either way, and the next launch retries.
    if let Ok(home) = home(&app) {
        let _ = workspace::ensure(&home, &project.id);
    }
    Ok(project)
}

#[tauri::command]
fn rename_project(db: State<Db>, id: String, name: String) -> Result<Project, String> {
    with_db(&db, |c| db::rename_project(c, &id, &name))
}

#[tauri::command]
fn archive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::archive_project(c, &id))
}

#[tauri::command]
fn unarchive_project(db: State<Db>, id: String) -> Result<Project, String> {
    with_db(&db, |c| db::unarchive_project(c, &id))
}

#[tauri::command]
fn set_project_session(
    db: State<Db>,
    id: String,
    session_id: String,
    connected: bool,
) -> Result<Project, String> {
    with_db(&db, |c| db::set_project_session(c, &id, &session_id, connected))
}

#[tauri::command]
fn list_remote_sessions(app: AppHandle) -> Result<Vec<sessions::Session>, String> {
    Ok(sessions::list(&home(&app)?.join(".claude")))
}

#[tauri::command]
fn transcript_log(app: AppHandle, session_id: String, transcript: String) -> Result<String, String> {
    sessions::transcript_log(&home(&app)?.join(".claude"), &session_id, &transcript)
}

#[tauri::command]
fn capture_pane(pane: String) -> Result<String, String> {
    terminal::capture_pane(&pane)
}

// Async and on a blocking thread, so a slow `git` or `gh` never holds up the window or other commands.
#[tauri::command]
async fn git_repo(cwd: String) -> Result<git::Repo, String> {
    tauri::async_runtime::spawn_blocking(move || git::repo(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pull_requests(cwd: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || git::pull_requests(Path::new(&cwd))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_terminal(
    terms: State<Terminals>,
    id: String,
    session: String,
    rows: u16,
    cols: u16,
    on_output: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    terms.open(&id, &session, rows, cols, move |bytes| {
        let _ = on_output.send(InvokeResponseBody::Raw(bytes));
    })
}

#[tauri::command]
fn write_terminal(terms: State<Terminals>, id: String, data: String) -> Result<(), String> {
    terms.write(&id, data.as_bytes())
}

#[tauri::command]
fn resize_terminal(terms: State<Terminals>, id: String, rows: u16, cols: u16) -> Result<(), String> {
    terms.resize(&id, rows, cols)
}

#[tauri::command]
fn close_terminal(terms: State<Terminals>, id: String) -> Result<(), String> {
    terms.close(&id)
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(dir.join("harness.db"))?;
            // Best effort: a folder that cannot be made must not stop the app from starting.
            if let (Ok(home), Ok(projects)) = (home(app.handle()), db::list_projects(&conn, true)) {
                for p in projects {
                    let _ = workspace::ensure(&home, &p.id);
                }
            }
            app.manage::<Db>(Mutex::new(conn));
            app.manage(Terminals::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            create_project,
            rename_project,
            archive_project,
            unarchive_project,
            set_project_session,
            list_remote_sessions,
            transcript_log,
            capture_pane,
            git_repo,
            pull_requests,
            open_terminal,
            write_terminal,
            resize_terminal,
            close_terminal
        ])
        .build(tauri::generate_context!())
        .expect("error while running Harness")
        .run(|app, event| {
            // Detach every tmux client; the tmux sessions themselves keep running.
            if let RunEvent::Exit = event {
                app.state::<Terminals>().close_all();
            }
        });
}
