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
) {
    let interval = Duration::from_millis(1000 / fps.max(1) as u64);
    let mut last = Instant::now() - interval;
    let mut last_key = Instant::now();
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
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

/// MF 硬编事件循环：NeedInput 捕获→NV12→喂入，HaveOutput 取码流送 video_tx。
/// bitrate/keyframe 共享原子同软编；NoEvent 睡 1ms 防忙等，满丢帧保实时。
#[cfg(windows)]
pub fn run_mf_video_loop<C: Capture>(
    mut capture: C,
    mut enc: crate::hwenc::MfEncoder,
    stop: Arc<AtomicBool>,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
) {
    use crate::hwenc::MfEvent;
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    let mut last_key = Instant::now();
    let mut dbg_t = Instant::now();
    let (mut ni, mut ho, mut ne, mut sent) = (0u64, 0u64, 0u64, 0u64);
    {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("E:/project/plan/remote-desktop/video_dbg.log") {
            let _ = writeln!(f, "[video] MF path start");
        }
    }
    while !stop.load(Ordering::Relaxed) {
        if dbg_t.elapsed() > Duration::from_secs(2) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("E:/project/plan/remote-desktop/video_dbg.log") {
                let _ = writeln!(f, "[video] ni={} ho={} ne={} sent={}", ni, ho, ne, sent);
            }
            dbg_t = Instant::now(); ni = 0; ho = 0; ne = 0; sent = 0;
        }
        let target = bitrate.load(Ordering::Relaxed);
        if target != cur_bitrate { enc.set_bitrate(target); cur_bitrate = target; }
        if keyframe.swap(false, Ordering::Relaxed) || last_key.elapsed() > Duration::from_secs(2) {
            enc.force_keyframe();
            last_key = Instant::now();
        }
        match enc.next_event() {
            Ok(MfEvent::NeedInput) => {
                ni += 1;
                // NeedInput 是输入令牌，消费后必须喂帧，否则异步 MFT 停摆。有限重试 capture。
                let mut frame = None;
                for _ in 0..3 {
                    if stop.load(Ordering::Relaxed) { return; }
                    match capture.capture() {
                        Ok(i) => { frame = Some(i); break; }
                        Err(e) => eprintln!("mf video: capture error, retry: {e}"),
                    }
                }
                let Some(img) = frame else {
                    eprintln!("mf video: capture unavailable, stop video thread");
                    break;
                };
                let nv12 = crate::color::rgba_to_nv12(img.as_raw(), img.width(), img.height());
                if let Err(e) = enc.process_input(&nv12) {
                    eprintln!("mf video: process_input error, stop: {e}");
                    break;
                }
            }
            Ok(MfEvent::HaveOutput) => {
                ho += 1;
                match enc.process_output() {
                    Ok(Some(data)) => { if !data.is_empty() { match video_tx.try_send(data) { Ok(())=>{sent+=1;}, Err(mpsc::error::TrySendError::Full(_))=>{}, Err(mpsc::error::TrySendError::Closed(_))=>break } } }
                    Ok(None) => {}
                    Err(e) => { eprintln!("mf video: process_output error, stop: {e}"); break; }
                }
            }
            Ok(MfEvent::NoEvent) => { ne += 1; std::thread::sleep(Duration::from_millis(1)); }
            Ok(MfEvent::Other) => {}
            Err(e) => { eprintln!("mf video: next_event error, stop: {e}"); break; }
        }
    }
}
