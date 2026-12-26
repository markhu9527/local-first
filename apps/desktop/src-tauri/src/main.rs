#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod discovery;
mod page_events;
mod transfer;
#[cfg(windows)]
mod windows_titlebar;

#[tauri::command]
fn core_version() -> &'static str {
    local_first_core::version()
}

fn main() {
    let mut context = tauri::generate_context!();
    #[cfg(windows)]
    let titlebar = windows_titlebar::Titlebar::from_env();
    #[cfg(windows)]
    if titlebar.enabled() {
        let window = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|window| window.label == "main")
            .expect("未找到主窗口配置");
        window.decorations = true;
        // 先移除标准标题栏，再显示窗口。DWM 按钮边界只能在显示后测量。
        window.visible = false;
    }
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
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            #[cfg(windows)]
            titlebar.setup(app);
            discovery::setup(app)
        })
        .manage(transfer::drag::DragState::default())
        .on_window_event(transfer::drag::on_window_event)
        .invoke_handler(tauri::generate_handler![
            core_version,
            #[cfg(windows)]
            windows_titlebar::titlebar_layout,
            discovery::discovery_snapshot,
            discovery::discovery_retry,
            transfer::transfer_snapshot,
            transfer::transfer_pick_and_send,
            transfer::transfer_send_text,
            transfer::transfer_read_clipboard,
            transfer::transfer_send_clipboard,
            transfer::transfer_copy_text,
            transfer::transfer_accept_text,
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
