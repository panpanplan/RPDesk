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
    /// 当前显示器支持的 OS 分辨率模式（由 displayctl 枚举，切换屏幕/分辨率后刷新）。
    modes: std::sync::Mutex<Vec<rd_protocol::DisplayMode>>,
    /// OS 分辨率切换成功后的活动尺寸覆盖；None 时使用 displays 中的枚举尺寸。
    active_size: std::sync::Mutex<Option<(u32, u32)>>,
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
        Ok(Self {
            displays,
            state: std::sync::Mutex::new(SelectionState {
                active, requested: active, revision: 0, error: None,
            }),
            modes: std::sync::Mutex::new(Vec::new()),
            active_size: std::sync::Mutex::new(None),
        })
    }

    pub fn active(&self) -> DisplayInfo {
        let mut display = self.displays[self.state.lock().unwrap().active].clone();
        if let Some((width, height)) = *self.active_size.lock().unwrap() {
            display.width = width;
            display.height = height;
        }
        display
    }

    /// 当前活动显示器的 OS 分辨率模式快照。
    pub fn modes(&self) -> Vec<rd_protocol::DisplayMode> {
        self.modes.lock().unwrap().clone()
    }

    /// 枚举完成后写入模式列表，并推进 revision 让会话循环下发新的 display_state。
    pub fn set_modes(&self, modes: Vec<rd_protocol::DisplayMode>) {
        *self.modes.lock().unwrap() = modes;
        self.state.lock().unwrap().revision += 1;
    }

    /// OS 分辨率切换成功后的一次性提交：更新活动尺寸、刷新模式列表并清除错误，
    /// 只推进一次 revision，避免观看端连续收到两条 display_state 而重建两遍下拉。
    pub fn commit_display_mode(
        &self,
        width: u32,
        height: u32,
        modes: Vec<rd_protocol::DisplayMode>,
    ) {
        *self.modes.lock().unwrap() = modes;
        *self.active_size.lock().unwrap() = Some((width, height));
        let mut state = self.state.lock().unwrap();
        state.error = None;
        state.revision += 1;
    }

    /// OS 分辨率切换/枚举失败：把错误挂到下一次 display_state 下发给观看端。
    pub fn set_mode_error(&self, error: String) {
        let mut state = self.state.lock().unwrap();
        state.error = Some(error);
        state.revision += 1;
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
        let mut displays = self.displays.clone();
        if let Some((width, height)) = *self.active_size.lock().unwrap() {
            displays[state.active].width = width;
            displays[state.active].height = height;
        }
        (state.revision, displays, self.displays[state.active].key.clone(), state.error.clone())
    }

    fn pending(&self) -> Option<usize> {
        let state = self.state.lock().unwrap();
        (state.active != state.requested).then_some(state.requested)
    }

    fn complete(&self, index: usize, error: Option<String>) {
        let changed = {
            let mut state = self.state.lock().unwrap();
            let changed = error.is_none() && state.active != index;
            if error.is_none() { state.active = index; }
            if state.requested == index {
                state.requested = state.active;
                state.error = error;
            }
            state.revision += 1;
            changed
        };
        // 切到另一台显示器后，旧显示器的分辨率覆盖不再适用。
        if changed {
            *self.active_size.lock().unwrap() = None;
        }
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

/// RGBA8 缩放到指定（通常为偶数）尺寸。远控视频帧率的关键路径。
///
/// 滤波核按缩放比自适应（release 实测 1920x1080→1280x720）：
/// - 轻量下采样（ratio ≥ 0.7，如 1440p→1080p=0.75）：Bilinear 约 2.5ms，
///   比固定 Lanczos3（约 4.7ms；1440p 输入约 8.9ms）快近一倍，文字差异肉眼难辨；
/// - 中等缩放（0.4 ≤ ratio < 0.7，如 1080p→720p=0.67）：CatmullRom 约 3.5ms，
///   保留屏幕文字锐度；
/// - 剧烈下采样（ratio < 0.4，如 4K→720p）或任意放大：仍用 Lanczos3 抗混叠/锐化。
/// 失败时回退 `image` 的 Triangle，保证任何环境下可用。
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

fn resize_filter_for(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> fast_image_resize::FilterType {
    use fast_image_resize::FilterType;
    let ratio = (dst_w as f64 / src_w.max(1) as f64).min(dst_h as f64 / src_h.max(1) as f64);
    if (0.7..=1.0).contains(&ratio) {
        FilterType::Bilinear
    } else if (0.4..0.7).contains(&ratio) {
        FilterType::CatmullRom
    } else {
        FilterType::Lanczos3
    }
}

fn resize_rgba_fir(src: &RgbaImage, dst_w: u32, dst_h: u32) -> Result<RgbaImage, String> {
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{PixelType, ResizeAlg, ResizeOptions, Resizer};

    let (sw, sh) = (src.width(), src.height());
    let mut dst_image = Image::new(dst_w, dst_h, PixelType::U8x4);
    let filter = resize_filter_for(sw, sh, dst_w, dst_h);
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter));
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

/// 采集分项计时窗口（微秒累计）：区分底层抓屏（xcap/DXGI）与缩放/尺寸转换，
/// 供视频线程每 5s 报告定位瓶颈——抓屏慢指向系统/虚拟化采集，缩放慢指向分辨率策略。
///
/// 由采集线程写入、同一视频线程在报告时 `take_avg_ms` 清零；用原子类型是因为
/// `QualityCapture` 与统计器各自持有一个 `Arc` 副本。
#[derive(Default)]
pub struct CaptureTimings {
    grab_sum_us: std::sync::atomic::AtomicU64,
    grab_count: std::sync::atomic::AtomicU64,
    resize_sum_us: std::sync::atomic::AtomicU64,
    resize_count: std::sync::atomic::AtomicU64,
}

impl CaptureTimings {
    pub fn record(&self, grab: std::time::Duration, resize: std::time::Duration) {
        use std::sync::atomic::Ordering::Relaxed;
        self.grab_sum_us.fetch_add(grab.as_micros() as u64, Relaxed);
        self.grab_count.fetch_add(1, Relaxed);
        self.resize_sum_us.fetch_add(resize.as_micros() as u64, Relaxed);
        self.resize_count.fetch_add(1, Relaxed);
    }

    /// 取出本窗口平均 `(grab_ms, resize_ms)` 并清零累计。
    pub fn take_avg_ms(&self) -> (f64, f64) {
        use std::sync::atomic::Ordering::Relaxed;
        let grab_sum = self.grab_sum_us.swap(0, Relaxed);
        let grab_n = self.grab_count.swap(0, Relaxed);
        let resize_sum = self.resize_sum_us.swap(0, Relaxed);
        let resize_n = self.resize_count.swap(0, Relaxed);
        let grab_ms = if grab_n > 0 { grab_sum as f64 / grab_n as f64 / 1000.0 } else { 0.0 };
        let resize_ms = if resize_n > 0 { resize_sum as f64 / resize_n as f64 / 1000.0 } else { 0.0 };
        (grab_ms, resize_ms)
    }
}

/// 画质档位由会话控制消息更新。高档使用显示器原生尺寸。
///
/// `resolution` 为会话级「远程分辨率」锁定：打包 `(width << 32) | height`，
/// 0 表示不锁定（跟随画质档位/弱网自适应）。OS 显示模式切换成功后写入锁定值，
/// 使采集输出严格跟随被控端当前分辨率，而不是被均衡档放大回 1080p。
pub struct QualityCapture<C> {
    inner: C,
    quality: std::sync::Arc<std::sync::atomic::AtomicU32>,
    resolution: std::sync::Arc<std::sync::atomic::AtomicU64>,
    timings: Option<Arc<CaptureTimings>>,
}

impl<C: Capture> QualityCapture<C> {
    pub fn new(
        inner: C,
        quality: std::sync::Arc<std::sync::atomic::AtomicU32>,
        resolution: std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        Self { inner, quality, resolution, timings: None }
    }

    /// 注入采集分项计时器（抓屏/缩放），供视频统计周期报告。
    pub fn with_timings(mut self, timings: Arc<CaptureTimings>) -> Self {
        self.timings = Some(timings);
        self
    }

    fn dimensions(&self, native: (u32, u32)) -> (u32, u32) {
        effective_dimensions(
            self.resolution.load(std::sync::atomic::Ordering::Relaxed),
            self.quality.load(std::sync::atomic::Ordering::Relaxed),
            native,
        )
    }
}

/// 根据分辨率锁定/画质档位与采集器原生尺寸推导实际输出尺寸（偶数对齐）。
///
/// `locked` 打包为 `(width << 32) | height`，0 表示未锁定；`quality` 语义：
/// 0=流畅 720p，2=原画（原生分辨率），其余=均衡 1080p。锁定值超过原生尺寸时
/// 钳制到原生偶数尺寸，避免对小屏无意义上采样。采集尺寸查询与 host 码率天花板
/// 共用此函数，保证两边对“实际编码分辨率”的判断一致。
pub fn effective_dimensions(locked: u64, quality: u32, native: (u32, u32)) -> (u32, u32) {
    if locked != 0 {
        let width = ((locked >> 32) as u32) & !1;
        let height = (locked as u32) & !1;
        if width >= 2 && height >= 2 {
            // 切换瞬间底层采集可能仍报旧尺寸：仅在锁定值超过原生尺寸时钳制，
            // 避免对小屏做无意义上采样；正常情况下锁定值就等于新模式尺寸。
            let width = width.min(native.0 & !1).max(2);
            let height = height.min(native.1 & !1).max(2);
            return (width, height);
        }
    }
    match quality {
        0 => (1280, 720),
        2 => (native.0 & !1, native.1 & !1),
        _ => (1920, 1080),
    }
}

/// 按实际编码分辨率给出 BWE 目标码率天花板（屏幕内容 30fps 经验梯），
/// 并以调用方硬上限 `hard_max` 封顶。
///
/// 720p 及以下不应套用 1080p 的 8Mbps 上限：弱网估计偏高时过宽的上限会让编码器
/// 长期过冲、挤占延迟预算。这里只收紧高端；实际目标仍由 BWE 估计与码率下限决定。
pub fn bitrate_ceiling_for_dimensions(width: u32, height: u32, hard_max: u32) -> u32 {
    let pixels = width as u64 * height as u64;
    let ladder = if pixels <= 1280 * 720 {
        4_000_000
    } else if pixels <= 1920 * 1080 {
        8_000_000
    } else if pixels <= 2560 * 1440 {
        12_000_000
    } else {
        16_000_000
    };
    ladder.min(hard_max)
}

impl<C: Capture> Capture for QualityCapture<C> {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        Ok(self.dimensions(self.inner.size()?))
    }

    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        let grab_start = std::time::Instant::now();
        let img = self.inner.capture()?;
        let grab = grab_start.elapsed();

        let resize_start = std::time::Instant::now();
        let (w, h) = self.dimensions((img.width(), img.height()));
        let out = if (img.width(), img.height()) == (w, h) {
            Ok(img)
        } else {
            Ok(Arc::new(resize_rgba(&img, w, h)))
        };
        if let Some(timings) = &self.timings {
            timings.record(grab, resize_start.elapsed());
        }
        out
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

/// 把可能带 stride 行尾填充的帧缓冲逐行紧凑拷贝进 `dst`（RGBA/BGRA 均为 4BPP）。
///
/// DXGI/WGC 给的 `row_pitch` 常大于 `width*bpp`；此函数替代
/// `FrameBuffer::as_nopadding_buffer` + `to_vec()` 的“去填充拷贝 + 整帧再拷贝”
/// 双拷贝：直接写入最终拥有的像素 Vec。`dst` 已有足够容量/长度时复用其分配
/// （配合 DXGI 回调里的旧帧缓冲回收，可消除每帧 ~8MB 的重新分配与缺页）。
///
/// 源长度不足、尺寸溢出时返回 `false` 且不越界。
pub fn copy_packed_rows(
    src: &[u8],
    width: usize,
    height: usize,
    row_pitch: usize,
    bpp: usize,
    dst: &mut Vec<u8>,
) -> bool {
    let Some(row_bytes) = width.checked_mul(bpp) else { return false };
    let Some(frame_size) = row_bytes.checked_mul(height) else { return false };
    let last_row_offset = row_pitch.checked_mul(height.saturating_sub(1)).unwrap_or(usize::MAX);
    let Some(needed_src) = last_row_offset.checked_add(row_bytes) else { return false };
    if src.len() < needed_src {
        return false;
    }
    if dst.len() != frame_size {
        dst.resize(frame_size, 0);
    }
    if row_pitch == row_bytes {
        dst.copy_from_slice(&src[..frame_size]);
    } else {
        for y in 0..height {
            let src_start = y * row_pitch;
            let dst_start = y * row_bytes;
            dst[dst_start..dst_start + row_bytes]
                .copy_from_slice(&src[src_start..src_start + row_bytes]);
        }
    }
    true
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
    }

    impl GraphicsCaptureApiHandler for Handler {
        type Flags = LatestFrame;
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
            let (w_us, h_us) = (w as usize, h as usize);

            // 丢旧保新前尝试回收旧帧的像素 Vec：若旧 Arc 仅剩 latest 槽一个属主，
            // 说明编码流水线已释放，可复用其 ~w*h*4 字节分配；仍被占用则原样放回，
            // 随最后一个 Arc 正常释放（回收命中率取决于生产/消费节奏，不影响正确性）。
            let recycled = {
                let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
                match slot.take() {
                    Some(old) => match Arc::try_unwrap(old) {
                        Ok(img) => Some(img.into_raw()),
                        Err(shared) => {
                            *slot = Some(shared);
                            None
                        }
                    },
                    None => None,
                }
            };
            let mut storage = recycled.unwrap_or_default();

            // buffer() 完成 GPU→staging 拷贝与 map；as_raw_buffer 给出含 stride
            // 填充的映射内存。单次紧凑拷贝直接写入最终像素 Vec，取代历史的
            // as_nopadding_buffer(去填充) + to_vec(整帧再拷贝) 双拷贝。
            let mut buf = match frame.buffer() {
                Ok(buf) => buf,
                Err(e) => {
                    eprintln!("dxgi: frame buffer error, skip frame: {e}");
                    return Ok(());
                }
            };
            let pitch = buf.row_pitch() as usize;
            let raw = buf.as_raw_buffer();
            if !super::copy_packed_rows(raw, w_us, h_us, pitch, 4, &mut storage) {
                eprintln!("dxgi: frame buffer too small ({w}x{h}, pitch={pitch}), skip frame");
                return Ok(());
            }
            let Some(img) = RgbaImage::from_raw(w, h, storage) else {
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
        use std::sync::{Arc, atomic::{AtomicU32, AtomicU64, Ordering}};
        let quality = Arc::new(AtomicU32::new(1));
        let resolution = Arc::new(AtomicU64::new(0));
        let capture = QualityCapture::new(FixedCapture, quality.clone(), resolution.clone());
        assert_eq!(capture.size().unwrap(), (1920, 1080));
        quality.store(0, Ordering::Relaxed);
        assert_eq!(capture.size().unwrap(), (1280, 720));
        quality.store(2, Ordering::Relaxed);
        assert_eq!(capture.size().unwrap(), (100, 100));
    }

    #[test]
    fn resolution_lock_overrides_quality_tier() {
        use std::sync::{Arc, atomic::{AtomicU32, AtomicU64, Ordering}};
        let quality = Arc::new(AtomicU32::new(1)); // 均衡档默认会放大到 1920x1080
        let resolution = Arc::new(AtomicU64::new(((1280u64) << 32) | 720));
        let capture = QualityCapture::new(FixedCapture, quality.clone(), resolution);
        // 锁定 1280x720，但 FixedCapture 原生只有 100x100：钳制到原生偶数尺寸。
        assert_eq!(capture.size().unwrap(), (100, 100));

        struct HdCapture;
        impl Capture for HdCapture {
            fn size(&self) -> Result<(u32, u32), CaptureError> { Ok((1920, 1080)) }
            fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
                Ok(Arc::new(RgbaImage::from_pixel(1920, 1080, image::Rgba([0, 0, 0, 255]))))
            }
        }
        let quality2 = Arc::new(AtomicU32::new(1));
        let lock = Arc::new(AtomicU64::new(((1280u64) << 32) | 720));
        let hd = QualityCapture::new(HdCapture, quality2, lock.clone());
        assert_eq!(hd.size().unwrap(), (1280, 720));
        lock.store(0, Ordering::Relaxed);
        assert_eq!(hd.size().unwrap(), (1920, 1080));
    }

    #[test]
    fn effective_dimensions_follows_lock_and_quality() {
        // 未锁定：画质档位固定输出。
        assert_eq!(effective_dimensions(0, 0, (1920, 1080)), (1280, 720));
        assert_eq!(effective_dimensions(0, 1, (1920, 1080)), (1920, 1080));
        assert_eq!(effective_dimensions(0, 2, (1366, 768)), (1366, 768));
        // 原画档对奇数原生尺寸向下做偶数对齐。
        assert_eq!(effective_dimensions(0, 2, (1367, 769)), (1366, 768));
        // 锁定优先于画质档位。
        let lock = (1280u64 << 32) | 720;
        assert_eq!(effective_dimensions(lock, 2, (1920, 1080)), (1280, 720));
        // 锁定值超过原生尺寸时钳制到原生偶数尺寸。
        assert_eq!(effective_dimensions(lock, 2, (100, 100)), (100, 100));
        // 非法锁定值（宽或高 <2）回退到画质档位。
        let bad_lock = (1u64 << 32) | 1;
        assert_eq!(effective_dimensions(bad_lock, 0, (1920, 1080)), (1280, 720));
    }

    #[test]
    fn bitrate_ceiling_tracks_resolution_ladder() {
        // 720p 及以下：4M 档。
        assert_eq!(bitrate_ceiling_for_dimensions(1280, 720, 8_000_000), 4_000_000);
        assert_eq!(bitrate_ceiling_for_dimensions(640, 480, 8_000_000), 4_000_000);
        // 1080p：8M 档（与原硬上限一致）。
        assert_eq!(bitrate_ceiling_for_dimensions(1920, 1080, 8_000_000), 8_000_000);
        // 1440p：12M 档，但调用方 8M 硬上限仍然封顶（不放松既有上限）。
        assert_eq!(bitrate_ceiling_for_dimensions(2560, 1440, 8_000_000), 8_000_000);
        assert_eq!(bitrate_ceiling_for_dimensions(2560, 1440, 20_000_000), 12_000_000);
        // 4K：16M 档。
        assert_eq!(bitrate_ceiling_for_dimensions(3840, 2160, 20_000_000), 16_000_000);
    }

    #[test]
    fn copy_packed_rows_removes_stride_padding() {
        // 4x2 RGBA，pitch=20：每行 16 字节像素 + 4 字节填充。
        let mut src = Vec::new();
        for y in 0..2u8 {
            for x in 0..4u8 {
                src.extend_from_slice(&[y * 10 + x, 1, 2, 3]);
            }
            src.extend_from_slice(&[0xEE; 4]); // 行尾填充
        }
        let mut dst = vec![0xAA; 3]; // 长度不符时应 resize 覆盖
        assert!(copy_packed_rows(&src, 4, 2, 20, 4, &mut dst));
        assert_eq!(dst.len(), 32);
        assert_eq!(&dst[..4], &[0, 1, 2, 3]);
        // 第二行紧凑拼接到偏移 16（旧实现会跳过 pitch 中的 4 字节填充）。
        assert_eq!(&dst[16..20], &[10, 1, 2, 3]);
        assert!(dst.iter().all(|&b| b != 0xEE));

        // 无填充（pitch == row_bytes）：整段直拷。
        let tight: Vec<u8> = (0..32).collect();
        let mut dst2 = Vec::new();
        assert!(copy_packed_rows(&tight, 4, 2, 16, 4, &mut dst2));
        assert_eq!(dst2, tight);

        // 源缓冲不足时返回 false 且不越界。
        assert!(!copy_packed_rows(&src[..30], 4, 2, 20, 4, &mut dst2));
    }

    #[test]
    fn copy_packed_rows_reuses_existing_allocation() {
        let src = vec![7u8; 8]; // 2x1 RGBA，pitch=8 无填充
        let mut dst = Vec::with_capacity(64);
        dst.resize(8, 0);
        let cap_before = dst.capacity();
        assert!(copy_packed_rows(&src, 2, 1, 8, 4, &mut dst));
        assert_eq!(dst, vec![7u8; 8]);
        assert_eq!(dst.capacity(), cap_before, "same-size frame must not reallocate");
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
