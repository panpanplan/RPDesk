use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::input::InputInjector;
use rd_ice::mux::IceTransport;
use rd_ice::stun;
use rd_ice::turn::{TurnClient, TurnConfig};
use rd_protocol::{ClipboardCommand, InputEvent, MediaCommand, VideoQuality};
use str0m::bwe::Bitrate;
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

mod file_transfer;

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

/// 输入注入 worker：OS 注入（CGEvent/SendInput）可能因系统调用或互斥锁阻塞，
/// 不能跑在 str0m 事件循环线程上（一次卡顿会拖住收包/心跳/媒体发送）。
///
/// 单个 worker 线程 + 单生产者 std mpsc 通道：同一 run 循环发出的事件严格保序，
/// 高频 MouseMove 与点击/按键共用同一队列。Drop/shutdown 先丢 sender 再 join，
/// 保证 `HostSession::run` 返回前队列里的事件已全部注入、InputGuard 已释放按键。
struct InputWorker {
    tx: Option<std::sync::mpsc::Sender<InputEvent>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl InputWorker {
    fn start(injector: Arc<Mutex<dyn InputInjector>>) -> Result<Self, HostError> {
        let (tx, rx) = std::sync::mpsc::channel::<InputEvent>();
        let handle = std::thread::Builder::new()
            .name("rd-input-inject".to_string())
            .spawn(move || {
                let mut guard =
                    InputGuard { injector, keys: Default::default(), buttons: Vec::new() };
                while let Ok(event) = rx.recv() {
                    guard.apply(&event);
                }
                // rx 断开后 guard 在此 drop：自动释放仍按下的键/按钮。
            })?;
        Ok(Self { tx: Some(tx), handle: Some(handle) })
    }

    fn send(&self, event: InputEvent) {
        if let Some(tx) = &self.tx {
            // 接收端仅在 worker 线程 panic 时消失；此时输入注入已不可用，忽略即可。
            let _ = tx.send(event);
        }
    }

    fn shutdown(&mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InputWorker {
    fn drop(&mut self) {
        // 错误提前返回路径也要确定性地排空队列并 join，避免会话结束后输入线程游离。
        self.shutdown();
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

    #[test]
    fn worker_drains_in_order_and_releases_on_shutdown() {
        let recorder = Arc::new(Mutex::new(RecordingInjector::default()));
        let mut worker = InputWorker::start(recorder.clone()).unwrap();
        worker.send(InputEvent::Key { code: "KeyA".into(), pressed: true });
        for i in 0..50 {
            worker.send(InputEvent::MouseMove { x: f64::from(i) / 50.0, y: 0.5 });
        }
        worker.send(InputEvent::Key { code: "KeyA".into(), pressed: false });
        worker.shutdown();
        let events = &recorder.lock().unwrap().events;
        // shutdown 返回前 52 个事件必须全部按序注入（run() 返回后断言的依赖）
        assert_eq!(events.len(), 52);
        assert!(matches!(events[0], InputEvent::Key { pressed: true, .. }));
        assert!(matches!(events[51], InputEvent::Key { pressed: false, .. }));

        // 异常路径：只按下不抬起，drop worker 也必须释放按键
        let recorder2 = Arc::new(Mutex::new(RecordingInjector::default()));
        {
            let worker2 = InputWorker::start(recorder2.clone()).unwrap();
            worker2.send(InputEvent::Key { code: "KeyB".into(), pressed: true });
        }
        let events2 = &recorder2.lock().unwrap().events;
        assert!(events2.contains(&InputEvent::Key { code: "KeyB".into(), pressed: false }));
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
    /// 协商后的 RTP payload type 缓存，避免每帧/每音频包遍历 payload_params；
    /// 每次 MediaAdded（含重协商）时清空并在下一次发送时惰性重建。
    video_pt: Option<str0m::media::Pt>,
    audio_pt: Option<str0m::media::Pt>,
    clipboard_receive: bool,
    clipboard_share: bool,
    displays: Option<Arc<rd_core::capture::DisplaySelection>>,
    /// 远程声音是否启用（观看端静音时置 false，音频线程跳过编码）。
    audio_enabled: Option<Arc<AtomicBool>>,
    file_directory: Option<std::path::PathBuf>,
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

        let mut session = Self { rtc, transport, video_mid: None, audio_mid: None, video_pt: None, audio_pt: None, clipboard_receive: false, clipboard_share: false, displays: None, audio_enabled: None, file_directory: None };
        let (_timeout, events) = session.drain().await?;
        for ev in events {
            if let Event::MediaAdded(m) = ev {
                match m.kind {
                    MediaKind::Video => { session.video_mid = Some(m.mid); session.video_pt = None; }
                    MediaKind::Audio => { session.audio_mid = Some(m.mid); session.audio_pt = None; }
                }
            }
        }
        Ok((session, answer.to_sdp_string()))
    }

    /// Clipboard writes require an explicit local opt-in for each session.
    pub fn set_clipboard_receive(&mut self, enabled: bool) {
        self.clipboard_receive = enabled;
    }

    pub fn set_clipboard_share(&mut self, enabled: bool) {
        self.clipboard_share = enabled;
    }

    pub fn set_display_selection(&mut self, displays: Option<Arc<rd_core::capture::DisplaySelection>>) {
        self.displays = displays;
    }

    pub fn set_audio_gate(&mut self, audio_enabled: Arc<AtomicBool>) {
        self.audio_enabled = Some(audio_enabled);
    }

    pub fn set_file_directory(&mut self, directory: Option<std::path::PathBuf>) {
        self.file_directory = directory;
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
        resolution: Arc<AtomicU64>,
        bitrate_range: (u32, u32),
        mut candidate_rx: mpsc::UnboundedReceiver<String>,
        mut audio_rx: mpsc::Receiver<Vec<u8>>,
        mut video_rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<(), HostError> {
        // 输入注入移出媒体 run loop：OS 注入阻塞不再卡住 str0m 收发包循环。
        let mut input = InputWorker::start(injector)?;
        let (clipboard_reply_tx, mut clipboard_reply_rx) = mpsc::channel::<ClipboardCommand>(4);
        let clipboard_tx = if self.clipboard_receive {
            let (tx, mut rx) = mpsc::channel::<(String, Option<u32>)>(1);
            let replies = clipboard_reply_tx.clone();
            tokio::task::spawn_blocking(move || {
                while let Some((text, request_id)) = rx.blocking_recv() {
                    let result = rd_core::clipboard::write_text(text);
                    if let Err(error) = &result {
                        eprintln!("clipboard write failed: {error}");
                    }
                    if let Some(request_id) = request_id {
                        let reply = ClipboardCommand::ClipboardWriteResult { request_id, error: result.err() };
                        if replies.blocking_send(reply).is_err() { break; }
                    }
                }
            });
            Some(tx)
        } else { None };
        let clipboard_read_tx = if self.clipboard_share {
            let (tx, mut rx) = mpsc::channel::<u32>(1);
            let replies = clipboard_reply_tx.clone();
            let can_write = self.clipboard_receive;
            tokio::task::spawn_blocking(move || {
                while let Some(request_id) = rx.blocking_recv() {
                    let reply = match rd_core::clipboard::read_optional_text() {
                        Ok(text) => ClipboardCommand::ClipboardResponse { request_id, text: text.unwrap_or_default(), can_write },
                        Err(message) => ClipboardCommand::ClipboardError { request_id, message },
                    };
                    if replies.blocking_send(reply).is_err() { break; }
                }
            });
            Some(tx)
        } else { None };
        let mut last_clipboard = None::<Instant>;
        let mut last_clipboard_read = None::<Instant>;
        let mut display_revision = None;
        // 能力位（文件传输总开关）在 input 通道打开后独立推送一次；通道重开时复位。
        let mut capabilities_sent = false;
        let (file_reply_tx, mut file_reply_rx) = mpsc::channel::<file_transfer::FileOutbound>(4);
        let mut file_reply_tx = Some(file_reply_tx);
        let mut file_channel = None;
        let mut input_channel = None;
        // 独立的高频鼠标移动通道（浏览器侧以 ordered=false/maxRetransmits=0 创建）。
        // 与可靠有序的 input 通道分离，避免丢失/乱序的光标包阻塞点击、按键和控制消息。
        let mut mouse_channel = None;
        let mut file_tx: Option<mpsc::Sender<(bool, Vec<u8>)>> = None;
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
                        MediaKind::Video => { self.video_mid = Some(m.mid); self.video_pt = None; }
                        MediaKind::Audio => { self.audio_mid = Some(m.mid); self.audio_pt = None; }
                    },
                    Event::KeyframeRequest(_) => { keyframe.store(true, Ordering::Relaxed); }
                    Event::ChannelOpen(id, label) if label == "input" && input_channel.is_none() => {
                        input_channel = Some(id);
                        display_revision = None;
                        capabilities_sent = false;
                    }
                    Event::ChannelClose(id) if input_channel == Some(id) => {
                        input_channel = None;
                        capabilities_sent = false;
                    }
                    Event::ChannelOpen(id, label) if label == "mouse" && mouse_channel.is_none() => {
                        mouse_channel = Some(id);
                    }
                    Event::ChannelClose(id) if mouse_channel == Some(id) => { mouse_channel = None; }
                    Event::ChannelData(d) if mouse_channel == Some(d.id) && !d.binary => {
                        // 只接受 mouse_move：高频光标位置允许丢帧/乱序，注入最新坐标即可。
                        if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                            if matches!(ev, InputEvent::MouseMove { .. }) {
                                input.send(ev);
                            }
                        }
                    }
                    Event::ChannelOpen(id, label) if label == "files" && file_reply_tx.is_some() => {
                        file_channel = Some(id);
                        let (tx, mut rx) = mpsc::channel::<(bool, Vec<u8>)>(4);
                        file_tx = Some(tx);
                        let replies = file_reply_tx.take().unwrap();
                        // file_directory 仅在被控端「允许远程文件管理与双向传输」开启时被设置；
                        // 其 Some/None 即总开关状态，FileSession 据此在入口拒绝一切操作。
                        let directory = self.file_directory.clone();
                        let file_enabled = directory.is_some();
                        tokio::task::spawn_blocking(move || {
                            let mut session = file_transfer::FileSession::new(directory, file_enabled);
                            while let Some((binary, data)) = rx.blocking_recv() {
                                for outbound in session.handle(binary, &data) {
                                    if replies.blocking_send(outbound).is_err() {
                                        return;
                                    }
                                }
                            }
                        });
                    }
                    Event::ChannelClose(id) if file_channel == Some(id) => {
                        file_channel = None;
                        file_tx = None;
                    }
                    Event::ChannelData(d) if file_channel == Some(d.id) => {
                        let limit = if d.binary { rd_protocol::file_transfer::FILE_CHUNK_BYTES } else { 4096 };
                        if d.data.len() > limit || file_tx.as_ref().is_none_or(|tx| tx.try_send((d.binary, d.data)).is_err()) {
                            if let Some(mut channel) = self.rtc.channel(d.id) {
                                let reply = rd_protocol::file_transfer::FileReply::error("传输队列已满或请求过大");
                                let _ = channel.write(false, &serde_json::to_vec(&reply).unwrap_or_default());
                            }
                            file_tx = None;
                            file_channel = None;
                        }
                    }
                    Event::ChannelData(d) if input_channel == Some(d.id) && !d.binary => {
                        if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                            input.send(ev);
                        } else if let Ok(MediaCommand::Quality { quality: q }) = serde_json::from_slice(&d.data) {
                            let value = match q {
                                VideoQuality::Smooth => 0,
                                VideoQuality::Balanced => 1,
                                VideoQuality::High => 2,
                            };
                            quality.store(value, Ordering::Relaxed);
                            keyframe.store(true, Ordering::Relaxed);
                        } else if let Ok(MediaCommand::AudioMute { muted }) = serde_json::from_slice(&d.data) {
                            if let Some(gate) = &self.audio_enabled {
                                gate.store(!muted, Ordering::Relaxed);
                            }
                        } else if d.data.len() <= 64 * 1024 {
                            if d.data.len() <= 4096 {
                                if let Ok(rd_protocol::DisplayMessage::SelectDisplay { key }) =
                                    serde_json::from_slice(&d.data)
                                {
                                    if let Some(displays) = &self.displays {
                                        displays.request(&key);
                                        // 切屏后异步枚举新显示器支持的分辨率模式。
                                        let displays = displays.clone();
                                        tokio::task::spawn_blocking(move || {
                                            match rd_core::displayctl::list_modes(&key) {
                                                Ok(modes) => displays.set_modes(modes),
                                                Err(error) => eprintln!("display modes enumerate failed: {error}"),
                                            }
                                        });
                                    }
                                    continue;
                                }
                                if let Ok(rd_protocol::DisplayMessage::SetDisplayMode { width, height }) =
                                    serde_json::from_slice(&d.data)
                                {
                                    if let Some(displays) = &self.displays {
                                        let displays = displays.clone();
                                        let resolution = resolution.clone();
                                        let keyframe = keyframe.clone();
                                        // OS 显示切换可能耗时近 1 秒并阻塞在系统调用上，
                                        // 必须移出 str0m 事件循环；结果经 DisplaySelection
                                        // 的 revision/error 由 display_state 回送观看端。
                                        tokio::task::spawn_blocking(move || {
                                            let key = displays.active().key;
                                            match rd_core::displayctl::set_mode(&key, width, height) {
                                                Ok(()) => {
                                                    // 刷新失败时保留旧模式列表；尺寸覆盖仍要提交，
                                                    // 保证采集与鼠标映射跟随新分辨率。
                                                    let modes = match rd_core::displayctl::list_modes(&key) {
                                                        Ok(modes) => modes,
                                                        Err(error) => {
                                                            eprintln!("display modes refresh failed: {error}");
                                                            displays.modes()
                                                        }
                                                    };
                                                    // 尺寸 + 模式单次原子提交，只推进一次 revision。
                                                    displays.commit_display_mode(width, height, modes);
                                                    resolution.store(
                                                        ((width as u64) << 32) | height as u64,
                                                        Ordering::Relaxed,
                                                    );
                                                    // 分辨率变化后强制 IDR，避免解码器残留旧尺寸参考帧。
                                                    keyframe.store(true, Ordering::Relaxed);
                                                }
                                                Err(error) => displays.set_mode_error(error.to_string()),
                                            }
                                        });
                                    }
                                    continue;
                                }
                            }
                            if let Ok(ClipboardCommand::RequestClipboard { request_id }) = serde_json::from_slice(&d.data) {
                                let now = Instant::now();
                                if last_clipboard_read.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
                                    && clipboard_read_tx.as_ref().is_some_and(|tx| tx.try_send(request_id).is_ok())
                                { last_clipboard_read = Some(now); }
                            } else if let Ok(ClipboardCommand::SetClipboard { request_id, text }) = serde_json::from_slice(&d.data) {
                                let now = Instant::now();
                                let accepted = rd_protocol::valid_clipboard_text(&text)
                                    && last_clipboard.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
                                    && clipboard_tx.as_ref().is_some_and(|tx| tx.try_send((text, Some(request_id))).is_ok());
                                if accepted {
                                    last_clipboard = Some(now);
                                } else {
                                    let _ = clipboard_reply_tx.try_send(ClipboardCommand::ClipboardWriteResult {
                                        request_id, error: Some("剪贴板写入未获允许或队列繁忙".into()),
                                    });
                                }
                            } else if let (Some(tx), Ok(ClipboardCommand::ClipboardText { text })) =
                                (&clipboard_tx, serde_json::from_slice::<ClipboardCommand>(&d.data)) {
                                let now = Instant::now();
                                if rd_protocol::valid_clipboard_text(&text)
                                    && last_clipboard.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
                                    && tx.try_send((text, None)).is_ok()
                                {
                                    last_clipboard = Some(now);
                                }
                            }
                        }
                    }
                    Event::EgressBitrateEstimate(kind) => {
                        let bps = match kind {
                            str0m::bwe::BweKind::Twcc { estimate, .. } => estimate.as_u64(),
                            str0m::bwe::BweKind::Remb { estimate, .. } => estimate.as_u64(),
                            _ => bitrate_range.1 as u64,
                        } as u32;
                        // 码率天花板随实际编码分辨率联动（720p 4M / 1080p 8M /
                        // 1440p 12M / 更高 16M，再受协商硬上限封顶）；无活动显示器
                        // 的回环测试路径沿用固定硬上限。
                        let ceiling = match self.displays.as_ref() {
                            Some(displays) => {
                                let active = displays.active();
                                let (w, h) = rd_core::capture::effective_dimensions(
                                    resolution.load(Ordering::Relaxed),
                                    quality.load(Ordering::Relaxed),
                                    (active.width, active.height),
                                );
                                rd_core::capture::bitrate_ceiling_for_dimensions(
                                    w,
                                    h,
                                    bitrate_range.1,
                                )
                            }
                            None => bitrate_range.1,
                        };
                        bitrate.store(bps.clamp(bitrate_range.0, ceiling), Ordering::Relaxed);
                    }
                    Event::IceConnectionStateChange(s) => eprintln!("ice state: {s:?}"),
                    _ => {}
                }
            }

            // 能力位独立于显示器枚举/切屏开关：只要 input 通道打开就通告一次，
            // 避免用户只开文件传输、关闭「允许远程切换屏幕」时文件按钮永远禁用。
            if let Some(id) = input_channel {
                if !capabilities_sent {
                    let message = rd_protocol::DisplayMessage::Capabilities {
                        file_transfer: self.file_directory.is_some(),
                    };
                    if let Some(mut channel) = self.rtc.channel(id) {
                        if channel.write(false, &serde_json::to_vec(&message).unwrap_or_default()).is_ok() {
                            capabilities_sent = true;
                        }
                    }
                }
            }

            if let (Some(id), Some(displays)) = (input_channel, &self.displays) {
                let (revision, choices, selected, error) = displays.snapshot();
                if display_revision != Some(revision) {
                    let file_transfer = self.file_directory.is_some();
                    let message = rd_protocol::DisplayMessage::DisplayState {
                        displays: choices.into_iter().map(|d| rd_protocol::DisplayChoice {
                            key: d.key, name: d.name, width: d.width, height: d.height, primary: d.primary,
                        }).collect(), selected, error,
                        modes: displays.modes(),
                        file_transfer,
                    };
                    if let Some(mut channel) = self.rtc.channel(id) {
                        if channel.write(false, &serde_json::to_vec(&message).unwrap_or_default()).is_ok() {
                            display_revision = Some(revision);
                        }
                    }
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
                    Some(reply) = clipboard_reply_rx.recv() => {
                        if let Some(mut channel) = input_channel.and_then(|id| self.rtc.channel(id)) {
                            let _ = channel.write(false, &serde_json::to_vec(&reply).unwrap_or_default());
                        }
                    }
                    Some(outbound) = file_reply_rx.recv() => {
                        if let Some(mut channel) = file_channel.and_then(|id| self.rtc.channel(id)) {
                            match outbound {
                                file_transfer::FileOutbound::Json(reply) => {
                                    let _ = channel.write(false, &serde_json::to_vec(&reply).unwrap_or_default());
                                }
                                file_transfer::FileOutbound::Chunk(bytes) => {
                                    let _ = channel.write(true, &bytes);
                                }
                            }
                        }
                    }
                    r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                    Some(r) = self.transport.recv_turn(&mut turn_buf) => { self.feed(r?, &turn_buf).await?; }
                    Some(c) = candidate_rx.recv() => { let _ = self.add_remote_candidate(&c); }
                    Some(packet) = audio_rx.recv() => { self.send_audio(packet, &mut audio_clock); }
                    Some(data) = video_rx.recv() => { self.send_video(data, start); }
                    _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
                }
            } else {
                tokio::select! {
                    Some(reply) = clipboard_reply_rx.recv() => {
                        if let Some(mut channel) = input_channel.and_then(|id| self.rtc.channel(id)) {
                            let _ = channel.write(false, &serde_json::to_vec(&reply).unwrap_or_default());
                        }
                    }
                    Some(outbound) = file_reply_rx.recv() => {
                        if let Some(mut channel) = file_channel.and_then(|id| self.rtc.channel(id)) {
                            match outbound {
                                file_transfer::FileOutbound::Json(reply) => {
                                    let _ = channel.write(false, &serde_json::to_vec(&reply).unwrap_or_default());
                                }
                                file_transfer::FileOutbound::Chunk(bytes) => {
                                    let _ = channel.write(true, &bytes);
                                }
                            }
                        }
                    }
                    r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                    Some(c) = candidate_rx.recv() => { let _ = self.add_remote_candidate(&c); }
                    Some(packet) = audio_rx.recv() => { self.send_audio(packet, &mut audio_clock); }
                    Some(data) = video_rx.recv() => { self.send_video(data, start); }
                    _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
                }
            }
        }
        // 确定性排空输入队列并 join worker：run() 返回后调用方即可断言全部输入已注入。
        input.shutdown();
        Ok(())
    }

    fn send_audio(&mut self, packet: Vec<u8>, audio_clock: &mut u64) {
        if let Some(mid) = self.audio_mid {
            if let Some(writer) = self.rtc.writer(mid) {
                if self.audio_pt.is_none() {
                    self.audio_pt = writer.payload_params().next().map(|p| p.pt());
                }
                if let Some(pt) = self.audio_pt {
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
                if self.video_pt.is_none() {
                    self.video_pt = writer.payload_params().next().map(|p| p.pt());
                }
                if let Some(pt) = self.video_pt {
                    let media_time = (Instant::now() - start).into();
                    if let Err(e) = writer.write(pt, Instant::now(), media_time, data) {
                        eprintln!("video write error: {e}");
                    }
                }
            }
        }
    }
}
