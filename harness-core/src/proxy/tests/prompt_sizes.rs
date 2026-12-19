//! The size of each conversation's first prompt the proxy relays: recorded, before and after trimming, for a Messages
//! request with one message, and for nothing else.

use super::*;

/// A proxy relaying to an API that answers `ok`, and the prompt sizes it records.
fn sizing_proxy(trims: bool) -> (u16, std::thread::JoinHandle<()>, mpsc::Receiver<(usize, usize)>) {
    let (upstream, _) = fake_upstream(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
    let (sizes, recorded) = mpsc::channel();
    let sizes = std::sync::Mutex::new(sizes);
    let (port, served) = running_proxy_sizing("b", upstream, trims, Box::new(move |i, o| sizes.lock().unwrap().send((i, o)).unwrap()));
    (port, served, recorded)
}

/// A conversation's first Messages request: one message.
const ONE_MESSAGE: &str = r#"{"messages":[{"role":"user","content":"hi"}]}"#;

fn post(port: u16, target: &str, body: &str) -> String {
    send(port, format!("POST {target} HTTP/1.1\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes())
}

#[test]
fn a_relayed_messages_request_records_its_size_before_and_after_trimming() {
    let body = r#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"name":"Agent"},{"name":"Bash"}]}"#;
    let kept = r#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"name":"Bash"}]}"#;
    for (trims, after) in [(true, kept.len()), (false, body.len())] {
        let (port, served, recorded) = sizing_proxy(trims);
        assert!(post(port, "/v1/messages?beta=true", body).ends_with("ok"));
        local_request(port, "POST", QUIT_PATH);
        served.join().unwrap();
        assert_eq!(recorded.try_iter().collect::<Vec<_>>(), [(body.len(), after)], "trims: {trims}");
    }
}

#[test]
fn a_messages_request_the_api_never_got_still_records_its_size() {
    let (sizes, recorded) = mpsc::channel();
    let sizes = std::sync::Mutex::new(sizes);
    let (port, served) = running_proxy_sizing("b", nowhere(), false, Box::new(move |i, o| sizes.lock().unwrap().send((i, o)).unwrap()));
    assert!(post(port, "/v1/messages", ONE_MESSAGE).starts_with("HTTP/1.1 502"));
    local_request(port, "POST", QUIT_PATH);
    served.join().unwrap();
    assert_eq!(recorded.try_iter().collect::<Vec<_>>(), [(ONE_MESSAGE.len(), ONE_MESSAGE.len())]);
}

#[test]
fn a_one_message_request_is_recorded() {
    let (port, served, recorded) = sizing_proxy(true);
    assert!(post(port, "/v1/messages", ONE_MESSAGE).ends_with("ok"));
    local_request(port, "POST", QUIT_PATH);
    served.join().unwrap();
    assert_eq!(recorded.try_iter().collect::<Vec<_>>(), [(ONE_MESSAGE.len(), ONE_MESSAGE.len())]);
}

#[test]
fn a_later_turn_or_a_body_without_one_message_is_relayed_but_not_recorded() {
    let later = r#"{"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"go"}]}"#;
    for body in [later, r#"{"messages":[]}"#, "{}", "not json"] {
        let (port, served, recorded) = sizing_proxy(true);
        assert!(post(port, "/v1/messages", body).ends_with("ok"), "{body}");
        local_request(port, "POST", QUIT_PATH);
        served.join().unwrap();
        assert_eq!(recorded.try_iter().count(), 0, "{body}");
    }
}

#[test]
fn token_counts_other_requests_and_the_status_and_quit_paths_record_nothing() {
    let (port, served, recorded) = sizing_proxy(true);
    assert_eq!(local_request(port, "GET", STATUS_PATH).as_deref(), Some("b"));
    local_request(port, "POST", QUIT_PATH);
    served.join().unwrap();
    assert_eq!(recorded.try_iter().count(), 0);
    for target in ["/v1/messages/count_tokens", "/v1/models"] {
        let (port, served, recorded) = sizing_proxy(true);
        assert!(post(port, target, "{}").ends_with("ok"));
        local_request(port, "POST", QUIT_PATH);
        served.join().unwrap();
        assert_eq!(recorded.try_iter().count(), 0, "{target}");
    }
}

#[test]
fn a_prompt_size_is_written_to_the_apps_database_and_a_missing_one_is_passed_over() {
    let dir = std::env::temp_dir().join(format!("harness-proxy-sizes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("harness.db");
    record_size(&path, 10, 8);
    assert!(!path.exists(), "made a database");
    let c = db::open(&path).unwrap();
    record_size(&path, 10, 8);
    let rows: (i64, i64) = c.query_row("SELECT bytes_in, bytes_out FROM prompt_sizes", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(rows, (10, 8));
    std::fs::remove_dir_all(&dir).unwrap();
}
