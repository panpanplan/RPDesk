use std::sync::Arc;

use image::RgbaImage;
use xcap::Monitor;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no monitor found")]
    NoMonitor,
    #[error("xcap: {0}")]
    Xcap(String),
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DisplayInfo {
    pub key: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

fn display_key(monitor: &Monitor) -> Result<String, CaptureError> {
    #[cfg(target_os = "windows")]
    let key = monitor.name();
    #[cfg(not(target_os = "windows"))]
    let key = monitor.id().map(|id| id.to_string());
    key.map_err(|e| CaptureError::Xcap(e.to_string()))
}

fn display_error(error: impl std::fmt::Display) -> CaptureError {
    CaptureError::Xcap(error.to_string())
}

pub fn displays() -> Result<Vec<DisplayInfo>, CaptureError> {
    let monitors = Monitor::all().map_err(|e| CaptureError::Xcap(e.to_string()))?;
    monitors.iter().map(|m| {
        Ok(DisplayInfo {
            key: display_key(m)?, name: m.friendly_name().or_else(|_| m.name()).map_err(display_error)?,
            x: m.x().map_err(display_error)?, y: m.y().map_err(display_error)?,
            width: m.width().map_err(display_error)?, height: m.height().map_err(display_error)?, primary: m.is_primary().map_err(display_error)?,
        })
    }).collect()
}

pub fn select_display(key: Option<&str>) -> Result<DisplayInfo, CaptureError> {
    let monitors = displays()?;
    match key {
        Some(key) => monitors.into_iter().find(|m| m.key == key),
        None => monitors.into_iter().find(|m| m.primary),
    }.ok_or(CaptureError::NoMonitor)
}

/// Session-local display list and the capture thread's requested selection.
pub struct DisplaySelection {
    displays: Vec<DisplayInfo>,
    state: std::sync::Mutex<SelectionState>,
}

struct SelectionState {
    active: usize,
    requested: usize,
    revision: u64,
    error: Option<String>,
}

impl DisplaySelection {
    pub fn new(displays: Vec<DisplayInfo>, key: Option<&str>) -> Result<Self, CaptureError> {
        let active = displays.iter().position(|d| match key {
            Some(key) => d.key == key,
            None => d.primary,
        }).ok_or(CaptureError::NoMonitor)?;
        Ok(Self { displays, state: std::sync::Mutex::new(SelectionState {
            active, requested: active, revision: 0, error: None,
        }) })
    }

    pub fn active(&self) -> DisplayInfo {
        self.displays[self.state.lock().unwrap().active].clone()
    }

    pub fn request(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(index) = self.displays.iter().position(|d| d.key == key) {
            state.requested = index;
            state.error = None;
            if index == state.active { state.revision += 1; }
        } else {
            state.error = Some("屏幕不可用".into());
            state.revision += 1;
        }
    }

    pub fn snapshot(&self) -> (u64, Vec<DisplayInfo>, String, Option<String>) {
        let state = self.state.lock().unwrap();
        (state.revision, self.displays.clone(), self.displays[state.active].key.clone(), state.error.clone())
    }

    fn pending(&self) -> Option<usize> {
        let state = self.state.lock().unwrap();
        (state.active != state.requested).then_some(state.requested)
    }

    fn complete(&self, index: usize, error: Option<String>) {
        let mut state = self.state.lock().unwrap();
        if error.is_none() { state.active = index; }
        if state.requested == index {
            state.requested = state.active;
            state.error = error;
        }
        state.revision += 1;
    }
}

fn capture_display(display: &DisplayInfo) -> Result<Box<dyn Capture>, CaptureError> {
    #[cfg(windows)]
    if display.primary {
        if let Ok(capture) = DxgiCapture::primary() { return Ok(Box::new(capture)); }
    }
    Ok(Box::new(XcapCapture::for_display(&display.key)?))
}

/// Created and used on the capture thread because platform monitor handles are not Send.
pub struct SwitchingCapture {
    inner: Box<dyn Capture>,
    selection: std::sync::Arc<DisplaySelection>,
    keyframe: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl SwitchingCapture {
    pub fn new(selection: std::sync::Arc<DisplaySelection>, keyframe: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<Self, CaptureError> {
        let inner = capture_display(&selection.active())?;
        Ok(Self { inner, selection, keyframe })
    }
}

impl Capture for SwitchingCapture {
    fn size(&self) -> Result<(u32, u32), CaptureError> { self.inner.size() }

    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        if let Some(index) = self.selection.pending() {
            match capture_display(&self.selection.displays[index]).and_then(|mut capture| {
                let frame = capture.capture()?;
                Ok((capture, frame))
            }) {
                Ok((capture, frame)) => {
                    self.inner = capture;
                    self.selection.complete(index, None);
                    self.keyframe.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Ok(frame);
                }
                Err(error) => self.selection.complete(index, Some(error.to_string())),
            }
        }
        self.inner.capture()
    }
}

/// 注意：xcap 的 Monitor 含平台句柄，不是 Send——捕获器必须在使用它的线程内创建。
pub trait Capture {
    fn size(&self) -> Result<(u32, u32), CaptureError>;
    /// 返回共享帧（Arc）：后端可直接交出内部最新帧，视频链路在缩放/编码前避免整帧深拷。
    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError>;
}

/// RGBA8 缩放到指定（通常为偶数）尺寸。远控视频帧率的关键路径：`image` 的 Triangle
/// 通用卷积在 2560x1440→1920x1080 的 release 构建下约 139ms/帧（占整帧 66%）；
/// 改用 fast_image_resize 的 SIMD 卷积（Lanczos3，对屏幕文字更锐利），失败时回退
/// Triangle，保证任何环境下可用。
pub fn resize_rgba(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    if src.width() == dst_w && src.height() == dst_h {
        return src.clone();
    }
    match resize_rgba_fir(src, dst_w, dst_h) {
        Ok(img) => img,
        Err(error) => {
            eprintln!("capture: fast_image_resize failed ({error}), fallback to Triangle");
            image::imageops::resize(src, dst_w, dst_h, image::imageops::FilterType::Triangle)
        }
    }
}

fn resize_rgba_fir(src: &RgbaImage, dst_w: u32, dst_h: u32) -> Result<RgbaImage, String> {
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

    let (sw, sh) = (src.width(), src.height());
    let mut dst_image = Image::new(dst_w, dst_h, PixelType::U8x4);
    // Lanczos3 在 AVX2/SSE4 下仍是个位数毫秒，且对屏幕文字/细线比 Bilinear 更锐利。
    let options =
        ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    let mut resizer = Resizer::new();

    // 零拷贝借用源帧（ImageRef 只持有 &[u8]）；仅当源缓冲对齐不满足要求时退化为一次拷贝。
    match ImageRef::new(sw, sh, src.as_raw(), PixelType::U8x4) {
        Ok(src_view) => {
            resizer
                .resize(&src_view, &mut dst_image, Some(&options))
                .map_err(|e| e.to_string())?;
        }
        Err(_) => {
            let src_image = Image::from_vec_u8(sw, sh, src.as_raw().clone(), PixelType::U8x4)
                .map_err(|e| e.to_string())?;
            resizer
                .resize(&src_image, &mut dst_image, Some(&options))
                .map_err(|e| e.to_string())?;
        }
    }
    RgbaImage::from_raw(dst_w, dst_h, dst_image.into_vec())
        .ok_or_else(|| "resized buffer has invalid length".to_string())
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

    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        let img = self.inner.capture()?;
        let (w, h) = self.dimensions((img.width(), img.height()));
        if (img.width(), img.height()) == (w, h) {
            Ok(img)
        } else {
            Ok(Arc::new(resize_rgba(&img, w, h)))
        }
    }
}

/// trait 对象支持：视频线程用 Box<dyn Capture> 擦除 DXGI/xcap 后端类型。
impl Capture for Box<dyn Capture> {
    fn size(&self) -> Result<(u32, u32), CaptureError> { (**self).size() }
    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> { (**self).capture() }
}

pub struct XcapCapture {
    monitor: Monitor,
}

impl XcapCapture {
    pub fn primary() -> Result<Self, CaptureError> {
        let key = select_display(None)?.key;
        Self::for_display(&key)
    }

    pub fn for_display(key: &str) -> Result<Self, CaptureError> {
        let monitors = Monitor::all().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let monitor = monitors.into_iter().find(|m| display_key(m).is_ok_and(|k| k == key)).ok_or(CaptureError::NoMonitor)?;
        Ok(Self { monitor })
    }
}

impl Capture for XcapCapture {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        let w = self.monitor.width().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let h = self.monitor.height().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        Ok((w, h))
    }

    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        self.monitor
            .capture_image()
            .map(Arc::new)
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

    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        let img = self.inner.capture()?;
        if (img.width(), img.height()) == self.target {
            return Ok(img);
        }
        Ok(Arc::new(image::imageops::resize(
            img.as_ref(),
            self.target.0,
            self.target.1,
            image::imageops::FilterType::Triangle,
        )))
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

        fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
            // 带超时等待首帧；捕获线程死亡（锁屏/桌面切换等）立即返 Err，不挂死也不返回陈旧帧
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(ctrl) = self._ctrl.as_ref() {
                    if ctrl.is_finished() {
                        return Err(CaptureError::Xcap("capture thread finished".into()));
                    }
                }
                // 锁内 clone Arc（O(1)）直接交出共享帧，不再每帧深拷 8MB；
                // 编码器只读该帧，后台回调到达的新帧会放进新的 Arc，互不影响。
                let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(img) = latest {
                    return Ok(img);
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
    fn display_selection_preserves_active_on_failure() {
        let displays = vec![
            DisplayInfo { key: "a".into(), name: "A".into(), x: 0, y: 0, width: 1920, height: 1080, primary: true },
            DisplayInfo { key: "b".into(), name: "B".into(), x: -1080, y: 0, width: 1080, height: 1920, primary: false },
        ];
        let selection = DisplaySelection::new(displays, None).unwrap();
        selection.request("b");
        assert_eq!(selection.pending(), Some(1));
        selection.complete(1, Some("capture failed".into()));
        assert_eq!(selection.active().key, "a");
        assert_eq!(selection.pending(), None);
        assert!(selection.snapshot().3.is_some());
        selection.request("b");
        selection.complete(1, None);
        assert_eq!(selection.active().x, -1080);
        selection.request("missing");
        assert_eq!(selection.active().key, "b");
        assert!(selection.snapshot().3.is_some());
    }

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
        fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
            Ok(Arc::new(RgbaImage::from_pixel(100, 100, image::Rgba([1, 2, 3, 255]))))
        }
    }

    #[test]
    fn scaled_capture_resizes_to_target() {
        let mut cap = ScaledCapture::new(FixedCapture, (50, 40));
        assert_eq!(cap.size().unwrap(), (50, 40));
        let img = cap.capture().unwrap();
        assert_eq!((img.width(), img.height()), (50, 40));
    }

    #[test]
    fn fast_resize_outputs_requested_dimensions() {
        let src = RgbaImage::from_pixel(80, 60, image::Rgba([10, 20, 30, 255]));
        let dst = resize_rgba(&src, 40, 30);
        assert_eq!((dst.width(), dst.height()), (40, 30));
        // 同尺寸走快速克隆路径，尺寸保持不变
        let same = resize_rgba(&src, 80, 60);
        assert_eq!((same.width(), same.height()), (80, 60));
    }
}
