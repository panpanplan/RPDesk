import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./session.css";
import { sendFile } from "./file-transfer";
import { hasLocalChange, shouldApplyRemote } from "./clipboard-sync";
import { formatId, classifyDecoder, lossPercent, formatJitter, authFailureMessage } from "./format";
import { rememberPeer } from "./history";

const $ = <T extends Element>(id: string) => document.getElementById(id) as unknown as T;

const video = $<HTMLVideoElement>("screen");
const sessioninfo = $<HTMLSpanElement>("sessioninfo");
const sessionQuality = $<HTMLSelectElement>("session-quality");
const sessionStats = $<HTMLElement>("session-stats");
const sessionDisplayLabel = $<HTMLElement>("session-display-label");
const sessionDisplay = $<HTMLSelectElement>("session-display");
const getClipboard = $<HTMLButtonElement>("send-clipboard");
const syncClipboard = $<HTMLInputElement>("sync-clipboard");
const viewerstatus = $<HTMLParagraphElement>("viewerstatus");
const overlay = $<HTMLDivElement>("connect-overlay");
const stage = $<HTMLDivElement>("session-stage");
const overlaySpinner = $<HTMLDivElement>("overlay-spinner");
const overlayErrorIcon = $<HTMLDivElement>("overlay-error-icon");
const overlayTitle = $<HTMLHeadingElement>("overlay-title");
const overlayTarget = $<HTMLParagraphElement>("overlay-target");
const cancelConnectButton = $<HTMLButtonElement>("cancel-connect");
const overlayCloseButton = $<HTMLButtonElement>("overlay-close");
const stateDot = $<HTMLSpanElement>("tb-state-dot");
const muteButton = $<HTMLButtonElement>("mute");
const muteLabel = $<HTMLSpanElement>("mute-label");
const muteIcon = $<SVGUseElement>("mute-icon");
const sendFileButton = $<HTMLButtonElement>("send-file");
const cancelFileButton = $<HTMLButtonElement>("cancel-file");
const filePicker = $<HTMLInputElement>("file-picker");
const fileProgress = $<HTMLElement>("file-progress");
const toolbar = $<HTMLDivElement>("session-toolbar");
const collapseButton = $<HTMLButtonElement>("toolbar-collapse");
const edgeTab = $<HTMLButtonElement>("toolbar-edge-tab");

const TOOLBAR_COLLAPSED_KEY = "rpdesk.sessionToolbarCollapsed";

let toastTimer: ReturnType<typeof setTimeout>;
function toast(message: string) {
  const el = $("toast");
  el.textContent = message;
  el.classList.add("visible");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("visible"), 2400);
}

/* ---------------- 连接状态遮罩 ---------------- */

function showOverlay(mode: "working" | "error", title: string, message: string) {
  overlay.hidden = false;
  stage.hidden = true;
  overlaySpinner.hidden = mode === "error";
  overlayErrorIcon.hidden = mode !== "error";
  overlayTitle.textContent = title;
  viewerstatus.textContent = message;
  viewerstatus.classList.toggle("error", mode === "error");
  cancelConnectButton.hidden = mode === "error";
  overlayCloseButton.hidden = mode !== "error";
  stateDot.className = "tb-state-dot" + (mode === "error" ? " is-error" : "");
  sessioninfo.textContent = title;
}

function showConnected() {
  overlay.hidden = true;
  stage.hidden = false;
  stateDot.className = "tb-state-dot is-connected";
  sessioninfo.textContent = `已连接 · ${overlayTarget.textContent ?? ""}`;
  if (!toolbarCollapsed) armToolbarHide(4000);
}

function showFatal(message: string, title = "连接未完成") {
  showOverlay("error", title, message);
}

function feedback(message: string, error = false) {
  if (error) showFatal(message);
  else viewerstatus.textContent = message;
}

/* ---------------- 会话运行时状态 ---------------- */

