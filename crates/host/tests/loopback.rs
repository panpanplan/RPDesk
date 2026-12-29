use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use openh264::nal_units;
use rd_core::capture::{Capture, CaptureError};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::RecordingInjector;
use rd_host::HostSession;
use rd_protocol::{InputEvent, MouseButton};
use str0m::change::SdpAnswer;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

/// 合成捕获源：640x360 渐变 + 移动白条，保证帧间有差异。
struct MockCapture {
    n: u32,
}

impl Capture for MockCapture {
    fn size(&self) -> Result<(u32, u32), CaptureError> {
        Ok((640, 360))
    }
    fn capture(&mut self) -> Result<Arc<RgbaImage>, CaptureError> {
        self.n += 1;
        let shift = (self.n * 7) % 640;
        Ok(Arc::new(RgbaImage::from_fn(640, 360, |x, y| {
            let bar = if x >= shift && x < shift + 40 { 255 } else { 0 };
            Rgba([(x % 256) as u8, (y % 256) as u8, bar, 255])
        })))
    }
}

/// 驱动一个 Rtc：drain 输出，收包或超时喂输入。返回收集到的事件。
fn drive(rtc: &mut Rtc, socket: &UdpSocket, buf: &mut [u8]) -> Vec<Event> {
    let mut events = Vec::new();
    let timeout = loop {
        match rtc.poll_output().unwrap() {
            Output::Timeout(t) => break t,
            Output::Transmit(t) => {
                socket.send_to(&t.contents, t.destination).unwrap();
            }
            Output::Event(e) => events.push(e),
        }
    };
    let wait = timeout
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1))
        .min(Duration::from_millis(10));
    socket.set_read_timeout(Some(wait)).unwrap();
    match socket.recv_from(buf) {
        Ok((n, source)) => {
            rtc.handle_input(Input::Receive(
                Instant::now(),
                Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: socket.local_addr().unwrap(),
                    contents: (&buf[..n]).try_into().unwrap(),
                },
            ))
            .unwrap();
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
        }
        Err(e) => panic!("recv: {e}"),
    }
    events
}

