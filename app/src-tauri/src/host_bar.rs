//! 被控端连接提示条：会话建立时弹出独立的置顶无边框窗口，展示来源设备与已连接时长，
//! 提供「主窗口 / 结束连接 / 收起」操作；几秒后由前端收起为屏幕顶部的小胶囊，悬停可重新展开。
//!
//! 窗口几何与托盘提示统一在 Rust 侧处理，前端只通过下面几个命令表达意图，
//! 无需给提示条窗口开放任何 window 插件的写权限。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{
    AppHandle, LogicalSize, Manager as _, PhysicalPosition, Position, Runtime, Size, State,
    WebviewUrl,
};
use tauri::webview::{WebviewWindow, WebviewWindowBuilder};

use crate::rtc::{HostSessionInfo, Manager};

pub const LABEL: &str = "host-bar";
pub const TRAY_ID: &str = "rpdesk-tray";
/// 展开的提示条与收起后的胶囊（逻辑像素）。
const BAR: (f64, f64) = (458.0, 78.0);
const PILL: (f64, f64) = (176.0, 44.0);
/// 距屏幕顶部的留白（逻辑像素）。
const TOP_GAP: f64 = 16.0;

pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window(LABEL).ok_or_else(|| "连接提示窗口不存在".into())
}

/// 计算目标位置：顶端对齐、水平居中；`keep_position` 时以当前窗口中心为基准补偿
/// 宽度差，使用户拖动后的位置在展开/收起切换时不被重置。
fn top_position<R: Runtime>(
    window: &WebviewWindow<R>,
    width: f64,
    keep_position: bool,
) -> Option<PhysicalPosition<i32>> {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let scale = monitor.scale_factor();
    let gap = TOP_GAP * scale;
    let origin = monitor.position();
    let screen = monitor.size();
    let phys_w = width * scale;
    let max_x = (screen.width as f64 - phys_w - gap).max(gap);
    let center = (screen.width as f64 - phys_w) / 2.0;
    let local_x = if keep_position {
        match window.outer_position().ok().zip(window.outer_size().ok()) {
            Some((pos, size)) => pos.x as f64 - origin.x as f64 + (size.width as f64 - phys_w) / 2.0,
            None => center,
        }
    } else {
        center
    };
    Some(PhysicalPosition::new(
        origin.x + local_x.clamp(gap, max_x).round() as i32,
        origin.y + gap.round() as i32,
    ))
}

/// 会话建立时打开提示条；独立于主线程创建，避免 Windows 上 WebView2 初始化与
/// 主线程消息循环互等死锁（tauri WebviewWindowBuilder Known issues / wry#583）。
pub fn open(app: &AppHandle) {
    if app.get_webview_window(LABEL).is_some() {
        return;
    }
    let app = app.clone();
    std::thread::Builder::new()
        .name("rd-host-bar".into())
        .spawn(move || {
            // 窗口创建是异步的：若会话在构建前已结束，不要再弹出过期提示。
            if app.get_webview_window(LABEL).is_some()
                || app.state::<Arc<Manager>>().active_host_session().is_none()
            {
                return;
            }
            let window = match WebviewWindowBuilder::new(
                &app,
                LABEL,
                WebviewUrl::App("host-bar.html".into()),
            )
            .title("RPDesk 连接提示")
            .inner_size(BAR.0, BAR.1)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            .build()
            {
                Ok(window) => window,
                Err(error) => {
                    eprintln!("连接提示窗口创建失败: {error}");
                    return;
                }
            };
            match top_position(&window, BAR.0, false) {
                Some(pos) => { let _ = window.set_position(Position::Physical(pos)); }
                None => { let _ = window.center(); }
            }
            // 不抢焦点：被控端用户可能正在输入，置顶呈现即可。
            let _ = window.show();
        })
        .ok();
}

pub fn close(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.close();
    }
}

/// 托盘提示同步会话状态：主窗口隐藏到托盘时仍能感知被控状态。
pub fn set_tray_active(app: &AppHandle, active: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(if active {
            "RPDesk · 正在被远程控制"
        } else {
            "RPDesk"
        }));
    }
}

#[tauri::command]
pub fn get_host_session(manager: State<'_, Arc<Manager>>) -> Option<HostSessionInfo> {
    manager.active_host_info()
}

/// 展开/收起：同时调整原生窗口尺寸与位置，前端同步切换 CSS。
#[tauri::command]
pub fn host_bar_set_expanded(app: AppHandle, expanded: bool) -> Result<(), String> {
    let window = window(&app)?;
    let (w, h) = if expanded { BAR } else { PILL };
    // 先按旧尺寸算位置，再改尺寸：set_size 后立即读 outer_size 会是新值，无法补偿宽度差。
    let target = top_position(&window, w, true);
    window
        .set_size(Size::Logical(LogicalSize::new(w, h)))
        .map_err(|e| format!("调整提示条失败: {e}"))?;
    if let Some(pos) = target {
        let _ = window.set_position(Position::Physical(pos));
    }
    Ok(())
}

#[tauri::command]
pub fn host_bar_start_drag(app: AppHandle) -> Result<(), String> {
    window(&app)?
        .start_dragging()
        .map_err(|e| format!("拖动提示条失败: {e}"))
}

#[tauri::command]
pub fn host_bar_show_main(app: AppHandle) -> Result<(), String> {
    let main = app.get_webview_window("main").ok_or("主窗口不存在")?;
    let _ = main.unminimize();
    main.show().map_err(|e| format!("显示主窗口失败: {e}"))?;
    let _ = main.set_focus();
    Ok(())
}

/// 提示条上的「结束连接」：只结束本端正在被控的会话，不影响作为主控的观看会话。
#[tauri::command]
pub fn host_bar_disconnect(app: AppHandle, manager: State<'_, Arc<Manager>>) {
    if let Some(session) = manager.active_host_session() {
        manager.disconnect(&session);
        close(&app);
        set_tray_active(&app, false);
    }
}

#[tauri::command]
pub fn host_bar_close(app: AppHandle) {
    close(&app);
}
