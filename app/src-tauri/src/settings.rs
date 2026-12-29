use std::path::PathBuf;
use tauri::Manager;

const DEFAULT_SERVER: &str = "ws://127.0.0.1:8765/ws";

pub fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(match std::env::var_os("RD_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => app.path().app_data_dir().map_err(|e| e.to_string())?,
    })
}

fn path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("server-url.txt"))
}

fn read_flag(app: &tauri::AppHandle, name: &str) -> bool {
    path(app).ok().and_then(|p| std::fs::read_to_string(p.with_file_name(name)).ok())
        .is_some_and(|value| value.trim() == "true")
}

fn write_flag(app: &tauri::AppHandle, name: &str, enabled: bool) -> Result<(), String> {
    let path = path(app)?.with_file_name(name);
    std::fs::create_dir_all(path.parent().ok_or("Invalid settings path")?).map_err(|e| e.to_string())?;
    std::fs::write(path, enabled.to_string()).map_err(|e| e.to_string())
}

pub fn clipboard_share(app: &tauri::AppHandle) -> bool { read_flag(app, "clipboard-share.txt") }
pub fn remote_display_switch(app: &tauri::AppHandle) -> bool { read_flag(app, "remote-display-switch.txt") }

#[tauri::command]
pub fn get_clipboard_share(app: tauri::AppHandle) -> bool { clipboard_share(&app) }
#[tauri::command]
pub fn save_clipboard_share(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    write_flag(&app, "clipboard-share.txt", enabled)
}
#[tauri::command]
pub fn get_remote_display_switch(app: tauri::AppHandle) -> bool { remote_display_switch(&app) }
#[tauri::command]
pub fn save_remote_display_switch(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    write_flag(&app, "remote-display-switch.txt", enabled)
}

pub fn same_account_free(app: &tauri::AppHandle) -> bool { read_flag(app, "same-account-free.txt") }

#[tauri::command]
pub fn get_same_account_free(app: tauri::AppHandle) -> bool { same_account_free(&app) }
#[tauri::command]
pub fn save_same_account_free(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    write_flag(&app, "same-account-free.txt", enabled)
}

pub fn server_url(app: &tauri::AppHandle) -> String {
    std::env::var("RD_SERVER").ok().or_else(|| {
        std::fs::read_to_string(path(app).ok()?).ok().filter(|s| valid_url(s.trim()))
    }).unwrap_or_else(|| DEFAULT_SERVER.into())
}

fn valid_url(value: &str) -> bool {
    let Ok(uri) = value.parse::<tokio_tungstenite::tungstenite::http::Uri>() else { return false };
    matches!(uri.scheme_str(), Some("ws" | "wss"))
        && uri.authority().is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
}

#[tauri::command]
pub fn get_server_url(app: tauri::AppHandle) -> String { server_url(&app) }

#[tauri::command]
pub fn save_server_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let url = url.trim();
    if !valid_url(url) { return Err("请输入有效的 ws:// 或 wss:// 地址".into()); }
    let path = path(&app)?;
    std::fs::create_dir_all(path.parent().ok_or("Invalid settings path")?).map_err(|e| e.to_string())?;
    std::fs::write(path, url).map_err(|e| e.to_string())
}

pub fn clipboard_receive(app: &tauri::AppHandle) -> bool {
    path(app).ok().and_then(|p| std::fs::read_to_string(p.with_file_name("clipboard-receive.txt")).ok())
        .is_some_and(|value| value.trim() == "true")
}

#[tauri::command]
pub fn get_clipboard_receive(app: tauri::AppHandle) -> bool { clipboard_receive(&app) }

#[tauri::command]
pub fn save_clipboard_receive(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let path = path(&app)?.with_file_name("clipboard-receive.txt");
    std::fs::create_dir_all(path.parent().ok_or("Invalid settings path")?).map_err(|e| e.to_string())?;
    std::fs::write(path, enabled.to_string()).map_err(|e| e.to_string())
}

pub fn file_receive_directory(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(path(app)?.with_file_name("received-files"))
}

pub fn file_receive_enabled(app: &tauri::AppHandle) -> bool {
    path(app).ok().and_then(|p| std::fs::read_to_string(p.with_file_name("file-receive.txt")).ok())
        .is_some_and(|value| value.trim() == "true")
}

#[tauri::command]
pub fn get_file_receive(app: tauri::AppHandle) -> Result<(bool, String), String> {
    Ok((file_receive_enabled(&app), file_receive_directory(&app)?.display().to_string()))
}

#[tauri::command]
pub fn save_file_receive(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let path = path(&app)?.with_file_name("file-receive.txt");
    std::fs::create_dir_all(path.parent().ok_or("Invalid settings path")?).map_err(|e| e.to_string())?;
    std::fs::write(path, enabled.to_string()).map_err(|e| e.to_string())
}

pub fn selected_display(app: &tauri::AppHandle) -> Option<String> {
    let key = std::fs::read_to_string(path(app).ok()?.with_file_name("display-key.txt")).ok()?;
    let key = key.trim();
    if key.is_empty() { None } else { Some(key.to_string()) }
}

#[cfg(desktop)]
#[tauri::command]
pub fn get_displays(app: tauri::AppHandle) -> Result<(Vec<rd_core::capture::DisplayInfo>, Option<String>), String> {
    Ok((rd_core::capture::displays().map_err(|e| e.to_string())?, selected_display(&app)))
}

#[cfg(desktop)]
#[tauri::command]
pub fn save_display(app: tauri::AppHandle, key: String) -> Result<(), String> {
    if !key.is_empty() { rd_core::capture::select_display(Some(&key)).map_err(|e| e.to_string())?; }
    let path = path(&app)?.with_file_name("display-key.txt");
    std::fs::create_dir_all(path.parent().ok_or("Invalid settings path")?).map_err(|e| e.to_string())?;
    std::fs::write(path, key).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_websocket_urls() {
        assert!(valid_url("wss://example.com/ws"));
        assert!(valid_url("ws://127.0.0.1:8765/ws"));
        assert!(!valid_url("https://example.com"));
        assert!(!valid_url("ws://user@example.com/ws"));
    }
}
