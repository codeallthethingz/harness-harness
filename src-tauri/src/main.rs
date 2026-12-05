mod db;
mod sessions;
mod workspace;

use std::path::PathBuf;
use std::sync::Mutex;

use db::Project;
use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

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
fn projects_root(app: AppHandle) -> Result<String, String> {
    Ok(workspace::root(&home(&app)?).to_string_lossy().into_owned())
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
            projects_root
        ])
        .run(tauri::generate_context!())
        .expect("error while running Harness");
}
