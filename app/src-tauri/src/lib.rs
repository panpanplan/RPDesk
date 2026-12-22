mod rtc;
mod signaling;

use std::sync::Arc;
use rtc::Manager;
use tauri::State;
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
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let manager = Arc::new(Manager::new(out_tx));
    let manager2 = manager.clone();
    tauri::Builder::default()
        .manage(manager)
        .setup(move |app| {
            let handle = app.handle().clone();
            let url = std::env::var("RD_SERVER").unwrap_or_else(|_| "ws://127.0.0.1:8765/ws".to_string());
            tauri::async_runtime::spawn(async move {
                signaling::run(handle, manager2, url, out_rx).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_identity, get_code, get_state, refresh_code, viewer_request, viewer_signal, viewer_candidate, ice_servers, disconnect
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}