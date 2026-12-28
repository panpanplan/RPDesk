use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::capture::Capture;
use crate::encode::VideoEncoder;

/// 软编 fps 拉接口视频线程：按 fps 捕获→编码→送 video_tx。
/// bitrate/keyframe 由 run loop 经共享原子写入（BWE/关键帧请求）。
/// video_tx 为 bounded 通道：pacer 停滞时满则丢帧保实时，不积压陈旧帧。
pub fn run_video_loop<C: Capture, E: VideoEncoder>(
    mut capture: C,
    mut encoder: E,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
    quality: Arc<AtomicU32>,
) {
    let interval = Duration::from_millis(1000 / fps.max(1) as u64);
    let mut last = Instant::now() - interval;
    let mut last_key = Instant::now();
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let interval = if quality.load(Ordering::Relaxed) == 0 {
            Duration::from_millis(1000 / 15)
        } else { interval };
        if now.duration_since(last) < interval {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        last = now;
        let target = bitrate.load(Ordering::Relaxed);
        if target != cur_bitrate {
            encoder.set_bitrate(target);
            cur_bitrate = target;
        }
        if keyframe.swap(false, Ordering::Relaxed) || last_key.elapsed() > Duration::from_secs(2) {
            encoder.force_keyframe();
            last_key = Instant::now();
        }
        let img = match capture.capture() {
            Ok(i) => i,
            Err(_) => continue,
        };
        if let Ok(data) = encoder.encode(&img) {
            if !data.is_empty() {
                match video_tx.try_send(data) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // 丢帧保实时
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        }
    }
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
) -> C {
    use crate::hwenc::{MfEncoder, MfEvent};

    let fps = fps.max(1);
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    let mut enc_size = capture
        .size()
        .map(|(w, h)| (w & !1, h & !1))
        .unwrap_or((1920, 1080));

    let mut enc = match MfEncoder::new(enc_size.0, enc_size.1, fps, cur_bitrate) {
        Ok(encoder) => {
            eprintln!(
                "[video] MF encoder started {}x{}@{}fps {}bps",
                enc_size.0, enc_size.1, fps, cur_bitrate
            );
            Some(encoder)
        }
        Err(error) => {
            eprintln!("[video] MF encoder unavailable: {error}; fallback to OpenH264");
            return capture;
        }
    };

    let mut last_key = Instant::now();
    let mut last_stat = Instant::now();
    let mut cur_quality = quality.load(Ordering::Relaxed);
    let (mut out_frames, mut out_bytes, mut dropped) = (0u64, 0u64, 0u64);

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
            match MfEncoder::new(wanted.0, wanted.1, fps, bitrate.load(Ordering::Relaxed)) {
                Ok(encoder) => {
                    enc = Some(encoder);
                    enc_size = wanted;
                    cur_bitrate = bitrate.load(Ordering::Relaxed);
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
        if target != cur_bitrate {
            if let Some(encoder) = enc.as_ref() {
                encoder.set_bitrate(target);
            }
            cur_bitrate = target;
        }
        if keyframe.swap(false, Ordering::Relaxed)
            || last_key.elapsed() > Duration::from_secs(2)
        {
            if let Some(encoder) = enc.as_ref() {
                encoder.force_keyframe();
            }
            last_key = Instant::now();
        }

        let Some(encoder) = enc.as_ref() else { break; };
        let event = encoder.next_event();
        match event {
            Ok(MfEvent::NeedInput) => {
                // NeedInput 是输入令牌，消费后必须喂帧，否则异步 MFT 停摆。有限重试 capture。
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
                    continue;
                }
                let nv12 = crate::color::rgba_to_nv12(img.as_raw(), img.width(), img.height());
                if let Some(encoder) = enc.as_mut() {
                    if let Err(e) = encoder.process_input(&nv12) {
                        eprintln!("mf video: process_input error, stop: {e}");
                        break;
                    }
                }
            }
            Ok(MfEvent::HaveOutput) => {
                let Some(encoder) = enc.as_ref() else { break; };
                match encoder.process_output() {
                    Ok(Some(data)) => {
                        if !data.is_empty() {
                            let n = data.len() as u64;
                            match video_tx.try_send(data) {
                                Ok(()) => {
                                    out_frames += 1;
                                    out_bytes += n;
                                }
                                Err(mpsc::error::TrySendError::Full(_)) => dropped += 1,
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

        if last_stat.elapsed() >= Duration::from_secs(5) {
            let secs = last_stat.elapsed().as_secs_f64();
            eprintln!(
                "[video] MF {}x{} out {:.1} fps | {:.0} kbps | dropped={dropped}",
                enc_size.0,
                enc_size.1,
                out_frames as f64 / secs,
                out_bytes as f64 * 8.0 / secs / 1000.0,
            );
            out_frames = 0;
            out_bytes = 0;
            dropped = 0;
            last_stat = Instant::now();
        }
    }
    capture
}
