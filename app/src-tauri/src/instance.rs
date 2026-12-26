use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;
use tauri::Manager;

pub struct InstanceLock {
    _file: File,
}

/// 同一数据目录只运行一个实例。第二个实例通知已有窗口显示。
pub fn acquire(app: &tauri::App) -> std::io::Result<bool> {
    let dir = match std::env::var_os("RD_DATA_DIR") {
        Some(path) => std::path::PathBuf::from(path),
        None => app.path().app_data_dir().map_err(std::io::Error::other)?,
    };
    std::fs::create_dir_all(&dir)?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(dir.join("instance.lock"))?;
    if file.try_lock().is_err() {
        let port = std::fs::read_to_string(dir.join("instance.port")).unwrap_or_default();
        if let Ok(port) = port.trim().parse::<u16>() {
            if let Ok(mut stream) = TcpStream::connect_timeout(
                &([127, 0, 0, 1], port).into(), Duration::from_secs(1),
            ) {
                let _ = stream.write_all(b"show");
            }
        }
        return Ok(false);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    std::fs::write(dir.join("instance.port"), listener.local_addr()?.port().to_string())?;
    app.manage(InstanceLock { _file: file });
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut message = [0u8; 4];
            if stream.try_clone().and_then(|mut s| s.read_exact(&mut message)).is_ok() && &message == b"show" {
                if let Some(window) = handle.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
        }
    });
    Ok(true)
}
