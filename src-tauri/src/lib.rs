use crate::sync::MutexExt;
mod commands;
mod configuration;
#[cfg(windows)]
mod elevated_save;
mod error;
mod external_drop;
mod file_clipboard;
mod file_creation;
mod file_delete;
mod file_moves;
mod files;
#[cfg(windows)]
mod folder_picker;
mod formatter_trust;
mod git;
mod http_preview;
#[cfg(windows)]
mod instance;
mod launch;
mod logging;
mod lsp;
mod media;
mod notepad;
mod packages;
mod quick_files;
mod recovery;
mod replacement;
mod resource_usage;
mod search;
mod startup;
mod state;
mod sync;
mod telemetry;
mod terminal;
mod tools;
mod transactions;
mod updates;
#[cfg(windows)]
mod window_icon;
mod window_session;
mod workspace;

use tauri::{Emitter, Manager};

fn create_main_window(
    app: &tauri::AppHandle,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let window =
        tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?.build()?;
    #[cfg(windows)]
    window_icon::install(&window)?;
    external_drop::install(&window)?;
    let _ = window.set_focus();
    Ok(())
}

fn create_startup_window(
    app: &tauri::AppHandle,
    state: &state::AppState,
    label: &str,
) -> std::result::Result<(), String> {
    if label == "main" {
        create_main_window(app).map_err(|error| error.to_string())
    } else {
        commands::create_editor_window(app, state, label).map_err(|error| error.message)
    }
}

fn data_directory(
    app: &tauri::AppHandle,
) -> std::result::Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let portable = std::env::current_exe()?.parent().unwrap().join("data");
    Ok(if portable.is_dir() {
        portable
    } else {
        profile_data_directory(app.path().app_data_dir()?, cfg!(debug_assertions))
    })
}

fn profile_data_directory(directory: std::path::PathBuf, development: bool) -> std::path::PathBuf {
    // The instance lock follows this directory, so development and installed
    // builds can run together without writing each other's settings/sessions.
    if development {
        directory.join("dev")
    } else {
        directory
    }
}

