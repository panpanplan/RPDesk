import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./style.css";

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
const home = $<HTMLElement>("home");
const connectButton = $<HTMLButtonElement>("connect");
const settingsDialog = $<HTMLDialogElement>("settings-dialog");
let pendingTarget: string | null = null;
let requestTimer: ReturnType<typeof setTimeout> | undefined;
let toastTimer: ReturnType<typeof setTimeout>;

function toast(message: string) {
  const el = $("toast");
  el.textContent = message;
  el.classList.add("visible");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("visible"), 2200);
}
const formatId = (id: string) => id.replace(/\D/g, "").slice(0, 9).replace(/(\d{3})(?=\d)/g, "$1 ");
function setIdentity(id: string) { myid.textContent = formatId(id); }
function feedback(message: string, error = false) {
  viewerstatus.textContent = message;
  viewerstatus.classList.toggle("error", error);
}
function finishRequest() {
  clearTimeout(requestTimer);
  requestTimer = undefined;
  pendingTarget = null;
  connectButton.disabled = false;
  target.disabled = false;
  remotecode.disabled = false;
}
async function copyCredential(value: string) {
  const digits = value.replace(/\D/g, "");
  if (!digits) { toast("信息尚未就绪"); return; }
  try {
    await navigator.clipboard.writeText(digits);
    toast("已复制到剪贴板");
  } catch {
    const input = document.createElement("textarea");
    input.value = digits;
    input.style.position = "fixed";
    input.style.opacity = "0";
    document.body.appendChild(input);
    input.select();
    const copied = document.execCommand("copy");
    input.remove();
    toast(copied ? "已复制到剪贴板" : "复制失败，请手动选择文本");
  }
}
$("copy-id").addEventListener("click", () => void copyCredential(myid.textContent ?? ""));
$("copy-code").addEventListener("click", () => void copyCredential(code.textContent ?? ""));
$("open-settings").addEventListener("click", () => settingsDialog.showModal());
$("close-settings").addEventListener("click", () => settingsDialog.close());
settingsDialog.addEventListener("click", (e) => { if (e.target === settingsDialog) settingsDialog.close(); });
target.addEventListener("input", () => { target.value = formatId(target.value); });
remotecode.addEventListener("input", () => { remotecode.value = remotecode.value.replace(/\D/g, "").slice(0, 6); });

