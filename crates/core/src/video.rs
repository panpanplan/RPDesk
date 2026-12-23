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
