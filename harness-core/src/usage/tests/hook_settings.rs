//! The hook settings Claude Code is given.

use super::*;

#[test]
fn settings_make_one_binary_the_status_line_and_every_hook_of_the_folder() {
    let text = settings(Path::new("/tmp/usage dir")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let exe = crate::tmux::shell_quote(&crate::command_binary(std::env::current_exe().unwrap()).to_string_lossy());
    let dir = crate::tmux::shell_quote("/tmp/usage dir");
    assert_eq!(v["statusLine"]["command"], format!("{exe} statusline {dir}"));
    assert_eq!(v["hooks"]["StopFailure"][0]["hooks"][0]["command"], format!("{exe} limit-hit {dir}"));
    assert_eq!(v["hooks"]["StopFailure"][1]["hooks"][0]["command"], format!("{exe} stop-failure {dir}"));
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], format!("{exe} turn-end {dir}"));
    // No matcher, so automatic and manual compactions both run it.
    assert_eq!(v["hooks"]["PreCompact"], json!([{ "hooks": [{ "type": "command", "command": format!("{exe} compact-start {dir}") }] }]));
    let home = Path::new(&std::env::var("HOME").unwrap()).to_path_buf();
    assert_eq!(v["sandbox"]["network"]["allowUnixSockets"], json!(unix_sockets(&home)));
    assert_eq!(v["sandbox"]["filesystem"]["allowWrite"], json!(writable_paths(&home)));
}

#[test]
fn sandboxed_commands_may_write_cargos_folder_the_build_caches_the_servers_and_kaches_store() {
    let expected = ["/Users/u/.cargo", "/Users/u/harness-harness/caches", "/Users/u/harness-harness/servers", "/Users/u/Library/Caches/kache", "/Users/u/Library/Logs/kache"];
    assert_eq!(writable_paths(Path::new("/Users/u")), expected);
}

#[test]
fn sandboxed_commands_may_connect_to_the_secrets_socket_and_kaches() {
    let sockets = unix_sockets(Path::new("/Users/u"));
    assert_eq!(sockets[..sockets.len() - 2], crate::secrets::socket_paths());
    assert_eq!(sockets[sockets.len() - 2..], ["/Users/u/Library/Caches/kache/ipc/d.sock", "/Users/u/Library/Caches/kache/ipc/d.ctl"]);
}
