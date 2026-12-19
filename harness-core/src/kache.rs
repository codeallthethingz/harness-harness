//! kache, a compiler cache that stores each compiled crate once and clones it into every working tree's `target`.
//! When kache is installed, Harness writes a cargo config in its own folder (`config_file`), which cargo reads for every
//! build under it: the pool's working trees, the servers' copies of them and the projects' checkouts. No Tauri.

use std::path::{Path, PathBuf};

/// The first line of the cargo config Harness writes, by which it knows the file as its own.
const MARK: &str = "# Written by Harness: cargo builds in this folder compile through kache.";

/// The cargo config Harness writes for kache: in Harness's folder, an ancestor of every working tree of the pool.
pub fn config_file(home: &Path) -> PathBuf {
    home.join("harness-harness/.cargo/config.toml")
}

/// kache's store and its log folder under `home`, kache's defaults on macOS, where a sandboxed build writes.
pub fn writable_paths(home: &Path) -> [PathBuf; 2] {
    [store(home), home.join("Library/Logs/kache")]
}

/// The sockets of kache's background process under `home`, which a sandboxed build connects to.
pub fn socket_paths(home: &Path) -> [PathBuf; 2] {
    ["d.sock", "d.ctl"].map(|s| store(home).join("ipc").join(s))
}

/// kache's store under `home`, its default on macOS.
fn store(home: &Path) -> PathBuf {
    home.join("Library/Caches/kache")
}

/// Points cargo at kache for every build under Harness's folder, when `kache` is in `path` (a PATH): writes
/// `config_file` and starts kache's background process from here, outside any agent's sandbox. Without kache, removes
/// the file when Harness wrote it. A file the user wrote stays as it is. A build cache only saves time, so failing
/// leaves builds as they were.
pub fn wire(home: &Path, path: &str) {
    let file = config_file(home);
    let written_by_harness = std::fs::read_to_string(&file).map_or(true, |text| text.starts_with(MARK));
    if !written_by_harness {
        return;
    }
    match find(path) {
        Some(kache) => {
            let _ = write(&file, &config(&kache));
            let _ = std::process::Command::new(&kache).args(["daemon", "start"]).output();
        }
        None => drop(std::fs::remove_file(&file)),
    }
}

/// The cargo config that makes the kache at `kache` cargo's compiler wrapper.
fn config(kache: &Path) -> String {
    let quoted = serde_json::to_string(&kache.to_string_lossy()).unwrap_or_default();
    format!("{MARK}\n[build]\nrustc-wrapper = {quoted}\n")
}

/// Writes `text` to `file` unless it holds that already, making its folder.
fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(file).is_ok_and(|t| t == text) {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().unwrap_or(file))?;
    std::fs::write(file, text)
}

/// The `kache` program in the first folder of `path` (a PATH) that has one.
fn find(path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("kache")).find(|p| p.is_file())
}

#[cfg(test)]
mod tests;
