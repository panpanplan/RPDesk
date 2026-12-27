mod rtc;
mod signaling;
mod permissions;
mod instance;
mod settings;
mod autostart;
mod fixed_access;
mod audit;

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
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_identity, get_code, get_state, account_action, refresh_code, viewer_request, viewer_signal, viewer_candidate, ice_servers, disconnect,
            permissions::permission_status, permissions::open_permission_settings,
            settings::get_server_url, settings::save_server_url,
            settings::get_clipboard_receive, settings::save_clipboard_receive, read_clipboard_text,
            write_clipboard_text, read_optional_clipboard_text, settings::get_clipboard_share, settings::save_clipboard_share,
            settings::get_remote_display_switch, settings::save_remote_display_switch,
            settings::get_file_receive, settings::save_file_receive,
            settings::get_displays, settings::save_display,
            get_fixed_access, set_fixed_access, copy_fixed_secret,
            get_access_log, rotate_fixed_access,
            autostart::get_autostart, autostart::set_autostart
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
