import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { normalizePoint, videoContentRect } from "./display-view";
import "./mobile.css";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const connectCard = $<HTMLElement>("connect-card");
const sessionView = $<HTMLElement>("session");
const video = $<HTMLVideoElement>("screen");
const audio = $<HTMLAudioElement>("remote-audio");
const status = $<HTMLElement>("status");
const selfInfo = $<HTMLElement>("self-info");
const targetInput = $<HTMLInputElement>("target");
const codeInput = $<HTMLInputElement>("code");
const connectButton = $<HTMLButtonElement>("connect");
const qualityButton = $<HTMLButtonElement>("quality-toggle");
const muteButton = $<HTMLButtonElement>("mute");
const rightClickButton = $<HTMLButtonElement>("right-click");
const keyboardButton = $<HTMLButtonElement>("keyboard");
const keyInput = $<HTMLInputElement>("key-input");
const stats = $<HTMLElement>("session-stats");

const QUALITIES = ["smooth", "balanced", "high"] as const;
const QUALITY_LABELS: Record<(typeof QUALITIES)[number], string> = {
  smooth: "流畅", balanced: "均衡", high: "高清",
};

let pc: RTCPeerConnection | null = null;
let inputDc: RTCDataChannel | null = null;
let mouseDc: RTCDataChannel | null = null;
let currentSession: string | null = null;
let pendingTarget: string | null = null;
let pendingCandidates: string[] = [];
let remoteSet = false;
let qualityIndex = 1;
let audioMuted = false;
let inputCaptured = false;
let pressedButtons = new Set<number>();
let statsTimer: ReturnType<typeof setInterval> | undefined;

function feedback(text: string) { status.textContent = text; }

/* ---------------- WebView 能力自检（Spike A） ---------------- */

function probeCapabilities(): string {
  const rtc = typeof RTCPeerConnection !== "undefined";
  const codecs = rtc && typeof RTCRtpReceiver?.getCapabilities === "function"
    ? RTCRtpReceiver.getCapabilities("video")?.codecs?.map(c => c.mimeType) ?? []
    : [];
  const audioCodecs = rtc && typeof RTCRtpReceiver?.getCapabilities === "function"
    ? RTCRtpReceiver.getCapabilities("audio")?.codecs?.map(c => c.mimeType) ?? []
    : [];
  return [
    `RTCPeerConnection: ${rtc}`,
    `createDataChannel: ${rtc && "createDataChannel" in RTCPeerConnection.prototype}`,
    `H.264 解码: ${codecs.some(c => c.toLowerCase().includes("h264"))}`,
    `Opus 解码: ${audioCodecs.some(c => c.toLowerCase().includes("opus"))}`,
    `安全上下文: ${window.isSecureContext}`,
    `origin: ${location.origin}`,
    `UA: ${navigator.userAgent}`,
  ].join("\n");
}
$("probe").textContent = probeCapabilities();

/* ---------------- 观看端 WebRTC ---------------- */

async function startViewer(session: string) {
  currentSession = session;
  pendingCandidates = [];
  remoteSet = false;
  const iceServers = await invoke<any[]>("ice_servers");
  pc = new RTCPeerConnection({ iceServers });
  pc.addTransceiver("video", { direction: "recvonly" });
  pc.addTransceiver("audio", { direction: "recvonly" });
  inputDc = pc.createDataChannel("input");
  mouseDc = pc.createDataChannel("mouse", { ordered: false, maxRetransmits: 0 });
  // 被控端只在允许文件能力时打开此通道，但标签/顺序必须与其 SDP 期望一致。
  const files = pc.createDataChannel("files");
  files.onclose = () => {};
  inputDc.onopen = () => {
    inputCaptured = true;
    sendQuality();
    if (audioMuted) sendInput({ type: "audio_mute", muted: true });
    feedback("已连接");
    connectCard.hidden = true;
    sessionView.hidden = false;
  };
  pc.ontrack = (e) => {
    if (e.track.kind === "video") {
      video.srcObject = e.streams[0] ?? new MediaStream([e.track]);
      void video.play().catch(() => {});
    } else {
      audio.muted = audioMuted;
      audio.srcObject = e.streams[0] ?? new MediaStream([e.track]);
      void audio.play().catch(() => {});
    }
  };
  pc.onicecandidate = (e) => {
    if (e.candidate && currentSession) {
      void invoke("viewer_candidate", { session: currentSession, candidate: e.candidate.candidate });
    }
  };
  pc.oniceconnectionstatechange = () => {
    const state = pc?.iceConnectionState;
    if (state === "failed" || state === "disconnected") feedback("连接中断：" + state);
  };
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await invoke("viewer_signal", { session, sdp: pc.localDescription!.sdp });

  statsTimer = setInterval(async () => {
    if (!pc) return;
    try {
      const report = await pc.getStats();
      let inbound: any = null;
      report.forEach((s) => { if (s.type === "inbound-rtp" && s.kind === "video") inbound = s; });
      if (inbound) stats.textContent = `${video.videoWidth}×${video.videoHeight} · ${inbound.framesDecoded ?? 0} 帧`;
    } catch { /* 页面销毁中 */ }
  }, 2000);
}

