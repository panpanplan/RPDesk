use image::{Rgba, RgbaImage};
use rd_core::encode::{OpenH264Encoder, VideoEncoder};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let w: u32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1920);
    let h: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1080);
    let mut enc = OpenH264Encoder::new(4_000_000, 30).unwrap();
    let n = 100;
    // 预生成一帧，计时只含 YUV 转换 + 编码（不含像素生成）
    let frame = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
    });
    enc.encode(&frame).unwrap(); // 预热（首帧含 SPS/PPS/IDR）
    let start = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..n {
        bytes += enc.encode(&frame).unwrap().len();
    }
    let elapsed = start.elapsed();
    println!(
        "{w}x{h}: encoded {n} frames in {:?} => {:.2} ms/frame, avg {} bytes/frame",
        elapsed,
        elapsed.as_secs_f64() * 1000.0 / n as f64,
        bytes / n
    );
}