use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::capture::Capture;
use crate::encode::VideoEncoder;
use image::RgbaImage;

/// 周期兜底关键帧间隔：关键帧主要由接收端 PLI/FIR（str0m KeyframeRequest）、
/// 切屏和分辨率/编码器重建触发。定时 IDR 只作为关键帧请求丢失时的恢复安全网；
/// 此前 2s 一次会在 1080p 下周期性注入 50–200KB 大帧，造成码率尖峰与画质脉冲。
const FALLBACK_KEYFRAME_INTERVAL: Duration = Duration::from_secs(10);

/// 码率应用闸门：BWE 估计频繁小幅波动，而软件编码器 `set_bitrate` 会重建编码器并
/// 顺带产生 IDR。这里做迟滞（相对变化阈值）+ 节流（最小应用间隔），但对剧烈变化
/// （如带宽骤降）立即响应，避免弱网下“估计抖动→重建→IDR 洪峰→更卡”的正反馈。
struct BitrateGate {
    applied: u32,
    last_apply: Instant,
    hysteresis: f64,
    min_interval: Duration,
    fast_change: f64,
}

impl BitrateGate {
    fn new(initial: u32) -> Self {
        Self {
            applied: initial,
            last_apply: Instant::now(),
            hysteresis: 0.15,
            min_interval: Duration::from_secs(1),
            fast_change: 0.40,
        }
    }

    /// 输入最新目标码率，返回真正应写入编码器的码率；None 表示忽略本次抖动。
    fn consider(&mut self, target: u32, now: Instant) -> Option<u32> {
        if target == 0 || target == self.applied {
            return None;
        }
        let ratio = if self.applied == 0 {
            1.0
        } else {
            (target as f64 - self.applied as f64).abs() / self.applied as f64
        };
        let urgent = ratio >= self.fast_change;
        let due = now.saturating_duration_since(self.last_apply) >= self.min_interval;
        if ratio >= self.hysteresis && (urgent || due) {
            self.applied = target;
            self.last_apply = now;
            Some(target)
        } else {
            None
        }
    }

    /// 编码器以指定码率重建后同步基准，避免把当前码率误判为变化再次重建。
    /// 仅 Windows MF 分辨率/档位重建路径调用；非 Windows 构建由单元测试覆盖。
    #[allow(dead_code)]
    fn reset(&mut self, applied: u32) {
        self.applied = applied;
        self.last_apply = Instant::now();
    }
}

/// 自适应决策输出：effective 画质档（供 QualityCapture 映射分辨率）与帧率上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptDecision {
    pub quality: u32,
    pub fps: u32,
}

// 降档需持续的弱网证据时间，避免单次 BWE 抖动误降。
const DEGRADE_CONFIRM: Duration = Duration::from_secs(2);
// 恢复要求更高水位持续更久（迟滞），避免在阈值附近反复重建编码器/切换分辨率。
const RECOVER_CONFIRM: Duration = Duration::from_secs(5);
// 两次档位变化的最小驻留时间。
const LEVEL_DWELL: Duration = Duration::from_secs(3);
// 单个 250ms tick 内 video_tx 满丢帧达到该数（通道容量 4）视为发送侧拥塞。
const DROP_BAD_TICK: u64 = 4;

/// 弱网自适应状态机（纯逻辑，时间由调用方注入，便于单测）。
///
/// 手动画质是“上限”：level 0 输出手动档；自动降档沿
/// `原生/1080p30 → 1080p（仅手动 High 会经过）→ 720p30 → 720p15` 递进，
/// 恢复时要求 BWE 超过当前档降档线一截并持续更久。
pub struct AdaptiveController {
    level: u8,
    manual: u32,
    base_fps: u32,
    bad_since: Option<Instant>,
    good_since: Option<Instant>,
    last_change: Instant,
    last_dropped_total: u64,
}

impl AdaptiveController {
    pub fn new(manual: u32, base_fps: u32, now: Instant) -> Self {
        Self {
            level: 0,
            manual,
            base_fps: base_fps.max(1),
            bad_since: None,
            good_since: None,
            last_change: now,
            last_dropped_total: 0,
        }
    }

    pub fn decision(&self) -> AdaptDecision {
        Self::decision_for(self.level, self.manual, self.base_fps)
    }

    fn decision_for(level: u8, manual: u32, base_fps: u32) -> AdaptDecision {
        // 手动 Smooth(0) 本身就是 720p15，自动逻辑不得超过用户选择的帧率。
        let manual_fps = if manual == 0 { 15 } else { base_fps };
        match level {
            0 => AdaptDecision { quality: manual, fps: manual_fps },
            // High 手动档先降到 1080p；默认 Balanced(1) 下该档与 level 0 同决策，步进时跳过。
            1 => AdaptDecision { quality: manual.min(1), fps: manual_fps },
            2 => AdaptDecision { quality: 0, fps: manual_fps },
            _ => AdaptDecision { quality: 0, fps: manual_fps.min(15) },
        }
    }