function teardown() {
  clearInterval(statsTimer);
  releaseInput();
  pc?.close(); pc = null;
  inputDc = null; mouseDc = null;
  video.srcObject = null; audio.srcObject = null;
  sessionView.hidden = true;
  connectCard.hidden = false;
  connectButton.disabled = false;
  currentSession = null;
  pendingTarget = null;
}

function sendInput(message: unknown) {
  if (inputDc?.readyState === "open") inputDc.send(JSON.stringify(message));
}
function sendQuality() { sendInput({ type: "quality", quality: QUALITIES[qualityIndex] }); }
function releaseInput() {
  for (const button of pressedButtons) sendInput({ type: "mouse_button", button: button === 2 ? "right" : "left", pressed: false });
  pressedButtons.clear();
  inputCaptured = false;
}

async function applyRemoteCandidate(candidate: string) {
  if (!pc) return;
  if (remoteSet) await pc.addIceCandidate({ candidate }).catch(() => {});
  else pendingCandidates.push(candidate);
}

/* ---------------- 触摸输入：复用桌面端的归一化坐标约定 ---------------- */

function normalized(clientX: number, clientY: number) {
  const rect = video.getBoundingClientRect();
  const content = videoContentRect(rect, video.videoWidth, video.videoHeight, "contain");
  return normalizePoint(clientX, clientY, content);
}

function sendMove(clientX: number, clientY: number) {
  if (!inputCaptured) return;
  const point = normalized(clientX, clientY);
  if (mouseDc?.readyState === "open") mouseDc.send(JSON.stringify({ type: "mouse_move", ...point }));
}

function sendButton(button: "left" | "right", pressed: boolean) {
  const index = button === "right" ? 2 : 0;
  if (pressed) pressedButtons.add(index); else pressedButtons.delete(index);
  sendInput({ type: "mouse_button", button, pressed });
}

let pointerDownAt = 0;
let longPressTimer: ReturnType<typeof setTimeout> | undefined;
let longPressed = false;
video.addEventListener("pointerdown", (e) => {
  if (!inputCaptured) return;
  e.preventDefault();
  video.setPointerCapture(e.pointerId);
  pointerDownAt = Date.now();
  longPressed = false;
  sendMove(e.clientX, e.clientY);
  longPressTimer = setTimeout(() => {
    longPressed = true;
    sendButton("right", true);
    sendButton("right", false);
  }, 600);
});
video.addEventListener("pointermove", (e) => {
  if (!inputCaptured || !pointerDownAt) return;
  e.preventDefault();
  clearTimeout(longPressTimer);
  sendMove(e.clientX, e.clientY);
});
function endPointer(e: PointerEvent) {
  if (!pointerDownAt) return;
  clearTimeout(longPressTimer);
  const quick = Date.now() - pointerDownAt < 600;
  pointerDownAt = 0;
  if (!longPressed && quick) {
    sendMove(e.clientX, e.clientY);
    sendButton("left", true);
    sendButton("left", false);
  }
}
video.addEventListener("pointerup", endPointer);
video.addEventListener("pointercancel", endPointer);
video.addEventListener("contextmenu", (e) => e.preventDefault());

/* ---------------- 工具栏 ---------------- */

