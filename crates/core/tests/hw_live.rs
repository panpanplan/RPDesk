#![cfg(windows)]
use rd_core::color::rgba_to_nv12;
use rd_core::hwenc::{MfEncoder, MfEvent};

#[test]
#[ignore = "needs GPU hardware encoder; run --ignored"]
fn mf_encodes_and_decodes() {
    let (w, h) = (1920u32, 1080u32);
    let mut enc = MfEncoder::new(w, h, 30, 4_000_000).expect("hw encoder");
    let rgba = vec![128u8; (w * h * 4) as usize];
    let nv12 = rgba_to_nv12(&rgba, w, h);
    let mut annexb = Vec::new();
    let mut got = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while got < 5 && std::time::Instant::now() < deadline {
        match enc.next_event().unwrap() {
            MfEvent::NeedInput => enc.process_input(&nv12).unwrap(),
            MfEvent::HaveOutput => { if let Some(bytes) = enc.process_output().unwrap() { annexb.extend(bytes); got += 1; } }
            MfEvent::NoEvent => std::thread::sleep(std::time::Duration::from_millis(1)),
            MfEvent::Other => {}
        }
    }
    let mut dec = openh264::decoder::Decoder::new().unwrap();
    let mut decoded = 0;
    for nal in openh264::nal_units(&annexb) { if let Ok(Some(_)) = dec.decode(nal) { decoded += 1; } }
    assert!(decoded > 0, "MF output should decode, got {got} outputs");
}

/// annexb 里是否含 IDR（NAL 类型 5）。nal_units 返回含 start code 的切片，
/// 需跳过 3/4 字节 start code 再取 NAL 头低 5 位。
fn has_idr(annexb: &[u8]) -> bool {
    openh264::nal_units(annexb).any(|nal| {
        let sc = if nal.starts_with(&[0, 0, 0, 1]) { 4 }
            else if nal.starts_with(&[0, 0, 1]) { 3 }
            else { return false; };
        nal.len() > sc && nal[sc] & 0x1F == 5
    })
}

/// 事件泵：喂帧/取输出直到收满 want 个输出或超时，返回拼接的 annexb。
fn pump_outputs(enc: &mut MfEncoder, nv12: &[u8], want: usize, secs: u64) -> Vec<u8> {
    let mut annexb = Vec::new();
    let mut got = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while got < want && std::time::Instant::now() < deadline {
        match enc.next_event().unwrap() {
            MfEvent::NeedInput => enc.process_input(nv12).unwrap(),
            MfEvent::HaveOutput => { if let Some(bytes) = enc.process_output().unwrap() { annexb.extend(bytes); got += 1; } }
            MfEvent::NoEvent => std::thread::sleep(std::time::Duration::from_millis(1)),
            MfEvent::Other => {}
        }
    }
    assert!(got >= want, "only {got}/{want} outputs before deadline");
    annexb
}

#[test]
#[ignore = "needs GPU hardware encoder; run --ignored"]
fn mf_force_keyframe_produces_idr() {
    let (w, h) = (1920u32, 1080u32);
    let mut enc = MfEncoder::new(w, h, 30, 4_000_000).expect("hw encoder");
    let rgba = vec![128u8; (w * h * 4) as usize];
    let nv12 = rgba_to_nv12(&rgba, w, h);
    // 长 GOP（远超测试窗口）排除自然周期性 IDR，才能证明 force 真生效。
    // windows-0.62 无 AVEncCommonGOPSize，硬件 H.264 用 AVEncMPVGOPSize。
    let gop_ok = enc.set_gop(1000);
    // 预热：首帧必为 IDR；异步 MFT 有管线深度，先收 12 个输出跳过首个 IDR
    let warm = pump_outputs(&mut enc, &nv12, 12, 15);
    assert!(has_idr(&warm), "first output should contain IDR");
    if gop_ok {
        // 负对照：不 force，再收 30 个输出（累计 42 << GOP 1000）应无 IDR
        let neg = pump_outputs(&mut enc, &nv12, 30, 20);
        assert!(!has_idr(&neg), "no IDR expected without force under GOP=1000");
    } else {
        eprintln!("set_gop unsupported by hardware; skip negative control, only verify force");
    }
    enc.force_keyframe();
    // 正对照：force 后约 10+ 输出才生效（管线深度），给足 60 个输出窗口应出现新 IDR
    let after = pump_outputs(&mut enc, &nv12, 60, 30);
    assert!(has_idr(&after), "force_keyframe should produce IDR within 60 outputs");
}
