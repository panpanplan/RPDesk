use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::input::InputInjector;
use rd_ice::mux::IceTransport;
use rd_ice::stun;
use rd_ice::turn::{TurnClient, TurnConfig};
use rd_protocol::{InputEvent, MediaCommand, VideoQuality};
use str0m::bwe::Bitrate;
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// 会话异常结束时释放仍按下的键和鼠标按钮。
struct InputGuard {
    injector: Arc<Mutex<dyn InputInjector>>,
    keys: std::collections::HashSet<String>,
    buttons: Vec<rd_protocol::MouseButton>,
}

impl InputGuard {
    fn apply(&mut self, event: &InputEvent) {
        if let Err(error) = self.injector.lock().unwrap().apply(event) {
            eprintln!("input inject error: {error}");
            return;
        }
        match event {
            InputEvent::Key { code, pressed: true } => { self.keys.insert(code.clone()); }
            InputEvent::Key { code, pressed: false } => { self.keys.remove(code); }
            InputEvent::MouseButton { button, pressed: true } => {
                if !self.buttons.contains(button) { self.buttons.push(*button); }
            }
            InputEvent::MouseButton { button, pressed: false } => self.buttons.retain(|b| b != button),
            _ => {}
        }
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        let mut injector = self.injector.lock().unwrap();
        for code in self.keys.drain() {
            let _ = injector.apply(&InputEvent::Key { code, pressed: false });
        }
        for button in self.buttons.drain(..) {
            let _ = injector.apply(&InputEvent::MouseButton { button, pressed: false });
        }
    }
}

#[cfg(test)]
mod input_guard_tests {
    use super::*;
    use rd_core::input::RecordingInjector;

    #[test]
    fn releases_pressed_inputs_on_drop() {
        let recorder = Arc::new(Mutex::new(RecordingInjector::default()));
        {
            let mut guard = InputGuard { injector: recorder.clone(), keys: Default::default(), buttons: Vec::new() };
            guard.apply(&InputEvent::Key { code: "KeyA".into(), pressed: true });
            guard.apply(&InputEvent::MouseButton { button: rd_protocol::MouseButton::Left, pressed: true });
        }
        let events = &recorder.lock().unwrap().events;
        assert!(events.contains(&InputEvent::Key { code: "KeyA".into(), pressed: false }));
        assert!(events.contains(&InputEvent::MouseButton { button: rd_protocol::MouseButton::Left, pressed: false }));
    }
}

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

/// ICE 服务器配置（M3）。None 表示纯 host 候选（局域网/回环）。
#[derive(Clone, Default)]
pub struct IceConfig {
    pub stun_server: Option<String>,
    pub turn: Option<TurnConfig>,
}

pub struct HostSession {
    rtc: Rtc,
    transport: IceTransport,
    video_mid: Option<Mid>,
    audio_mid: Option<Mid>,
}

/// 非回环 IPv4 网卡地址。
pub fn lan_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if !v4.ip.is_loopback() {
                    out.push(IpAddr::V4(v4.ip));
                }
            }
        }
    }
    out
}

async fn resolve(server: &str) -> std::io::Result<SocketAddr> {
    tokio::net::lookup_host(server)
        .await?
        .next()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "resolve failed"))
}

impl HostSession {
    /// 接受 offer，收集 host/srflx/relay 候选（每得到一个调 on_candidate），返回 (会话, answer)。
    pub async fn accept(
        offer_sdp: &str,
        advertise_ips: &[IpAddr],
        ice_cfg: &IceConfig,
        on_candidate: impl Fn(String),
    ) -> Result<(Self, String), HostError> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        let port = socket.local_addr()?.port();
        let mut rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .enable_bwe(Some(Bitrate::bps(2_000_000)))
            .build(Instant::now());

