use rd_core::color::rgba_to_nv12;
use std::time::Instant;
fn main() {
    let (w, h) = (1920u32, 1080u32);
    let rgba = vec![128u8; (w * h * 4) as usize];
    let _ = rgba_to_nv12(&rgba, w, h);
    let n = 50;
    let start = Instant::now();
    for _ in 0..n { let _ = rgba_to_nv12(&rgba, w, h); }
    let el = start.elapsed();
    println!("rgba_to_nv12 1080p: {:.2} ms/frame", el.as_secs_f64() * 1000.0 / n as f64);
}
