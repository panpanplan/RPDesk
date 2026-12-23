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