        let ips: Vec<IpAddr> = if advertise_ips.is_empty() {
            vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)]
        } else {
            advertise_ips.to_vec()
        };
        let base = SocketAddr::new(ips[0], port);

        // host 候选
        for ip in &ips {
            let c = Candidate::host(SocketAddr::new(*ip, port), "udp")?;
            rtc.add_local_candidate(c.clone());
            on_candidate(c.to_sdp_string());
        }
        // srflx（在媒体 socket 上做 STUN binding）
        if let Some(server) = &ice_cfg.stun_server {
            if let Ok(sa) = resolve(server).await {
                if let Ok(mapped) = stun::srflx(&socket, sa).await {
                    if let Ok(c) = Candidate::server_reflexive(mapped, base, "udp") {
                        rtc.add_local_candidate(c.clone());
                        on_candidate(c.to_sdp_string());
                    }
                }
            }
        }
        // relay（TURN）
        let turn = if let Some(cfg) = &ice_cfg.turn {
            match TurnClient::connect(cfg.clone()).await {
                Ok(t) => {
                    let relay_addr = t.relay_addr();
                    if let Ok(c) = Candidate::relayed(relay_addr, socket.local_addr()?, "udp") {
                        rtc.add_local_candidate(c.clone());
                        on_candidate(c.to_sdp_string());
                    }
                    Some(t)
                }
                Err(e) => {
                    eprintln!("turn connect failed (no relay candidate): {e}");
                    None
                }
            }
        } else {
            None
        };

        let transport = IceTransport::new(socket, turn, base)?;
        let offer = SdpOffer::from_sdp_string(offer_sdp)?;
        let answer = rtc.sdp_api().accept_offer(offer)?;

        let mut session = Self { rtc, transport, video_mid: None, audio_mid: None };
        let (_timeout, events) = session.drain().await?;
        for ev in events {
            if let Event::MediaAdded(m) = ev {
                match m.kind {
                    MediaKind::Video => session.video_mid = Some(m.mid),
                    MediaKind::Audio => session.audio_mid = Some(m.mid),
                }
            }
        }
        Ok((session, answer.to_sdp_string()))
    }

    /// 注入主控 trickle 来的候选；relay 候选登记到 mux 用于发送路由。
    pub fn add_remote_candidate(&mut self, sdp: &str) -> Result<(), HostError> {
        let c = Candidate::from_sdp_string(sdp)?;
        if c.kind() == str0m::CandidateKind::Relayed {
            self.transport.add_peer_relay(c.addr());
        }
        self.rtc.add_remote_candidate(c);
        Ok(())
    }

    async fn drain(&mut self) -> Result<(Instant, Vec<Event>), HostError> {
        let mut events = Vec::new();
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(t) => return Ok((t, events)),
                Output::Transmit(t) => {
                    self.transport.send(&t.contents, t.destination).await?;
                }
                Output::Event(e) => events.push(e),
            }
        }
    }

    async fn feed(&mut self, inc: rd_ice::mux::Incoming, buf: &[u8]) -> Result<(), HostError> {
        let receive = Receive {
            proto: Protocol::Udp,
            source: inc.source,
            destination: inc.dest,
            contents: (&buf[..inc.n])
                .try_into()
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large"))?,
        };
        self.rtc.handle_input(Input::Receive(Instant::now(), receive))?;
        Ok(())
    }

    /// async 运行：video_rx/audio_rx 送入 str0m，处理输入/关键帧/BWE/候选注入。
    pub async fn run(
        mut self,
        injector: Arc<Mutex<dyn InputInjector>>,
        stop: Arc<AtomicBool>,
        bitrate: Arc<AtomicU32>,
        keyframe: Arc<AtomicBool>,
        quality: Arc<AtomicU32>,
        bitrate_range: (u32, u32),
        mut candidate_rx: mpsc::UnboundedReceiver<String>,
        mut audio_rx: mpsc::UnboundedReceiver<Vec<u8>>,
        mut video_rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<(), HostError> {
        let mut input = InputGuard { injector, keys: Default::default(), buttons: Vec::new() };
        let start = Instant::now();
        let mut media_buf = vec![0u8; 2000];
        let mut turn_buf = vec![0u8; 2000];
        let mut audio_clock: u64 = 0;

        loop {
            if stop.load(Ordering::Relaxed) || !self.rtc.is_alive() {
                break;
            }
            let (timeout, events) = self.drain().await?;
            for ev in events {
                match ev {
                    Event::MediaAdded(m) => match m.kind {
                        MediaKind::Video => self.video_mid = Some(m.mid),
                        MediaKind::Audio => self.audio_mid = Some(m.mid),
                    },
                    Event::KeyframeRequest(_) => { keyframe.store(true, Ordering::Relaxed); }
                    Event::ChannelData(d) => {
                        if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                            input.apply(&ev);
                        } else if let Ok(MediaCommand::Quality { quality: q }) = serde_json::from_slice(&d.data) {
                            let value = match q {
                                VideoQuality::Smooth => 0,
                                VideoQuality::Balanced => 1,
                                VideoQuality::High => 2,
                            };
                            quality.store(value, Ordering::Relaxed);
                            keyframe.store(true, Ordering::Relaxed);
                        }
                    }
                    Event::EgressBitrateEstimate(kind) => {
                        let bps = match kind {
                            str0m::bwe::BweKind::Twcc { estimate, .. } => estimate.as_u64(),
                            str0m::bwe::BweKind::Remb { estimate, .. } => estimate.as_u64(),
                            _ => bitrate_range.1 as u64,
                        } as u32;
                        bitrate.store(bps.clamp(bitrate_range.0, bitrate_range.1), Ordering::Relaxed);

                    }
                    Event::IceConnectionStateChange(s) => eprintln!("ice state: {s:?}"),
                    _ => {}
                }
            }

            // str0m 漏桶 pacer 每发一包即置 gate，须再喂 Timeout 才发下一包；
            // 只在 sleep 分支喂会被常就绪的 audio_rx 饿死，故到期立即喂。
            let now = Instant::now();
            if now >= timeout {
                self.rtc.handle_input(Input::Timeout(now))?;
                continue;
            }

            let wait = timeout
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            let sleep = tokio::time::sleep(wait);
            tokio::pin!(sleep);

            if self.transport.has_turn() {
                tokio::select! {
                    r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                    Some(r) = self.transport.recv_turn(&mut turn_buf) => { self.feed(r?, &turn_buf).await?; }
                    Some(c) = candidate_rx.recv() => { let _ = self.add_remote_candidate(&c); }
                    Some(packet) = audio_rx.recv() => { self.send_audio(packet, &mut audio_clock); }
                    Some(data) = video_rx.recv() => { self.send_video(data, start); }
                    _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
                }
            } else {
                tokio::select! {
                    r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                    Some(c) = candidate_rx.recv() => { let _ = self.add_remote_candidate(&c); }
                    Some(packet) = audio_rx.recv() => { self.send_audio(packet, &mut audio_clock); }
                    Some(data) = video_rx.recv() => { self.send_video(data, start); }
                    _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
                }
            }
        }
        Ok(())
    }

    fn send_audio(&mut self, packet: Vec<u8>, audio_clock: &mut u64) {
        if let Some(mid) = self.audio_mid {
            if let Some(writer) = self.rtc.writer(mid) {
                let pt = writer.payload_params().nth(0).map(|p| p.pt());
                if let Some(pt) = pt {
                    let audio_time = str0m::media::MediaTime::new(*audio_clock, str0m::media::Frequency::FORTY_EIGHT_KHZ);
                    let _ = writer.write(pt, Instant::now(), audio_time, packet);
                    *audio_clock += 960;
                }
            }
        }
    }

    fn send_video(&mut self, data: Vec<u8>, start: Instant) {
        if !self.rtc.is_connected() { return; }  // M-2：握手期间不写，避免陈旧 GOP 中段
        if let Some(mid) = self.video_mid {
            if let Some(writer) = self.rtc.writer(mid) {
                let pt = writer.payload_params().nth(0).map(|p| p.pt());
                if let Some(pt) = pt {
                    let media_time = (Instant::now() - start).into();
                    if let Err(e) = writer.write(pt, Instant::now(), media_time, data) {
                        eprintln!("video write error: {e}");
                    }
                }
            }
        }
    }
}
