// 移动端是纯观看端：共享信令状态机里被控端专属字段/方法在该 target 下未使用，
// 仅为保持两端状态机一致而保留，静默其 dead_code 警告。
#![cfg_attr(mobile, allow(dead_code))]

mod rtc;
mod signaling;
mod permissions;
mod settings;
mod fixed_access;
mod audit;
mod local_files;
#[cfg(desktop)]
mod instance;
#[cfg(desktop)]
mod autostart;
#[cfg(desktop)]
mod host_bar;

use std::sync::Arc;
#[cfg(desktop)]
use std::sync::atomic::{AtomicBool, Ordering};
use rtc::Manager;
use tauri::State;
#[cfg(desktop)]
use tauri::Manager as _;
use tokio::sync::mpsc;

/// 优雅退出是否已开始：托盘「退出」与 ExitRequested（Cmd+Q/系统注销）共用，
/// 也用于放行清理完成后 app.exit(0) 触发的第二次 ExitRequested。
#[cfg(desktop)]
static GRACEFUL_EXIT_STARTED: AtomicBool = AtomicBool::new(false);

/// 在独立线程执行被控会话优雅关停（带超时 join 媒体线程），完成后真正退出。
/// 用 CAS 保证多条退出路径只触发一次。
#[cfg(desktop)]
fn begin_graceful_exit(app: &tauri::AppHandle) {
    if GRACEFUL_EXIT_STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        app.state::<Arc<Manager>>().graceful_shutdown();
        app.exit(0);
    });
}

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
///
/// 必须是 `async` 命令：Windows 上在同步命令/事件处理器内同步创建 WebviewWindow 会与
/// WebView2 初始化及主线程消息循环互等而死锁，表现为原生窗口已出现但 webview 一直停在
/// `about:blank`，随后窗口 AppHang。官方文档要求创建窗口使用 async 命令或独立线程
/// （tauri WebviewWindowBuilder Known issues / wry#583）。
#[cfg(desktop)]
#[tauri::command]
async fn open_session_window(
    app: tauri::AppHandle,
    manager: State<'_, Arc<Manager>>,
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
    let window = WebviewWindowBuilder::new(&app, "session", WebviewUrl::App("session.html".into()))
        .title("RPDesk 远程会话")
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 420.0)
        .resizable(true)
        .build()
        .map_err(|e| format!("创建会话窗口失败: {e}"))?;
    // 构建成功后显式前置焦点，确保提交连接后会话窗口位于主窗口之上。
    let _ = window.show();
    let _ = window.set_focus();
    Ok(())
}

/// 切换/查询会话窗口原生全屏。fullscreen=None 时只查询当前状态。
#[cfg(desktop)]
#[tauri::command]
fn session_set_fullscreen(app: tauri::AppHandle, fullscreen: Option<bool>) -> Result<bool, String> {
    let window = app.get_webview_window("session").ok_or("会话窗口不存在")?;
    if let Some(next) = fullscreen {
        window.set_fullscreen(next).map_err(|e| format!("切换全屏失败: {e}"))?;
    }
    window.is_fullscreen().map_err(|e| format!("读取全屏状态失败: {e}"))
}

/// 按远程画面的物理像素调整会话窗口客户区（RustDesk「适配窗口大小」）。
/// 超出当前显示器工作区时等比钳制，并补偿标题栏/边框尺寸，最后居中。
#[cfg(desktop)]
#[tauri::command]
fn session_adjust_size(
    app: tauri::AppHandle,
    video_width: u32,
    video_height: u32,
) -> Result<(u32, u32), String> {
    use tauri::{PhysicalSize, Size};
    if video_width == 0 || video_height == 0 {
        return Err("远程画面尚未就绪".into());
    }
    let window = app.get_webview_window("session").ok_or("会话窗口不存在")?;
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or("未找到会话窗口所在显示器")?;
    let screen = monitor.size();
    // 预留标题栏、窗口边距与 Dock 的保守空间（物理像素），避免窗口顶满屏幕。
    let max_width = screen.width.saturating_sub(24).max(320);
    let max_height = screen.height.saturating_sub(84).max(240);
    let mut target_w = video_width;
    let mut target_h = video_height;
    if target_w > max_width || target_h > max_height {
        let ratio = (max_width as f64 / target_w as f64)
            .min(max_height as f64 / target_h as f64);
        target_w = (target_w as f64 * ratio).round() as u32;
        target_h = (target_h as f64 * ratio).round() as u32;
    }
    let target = PhysicalSize::new(target_w.max(320), target_h.max(240));
    window
        .set_size(Size::Physical(target))
        .map_err(|e| format!("调整窗口大小失败: {e}"))?;
    // 不同平台 set_size 可能作用于外框或客户区：若首次设置后客户区明显不等于目标，
    // 按 outer-inner 差值补偿一次（macOS 标题栏约 28pt）。
    if let (Ok(inner), Ok(outer)) = (window.inner_size(), window.outer_size()) {
        if inner.width.abs_diff(target.width) > 4 || inner.height.abs_diff(target.height) > 4 {
            let chrome_w = outer.width.saturating_sub(inner.width);
            let chrome_h = outer.height.saturating_sub(inner.height);
            let _ = window.set_size(Size::Physical(PhysicalSize::new(
                target.width + chrome_w,
                target.height + chrome_h,
            )));
        }
    }
    let _ = window.center();
    let inner = window.inner_size().map_err(|e| format!("读取窗口尺寸失败: {e}"))?;
    Ok((inner.width, inner.height))
}

/// 会话窗口启动时拉取一次性连接参数。
#[tauri::command]
fn take_session_launch(manager: State<Arc<Manager>>) -> Option<rtc::SessionLaunch> {
    manager.take_session_launch()
}

