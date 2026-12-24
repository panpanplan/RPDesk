import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const conn = $<HTMLSpanElement>("conn");
const myid = $<HTMLElement>("myid");
const code = $<HTMLElement>("code");
const hoststatus = $<HTMLDivElement>("hoststatus");
const viewerstatus = $<HTMLDivElement>("viewerstatus");
const target = $<HTMLInputElement>("target");
const remotecode = $<HTMLInputElement>("remotecode");
const sessionSec = $<HTMLElement>("session");
const sessioninfo = $<HTMLSpanElement>("sessioninfo");
const video = $<HTMLVideoElement>("screen");

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;
let currentSession: string | null = null;
let remoteAudio: HTMLAudioElement | null = null;
let audioMuted = false;

function sendInput(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

let pendingCandidates: string[] = [];
let remoteSet = false;

async function startViewer(session: string) {
  currentSession = session;
  pendingCandidates = [];
  remoteSet = false;
  const iceServers = await invoke<any[]>("ice_servers");
  pc = new RTCPeerConnection({ iceServers });
  pc.addTransceiver("video", { direction: "recvonly" });
  pc.addTransceiver("audio", { direction: "recvonly" });
  dc = pc.createDataChannel("input");
  dc.onopen = () => {
    viewerstatus.textContent = "已连接";
    sessionSec.hidden = false;
    sessioninfo.textContent = `会话 ${session.slice(0, 8)}`;
  };
  pc.ontrack = (e) => {
    if (e.track.kind === "video") {
      video.srcObject = e.streams[0] ?? new MediaStream([e.track]);
      video.play().catch(() => {});
    } else {
      remoteAudio = new Audio();
      remoteAudio.muted = audioMuted;
      remoteAudio.srcObject = e.streams[0] ?? new MediaStream([e.track]);
      remoteAudio.play().catch(() => {});
    }
  };
  pc.oniceconnectionstatechange = () => {
    if (pc?.iceConnectionState === "failed" || pc?.iceConnectionState === "disconnected") viewerstatus.textContent = "连接断开";
  };
  // trickle ICE：候选逐个发往被控端
  pc.onicecandidate = (e) => {
    if (e.candidate && currentSession) {
      invoke("viewer_candidate", { session: currentSession, candidate: e.candidate.candidate }).catch(() => {});
    }
  };
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await invoke("viewer_signal", { session, sdp: pc.localDescription!.sdp });
}

async function applyRemoteCandidate(candidate: string) {
  if (!pc) return;
  if (remoteSet) {
    await pc.addIceCandidate({ candidate }).catch(() => {});
  } else {
    pendingCandidates.push(candidate);
  }
}

async function flushCandidates() {
  if (!pc) return;
  for (const c of pendingCandidates) await pc.addIceCandidate({ candidate: c }).catch(() => {});
  pendingCandidates = [];
}

function teardown() {
  pc?.close(); pc = null; dc = null;
  video.srcObject = null;
  if (remoteAudio) { remoteAudio.srcObject = null; remoteAudio = null; }
  sessionSec.hidden = true;
  currentSession = null;
}

$("connect").addEventListener("click", async () => {
  const t = target.value.trim();
  const c = remotecode.value.trim();
  if (t.length !== 9 || c.length !== 6) { viewerstatus.textContent = "请输入 9 位识别码和 6 位验证码"; return; }
  viewerstatus.textContent = "请求中…";
  await invoke("viewer_request", { target: t, code: c });
});

$("refresh").addEventListener("click", async () => { code.textContent = await invoke<string>("refresh_code"); });
$("disconnect").addEventListener("click", async () => {
  if (currentSession) await invoke("disconnect", { session: currentSession });
  teardown(); viewerstatus.textContent = "";
});
$("mute").addEventListener("click", () => {
  audioMuted = !audioMuted;
  if (remoteAudio) remoteAudio.muted = audioMuted;
  $("mute").textContent = audioMuted ? "取消静音" : "静音";
});

listen<{ state: string }>("sig://state", (e) => {
  conn.textContent = e.payload.state === "online" ? "在线" : e.payload.state === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", e.payload.state === "online");
  if (e.payload.state === "online") {
    invoke<string | null>("get_identity").then((id) => { if (id) myid.textContent = id; });
    invoke<string>("get_code").then((c) => (code.textContent = c));
  }
});
listen<{ id: string }>("sig://registered", (e) => { myid.textContent = e.payload.id; });
listen<{ code: string }>("host://code", (e) => { code.textContent = e.payload.code; });
listen<{ session: string }>("host://incoming", () => { hoststatus.textContent = "收到连接请求，认证中…"; });
listen<{ session: string }>("host://active", () => { hoststatus.textContent = "正在被远程控制"; });
listen<{ session: string }>("sig://requested", () => { viewerstatus.textContent = "已请求，等待认证…"; });
listen<{ session: string; ok: boolean; reason?: string }>("sig://auth_result", async (e) => {
  if (e.payload.ok) { viewerstatus.textContent = "认证通过，建立媒体…"; await startViewer(e.payload.session); }
  else viewerstatus.textContent = `认证失败：${e.payload.reason ?? "验证码错误"}`;
});
listen<{ session: string; sdp: string; kind: string }>("sig://signal", async (e) => {
  if (!pc) return;
  if (e.payload.kind === "answer") {
    await pc.setRemoteDescription({ type: "answer", sdp: e.payload.sdp });
    remoteSet = true;
    await flushCandidates();
  } else if (e.payload.kind === "candidate") {
    await applyRemoteCandidate(e.payload.sdp);
  }
});
listen<{ code: string; message: string }>("sig://error", (e) => { viewerstatus.textContent = `错误：${e.payload.message}`; });

video.addEventListener("mousemove", (e) => {
  const r = video.getBoundingClientRect();
  sendInput({ type: "mouse_move", x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height });
});
video.addEventListener("mousedown", (e) => { e.preventDefault(); sendInput({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: true }); });
video.addEventListener("mouseup", (e) => { sendInput({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: false }); });
video.addEventListener("wheel", (e) => { e.preventDefault(); sendInput({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY }); }, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());
window.addEventListener("keydown", (e) => { if (dc?.readyState === "open") { e.preventDefault(); sendInput({ type: "key", code: e.code, pressed: true }); } });
window.addEventListener("keyup", (e) => { if (dc?.readyState === "open") { e.preventDefault(); sendInput({ type: "key", code: e.code, pressed: false }); } });

invoke<string>("get_code").then((c) => (code.textContent = c));
invoke<string | null>("get_identity").then((id) => { if (id) myid.textContent = id; });
invoke<string>("get_state").then((s) => {
  conn.textContent = s === "online" ? "在线" : s === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", s === "online");
});

// 临时 E2E 诊断：渲染 fps / 音频电平 / 静音态
const dbg = document.createElement("div");
dbg.style.cssText = "position:fixed;top:0;right:0;background:#000c;color:#0f0;font:12px monospace;padding:4px;z-index:9999";
document.body.appendChild(dbg);
let lastFrames = 0;
let lastT = performance.now();
setInterval(async () => {
  if (!pc) { dbg.textContent = "no-pc"; return; }
  let frames = 0, level = -1, vw = video.videoWidth;
  const stats = await pc.getStats();
  stats.forEach((s: any) => {
    if (s.type === "inbound-rtp" && s.kind === "video") frames = Math.max(frames, s.framesDecoded ?? 0);
    if (s.type === "inbound-rtp" && s.kind === "audio") level = Math.max(level, s.audioLevel ?? -1);
  });
  const now = performance.now();
  const fps = ((frames - lastFrames) * 1000 / (now - lastT)).toFixed(1);
  lastFrames = frames; lastT = now;
  dbg.textContent = `vw=${vw} fps=${fps} frames=${frames} lvl=${level.toFixed(3)} amuted=${remoteAudio?.muted}`;
}, 1000);