    /// 手动档变化：自动降级状态全部复位，立即回到用户选择的上限档。
    pub fn set_manual(&mut self, manual: u32, now: Instant) -> AdaptDecision {
        if manual != self.manual {
            self.manual = manual;
            self.level = 0;
            self.bad_since = None;
            self.good_since = None;
            self.last_change = now;
        }
        self.decision()
    }

    /// 当前档向上恢复所需的 BWE 水位（显著高于降档线，形成迟滞区间）。
    fn raise_threshold(d: AdaptDecision) -> u32 {
        match d {
            AdaptDecision { quality: 0, fps } if fps <= 15 => 1_600_000,
            AdaptDecision { quality: 0, .. } => 2_400_000,
            AdaptDecision { quality: 1, .. } => 4_000_000,
            _ => u32::MAX,
        }
    }

    fn after_change(&mut self, now: Instant) {
        self.last_change = now;
        self.bad_since = None;
        self.good_since = None;
    }

    /// 向下降一档；跳过与当前决策相同的空档（如 Balanced 下的 1080p 中间档）。
    fn step_down(&mut self, now: Instant) -> bool {
        let current = self.decision();
        let mut next = self.level;
        while next < 3 {
            next += 1;
            if Self::decision_for(next, self.manual, self.base_fps) != current {
                self.level = next;
                self.after_change(now);
                return true;
            }
        }
        self.level = 3;
        false
    }

    /// 向上恢复一档；同样跳过空档。
    fn step_up(&mut self, now: Instant) -> bool {
        let current = self.decision();
        let mut next = self.level;
        while next > 0 {
            next -= 1;
            if Self::decision_for(next, self.manual, self.base_fps) != current {
                self.level = next;
                self.after_change(now);
                return true;
            }
        }
        false
    }

    /// 输入最新 BWE（bps）与累计丢帧数，返回本 tick 应执行的决策（变化时调用方写共享原子）。
    pub fn observe(&mut self, bps: u32, dropped_total: u64, now: Instant) -> AdaptDecision {
        let drop_delta = dropped_total.saturating_sub(self.last_dropped_total);
        self.last_dropped_total = dropped_total;

        let current = self.decision();
        let bwe_bad = match current.quality {
            2 => bps < 2_500_000,
            1 => bps < 1_500_000,
            // 720p30：低于 1Mbps 再降帧率；720p15 为分辨率/帧率地板，不再因 BWE 降档。
            _ if current.fps >= 30 => bps < 1_000_000,
            _ => false,
        };
        let bad = bwe_bad || drop_delta >= DROP_BAD_TICK;
        let good = !bad && drop_delta == 0 && bps >= Self::raise_threshold(current);

        if bad {
            self.good_since = None;
            self.bad_since.get_or_insert(now);
        } else if good {
            self.bad_since = None;
            self.good_since.get_or_insert(now);
        } else {
            // 迟滞中间带：维持当前档，不累计升/降确认时间。
            self.bad_since = None;
            self.good_since = None;
        }

        if now.duration_since(self.last_change) >= LEVEL_DWELL {
            if let Some(since) = self.bad_since {
                if now.duration_since(since) >= DEGRADE_CONFIRM && self.step_down(now) {
                    return self.decision();
                }
            }
            if let Some(since) = self.good_since {
                if now.duration_since(since) >= RECOVER_CONFIRM && self.step_up(now) {
                    return self.decision();
                }
            }
        }
        current
    }
}

/// 启动自适应控制线程：250ms tick 驱动 [`AdaptiveController`]，把决策写入共享原子。
///
/// - `effective_quality` 供 `QualityCapture` 映射实际捕获分辨率；
/// - `fps_cap` 供软编视频循环决定 pacing；
/// - MF 硬编循环把 `effective_quality` 当作画质档读取，目标尺寸变化时自动重建编码器；
/// - `dropped_total` 由软编循环在 video_tx 满丢帧时累加。
pub fn spawn_adaptive_controller(
    stop: Arc<AtomicBool>,
    manual_quality: Arc<AtomicU32>,
    effective_quality: Arc<AtomicU32>,
    fps_cap: Arc<AtomicU32>,
    bitrate: Arc<AtomicU32>,
    dropped_total: Arc<AtomicU64>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("rd-adapt".to_string())
        .spawn(move || {
            let mut controller =
                AdaptiveController::new(manual_quality.load(Ordering::Relaxed), 30, Instant::now());
            let initial = controller.decision();
            effective_quality.store(initial.quality, Ordering::Relaxed);
            fps_cap.store(initial.fps, Ordering::Relaxed);
            let mut last_manual = manual_quality.load(Ordering::Relaxed);

            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                let now = Instant::now();
                let manual = manual_quality.load(Ordering::Relaxed);
                if manual != last_manual {
                    last_manual = manual;
                    controller.set_manual(manual, now);
                }
                let decision = controller.observe(
                    bitrate.load(Ordering::Relaxed),
                    dropped_total.load(Ordering::Relaxed),
                    now,
                );
                effective_quality.store(decision.quality, Ordering::Relaxed);
                fps_cap.store(decision.fps, Ordering::Relaxed);
            }
        })
        .expect("spawn rd-adapt thread")
}