type Peer = { id: string; last: number; favorite: boolean };
const historyKey = "rpdesk.connectionHistory";
let peers: Peer[] = [];
try {
  const stored: unknown = JSON.parse(localStorage.getItem(historyKey) ?? "[]");
  if (Array.isArray(stored)) peers = stored.filter((p): p is Peer =>
    p && typeof p.id === "string" && /^\d{9}$/.test(p.id) && typeof p.last === "number" && typeof p.favorite === "boolean");
} catch { /* Ignore invalid saved history. */ }
let historyTab: "recent" | "favorite" = "recent";
function persistPeers() {
  try { localStorage.setItem(historyKey, JSON.stringify(peers)); } catch { /* Storage may be unavailable. */ }
}
function renderHistory() {
  const list = $("history-list");
  const visible = peers.filter(p => historyTab === "recent" || p.favorite);
  $("history-count").textContent = String(visible.length);
  list.replaceChildren();
  if (!visible.length) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    const icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("class", "icon");
    const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", historyTab === "recent" ? "#i-history" : "#i-star");
    icon.appendChild(use);
    empty.append(icon, historyTab === "recent" ? "还没有连接记录" : "还没有收藏的设备");
    list.appendChild(empty);
    return;
  }
  for (const peer of visible) {
    const row = document.createElement("div");
    row.className = "history-item";
    const select = document.createElement("button");
    select.className = "history-select";
    const name = document.createElement("strong");
    name.textContent = formatId(peer.id);
    const time = document.createElement("small");
    time.textContent = new Date(peer.last).toLocaleString("zh-CN", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    select.append(name, time);
    select.addEventListener("click", () => { target.value = formatId(peer.id); remotecode.focus(); });
    const favorite = document.createElement("button");
    favorite.className = "small-icon" + (peer.favorite ? " is-favorite" : "");
    favorite.title = peer.favorite ? "取消收藏" : "收藏设备";
    favorite.setAttribute("aria-label", favorite.title);
    favorite.setAttribute("aria-pressed", String(peer.favorite));
    favorite.innerHTML = '<svg class="icon" aria-hidden="true"><use href="#i-star"/></svg>';
    favorite.addEventListener("click", () => { peer.favorite = !peer.favorite; persistPeers(); renderHistory(); });
    row.append(select, favorite);
    list.appendChild(row);
  }
}
function rememberPeer(id: string) {
  const old = peers.find(p => p.id === id);
  peers = [{ id, last: Date.now(), favorite: old?.favorite ?? false }, ...peers.filter(p => p.id !== id)];
  peers = [...peers.filter(p => p.favorite), ...peers.filter(p => !p.favorite).slice(0, 30)]
    .sort((a, b) => b.last - a.last);
  persistPeers();
  renderHistory();
}
for (const tab of ["recent", "favorite"] as const) {
  $(tab + "-tab").addEventListener("click", () => {
    historyTab = tab;
    for (const name of ["recent", "favorite"]) {
      const active = name === tab;
      $(name + "-tab").classList.toggle("active", active);
      $(name + "-tab").setAttribute("aria-selected", String(active));
    }
    renderHistory();
  });
}
renderHistory();

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;
let currentSession: string | null = null;
let remoteAudio: HTMLAudioElement | null = null;
let audioMuted = false;
let inputCaptured = false;
const pressedKeys = new Set<string>();
const pressedButtons = new Set<number>();
const buttons = ["left", "middle", "right"];
const defaultQuality = $<HTMLSelectElement>("default-quality");
const sessionQuality = $<HTMLSelectElement>("session-quality");
const sessionStats = $<HTMLElement>("session-stats");
const qualities = ["smooth", "balanced", "high"];
const savedQuality = localStorage.getItem("defaultQuality") ?? "balanced";
defaultQuality.value = qualities.includes(savedQuality) ? savedQuality : "balanced";
defaultQuality.addEventListener("change", () => localStorage.setItem("defaultQuality", defaultQuality.value));
function sendQuality() {
  if (dc?.readyState === "open") dc.send(JSON.stringify({ type: "quality", quality: sessionQuality.value }));
}
sessionQuality.addEventListener("change", sendQuality);

async function checkPermissions() {
  try {
    const status = await invoke<{ screen: boolean; accessibility: boolean }>("permission_status");
    $<HTMLElement>("permissions").hidden = status.screen && status.accessibility;
    $<HTMLButtonElement>("screen-permission").disabled = status.screen;
    $<HTMLButtonElement>("accessibility-permission").disabled = status.accessibility;
  } catch (error) { console.error("Permission check failed", error); }
}
$("screen-permission").addEventListener("click", () => invoke("open_permission_settings", { kind: "screen" }).catch(console.error));
$("accessibility-permission").addEventListener("click", () => invoke("open_permission_settings", { kind: "accessibility" }).catch(console.error));
$("check-permissions").addEventListener("click", checkPermissions);
window.addEventListener("focus", checkPermissions);
void checkPermissions();
const serverUrl = $<HTMLInputElement>("server-url");
invoke<string>("get_server_url").then((url) => { serverUrl.value = url; }).catch(console.error);
$("save-server").addEventListener("click", async () => {
  const status = $<HTMLElement>("server-status");
  try {
    await invoke("save_server_url", { url: serverUrl.value });
    status.textContent = "已保存，重启后生效。RD_SERVER 环境变量优先。";
  } catch (error) { status.textContent = String(error); }
});

