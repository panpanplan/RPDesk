use rd_core::audio::{FrameBuffer, LoopbackCapture, FRAME_LEN};
use std::time::{Duration, Instant};

#[test]
#[ignore = "needs audio playing on system; run --ignored"]
fn loopback_captures_system_audio() {
    let fb = FrameBuffer::default();
    let _cap = LoopbackCapture::start(fb.clone()).expect("loopback start");
    // 测试期间请在系统播放声音
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut energy = 0f32;
    while Instant::now() < deadline {
        let frame = fb.take_frame();
        energy += frame.iter().map(|s| s * s).sum::<f32>();
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("captured energy = {energy}");
    assert!(energy > 0.01, "should capture non-silent system audio (play sound during test)");
    let _ = FRAME_LEN;
}