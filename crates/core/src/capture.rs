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

/// 画质档位由会话控制消息更新。高档使用显示器原生尺寸。
pub struct QualityCapture<C> {
    inner: C,
    quality: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl<C: Capture> QualityCapture<C> {
    pub fn new(inner: C, quality: std::sync::Arc<std::sync::atomic::AtomicU32>) -> Self {
        Self { inner, quality }
    }

    fn dimensions(&self, native: (u32, u32)) -> (u32, u32) {
        use std::sync::atomic::Ordering;
        match self.quality.load(Ordering::Relaxed) {
            0 => (1280, 720),
            2 => (native.0 & !1, native.1 & !1),
            _ => (1920, 1080),
        }
    }
}

impl<C: Capture> Capture for QualityCapture<C> {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        Ok(self.dimensions(self.inner.size()?))
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        let img = self.inner.capture()?;
        let (w, h) = self.dimensions((img.width(), img.height()));
        if (img.width(), img.height()) == (w, h) {
            Ok(img)
        } else {
            Ok(image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle))
        }
    }
}

/// trait 对象支持：视频线程用 Box<dyn Capture> 擦除 DXGI/xcap 后端类型。
impl Capture for Box<dyn Capture> {
    fn size(&self) -> Result<(u32, u32), CaptureError> { (**self).size() }
    fn capture(&mut self) -> Result<RgbaImage, CaptureError> { (**self).capture() }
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
    use std::time::{Duration, Instant};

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

    /// 最新帧缓冲：锁内只换 Arc（O(1)），读方锁内 clone Arc、锁外深拷。
    type LatestFrame = Arc<Mutex<Option<Arc<RgbaImage>>>>;

    /// 后台捕获回调：每帧转 RgbaImage 覆盖 latest（丢旧保新）。
    struct Handler {
        latest: LatestFrame,
        // 复用去行填充的临时缓冲，避免每帧重分配
        scratch: Vec<u8>,
    }

    impl GraphicsCaptureApiHandler for Handler {
        type Flags = LatestFrame;
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self { latest: ctx.flags, scratch: Vec::new() })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            _ctrl: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            let (w, h) = (frame.width(), frame.height());
            // 返 Err 会永久 halt 捕获（crate 语义），瞬时错误只记录并跳过本帧
            let buf = match frame.buffer() {
                Ok(buf) => buf,
                Err(e) => {
                    eprintln!("dxgi: frame buffer error, skip frame: {e}");
                    return Ok(());
                }
            };
            // Rgba8 为 4 字节/像素；as_nopadding_buffer 去掉行尾 stride 填充
            let pixels = buf.as_nopadding_buffer(&mut self.scratch);
            let Some(img) = RgbaImage::from_raw(w, h, pixels.to_vec()) else {
                eprintln!("dxgi: frame buffer size mismatch ({w}x{h}), skip frame");
                return Ok(());
            };
            *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(img));
            Ok(())
        }
    }

    pub struct DxgiCapture {
        latest: LatestFrame,
        size: (u32, u32),
        // 持有控制句柄保活捕获线程；drop 时 stop() 停止捕获并释放 WGC session
        _ctrl: Option<CaptureControl<Handler, <Handler as GraphicsCaptureApiHandler>::Error>>,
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
            Ok(Self { latest, size: (w, h), _ctrl: Some(ctrl) })
        }
    }

    impl Drop for DxgiCapture {
        fn drop(&mut self) {
            if let Some(ctrl) = self._ctrl.take() {
                let _ = ctrl.stop(); // stop(mut self) 消耗所有权：投 WM_QUIT 并 join 捕获线程
            }
        }
    }

    impl Capture for DxgiCapture {
        fn size(&self) -> Result<(u32, u32), CaptureError> {
            // 优先最新帧尺寸（分辨率变更后 crate 按新尺寸投帧），无帧时回退初始 monitor 尺寸
            if let Some(img) = self.latest.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                return Ok((img.width(), img.height()));
            }
            Ok(self.size)
        }

        fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
            // 带超时等待首帧；捕获线程死亡（锁屏/桌面切换等）立即返 Err，不挂死也不返回陈旧帧
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(ctrl) = self._ctrl.as_ref() {
                    if ctrl.is_finished() {
                        return Err(CaptureError::Xcap("capture thread finished".into()));
                    }
                }
                // 锁内 clone Arc（O(1)），锁外深拷，避免持锁深拷阻塞捕获回调
                let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(img) = latest {
                    return Ok((*img).clone());
                }
                if Instant::now() > deadline {
                    return Err(CaptureError::Xcap("capture timeout".into()));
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
    fn quality_tracks_session_changes() {
        use std::sync::{Arc, atomic::{AtomicU32, Ordering}};
        let quality = Arc::new(AtomicU32::new(1));
        let capture = QualityCapture::new(FixedCapture, quality.clone());
        assert_eq!(capture.size().unwrap(), (1920, 1080));
        quality.store(0, Ordering::Relaxed);
        assert_eq!(capture.size().unwrap(), (1280, 720));
        quality.store(2, Ordering::Relaxed);
        assert_eq!(capture.size().unwrap(), (100, 100));
    }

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
