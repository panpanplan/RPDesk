mod rtc;
mod signaling;
mod permissions;
mod instance;
mod settings;
mod autostart;
mod fixed_access;
mod audit;
mod local_files;

use std::sync::Arc;
use rtc::Manager;
use tauri::State;
use tauri::Manager as _;
use tokio::sync::mpsc;

#[tauri::command]
fn get_identity(manager: State<Arc<Manager>>) -> Option<String> {
    manager.my_id()
}

#[tauri::command]
fn get_code(manager: State<Arc<Manager>>) -> String {
    manager.code()
}

#[tauri::command]
fn get_state(manager: State<Arc<Manager>>) -> String {
    manager.state()
}

#[tauri::command]
async fn account_action(
    action: rd_protocol::signaling::AccountAction,
    manager: State<'_, Arc<Manager>>,
) -> Result<rd_protocol::signaling::AccountData, String> {
    manager.account_action(action).await
}

#[tauri::command]
fn refresh_code(app: tauri::AppHandle, manager: State<Arc<Manager>>) -> String {
    manager.refresh_code(&app)
}

#[tauri::command]
fn viewer_request(target: String, code: String, manager: State<Arc<Manager>>) {
    manager.viewer_request(target, code);
}

#[tauri::command]
fn viewer_signal(session: String, sdp: String, manager: State<Arc<Manager>>) {
    manager.viewer_signal(session, sdp);
}

#[tauri::command]
fn viewer_candidate(session: String, candidate: String, manager: State<Arc<Manager>>) {
    manager.viewer_candidate(session, candidate);
}

#[tauri::command]
fn ice_servers(manager: State<Arc<Manager>>) -> serde_json::Value {
    manager.ice_servers_json()
}

#[tauri::command]
fn disconnect(session: String, manager: State<Arc<Manager>>) {
    manager.disconnect(&session);
}

/// 创建（或聚焦已有的）独立远程会话窗口；连接参数暂存于 Manager，由会话页自行取走。
#[tauri::command]
fn open_session_window(
    app: tauri::AppHandle,
    manager: State<Arc<Manager>>,
    target: String,
    code: String,
) -> Result<(), String> {
    use tauri::WebviewUrl;
    use tauri::webview::WebviewWindowBuilder;
    if let Some(window) = app.get_webview_window("session") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Err("会话窗口已打开".into());
    }
    manager.prepare_session_launch(target, code);
    WebviewWindowBuilder::new(&app, "session", WebviewUrl::App("session.html".into()))
        .title("RPDesk 远程会话")
        .inner_size(1180.0, 760.0)
        .min_inner_size(900.0, 600.0)
        .resizable(true)
        .build()
        .map_err(|e| format!("创建会话窗口失败: {e}"))?;
    Ok(())
}

/// 会话窗口启动时拉取一次性连接参数。
#[tauri::command]
fn take_session_launch(manager: State<Arc<Manager>>) -> Option<rtc::SessionLaunch> {
    manager.take_session_launch()
}

/// 会话窗口内点击断开：先断开观看会话，再关闭窗口（关闭事件会幂等再清理一次）。
#[tauri::command]
fn close_session_window(app: tauri::AppHandle, manager: State<Arc<Manager>>) {
    manager.session_window_closing();
    if let Some(window) = app.get_webview_window("session") {
        let _ = window.close();
    }
}

#[tauri::command]
fn read_clipboard_text() -> Result<String, String> {
    rd_core::clipboard::read_text()
}

#[tauri::command]
fn write_clipboard_text(text: String) -> Result<(), String> {
    rd_core::clipboard::write_text(text)
}

#[tauri::command]
fn read_optional_clipboard_text() -> Result<Option<String>, String> {
    rd_core::clipboard::read_optional_text()
}

#[tauri::command]
fn get_fixed_access(manager: State<Arc<Manager>>) -> (bool, bool) { manager.fixed_access_status() }

#[tauri::command]
fn set_fixed_access(app: tauri::AppHandle, manager: State<Arc<Manager>>, enabled: bool) -> Result<(), String> {
    use tauri::Emitter;
    manager.set_fixed_access(enabled)?;
    let _ = app.emit("host://code", serde_json::json!({ "code": manager.code() }));
    Ok(())
}

#[tauri::command]
fn copy_fixed_secret(manager: State<Arc<Manager>>) -> Result<(), String> {
    let secret = manager.fixed_access().ok_or("固定密码未启用")?;
    rd_core::clipboard::write_text(secret)
}

#[tauri::command]
fn get_access_log(app: tauri::AppHandle) -> Result<Vec<audit::Entry>, String> {
    audit::recent(&settings::data_dir(&app)?.join("access.jsonl"))
}

#[tauri::command]
fn rotate_fixed_access(manager: State<Arc<Manager>>) -> Result<(), String> {
    manager.rotate_fixed_access()
}

pub fn run() {
    // Select the TLS provider before any WebSocket connection is created.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let manager = Arc::new(Manager::new(out_tx));
    let manager2 = manager.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::Builder::new().app_name("RPDesk").build())
        .manage(manager)
        .manage(local_files::LocalFileState::new())
        .setup(move |app| {
            if !instance::acquire(app)? {
                app.handle().exit(0);
                return Ok(());
            }
            let data_dir = settings::data_dir(app.handle()).map_err(std::io::Error::other)?;
            manager2.load_fixed_access(&data_dir);
            let show = tauri::menu::MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let quit = tauri::menu::MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = tauri::menu::Menu::with_items(app, &[&show, &quit])?;
            let mut tray = tauri::tray::TrayIconBuilder::new().menu(&menu).on_menu_event(|app, event| {
                match event.id.as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                }
            });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            let handle = app.handle().clone();
            let url = settings::server_url(app.handle());
            tauri::async_runtime::spawn(async move {
                signaling::run(handle, manager2, url, out_rx).await;
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            match window.label() {
                "main" => {
                    // 主窗口关闭仅隐藏到托盘，保持信令与被控会话存活。
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                "session" => {
                    // 会话窗口原生关闭：通知 Rust 断开观看会话并清理暂存参数（幂等）。
                    if let tauri::WindowEvent::CloseRequested { .. } = event {
                        window.state::<Arc<Manager>>().session_window_closing();
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_identity, get_code, get_state, account_action, refresh_code, viewer_request, viewer_signal, viewer_candidate, ice_servers, disconnect,
            open_session_window, take_session_launch, close_session_window,
            permissions::permission_status, permissions::open_permission_settings,
            settings::get_server_url, settings::save_server_url,
            settings::get_clipboard_receive, settings::save_clipboard_receive, read_clipboard_text,
            write_clipboard_text, read_optional_clipboard_text, settings::get_clipboard_share, settings::save_clipboard_share,
            settings::get_remote_display_switch, settings::save_remote_display_switch,
            settings::get_same_account_free, settings::save_same_account_free,
            settings::get_file_receive, settings::save_file_receive,
            local_files::local_list_dir, local_files::local_mkdir, local_files::local_reveal,
            local_files::local_hash_file, local_files::local_open_read, local_files::local_read_chunk,
            local_files::local_close_read, local_files::local_open_write, local_files::local_write_chunk,
            local_files::local_finish_write, local_files::local_cancel_write,
            settings::get_displays, settings::save_display,
            get_fixed_access, set_fixed_access, copy_fixed_secret,
            get_access_log, rotate_fixed_access,
            autostart::get_autostart, autostart::set_autostart
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
