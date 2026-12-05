//! The Markdown files in a session's folder and Claude Code's CLAUDE.md files, listed and read for the session panel. No Tauri.

use std::io::Read;
use std::path::Path;

use serde::Serialize;

/// The most of a file that is read; the rest is cut off.
const MAX_BYTES: u64 = 256 * 1024;

fn is_markdown(name: &str) -> bool {
    !name.starts_with('.') && name.to_lowercase().ends_with(".md")
}

/// A file shown under Important files: its row label and absolute path.
#[derive(Serialize)]
pub struct Entry {
    label: String,
    path: String,
}

fn is_file(path: &Path) -> bool {
    // symlink_metadata does not follow links, so a link out of the folder is never listed.
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// The Markdown files directly in `dir`, sorted by name, then `dir/.claude/CLAUDE.md` and
/// `home/.claude/CLAUDE.md` when they exist.
/// shortcut: only top-level `*.md` files and Claude Code's CLAUDE.md files count as important; let the user pick files if that is too narrow.
pub fn list(dir: &Path, home: &Path) -> Result<Vec<Entry>, String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_markdown(n))
        .collect();
    names.sort();
    let mut entries: Vec<Entry> =
        names.into_iter().map(|n| Entry { path: dir.join(&n).to_string_lossy().into_owned(), label: n }).collect();
    for (label, path) in [(".claude/CLAUDE.md", dir.join(".claude/CLAUDE.md")), ("CLAUDE.md (global)", home.join(".claude/CLAUDE.md"))] {
        let path = path.to_string_lossy().into_owned();
        // A session in the home folder would otherwise list the global file twice.
        if is_file(Path::new(&path)) && !entries.iter().any(|e| e.path == path) {
            entries.push(Entry { label: label.into(), path });
        }
    }
    Ok(entries)
}

#[derive(Serialize)]
pub struct File {
    text: String,
    /// True when the file is longer than `MAX_BYTES` and `text` stops there.
    truncated: bool,
}

/// Reads `path` if it is one of the files `list` gives for `dir`, so the webview cannot read
/// arbitrary paths.
pub fn read(dir: &Path, home: &Path, path: &str) -> Result<File, String> {
    if !list(dir, home)?.iter().any(|e| e.path == path) {
        return Err(format!("{path} is not one of the session's important files, or no longer exists."));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Could not read {path}: {e}"))?;
    let truncated = bytes.len() as u64 > MAX_BYTES;
    bytes.truncate(MAX_BYTES as usize);
    Ok(File { text: String::from_utf8_lossy(&bytes).into_owned(), truncated })
}
