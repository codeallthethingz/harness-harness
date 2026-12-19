use super::*;

fn new(conn: &Connection, channel: &str, ts: &str) -> i64 {
    add_slack_thread(conn, &NewSlackThread { channel, channel_name: "general", thread_ts: ts, in_thread: false, direct: false, permalink: "https://x.slack.com/archives/C1/p1" }).unwrap()
}

fn msg(ts: &str, mention: bool) -> SlackMessage {
    SlackMessage { ts: ts.into(), user: "U1".into(), name: "Ann".into(), text: format!("at {ts}"), mention, files: vec![] }
}

#[test]
fn a_thread_starts_untriaged_with_replies_into_the_thread() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "C1", "1700000000.000100");
    let t = slack_thread(&conn, id).unwrap();
    assert_eq!((t.reply_to.as_str(), t.triaged, t.unread), (REPLY_THREAD, false, 0));
    assert_eq!(untriaged_slack_threads(&conn).unwrap().len(), 1);
    assert_eq!(find_slack_thread(&conn, "C1", "1700000000.000100").unwrap().map(|t| t.id), Some(id));
    assert!(channel_slack_thread(&conn, "C1").unwrap().is_none());
}

#[test]
fn the_triage_sets_projects_in_order_and_where_replies_go() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "D1", "1700000000.000100");
    set_slack_triage(&conn, id, &["b".into(), "a".into(), "b".into()], REPLY_CHANNEL, true).unwrap();
    let t = slack_thread(&conn, id).unwrap();
    assert_eq!((t.projects, t.reply_to.as_str(), t.triaged, t.mention_only), (vec!["b".to_string(), "a".to_string()], REPLY_CHANNEL, true, true));
    assert_eq!(channel_slack_thread(&conn, "D1").unwrap().map(|t| t.id), Some(id));
    assert!(untriaged_slack_threads(&conn).unwrap().is_empty());
    set_slack_triage_error(&conn, id, "no answer").unwrap();
    assert_eq!(slack_thread(&conn, id).unwrap().triage_error.as_deref(), Some("no answer"));
}

#[test]
fn messages_are_saved_once_in_ts_order_and_counted_unread() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "C1", "1700000000.000100");
    assert_eq!(add_slack_messages(&conn, id, &[msg("1700000002.000000", true), msg("1700000001.000000", false)]).unwrap(), 2);
    assert_eq!(add_slack_messages(&conn, id, &[msg("1700000002.000000", true), msg("1700000003.000000", false)]).unwrap(), 1);
    let ts: Vec<String> = slack_messages(&conn, id).unwrap().into_iter().map(|m| m.ts).collect();
    assert_eq!(ts, ["1700000001.000000", "1700000002.000000", "1700000003.000000"]);
    assert_eq!(latest_slack_ts(&conn, id).unwrap().as_deref(), Some("1700000003.000000"));
    assert!(slack_message_seen(&conn, "C1", "1700000001.000000").unwrap());
    assert!(!slack_message_seen(&conn, "C2", "1700000001.000000").unwrap());
    assert_eq!((slack_thread(&conn, id).unwrap().unread, slack_thread(&conn, id).unwrap().mentions), (3, 1));
    read_slack_thread(&conn, id).unwrap();
    assert_eq!(slack_thread(&conn, id).unwrap().unread, 0);
}

#[test]
fn an_ended_thread_leaves_the_open_list_until_reopened() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "C1", "1700000000.000100");
    end_slack_thread(&conn, id).unwrap();
    assert!(open_slack_threads(&conn).unwrap().is_empty());
    assert!(find_slack_thread(&conn, "C1", "1700000000.000100").unwrap().is_some());
    reopen_slack_thread(&conn, id).unwrap();
    assert_eq!(open_slack_threads(&conn).unwrap().len(), 1);
}

#[test]
fn a_thread_shows_its_claude_while_that_conversation_runs_and_keeps_the_unseen_line() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "C1", "1700000000.000100");
    let t = slack_thread(&conn, id).unwrap();
    assert_eq!((t.agent_item, t.seen_ts), (None, None));
    let p = create_project(&conn, "p").unwrap();
    let talk = add_conversation(&conn, &p.id, "hi", &[], "").unwrap().id;
    set_slack_agent(&conn, id, talk, Some("1700000001.000000")).unwrap();
    let t = slack_thread(&conn, id).unwrap();
    assert_eq!((t.agent_item, t.seen_ts.as_deref()), (Some(talk), Some("1700000001.000000")));
    assert_eq!(slack_thread_of_agent(&conn, talk).unwrap().map(|t| t.id), Some(id));
    assert_eq!(slack_thread_of_agent(&conn, talk + 1).unwrap(), None);
    set_slack_seen(&conn, id, "1700000002.000000").unwrap();
    assert_eq!(slack_thread(&conn, id).unwrap().seen_ts.as_deref(), Some("1700000002.000000"));
    archive_queue_item(&conn, talk, false).unwrap();
    assert_eq!(slack_thread(&conn, id).unwrap().agent_item, None, "an ended conversation is no longer its Claude");
}

#[test]
fn the_users_pick_of_projects_replaces_the_triagers_and_keeps_its_answer() {
    let conn = open(":memory:").unwrap();
    let id = new(&conn, "C1", "1700000000.000100");
    set_slack_triage(&conn, id, &["a".into()], REPLY_CHANNEL, true).unwrap();
    set_slack_projects(&conn, id, &["c".into(), "b".into()]).unwrap();
    let t = slack_thread(&conn, id).unwrap();
    assert_eq!((t.projects, t.reply_to.as_str(), t.mention_only), (vec!["c".to_string(), "b".to_string()], REPLY_CHANNEL, true));
}

#[test]
fn a_direct_message_has_one_tab_the_oldest_open_else_the_oldest_ended() {
    let conn = open(":memory:").unwrap();
    let direct = |ts| add_slack_thread(&conn, &NewSlackThread { channel: "D1", channel_name: "ann", thread_ts: ts, in_thread: false, direct: true, permalink: "" }).unwrap();
    assert!(direct_slack_thread(&conn, "D1").unwrap().is_none());
    let (first, second) = (direct("1700000001.000000"), direct("1700000002.000000"));
    new(&conn, "D1", "1700000000.000000");
    assert_eq!(direct_slack_thread(&conn, "D1").unwrap().map(|t| t.id), Some(first));
    end_slack_thread(&conn, first).unwrap();
    assert_eq!(direct_slack_thread(&conn, "D1").unwrap().map(|t| t.id), Some(second));
    end_slack_thread(&conn, second).unwrap();
    assert_eq!(direct_slack_thread(&conn, "D1").unwrap().map(|t| t.id), Some(first));
    assert!(direct_slack_thread(&conn, "D2").unwrap().is_none());
}

#[test]
fn a_direct_messages_tab_replies_to_the_conversation_from_the_start() {
    let conn = open(":memory:").unwrap();
    let id = add_slack_thread(&conn, &NewSlackThread { channel: "D1", channel_name: "ann", thread_ts: "1700000001.000000", in_thread: false, direct: true, permalink: "" }).unwrap();
    assert_eq!(slack_thread(&conn, id).unwrap().reply_to, REPLY_CHANNEL);
}