type Launch = { target: string; code: string };

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;
// 高频鼠标移动走独立的不可靠无序通道；未打开时回退到可靠的 input 通道。
let mouseDc: RTCDataChannel | null = null;
let fileChannel: RTCDataChannel | null = null;
let fileAbort: AbortController | null = null;
let currentSession: string | null = null;
let remoteAudio: HTMLAudioElement | null = null;
let audioMuted = false;
let inputCaptured = false;
// 鼠标移动按动画帧合帧：一帧内的多个 mousemove 只保留最新坐标。
let pendingMouseMove: { x: number; y: number } | null = null;
let mouseMoveRaf = 0;
const pressedKeys = new Set<string>();
const pressedButtons = new Set<number>();
const buttons = ["left", "middle", "right"];
const qualities = ["smooth", "balanced", "high"];
const savedQuality = localStorage.getItem("defaultQuality") ?? "balanced";
sessionQuality.value = qualities.includes(savedQuality) ? savedQuality : "balanced";

let pendingTarget: string | null = null;
// 本次会话窗口是否以空验证码（同账号免密一键直连）发起，用于认证失败文案。
let passwordlessLaunch = false;
let requestTimer: ReturnType<typeof setTimeout> | undefined;

function finishRequest() {
  clearTimeout(requestTimer);
  requestTimer = undefined;
  pendingTarget = null;
}

function sendQuality() {
  if (dc?.readyState === "open") dc.send(JSON.stringify({ type: "quality", quality: sessionQuality.value }));
}
sessionQuality.addEventListener("change", sendQuality);

/* ---------------- 剪贴板（会话内手动 + 自动同步） ---------------- */

let clipboardRequest: { id: number; sync: boolean } | null = null;
let clipboardWrite: { id: number; text: string } | null = null;
let clipboardRequestId = 0;
let syncGeneration = 0;
let syncBaseline: string | null = null;
let syncBusy = false;
let syncReady = false;
let syncValidated = false;
let clipboardTimer: ReturnType<typeof setTimeout> | undefined;
let clipboardWriteTimer: ReturnType<typeof setTimeout> | undefined;
let displayTimer: ReturnType<typeof setTimeout> | undefined;

function finishClipboardRequest() {
  clipboardRequest = null;
  clearTimeout(clipboardTimer);
  getClipboard.disabled = false;
}

function stopClipboardSync() {
  syncGeneration++;
  syncReady = false;
  syncValidated = false;
  clipboardWrite = null;
  clearTimeout(clipboardWriteTimer);
  syncClipboard.checked = false;
  if (clipboardRequest?.sync) finishClipboardRequest();
}

function requestClipboard(sync: boolean) {
  if (dc?.readyState !== "open" || clipboardRequest) return;
  clipboardRequestId = (clipboardRequestId + 1) >>> 0;
  clipboardRequest = { id: clipboardRequestId, sync };
  getClipboard.disabled = true;
  dc.send(JSON.stringify({ type: "request_clipboard", request_id: clipboardRequestId }));
  clipboardTimer = setTimeout(() => {
    finishClipboardRequest();
    if (sync) stopClipboardSync();
    toast("获取超时，请确认被控端已允许共享剪贴板。");
  }, 5000);
}

getClipboard.addEventListener("click", () => {
  if (syncClipboard.checked) stopClipboardSync();
  requestClipboard(false);
});

async function readLocalClipboard(): Promise<string | null> {
  return invoke<string | null>("read_optional_clipboard_text");
}

syncClipboard.addEventListener("change", async () => {
  if (!syncClipboard.checked) { stopClipboardSync(); return; }
  if (dc?.readyState !== "open") { stopClipboardSync(); return; }
  const generation = ++syncGeneration;
  syncReady = false;
  syncValidated = false;
  try {
    const baseline = await readLocalClipboard();
    if (generation !== syncGeneration) return;
    syncBaseline = baseline;
    syncReady = true;
    toast("自动同步已开启，首次同步优先使用远程文本。请确认被控端允许收发剪贴板。");
  } catch (error) {
    if (generation === syncGeneration) stopClipboardSync();
    toast(String(error));
  }
});

