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

/// The folder `given` names, an absolute path or a plain name inside `saved` (the folders location as Settings shows
/// it). An existing folder anywhere is returned as it is. A missing one is created, one level only, and only when its
/// parent, with links and `..` resolved, is the location or inside it: the assistant writes nowhere else.
pub fn folder(home: &Path, saved: &str, given: &str) -> Result<PathBuf, String> {
    let path = if given.starts_with('/') { PathBuf::from(given) } else { location(home, saved).join(given) };
    if path.is_dir() {
        return Ok(path);
    }
    let root = location(home, saved)
        .canonicalize()
        .map_err(|e| format!("The folders location set in Settings, {saved}, could not be read: {e}."))?;
    let name = new_folder_name(&path)?;
    let parent = parent_inside_location(&path, &root, saved)?;
    create_one_folder(&parent.join(name))
}

/// The last part of `path` when it can name a new folder: not empty, not hidden, not an option, no control characters.
fn new_folder_name(path: &Path) -> Result<&str, String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if name.is_empty() || name.starts_with('.') || name.starts_with('-') || name.chars().any(char::is_control) {
        return Err(format!("\"{name}\" cannot be a new folder's name: it must not be empty or start with . or -."));
    }
    Ok(name)
}

/// The existing folder `path` would go in, with links and `..` resolved, when it is `root` or inside it.
fn parent_inside_location(path: &Path, root: &Path, saved: &str) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("A new folder needs a folder to go in.")?;
    let parent = parent
        .canonicalize()
        .map_err(|_| format!("{} does not exist. Only one new folder is created at a time.", parent.display()))?;
    if !parent.starts_with(root) {
        return Err(format!(
            "{} is outside the folders location set in Settings, {saved}. New folders are created only inside it.",
            path.display()
        ));
    }
    Ok(parent)
}

/// Creates `dest` and no folder above it.
fn create_one_folder(dest: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir(dest).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("{} already exists and is not a folder.", dest.display()),
        _ => format!("Could not create {}: {e}", dest.display()),
    })?;
    Ok(dest.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fresh home folder with `harness-harness/folders` as the folders location inside it. Paths are absolute, so no
    /// test depends on the process's current folder.
    fn scratch(name: &str) -> (PathBuf, PathBuf) {
        let home = std::env::temp_dir().join(format!("harness-workspace-{}-{name}", uuid::Uuid::new_v4()));
        let loc = home.join("folders");
        std::fs::create_dir_all(&loc).unwrap();
        (home.canonicalize().unwrap(), loc.canonicalize().unwrap())
    }

    #[test]
    fn root_and_ensure_make_the_project_folder_under_home() {
        let (home, _) = scratch("ensure");
        assert_eq!(root(&home), home.join("harness-harness/projects"));
        let dir = ensure(&home, "p1").unwrap();
        assert_eq!(dir, home.join("harness-harness/projects/p1"));
        assert!(dir.is_dir());
        assert_eq!(ensure(&home, "p1").unwrap(), dir);
    }

    #[test]
    fn ensure_reports_a_folder_it_cannot_create() {
        let (home, _) = scratch("ensure-fail");
        std::fs::write(home.join("harness-harness"), "").unwrap();
        let err = ensure(&home, "p1").unwrap_err();
        assert!(
            err.starts_with(&format!("Could not create the project folder {}: ", home.join("harness-harness/projects/p1").display())),
            "{err}"
        );
    }

    #[test]
    fn location_expands_the_home_folder() {
        let home = Path::new("/h");
        assert_eq!(location(home, "~"), PathBuf::from("/h"));
        assert_eq!(location(home, "~/code"), PathBuf::from("/h/code"));
        assert_eq!(location(home, "~code"), PathBuf::from("~code"));
        assert_eq!(location(home, "/abs"), PathBuf::from("/abs"));
    }

    #[test]
    fn an_existing_folder_is_returned_as_given() {
        let (home, loc) = scratch("existing");
        std::fs::create_dir(loc.join("a")).unwrap();
        assert_eq!(folder(&home, "~/folders", "a").unwrap(), home.join("folders/a"));
        // An absolute path is taken as it is, even outside the location, and even when the location is unreadable.
        assert_eq!(folder(&home, "~/missing", home.to_str().unwrap()).unwrap(), home);
    }

    #[test]
    fn a_missing_folder_is_created_inside_the_location() {
        let (home, loc) = scratch("create");
        assert_eq!(folder(&home, "~/folders", "new").unwrap(), loc.join("new"));
        assert!(loc.join("new").is_dir());
        let abs = loc.join("new/deeper");
        assert_eq!(folder(&home, "~/folders", abs.to_str().unwrap()).unwrap(), abs);
        assert!(abs.is_dir());
        assert_eq!(folder(&home, loc.to_str().unwrap(), "plain").unwrap(), loc.join("plain"));
    }

    #[test]
    fn an_unreadable_location_is_an_error() {
        let (home, _) = scratch("no-location");
        let err = folder(&home, "~/missing", "new").unwrap_err();
        assert!(
            err.starts_with("The folders location set in Settings, ~/missing, could not be read: ") && err.ends_with('.'),
            "{err}"
        );
    }

    #[test]
    fn bad_names_are_refused() {
        let (home, loc) = scratch("names");
        for (given, name) in [(".hidden", ".hidden"), ("-flag", "-flag"), ("a\u{7}b", "a\u{7}b"), ("x/..", "")] {
            assert_eq!(
                folder(&home, "~/folders", given).unwrap_err(),
                format!("\"{name}\" cannot be a new folder's name: it must not be empty or start with . or -.")
            );
        }
        assert_eq!(std::fs::read_dir(&loc).unwrap().count(), 0);
    }

    #[test]
    fn only_one_level_is_created() {
        let (home, loc) = scratch("deep");
        assert_eq!(
            folder(&home, "~/folders", "a/b").unwrap_err(),
            format!("{} does not exist. Only one new folder is created at a time.", loc.join("a").display())
        );
        assert!(!loc.join("a").exists());
    }

    #[test]
    fn a_folder_outside_the_location_is_refused() {
        let (home, _) = scratch("outside");
        let outside = home.join("elsewhere");
        assert_eq!(
            folder(&home, "~/folders", outside.to_str().unwrap()).unwrap_err(),
            format!(
                "{} is outside the folders location set in Settings, ~/folders. New folders are created only inside it.",
                outside.display()
            )
        );
        assert!(!outside.exists());
        let escape = folder(&home, "~/folders", "../escape").unwrap_err();
        assert!(escape.contains("is outside the folders location"), "{escape}");
        assert!(!home.join("escape").exists());
    }

    #[test]
    fn a_file_in_the_way_is_reported() {
        let (home, loc) = scratch("file");
        std::fs::write(loc.join("f"), "").unwrap();
        assert_eq!(
            folder(&home, "~/folders", "f").unwrap_err(),
            format!("{} already exists and is not a folder.", loc.join("f").display())
        );
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_reported() {
        let (home, loc) = scratch("locked");
        std::fs::set_permissions(&loc, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = folder(&home, "~/folders", "new").unwrap_err();
        std::fs::set_permissions(&loc, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.starts_with(&format!("Could not create {}: ", loc.join("new").display())), "{err}");
        assert!(!loc.join("new").exists());
    }
}
