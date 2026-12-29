//! 隔离测试：DxgiCapture + MfEncoder 事件循环（无 WebRTC），计 ni/ho/ne/sent。

// Windows 专用示例：整体放入门控模块，非 Windows 平台由文件末尾的桩 main 接管，
// 避免 rust-analyzer/cargo --all-targets 在 macOS 上解析 windows crate 报红。
#[cfg(target_os = "windows")]
mod windows_only {
use rd_core::capture::{Capture, DxgiCapture};
use rd_core::color::rgba_to_nv12;
use rd_core::hwenc::{MfEncoder, MfEvent};
use std::time::{Duration, Instant};

pub fn main() {
    let mut cap = DxgiCapture::primary().expect("dxgi");
    let (w, h) = cap.size().unwrap();
    println!("capture size {w}x{h}");
    let mut enc = MfEncoder::new(w, h, 30, 4_000_000).expect("mf");
    let start = Instant::now();
    let mut last = Instant::now();
    let (mut ni, mut ho, mut ne, mut sent) = (0u64, 0u64, 0u64, 0u64);
    let mut cap_ms = 0u128; let mut conv_ms = 0u128; let mut pi_ms = 0u128; let mut ev_ms = 0u128;
    while start.elapsed() < Duration::from_secs(6) {
        let t = Instant::now();
        let ev = enc.next_event().unwrap();
        ev_ms += t.elapsed().as_millis();
        match ev {
            MfEvent::NeedInput => {
                ni += 1;
                let t = Instant::now();
                let img = cap.capture().unwrap();
                cap_ms += t.elapsed().as_millis();
                let t = Instant::now();
                let nv12 = rgba_to_nv12(img.as_raw(), img.width(), img.height());
                conv_ms += t.elapsed().as_millis();
                let t = Instant::now();
                enc.process_input(&nv12).unwrap();
                pi_ms += t.elapsed().as_millis();
            }
            MfEvent::HaveOutput => { ho += 1; if enc.process_output().unwrap().is_some() { sent += 1; } }
            MfEvent::NoEvent => { ne += 1; std::thread::sleep(Duration::from_millis(1)); }
            MfEvent::Other => {}
        }
        if last.elapsed() > Duration::from_secs(2) {
            println!("[2s] ni={ni} ho={ho} ne={ne} sent={sent} | ev_ms={ev_ms} cap_ms={cap_ms} conv_ms={conv_ms} pi_ms={pi_ms}");
            last = Instant::now(); ni=0; ho=0; ne=0; sent=0; cap_ms=0; conv_ms=0; pi_ms=0; ev_ms=0;
        }
    }
}
} // mod windows_only

#[cfg(target_os = "windows")]
fn main() {
    windows_only::main();
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("mf_video_bench 仅支持 Windows（DXGI + MediaFoundation）");
}