/// 会话窗口内点击断开：先断开观看会话，再关闭窗口（关闭事件会幂等再清理一次）。
#[cfg(desktop)]
#[tauri::command]
fn close_session_window(app: tauri::AppHandle, manager: State<Arc<Manager>>) {
    manager.session_window_closing();
    if let Some(window) = app.get_webview_window("session") {
        let _ = window.close();
    }
}

#[cfg(desktop)]
#[tauri::command]
fn read_clipboard_text() -> Result<String, String> {
    rd_core::clipboard::read_text()
}

#[cfg(desktop)]
#[tauri::command]
fn write_clipboard_text(text: String) -> Result<(), String> {
    rd_core::clipboard::write_text(text)
}

#[cfg(desktop)]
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

#[cfg(desktop)]
#[tauri::command]
fn copy_fixed_secret(manager: State<Arc<Manager>>) -> Result<(), String> {
    let secret = manager.fixed_access().ok_or("固定密码未启用")?;
    rd_core::clipboard::write_text(secret)
}

/// 原生复制当前一次性验证码：不依赖 WebView 的 navigator.clipboard 权限。
#[cfg(desktop)]
#[tauri::command]
fn copy_host_code(manager: State<Arc<Manager>>) -> Result<(), String> {
    rd_core::clipboard::write_text(manager.code())
}

#[tauri::command]
fn get_access_log(app: tauri::AppHandle) -> Result<Vec<audit::Entry>, String> {
    audit::recent(&settings::data_dir(&app)?.join("access.jsonl"))
}

#[tauri::command]
fn rotate_fixed_access(manager: State<Arc<Manager>>) -> Result<(), String> {
    manager.rotate_fixed_access()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Select the TLS provider before any WebSocket connection is created.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let manager = Arc::new(Manager::new(out_tx));
    let manager2 = manager.clone();
    let builder = tauri::Builder::default()
        .manage(manager)
        .manage(local_files::LocalFileState::new())
        .setup(move |app| {
            #[cfg(desktop)]
            {
                if !instance::acquire(app)? {
                    app.handle().exit(0);
                    return Ok(());
                }
            }
            let data_dir = settings::data_dir(app.handle()).map_err(std::io::Error::other)?;
            manager2.load_fixed_access(&data_dir);
            #[cfg(desktop)]
            {
            let show = tauri::menu::MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let quit = tauri::menu::MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = tauri::menu::Menu::with_items(app, &[&show, &quit])?;
            let mut tray = tauri::tray::TrayIconBuilder::with_id(host_bar::TRAY_ID).menu(&menu).on_menu_event(|app, event| {
                match event.id.as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => begin_graceful_exit(app),
                    _ => {}
                }
            });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            }
            let handle = app.handle().clone();
            let url = settings::server_url(app.handle());
            tauri::async_runtime::spawn(async move {
                signaling::run(handle, manager2, url, out_rx).await;
            });
            Ok(())
        })
        ;
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_autostart::Builder::new().app_name("RPDesk").build())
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
        });
    let app = builder
        .invoke_handler(tauri::generate_handler![
            get_identity, get_code, get_state, account_action, refresh_code, viewer_request, viewer_signal, viewer_candidate, ice_servers, disconnect,
            #[cfg(desktop)] open_session_window, take_session_launch, #[cfg(desktop)] close_session_window,
            #[cfg(desktop)] session_set_fullscreen, #[cfg(desktop)] session_adjust_size,
            permissions::permission_status, permissions::open_permission_settings,
            settings::get_server_url, settings::save_server_url,
            settings::get_clipboard_receive, settings::save_clipboard_receive, #[cfg(desktop)] read_clipboard_text,
            #[cfg(desktop)] write_clipboard_text, #[cfg(desktop)] read_optional_clipboard_text, settings::get_clipboard_share, settings::save_clipboard_share,
            settings::get_remote_display_switch, settings::save_remote_display_switch,
            settings::get_same_account_free, settings::save_same_account_free,
            settings::get_file_receive, settings::save_file_receive,
            local_files::local_list_dir, local_files::local_mkdir, local_files::local_reveal,
            local_files::local_hash_file, local_files::local_open_read, local_files::local_read_chunk,
            local_files::local_close_read, local_files::local_open_write, local_files::local_write_chunk,
            local_files::local_finish_write, local_files::local_cancel_write,
            #[cfg(desktop)] settings::get_displays, #[cfg(desktop)] settings::save_display,
            get_fixed_access, set_fixed_access, #[cfg(desktop)] copy_fixed_secret, #[cfg(desktop)] copy_host_code,
            get_access_log, rotate_fixed_access,
            #[cfg(desktop)] autostart::get_autostart, #[cfg(desktop)] autostart::set_autostart,
            #[cfg(desktop)] host_bar::get_host_session, #[cfg(desktop)] host_bar::host_bar_set_expanded, #[cfg(desktop)] host_bar::host_bar_start_drag,
            #[cfg(desktop)] host_bar::host_bar_show_main, #[cfg(desktop)] host_bar::host_bar_disconnect, #[cfg(desktop)] host_bar::host_bar_close
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    #[cfg(desktop)]
    app.run(|app_handle, event| {
        // Cmd+Q、系统注销与编程式 exit 都会触发 ExitRequested。首次请求先
        // 阻止退出，在后台完成被控会话停止与媒体线程 join 后再 app.exit(0)；
        // 清理完成后的第二次请求因 GRACEFUL_EXIT_STARTED 已置位而直接放行。
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            if !GRACEFUL_EXIT_STARTED.load(Ordering::SeqCst) {
                api.prevent_exit();
                begin_graceful_exit(app_handle);
            }
        }
    });
    #[cfg(mobile)]
    app.run(|_app_handle, _event| {});
}
