use std::path::PathBuf;
use tauri::Manager;

const DEFAULT_SERVER: &str = "ws://127.0.0.1:8765/ws";

fn path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = match std::env::var_os("RD_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => app.path().app_data_dir().map_err(|e| e.to_string())?,
    };
    Ok(dir.join("server-url.txt"))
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
