use std::path::Path;

use tauri::{AppHandle, Manager, State};

use crate::db;
use crate::{Db, with_db, home};
use crate::{attachments, files, git};

// A link clicked in a Markdown file or agent log; anything but http(s) is refused.
#[tauri::command]
pub(crate) fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("not an http(s) link: {url}"));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// An artifact's claude.ai page, shown over the main area by a webview of its own in the main window: claude.ai
// refuses to be framed (`frame-ancestors 'self'`), so an iframe cannot show it. No capability names this webview,
// and Tauri refuses every command from a remote page that no `remote` capability allows, so the page gets no access
// to the app. It uses the default WebKit data store, like the main webview, so a claude.ai sign-in carries over.
// `bounds` is x, y, width and height in CSS pixels from the window's top-left corner.
// shortcut: sign-in pop-ups (window.open) are dropped, since no new-window handler is set; add one if sign-in needs it.
// shortcut: not async, so calls apply in order on the main thread; add_child deadlocks there on Windows, so make
// these async with an ordering of their own if the app ships for Windows.
#[tauri::command]
pub(crate) fn open_artifact(app: AppHandle, url: String, bounds: [f64; 4]) -> Result<(), String> {
    if !url.starts_with("https://claude.ai/") {
        return Err(format!("not a claude.ai link: {url}"));
    }
    let parsed: tauri::Url = url.parse().map_err(|e| format!("{url}: {e}"))?;
    if let Some(webview) = app.get_webview(ARTIFACT) {
        webview.navigate(parsed).map_err(|e| e.to_string())?;
        return place_artifact(app, Some(bounds));
    }
    let window = app.get_window("main").ok_or("the main window is gone")?;
    let [x, y, width, height] = bounds;
    window
        .add_child(
            tauri::webview::WebviewBuilder::new(ARTIFACT, tauri::WebviewUrl::External(parsed)),
            tauri::LogicalPosition::new(x, y),
            tauri::LogicalSize::new(width, height),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// Moves the artifact's webview over `bounds` and shows it, or hides it when there are none.
#[tauri::command]
pub(crate) fn place_artifact(app: AppHandle, bounds: Option<[f64; 4]>) -> Result<(), String> {
    let Some(webview) = app.get_webview(ARTIFACT) else { return Ok(()) };
    match bounds {
        Some([x, y, width, height]) => webview
            .set_bounds(tauri::Rect {
                position: tauri::LogicalPosition::new(x, y).into(),
                size: tauri::LogicalSize::new(width, height).into(),
            })
            .and_then(|()| webview.show()),
        None => webview.hide(),
    }
    .map_err(|e| e.to_string())
}

const ARTIFACT: &str = "artifact";

// The `unstable` feature (for the artifact webview) makes every webview a child of tao's view, `TaoView`. A key the
// page leaves unhandled, such as → at the end of a text box, goes up to `TaoView`, whose `keyDown:` runs
// `interpretKeyEvents:`; AppKit then types the key's legacy character (→ is 0x1D) into the focused text box.
// Nothing here uses tao's own key text, so `TaoView` skips that step. Call after the main window exists.
#[cfg(target_os = "macos")]
pub(crate) fn ignore_unhandled_keys() {
    use std::ffi::{c_char, c_void};
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn class_addMethod(class: *mut c_void, sel: *const c_void, imp: *const c_void, types: *const c_char) -> bool;
    }
    extern "C" fn ignore(_this: *mut c_void, _cmd: *const c_void, _events: *mut c_void) {}
    // SAFETY: `ignore` has the `v@:@` signature of `interpretKeyEvents:`; adding it overrides only the one NSResponder
    // inherits, for `TaoView` alone.
    unsafe {
        let class = objc_getClass(c"TaoView".as_ptr());
        if class.is_null() {
            eprintln!("TaoView not found: → at the end of a text box may type a character");
            return;
        }
        class_addMethod(class, sel_registerName(c"interpretKeyEvents:".as_ptr()), ignore as *const c_void, c"v@:@".as_ptr());
    }
}

#[tauri::command]
pub(crate) async fn markdown_files(app: AppHandle, cwd: String) -> Result<Vec<files::Entry>, String> {
    let home = home(&app)?;
    tauri::async_runtime::spawn_blocking(move || files::list(Path::new(&cwd), &home)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn read_markdown(app: AppHandle, db: State<'_, Db>, cwd: String, path: String) -> Result<files::File, String> {
    let home = home(&app)?;
    let added = with_db(&db, db::added_files)?;
    tauri::async_runtime::spawn_blocking(move || files::read(Path::new(&cwd), &home, &added, &path)).await.map_err(|e| e.to_string())?
}

fn project_folders(db: &Db, id: &str) -> Result<Vec<String>, String> {
    let projects = with_db(db, |c| db::list_projects(c, true))?;
    let p = projects.into_iter().find(|p| p.id == id).ok_or_else(|| format!("No project with id {id}."))?;
    Ok(p.folders.into_iter().map(|f| f.path).collect())
}

/// `folders` and the working trees of their repositories, which can sit outside them: where the file trees in the
/// left-hand navigation may list and read.
fn with_worktrees(mut folders: Vec<String>) -> Vec<String> {
    let trees: Vec<String> =
        folders.iter().filter_map(|f| git::repo(Path::new(f)).ok()).flat_map(|r| r.worktrees.into_iter().map(|w| w.path)).collect();
    folders.extend(trees);
    folders
}

/// A folder's entries for the Add an important file dialog and the file trees in the left-hand navigation, if it is
/// inside one of the project's folders or their working trees.
#[tauri::command]
pub(crate) async fn browse_files(db: State<'_, Db>, id: String, dir: String) -> Result<Vec<files::DirEntry>, String> {
    let contexts = project_folders(&db, &id)?;
    tauri::async_runtime::spawn_blocking(move || files::browse(Path::new(&dir), &with_worktrees(contexts))).await.map_err(|e| e.to_string())?
}

/// A file picked in a file tree in the left-hand navigation, if it is inside one of the project's folders or their
/// working trees.
#[tauri::command]
pub(crate) async fn read_file(db: State<'_, Db>, id: String, path: String) -> Result<files::File, String> {
    let contexts = project_folders(&db, &id)?;
    tauri::async_runtime::spawn_blocking(move || files::read_inside(Path::new(&path), &with_worktrees(contexts))).await.map_err(|e| e.to_string())?
}

/// False if the file was already added. Only a file inside one of the project's folders can be added.
#[tauri::command]
pub(crate) fn add_important_file(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    if !files::inside(Path::new(&path), &project_folders(&db, &id)?)?.is_file() {
        return Err(format!("{path} is not a file."));
    }
    with_db(&db, |c| db::add_file(c, &id, &path))
}

/// False if the file was not added. Only the database row goes; the file stays on disk.
#[tauri::command]
pub(crate) fn remove_important_file(db: State<Db>, id: String, path: String) -> Result<bool, String> {
    with_db(&db, |c| db::remove_file(c, &id, &path))
}

/// Saves an image added to a message at the Mac; the page sends its bytes as the raw body. The phone's comes
/// through remote.rs `attach`.
#[tauri::command]
pub(crate) async fn save_attachment(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("No image was sent.".into()) };
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || attachments::save(&app, &bytes)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn read_attachment(app: AppHandle, name: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || attachments::read(&app, &name)).await.map_err(|e| e.to_string())?
}