qualityButton.addEventListener("click", () => {
  qualityIndex = (qualityIndex + 1) % QUALITIES.length;
  qualityButton.textContent = `画质：${QUALITY_LABELS[QUALITIES[qualityIndex]]}`;
  sendQuality();
});
muteButton.addEventListener("click", () => {
  audioMuted = !audioMuted;
  audio.muted = audioMuted;
  muteButton.textContent = audioMuted ? "取消静音" : "静音";
  sendInput({ type: "audio_mute", muted: audioMuted });
});
rightClickButton.addEventListener("click", () => { sendButton("right", true); sendButton("right", false); });
keyboardButton.addEventListener("click", () => {
  keyInput.hidden = !keyInput.hidden;
  if (!keyInput.hidden) keyInput.focus();
});
const SPECIAL_KEYS: Record<string, string> = {
  " ": "Space", "\n": "Enter", "\t": "Tab",
};
function keyCode(key: string): string | null {
  if (SPECIAL_KEYS[key]) return SPECIAL_KEYS[key];
  if (/^[a-zA-Z]$/.test(key)) return `Key${key.toUpperCase()}`;
  if (/^[0-9]$/.test(key)) return `Digit${key}`;
  return null;
}
keyInput.addEventListener("beforeinput", (e) => {
  const event = e as InputEvent;
  if (!inputCaptured || event.inputType !== "insertText" || !event.data) return;
  for (const char of event.data) {
    const code = keyCode(char);
    if (!code) continue;
    sendInput({ type: "key", code, pressed: true });
    sendInput({ type: "key", code, pressed: false });
  }
});
$("disconnect").addEventListener("click", () => {
  if (currentSession) void invoke("disconnect", { session: currentSession });
  teardown();
  feedback("已断开");
});
connectButton.addEventListener("click", () => {
  const target = targetInput.value.trim();
  const code = codeInput.value.trim();
  if (!target || !code) { feedback("请填写识别码与验证码"); return; }
  pendingTarget = target;
  connectButton.disabled = true;
  feedback("正在请求连接…");
  void invoke("viewer_request", { target, code }).catch((error: unknown) => {
    connectButton.disabled = false;
    feedback(`连接请求失败：${String(error)}`);
  });
});

/* ---------------- 信令事件 ---------------- */

listen<{ state: string }>("sig://state", (e) => {
  if (e.payload.state === "offline") feedback("信令服务离线");
});
listen<{ session: string; ok: boolean; reason?: string }>("sig://auth_result", async (e) => {
  if (e.payload.ok) {
    if (!pendingTarget) return;
    feedback("认证通过，正在建立画面…");
    try { await startViewer(e.payload.session); }
    catch (error) { teardown(); feedback(`建立会话失败：${String(error)}`); }
  } else {
    teardown();
    feedback(`认证失败：${e.payload.reason ?? "验证码错误"}`);
  }
});
listen<{ session: string; sdp: string; kind: string }>("sig://signal", async (e) => {
  if (!pc || e.payload.session !== currentSession) return;
  if (e.payload.kind === "answer") {
    await pc.setRemoteDescription({ type: "answer", sdp: e.payload.sdp });
    remoteSet = true;
    for (const c of pendingCandidates) await pc.addIceCandidate({ candidate: c }).catch(() => {});
    pendingCandidates = [];
  } else if (e.payload.kind === "candidate") {
    await applyRemoteCandidate(e.payload.sdp);
  }
});
listen<{ code: string; message: string }>("sig://error", (e) => {
  if (pendingTarget || currentSession) { teardown(); feedback(`连接失败：${e.payload.message}`); }
});
listen<{ session: string }>("sig://closed", (e) => {
  if (currentSession === e.payload.session) { teardown(); feedback("远程会话已关闭"); }
});
window.addEventListener("pagehide", () => { releaseInput(); try { pc?.close(); } catch { /* 销毁中 */ } });

/* ---------------- 启动 ---------------- */

async function bootstrap() {
  const [id, state] = await Promise.all([
    invoke<string | null>("get_identity").catch(() => null),
    invoke<string>("get_state").catch(() => "offline"),
  ]);
  selfInfo.textContent = id ? `本机识别码 ${id} · 信令 ${state}` : `信令 ${state}，等待注册`;
}
void bootstrap();
listen<{ id: string }>("sig://registered", (e) => {
  selfInfo.textContent = `本机识别码 ${e.payload.id} · 信令 online`;
});
