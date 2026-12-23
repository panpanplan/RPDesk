#![cfg(windows)]
use rd_core::capture::{Capture, DxgiCapture};

#[test]
#[ignore = "needs display; run --ignored"]
fn dxgi_captures_nonempty() {
    let mut cap = DxgiCapture::primary().expect("dxgi start");
    let (w, h) = cap.size().unwrap();
    assert!(w > 0 && h > 0);
    let img = cap.capture().unwrap();
    assert_eq!((img.width(), img.height()), (w, h));
}