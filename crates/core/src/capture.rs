use image::RgbaImage;
use xcap::Monitor;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no monitor found")]
    NoMonitor,
    #[error("xcap: {0}")]
    Xcap(String),
}

/// 注意：xcap 的 Monitor 含平台句柄，不是 Send——捕获器必须在使用它的线程内创建。
pub trait Capture {
    fn size(&self) -> Result<(u32, u32), CaptureError>;
    fn capture(&mut self) -> Result<RgbaImage, CaptureError>;
}

pub struct XcapCapture {
    monitor: Monitor,
}

impl XcapCapture {
    pub fn primary() -> Result<Self, CaptureError> {
        let monitors = Monitor::all().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let monitor = monitors.into_iter().next().ok_or(CaptureError::NoMonitor)?;
        Ok(Self { monitor })
    }
}

impl Capture for XcapCapture {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        let w = self.monitor.width().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let h = self.monitor.height().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        Ok((w, h))
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        self.monitor
            .capture_image()
            .map_err(|e| CaptureError::Xcap(e.to_string()))
    }
}

/// 只查询主屏尺寸（创建后即丢弃 Monitor，可跨线程调用）。
pub fn primary_size() -> Result<(u32, u32), CaptureError> {
    XcapCapture::primary()?.size()
}

/// 把任意捕获源缩放到目标分辨率（画质档位用）。输入坐标映射仍按真实屏幕尺寸。
pub struct ScaledCapture<C: Capture> {
    inner: C,
    target: (u32, u32),
}

impl<C: Capture> ScaledCapture<C> {
    pub fn new(inner: C, target: (u32, u32)) -> Self {
        Self { inner, target }
    }
}

impl<C: Capture> Capture for ScaledCapture<C> {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        Ok(self.target)
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        let img = self.inner.capture()?;
        if (img.width(), img.height()) == self.target {
            return Ok(img);
        }
        Ok(image::imageops::resize(
            &img,
            self.target.0,
            self.target.1,
            image::imageops::FilterType::Triangle,
        ))
    }
}

/// DXGI / Windows Graphics Capture 捕获后端：后台线程推帧入最新帧缓冲（丢旧保新），
/// capture() 取最新帧。帧率显著高于 xcap GDI BitBlt（~28fps）。
#[cfg(windows)]
mod dxgi {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use image::RgbaImage;
    use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::monitor::Monitor;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    use super::{Capture, CaptureError};

    /// 后台捕获回调：每帧转 RgbaImage 覆盖 latest（丢旧保新）。
    struct Handler {
        latest: Arc<Mutex<Option<RgbaImage>>>,
    }

    impl GraphicsCaptureApiHandler for Handler {
        type Flags = Arc<Mutex<Option<RgbaImage>>>;
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self { latest: ctx.flags })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            _ctrl: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            let (w, h) = (frame.width(), frame.height());
            let buf = frame.buffer()?;
            // Rgba8 为 4 字节/像素；as_nopadding_buffer 去掉行尾 stride 填充
            let mut pixels = Vec::new();
            let pixels = buf.as_nopadding_buffer(&mut pixels);
            let img = RgbaImage::from_raw(w, h, pixels.to_vec())
                .ok_or("frame buffer size mismatch")?;
            *self.latest.lock().unwrap() = Some(img);
            Ok(())
        }
    }

    pub struct DxgiCapture {
        latest: Arc<Mutex<Option<RgbaImage>>>,
        size: (u32, u32),
        // 持有控制句柄保活捕获线程；drop 时停止捕获
        _ctrl: CaptureControl<Handler, <Handler as GraphicsCaptureApiHandler>::Error>,
    }

    impl DxgiCapture {
        pub fn primary() -> Result<Self, CaptureError> {
            let mon = Monitor::primary().map_err(|e| CaptureError::Xcap(e.to_string()))?;
            let w = mon.width().map_err(|e| CaptureError::Xcap(e.to_string()))?;
            let h = mon.height().map_err(|e| CaptureError::Xcap(e.to_string()))?;
            let latest = Arc::new(Mutex::new(None));
            let settings = Settings::new(
                mon,
                CursorCaptureSettings::WithoutCursor,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Rgba8,
                latest.clone(),
            );
            // start_free_threaded 是 handler trait 的方法（2.0.1 无 Capture 结构体）
            let ctrl = Handler::start_free_threaded(settings)
                .map_err(|e| CaptureError::Xcap(e.to_string()))?;
            Ok(Self { latest, size: (w, h), _ctrl: ctrl })
        }
    }

    impl Capture for DxgiCapture {
        fn size(&self) -> Result<(u32, u32), CaptureError> {
            Ok(self.size)
        }

        fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
            // 无帧时等待首帧（启动失败已在 primary() 返 Err，不会走到这里）
            loop {
                if let Some(img) = self.latest.lock().unwrap().clone() {
                    return Ok(img);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[cfg(windows)]
pub use dxgi::DxgiCapture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_primary_returns_nonempty_image() {
        let mut cap = XcapCapture::primary().unwrap();
        let (w, h) = cap.size().unwrap();
        assert!(w > 0 && h > 0);
        let img = cap.capture().unwrap();
        assert_eq!(img.width(), w);
        assert_eq!(img.height(), h);
    }

    struct FixedCapture;
    impl Capture for FixedCapture {
        fn size(&self) -> Result<(u32, u32), CaptureError> {
            Ok((100, 100))
        }
        fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
            Ok(RgbaImage::from_pixel(100, 100, image::Rgba([1, 2, 3, 255])))
        }
    }

    #[test]
    fn scaled_capture_resizes_to_target() {
        let mut cap = ScaledCapture::new(FixedCapture, (50, 40));
        assert_eq!(cap.size().unwrap(), (50, 40));
        let img = cap.capture().unwrap();
        assert_eq!((img.width(), img.height()), (50, 40));
    }
}