#[tokio::test]
async fn loopback_media_and_input() {
    // 1. 主控端（mock viewer）：recvonly 视频 + input 数据通道
    let viewer_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut viewer = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .build(Instant::now());
    viewer
        .add_local_candidate(Candidate::host(viewer_socket.local_addr().unwrap(), "udp").unwrap());
    let mut changes = viewer.sdp_api();
    let _video_mid = changes.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let _audio_mid = changes.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    let input_cid = changes.add_channel("input".to_string());
    let (offer, pending) = changes.apply().unwrap();

    // 2. 被控端接受 offer（纯 host 候选回环）
    let (host, answer_sdp) = HostSession::accept(
        &offer.to_sdp_string(),
        &[std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
        &rd_host::IceConfig::default(),
        |_| {},
    )
    .await
    .unwrap();
    viewer
        .sdp_api()
        .accept_answer(pending, SdpAnswer::from_sdp_string(&answer_sdp).unwrap())
        .unwrap();

    // 3. 被控端：软编视频线程喂 video_tx，tokio 任务跑 run loop
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let injector = Arc::new(Mutex::new(RecordingInjector::default()));
    let inj2 = injector.clone();
    let (_cand_tx, cand_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_audio_tx, audio_rx) = tokio::sync::mpsc::channel(8);
    let (video_tx, video_rx) = tokio::sync::mpsc::channel(4); // bounded：满则丢帧保实时
    let bitrate = Arc::new(std::sync::atomic::AtomicU32::new(1_000_000));
    let keyframe = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bit2 = bitrate.clone(); let key2 = keyframe.clone(); let stop3 = stop.clone();
    std::thread::spawn(move || {
        let encoder = OpenH264Encoder::new(1_000_000, 30).unwrap();
        rd_core::video::run_video_loop_pipelined(
            || Ok(MockCapture { n: 0 }),
            encoder,
            stop3,
            30,
            bit2,
            key2,
            video_tx,
            Arc::new(std::sync::atomic::AtomicU32::new(30)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            None,
        );
    });
    let host_task = tokio::spawn(async move {
        host.run(inj2, stop2, bitrate, keyframe, Arc::new(std::sync::atomic::AtomicU32::new(1)), Arc::new(std::sync::atomic::AtomicU64::new(0)), (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await
    });

    // 4. 主控端阻塞驱动循环（std socket）放 spawn_blocking
    let (decoded_frames, input_sent) = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 2000];
        let mut decoder = Decoder::new().unwrap();
        let mut decoded_frames = 0u32;
        let mut input_sent = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && decoded_frames < 10 {
            let events = drive(&mut viewer, &viewer_socket, &mut buf);
            for ev in events {
                match ev {
                    Event::ChannelOpen(cid, label) if cid == input_cid && !input_sent => {
                        assert_eq!(label, "input");
                        let evs = [
                            InputEvent::MouseMove { x: 0.5, y: 0.5 },
                            InputEvent::MouseButton { button: MouseButton::Left, pressed: true },
                            InputEvent::Key { code: "KeyA".into(), pressed: true },
                        ];
                        for e in &evs {
                            let bytes = serde_json::to_vec(e).unwrap();
                            let _ = viewer.channel(cid).unwrap().write(false, &bytes);
                        }
                        input_sent = true;
                    }
                    Event::MediaData(m) if m.contiguous => {
                        for nal in nal_units(&m.data) {
                            if let Ok(Some(yuv)) = decoder.decode(nal) {
                                assert_eq!(yuv.dimensions(), (640, 360));
                                decoded_frames += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        (decoded_frames, input_sent)
    })
    .await
    .unwrap();

    stop.store(true, Ordering::Relaxed);
    let host_result = host_task.await.unwrap();
    assert!(decoded_frames >= 10, "decoded only {decoded_frames} frames");
    assert!(input_sent, "input channel never opened");
    host_result.unwrap();

    let recorded = injector.lock().unwrap();
    assert!(recorded.events.iter().any(|e| matches!(e, InputEvent::MouseMove { .. })));
    assert!(recorded.events.iter().any(|e| matches!(e, InputEvent::Key { code, .. } if code == "KeyA")));
}

/// 建立 files 通道 loopback 的公共样板，返回 (host_task, viewer, socket, cid, stop, directory)。
async fn setup_file_loopback() -> (
    tokio::task::JoinHandle<Result<(), String>>,
    Rtc,
    UdpSocket,
    str0m::channel::ChannelId,
    Arc<AtomicBool>,
    std::path::PathBuf,
) {
    let directory = std::env::temp_dir().join(format!("rpdesk-loopback-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut viewer = Rtc::new(Instant::now());
    viewer.add_local_candidate(Candidate::host(socket.local_addr().unwrap(), "udp").unwrap());
    let mut changes = viewer.sdp_api();
    let cid = changes.add_channel("files".into());
    let (offer, pending) = changes.apply().unwrap();
    let (mut host, answer) = HostSession::accept(
        &offer.to_sdp_string(), &["127.0.0.1".parse().unwrap()], &rd_host::IceConfig::default(), |_| {},
    ).await.unwrap();
    host.set_file_directory(Some(directory.clone()));
    viewer.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let host_stop = stop.clone();
    let (_cand_tx, cand_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_audio_tx, audio_rx) = tokio::sync::mpsc::channel(8);
    let (_video_tx, video_rx) = tokio::sync::mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        host.run(Arc::new(Mutex::new(RecordingInjector::default())), host_stop,
            Arc::new(std::sync::atomic::AtomicU32::new(1_000_000)),
            Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicU32::new(1)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            (500_000, 4_000_000), cand_rx, audio_rx, video_rx)
            .await
            .map_err(|error| error.to_string())
    });
    (host_task, viewer, socket, cid, stop, directory)
}

#[tokio::test]
async fn loopback_file_upload() {
    use rd_protocol::file_transfer::{FileReply, FileRequest};
    use sha2::{Digest, Sha256};

    let (host_task, mut viewer, socket, cid, stop, directory) = setup_file_loopback().await;
    let parent = directory.to_string_lossy().into_owned();
    let completed = tokio::task::spawn_blocking(move || {
        let data = b"file transfer test";
        let begin = FileRequest::BeginUpload {
            req_id: 1,
            parent,
            name: "test.txt".into(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(data)),
            overwrite: false,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut buf = vec![0; 2000];
        let mut sent_data = false;
        let mut ended = false;
        while Instant::now() < deadline {
            for event in drive(&mut viewer, &socket, &mut buf) {
                match event {
                    Event::ChannelOpen(id, _) if id == cid => {
                        viewer.channel(cid).unwrap()
                            .write(false, &serde_json::to_vec(&begin).unwrap()).unwrap();
                    }
                    Event::ChannelData(message) if message.id == cid && !message.binary => {
                        match serde_json::from_slice::<FileReply>(&message.data).unwrap() {
                            FileReply::OperationOk { req_id: 1, .. } if !sent_data => {
                                sent_data = true;
                                viewer.channel(cid).unwrap().write(true, data).unwrap();
                            }
                            FileReply::Ack { received } if received == data.len() as u64 && !ended => {
                                ended = true;
                                let end = FileRequest::EndUpload { req_id: 1 };
                                viewer.channel(cid).unwrap()
                                    .write(false, &serde_json::to_vec(&end).unwrap()).unwrap();
                            }
                            FileReply::OperationOk { req_id: 1, .. } => return true,
                            FileReply::Error { message, .. } => panic!("upload failed: {message}"),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }).await.unwrap();
    stop.store(true, Ordering::Relaxed);
    host_task.await.unwrap().unwrap();
    assert!(completed, "file upload timed out");
    assert_eq!(std::fs::read(directory.join("test.txt")).unwrap(), b"file transfer test");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn loopback_file_download() {
    use rd_protocol::file_transfer::{FileReply, FileRequest};
    use sha2::{Digest, Sha256};

    let (host_task, mut viewer, socket, cid, stop, directory) = setup_file_loopback().await;
    let payload = b"download loopback payload ".repeat(4000); // ~104 KB，跨多个 32KB 块。
    let source = directory.join("source.bin");
    std::fs::write(&source, &payload).unwrap();
    let expected_hash = hex::encode(Sha256::digest(&payload));

    let completed = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut buf = vec![0; 2000];
        let mut started = false;
        let mut received: u64 = 0;
        let mut assembled: Vec<u8> = Vec::with_capacity(payload.len());
        while Instant::now() < deadline {
            for event in drive(&mut viewer, &socket, &mut buf) {
                match event {
                    Event::ChannelOpen(id, _) if id == cid => {
                        let request = FileRequest::BeginDownload {
                            req_id: 2,
                            path: source.to_string_lossy().into_owned(),
                        };
                        viewer.channel(cid).unwrap()
                            .write(false, &serde_json::to_vec(&request).unwrap()).unwrap();
                    }
                    Event::ChannelData(message) if message.id == cid => {
                        if message.binary {
                            assembled.extend_from_slice(&message.data);
                            received += message.data.len() as u64;
                            let ack = FileRequest::Ack { received };
                            viewer.channel(cid).unwrap()
                                .write(false, &serde_json::to_vec(&ack).unwrap()).unwrap();
                        } else {
                            match serde_json::from_slice::<FileReply>(&message.data).unwrap() {
                                FileReply::DownloadStarted { req_id: 2, size, .. } => {
                                    assert_eq!(size, payload.len() as u64);
                                    started = true;
                                }
                                FileReply::DownloadCompleted { req_id: 2, sha256 } => {
                                    assert!(started, "completed before started");
                                    assert_eq!(sha256, expected_hash);
                                    assert_eq!(assembled, payload);
                                    return true;
                                }
                                FileReply::Error { message, .. } => panic!("download failed: {message}"),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }).await.unwrap();
    stop.store(true, Ordering::Relaxed);
    host_task.await.unwrap().unwrap();
    assert!(completed, "file download timed out");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn loopback_file_transfer_disabled_when_setting_off() {
    use rd_protocol::file_transfer::{FileReply, FileRequest};

    // 与 setup_file_loopback 相同的样板，但刻意不调用 host.set_file_directory，
    // 模拟被控端「允许远程文件管理与双向传输」开关关闭（默认状态）。
    let directory = std::env::temp_dir().join(format!("rpdesk-loopback-off-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut viewer = Rtc::new(Instant::now());
    viewer.add_local_candidate(Candidate::host(socket.local_addr().unwrap(), "udp").unwrap());
    let mut changes = viewer.sdp_api();
    let cid = changes.add_channel("files".into());
    let (offer, pending) = changes.apply().unwrap();
    let (mut host, answer) = HostSession::accept(
        &offer.to_sdp_string(), &["127.0.0.1".parse().unwrap()], &rd_host::IceConfig::default(), |_| {},
    ).await.unwrap();
    // 开关关闭：rtc.rs 仅在 file_receive_enabled 时调用 set_file_directory(Some(..))。
    viewer.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let host_stop = stop.clone();
    let (_cand_tx, cand_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_audio_tx, audio_rx) = tokio::sync::mpsc::channel(8);
    let (_video_tx, video_rx) = tokio::sync::mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        host.run(Arc::new(Mutex::new(RecordingInjector::default())), host_stop,
            Arc::new(std::sync::atomic::AtomicU32::new(1_000_000)),
            Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicU32::new(1)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            (500_000, 4_000_000), cand_rx, audio_rx, video_rx)
            .await
            .map_err(|error| error.to_string())
    });

    let target = directory.to_string_lossy().into_owned();
    let completed = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut buf = vec![0; 2000];
        while Instant::now() < deadline {
            for event in drive(&mut viewer, &socket, &mut buf) {
                match event {
                    Event::ChannelOpen(id, _) if id == cid => {
                        // 模拟绕过 UI 的恶意主控：对真实存在的显式绝对路径发起列目录。
                        let request = FileRequest::ListDir { req_id: 9, path: target.clone() };
                        viewer.channel(cid).unwrap()
                            .write(false, &serde_json::to_vec(&request).unwrap()).unwrap();
                    }
                    Event::ChannelData(message) if message.id == cid && !message.binary => {
                        // 门控错误必须带回原 req_id，主控才能立即关联到被拒绝的请求。
                        if let Ok(FileReply::Error { req_id, message, .. }) =
                            serde_json::from_slice::<FileReply>(&message.data)
                        {
                            assert_eq!(req_id, 9, "error reply must echo request req_id");
                            assert!(message.contains("未允许"), "unexpected error: {message}");
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }).await.unwrap();
    stop.store(true, Ordering::Relaxed);
    host_task.await.unwrap().unwrap();
    assert!(completed, "disabled file request was not rejected");
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn loopback_display_selection_rejects_unknown_display() {
    use rd_core::capture::{DisplayInfo, DisplaySelection};
    use rd_protocol::DisplayMessage;

    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut viewer = Rtc::new(Instant::now());
    viewer.add_local_candidate(Candidate::host(socket.local_addr().unwrap(), "udp").unwrap());
    let mut changes = viewer.sdp_api();
    let cid = changes.add_channel("input".into());
    let (offer, pending) = changes.apply().unwrap();
    let (mut host, answer) = HostSession::accept(
        &offer.to_sdp_string(), &["127.0.0.1".parse().unwrap()], &rd_host::IceConfig::default(), |_| {},
    ).await.unwrap();
    let selection = Arc::new(DisplaySelection::new(vec![DisplayInfo {
        key: "primary".into(), name: "Primary".into(), x: 0, y: 0, width: 1920, height: 1080, primary: true,
    }], None).unwrap());
    host.set_display_selection(Some(selection.clone()));
    viewer.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let host_stop = stop.clone();
    let (_cand_tx, cand_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_audio_tx, audio_rx) = tokio::sync::mpsc::channel(8);
    let (_video_tx, video_rx) = tokio::sync::mpsc::channel(1);
    let host_task = tokio::spawn(async move {
        host.run(Arc::new(Mutex::new(RecordingInjector::default())), host_stop,
            Arc::new(std::sync::atomic::AtomicU32::new(1_000_000)),
            Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicU32::new(1)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await
    });
    let completed = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut buf = vec![0; 2000];
        while Instant::now() < deadline {
            for event in drive(&mut viewer, &socket, &mut buf) {
                if let Event::ChannelData(message) = event {
                    if message.id != cid { continue; }
                    if let Ok(DisplayMessage::DisplayState { selected, error, .. }) =
                        serde_json::from_slice(&message.data)
                    {
                        assert_eq!(selected, "primary");
                        if error.is_some() { return true; }
                        let request = DisplayMessage::SelectDisplay { key: "missing".into() };
                        assert!(viewer.channel(cid).unwrap().write(false, &serde_json::to_vec(&request).unwrap()).unwrap());
                    }
                }
            }
        }
        false
    }).await.unwrap();
    stop.store(true, Ordering::Relaxed);
    host_task.await.unwrap().unwrap();
    assert!(completed, "display state exchange timed out");
    assert_eq!(selection.active().key, "primary");
}
