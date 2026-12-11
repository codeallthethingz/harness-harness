#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod accounts;
mod agent;
mod attachments;
mod commands;
mod db;
mod files;
mod git;
mod notify;
mod personas;
mod prompts;
mod push;
mod queue;
mod remote;
mod secrets;
mod sessions;
mod setup;
mod shell_path;
mod terminal;
mod tmux;
mod tools;
mod update;
mod usage;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(target_os = "macos")]
use commands::files::ignore_unhandled_keys;
use commands::prs::{all_folders};
use commands::queue::{item_tick, queue_add, queue_cleanup, worktree_cli};
use commands::settings::{AGENTS_FILE, data_dir, watch_usage};
use rusqlite::Connection;
use tauri::{AppHandle, Manager, RunEvent};
use terminal::Terminals;

pub(crate) type Db = Mutex<Connection>;

pub(crate) fn with_db<T>(db: &Db, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    f(&*db.lock().map_err(|e| e.to_string())?)
}

fn home(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().home_dir().map_err(|e| e.to_string())
}

const USAGE: &str = "\
Usage: harness [command]

With no command, opens the Harness app. Commands:
  secret request <name> \"<why it is needed>\"   Ask the user for a secret; prints the path of a file that holds it.
  secret done <path>                           Delete that file.
  queue add <file>                             Propose the file's text as a queue item of this conversation's project.
  queue cleanup <file>                         Add the file's text to this project's queue as a chore.
  item tick <number> \"<box text>\"             Tick the one box in queue item <number>'s brief whose text matches.
  worktree <branch>                            Take a working tree of this repository with the branch checked out; prints its path.
  -h, --help                                   Show this text.
";

#[derive(Debug, PartialEq)]
enum Launch {
    Open,
    Help,
    Unknown,
}

/// What to do with arguments no command took: open the window only for none, or for those macOS adds (`-psn_…`).
/// Tauri's "Restart to update" passes on the arguments this process had, which already got here.
fn launch(args: &[String]) -> Launch {
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => Launch::Help,
        _ if args.iter().all(|a| a.starts_with("-psn_")) => Launch::Open,
        _ => Launch::Unknown,
    }
}

