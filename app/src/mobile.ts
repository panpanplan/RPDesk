import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { normalizePoint, videoContentRect } from "./display-view";
import {
  MODIFIER_KEYS, TOOLBAR_KEYS, accumulateWheel, keyStrokesForText,
  shouldEmitWheel, twoPointerWheel,
  type GesturePoint, type WheelDelta,
} from "./mobile-input-core";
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
const keyboardPanel = $<HTMLElement>("keyboard-panel");
const keyInput = $<HTMLInputElement>("key-input");
const toolsToggle = $<HTMLButtonElement>("tools-toggle");
const toolButtons = $<HTMLElement>("tool-buttons");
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
let pressedKeys = new Set<string>();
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
      if (inbound) {
        stats.textContent = `${video.videoWidth}×${video.videoHeight} · ${inbound.framesDecoded ?? 0} 帧`
          + ` · input:${inputDc?.readyState ?? "-"} mouse:${mouseDc?.readyState ?? "-"} · ice:${pc.iceConnectionState}`;
      }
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
function releasePressedState() {
  for (const button of pressedButtons) sendInput({ type: "mouse_button", button: button === 2 ? "right" : "left", pressed: false });
  pressedButtons.clear();
  for (const code of pressedKeys) sendInput({ type: "key", code, pressed: false });
  pressedKeys.clear();
  pointers.clear();
  pendingMove = null;
  pendingWheel = { dx: 0, dy: 0 };
  document.querySelectorAll<HTMLButtonElement>("[data-mod]").forEach(b => b.setAttribute("aria-pressed", "false"));
}
function releaseInput() {
  releasePressedState();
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

// 单帧内合并 mouse_move 与双指滚动，避免高频 pointermove 淹没无序 mouse 通道。
const pointers = new Map<number, GesturePoint>();
let pendingMove: GesturePoint | null = null;
let pendingWheel: WheelDelta = { dx: 0, dy: 0 };
let frame = 0;
let lastTwo: [GesturePoint, GesturePoint] | null = null;
let pointerDownAt = 0;
let longPressTimer: ReturnType<typeof setTimeout> | undefined;
let longPressed = false;
let suppressTap = false;

function flushFrame() {
  frame = 0;
  if (pendingMove) { sendMove(pendingMove.x, pendingMove.y); pendingMove = null; }
  if (shouldEmitWheel(pendingWheel)) {
    sendInput({ type: "mouse_wheel", ...pendingWheel });
    pendingWheel = { dx: 0, dy: 0 };
  }
}
function requestFrame() { if (!frame) frame = requestAnimationFrame(flushFrame); }
function twoPointers(): [GesturePoint, GesturePoint] | null {
  if (pointers.size !== 2) return null;
  const [a, b] = [...pointers.values()];
  return [a, b];
}
function gestureChanged() {
  const now = twoPointers();
  if (now && lastTwo) pendingWheel = accumulateWheel(pendingWheel, twoPointerWheel(lastTwo, now));
  lastTwo = now;
  requestFrame();
}

video.addEventListener("pointerdown", (e) => {
  if (!inputCaptured) return;
  e.preventDefault();
  video.setPointerCapture(e.pointerId);
  pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  clearTimeout(longPressTimer);
  pointerDownAt = 0;
  if (pointers.size >= 2) {
    suppressTap = true;
    lastTwo = twoPointers();
    return;
  }
  longPressed = false;
  sendMove(e.clientX, e.clientY);
  pointerDownAt = Date.now();
  longPressTimer = setTimeout(() => {
    longPressed = true;
    sendButton("right", true);
    sendButton("right", false);
  }, 600);
});
video.addEventListener("pointermove", (e) => {
  if (!pointers.has(e.pointerId)) return;
  e.preventDefault();
  pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (pointers.size >= 2) { gestureChanged(); return; }
  clearTimeout(longPressTimer);
  pendingMove = { x: e.clientX, y: e.clientY };
  requestFrame();
});
function endPointer(e: PointerEvent) {
  if (!pointers.delete(e.pointerId)) return;
  clearTimeout(longPressTimer);
  lastTwo = pointers.size >= 2 ? twoPointers() : null;
  if (pointers.size > 0) { pointerDownAt = 0; return; }
  if (shouldEmitWheel(pendingWheel)) sendInput({ type: "mouse_wheel", ...pendingWheel });
  pendingWheel = { dx: 0, dy: 0 };
  const quick = pointerDownAt > 0 && Date.now() - pointerDownAt < 600;
  const single = !suppressTap;
  pointerDownAt = 0;
  longPressed = false;
  suppressTap = false;
  if (single && quick) {
    pendingMove = null;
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
  keyboardPanel.hidden = !keyboardPanel.hidden;
  keyboardButton.setAttribute("aria-pressed", String(!keyboardPanel.hidden));
  if (!keyboardPanel.hidden) { toolButtons.hidden = false; keyInput.focus(); }
});
toolsToggle.addEventListener("click", () => {
  toolButtons.hidden = !toolButtons.hidden;
  toolsToggle.setAttribute("aria-pressed", String(!toolButtons.hidden));
  toolsToggle.textContent = toolButtons.hidden ? "工具栏" : "收起";
});

// 常驻修饰键：按住状态一直保持，随后输入的字符/特殊键自然成为组合键。
document.querySelectorAll<HTMLButtonElement>("[data-mod]").forEach(button => {
  button.addEventListener("click", () => {
    const code = MODIFIER_KEYS[button.dataset.mod ?? ""];
    if (!code) return;
    const held = pressedKeys.has(code);
    if (held) pressedKeys.delete(code); else pressedKeys.add(code);
    sendInput({ type: "key", code, pressed: !held });
    button.setAttribute("aria-pressed", String(!held));
  });
});
document.querySelectorAll<HTMLButtonElement>("[data-key]").forEach(button => {
  button.addEventListener("click", () => {
    const code = TOOLBAR_KEYS[button.dataset.key ?? ""];
    if (!code) return;
    sendInput({ type: "key", code, pressed: true });
    sendInput({ type: "key", code, pressed: false });
  });
});
keyInput.addEventListener("beforeinput", (e) => {
  const event = e as InputEvent;
  if (!inputCaptured || event.inputType !== "insertText" || !event.data) return;
  for (const stroke of keyStrokesForText(event.data)) sendInput(stroke);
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
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) return;
  clearTimeout(longPressTimer);
  releasePressedState();
  feedback("已切到后台，按下状态已释放");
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
