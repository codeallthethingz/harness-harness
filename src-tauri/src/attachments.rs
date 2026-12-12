//! Images added to a message, on the phone or at the Mac: each is saved here as a file, and the message carries the
//! file's path, which Claude Code reads as an image. The bytes come from the network (remote.rs `attach`) or the
//! window (`save_attachment` in main.rs); both end in `save`, which decides the type from the leading bytes and
//! names the file itself, never from anything the sender says.

use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tauri::{AppHandle, Manager};

/// The largest image accepted, in bytes. remote.rs caps a phone's request body at this too.
pub const MAX: usize = 10 * 1024 * 1024;
pub const TOO_LARGE: &str = "This image is larger than 10 MB.";
const NOT_IMAGE: &str = "This file is not an image Harness can send. Use a PNG, JPEG, GIF or WebP image.";
/// Files older than this are deleted when the app starts.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(crate::commands::settings::data_dir(app)?.join("attachments"))
}

/// The file extension for the image formats Claude Code reads, from the file's leading bytes.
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

/// Saves an image as `<uuid>.<extension>`, readable only by this user, and returns its absolute path.
pub fn save(app: &AppHandle, bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX {
        return Err(TOO_LARGE.into());
    }
    let ext = extension(bytes).ok_or(NOT_IMAGE)?;
    let dir = dir(app)?;
    let fail = |e: std::io::Error| format!("Could not save the image on the Mac: {e}");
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

/// A saved image as a `data:` URL, for a sent message in an agent's history. `name` is the file name alone
/// (`<uuid>.png`), so nothing outside the attachments folder can be named.
pub fn read(app: &AppHandle, name: &str) -> Result<String, String> {
    read_in(&dir(app)?, name)
}

/// `read` with the attachments folder given.
fn read_in(dir: &Path, name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return Err("Not a saved image's name.".into());
    }
    let bytes = std::fs::read(dir.join(name)).map_err(|_| "This image is no longer on the Mac.".to_string())?;
    let mime = match extension(&bytes).ok_or(NOT_IMAGE)? {
        "jpg" => "jpeg",
        ext => ext,
    };
    Ok(format!("data:image/{mime};base64,{}", crate::git::base64(&bytes)))
}

/// Splits a message into the saved images it carries, each a line that is exactly the path of a file in the
/// attachments folder (src/App.tsx `withImages` adds them), and the rest of its text, for `tmux::send` to paste the
/// images on their own.
pub fn split(app: &AppHandle, text: &str) -> Result<(Vec<String>, String), String> {
    let dir = dir(app)?;
    // `parent` is lexical, so a line with `..` in it never counts.
    let (images, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| {
        let p = Path::new(l);
        p.parent() == Some(dir.as_path()) && p.is_file()
    });
    Ok((images.into_iter().map(String::from).collect(), rest.join("\n").trim_end().to_string()))
}

/// A path `save` returned: a file in the attachments folder.
pub fn is_saved(app: &AppHandle, path: &str) -> bool {
    let p = Path::new(path);
    dir(app).is_ok_and(|d| p.parent() == Some(d.as_path()) && p.is_file())
}

/// Deletes saved images older than `KEEP`, except those a queue item holds; best effort.
pub fn clean(app: &AppHandle) {
    let Ok(keep) = crate::with_db(&app.state::<crate::Db>(), crate::db::queue_images) else { return };
    let Ok(entries) = dir(app).and_then(|d| std::fs::read_dir(d).map_err(|e| e.to_string())) else { return };
    let old = |m: std::fs::Metadata| m.is_file() && m.modified().is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > KEEP));
    for entry in entries.flatten() {
        if entry.metadata().is_ok_and(old) && !keep.iter().any(|k| Path::new(k) == entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh attachments folder in the temp folder.
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-attachments-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_in_gives_each_image_type_as_a_data_url() {
        let dir = scratch();
        for (bytes, url) in [
            (&b"\x89PNG\r\n\x1a\n"[..], "data:image/png;base64,iVBORw0KGgo="),
            (&[0xff, 0xd8, 0xff][..], "data:image/jpeg;base64,/9j/"),
            (&b"GIF87a"[..], "data:image/gif;base64,R0lGODdh"),
            (&b"GIF89a"[..], "data:image/gif;base64,R0lGODlh"),
            (&b"RIFF\0\0\0\0WEBP"[..], "data:image/webp;base64,UklGRgAAAABXRUJQ"),
        ] {
            std::fs::write(dir.join("i.img"), bytes).unwrap();
            assert_eq!(read_in(&dir, "i.img").unwrap(), url);
        }
    }

    #[test]
    fn read_in_refuses_a_file_that_is_not_an_image() {
        let dir = scratch();
        for bytes in [&b""[..], b"\x89PNG\r\n\x1a", &[0xff, 0xd8], b"GIF88a", b"RIFF\0\0\0\0WEB", b"RIFF\0\0\0\0AVI ", b"RIFX\0\0\0\0WEBP"] {
            std::fs::write(dir.join("f"), bytes).unwrap();
            assert_eq!(read_in(&dir, "f").unwrap_err(), NOT_IMAGE, "{bytes:?}");
        }
    }

    #[test]
    fn read_in_reports_a_missing_image() {
        assert_eq!(read_in(&scratch(), "gone.png").unwrap_err(), "This image is no longer on the Mac.");
    }

    #[test]
    fn read_in_refuses_names_that_could_leave_the_folder() {
        let dir = scratch();
        std::fs::write(dir.join("x..y"), b"GIF89a").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.gif"), b"GIF89a").unwrap();
        for name in ["", "sub/a.gif", "..", "x..y"] {
            assert_eq!(read_in(&dir, name).unwrap_err(), "Not a saved image's name.", "{name:?}");
        }
    }
}
