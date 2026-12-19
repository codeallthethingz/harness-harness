#[cfg(windows)]
compile_error!("Harness does not support Windows.");

mod access;
mod attachments;
mod awake;
mod chat;
mod commands;
mod context_map;
mod files;
mod guest;
mod merged_sync;
mod notify;
mod overnight;
mod personas;
mod plugins;
mod push;
mod queue;
mod remote;
mod rules;
mod secrets;
mod setup;
mod shell_path;
mod slack;
mod terminal;
mod tools;
mod update;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) use harness_core::{accounts, agent, db, git, names, prompts, servers, sessions, tmux, usage};
pub(crate) use harness_core::{with_db, Db, HarnessCommand, HARNESS_COMMANDS};

#[cfg(target_os = "macos")]
use commands::files::ignore_unhandled_keys;
use commands::prs::{all_folders};
use commands::settings::{AGENTS_FILE, data_dir, watch_usage};
use tauri::{AppHandle, Manager, RunEvent};
use terminal::Terminals;

fn home(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().home_dir().map_err(|e| e.to_string())
}

/// The folder of Harness's own plugin, which every Claude Code session Harness starts loads (plugins.rs `dir`).
fn plugin_dir(app: &AppHandle) -> PathBuf {
    plugins::dir(app.path().resource_dir().ok().as_deref())
}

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
    // Claude Code running a session's status line or hook, or an agent one of its commands: no window then.
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = harness_core::dispatch(&args[1..]) {
        std::process::exit(code);
    }
    match launch(&args[1..]) {
        Launch::Open => {}
        Launch::Help => return print!("{}", harness_core::help(true)),
        Launch::Unknown => {
            eprint!("{}", harness_core::help(true));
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
            if let Err(e) = harness_core::usage::import_files(&conn, &dir.join("usage")) {
                eprintln!("usage: {e}");
            }
            db::forget_orchestrator_rules(&conn)?;
            awake::apply(awake::enabled(&conn).unwrap_or(true));
            // Best effort: a folder that cannot be made must not stop the app from starting.
            if let (Ok(home), Ok(projects)) = (home(app.handle()), db::list_projects(&conn, true)) {
                for p in projects {
                    let _ = workspace::ensure(&home, &p.id);
                }
            }
            // Best effort: without it a session given a new working tree stops on Claude Code's folder trust dialog.
            if let Err(e) = home(app.handle()).and_then(|h| tmux::trust_worktrees(&h)) {
                eprintln!("Could not mark the working trees folder as trusted: {e}");
            }
            // Best effort: workers then start with the personas last written.
            if let (Ok(dir), Ok(s)) = (data_dir(app.handle()), personas::sync(&conn)) {
                let _ = std::fs::write(dir.join(AGENTS_FILE), personas::agents_json(&s.personas));
            }
            // Best effort too. The conversation about a new default opens in the harness-harness project, else the first.
            let projects = db::visible_projects(&conn, false).unwrap_or_default();
            let talk_in = projects
                .iter()
                .find(|p| p.project_contexts.iter().any(|f| Path::new(&f.path).file_name().is_some_and(|n| n == "harness-harness")))
                .or(projects.first())
                .map(|p| p.id.clone());
            let rules_talk = rules::sync(&conn, &dir, talk_in.is_some()).unwrap_or_else(|e| {
                eprintln!("Could not bring the rules for agents up to date: {e}");
                None
            });
            // A triager does not outlive the app (see queue.rs).
            let _ = db::fail_all_triage(&conn);
            if let Err(e) = update::record_version(&conn, &app.package_info().version.to_string()) {
                eprintln!("Could not record the running version: {e}");
            }
            if let Err(e) = queue::announce_commands(&conn, HARNESS_COMMANDS) {
                eprintln!("Could not tell the running agents about new harness commands: {e}");
            }
            app.manage::<Db>(Mutex::new(conn));
            let handle = app.handle().clone();
            std::thread::spawn(move || queue::retry_failed(&handle));
            // Working trees left from merges while the app was closed; on a thread, as it fetches and asks GitHub.
            // shortcut: its lines go to stderr only, as no notice exists before a window shows; after a merge they join the merge note.
            let folders = all_folders(&app.state::<Db>());
            let sweeper = app.handle().clone();
            std::thread::spawn(move || {
                queue::wire_kache(&sweeper);
                queue::sweep_pools(&sweeper);
                git::sweep(&folders).iter().for_each(|l| eprintln!("{l}"));
            });
            app.manage(Terminals::default());
            app.manage(sessions::ArtifactScans::default());
            app.manage(usage::TokenScans::default());
            app.manage(commands::prs::PendingMerges::default());
            app.manage(remote::Remote::default());
            remote::watch(app.handle().clone());
            let handle = app.handle().clone();
            std::thread::spawn(move || attachments::clean(&handle));
            slack::start_polling(app.handle().clone());
            // Without it the app still runs; `start_assistant` says the tools did not start.
            if let Ok(tools) = tools::start(app.handle()) {
                app.manage(tools);
                chat::watch(app.handle().clone());
            }
            app.manage(update::Updates::default());
            update::start(app.handle().clone());
            queue::watch(app.handle().clone());
            queue::judge_prs(app.handle().clone());
            watch_usage(app.handle().clone());
            overnight::start(app.handle().clone());
            merged_sync::start(app.handle().clone());
            notify::watch(app.handle().clone());
            secrets::start(app.handle().clone());
            if let (Some(project), Some(text)) = (talk_in, rules_talk) {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    if let Err(e) = queue::start_conversation(&handle, &project, &text, &[], None, Some("chat")) {
                        eprintln!("Could not open the conversation about the new rules for agents: {e}");
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::projects::list_projects,
            commands::projects::create_project,
            commands::projects::rename_project,
            commands::projects::reorder_projects,
            commands::projects::archive_project,
            commands::projects::stop_server,
            commands::projects::unarchive_project,
            commands::projects::delete_project,
            commands::projects::set_project_session,
            commands::projects::pick_folder,
            commands::projects::add_project_context,
            commands::projects::remove_project_context,
            commands::projects::repo_suggestions,
            commands::projects::rank_repos,
            commands::projects::folder_options,
            commands::projects::clone_repo,
            commands::terminals::start_assistant,
            commands::projects::start_cloud,
            commands::projects::end_cloud,
            commands::projects::teleport_repo,
            commands::projects::repo_folder,
            commands::projects::checkout_folder,
            commands::projects::folder_repos,
            commands::shared::whoami,
            commands::shared::tailnet_people,
            commands::shared::invite_people,
            commands::shared::remove_invite,
            commands::shared::device_requests,
            commands::shared::decide_device,
            commands::shared::remove_device,
            commands::shared::chat_messages,
            commands::shared::post_chat,
            commands::shared::list_chats,
            commands::shared::new_chat,
            commands::shared::set_chat_context,
            commands::shared::rename_chat,
            commands::shared::start_vote,
            commands::shared::cast_vote,
            commands::shared::send_chat_to_claude,
            commands::shared::end_chat,
            commands::settings::get_settings,
            commands::settings::save_settings,
            commands::settings::get_plugins,
            commands::settings::pending_plugins,
            commands::settings::decide_plugin,
            commands::settings::get_project_settings,
            commands::settings::save_project_settings,
            commands::settings::get_project_state,
            commands::settings::save_project_state,
            commands::settings::get_pr_pins,
            commands::settings::set_pr_pins,
            commands::settings::list_claude_accounts,
            commands::settings::slack_status,
            commands::settings::slack_sign_in,
            commands::settings::slack_cancel_sign_in,
            commands::settings::slack_sign_out,
            commands::settings::set_slack_mentions,
            commands::settings::slack_voice,
            commands::settings::learn_slack_voice,
            commands::settings::set_slack_voice,
            commands::slack::slack_threads,
            commands::slack::slack_thread_messages,
            commands::slack::read_slack_thread,
            commands::slack::end_slack_thread,
            commands::slack::bring_claude_into_slack_thread,
            commands::slack::update_slack_claude,
            commands::slack::slack_image,
            commands::slack::slack_post_reply,
            commands::slack::send_to_slack,
            commands::slack::set_slack_projects,
            commands::settings::list_paused_claude_accounts,
            commands::settings::set_claude_account_paused,
            commands::settings::list_claude_account_thresholds,
            commands::settings::set_claude_account_threshold,
            commands::settings::add_claude_account,
            commands::settings::remove_claude_account,
            commands::settings::set_project_account,
            commands::settings::set_project_automatic,
            commands::settings::set_automatic,
            commands::settings::set_trim_prompts,
            commands::settings::set_project_dependabot_prs,
            commands::settings::set_project_pr_visibility,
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
            commands::quality::code_quality_status,
            commands::prs::saved_pull_request_diff,
            commands::prs::pull_request_file_diff,
            commands::prs::pull_request_tokens,
            commands::prs::pull_request_image,
            commands::prs::pull_request_text,
            commands::prs::pull_request_file_image,
            commands::prs::branch_changes,
            commands::prs::branch_file_diff,
            commands::prs::pull_request_url,
            commands::prs::open_pull_request,
            commands::files::open_url,
            commands::files::open_artifact,
            commands::files::place_artifact,
            commands::prs::merge_pull_request,
            commands::prs::ready_pull_request,
            commands::prs::update_and_merge,
            commands::prs::wait_to_merge,
            commands::prs::cancel_wait_to_merge,
            commands::prs::pending_merge,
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
            commands::files::file_github_url,
            commands::files::add_important_file,
            commands::files::remove_important_file,
            commands::terminals::send_to_pane,
            commands::terminals::interrupt_pane,
            commands::terminals::agent_account_kind,
            commands::files::save_attachment,
            commands::files::read_attachment,
            commands::files::read_claude_image,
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
            commands::queue::queue_full_limits,
            commands::queue::set_queue_working_limit,
            commands::queue::add_queue_item,
            commands::queue::confirm_queue_item,
            commands::queue::retry_queue_item,
            commands::queue::open_clarify,
            commands::queue::answer_clarify,
            commands::queue::edit_queue_text,
            commands::queue::retry_work,
            commands::queue::revise_queue_item,
            commands::queue::edit_queue_brief,
            commands::queue::hold_queue_item,
            commands::queue::move_queue_item_to_project,
            commands::queue::unhold_queue_item,
            commands::queue::start_queue_item_now,
            commands::queue::set_queue_item_overnight,
            commands::queue::delete_queue_item,
            commands::queue::archive_item,
            commands::queue::leave_checks,
            commands::queue::list_archived_queue,
            commands::queue::queue_tool_counts,
            commands::queue::project_metrics,
            commands::queue::metric_items,
            commands::queue::tickets_closed_today,
            commands::queue::global_metrics,
            commands::queue::add_finishing_item,
            commands::queue::queue_brief,
            commands::queue::queue_history,
            commands::queue::rename_queue_item,
            commands::queue::add_queue_note,
            commands::queue::queue_image,
            commands::queue::move_queue_item,
            commands::queue::set_queue_item_paused,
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
