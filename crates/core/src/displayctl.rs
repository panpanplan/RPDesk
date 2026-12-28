//! 被控端操作系统显示分辨率枚举与切换（RustDesk 式「远程分辨率」）。
//!
//! - macOS：CoreGraphics 显示模式事务（`CGConfigureDisplayWithDisplayMode`，
//!   `ConfigureForSession` 仅本次登录会话临时生效，重启/注销后恢复）。
//! - Windows：`EnumDisplaySettingsW` 枚举 + `ChangeDisplaySettingsExW(0)` 动态切换，
//!   不写注册表持久配置。
//! - Linux：解析并调用 `xrandr`（X11；Wayland 下通常不可用，返回明确错误）。
//!
//! 模式统一用「逻辑/桌面坐标尺寸」（macOS 为 `CGDisplayModeGetWidth/Height`，
//! 与 `CGDisplayBounds`、xcap `Monitor::width/height` 一致），保证切换后输入坐标
//! 映射与采集尺寸使用同一坐标系。

use rd_protocol::DisplayMode;

#[derive(Debug, thiserror::Error)]
pub enum DisplayControlError {
    #[error("未找到指定的显示模式/显示器: {0}")]
    NotFound(String),
    #[error("当前平台不支持切换显示分辨率")]
    Unsupported,
    #[error("显示系统调用失败: {0}")]
    System(String),
}

pub fn list_modes(display_key: &str) -> Result<Vec<DisplayMode>, DisplayControlError> {
    platform::list_modes(display_key)
}