/// 两条视频路径（软编 / Windows MF）共用的 5s 周期统计，便于被控侧无界面定位瓶颈。
///
/// 输出字段：实际出帧 fps、平均捕获耗时、平均编码/输入处理耗时、发送码率、
/// 关键帧请求次数、video_tx 满丢帧数。窗口计数每次报告后清零。
pub struct VideoStats {
    label: &'static str,
    last_report: Instant,
    frames: u64,
    bytes: u64,
    drops: u64,
    idr_requests: u64,
    captures: u64,
    capture_us: u128,
    processed: u64,
    process_us: u128,
    /// 采集线程生产了新帧但编码线程尚未取走，最新帧槽中的旧帧被覆盖的次数。
    skips: u64,
    timings: Option<Arc<crate::capture::CaptureTimings>>,
}

impl VideoStats {
    const REPORT_INTERVAL: Duration = Duration::from_secs(5);

    pub fn new(label: &'static str) -> Self {
        Self {
            label,
            last_report: Instant::now(),
            frames: 0,
            bytes: 0,
            drops: 0,
            idr_requests: 0,
            captures: 0,
            capture_us: 0,
            processed: 0,
            process_us: 0,
            skips: 0,
            timings: None,
        }
    }

    /// 接入采集分项计时器后，报告行用 grab/resize 替代合并的 cap。
    pub fn attach_timings(&mut self, timings: Arc<crate::capture::CaptureTimings>) {
        self.timings = Some(timings);
    }

    pub fn add_capture(&mut self, elapsed: Duration) {
        self.captures += 1;
        self.capture_us += elapsed.as_micros();
    }

    /// 软编为 encode()；MF 为 RGBA→NV12 + ProcessInput。
    pub fn add_process(&mut self, elapsed: Duration) {
        self.processed += 1;
        self.process_us += elapsed.as_micros();
    }

    pub fn add_output(&mut self, bytes: usize) {
        self.frames += 1;
        self.bytes += bytes as u64;
    }

    pub fn add_drop(&mut self) {
        self.drops += 1;
    }

    /// 采集/编码流水线深度 1 槽中旧帧被新帧覆盖（编码跟不上采集）。
    pub fn add_skip(&mut self, count: u64) {
        self.skips += count;
    }

    pub fn add_idr_request(&mut self) {
        self.idr_requests += 1;
    }

    /// 到期打印一行并复位窗口；未到期为空操作。
    pub fn maybe_report(&mut self, size: (u32, u32)) {
        let elapsed = self.last_report.elapsed();
        if elapsed < Self::REPORT_INTERVAL {
            return;
        }
        let secs = elapsed.as_secs_f64();
        let capture_ms = if self.captures > 0 {
            self.capture_us as f64 / self.captures as f64 / 1000.0
        } else {
            0.0
        };
        let process_ms = if self.processed > 0 {
            self.process_us as f64 / self.processed as f64 / 1000.0
        } else {
            0.0
        };
        // 注入分项计时时输出 grab（xcap/DXGI 抓屏）与 resize（缩放/尺寸转换）；
        // 未注入（如回环测试）则把整段 capture 耗时作为 cap 输出。
        let (grab_ms, resize_ms, split) = match &self.timings {
            Some(timings) => {
                let (grab, resize) = timings.take_avg_ms();
                (grab, resize, true)
            }
            None => (capture_ms, 0.0, false),
        };
        if split {
            eprintln!(
                "[video] {} {}x{} out {:.1} fps | grab {:.2} ms | resize {:.2} ms | enc {:.2} ms | {:.0} kbps | idr_req={} skip={} dropped={}",
                self.label,
                size.0,
                size.1,
                self.frames as f64 / secs,
                grab_ms,
                resize_ms,
                process_ms,
                self.bytes as f64 * 8.0 / secs / 1000.0,
                self.idr_requests,
                self.skips,
                self.drops,
            );
        } else {
            eprintln!(
                "[video] {} {}x{} out {:.1} fps | cap {:.2} ms | enc {:.2} ms | {:.0} kbps | idr_req={} skip={} dropped={}",
                self.label,
                size.0,
                size.1,
                self.frames as f64 / secs,
                capture_ms,
                process_ms,
                self.bytes as f64 * 8.0 / secs / 1000.0,
                self.idr_requests,
                self.skips,
                self.drops,
            );
        }
        self.last_report = Instant::now();
        self.frames = 0;
        self.bytes = 0;
        self.drops = 0;
        self.idr_requests = 0;
        self.captures = 0;
        self.capture_us = 0;
        self.processed = 0;
        self.process_us = 0;
        self.skips = 0;
    }
}