#[cfg(test)]
mod data_directory_tests {
    #[test]
    fn development_and_release_use_separate_data_directories() {
        let directory = std::path::PathBuf::from("user-data");
        assert_eq!(
            super::profile_data_directory(directory.clone(), false),
            directory
        );
        assert_eq!(
            super::profile_data_directory(directory.clone(), true),
            directory.join("dev")
        );
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    if let Some(code) = elevated_save::run_helper() {
        std::process::exit(code);
    }
    #[cfg(not(windows))]
    let initial_request = match litecode_cli::args::parse_args(
        std::env::args_os().skip(1),
        litecode_cli::args::WindowMode::Auto,
    ) {
        Ok(litecode_cli::args::Action::Help) => {
            print!("{}", litecode_cli::help_text());
            std::process::exit(0);
        }
        Ok(litecode_cli::args::Action::Version) => {
            println!("{}", litecode_cli::VERSION);
            std::process::exit(0);
        }
        Ok(litecode_cli::args::Action::Launch(request)) => {
            request.has_explicit_targets().then_some(request)
        }
        Err(error) => {
            eprintln!("litecode: {error}");
            std::process::exit(1);
        }
    };
    let _telemetry = telemetry::init();
    logging::install_panic_hook();
    startup::mark("process-started", std::time::Instant::now());
    let builder = media::register(tauri::Builder::default())
        .plugin(tauri_plugin_log::Builder::new().skip_logger().build());
    #[cfg(windows)]
    let builder = builder.plugin(instance::init());
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            app.manage(resource_usage::ResourceMonitor::default());
            let setup_started = std::time::Instant::now();
            startup::mark("setup-started", setup_started);
            app.manage(updates::Updates::new(app.handle()));
            #[cfg(windows)]
            let data_dir = app.state::<instance::Instance>().data_dir.clone();
            #[cfg(not(windows))]
            let data_dir = data_directory(app.handle())?;
            std::fs::create_dir_all(&data_dir)?;
            #[cfg(not(windows))]
            logging::init(app.handle(), &data_dir);
            app.manage(state::AppState {
                data_dir,
                ..Default::default()
            });
            let state = app.state::<state::AppState>();
            if let Some(status) = app.try_state::<logging::LogStatus>()
                && let Some(warning) = &status.0
            {
                state.startup_warnings.lock_recover().push(warning.clone());
            }
            #[cfg(windows)]
            let initial_request = app.state::<instance::Instance>().take_initial_request();
            let launch_args = window_session::current_launch_args();
            let current_version = app.package_info().version.to_string();
            let startup_plan = {
                let mut warnings = state.startup_warnings.lock_recover();
                window_session::load_startup_plan(
                    &state.data_dir,
                    &current_version,
                    &launch_args,
                    initial_request.is_some(),
                    &mut warnings,
                )
            };
            if let Some(request) = initial_request
                && !startup_plan.ignore_initial_request
            {
                // Explicit opens must not restore or overwrite unrelated recovery sessions.
                if let Err(error) = launch::execute(app.handle(), request) {
                    let message = format!("Could not open requested path: {}", error.message);
                    #[cfg(windows)]
                    instance::show_error(&message);
                    #[cfg(not(windows))]
                    eprintln!("litecode: {message}");
                    return Err(std::io::Error::other(message).into());
                }
                state.finish_startup(app.handle());
                startup::mark("setup-completed", setup_started);
                return Ok(());
            }
            let persisted_labels = if startup_plan.windows.is_empty() {
                vec!["main".to_string()]
            } else {
                startup_plan.windows
            };
            let mut extra_labels = state.recovery_windows().unwrap_or_else(|error| {
                logging::warning("recovery_inspection_failed", None, &error.message);
                state.startup_warnings.lock_recover().push(format!(
                    "Could not inspect recovery sessions: {}",
                    error.message
                ));
                vec![]
            });
            match transactions::pending_windows(&state) {
                Ok(pending) => {
                    for (label, root) in pending {
                        if let Some(root) = root
                            .and_then(|p| state::canonical(&p).ok())
                            .filter(|p| p.is_dir())
                        {
                            state
                                .windows
                                .lock_recover()
                                .entry(label.clone())
                                .or_default()
                                .root = Some(root);
                        }
                        extra_labels.push(label);
                    }
                }
                Err(error) => {
                    logging::warning(
                        "replacement_recovery_inspection_failed",
                        None,
                        &error.message,
                    );
                    state.startup_warnings.lock_recover().push(format!(
                        "Could not inspect replacement recovery: {}. Backups were preserved.",
                        error.message
                    ));
                }
            }
            extra_labels.sort();
            extra_labels.dedup();
            // Create extra dirty/pending recovery windows first so the previously
            // focused window (last in `persisted_labels`) is created and focused last.
            let mut labels = Vec::with_capacity(extra_labels.len() + persisted_labels.len());
            let mut seen = std::collections::HashSet::new();
            for label in extra_labels {
                if !persisted_labels.contains(&label) && seen.insert(label.clone()) {
                    labels.push(label);
                }
            }
            for label in persisted_labels {
                if seen.insert(label.clone()) {
                    labels.push(label);
                }
            }
            let mut created = 0usize;
            for label in labels {
                if let Err(error) = create_startup_window(app.handle(), &state, &label) {
                    logging::warning("window_restore_failed", Some(&label), &error);
                    state
                        .startup_warnings
                        .lock_recover()
                        .push(format!("Could not restore {label}: {error}"));
                } else {
                    created += 1;
                }
            }
            if created == 0 {
                create_main_window(app.handle())?;
            }
            state.finish_startup(app.handle());
            startup::mark("setup-completed", setup_started);
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Focused(true)) {
                window
                    .state::<state::AppState>()
                    .mark_window_focused(window.label());
            }
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                window
                    .state::<state::AppState>()
                    .mark_window_closing(window.app_handle(), window.label());
            }
            if matches!(event, tauri::WindowEvent::Destroyed) {
                window
                    .state::<state::AppState>()
                    .remove_window_focus(window.label());
                window
                    .state::<resource_usage::ResourceMonitor>()
                    .close_window(window.label());
                window
                    .state::<updates::Updates>()
                    .window_destroyed(window.label());
                let state = window.state::<state::AppState>();
                state.cancel_git(window.label());
                state.terminals.close_window(window.label());
                state.replacement_plans.close_window(window.label());
                for (key, task) in state.searches.lock_recover().iter() {
                    if key.starts_with(&format!("{}/", window.label())) {
                        task.cancelled
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                // Final synchronous flush must finish before the last window exits.
                // Do not wait for the disk gate on the UI thread: a task holding
                // it may be waiting for this thread to create a window.
                if let Err(error) = state.checkpoint(window.label()) {
                    logging::error(
                        "close_checkpoint_failed",
                        Some(window.label()),
                        &error.code,
                        &error.message,
                    );
                }
                log::logger().flush();
                state.servers.lock_recover().retain(|key, server| {
                    if key.starts_with(&format!("{}/", window.label())) {
                        lsp::kill_tree(server.pid);
                        false
                    } else {
                        true
                    }
                });
                state.windows.lock_recover().remove(window.label());
                state.window_destroyed(window.app_handle(), window.label());
                let snapshot = state.http_previews.close_window(window.label());
                let _ = window.emit("html-preview-changed", snapshot);
                state.terminals.close_window(window.label());
            }
        })
        .invoke_handler(tauri::generate_handler![
            resource_usage::get_app_resource_usage,
            logging::open_logs_directory,
            http_preview::html_preview_start,
            http_preview::html_preview_list,
            http_preview::html_preview_stop,
            updates::get_update_state,
            updates::check_update,
            updates::install_update,
            updates::ack_update_checkpoint,
            commands::bootstrap,
            commands::configuration,
            commands::set_workspace_trust,
            commands::pick_path,
            commands::new_window,
            commands::exit_app,
            commands::cancel_window_close,
            commands::open_workspace,
            commands::workspace_open_info,
            commands::workspace_git_status,
            git::git_repository_info,
            git::git_commit_details,
            git::history::git_commit_history,
            git::history::git_history_authors,
            git::git_read_diff,
            git::blame::git_blame_file,
            git::git_open_source,
            git::git_operate,
            git::git_cancel,
            commands::read_workspace_directory,
            quick_files::quick_file_paths,
            commands::read_document,
            commands::inspect_file,
            commands::save_document,
            commands::sync_documents,
            commands::file_operation,
            file_creation::validate_workspace_creation,
            file_creation::create_workspace_entry,
            file_creation::validate_workspace_rename,
            file_creation::rename_workspace_entry,
            file_moves::plan_file_moves,
            file_moves::move_files,
            file_clipboard::read_file_clipboard,
            file_clipboard::paste_file_clipboard,
            external_drop::authorize_external_drop,
            external_drop::plan_external_copy,
            external_drop::copy_external_item,
            external_drop::release_external_drop,
            commands::reveal_path,
            commands::open_directory,
            commands::settings_path,
            commands::explicit_open,
            search::search_start,
            search::search_ack,
            search::search_cancel,
            lsp::lsp_start,
            lsp::lsp_send,
            lsp::lsp_ack,
            lsp::lsp_stop,
            terminal::terminal_profiles,
            packages::package_snapshot,
            packages::package_registry,
            terminal::terminal_create,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_ack,
            terminal::terminal_close,
            terminal::terminal_has_child_processes,
            terminal::terminal_update_cwd,
            notepad::notepad_load,
            notepad::notepad_read,
            notepad::notepad_create,
            notepad::notepad_save_content,
            notepad::notepad_update_meta,
            notepad::notepad_delete,
            notepad::notepad_set_tabs,
            notepad::notepad_reorder,
            notepad::notepad_set_sort,
            notepad::notepad_import_file,
            notepad::notepad_export_file,
            notepad::notepad_save_image,
            tools::tool_status,
            tools::format_document,
            formatter_trust::trust_formatter,
            tools::install_tools,
            commands::language_document,
            commands::check_language_document,
            replacement::replacement_plan,
            replacement::replacement_plan_begin,
            replacement::replacement_plan_cancel,
            replacement::replacement_plan_release,
            transactions::replace_disk,
            transactions::replay_replacement,
            transactions::finish_replacement,
            transactions::resume_replacement,
            transactions::replacement_recovery,
            transactions::recover_replacement,
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| {
            logging::error("application_failed", None, "tauri", &error.to_string());
            log::logger().flush();
            panic!("error while running tauri application: {error}");
        });
}
