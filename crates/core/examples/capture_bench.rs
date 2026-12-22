use rd_core::capture::{Capture, XcapCapture};
use std::time::Instant;

fn main() {
    let mut cap = XcapCapture::primary().expect("no monitor");
    let (w, h) = cap.size().expect("monitor size");
    println!("monitor: {w}x{h}");
    let n = 100;
    let start = Instant::now();
    for _ in 0..n {
        cap.capture().expect("capture failed");
    }
    let elapsed = start.elapsed();
    println!(
        "captured {n} frames in {:?} => {:.1} fps, {:.2} ms/frame",
        elapsed,
        n as f64 / elapsed.as_secs_f64(),
        elapsed.as_secs_f64() * 1000.0 / n as f64
    );
}