/// 编码+发送一级的共享状态：串行循环与采集/编码流水线共用完全相同的
/// 码率闸门、关键帧、统计与 bounded 丢帧语义，避免两份逻辑漂移。
struct EncodeStage<E> {
    encoder: E,
    stats: VideoStats,
    bitrate_gate: BitrateGate,
    last_key: Instant,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
    dropped_total: Arc<AtomicU64>,
}

impl<E: VideoEncoder> EncodeStage<E> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        encoder: E,
        bitrate: Arc<AtomicU32>,
        keyframe: Arc<AtomicBool>,
        video_tx: mpsc::Sender<Vec<u8>>,
        dropped_total: Arc<AtomicU64>,
        timings: Option<Arc<crate::capture::CaptureTimings>>,
    ) -> Self {
        let mut stats = VideoStats::new(encoder.backend_label());
        if let Some(timings) = timings {
            stats.attach_timings(timings);
        }
        Self {
            encoder,
            stats,
            bitrate_gate: BitrateGate::new(bitrate.load(Ordering::Relaxed)),
            last_key: Instant::now(),
            bitrate,
            keyframe,
            video_tx,
            dropped_total,
        }
    }

    /// 编码并发送一帧。`capture_elapsed` 为采集线程内抓屏耗时；`skips` 为流水线
    /// 最新帧槽被覆盖的累计跳帧数（串行路径传 0）。
    /// 返回 false 表示 video_tx 已关闭，调用方应退出。
    fn process(&mut self, img: &Arc<RgbaImage>, capture_elapsed: Duration, skips: u64) -> bool {
        self.stats.add_capture(capture_elapsed);
        let dims = (img.width(), img.height());

        let target = self.bitrate.load(Ordering::Relaxed);
        if let Some(applied) = self.bitrate_gate.consider(target, Instant::now()) {
            self.encoder.set_bitrate(applied);
        }
        if self.keyframe.swap(false, Ordering::Relaxed)
            || self.last_key.elapsed() > FALLBACK_KEYFRAME_INTERVAL
        {
            self.encoder.force_keyframe();
            self.stats.add_idr_request();
            self.last_key = Instant::now();
        }

        let encode_start = Instant::now();
        let alive = match self.encoder.encode(img) {
            Ok(data) if !data.is_empty() => {
                self.stats.add_process(encode_start.elapsed());
                let len = data.len();
                match self.video_tx.try_send(data) {
                    Ok(()) => {
                        self.stats.add_output(len);
                        true
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // 发送侧积压：丢帧保实时；累计计数供自适应控制器检测拥塞。
                        self.stats.add_drop();
                        self.dropped_total.fetch_add(1, Ordering::Relaxed);
                        true
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                }
            }
            Ok(_) => {
                self.stats.add_process(encode_start.elapsed());
                true
            }
            Err(_) => {
                self.stats.add_process(encode_start.elapsed());
                true
            }
        };
        self.stats.add_skip(skips);
        self.stats.maybe_report(dims);
        alive
    }
}

/// 串行视频循环（采集→编码同线程）。
///
/// 保留给 Windows MediaFoundation 硬编循环致命错误后的 OpenH264 回退路径：
/// 该路径的采集器已在当前线程创建（平台句柄 `!Send`），无法再移入流水线采集线程。
/// macOS VT 与常规软编路径使用 [`run_video_loop_pipelined`]。
pub fn run_video_loop<C: Capture, E: VideoEncoder>(
    mut capture: C,
    encoder: E,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
    fps_cap: Arc<AtomicU32>,
    dropped_total: Arc<AtomicU64>,
    timings: Option<Arc<crate::capture::CaptureTimings>>,
) {
    let max_fps = fps.max(1);
    let mut last = Instant::now() - Duration::from_millis(1000 / max_fps as u64);
    let mut stage = EncodeStage::new(encoder, bitrate, keyframe, video_tx, dropped_total, timings);
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        // 自适应线程（或调用方）经 fps_cap 动态降帧；上限不超过创建时的 fps。
        let current_fps = fps_cap.load(Ordering::Relaxed).clamp(1, max_fps);
        let interval = Duration::from_millis(1000 / current_fps as u64);
        if now.duration_since(last) < interval {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        last = now;
        let capture_start = Instant::now();
        let img = match capture.capture() {
            Ok(i) => i,
            Err(_) => continue,
        };
        if !stage.process(&img, capture_start.elapsed(), 0) {
            break;
        }
    }
}

