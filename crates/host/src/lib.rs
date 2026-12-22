use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::Capture;
use rd_core::encode::VideoEncoder;
use rd_core::input::InputInjector;
use rd_protocol::InputEvent;
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("rtc: {0}")]
    Rtc(#[from] str0m::error::RtcError),
    #[error("sdp: {0}")]
    Sdp(#[from] str0m::error::SdpError),
    #[error("ice: {0}")]
    Ice(#[from] str0m::error::IceError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("capture: {0}")]
    Capture(String),
    #[error("encode: {0}")]
    Encode(String),
}

pub struct HostSession {
    rtc: Rtc,
    socket: UdpSocket,
    video_mid: Option<Mid>,
}

impl HostSession {
    /// 接受主控端 offer，返回 (会话, answer SDP)。
    /// 只启用 H264；绑定本机 UDP 端口并把 host candidate 写入 answer（非 trickle，M1 回环够用）。
    pub fn accept(offer_sdp: &str) -> Result<(Self, String), HostError> {
        // M1 回环：绑定 loopback。M2 换成真实网卡候选 + STUN/TURN。
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_nonblocking(false)?;
        let mut rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(socket.local_addr()?, "udp")?);
        let offer = SdpOffer::from_sdp_string(offer_sdp)?;
        let answer = rtc.sdp_api().accept_offer(offer)?;

        let mut session = Self { rtc, socket, video_mid: None };
        // accept_offer 是 mutation：drain 并把产生的包发出去（ICE 可能立即开始）
        let (_timeout, events) = session.drain()?;
        for ev in events {
            if let Event::MediaAdded(m) = ev {
                if m.kind == MediaKind::Video {
                    session.video_mid = Some(m.mid);
                }
            }
        }
        Ok((session, answer.to_sdp_string()))
    }

    /// drain poll_output 到 Timeout，发出所有 Transmit，收集事件交给调用方处理。
    fn drain(&mut self) -> Result<(Instant, Vec<Event>), HostError> {
        let mut events = Vec::new();
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(t) => return Ok((t, events)),
                Output::Transmit(t) => {
                    self.socket.send_to(&t.contents, t.destination)?;
                }
                Output::Event(e) => events.push(e),
            }
        }
    }

    /// 阻塞运行：捕获→编码→发送，处理输入/关键帧请求。stop 置位或连接断开时返回。
    pub fn run(
        mut self,
        mut capture: impl Capture,
        mut encoder: impl VideoEncoder,
        injector: Arc<Mutex<dyn InputInjector>>,
        stop: Arc<AtomicBool>,
        fps: u32,
    ) -> Result<(), HostError> {
        let frame_interval = Duration::from_millis(1000 / fps.max(1) as u64);
        let start = Instant::now();
        let mut last_frame = Instant::now() - frame_interval;
        let mut buf = vec![0u8; 2000];

        while !stop.load(Ordering::Relaxed) && self.rtc.is_alive() {
            let (timeout, events) = self.drain()?;
            for ev in events {
                match ev {
                    Event::MediaAdded(m) => {
                        if m.kind == MediaKind::Video {
                            self.video_mid = Some(m.mid);
                        }
                    }
                    Event::KeyframeRequest(_) => encoder.force_keyframe(),
                    Event::ChannelData(d) => {
                        if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                            if let Err(e) = injector.lock().unwrap().apply(&ev) {
                                eprintln!("input inject error: {e}");
                            }
                        }
                    }
                    Event::IceConnectionStateChange(s) => eprintln!("ice state: {s:?}"),
                    _ => {}
                }
            }

            let now = Instant::now();
            let next_frame = last_frame + frame_interval;
            if now >= next_frame && self.rtc.is_connected() {
                if let Some(mid) = self.video_mid {
                    let img = capture.capture().map_err(|e| HostError::Capture(e.to_string()))?;
                    let data = encoder.encode(&img).map_err(|e| HostError::Encode(e.to_string()))?;
                    if !data.is_empty() {
                        if let Some(mut writer) = self.rtc.writer(mid) {
                            let pt = writer.payload_params().nth(0).map(|p| p.pt());
                            if let Some(pt) = pt {
                                let media_time = (Instant::now() - start).into();
                                writer.write(pt, Instant::now(), media_time, data)?;
                            }
                        }
                    }
                    last_frame = Instant::now();
                    continue; // writer.write 是 mutation，回去 drain
                }
            }

            let wait = timeout
                .min(next_frame)
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            self.socket.set_read_timeout(Some(wait))?;
            match self.socket.recv_from(&mut buf) {
                Ok((n, source)) => {
                    let receive = Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.socket.local_addr()?,
                        contents: (&buf[..n])
                            .try_into()
                            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large"))?,
                    };
                    self.rtc.handle_input(Input::Receive(Instant::now(), receive))?;
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}