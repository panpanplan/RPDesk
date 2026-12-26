mod rtc;
mod signaling;
mod permissions;
mod instance;
mod settings;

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

pub fn run() {
    // Select the TLS provider before any WebSocket connection is created.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let manager = Arc::new(Manager::new(out_tx));
    let manager2 = manager.clone();
    tauri::Builder::default()
        .manage(manager)
        .setup(move |app| {
            if !instance::acquire(app)? {
                app.handle().exit(0);
                return Ok(());
            }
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
            get_identity, get_code, get_state, refresh_code, viewer_request, viewer_signal, viewer_candidate, ice_servers, disconnect,
            permissions::permission_status, permissions::open_permission_settings,
            settings::get_server_url, settings::save_server_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
