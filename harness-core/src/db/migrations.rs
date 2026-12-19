//! The schema steps.

/// Schema steps in order. Step N (1-based) brings `PRAGMA user_version` to N.
/// Append new steps; never edit a shipped one.
pub(super) const MIGRATIONS: &[&str] = &[
    "CREATE TABLE projects (
        id TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL,
        archived INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );",
    "ALTER TABLE projects ADD COLUMN session_id TEXT;",
    "CREATE TABLE project_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id),
        session_id TEXT NOT NULL,
        PRIMARY KEY (project_id, session_id)
    );
    INSERT INTO project_sessions (project_id, session_id)
        SELECT id, session_id FROM projects WHERE session_id IS NOT NULL;
    ALTER TABLE projects DROP COLUMN session_id;",
    "CREATE TABLE project_folders (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        tmux_session TEXT,
        PRIMARY KEY (project_id, path)
    );",
    "CREATE TABLE settings (
        key TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    );",
    // Separate from project_folders, which holds one tmux session per folder, so a cloud session
    // never replaces the folder's own one.
    "CREATE TABLE project_cloud_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        tmux_session TEXT NOT NULL,
        PRIMARY KEY (project_id, tmux_session)
    );",
    // One lead session per project, from older versions; project_folders.tmux_session is kept for the ones started per folder before.
    "ALTER TABLE projects ADD COLUMN tmux_session TEXT;",
    // Phones that turned on notifications (push.rs). `label` names the phone in the Pair phone dialog.
    "CREATE TABLE push_subscriptions (
        endpoint TEXT PRIMARY KEY NOT NULL,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        label TEXT NOT NULL,
        added_at TEXT NOT NULL
    );",
    // A random id the phone's browser keeps, so a phone that subscribes again replaces its own row.
    "ALTER TABLE push_subscriptions ADD COLUMN device TEXT;",
    // Automatic moved from a project's account choice ("@auto") to its own switch; those projects keep it on.
    "INSERT OR REPLACE INTO settings (key, value)
        SELECT 'project_automatic:' || substr(key, 17), '1' FROM settings WHERE key LIKE 'project_account:%' AND value = '@auto';
    UPDATE settings SET value = '' WHERE key LIKE 'project_account:%' AND value = '@auto';",
    // Created the tables of the Slack integration, since removed. Kept as an empty step so later step numbers stay
    // the same for databases that ran it.
    "",
    // Files the user added under Important files, each inside one of the project's folders when added.
    "CREATE TABLE project_files (
        project_id TEXT NOT NULL REFERENCES projects(id),
        path TEXT NOT NULL,
        PRIMARY KEY (project_id, path)
    );",
    // The sidebar order, set by dragging. Filled from the old order (most recently updated first) so nothing moves.
    "ALTER TABLE projects ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
    UPDATE projects SET position = (SELECT COUNT(*) FROM projects p
        WHERE p.updated_at > projects.updated_at OR (p.updated_at = projects.updated_at AND p.rowid > projects.rowid));",
    // The project's queue of work (see queue.rs). The brief's files and approach are a markdown file per item.
    "CREATE TABLE queue_items (
        id INTEGER PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        position INTEGER NOT NULL,
        state TEXT NOT NULL,
        text TEXT NOT NULL,
        images TEXT NOT NULL,
        description TEXT,
        persona TEXT,
        model TEXT,
        model_reason TEXT,
        size TEXT,
        run_when TEXT NOT NULL DEFAULT 'now',
        overlaps TEXT NOT NULL DEFAULT '[]',
        note TEXT,
        triager_session_id TEXT,
        error TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );",
    // The worker a queue item runs in (queue.rs): its tmux pane and session, and its branch and working tree.
    "ALTER TABLE queue_items ADD COLUMN worker_pane TEXT;
    ALTER TABLE queue_items ADD COLUMN worker_session_id TEXT;
    ALTER TABLE queue_items ADD COLUMN branch TEXT;
    ALTER TABLE queue_items ADD COLUMN worktree TEXT;",
    // Worker starts that failed or died without a report since the last brief, and the report of a worker that
    // stopped without finishing, while the triager rewrites the brief from it.
    "ALTER TABLE queue_items ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN worker_report TEXT;",
    // A finished item's pull request while its checks run, and the items Harness adds for merged pull requests and
    // failed checks (queue.rs).
    "ALTER TABLE queue_items ADD COLUMN kind TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_number INTEGER;
    ALTER TABLE queue_items ADD COLUMN pr_url TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_folder TEXT;
    ALTER TABLE queue_items ADD COLUMN checks_head TEXT;
    ALTER TABLE queue_items ADD COLUMN pr_failure TEXT;",
    // Whether the triager judged an item a bug or a feature; NULL for items triaged before this.
    "ALTER TABLE queue_items ADD COLUMN category TEXT;",
    // A judge item's answer, `yes` or `no`, to whether its pull request may merge without the user, and why (queue.rs).
    "ALTER TABLE queue_items ADD COLUMN verdict TEXT;
    ALTER TABLE queue_items ADD COLUMN verdict_reason TEXT;",
    // The conversation that added an item without the user (`harness queue cleanup`, main.rs), by its first line.
    "ALTER TABLE queue_items ADD COLUMN added_by TEXT;",
    // Judge items are no longer made; drop those already in the queue (their brief files stay on disk).
    "DELETE FROM queue_items WHERE kind = 'judge';",
    // The judge's verdict on each open pull request at the head commit it read (queue.rs `judge_prs`); one row per
    // pull request, replaced when its head moves. `judged_at` is in Unix seconds.
    "CREATE TABLE pr_verdicts (
        folder TEXT NOT NULL,
        number INTEGER NOT NULL,
        head TEXT NOT NULL,
        yes INTEGER NOT NULL,
        reason TEXT NOT NULL,
        judged_at INTEGER NOT NULL,
        PRIMARY KEY (folder, number)
    );",
    // An item that waits for the night and empty queues before it starts (queue.rs `to_start`).
    "ALTER TABLE queue_items ADD COLUMN overnight INTEGER NOT NULL DEFAULT 0;",
    // The pull requests a `merged` item cleans up after, as a JSON list of `MergedPr`; NULL for items added before
    // one item could cover several (they cover `pr_number` only).
    "ALTER TABLE queue_items ADD COLUMN merged_prs TEXT;",
    // The queue's pause became one per project (queue.rs `paused`): a global pause carries over to every project.
    "INSERT INTO settings (key, value) SELECT 'queue_paused_projects', json_group_array(id) FROM projects
         WHERE EXISTS (SELECT 1 FROM settings WHERE key = 'queue_paused' AND value = '1') HAVING count(*) > 0;
     DELETE FROM settings WHERE key = 'queue_paused';",
    // Finished, failed and discarded items are archived, not deleted (`archive_queue_item`): `archived_at` is set, `state`
    // stays as it was at the end, `deleted` is 1 for an item the user discarded, and `mode` is the project's quality
    // mode (production or prototype) when it was archived. An archived row's state no longer changes.
    "ALTER TABLE queue_items ADD COLUMN archived_at TEXT;
    ALTER TABLE queue_items ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN mode TEXT;
    CREATE TRIGGER queue_items_archived BEFORE UPDATE OF state ON queue_items
        WHEN OLD.archived_at IS NOT NULL AND NEW.state IS NOT OLD.state BEGIN SELECT RAISE(IGNORE); END;",
    // Each item's touch points, for its times (`times`): `kind` is a state it entered, `created`, `archived`, `report`,
    // `asked`/`answered` (a question to the user), `conflict`/`conflict_cleared`, `checks_run` (detail: a JSON
    // `{head, started, finished, passed}`) or `action` (detail: what the user did). States are written by the triggers.
    "CREATE TABLE queue_events (item_id INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL, detail TEXT);
    CREATE INDEX queue_events_item ON queue_events (item_id, at);
    CREATE TRIGGER queue_events_created AFTER INSERT ON queue_items BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'created', NULL),
            (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_state AFTER UPDATE OF state ON queue_items WHEN NEW.state IS NOT OLD.state BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_archived AFTER UPDATE OF archived_at ON queue_items
        WHEN OLD.archived_at IS NULL AND NEW.archived_at IS NOT NULL BEGIN
        INSERT INTO queue_events VALUES (NEW.id, NEW.archived_at, 'archived', NULL);
    END;",
    // Items spawned by others (`set_spawn`): `parent_id` is the item that led to it, `group_id` the first item of the
    // chain (its own id for an item nothing spawned), `spawn_type` `before_pr` or `follow_up` (whether the parent had
    // opened its pull request yet), and `spawn_kind` proposed, cleanup, checks, conflict, change or merged.
    "ALTER TABLE queue_items ADD COLUMN group_id INTEGER;
    ALTER TABLE queue_items ADD COLUMN parent_id INTEGER;
    ALTER TABLE queue_items ADD COLUMN spawn_type TEXT;
    ALTER TABLE queue_items ADD COLUMN spawn_kind TEXT;
    UPDATE queue_items SET group_id = id;
    CREATE TRIGGER queue_items_group AFTER INSERT ON queue_items WHEN NEW.group_id IS NULL BEGIN
        UPDATE queue_items SET group_id = NEW.id WHERE id = NEW.id;
    END;",
    // What each session of an item used (`save_usage`): role triager, worker or conversation; `attempt` counts the
    // item's sessions in that role from 1, and `session` keeps a session's row one however often it is saved.
    "CREATE TABLE queue_usage (item_id INTEGER NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL, session TEXT NOT NULL,
        model TEXT, input INTEGER NOT NULL, output INTEGER NOT NULL, cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
        agent_secs REAL NOT NULL, UNIQUE (item_id, role, session));
    CREATE TABLE queue_tool_calls (item_id INTEGER NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL, tool TEXT NOT NULL,
        program TEXT NOT NULL, calls INTEGER NOT NULL);
    CREATE INDEX queue_tool_calls_item ON queue_tool_calls (item_id);",
    // The last pull request view fetched (`git::pull_request_diff`'s JSON as text), shown at once when the view opens.
    "CREATE TABLE pr_views (folder TEXT NOT NULL, number INTEGER NOT NULL, data TEXT NOT NULL, fetched_at TEXT NOT NULL,
        PRIMARY KEY (folder, number));",
    // Agents run as `claude -p` (agent.rs), by handle: where reading their outbox resumes, and the permission and
    // question requests already answered, so none shows twice.
    "CREATE TABLE agent_outboxes (handle TEXT PRIMARY KEY, offset INTEGER NOT NULL);
    CREATE TABLE agent_answered (handle TEXT NOT NULL, request_id TEXT NOT NULL, PRIMARY KEY (handle, request_id));",
    // How a worker or conversation runs now (`json` or `terminal`), and its JSON agent's folder name under
    // `agents/`, kept while it runs in a terminal so "Back to JSON" resumes the same agent.
    "ALTER TABLE queue_items ADD COLUMN agent_kind TEXT;
    ALTER TABLE queue_items ADD COLUMN agent_folder TEXT;",
    // The triager's short name for the item, which its branch is made from (queue.rs `free_branch`).
    "ALTER TABLE queue_items ADD COLUMN name TEXT;",
    // An agent, not the user, wrote the item's text: triage keeps its text and does not reword it, but still writes the short description.
    "ALTER TABLE queue_items ADD COLUMN agent_written INTEGER NOT NULL DEFAULT 0;",
    // Why the item waits for a working tree (git.rs `take_slot`), and since when (Unix seconds), for serving the oldest first.
    "ALTER TABLE queue_items ADD COLUMN waiting TEXT;
    ALTER TABLE queue_items ADD COLUMN waiting_since INTEGER;",
    // A project's folders are called its project contexts; the rename keeps the rows.
    "ALTER TABLE project_folders RENAME TO project_contexts;",
    // The triager's questions about an unclear item, as a JSON array, while it waits in `clarify` for the user's answers.
    "ALTER TABLE queue_items ADD COLUMN clarify TEXT;",
    // A project context's folders (ending in `/`, `./` for the context itself) and files, as git tracks them, with a
    // file's line count and a short description where the mapper (context_map.rs) wrote one. The triager's map.
    "CREATE TABLE context_entries (project_id TEXT NOT NULL, context TEXT NOT NULL, path TEXT NOT NULL, lines INTEGER,
        description TEXT, PRIMARY KEY (project_id, context, path));",
    // An item the user paused (queue.rs `to_start`): it does not start until resumed; items below it still do.
    "ALTER TABLE queue_items ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;",
    // A running worker's number, shown on its robot (`start_work`): the lowest no other live pane holds, across
    // projects; cleared when its pane ends.
    "ALTER TABLE queue_items ADD COLUMN agent_number INTEGER;",
    // A held item whose text was edited is triaged again at once; its new brief puts it back on hold, not in the queue.
    "ALTER TABLE queue_items ADD COLUMN hold_after_triage INTEGER NOT NULL DEFAULT 0;",
    // The working tree taken from the item while its worker was idle, for a waiting item (queue.rs `take_slot_for`);
    // None once the worker has a tree again (commands/queue.rs `worktree_cli`).
    "ALTER TABLE queue_items ADD COLUMN taken_tree TEXT;",
    // Every name an agent was given (names.rs `next_name`), never reused: the task it works on and its Claude Code
    // session; and the name of each task's agent, which keeps it across restarts.
    "CREATE TABLE agent_names (name TEXT NOT NULL UNIQUE, task_id INTEGER, session_id TEXT);
    ALTER TABLE queue_items ADD COLUMN agent_name TEXT;",
    // Sharing over the tailnet (remote.rs, db/shared.rs): the people invited to read, by Tailscale login; the
    // owner's devices paired with the token, by Tailscale device ID; and the owner's other devices that asked to
    // read, with the answer (`asking`, `read` or `refused`).
    "CREATE TABLE invites (login TEXT PRIMARY KEY, name TEXT NOT NULL, added_at TEXT NOT NULL);
    CREATE TABLE paired_devices (device_id TEXT PRIMARY KEY, login TEXT NOT NULL, name TEXT NOT NULL, os TEXT NOT NULL,
        paired_at TEXT NOT NULL);
    CREATE TABLE device_access (device_id TEXT PRIMARY KEY, login TEXT NOT NULL, name TEXT NOT NULL, os TEXT NOT NULL,
        ip TEXT NOT NULL, access TEXT NOT NULL, asked_at TEXT NOT NULL);",
    // The chat between the owner, the people invited and Claude (db/shared.rs). `kind`: `message`, `claude` (Claude's
    // answer), `delivery` (a conversation delivered to Claude, `delivery_id`), `added` (Claude joined) or `withdrawn`.
    // A delivery holds the text Claude may read: `entries` of a conversation's log entries, the last at `last_time`.
    "CREATE TABLE chat_messages (id INTEGER PRIMARY KEY, author TEXT NOT NULL, name TEXT NOT NULL, text TEXT NOT NULL,
        at TEXT NOT NULL, kind TEXT NOT NULL, delivery_id INTEGER);
    CREATE TABLE chat_deliveries (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, transcript TEXT NOT NULL,
        conversation TEXT NOT NULL, by_name TEXT NOT NULL, entries INTEGER NOT NULL, last_time TEXT NOT NULL,
        text TEXT NOT NULL, at TEXT NOT NULL, revoked_at TEXT);",
    // A delivery is of any pane, not only a conversation's log: `kind` names the pane (log, assistant, brief,
    // archived, metrics, pr, branch-diff, file or artifact) and `key` which one (db/shared.rs `Delivery`). `link` is
    // the address a delivery line opens, where there is one. Deliveries made before were all of logs, keyed by the
    // session, with the transcript after a `/` when it differs.
    "CREATE TABLE chat_deliveries_new (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, name TEXT NOT NULL,
        link TEXT, by_name TEXT NOT NULL, entries INTEGER NOT NULL, last_time TEXT NOT NULL, text TEXT NOT NULL,
        at TEXT NOT NULL, revoked_at TEXT);
    INSERT INTO chat_deliveries_new (id, kind, key, name, by_name, entries, last_time, text, at, revoked_at)
        SELECT id, 'log', CASE WHEN session_id = transcript THEN session_id ELSE session_id || '/' || transcript END,
            conversation, by_name, entries, last_time, text, at, revoked_at FROM chat_deliveries;
    DROP TABLE chat_deliveries;
    ALTER TABLE chat_deliveries_new RENAME TO chat_deliveries;",
    // A deleted project's queue items stay, archived (`delete_project`), so `project_id` no longer references
    // `projects`: the foreign key made deleting any project that ever had an item fail. Dropping the table drops its
    // triggers, so they are made again as they were.
    "CREATE TABLE queue_items_new (
        id INTEGER PRIMARY KEY,
        project_id TEXT NOT NULL,
        position INTEGER NOT NULL,
        state TEXT NOT NULL,
        text TEXT NOT NULL,
        images TEXT NOT NULL,
        description TEXT,
        persona TEXT,
        model TEXT,
        model_reason TEXT,
        size TEXT,
        run_when TEXT NOT NULL DEFAULT 'now',
        overlaps TEXT NOT NULL DEFAULT '[]',
        note TEXT,
        triager_session_id TEXT,
        error TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        worker_pane TEXT,
        worker_session_id TEXT,
        branch TEXT,
        worktree TEXT,
        attempts INTEGER NOT NULL DEFAULT 0,
        worker_report TEXT,
        kind TEXT,
        pr_number INTEGER,
        pr_url TEXT,
        pr_folder TEXT,
        checks_head TEXT,
        pr_failure TEXT,
        category TEXT,
        verdict TEXT,
        verdict_reason TEXT,
        added_by TEXT,
        overnight INTEGER NOT NULL DEFAULT 0,
        merged_prs TEXT,
        archived_at TEXT,
        deleted INTEGER NOT NULL DEFAULT 0,
        mode TEXT,
        group_id INTEGER,
        parent_id INTEGER,
        spawn_type TEXT,
        spawn_kind TEXT,
        agent_kind TEXT,
        agent_folder TEXT,
        name TEXT,
        agent_written INTEGER NOT NULL DEFAULT 0,
        waiting TEXT,
        waiting_since INTEGER,
        clarify TEXT,
        paused INTEGER NOT NULL DEFAULT 0,
        agent_number INTEGER,
        hold_after_triage INTEGER NOT NULL DEFAULT 0,
        taken_tree TEXT,
        agent_name TEXT
    );
    INSERT INTO queue_items_new SELECT * FROM queue_items;
    DROP TABLE queue_items;
    ALTER TABLE queue_items_new RENAME TO queue_items;
    CREATE TRIGGER queue_items_archived BEFORE UPDATE OF state ON queue_items
        WHEN OLD.archived_at IS NOT NULL AND NEW.state IS NOT OLD.state BEGIN SELECT RAISE(IGNORE); END;
    CREATE TRIGGER queue_events_created AFTER INSERT ON queue_items BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'created', NULL),
            (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_state AFTER UPDATE OF state ON queue_items WHEN NEW.state IS NOT OLD.state BEGIN
        INSERT INTO queue_events VALUES (NEW.id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NEW.state, NULL);
    END;
    CREATE TRIGGER queue_events_archived AFTER UPDATE OF archived_at ON queue_items
        WHEN OLD.archived_at IS NULL AND NEW.archived_at IS NOT NULL BEGIN
        INSERT INTO queue_events VALUES (NEW.id, NEW.archived_at, 'archived', NULL);
    END;
    CREATE TRIGGER queue_items_group AFTER INSERT ON queue_items WHEN NEW.group_id IS NULL BEGIN
        UPDATE queue_items SET group_id = NEW.id WHERE id = NEW.id;
    END;",
    // A chat question put to a vote (db/shared.rs `start_vote`): `message_id` is the question's line, `choices` a JSON
    // array, `started_by` the login of who started it and `name` theirs, `owner_name` the owner's name at the start,
    // for naming the owner among those who did not vote. Each person in the chat casts one ballot. When the vote
    // closes, `result` holds its JSON (`VoteResult`) and a chat line of kind `vote` with `vote_id` shows it.
    "CREATE TABLE chat_votes (id INTEGER PRIMARY KEY, message_id INTEGER NOT NULL, question TEXT NOT NULL,
        choices TEXT NOT NULL, started_by TEXT NOT NULL, name TEXT NOT NULL, owner_name TEXT NOT NULL,
        ends_at TEXT NOT NULL, closed_at TEXT, result TEXT);
    CREATE TABLE chat_ballots (vote_id INTEGER NOT NULL, login TEXT NOT NULL, name TEXT NOT NULL, choice TEXT NOT NULL,
        UNIQUE (vote_id, login));
    ALTER TABLE chat_messages ADD COLUMN vote_id INTEGER;",
    // Messages `harness message` left for a conversation, run from outside the app (a launchd or cron job); the app's
    // queue loop posts each into its conversation and then deletes it (queue.rs `deliver_messages`).
    "CREATE TABLE pending_messages (id INTEGER PRIMARY KEY, item_id INTEGER NOT NULL, text TEXT NOT NULL, created_at TEXT NOT NULL);",
    // Several chats at once (db/shared.rs `Chat`), each with the projects its guests and its Claude may read
    // (`chat_projects`); an invite and a message belong to one chat. An ended chat keeps its row, with `ended_at`, so
    // its id is never given to another. The one chat there was becomes chat 1, if anything was in it, and a vote
    // belongs to its question's chat.
    "CREATE TABLE chats (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, created_at TEXT NOT NULL, ended_at TEXT, view TEXT, view_seq INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE chat_projects (chat_id INTEGER NOT NULL, project TEXT NOT NULL, PRIMARY KEY (chat_id, project));
    INSERT INTO chats (id, title, created_at)
        SELECT 1, 'Chat', strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
        WHERE EXISTS (SELECT 1 FROM chat_messages) OR EXISTS (SELECT 1 FROM invites);
    CREATE TABLE invites_new (chat_id INTEGER NOT NULL, login TEXT NOT NULL, name TEXT NOT NULL, added_at TEXT NOT NULL,
        PRIMARY KEY (chat_id, login));
    INSERT INTO invites_new (chat_id, login, name, added_at) SELECT 1, login, name, added_at FROM invites;
    DROP TABLE invites;
    ALTER TABLE invites_new RENAME TO invites;
    ALTER TABLE chat_messages ADD COLUMN chat_id INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE chat_votes ADD COLUMN chat_id INTEGER NOT NULL DEFAULT 1;",
    // Nothing is delivered to Claude any more: each chat's Claude reads its projects with tools (tools.rs). The lines
    // that told of deliveries and withdrawals go with them.
    "DELETE FROM chat_messages WHERE kind IN ('delivery', 'withdrawn');
    ALTER TABLE chat_messages DROP COLUMN delivery_id;
    DROP TABLE chat_deliveries;",
    // A chat whose context is All (db/shared.rs `chat_scope`): its guests and its Claude read every project, including
    // ones added after it started; `chat_projects` holds its list only while the flag is off. Chats started before
    // keep their list.
    "ALTER TABLE chats ADD COLUMN all_projects INTEGER NOT NULL DEFAULT 0;",
    // A message Harness writes itself (queue.rs `announce_commands`) waits with the others, and goes in after Harness's
    // marker; it may be for a queue worker too, not only a conversation.
    "ALTER TABLE pending_messages ADD COLUMN harness INTEGER NOT NULL DEFAULT 0;",
    // An item Harness adds at night (overnight.rs): its pull request waits for the user rather than merging by itself,
    // and the model it was added with outlasts triage.
    "ALTER TABLE queue_items ADD COLUMN no_automerge INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN fixed_model TEXT;",
    // The triager's judgement that the item's pull request could merge without a person reading it, once deklonked
    // and green, and why. Only recorded and shown for now: nothing merges on it.
    "ALTER TABLE queue_items ADD COLUMN automerge INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN automerge_reason TEXT;",
    // The user edited the item's brief by hand (`edit_queue_brief`): its triager keeps their text and fills in only the
    // fields it still needs. Cleared once a triager's brief is saved (`finish_triage`).
    "ALTER TABLE queue_items ADD COLUMN brief_edited INTEGER NOT NULL DEFAULT 0;",
    // The servers agents leave running for the user (db/servers.rs, servers.rs), each from its own copy of a working
    // tree, so a server never holds a working tree of the pools.
    "CREATE TABLE servers (id INTEGER PRIMARY KEY AUTOINCREMENT, project_id TEXT NOT NULL, name TEXT NOT NULL,
        url TEXT NOT NULL, pid INTEGER NOT NULL, folder TEXT NOT NULL, started_at TEXT NOT NULL, UNIQUE (project_id, name));",
    // Queue workers and conversations share one pool of working trees, sized by `working_trees_total` alone: the
    // workers' share of it goes.
    "DELETE FROM settings WHERE key = 'worker_trees';",
    // Each Claude account's newest usage reading (db/account_usage.rs), which was a file per account in the usage
    // folder, and the time its last refusal holds it at its limit until, which was another. `read_at` is unix
    // milliseconds, 0 for a row with a refusal and no reading yet. usage.rs `import_files` moves the files in.
    "CREATE TABLE account_usage (account TEXT PRIMARY KEY, five_pct REAL, five_resets INTEGER, week_pct REAL,
        week_resets INTEGER, read_at INTEGER NOT NULL, hit_until INTEGER);",
    // The body size in bytes of each Messages request the proxy relays (db/prompt_sizes.rs), as it came in and as
    // it was sent on after trimming. The proxy cannot tell which project a request is for, so there is none.
    "CREATE TABLE prompt_sizes (at TEXT NOT NULL, bytes_in INTEGER NOT NULL, bytes_out INTEGER NOT NULL);",
    // Whether the item's project was in Production when the item was added (db/queue_add.rs `PRODUCTION_NOW`): its pull
    // request shows the Code quality menu only when it was not. Items added before stay NULL, made outside Production.
    // And each press of a step of a pull request's Code quality menu (db/quality.rs), in the folder `gh` reads it in.
    "ALTER TABLE queue_items ADD COLUMN production INTEGER;
    CREATE TABLE code_quality_presses (folder TEXT NOT NULL, number INTEGER NOT NULL, step TEXT NOT NULL, pressed_at TEXT NOT NULL);",
    // The pull requests merged into each GitHub repository of a project (db/merged_prs.rs), which merged_sync.rs
    // copies from GitHub so the global metrics need not ask it: `repo` is `owner/name` in lower case, `merged_at` UTC,
    // `lines` added plus deleted. `merged_pr_syncs` holds, per repository, the last UTC day a sync read up to, and the
    // error of the last sync, which is NULL once one succeeds.
    "CREATE TABLE merged_prs (url TEXT PRIMARY KEY, repo TEXT NOT NULL, merged_at TEXT NOT NULL, lines INTEGER NOT NULL);
    CREATE INDEX merged_prs_repo ON merged_prs (repo);
    CREATE TABLE merged_pr_syncs (repo TEXT PRIMARY KEY, synced_day TEXT, error TEXT);",
    // Whether a server is for the user to look at (`harness server --user-facing`), listed on the project's row, or
    // the agent's own for its tests and builds, hidden and stopped when the agent ends; and the queue item whose agent
    // started it. Servers started before were all for the user, with no item recorded.
    "ALTER TABLE servers ADD COLUMN user_facing INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE servers ADD COLUMN item_id INTEGER;",
    // The branch of the working tree each server was started from (servers.rs `branch_of`), which titles it in the
    // project's server list. NULL for servers started before, or from a folder in no git working tree.
    "ALTER TABLE servers ADD COLUMN branch TEXT;",
    // Slack threads that mention the user (src-tauri/src/slack/poll.rs), each shown in its own tab beside the chats and
    // never to guests: the conversation and the thread's first message, keyed so a thread has one tab; where replies
    // go (`thread` or `channel`); its projects, which the Slack Triager picks; and its messages, by Slack ts. `triaged`
    // is 0 while the triager runs; `unread` counts messages since the tab was last read; an ended thread opens again
    // when a later message mentions the user.
    "CREATE TABLE slack_threads (id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL, channel_name TEXT NOT NULL,
        thread_ts TEXT NOT NULL, reply_to TEXT NOT NULL, in_thread INTEGER NOT NULL, direct INTEGER NOT NULL, permalink TEXT NOT NULL,
        created_at TEXT NOT NULL, ended_at TEXT, triaged INTEGER NOT NULL DEFAULT 0, triage_error TEXT,
        unread INTEGER NOT NULL DEFAULT 0, UNIQUE (channel, thread_ts));
    CREATE TABLE slack_thread_projects (thread_id INTEGER NOT NULL, project TEXT NOT NULL, PRIMARY KEY (thread_id, project));
    CREATE TABLE slack_messages (thread_id INTEGER NOT NULL, ts TEXT NOT NULL, user TEXT NOT NULL, name TEXT NOT NULL,
        text TEXT NOT NULL, mention INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (thread_id, ts));",
    // A Slack thread's Claude (src-tauri/src/slack/agent.rs): the conversation the user brought in, and the ts of the
    // newest message it has been given, under which the tab draws the unseen line. Both NULL until Claude is brought in.
    "ALTER TABLE slack_threads ADD COLUMN agent_item INTEGER;
    ALTER TABLE slack_threads ADD COLUMN seen_ts TEXT;",
    // Whether the Slack triager found the projects from the message that mentions the user alone, so Bring in Claude
    // gives Claude only that message (src-tauri/src/slack/triage.rs). 0 for threads triaged before.
    "ALTER TABLE slack_threads ADD COLUMN mention_only INTEGER NOT NULL DEFAULT 0;",
    // The images attached to each Slack message (db/slack_messages.rs `SlackFile`), as a JSON array. Messages saved
    // before keep none.
    "ALTER TABLE slack_messages ADD COLUMN files TEXT NOT NULL DEFAULT '[]';",
    // A project kept out of every list the user picks a project from (db/projects.rs `visible_projects`): the one
    // Slack project every Slack thread's Claude starts in (`slack_project`). 0 for every project made before.
    "ALTER TABLE projects ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;",
    // A direct or group message's tab shows its whole conversation, so its replies go there (db/slack.rs
    // `fixed_reply_to`); the triager had sent some into a thread under the tab's first message, where nobody saw them.
    // An open tab of a direct message that already has an older open one keeps its thread, as it does not follow the
    // conversation (src-tauri/src/slack/poll.rs `follows_conversation`).
    "UPDATE slack_threads SET reply_to = 'channel' WHERE direct = 1 AND NOT (ended_at IS NULL AND EXISTS
        (SELECT 1 FROM slack_threads o WHERE o.channel = slack_threads.channel AND o.direct = 1 AND o.ended_at IS NULL AND o.id < slack_threads.id));",
];