pub fn set_mode(display_key: &str, width: u32, height: u32) -> Result<(), DisplayControlError> {
    if width == 0 || height == 0 {
        return Err(DisplayControlError::NotFound(format!("{width}x{height}")));
    }
    platform::set_mode(display_key, width, height)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::DisplayControlError;
    use core_graphics::display::{
        CGConfigureOption, CGDisplay, CGDisplayMode,
    };
    use rd_protocol::DisplayMode;
    use std::collections::BTreeMap;

    fn display_id(key: &str) -> Result<u32, DisplayControlError> {
        key.trim()
            .parse::<u32>()
            .map_err(|_| DisplayControlError::NotFound(format!("显示器 ID 无效: {key}")))
    }

    /// 同一逻辑分辨率可能对应多个刷新率（以及 HiDPI/低分辨率重复模式），
    /// 这里按 (宽, 高) 去重并保留最高刷新率，避免下拉列表被同尺寸条目淹没。
    fn collect_modes(id: u32) -> Result<Vec<DisplayMode>, DisplayControlError> {
        let all = CGDisplayMode::all_display_modes(id, std::ptr::null()).ok_or_else(|| {
            DisplayControlError::System("CGDisplayCopyAllDisplayModes 返回空".into())
        })?;
        let mut best: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        for mode in &all {
            let width = mode.width() as u32;
            let height = mode.height() as u32;
            // 过滤图标分辨率/隐藏的电视低清模式等无意义条目。
            if width < 800 || height < 600 {
                continue;
            }
            let refresh = mode.refresh_rate().round() as u32;
            best.entry((width, height))
                .and_modify(|r| *r = (*r).max(refresh))
                .or_insert(refresh);
        }
        let mut modes: Vec<DisplayMode> = best
            .into_iter()
            .map(|((width, height), refresh)| DisplayMode {
                width,
                height,
                refresh: (refresh > 0).then_some(refresh),
            })
            .collect();
        modes.sort_by(|a, b| {
            b.width
                .cmp(&a.width)
                .then_with(|| b.height.cmp(&a.height))
                .then_with(|| b.refresh.unwrap_or(0).cmp(&a.refresh.unwrap_or(0)))
        });
        Ok(modes)
    }

    pub fn list_modes(display_key: &str) -> Result<Vec<DisplayMode>, DisplayControlError> {
        collect_modes(display_id(display_key)?)
    }

    pub fn set_mode(
        display_key: &str,
        width: u32,
        height: u32,
    ) -> Result<(), DisplayControlError> {
        let id = display_id(display_key)?;
        let all = CGDisplayMode::all_display_modes(id, std::ptr::null()).ok_or_else(|| {
            DisplayControlError::System("CGDisplayCopyAllDisplayModes 返回空".into())
        })?;
        let target = all
            .into_iter()
            .filter(|m| m.width() as u32 == width && m.height() as u32 == height)
            .max_by(|a, b| {
                a.refresh_rate()
                    .partial_cmp(&b.refresh_rate())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .ok_or_else(|| DisplayControlError::NotFound(format!("{width}x{height}")))?;

        // 事务式切换；ConfigureForSession 不写入永久配置。
        let display = CGDisplay::new(id);
        let config = display
            .begin_configuration()
            .map_err(|e| DisplayControlError::System(format!("CGBeginDisplayConfiguration: {e:?}")))?;
        display
            .configure_display_with_display_mode(&config, &target)
            .map_err(|e| {
                DisplayControlError::System(format!("CGConfigureDisplayWithDisplayMode: {e:?}"))
            })?;
        display
            .complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            .map_err(|e| {
                DisplayControlError::System(format!("CGCompleteDisplayConfiguration: {e:?}"))
            })?;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::DisplayControlError;
    use rd_protocol::DisplayMode;
    use std::collections::BTreeMap;
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_TYPE, DEVMODEW,
        DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_DISPLAY_SETTINGS_MODE,
    };

    fn wide(device: &str) -> Vec<u16> {
        device.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn enumerate(device: &str) -> Result<BTreeMap<(u32, u32), DEVMODEW>, DisplayControlError> {
        let name = wide(device);
        let mut found: BTreeMap<(u32, u32), DEVMODEW> = BTreeMap::new();
        for index in 0..2048u32 {
            let mut mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..DEVMODEW::default()
            };
            let ok = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(name.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(index),
                    &mut mode,
                )
            };
            if !ok.as_bool() {
                break;
            }
            // 只暴露 32bpp 桌面模式；同分辨率保留刷新率最高的一份 DEVMODE。
            if mode.dmBitsPerPel < 32 || mode.dmPelsWidth == 0 || mode.dmPelsHeight == 0 {
                continue;
            }
            let key = (mode.dmPelsWidth, mode.dmPelsHeight);
            found
                .entry(key)
                .and_modify(|existing| {
                    if mode.dmDisplayFrequency > existing.dmDisplayFrequency {
                        *existing = mode;
                    }
                })
                .or_insert(mode);
        }
        if found.is_empty() {
            return Err(DisplayControlError::NotFound(format!(
                "显示器 {device} 没有可枚举的显示模式"
            )));
        }
        Ok(found)
    }

    pub fn list_modes(display_key: &str) -> Result<Vec<DisplayMode>, DisplayControlError> {
        let modes = enumerate(display_key)?;
        let mut list: Vec<DisplayMode> = modes
            .into_iter()
            .map(|((width, height), dm)| DisplayMode {
                width,
                height,
                refresh: (dm.dmDisplayFrequency > 1).then_some(dm.dmDisplayFrequency),
            })
            .collect();
        list.sort_by(|a, b| {
            b.width
                .cmp(&a.width)
                .then_with(|| b.height.cmp(&a.height))
                .then_with(|| b.refresh.unwrap_or(0).cmp(&a.refresh.unwrap_or(0)))
        });
        Ok(list)
    }

    pub fn set_mode(
        display_key: &str,
        width: u32,
        height: u32,
    ) -> Result<(), DisplayControlError> {
        let modes = enumerate(display_key)?;
        let mut dm = modes
            .get(&(width, height))
            .copied()
            .ok_or_else(|| DisplayControlError::NotFound(format!("{width}x{height}")))?;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
        let name = wide(display_key);
        // dwFlags=0：动态切换，不写注册表；会话结束/重启后恢复原模式。
        let result = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name.as_ptr()),
                Some(&dm as *const DEVMODEW),
                None,
                CDS_TYPE(0),
                None,
            )
        };
        if result != DISP_CHANGE_SUCCESSFUL {
            return Err(DisplayControlError::System(format!(
                "ChangeDisplaySettingsExW 返回 {result:?}"
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::DisplayControlError;
    use rd_protocol::DisplayMode;
    use std::collections::BTreeMap;
    use std::process::Command;

    /// 解析 `xrandr --query`：找到 `<key> connected` 段，收集形如 `1920x1080 60.00 ...` 的行。
    fn parse_query(output: &str, key: &str) -> Vec<DisplayMode> {
        let mut in_section = false;
        let mut best: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        for line in output.lines() {
            let start = line.trim_start();
            if !line.starts_with(' ') && !line.starts_with('\t') {
                // 输出段头部，例如 `eDP-1 connected primary 1920x1080+0+0`。
                let name = line.split_whitespace().next().unwrap_or("");
                in_section = name == key && line.contains(" connected");
                continue;
            }
            if !in_section {
                continue;
            }
            let mut tokens = start.split_whitespace();
            let Some(size) = tokens.next() else { continue };
            let Some((w, h)) = size.split_once('x') else { continue };
            let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else { continue };
            if w < 800 || h < 600 {
                continue;
            }
            // 紧随分辨率的第一个浮点 token 通常是当前/首选刷新率。
            let refresh = tokens
                .find_map(|t| t.parse::<f32>().ok())
                .map(|v| v.round() as u32)
                .unwrap_or(0);
            best.entry((w, h))
                .and_modify(|r| *r = (*r).max(refresh))
                .or_insert(refresh);
        }
        let mut modes: Vec<DisplayMode> = best
            .into_iter()
            .map(|((width, height), refresh)| DisplayMode {
                width,
                height,
                refresh: (refresh > 0).then_some(refresh),
            })
            .collect();
        modes.sort_by(|a, b| b.width.cmp(&a.width).then_with(|| b.height.cmp(&a.height)));
        modes
    }

    pub fn list_modes(display_key: &str) -> Result<Vec<DisplayMode>, DisplayControlError> {
        let output = Command::new("xrandr")
            .arg("--query")
            .output()
            .map_err(|e| DisplayControlError::System(format!("执行 xrandr 失败: {e}")))?;
        if !output.status.success() {
            return Err(DisplayControlError::System(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        let modes = parse_query(&String::from_utf8_lossy(&output.stdout), display_key);
        if modes.is_empty() {
            return Err(DisplayControlError::NotFound(format!(
                "xrandr 输出中没有 {display_key} 的可用模式（Wayland 不支持 xrandr 切换）"
            )));
        }
        Ok(modes)
    }

    pub fn set_mode(
        display_key: &str,
        width: u32,
        height: u32,
    ) -> Result<(), DisplayControlError> {
        let status = Command::new("xrandr")
            .args([
                "--output",
                display_key,
                "--mode",
                &format!("{width}x{height}"),
            ])
            .status()
            .map_err(|e| DisplayControlError::System(format!("执行 xrandr 失败: {e}")))?;
        if !status.success() {
            return Err(DisplayControlError::System(format!("xrandr 退出码 {status}")));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::parse_query;

        #[test]
        fn parses_xrandr_modes_for_named_output() {
            let query = "\
Screen 0: minimum 320 x 200, current 1920 x 1080
eDP-1 connected primary 1920x1080+0+0 (normal left inverted right) 309mm x 174mm
   1920x1080     60.00*+  59.97    48.00
   1680x1050     60.00
   1280x720      60.00
HDMI-1 disconnected
DP-1 connected 2560x1440+1920+0
   2560x1440     59.95*+
   1920x1080     60.00
";
            let modes = parse_query(query, "eDP-1");
            assert_eq!(modes.len(), 3);
            assert_eq!(modes[0].width, 1920);
            assert_eq!(modes[0].refresh, Some(60));
            assert_eq!(modes[2].width, 1280);
            let dp = parse_query(query, "DP-1");
            assert_eq!(dp.len(), 2);
            assert_eq!(dp[0].width, 2560);
            assert!(parse_query(query, "HDMI-1").is_empty());
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::DisplayControlError;
    use rd_protocol::DisplayMode;
    pub fn list_modes(_: &str) -> Result<Vec<DisplayMode>, DisplayControlError> {
        Err(DisplayControlError::Unsupported)
    }
    pub fn set_mode(_: &str, _: u32, _: u32) -> Result<(), DisplayControlError> {
        Err(DisplayControlError::Unsupported)
    }
}
