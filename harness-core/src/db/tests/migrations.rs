use super::*;

/// A database brought up to just before the migration containing `marker`.
fn migrated_until(marker: &str) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    let before = MIGRATIONS.iter().position(|sql| sql.contains(marker)).unwrap();
    for sql in &MIGRATIONS[..before] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", before as i64).unwrap();
    conn
}

#[test]
fn the_one_chat_there_was_becomes_chat_1_with_its_votes_and_without_its_delivery_lines() {
    let mut conn = migrated_until("CREATE TABLE chats (");
    conn.execute_batch(
        "INSERT INTO invites (login, name, added_at) VALUES ('dan', 'Dan', '09:00');
         INSERT INTO chat_deliveries (id, kind, key, name, by_name, entries, last_time, text, at)
             VALUES (4, 'log', 's1', 'Queue jump', 'Will', 3, '10:48', 'log', '10:49');
         INSERT INTO chat_messages (id, author, name, text, at, kind, delivery_id) VALUES
             (1, 'owner', 'Will', '', '10:49', 'delivery', 4),
             (2, 'dan', 'Dan', 'hello', '10:50', 'message', NULL),
             (3, 'owner', 'Will', '', '10:51', 'withdrawn', 4);
         INSERT INTO chat_votes (id, message_id, question, choices, started_by, name, owner_name, ends_at)
             VALUES (5, 2, 'hello', '[\"Yes\",\"No\"]', 'dan', 'Dan', 'Will', '2999-01-01T00:00:00.000Z');",
    )
    .unwrap();
    migrate(&mut conn).unwrap();
    let chats = shared::chats(&conn).unwrap();
    assert_eq!(chats.iter().map(|c| (c.id, c.title.as_str())).collect::<Vec<_>>(), [(1, "Chat")]);
    assert!(chats[0].projects.is_empty());
    assert_eq!(shared::invites(&conn, 1).unwrap().iter().map(|i| i.login.as_str()).collect::<Vec<_>>(), ["dan"]);
    assert_eq!(shared::chat(&conn, 1).unwrap().iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["hello"]);
    let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'chat_deliveries'", [], |r| r.get(0)).unwrap();
    assert_eq!(tables, 0);
    assert_eq!(shared::open_votes(&conn, 1).unwrap().iter().map(|v| v.id).collect::<Vec<_>>(), [5]);
}

#[test]
fn an_empty_chat_from_before_is_not_kept() {
    let mut conn = migrated_until("CREATE TABLE chats (");
    migrate(&mut conn).unwrap();
    assert!(shared::chats(&conn).unwrap().is_empty());
}

#[test]
fn a_deleted_projects_queue_items_stay_archived_as_discarded() {
    let conn = open(":memory:").unwrap();
    let p = create_project(&conn, "p").unwrap();
    let id = add_proposed_queue_item(&conn, &p.id, "One").unwrap();
    delete_project(&conn, &p.id).unwrap();
    let projects: i64 = conn.query_row("SELECT COUNT(*) FROM projects WHERE id = ?1", [&p.id], |r| r.get(0)).unwrap();
    assert_eq!(projects, 0);
    let item = archived_item(&conn, id).unwrap();
    assert_eq!((item.project_id.as_str(), item.deleted), (p.id.as_str(), true));
}

/// Every column of queue item `id`, in the table's order.
fn stored_row(conn: &Connection, id: i64) -> Vec<rusqlite::types::Value> {
    conn.query_row("SELECT * FROM queue_items WHERE id = ?1", [id], |r| (0..r.as_ref().column_count()).map(|i| r.get(i)).collect())
        .unwrap()
}

#[test]
fn queue_items_lose_their_foreign_key_and_keep_their_rows_and_triggers() {
    let mut conn = migrated_until("CREATE TABLE queue_items_new");
    // Written by hand: today's `create_project` and `add_proposed_queue_item` fill columns these old tables lack.
    conn.execute("INSERT INTO projects (id, name, archived, created_at, updated_at) VALUES ('p', 'p', 0, 'c', 'u')", []).unwrap();
    conn.execute(
        "INSERT INTO queue_items (project_id, position, state, text, images, agent_written, agent_name, paused, created_at, updated_at)
         VALUES ('p', 1, 'proposed', 'One', '[]', 1, 'odd-yak', 1, 'c', 'u')",
        [],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    // The row as stored, since later migrations add columns `read_item` already reads: they must follow these unchanged.
    let before = stored_row(&conn, id);
    migrate(&mut conn).unwrap();
    assert_eq!(stored_row(&conn, id)[..before.len()], before);
    let sql: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name = 'queue_items'", [], |r| r.get(0)).unwrap();
    assert!(!sql.contains("REFERENCES"));
    let triggers: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'queue_items' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(triggers, ["queue_events_archived", "queue_events_created", "queue_events_state", "queue_items_archived", "queue_items_group"]);
}

#[test]
fn a_direct_messages_tab_from_before_replies_to_the_conversation_unless_an_older_one_is_open() {
    let mut conn = migrated_until("UPDATE slack_threads SET reply_to = 'channel' WHERE direct = 1");
    conn.execute_batch(
        "INSERT INTO slack_threads (id, channel, channel_name, thread_ts, reply_to, in_thread, direct, permalink, created_at, ended_at) VALUES
             (1, 'D1', 'ann', '1.0', 'thread', 0, 1, '', '', NULL),
             (2, 'D1', 'ann', '2.0', 'thread', 0, 1, '', '', NULL),
             (3, 'D2', 'bob', '3.0', 'thread', 0, 1, '', '', '10:00'),
             (4, 'C1', '#general', '4.0', 'thread', 0, 0, '', '', NULL);",
    )
    .unwrap();
    migrate(&mut conn).unwrap();
    let reply_to = |id: i64| slack_thread(&conn, id).unwrap().reply_to;
    assert_eq!([reply_to(1), reply_to(2), reply_to(3), reply_to(4)], [REPLY_CHANNEL, REPLY_THREAD, REPLY_CHANNEL, REPLY_THREAD]);
}