setInterval(async () => {
  const channel = dc;
  const generation = syncGeneration;
  if (!syncClipboard.checked || !syncReady || syncBusy || clipboardRequest || clipboardWrite || channel?.readyState !== "open") return;
  if (!syncValidated) { requestClipboard(true); return; }
  syncBusy = true;
  try {
    const local = await readLocalClipboard();
    if (generation !== syncGeneration || channel !== dc || !syncClipboard.checked) return;
    if (hasLocalChange(local, syncBaseline)) {
      clipboardRequestId = (clipboardRequestId + 1) >>> 0;
      clipboardWrite = { id: clipboardRequestId, text: local };
      channel.send(JSON.stringify({ type: "set_clipboard", request_id: clipboardRequestId, text: local }));
      clipboardWriteTimer = setTimeout(() => {
        stopClipboardSync();
        toast("远程剪贴板写入超时，自动同步已停止。");
      }, 5000);
    } else {
      requestClipboard(true);
    }
  } catch (error) {
    if (generation === syncGeneration) stopClipboardSync();
    toast(String(error));
  } finally { syncBusy = false; }
}, 2500);

async function applyClipboardResponse(text: string, sync: boolean, channel: RTCDataChannel) {
  const generation = syncGeneration;
  if (sync) {
    const local = await readLocalClipboard();
    if (generation !== syncGeneration || channel !== dc || !syncClipboard.checked) return;
    // 保留远程请求在途期间本机产生的编辑。
    if (!shouldApplyRemote(local, syncBaseline, text)) return;
  }
  await invoke("write_clipboard_text", { text });
  if (sync && generation === syncGeneration) syncBaseline = text;
  if (!sync) toast("远程文本已写入本机剪贴板。");
}

sessionDisplay.addEventListener("change", () => {
  if (dc?.readyState !== "open") return;
  sessionDisplay.disabled = true;
  dc.send(JSON.stringify({ type: "select_display", key: sessionDisplay.value }));
  displayTimer = setTimeout(() => {
    sessionDisplay.disabled = false;
    toast("切换屏幕超时。");
  }, 5000);
});

function handleHostMessage(channel: RTCDataChannel, data: unknown) {
  if (channel !== dc || typeof data !== "string" || data.length > 65536) return;
  let message: any;
  try { message = JSON.parse(data); } catch { return; }
  if (!message || typeof message !== "object") return;
  if (message.type === "display_state" && Array.isArray(message.displays)
      && typeof message.selected === "string") {
    clearTimeout(displayTimer);
    sessionDisplay.replaceChildren();
    for (const d of message.displays) {
      if (typeof d?.key !== "string" || typeof d.name !== "string") continue;
      sessionDisplay.add(new Option(`${d.name} · ${d.width}×${d.height}${d.primary ? " · 主屏" : ""}`, d.key));
    }
    sessionDisplay.value = message.selected;
    sessionDisplay.disabled = false;
    sessionDisplayLabel.hidden = sessionDisplay.options.length === 0;
    if (typeof message.error === "string" && message.error) toast(message.error);
  } else if (clipboardWrite && message.type === "clipboard_write_result" && message.request_id === clipboardWrite.id) {
    const text = clipboardWrite.text;
    clipboardWrite = null;
    clearTimeout(clipboardWriteTimer);
    if (message.error) {
      stopClipboardSync();
      toast(String(message.error));
    } else { syncBaseline = text; }
  } else if (clipboardRequest && message.request_id === clipboardRequest.id
      && message.type === "clipboard_response" && typeof message.text === "string") {
    const sync = clipboardRequest.sync;
    finishClipboardRequest();
    if (sync) {
      if (message.can_write !== true) {
        stopClipboardSync();
        toast("自动同步需要被控端同时允许获取和覆盖剪贴板。");
        return;
      }
      syncValidated = true;
      if (!message.text) {
        syncBaseline = null;
        return;
      }
    } else if (!message.text) {
      toast("远程剪贴板没有文本。");
      return;
    }
    applyClipboardResponse(message.text, sync, channel).catch(error => {
      if (sync) stopClipboardSync();
      toast(String(error));
    });
  } else if (clipboardRequest && message.request_id === clipboardRequest.id && message.type === "clipboard_error") {
    const sync = clipboardRequest.sync;
    finishClipboardRequest();
    if (sync) stopClipboardSync();
    toast(String(message.message ?? "获取失败"));
  }
}

/* ---------------- 文件传输 ---------------- */