function sendInput(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

function releaseInput() {
  for (const code of pressedKeys) sendInput({ type: "key", code, pressed: false });
  for (const button of pressedButtons) sendInput({ type: "mouse_button", button: buttons[button], pressed: false });
  pressedKeys.clear();
  pressedButtons.clear();
  inputCaptured = false;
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
  sessionQuality.value = defaultQuality.value;
  dc.onopen = () => {
    finishRequest();
    inputCaptured = true;
    sendQuality();
    feedback("已连接");
    home.hidden = true;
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
    if (pc?.iceConnectionState === "failed" || pc?.iceConnectionState === "disconnected") {
      $<HTMLElement>("sessioninfo").textContent = "连接中断";
      toast("远程连接已中断");
    }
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
  releaseInput();
  pc?.close(); pc = null; dc = null;
  video.srcObject = null;
  if (remoteAudio) { remoteAudio.srcObject = null; remoteAudio = null; }
  sessionSec.hidden = true;
  home.hidden = false;
  currentSession = null;
  previousStats = null;
  sessionStats.textContent = "";
}

let previousStats: { bytes: number; frames: number; time: number } | null = null;
let statsBusy = false;
setInterval(async () => {
  const connection = pc;
  if (!connection || statsBusy) { if (!connection) previousStats = null; return; }
  statsBusy = true;
  try {
    const report = await connection.getStats();
    if (pc !== connection) return;
    let inbound: any, pair: any;
    report.forEach((s: any) => {
      if (s.type === "inbound-rtp" && s.kind === "video") inbound = s;
      if (s.type === "transport" && s.selectedCandidatePairId) pair = report.get(s.selectedCandidatePairId);
    });
    if (!pair) report.forEach((s: any) => {
      if (s.type === "candidate-pair" && s.state === "succeeded" && s.nominated) pair = s;
    });
    if (!inbound) return;
    const now = { bytes: inbound.bytesReceived ?? 0, frames: inbound.framesDecoded ?? 0, time: inbound.timestamp };
    const elapsed = previousStats ? (now.time - previousStats.time) / 1000 : 0;
    const kbps = elapsed > 0 ? Math.max(0, (now.bytes - previousStats!.bytes) * 8 / elapsed / 1000) : 0;
    const fps = elapsed > 0 ? Math.max(0, (now.frames - previousStats!.frames) / elapsed) : 0;
    const local = pair && report.get(pair.localCandidateId);
    const remote = pair && report.get(pair.remoteCandidateId);
    const path = local?.candidateType === "relay" || remote?.candidateType === "relay" ? "中继" : pair ? "直连" : "未知";
    const rtt = typeof pair?.currentRoundTripTime === "number" ? `${Math.round(pair.currentRoundTripTime * 1000)} ms` : "—";
    sessionStats.textContent = `${video.videoWidth}×${video.videoHeight} · ${fps.toFixed(1)} fps · ${Math.round(kbps)} kbps · RTT ${rtt} · ${path}`;
    previousStats = now;
  } catch { /* 会话关闭期间统计可能不可用 */ }
  finally { statsBusy = false; }
}, 1000);

$("connect-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (pendingTarget) return;
  const t = target.value.replace(/\D/g, "");
  const c = remotecode.value.trim();
  if (t.length !== 9 || c.length !== 6) { feedback("请输入 9 位识别码和 6 位验证码", true); return; }
  pendingTarget = t;
  connectButton.disabled = target.disabled = remotecode.disabled = true;
  feedback("正在请求连接…");
  requestTimer = setTimeout(() => {
    if (currentSession) {
      void invoke("disconnect", { session: currentSession }).catch(console.error);
      teardown();
    }
    finishRequest();
    feedback("连接超时，请检查对方状态后重试", true);
  }, 45000);
  try { await invoke("viewer_request", { target: t, code: c }); }
  catch (error) { finishRequest(); feedback(`连接请求失败：${String(error)}`, true); }
});

$("refresh").addEventListener("click", async () => {
  try { code.textContent = await invoke<string>("refresh_code"); toast("验证码已刷新"); }
  catch (error) { toast(`刷新失败：${String(error)}`); }
});
$("disconnect").addEventListener("click", async () => {
  releaseInput();
  if (currentSession) await invoke("disconnect", { session: currentSession }).catch(console.error);
  teardown(); finishRequest(); feedback(""); remotecode.value = "";
});
$("mute").addEventListener("click", () => {
  audioMuted = !audioMuted;
  if (remoteAudio) remoteAudio.muted = audioMuted;
  $("mute").textContent = audioMuted ? "取消静音" : "静音";
});

listen<{ state: string }>("sig://state", (e) => {
  conn.textContent = e.payload.state === "online" ? "在线" : e.payload.state === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", e.payload.state === "online");
  $<HTMLElement>("hoststatus").parentElement?.classList.toggle("ready", e.payload.state === "online");
  if (e.payload.state !== "online") hoststatus.textContent = e.payload.state === "connecting" ? "正在连接信令服务器" : "信令服务器离线";
  else hoststatus.textContent = "等待连接";
  if (e.payload.state === "offline" && (currentSession || pendingTarget)) {
    if (currentSession) teardown();
    finishRequest();
    feedback("信令连接已断开", true);
  }
  if (e.payload.state === "online") {
    invoke<string | null>("get_identity").then((id) => { if (id) setIdentity(id); });
    invoke<string>("get_code").then((c) => (code.textContent = c));
  }
});
listen<{ id: string }>("sig://registered", (e) => { setIdentity(e.payload.id); });
listen<{ code: string }>("host://code", (e) => { code.textContent = e.payload.code; });
listen<{ session: string }>("host://incoming", () => { hoststatus.textContent = "收到连接请求，认证中…"; });
listen<{ session: string }>("host://active", () => { hoststatus.textContent = "正在被远程控制"; });
listen<{ session: string }>("host://ended", () => { hoststatus.textContent = "等待连接"; });
listen<{ session: string }>("sig://closed", (e) => {
  if (currentSession === e.payload.session) {
    teardown();
    finishRequest(); feedback("会话已结束");
  }
});
listen<{ session: string }>("sig://requested", () => { feedback("已请求，等待认证…"); });
listen<{ session: string; ok: boolean; reason?: string }>("sig://auth_result", async (e) => {
  if (e.payload.ok) {
    if (!pendingTarget) {
      void invoke("disconnect", { session: e.payload.session }).catch(console.error);
      return;
    }
    if (pendingTarget) rememberPeer(pendingTarget);
    feedback("认证通过，正在建立画面…");
    try { await startViewer(e.payload.session); }
    catch (error) { teardown(); finishRequest(); feedback(`建立会话失败：${String(error)}`, true); }
  } else { finishRequest(); feedback(`认证失败：${e.payload.reason ?? "验证码错误"}`, true); }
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
listen<{ code: string; message: string }>("sig://error", (e) => { finishRequest(); feedback(`连接失败：${e.payload.message}`, true); });

video.addEventListener("mousemove", (e) => {
  if (!inputCaptured) return;
  const r = video.getBoundingClientRect();
  sendInput({ type: "mouse_move", x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height });
});
video.addEventListener("mousedown", (e) => {
  e.preventDefault();
  inputCaptured = true;
  if (buttons[e.button]) {
    pressedButtons.add(e.button);
    sendInput({ type: "mouse_button", button: buttons[e.button], pressed: true });
  }
});
window.addEventListener("mouseup", (e) => {
  if (pressedButtons.delete(e.button)) sendInput({ type: "mouse_button", button: buttons[e.button], pressed: false });
});
video.addEventListener("wheel", (e) => { if (!inputCaptured) return; e.preventDefault(); sendInput({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY }); }, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());
$("release-input").addEventListener("click", releaseInput);
window.addEventListener("blur", releaseInput);
window.addEventListener("keydown", (e) => {
  if (e.ctrlKey && e.shiftKey && e.code === "Escape") { e.preventDefault(); releaseInput(); return; }
  if (inputCaptured && dc?.readyState === "open" && !(e.target instanceof HTMLInputElement || e.target instanceof HTMLSelectElement || e.target instanceof HTMLButtonElement)) {
    e.preventDefault();
    pressedKeys.add(e.code);
    sendInput({ type: "key", code: e.code, pressed: true });
  }
});
window.addEventListener("keyup", (e) => {
  if (pressedKeys.delete(e.code)) {
    e.preventDefault();
    sendInput({ type: "key", code: e.code, pressed: false });
  }
});

invoke<string>("get_code").then((c) => (code.textContent = c));
invoke<string | null>("get_identity").then((id) => { if (id) setIdentity(id); });
invoke<string>("get_state").then((s) => {
  conn.textContent = s === "online" ? "在线" : s === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", s === "online");
  hoststatus.parentElement?.classList.toggle("ready", s === "online");
  hoststatus.textContent = s === "online" ? "等待连接" : s === "connecting" ? "正在连接信令服务器" : "信令服务器离线";
});

// 仅在显式开启时显示 E2E 诊断。
if (new URLSearchParams(location.search).has("debug")) {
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
}
