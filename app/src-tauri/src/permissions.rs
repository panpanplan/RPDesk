#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[derive(serde::Serialize)]
pub struct PermissionStatus {
    screen: bool,
    accessibility: bool,
}

#[tauri::command]
pub fn permission_status() -> PermissionStatus {
    #[cfg(target_os = "macos")]
    unsafe {
        PermissionStatus {
            screen: CGPreflightScreenCaptureAccess(),
            accessibility: AXIsProcessTrusted(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    PermissionStatus { screen: true, accessibility: true }
}

#[tauri::command]
pub fn open_permission_settings(kind: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let url = match kind.as_str() {
            "screen" => {
                unsafe { CGRequestScreenCaptureAccess(); }
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            "accessibility" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            _ => return Err("Unknown permission".into()),
        };
        let status = std::process::Command::new("open").arg(url).status().map_err(|e| e.to_string())?;
        if !status.success() { return Err("Unable to open System Settings".into()); }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = kind;
    Ok(())
}