sendFileButton.addEventListener("click", () => filePicker.click());
cancelFileButton.addEventListener("click", () => fileAbort?.abort());
filePicker.addEventListener("change", async () => {
  const file = filePicker.files?.[0];
  filePicker.value = "";
  const channel = fileChannel;
  if (!file || channel?.readyState !== "open" || fileAbort) return;
  const controller = new AbortController();
  fileAbort = controller;
  sendFileButton.disabled = true;
  cancelFileButton.hidden = false;
  fileProgress.textContent = "正在校验文件";
  try {
    await sendFile(channel, file, controller.signal, (received, total) => {
      fileProgress.textContent = `已发送 ${Math.round(received / total * 100)}%`;
    });
    toast("文件传输完成");
  } catch (error) { toast(String(error)); }
  finally {
    if (fileAbort === controller) {
      fileAbort = null;
      cancelFileButton.hidden = true;
      fileProgress.textContent = "";
      sendFileButton.disabled = fileChannel?.readyState !== "open";
    }
  }
});

/* ---------------- 键鼠输入 ---------------- */

function sendInput(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

function sendMouseMove(move: { x: number; y: number }) {
  const payload = JSON.stringify({ type: "mouse_move", x: move.x, y: move.y });
  // 优先不可靠无序通道：光标位置允许丢旧帧；通道未就绪时回退可靠 input 通道。
  if (mouseDc?.readyState === "open") mouseDc.send(payload);
  else if (dc?.readyState === "open") dc.send(payload);
}

function flushMouseMove() {
  mouseMoveRaf = 0;
  const move = pendingMouseMove;
  pendingMouseMove = null;
  if (move && inputCaptured) sendMouseMove(move);
}

function releaseInput() {
  for (const code of pressedKeys) sendInput({ type: "key", code, pressed: false });
  for (const button of pressedButtons) sendInput({ type: "mouse_button", button: buttons[button], pressed: false });
  pressedKeys.clear();
  pressedButtons.clear();
  if (mouseMoveRaf) cancelAnimationFrame(mouseMoveRaf);
  mouseMoveRaf = 0;
  pendingMouseMove = null;
  inputCaptured = false;
}

video.addEventListener("mousemove", (e) => {
  if (!inputCaptured) return;
  const r = video.getBoundingClientRect();
  // 只暂存最新坐标，由 requestAnimationFrame 合并为每渲染帧最多一条 mouse_move。
  pendingMouseMove = { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height };
  if (!mouseMoveRaf) mouseMoveRaf = requestAnimationFrame(flushMouseMove);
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
video.addEventListener("wheel", (e) => {
  if (!inputCaptured) return;
  e.preventDefault();
  sendInput({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY });
}, { passive: false });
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

/* ---------------- 工具栏：闲置自动隐藏 + 手动收起为边缘把手 ---------------- */

let toolbarCollapsed = false;
try { toolbarCollapsed = localStorage.getItem(TOOLBAR_COLLAPSED_KEY) === "1"; } catch { /* 存储不可用时仅本次生效 */ }
let toolbarHideTimer: ReturnType<typeof setTimeout> | undefined;

function armToolbarHide(delay = 2600) {
  clearTimeout(toolbarHideTimer);
  toolbarHideTimer = setTimeout(() => {
    if (!toolbarCollapsed && overlay.hidden
        && !toolbar.matches(":hover") && !toolbar.matches(":focus-within")) {
      toolbar.classList.add("toolbar-hidden");
    }
  }, delay);
}

// 远程操作时鼠标会在画面上频繁移动：仅在顶部工具栏感应区内唤起，避免工具栏常驻遮挡画面。
function handleWindowMouseMove(event: MouseEvent) {
  if (toolbarCollapsed) return;
  const zoneBottom = toolbar.getBoundingClientRect().bottom + 24;
  if (event.clientY <= zoneBottom) toolbar.classList.remove("toolbar-hidden");
  armToolbarHide();
}

function collapseToolbar() {
  toolbarCollapsed = true;
  clearTimeout(toolbarHideTimer);
  toolbar.classList.remove("toolbar-hidden");
  toolbar.classList.add("is-collapsed");
  edgeTab.hidden = false;
  try { localStorage.setItem(TOOLBAR_COLLAPSED_KEY, "1"); } catch { /* 忽略 */ }
}

function expandToolbar() {
  toolbarCollapsed = false;
  edgeTab.hidden = true;
  toolbar.classList.remove("is-collapsed", "toolbar-hidden");
  try { localStorage.removeItem(TOOLBAR_COLLAPSED_KEY); } catch { /* 忽略 */ }
  armToolbarHide();
}

collapseButton.addEventListener("click", collapseToolbar);
edgeTab.addEventListener("click", expandToolbar);
window.addEventListener("mousemove", handleWindowMouseMove);
toolbar.addEventListener("mouseenter", () => {
  clearTimeout(toolbarHideTimer);
  if (!toolbarCollapsed) toolbar.classList.remove("toolbar-hidden");
});
toolbar.addEventListener("mouseleave", () => armToolbarHide(1200));

// 恢复上次收起偏好；未收起时启动闲置计时（连接遮罩显示期间不会真正隐藏）。
if (toolbarCollapsed) {
  toolbar.classList.add("is-collapsed");
  edgeTab.hidden = false;
} else {
  armToolbarHide(3200);
}

/* ---------------- WebRTC 会话生命周期 ---------------- */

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
  const inputChannel = dc;
  dc.onmessage = event => handleHostMessage(inputChannel, event.data);
  // 不可靠、无序、零重传：鼠标移动只关心最新位置，丢包不阻塞其他通道。
  mouseDc = pc.createDataChannel("mouse", { ordered: false, maxRetransmits: 0 });
  const files = pc.createDataChannel("files");
  fileChannel = files;
  files.onopen = () => { if (fileChannel === files) sendFileButton.disabled = false; };
  files.onclose = () => {
    if (fileChannel === files) { sendFileButton.disabled = true; fileAbort?.abort(); }
  };
  sessionQuality.value = qualities.includes(localStorage.getItem("defaultQuality") ?? "")
    ? localStorage.getItem("defaultQuality")!
    : "balanced";
  dc.onopen = () => {
    finishRequest();
    inputCaptured = true;
    sendQuality();
    showConnected();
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
      sessioninfo.textContent = "连接中断";
      stateDot.className = "tb-state-dot is-error";
      toast("远程连接已中断");
    }
  };
  // trickle ICE：候选逐个发往被控端。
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

function teardown(endedMessage?: string) {
  releaseInput();
  stopClipboardSync();
  finishClipboardRequest();
  clearTimeout(displayTimer);
  sessionDisplayLabel.hidden = true;
  sessionDisplay.disabled = false;
  sessionDisplay.replaceChildren();
  fileAbort?.abort();
  fileChannel = null;
  sendFileButton.disabled = true;
  pc?.close();
  pc = null;
  dc = null;
  mouseDc = null;
  if (mouseMoveRaf) cancelAnimationFrame(mouseMoveRaf);
  mouseMoveRaf = 0;
  pendingMouseMove = null;
  video.srcObject = null;
  if (remoteAudio) { remoteAudio.srcObject = null; remoteAudio = null; }
  currentSession = null;
  previousStats = null;
  sessionStats.textContent = "";
  sessionStats.title = "";
  if (endedMessage) showOverlay("error", "会话已结束", endedMessage);
}

/* ---------------- 实时统计 ---------------- */

interface StatsBaseline {
  bytes: number;
  frames: number;
  dropped: number;
  lost: number;
  received: number;
  time: number;
}

let previousStats: StatsBaseline | null = null;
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
    const now: StatsBaseline = {
      bytes: Number(inbound.bytesReceived) || 0,
      frames: Number(inbound.framesDecoded) || 0,
      dropped: Number(inbound.framesDropped) || 0,
      lost: Number(inbound.packetsLost) || 0,
      received: Number(inbound.packetsReceived) || 0,
      time: Number(inbound.timestamp) || performance.now(),
    };
    const elapsed = previousStats ? (now.time - previousStats.time) / 1000 : 0;
    const kbps = elapsed > 0 ? Math.max(0, (now.bytes - previousStats!.bytes) * 8 / elapsed / 1000) : 0;
    const fps = elapsed > 0 ? Math.max(0, (now.frames - previousStats!.frames) / elapsed) : 0;
    const droppedDelta = previousStats ? Math.max(0, now.dropped - previousStats.dropped) : 0;
    const lostDelta = previousStats ? Math.max(0, now.lost - previousStats.lost) : 0;
    const receivedDelta = previousStats ? Math.max(0, now.received - previousStats.received) : 0;
    const dropFps = elapsed > 0 ? droppedDelta / elapsed : 0;
    const loss = lossPercent(lostDelta, receivedDelta);
    const jitter = formatJitter(inbound.jitter);
    const pli = Number(inbound.pliCount) || 0;
    const nack = Number(inbound.nackCount) || 0;
    const local = pair && report.get(pair.localCandidateId);
    const remote = pair && report.get(pair.remoteCandidateId);
    const path = local?.candidateType === "relay" || remote?.candidateType === "relay" ? "中继" : pair ? "直连" : "未知";
    const rtt = typeof pair?.currentRoundTripTime === "number" ? `${Math.round(pair.currentRoundTripTime * 1000)} ms` : "—";

    // 解码后端来自 WebRTC 内部统计；Web 标准不允许页面选择或切换解码器。
    const decoder = classifyDecoder({
      decoderImplementation: inbound.decoderImplementation,
      powerEfficientDecoder: inbound.powerEfficientDecoder,
    });
    sessionStats.title = decoder.raw
      ? `解码器实现：${decoder.raw}\n解码由系统 WebView/WebRTC 提供，页面无法切换解码器`
      : "解码由系统 WebView/WebRTC 提供；当前 WebView 未暴露解码器实现信息，页面无法切换解码器";

    sessionStats.replaceChildren();
    const main = document.createElement("span");
    main.className = "session-hud-main";
    main.append(document.createTextNode(
      `${video.videoWidth}×${video.videoHeight} · ${fps.toFixed(1)} fps · ${Math.round(kbps)} kbps · `,
    ));
    const badge = document.createElement("span");
    badge.className = `session-decoder is-${decoder.kind}`;
    badge.textContent = decoder.badge;
    main.append(badge);
    if (decoder.raw) {
      const rawLabel = decoder.raw.length > 24 ? `${decoder.raw.slice(0, 24)}…` : decoder.raw;
      const rawEl = document.createElement("span");
      rawEl.className = "session-decoder-raw";
      rawEl.textContent = ` ${rawLabel}`;
      rawEl.title = decoder.raw;
      main.append(rawEl);
    }
    main.append(document.createTextNode(` · RTT ${rtt} · ${path}`));

    const sub = document.createElement("span");
    sub.className = "session-hud-sub";
    sub.textContent = `丢帧 ${dropFps.toFixed(1)}/s（累计 ${now.dropped}） · 丢包 ${loss.toFixed(1)}% · jitter ${jitter} · PLI ${pli} · NACK ${nack}`;
    sessionStats.append(main, sub);

    previousStats = now;
  } catch { /* 会话关闭期间统计可能不可用 */ }
  finally { statsBusy = false; }
}, 1000);

