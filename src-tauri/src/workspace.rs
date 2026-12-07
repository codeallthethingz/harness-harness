//! Each project's folder on disk, named by its id, and new folders the assistant makes in the folders location. No
//! Tauri. Nothing here deletes or moves a folder.

use std::path::{Path, PathBuf};

pub fn root(home: &Path) -> PathBuf {
    home.join("harness-harness").join("projects")
}

/// Creates the project's folder if it is missing, and returns its path.
pub fn ensure(home: &Path, id: &str) -> Result<PathBuf, String> {
    let dir = root(home).join(id);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Could not create the project folder {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The folders location as saved in Settings (`~` or `~/…` for the home folder), as a path.
pub fn location(home: &Path, saved: &str) -> PathBuf {
    match saved.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(saved),
    }
}

/// The folder `given` names, an absolute path or a plain name inside `saved` (the folders location saved in Settings,
/// None when never saved). An existing folder anywhere is returned as it is. A missing one is created, one level only,
/// and only when its parent, with links and `..` resolved, is the location or inside it: the assistant writes nowhere
/// else.
pub fn folder(home: &Path, saved: Option<&str>, given: &str) -> Result<PathBuf, String> {
    let saved = saved.map(str::trim).filter(|s| !s.is_empty());
    let unset = "No folders location is saved in Harness's Settings. Open Settings and save one; new folders are created only inside it.";
    let path = if given.starts_with('/') { PathBuf::from(given) } else { location(home, saved.ok_or(unset)?).join(given) };
    if path.is_dir() {
        return Ok(path);
    }
    let saved = saved.ok_or(unset)?;
    let root = location(home, saved)
        .canonicalize()
        .map_err(|e| format!("The folders location set in Settings, {saved}, could not be read: {e}."))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if name.is_empty() || name.starts_with('.') || name.starts_with('-') || name.chars().any(char::is_control) {
        return Err(format!("\"{name}\" cannot be a new folder's name: it must not be empty or start with . or -."));
    }
    let parent = path.parent().ok_or("A new folder needs a folder to go in.")?;
    let parent = parent
        .canonicalize()
        .map_err(|_| format!("{} does not exist. Only one new folder is created at a time.", parent.display()))?;
    if !parent.starts_with(&root) {
        return Err(format!(
            "{} is outside the folders location set in Settings, {saved}. New folders are created only inside it.",
            path.display()
        ));
    }
    let dest = parent.join(name);
    std::fs::create_dir(&dest).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("{} already exists and is not a folder.", dest.display()),
        _ => format!("Could not create {}: {e}", dest.display()),
    })?;
    Ok(dest)
}