/// 流水线深度 1 的最新帧槽载体。
struct CapturedFrame {
    img: Arc<RgbaImage>,
    /// 采集线程内 capture() 耗时（不含节拍睡眠），供统计行的 cap 字段。
    capture_elapsed: Duration,
}

/// 采集/编码流水线视频循环：独立采集线程按 fps 节拍抓屏，编码在调用线程并行进行。
///
/// 采集器（xcap/DXGI 含平台句柄）是 `!Send`，因此通过 `capture_factory` 在**采集线程
/// 内部创建**，`C` 本身无需 `Send`；只有工厂闭包需要 `Send`（捕获的均为共享原子/Arc）。
///
/// 采集与编码在同一线程串行时单帧周期 = grab + enc，高负载下两者叠加跌破帧率上限；
/// 拆成两级后吞吐取决于较慢的一级（通常是 grab）。两级之间是**深度 1 的最新帧槽**
/// （Mutex+Condvar）：编码来不及取走时新帧直接覆盖旧帧并累计 skip，绝不排队——
/// 深队列只会增加端到端延迟，远控场景宁可跳帧。
#[allow(clippy::too_many_arguments)]
pub fn run_video_loop_pipelined<C, E, F>(
    capture_factory: F,
    encoder: E,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
    fps_cap: Arc<AtomicU32>,
    dropped_total: Arc<AtomicU64>,
    timings: Option<Arc<crate::capture::CaptureTimings>>,
) where
    C: Capture,
    E: VideoEncoder,
    F: FnOnce() -> Result<C, crate::capture::CaptureError> + Send + 'static,
{
    let max_fps = fps.max(1);
    // 最新帧槽：(待编码帧, 唤醒条件)。
    let slot: Arc<(Mutex<Option<CapturedFrame>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    // 采集线程覆盖旧帧的次数，编码线程每帧取走汇入 VideoStats。
    let skip_total = Arc::new(AtomicU64::new(0));
    // 编码循环退出（video_tx 关闭等）时通知采集线程结束，即使外部 stop 尚未置位。
    let capture_done = Arc::new(AtomicBool::new(false));
    // 采集器在线程内初始化失败时唤醒编码线程并退出，避免其在空槽上永久等待。
    let init_failed = Arc::new(AtomicBool::new(false));

    let slot_cap = slot.clone();
    let skip_cap = skip_total.clone();
    let done_cap = capture_done.clone();
    let failed_cap = init_failed.clone();
    let stop_cap = stop.clone();
    let capture_handle = std::thread::Builder::new()
        .name("rd-video-capture".to_string())
        .spawn(move || {
            let mut capture = match capture_factory() {
                Ok(c) => c,
                Err(error) => {
                    eprintln!("capture initialization failed: {error}");
                    failed_cap.store(true, Ordering::Relaxed);
                    let (lock, cvar) = &*slot_cap;
                    let _guard = lock.lock().unwrap();
                    cvar.notify_all();
                    return;
                }
            };
            let mut last = Instant::now() - Duration::from_millis(1000 / max_fps as u64);
            while !stop_cap.load(Ordering::Relaxed) && !done_cap.load(Ordering::Relaxed) {
                let now = Instant::now();
                // 自适应线程（或调用方）经 fps_cap 动态降帧；上限不超过创建时的 fps。
                let current_fps = fps_cap.load(Ordering::Relaxed).clamp(1, max_fps);
                let interval = Duration::from_millis(1000 / current_fps as u64);
                if now.duration_since(last) < interval {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                last = now;
                let capture_start = Instant::now();
                let img = match capture.capture() {
                    Ok(i) => i,
                    Err(_) => continue,
                };
                let frame = CapturedFrame { img, capture_elapsed: capture_start.elapsed() };
                let (lock, cvar) = &*slot_cap;
                let mut pending = lock.lock().unwrap();
                if pending.is_some() {
                    // 编码仍在处理上一帧：丢弃槽内陈旧帧，保持最新画面与低延迟。
                    skip_cap.fetch_add(1, Ordering::Relaxed);
                }
                *pending = Some(frame);
                cvar.notify_one();
            }
        })
        .expect("spawn rd-video-capture thread");

    let mut stage = EncodeStage::new(encoder, bitrate, keyframe, video_tx, dropped_total, timings);

    while !stop.load(Ordering::Relaxed) {
        // 等待采集线程交付一帧；100ms 超时轮询 stop/初始化失败，保证退出及时。
        let frame = {
            let (lock, cvar) = &*slot;
            let mut guard = lock.lock().unwrap();
            loop {
                if let Some(frame) = guard.take() {
                    break Some(frame);
                }
                if stop.load(Ordering::Relaxed) || init_failed.load(Ordering::Relaxed) {
                    break None;
                }
                let (next, _) = cvar
                    .wait_timeout(guard, Duration::from_millis(100))
                    .unwrap();
                guard = next;
            }
        };
        let Some(frame) = frame else { break };

        let skips = skip_total.swap(0, Ordering::Relaxed);
        if !stage.process(&frame.img, frame.capture_elapsed, skips) {
            break;
        }
    }

    // 通知采集线程退出并回收（其循环睡眠粒度 1ms，会很快结束）。
    capture_done.store(true, Ordering::Relaxed);
    let _ = capture_handle.join();
}

/// MF 硬编事件循环（自适应画质/显示器尺寸）。
///
/// 目标分辨率由 `capture.size()` 反映：外层 `QualityCapture` 按 quality 档位映射
/// （0=1280x720, 1=1920x1080, 2=显示器原生），切显示器后也会变化。尺寸变化时在循环内
/// 重建 MF 编码器，而不是整场退出回退软件编码。MF 初始不可用或发生致命错误时返回
/// capture，由调用方用 OpenH264 软编兜底。
///
/// 事件模型：NeedInput 捕获→NV12→喂入，HaveOutput 取码流送 video_tx；NoEvent 睡 1ms
/// 防忙等；video_tx 满则丢帧保实时。每 5s 向 stderr 打印编码侧帧率/码率/丢帧，便于
/// 无界面环境定位性能。
#[cfg(windows)]
pub fn run_mf_video_loop<C: Capture>(
    mut capture: C,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
    quality: Arc<AtomicU32>,
    timings: Option<Arc<crate::capture::CaptureTimings>>,
) -> C {
    use crate::hwenc::{MfEncoder, MfEvent};

    let fps = fps.max(1);
    let initial_bitrate = bitrate.load(Ordering::Relaxed);
    let mut bitrate_gate = BitrateGate::new(initial_bitrate);
    let mut enc_size = capture
        .size()
        .map(|(w, h)| (w & !1, h & !1))
        .unwrap_or((1920, 1080));

    let mut enc = match MfEncoder::new(enc_size.0, enc_size.1, fps, initial_bitrate) {
        Ok(encoder) => {
            eprintln!(
                "[video] MF encoder started {}x{}@{}fps {}bps",
                enc_size.0, enc_size.1, fps, initial_bitrate
            );
            Some(encoder)
        }
        Err(error) => {
            eprintln!("[video] MF encoder unavailable: {error}; fallback to OpenH264");
            return capture;
        }
    };

    let mut last_key = Instant::now();
    let mut cur_quality = quality.load(Ordering::Relaxed);
    let mut stats = VideoStats::new("MF");
    if let Some(timings) = timings {
        stats.attach_timings(timings);
    }

    while !stop.load(Ordering::Relaxed) {
        let q = quality.load(Ordering::Relaxed);
        if q != cur_quality {
            eprintln!("[video] quality tier changed {cur_quality}->{q}");
            cur_quality = q;
        }

        // 档位/显示器变化导致目标尺寸变化：重建 MF 编码器（新编码器首帧自带 SPS/PPS/IDR）。
        let wanted = capture
            .size()
            .map(|(w, h)| (w & !1, h & !1))
            .unwrap_or(enc_size);
        if wanted != enc_size && wanted.0 > 0 && wanted.1 > 0 {
            eprintln!(
                "[video] target size {}x{} -> {}x{}, rebuilding MF encoder",
                enc_size.0, enc_size.1, wanted.0, wanted.1
            );
            enc = None; // drop 旧编码器（其 Drop 调用 MFShutdown，MFStartup 为引用计数）
            let rebuilt_bitrate = bitrate.load(Ordering::Relaxed);
            match MfEncoder::new(wanted.0, wanted.1, fps, rebuilt_bitrate) {
                Ok(encoder) => {
                    enc = Some(encoder);
                    enc_size = wanted;
                    bitrate_gate.reset(rebuilt_bitrate);
                    last_key = Instant::now();
                    keyframe.store(true, Ordering::Relaxed);
                    eprintln!("[video] MF encoder rebuilt {}x{}", wanted.0, wanted.1);
                }
                Err(error) => {
                    eprintln!("[video] MF rebuild failed: {error}; fallback to OpenH264");
                    break;
                }
            }
        }

        let target = bitrate.load(Ordering::Relaxed);
        if let Some(applied) = bitrate_gate.consider(target, Instant::now()) {
            if let Some(encoder) = enc.as_ref() {
                encoder.set_bitrate(applied);
            }
        }
        if keyframe.swap(false, Ordering::Relaxed)
            || last_key.elapsed() > FALLBACK_KEYFRAME_INTERVAL
        {
            if let Some(encoder) = enc.as_ref() {
                encoder.force_keyframe();
            }
            stats.add_idr_request();
            last_key = Instant::now();
        }

        let Some(encoder) = enc.as_ref() else { break; };
        let event = encoder.next_event();
        match event {
            Ok(MfEvent::NeedInput) => {
                // NeedInput 是输入令牌，消费后必须喂帧，否则异步 MFT 停摆。有限重试 capture。
                let capture_start = Instant::now();
                let mut frame = None;
                for _ in 0..3 {
                    if stop.load(Ordering::Relaxed) {
                        return capture;
                    }
                    match capture.capture() {
                        Ok(i) => {
                            frame = Some(i);
                            break;
                        }
                        Err(e) => eprintln!("mf video: capture error, retry: {e}"),
                    }
                }
                stats.add_capture(capture_start.elapsed());
                let Some(img) = frame else {
                    eprintln!("mf video: capture unavailable, stop video thread");
                    break;
                };
                // 尺寸竞态守卫：切屏瞬间实际帧可能尚未对齐编码器尺寸，丢弃本帧，
                // 下一轮顶部 size() 会检测到新尺寸并重建，避免 ProcessInput 长度校验失败。
                if img.width() != enc_size.0 || img.height() != enc_size.1 {
                    eprintln!(
                        "[video] frame {}x{} != encoder {}x{}, drop and realign",
                        img.width(), img.height(), enc_size.0, enc_size.1
                    );
                    stats.maybe_report(enc_size);
                    continue;
                }
                let process_start = Instant::now();
                let nv12 = crate::color::rgba_to_nv12(img.as_raw(), img.width(), img.height());
                if let Some(encoder) = enc.as_mut() {
                    if let Err(e) = encoder.process_input(&nv12) {
                        eprintln!("mf video: process_input error, stop: {e}");
                        break;
                    }
                }
                stats.add_process(process_start.elapsed());
            }
            Ok(MfEvent::HaveOutput) => {
                let Some(encoder) = enc.as_ref() else { break; };
                match encoder.process_output() {
                    Ok(Some(data)) => {
                        if !data.is_empty() {
                            let n = data.len();
                            match video_tx.try_send(data) {
                                Ok(()) => stats.add_output(n),
                                Err(mpsc::error::TrySendError::Full(_)) => stats.add_drop(),
                                Err(mpsc::error::TrySendError::Closed(_)) => return capture,
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("mf video: process_output error, stop: {e}");
                        break;
                    }
                }
            }
            Ok(MfEvent::NoEvent) => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(MfEvent::Other) => {}
            Err(e) => {
                eprintln!("mf video: next_event error, stop: {e}");
                break;
            }
        }

        stats.maybe_report(enc_size);
    }
    capture
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_gate_ignores_small_fluctuations_and_throttles_medium_changes() {
        let mut gate = BitrateGate::new(4_000_000);
        let t0 = Instant::now();
        // 5% 以内的抖动始终忽略
        assert_eq!(gate.consider(4_200_000, t0), None);
        assert_eq!(gate.consider(3_900_000, t0), None);
        // 20% 变化达到迟滞阈值，但距上次应用不足 1s：先节流
        assert_eq!(gate.consider(4_800_000, t0 + Duration::from_millis(100)), None);
        // 到达最小间隔后应用
        assert_eq!(
            gate.consider(4_800_000, t0 + Duration::from_secs(1)),
            Some(4_800_000)
        );
        // 相同码率不重复应用
        assert_eq!(gate.consider(4_800_000, t0 + Duration::from_secs(2)), None);
    }

    #[test]
    fn bitrate_gate_applies_large_change_immediately_and_reset_rebases() {
        let mut gate = BitrateGate::new(4_000_000);
        let t0 = Instant::now();
        // 带宽骤降 50%：不等节流窗口立即响应
        assert_eq!(
            gate.consider(2_000_000, t0 + Duration::from_millis(10)),
            Some(2_000_000)
        );
        // 编码器按新码率重建后 reset，小幅差异不再触发
        gate.reset(1_000_000);
        assert_eq!(gate.consider(1_050_000, t0 + Duration::from_millis(20)), None);
    }

    #[test]
    fn adaptive_default_ladder_down_then_hysteresis_recovery() {
        let t0 = Instant::now();
        let mut c = AdaptiveController::new(1, 30, t0);
        // 默认 Balanced：1080p30
        assert_eq!(c.decision(), AdaptDecision { quality: 1, fps: 30 });

        // 1.2Mbps 低于 1080p 降档线 1.5M：先记录弱网，确认时长 + 驻留满足后降到 720p30
        assert_eq!(c.observe(1_200_000, 0, t0), AdaptDecision { quality: 1, fps: 30 });
        assert_eq!(
            c.observe(1_200_000, 0, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 0, fps: 30 }
        );

        // 0.9Mbps 低于 720p30 降档线 1.0M：再降到 720p15
        assert_eq!(
            c.observe(900_000, 0, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 0, fps: 30 }
        );
        assert_eq!(
            c.observe(900_000, 0, t0 + Duration::from_secs(6)),
            AdaptDecision { quality: 0, fps: 15 }
        );

        // 迟滞中间带 [1.0M, 1.6M)：长时间也维持 720p15
        assert_eq!(
            c.observe(1_200_000, 0, t0 + Duration::from_secs(6)),
            AdaptDecision { quality: 0, fps: 15 }
        );
        assert_eq!(
            c.observe(1_200_000, 0, t0 + Duration::from_secs(16)),
            AdaptDecision { quality: 0, fps: 15 }
        );

        // 1.7Mbps 越过恢复水位 1.6M，持续 5s 恢复确认（驻留 3s）→ 720p30
        assert_eq!(
            c.observe(1_700_000, 0, t0 + Duration::from_secs(16)),
            AdaptDecision { quality: 0, fps: 15 }
        );
        assert_eq!(
            c.observe(1_700_000, 0, t0 + Duration::from_secs(22)),
            AdaptDecision { quality: 0, fps: 30 }
        );

        // 回到 1080p 需要 2.4M 水位持续 5s
        assert_eq!(
            c.observe(2_500_000, 0, t0 + Duration::from_secs(22)),
            AdaptDecision { quality: 0, fps: 30 }
        );
        assert_eq!(
            c.observe(2_500_000, 0, t0 + Duration::from_secs(28)),
            AdaptDecision { quality: 1, fps: 30 }
        );
    }

    #[test]
    fn adaptive_high_tier_steps_through_1080p_rung() {
        let t0 = Instant::now();
        let mut c = AdaptiveController::new(2, 30, t0);
        assert_eq!(c.decision(), AdaptDecision { quality: 2, fps: 30 });
        // 2.0Mbps 低于原生档降档线 2.5M：先到 1080p30（Balanced 下被跳过的空档在此存在）
        assert_eq!(c.observe(2_000_000, 0, t0), AdaptDecision { quality: 2, fps: 30 });
        assert_eq!(
            c.observe(2_000_000, 0, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 1, fps: 30 }
        );
    }

    #[test]
    fn adaptive_send_drops_force_downgrade_even_at_high_bwe() {
        let t0 = Instant::now();
        let mut c = AdaptiveController::new(1, 30, t0);
        // BWE 充足但 video_tx 持续满丢帧：累计丢帧增量达到阈值同样判弱网
        assert_eq!(c.observe(8_000_000, 0, t0), AdaptDecision { quality: 1, fps: 30 });
        assert_eq!(c.observe(8_000_000, 4, t0), AdaptDecision { quality: 1, fps: 30 });
        assert_eq!(
            c.observe(8_000_000, 8, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 0, fps: 30 }
        );
    }

    #[test]
    fn adaptive_manual_smooth_is_never_auto_downgraded() {
        let t0 = Instant::now();
        let mut c = AdaptiveController::new(0, 30, t0);
        assert_eq!(c.decision(), AdaptDecision { quality: 0, fps: 15 });
        // 极低 BWE + 持续丢帧：已是地板档，决策不变
        assert_eq!(c.observe(100_000, 100, t0), AdaptDecision { quality: 0, fps: 15 });
        assert_eq!(
            c.observe(100_000, 200, t0 + Duration::from_secs(10)),
            AdaptDecision { quality: 0, fps: 15 }
        );
    }

    #[test]
    fn adaptive_manual_change_resets_auto_level() {
        let t0 = Instant::now();
        let mut c = AdaptiveController::new(1, 30, t0);
        assert_eq!(c.observe(900_000, 0, t0), AdaptDecision { quality: 1, fps: 30 });
        assert_eq!(
            c.observe(900_000, 0, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 0, fps: 30 }
        );
        assert_eq!(
            c.observe(900_000, 0, t0 + Duration::from_secs(3)),
            AdaptDecision { quality: 0, fps: 30 }
        );
        assert_eq!(
            c.observe(900_000, 0, t0 + Duration::from_secs(6)),
            AdaptDecision { quality: 0, fps: 15 }
        );
        // 用户手动切到 High：自动状态复位，立即跟随手动上限
        assert_eq!(
            c.set_manual(2, t0 + Duration::from_secs(7)),
            AdaptDecision { quality: 2, fps: 30 }
        );
    }
}