/* ---------------- 连接发起与事件 ---------------- */

function startRequest(target: string, code: string) {
  pendingTarget = target;
  feedback("正在请求连接…");
  requestTimer = setTimeout(() => {
    if (currentSession) {
      void invoke("disconnect", { session: currentSession }).catch(console.error);
      teardown();
    }
    finishRequest();
    showFatal("连接超时，请检查对方状态后重试");
  }, 45000);
  invoke("viewer_request", { target, code }).catch((error: unknown) => {
    finishRequest();
    showFatal(`连接请求失败：${String(error)}`);
  });
}

cancelConnectButton.addEventListener("click", () => {
  void invoke("close_session_window").catch(console.error);
});
overlayCloseButton.addEventListener("click", () => {
  void invoke("close_session_window").catch(console.error);
});
$("disconnect").addEventListener("click", () => {
  void invoke("close_session_window").catch(console.error);
});
muteButton.addEventListener("click", () => {
  audioMuted = !audioMuted;
  if (remoteAudio) remoteAudio.muted = audioMuted;
  muteLabel.textContent = audioMuted ? "取消静音" : "静音";
  muteIcon.setAttribute("href", audioMuted ? "#i-volume-off" : "#i-volume");
  muteButton.setAttribute("aria-pressed", String(audioMuted));
  muteButton.title = audioMuted ? "取消静音" : "静音远程声音";
});

