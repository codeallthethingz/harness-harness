//! Pictures added to a message, on the phone or at the Mac: each is saved here as a file, and the message carries the
//! file's path, which Claude Code reads as an image. The bytes come from the network (remote.rs `attach`) or the
//! window (`save_attachment` in main.rs); both end in `save`, which decides the type from the leading bytes and
//! names the file itself, never from anything the sender says.

use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use tauri::AppHandle;

/// The largest picture accepted, in bytes. remote.rs caps a phone's request body at this too.
pub const MAX: usize = 10 * 1024 * 1024;
pub const TOO_LARGE: &str = "This picture is larger than 10 MB.";
const NOT_IMAGE: &str = "This file is not a picture Harness can send. Use a PNG, JPEG, GIF or WebP picture.";
/// Files older than this are deleted when the app starts.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::data_dir(app)?.join("attachments"))
}

/// The file extension for the picture formats Claude Code reads, from the file's leading bytes.
fn extension(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("gif")
    } else if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Saves a picture as `<uuid>.<extension>`, readable only by this user, and returns its absolute path.
pub fn save(app: &AppHandle, bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX {
        return Err(TOO_LARGE.into());
    }
    let ext = extension(bytes).ok_or(NOT_IMAGE)?;
    let dir = dir(app)?;
    let fail = |e: std::io::Error| format!("Could not save the picture on the Mac: {e}");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(fail)?;
    // `mode` applies only to a folder it creates.
    std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).map_err(fail)?;
    let path = dir.join(format!("{}.{ext}", uuid::Uuid::new_v4()));
    let written = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).and_then(|mut f| f.write_all(bytes));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(fail(e));
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Deletes saved pictures older than `KEEP`; best effort.
pub fn clean(app: &AppHandle) {
    let Ok(entries) = dir(app).and_then(|d| std::fs::read_dir(d).map_err(|e| e.to_string())) else { return };
    let old = |m: std::fs::Metadata| m.is_file() && m.modified().is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > KEEP));
    for entry in entries.flatten() {
        if entry.metadata().is_ok_and(old) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
