#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod discovery;
mod page_events;
mod transfer;

#[tauri::command]
fn core_version() -> &'static str {
    local_first_core::version()
}

fn main() {
    let mut context = tauri::generate_context!();
    if cfg!(target_os = "macos") {
        let window = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|window| window.label == "main")
            .expect("未找到主窗口配置");
        window.decorations = true;
        window.title_bar_style = tauri::TitleBarStyle::Overlay;
        window.hidden_title = true;
        // 按钮中心与前端 40px 高的标题栏中线对齐，y 是 Tauri 的标题栏偏移量。
        window.traffic_light_position =
            Some(tauri::utils::config::LogicalPosition { x: 14.0, y: 22.0 });
    }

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
        .build(context)
        .expect("无法启动 Local First")
        .run(discovery::on_run_event);
}
