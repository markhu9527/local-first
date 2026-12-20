#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod discovery;
mod page_events;
mod transfer;

#[tauri::command]
fn core_version() -> &'static str {
    local_first_core::version()
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(discovery::setup)
        .manage(transfer::drag::DragState::default())
        .on_window_event(transfer::drag::on_window_event)
        .invoke_handler(tauri::generate_handler![
            core_version,
            discovery::discovery_snapshot,
            discovery::discovery_retry,
            transfer::transfer_snapshot,
            transfer::transfer_pick_and_send,
            transfer::transfer_respond,
            transfer::transfer_retry,
            transfer::drag::transfer_send_drop,
            transfer::transfer_cancel,
            transfer::transfer_reveal,
            transfer::transfer_dismiss
        ])
        .build(tauri::generate_context!())
        .expect("无法启动 Local First")
        .run(discovery::on_run_event);
}
