//! Each project's folder on disk, named by its id. No Tauri. Nothing here deletes or moves a folder.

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
