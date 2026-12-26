//! Task 0 spike：DXGI / Windows Graphics Capture 捕获帧率 bench（门禁）。
//! 目标 fps 显著高于 xcap ~28fps（≥60）。windows-capture 2.0.1 的 API 以实际为准。
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

struct Cap {
    frames: Arc<Mutex<u32>>,
    start: Instant,
}

impl GraphicsCaptureApiHandler for Cap {
    type Flags = Arc<Mutex<u32>>;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { frames: ctx.flags, start: Instant::now() })
    }

    fn on_frame_arrived(
        &mut self,
        _frame: &mut Frame,
        _ctrl: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        *self.frames.lock().unwrap() += 1;
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = Arc::new(Mutex::new(0u32));
    let mon = Monitor::primary()?;
    // 2.0.1 的 Settings::new 是 8 参数（新增 SecondaryWindow/MinimumUpdateInterval/DirtyRegion）
    let settings = Settings::new(
        mon,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        frames.clone(),
    );
    // start_free_threaded 是 handler trait 的方法（2.0.1 无 Capture 结构体）
    let _ctrl = Cap::start_free_threaded(settings)?;
    std::thread::sleep(std::time::Duration::from_secs(3));
    let n = *frames.lock().unwrap();
    println!("DXGI captured {n} frames in 3s => {:.1} fps", n as f64 / 3.0);
    Ok(())
}