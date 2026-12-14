// 9-zip - Archive Manager for Windows and Linux
// Copyright (C) 2026 Prof. Dattaraj S. Vidyasagar & Prof. Yash D. Vidyasagar
// Licensed under the GNU General Public License v3.0 (GPL-3.0-only).
mod commands;
mod engine;
mod error;
#[cfg(windows)]
mod explorer_handoff;
mod models;
mod task_manager;
#[cfg(windows)]
mod webview2_check;

#[cfg(windows)]
pub use webview2_check::{explain_missing_webview2, webview2_available};

use task_manager::TaskManager;

#[cfg(test)]
mod engine_tests;

/// For the installer: adds (`true`) or removes (`false`) the Explorer menu,
/// for every user of the PC when `all_users` is set (per-machine install).
/// Returns the process exit code. Never touches a Store (MSIX) install,
/// whose menu is declared by its package.
#[cfg(windows)]
pub fn register_shell(add: bool, all_users: bool) -> i32 {
    if engine::packaging::is_packaged() {
        return 0;
    }
    use engine::context_menu::Scope;
    let scope = if all_users {
        Scope::AllUsers
    } else {
        Scope::CurrentUser
    };
    let result = if add {
        engine::context_menu::register_shell_context_menu(scope)
    } else {
        engine::context_menu::unregister_shell_context_menu(scope)
    };
    if result.is_ok() { 0 } else { 1 }
}

/// For an Explorer command on several selected items: the first 9-zip
/// collects the other items and does them all at once. Returns false when
/// this process handed its item over and must exit.
#[cfg(windows)]
pub fn gather_explorer_selection() -> bool {
    match explorer_handoff::gather(std::env::args().skip(1).collect()) {
        explorer_handoff::Launch::Run(args) => {
            commands::set_launch_args(args);
            true
        }
        explorer_handoff::Launch::HandedOver => false,
    }
}

/// On Linux the packages (.deb, .rpm, Flatpak, Snap) declare the file
/// types themselves, so there is nothing to register.
#[cfg(not(windows))]
pub fn register_shell(_add: bool, _all_users: bool) -> i32 {
    0
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Files opened from inside archives last session are no longer needed.
    std::thread::spawn(|| {
        let _ = std::fs::remove_dir_all(commands::open_temp_root());
    });
    let task_manager = TaskManager::new();

    tauri::Builder::default()
        .manage(task_manager)
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_drives,
            commands::list_directory,
            commands::list_archive,
            commands::compress_files,
            commands::extract_archive_files,
            commands::calculate_hashes,
            commands::run_benchmark,
            commands::cancel_task,
            commands::delete_to_recycle_bin,
            commands::get_app_version,
            commands::get_nine_z_manifest,
            commands::test_archive,
            commands::get_launch_action,
            commands::register_shell_menu,
            commands::unregister_shell_menu,
            commands::is_packaged,
            commands::get_engine_info,
            commands::detect_archive,
            commands::modify_archive,
            commands::show_in_folder,
            commands::open_path,
            commands::rename_item,
            commands::path_exists,
            commands::archive_properties,
            commands::show_properties,
            commands::transfer_items,
            commands::get_known_folders,
            commands::get_start_folder,
            commands::get_favorites,
            commands::set_favorites,
            commands::get_settings,
            commands::set_settings,
            commands::open_archive_entry,
            commands::extract_for_drag,
            commands::start_drag_out,
        ])
        .run(tauri::generate_context!())
        .expect("error while running 9-zip");
}