listen<{ state: string }>("sig://state", (e) => {
  if (e.payload.state === "offline" && (currentSession || pendingTarget)) {
    if (currentSession) teardown("信令连接已断开，会话被迫结束。");
    finishRequest();
    showFatal("信令连接已断开");
  }
});
listen<{ session: string }>("sig://closed", (e) => {
  if (currentSession === e.payload.session) {
    teardown("远程会话已被对方或服务器关闭。");
    finishRequest();
  }
});
listen<{ session: string }>("sig://requested", () => {
  feedback("已请求，等待认证…");
});
listen<{ session: string; ok: boolean; reason?: string }>("sig://auth_result", async (e) => {
  if (e.payload.ok) {
    if (!pendingTarget) {
      void invoke("disconnect", { session: e.payload.session }).catch(console.error);
      return;
    }
    rememberPeer(pendingTarget);
    feedback("认证通过，正在建立画面…");
    try { await startViewer(e.payload.session); }
    catch (error) {
      teardown();
      finishRequest();
      showFatal(`建立会话失败：${String(error)}`);
    }
  } else {
    finishRequest();
    showFatal(authFailureMessage(e.payload.reason, passwordlessLaunch));
  }
});
listen<{ session: string; sdp: string; kind: string }>("sig://signal", async (e) => {
  if (!pc || e.payload.session !== currentSession) return;
  if (e.payload.kind === "answer") {
    await pc.setRemoteDescription({ type: "answer", sdp: e.payload.sdp });
    remoteSet = true;
    await flushCandidates();
  } else if (e.payload.kind === "candidate") {
    await applyRemoteCandidate(e.payload.sdp);
  }
});
listen<{ code: string; message: string }>("sig://error", (e) => {
  if (pendingTarget || currentSession) {
    finishRequest();
    showFatal(`连接失败：${e.payload.message}`);
  }
});

