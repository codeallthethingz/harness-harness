//! Web Push to the phones that turned on notifications in Harness's page (public/sw.js shows them). Each message is
//! encrypted for one phone and signed with this Mac's VAPID key, made once and kept in the settings table, then
//! posted to the phone's push service (Apple's, Google's, Mozilla's) by /usr/bin/curl.
//!
//! The private key, and each phone's endpoint and keys, stay in the database: curl gets them on its standard input,
//! never on its command line, and only the public key goes to a phone.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use ct_codecs::{Base64UrlSafeNoPadding, Encoder};
use rusqlite::Connection;
use tauri::{AppHandle, Manager};
use web_push::{request_builder, ContentEncoding, SubscriptionInfo, VapidSignatureBuilder, WebPushMessageBuilder};

use crate::{db, with_db, Db};

/// The settings key of the VAPID private key: 32 bytes, base64url.
const KEY: &str = "push_vapid_key";
/// The VAPID contact push services may use about misbehaving senders: the project, never the user.
const CONTACT: &str = "https://github.com/codeallthethingz/harness-harness";
/// A notification the phone has not received within a day is dropped by the push service.
const TTL: u32 = 24 * 60 * 60;
/// Someone who moved the mouse, clicked or typed in Harness's Mac window this recently is at the Mac, so their phone stays quiet.
const IN_USE: u64 = 60;

/// Seconds since 1970 of the last input in the Mac window (see `in_use`); 0 until there is one.
static LAST_INPUT: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Records that the user just used Harness's Mac window.
pub fn in_use() {
    LAST_INPUT.store(now(), Ordering::Relaxed);
}

/// What the phone page needs to subscribe: the public key, and whether this Mac still has its subscription.
#[derive(serde::Serialize)]
pub struct Status {
    key: Vec<u8>,
    subscribed: bool,
}

/// The VAPID private key, made and saved on first use.
fn private_key(c: &Connection) -> Result<String, String> {
    if let Some(key) = db::get_setting(c, KEY)? {
        return Ok(key);
    }
    let key = loop {
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
        let key = Base64UrlSafeNoPadding::encode_to_string(bytes).map_err(|e| e.to_string())?;
        // Random bytes are a valid P-256 key unless 0 or past the curve's order: about 1 in 2^32.
        if VapidSignatureBuilder::from_base64_no_sub(&key).is_ok() {
            break key;
        }
    };
    db::set_setting(c, KEY, &key)?;
    Ok(key)
}

pub fn status(c: &Connection, endpoint: Option<&str>) -> Result<Status, String> {
    let key = VapidSignatureBuilder::from_base64_no_sub(&private_key(c)?).map_err(|e| e.to_string())?.get_public_key();
    let subscribed = match endpoint {
        Some(e) => db::has_push_subscription(c, e)?,
        None => false,
    };
    Ok(Status { key, subscribed })
}

/// Checks a subscription from the phone (input from the network) and saves it.
pub fn subscribe(c: &Connection, endpoint: &str, p256dh: &str, auth: &str, label: &str, device: Option<&str>) -> Result<(), String> {
    // No quote, backslash, space or control character: the endpoint goes into curl's configuration.
    let clean = !endpoint.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '"' || ch == '\\');
    if !endpoint.starts_with("https://") || endpoint.len() > 2048 || !clean {
        return Err("The phone's browser gave a push address Harness does not accept.".into());
    }
    let base64url = |k: &str| (1..=200).contains(&k.len()) && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !base64url(p256dh) || !base64url(auth) {
        return Err("The phone's browser gave push keys Harness does not accept.".into());
    }
    let label: String = label.chars().filter(|ch| !ch.is_control()).take(60).collect();
    let label = match label.trim() {
        "" => "Phone",
        l => l,
    };
    let device = device.filter(|d| (1..=100).contains(&d.len()));
    private_key(c)?;
    db::add_push_subscription(c, endpoint, p256dh, auth, label, device)
}

/// Sends `title`, `body` and `open` (what a tap opens, see notify::send) to every subscribed phone, on a thread of its
/// own so the caller never waits. The phone shows only `body` (public/sw.js). Nothing is sent, and nothing kept for later, while the user is at the Mac (`IN_USE`).
pub fn send(app: &AppHandle, title: &str, body: &str, open: &serde_json::Value) {
    if now().saturating_sub(LAST_INPUT.load(Ordering::Relaxed)) < IN_USE {
        return;
    }
    let read = with_db(&app.state::<Db>(), |c| Ok((db::get_setting(c, KEY)?, db::push_subscriptions(c)?)));
    let Ok((Some(key), subs)) = read else { return };
    if subs.is_empty() {
        return;
    }
    let (app, payload) = (app.clone(), serde_json::json!({ "title": title, "body": body, "open": open }).to_string());
    std::thread::spawn(move || {
        for (endpoint, p256dh, auth, label) in subs {
            match post(&key, SubscriptionInfo::new(endpoint.clone(), p256dh, auth), &payload) {
                // The phone unsubscribed, or its browser dropped the subscription.
                Ok(404 | 410) => drop(with_db(&app.state::<Db>(), |c| db::remove_push_subscription(c, &endpoint))),
                Ok(200..=299) => {}
                Ok(0) => eprintln!("Harness could not reach the push service of {label}."),
                Ok(status) => eprintln!("The push service of {label} answered HTTP {status}."),
                Err(e) => eprintln!("Harness could not build a notification for {label}: {e}"),
            }
        }
    });
}

/// Encrypts `payload` for one phone and posts it; returns the HTTP status, 0 when curl got none.
fn post(key: &str, sub: SubscriptionInfo, payload: &str) -> Result<u16, String> {
    let mut vapid = VapidSignatureBuilder::from_base64(key, &sub).map_err(|e| e.to_string())?;
    vapid.add_claim("sub", CONTACT);
    let mut message = WebPushMessageBuilder::new(&sub);
    message.set_ttl(TTL);
    message.set_payload(ContentEncoding::Aes128Gcm, payload.as_bytes());
    message.set_vapid_signature(vapid.build().map_err(|e| e.to_string())?);
    let request = request_builder::build_request::<Vec<u8>>(message.build().map_err(|e| e.to_string())?);

    // The body is ciphertext only the phone can read, so a file is safe; curl takes its configuration on standard
    // input, which therefore cannot also carry the body.
    let file = std::env::temp_dir().join(format!("harness-push-{}", uuid::Uuid::new_v4()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .and_then(|mut f| f.write_all(request.body()));
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let mut config = format!(
        "url = {}\nrequest = POST\ndata-binary = {}\ngloboff\nproto = \"=https\"\nmax-time = 20\nsilent\noutput = \"/dev/null\"\nwrite-out = \"%{{http_code}}\"\n",
        quote(&request.uri().to_string()),
        quote(&format!("@{}", file.display())),
    );
    for (name, value) in request.headers() {
        config += &format!("header = {}\n", quote(&format!("{}: {}", name.as_str(), value.to_str().unwrap_or_default())));
    }
    let result = written.map_err(|e| e.to_string()).and_then(|()| curl(&config));
    let _ = std::fs::remove_file(&file);
    result
}

/// Runs /usr/bin/curl with `config` on its standard input; returns the status it writes out.
fn curl(config: &str) -> Result<u16, String> {
    let mut child = Command::new("/usr/bin/curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0))
}