fn main() {
    // Claude Code runs this binary as a session's status line and hook (see usage.rs): no window then.
    let args: Vec<String> = std::env::args().collect();
    if let [_, what, dir] = args.as_slice() {
        if what == "statusline" || what == "limit-hit" {
            std::process::exit(usage::run(what, Path::new(dir)));
        }
    }
    // An agent asking for a secret (see secrets.rs): no window then.
    if args.get(1).is_some_and(|a| a == "secret") {
        std::process::exit(secrets::run(&args[2..]));
    }
    // A conversation proposing a queue item (queue.rs `conversation_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "queue") && args.get(2).is_some_and(|a| a == "add" || a == "cleanup") {
        match if args[2] == "add" { queue_add(&args[3..]) } else { queue_cleanup(&args[3..]) } {
            Ok(id) => println!("{id}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    // A queue worker ticking a box of its item's brief (queue.rs `worker_tick_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "item") && args.get(2).is_some_and(|a| a == "tick") {
        if let Err(e) = item_tick(&args[3..]) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    // A conversation taking a working tree (queue.rs `conversation_rules`): no window then.
    if args.get(1).is_some_and(|a| a == "worktree") {
        match worktree_cli(&args[2..]) {
            Ok(path) => println!("{path}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    match launch(&args[1..]) {
        Launch::Open => {}
        Launch::Help => return print!("{USAGE}"),
        Launch::Unknown => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
    // First, while this is the only thread: it sets PATH, which other threads may be reading.
    shell_path::fix();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            ignore_unhandled_keys();
            let dir = data_dir(app.handle())?;
            std::fs::create_dir_all(&dir)?;
            agent::init(&dir);
            agent::watch();
            let conn = db::open(dir.join("harness.db"))?;
            db::forget_orchestrator_rules(&conn)?;
            // Best effort: a folder that cannot be made must not stop the app from starting.
            if let (Ok(home), Ok(projects)) = (home(app.handle()), db::list_projects(&conn, true)) {
                for p in projects {
                    let _ = workspace::ensure(&home, &p.id);
                }
            }
            let _ = setup::install_skill();
            // Best effort: without it a session given a new working tree stops on Claude Code's folder trust dialog.
            if let Err(e) = home(app.handle()).and_then(|h| tmux::trust_worktrees(&h)) {
                eprintln!("Could not mark the working trees folder as trusted: {e}");
            }
            // Best effort, like the skill: workers then start with the personas last written.
            if let (Ok(dir), Ok(s)) = (data_dir(app.handle()), personas::sync(&conn)) {
                let _ = std::fs::write(dir.join(AGENTS_FILE), personas::agents_json(&s.personas));
            }
            // A triager does not outlive the app (see queue.rs).
            let _ = db::fail_all_triage(&conn);
            app.manage::<Db>(Mutex::new(conn));
            let handle = app.handle().clone();
            std::thread::spawn(move || queue::retry_failed(&handle));
            // Working trees left from merges while the app was closed; on a thread, as it fetches and asks GitHub.
            // shortcut: its lines go to stderr only, as no notice exists before a window shows; after a merge they join the merge note.
            let folders = all_folders(&app.state::<Db>());
            let items = with_db(&app.state::<Db>(), db::all_queue_items).unwrap_or_default();
            let home_dir = home(app.handle());
            std::thread::spawn(move || {
                if let Ok(h) = home_dir {
                    queue::rename_old_slots(&h, &folders, &items);
                }
                git::sweep(&folders).iter().for_each(|l| eprintln!("{l}"));
            });
            app.manage(Terminals::default());
            app.manage(sessions::ArtifactScans::default());
            app.manage(usage::TokenScans::default());
            app.manage(remote::Remote::default());
            remote::watch(app.handle().clone());
            let handle = app.handle().clone();
            std::thread::spawn(move || attachments::clean(&handle));
            // Without it the app still runs; `start_assistant` says the tools did not start.
            if let Ok(tools) = tools::start(app.handle()) {
                app.manage(tools);
            }
            app.manage(update::Updates::default());
            update::start(app.handle().clone());
            queue::watch(app.handle().clone());
            queue::judge_prs(app.handle().clone());
            watch_usage(app.handle().clone());
            notify::watch(app.handle().clone());
            secrets::start(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::projects::list_projects,
            commands::projects::create_project,
            commands::projects::rename_project,
            commands::projects::reorder_projects,
            commands::projects::archive_project,
            commands::projects::unarchive_project,
            commands::projects::delete_project,
            commands::projects::set_project_session,
            commands::projects::pick_folder,
            commands::projects::add_folder,
            commands::projects::remove_folder,
            commands::projects::repo_suggestions,
            commands::projects::folder_options,
            commands::projects::clone_repo,
            commands::terminals::start_assistant,
            commands::projects::start_cloud,
            commands::projects::end_cloud,
            commands::projects::teleport_repo,
            commands::projects::repo_folder,
            commands::projects::checkout_folder,
            commands::projects::folder_repos,
            commands::settings::get_settings,
            commands::settings::save_settings,
            commands::settings::get_project_settings,
            commands::settings::save_project_settings,
            commands::settings::get_project_state,
            commands::settings::save_project_state,
            commands::settings::list_claude_accounts,
            commands::settings::list_paused_claude_accounts,
            commands::settings::set_claude_account_paused,
            commands::settings::add_claude_account,
            commands::settings::remove_claude_account,
            commands::settings::set_project_account,
            commands::settings::set_project_automatic,
            commands::settings::set_automatic,
            commands::projects::set_project_production,
            commands::settings::get_collapsed_groups,
            commands::settings::save_collapsed_groups,
            commands::settings::get_seen,
            commands::settings::save_seen,
            commands::settings::remote_access,
            commands::settings::set_remote_access,
            commands::settings::new_remote_token,
            commands::settings::push_status,
            commands::settings::push_subscribe,
            commands::settings::push_unsubscribe,
            commands::settings::push_phones,
            commands::settings::remove_push_phone,
            commands::settings::mac_in_use,
            commands::settings::app_version,
            commands::settings::update_status,
            commands::settings::health,
            commands::settings::account_usage,
            commands::settings::release_history,
            commands::settings::restart_to_update,
            commands::settings::restart_app,
            commands::terminals::tmux_sessions,
            commands::terminals::list_remote_sessions,
            commands::terminals::transcript_log,
            commands::terminals::raw_prompt,
            commands::terminals::assistant_state,
            commands::terminals::session_artifacts,
            commands::prs::git_repo,
            commands::prs::origin_url,
            commands::prs::pull_requests,
            commands::prs::pr_verdicts,
            commands::prs::swept_pull_requests,
            commands::prs::commented_pull_requests,
            commands::prs::pull_request_diff,
            commands::prs::saved_pull_request_diff,
            commands::prs::pull_request_tokens,
            commands::prs::pull_request_image,
            commands::prs::pull_request_url,
            commands::prs::open_pull_request,
            commands::files::open_url,
            commands::files::open_artifact,
            commands::files::place_artifact,
            commands::prs::merge_pull_request,
            commands::prs::ready_pull_request,
            commands::prs::update_and_merge,
            commands::prs::update_pull_request_branch,
            commands::prs::enable_auto_merge,
            commands::prs::disable_auto_merge,
            commands::prs::clean_up_merged,
            commands::prs::approve_pull_request,
            commands::prs::add_reviewer_and_approve,
            commands::files::markdown_files,
            commands::files::read_markdown,
            commands::files::browse_files,
            commands::files::read_file,
            commands::files::add_important_file,
            commands::files::remove_important_file,
            commands::terminals::send_to_pane,
            commands::terminals::interrupt_pane,
            commands::files::save_attachment,
            commands::files::read_attachment,
            commands::terminals::pane_prompting,
            commands::terminals::pane_dialog,
            commands::terminals::answer_question,
            commands::terminals::end_agent,
            commands::terminals::open_in_terminal,
            commands::terminals::back_to_json,
            commands::terminals::show_pane,
            commands::terminals::open_terminal,
            commands::terminals::write_terminal,
            commands::terminals::resize_terminal,
            commands::terminals::close_terminal,
            commands::terminals::setup_check,
            commands::terminals::open_setup_terminal,
            commands::terminals::open_gh_login,
            commands::terminals::end_setup,
            commands::terminals::secret_requests,
            commands::terminals::save_secret,
            commands::terminals::cancel_secret,
            commands::queue::list_queue,
            commands::queue::list_all_queue,
            commands::queue::start_conversation,
            commands::queue::queue_ahead,
            commands::queue::queue_paused,
            commands::queue::set_queue_paused,
            commands::queue::queue_working_limit,
            commands::queue::set_queue_working_limit,
            commands::queue::add_queue_item,
            commands::queue::confirm_queue_item,
            commands::queue::retry_queue_item,
            commands::queue::retry_work,
            commands::queue::revise_queue_item,
            commands::queue::hold_queue_item,
            commands::queue::move_queue_item_to_project,
            commands::queue::unhold_queue_item,
            commands::queue::start_queue_item_now,
            commands::queue::set_queue_item_overnight,
            commands::queue::delete_queue_item,
            commands::queue::list_archived_queue,
            commands::queue::queue_tool_counts,
            commands::queue::project_metrics,
            commands::queue::metric_items,
            commands::queue::add_finishing_item,
            commands::queue::queue_brief,
            commands::queue::queue_image,
            commands::queue::move_queue_item,
            commands::queue::select_queue_item,
            commands::queue::start_queue_item,
            commands::queue::set_queue_item
        ])
        .build(tauri::generate_context!())
        .expect("error while running Harness")
        .run(|app, event| {
            // Detach every tmux client; the tmux sessions themselves keep running. Also on Restart to update and Restart.
            if let RunEvent::Exit = event {
                update::hold();
                app.state::<Terminals>().close_all();
                remote::stop(app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launcher_arguments_open_the_window() {
        let launch = |a: &[&str]| launch(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(launch(&[]), Launch::Open);
        assert_eq!(launch(&["-psn_0_123"]), Launch::Open);
        assert_eq!(launch(&["--help"]), Launch::Help);
        assert_eq!(launch(&["-h"]), Launch::Help);
        for a in [&["queue"][..], &["queue", "list"], &["bogus"], &["statusline"]] {
            assert_eq!(launch(a), Launch::Unknown);
        }
    }
}