// 窗口被原生关闭时尽力释放输入与 PeerConnection；Rust 侧负责发送 CloseSession。
window.addEventListener("pagehide", () => {
  releaseInput();
  try { pc?.close(); } catch { /* 窗口销毁中 */ }
});

/* ---------------- 启动：取主窗口暂存的连接参数 ---------------- */

async function bootstrap() {
  let launch: Launch | null = null;
  try {
    launch = await invoke<Launch | null>("take_session_launch");
  } catch (error) {
    showFatal(`读取连接参数失败：${String(error)}`);
    return;
  }
  if (!launch || !/^\d{9}$/.test(launch.target) || typeof launch.code !== "string") {
    showFatal("缺少有效的连接参数，请回到主窗口重新发起连接。");
    return;
  }
  // 空验证码表示从「同账号设备」一键免密发起；若被控端未放行，会收到 bad_code 并给出回退指引。
  passwordlessLaunch = launch.code === "";
  overlayTarget.textContent = formatId(launch.target);
  document.title = `RPDesk · ${formatId(launch.target)}`;
  startRequest(launch.target, launch.code);
}

void bootstrap();

// 仅在显式开启时显示 E2E 诊断。
if (new URLSearchParams(location.search).has("debug")) {
  const dbg = document.createElement("div");
  dbg.style.cssText = "position:fixed;top:64px;right:12px;background:#000c;color:#0f0;font:12px monospace;padding:4px;z-index:9999;border-radius:6px";
  document.body.appendChild(dbg);
  let lastFrames = 0;
  let lastT = performance.now();
  setInterval(async () => {
    if (!pc) { dbg.textContent = "no-pc"; return; }
    let frames = 0;
    let level = -1;
    let dec = "n/a";
    let dropped = 0;
    let lost = 0;
    const vw = video.videoWidth;
    const stats = await pc.getStats();
    stats.forEach((s: any) => {
      if (s.type === "inbound-rtp" && s.kind === "video") {
        frames = Math.max(frames, s.framesDecoded ?? 0);
        if (typeof s.decoderImplementation === "string" && s.decoderImplementation) dec = s.decoderImplementation;
        dropped = Number(s.framesDropped) || 0;
        lost = Number(s.packetsLost) || 0;
      }
      if (s.type === "inbound-rtp" && s.kind === "audio") level = Math.max(level, s.audioLevel ?? -1);
    });
    const now = performance.now();
    const fps = ((frames - lastFrames) * 1000 / (now - lastT)).toFixed(1);
    lastFrames = frames;
    lastT = now;
    dbg.textContent = `vw=${vw} fps=${fps} frames=${frames} dec=${dec} drop=${dropped} lost=${lost} lvl=${level.toFixed(3)} amuted=${remoteAudio?.muted}`;
  }, 1000);
}
