import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./session.css";
import { mountFileManager } from "./file-manager-panel";
import { hasLocalChange, shouldApplyRemote } from "./clipboard-sync";
import { formatId, classifyDecoder, lossPercent, formatJitter, authFailureMessage } from "./format";
import { rememberPeer } from "./history";
import {
  loadFitMode, saveFitMode, normalizeFitMode,
  videoContentRect, normalizePoint, actualCssSize, resolutionOptions,
  type FitMode,
} from "./display-view";

const $ = <T extends Element>(id: string) => document.getElementById(id) as unknown as T;

const video = $<HTMLVideoElement>("screen");
const sessioninfo = $<HTMLSpanElement>("sessioninfo");
const sessionQuality = $<HTMLSelectElement>("session-quality");
const sessionStats = $<HTMLElement>("session-stats");
const sessionDisplayRow = $<HTMLLabelElement>("session-display-row");
const sessionDisplay = $<HTMLSelectElement>("session-display");
const sessionResolution = $<HTMLSelectElement>("session-resolution");
const resolutionHint = $<HTMLParagraphElement>("resolution-hint");
const displayMenuButton = $<HTMLButtonElement>("display-menu-button");
const displayMenu = $<HTMLDivElement>("display-menu");
const adaptSizeButton = $<HTMLButtonElement>("adapt-size");
const fullscreenButton = $<HTMLButtonElement>("fullscreen-button");
const fullscreenIcon = $<SVGUseElement>("fullscreen-icon");
const fullscreenMenuButton = $<HTMLButtonElement>("fullscreen-menu");
const fullscreenMenuIcon = $<SVGUseElement>("fullscreen-menu-icon");
const fullscreenMenuLabel = $<HTMLSpanElement>("fullscreen-menu-label");
const fitButtons = Array.from(displayMenu.querySelectorAll<HTMLButtonElement>("[data-fit]"));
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
const openFileManagerButton = $<HTMLButtonElement>("open-file-manager");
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
// 被控端「允许远程文件管理与双向传输」能力位，由独立的 capabilities 消息通告
// （display_state 也携带同值，兼容旧路径）。新会话能力位到达前保持 false；
// 旧被控端不发该字段（display_state.file_transfer 为 undefined）时按兼容策略视为允许，
// 最终安全强制始终在被控端 FileSession 入口完成，UI 禁用仅为可见性与体验。
let remoteFileAllowed = false;
const fileButtonDefaultTitle = openFileManagerButton.title;
function updateFileManagerAvailability() {
  const channelOpen = fileChannel?.readyState === "open";
  openFileManagerButton.disabled = !channelOpen || !remoteFileAllowed;
  openFileManagerButton.title = remoteFileAllowed
    ? fileButtonDefaultTitle
    : "被控端未在「设置 → 安全与隐私」中允许远程文件管理与双向传输";
}
let currentSession: string | null = null;
let remoteAudio: HTMLAudioElement | null = null;
let audioMuted = false;
let inputCaptured = false;
// 鼠标移动按动画帧合帧：一帧内的多个 mousemove 只保留最新的客户端原始坐标，
// 归一化推迟到 rAF 回调（配合缓存的元素矩形，避免每个事件强制同步布局）。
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

/* ---------------- 显示菜单：缩放 / 分辨率 / 窗口适配 / 全屏 ---------------- */

let fitMode: FitMode = loadFitMode(localStorage);
let displayMenuOpen = false;
let resolutionPending = false;
let resolutionTimer: ReturnType<typeof setTimeout> | undefined;
let displayStateWatchdog: ReturnType<typeof setTimeout> | undefined;
let displayStateReceived = false;
let isFullscreen = false;
let fullscreenQueryQueued = false;

function layoutVideoSize() {
  // 原始尺寸：video 元素显式取远程像素 / 本机 DPR，交给 .video-wrap 滚动。
  if (fitMode === "actual" && video.videoWidth > 0 && video.videoHeight > 0) {
    const size = actualCssSize(video.videoWidth, video.videoHeight, window.devicePixelRatio);
    video.style.width = `${size.width}px`;
    video.style.height = `${size.height}px`;
  } else {
    video.style.width = "";
    video.style.height = "";
  }
}

function applyFitMode(mode: FitMode) {
  fitMode = normalizeFitMode(mode);
  saveFitMode(localStorage, fitMode);
  stage.dataset.fit = fitMode;
  for (const button of fitButtons) {
    const active = button.dataset.fit === fitMode;
    button.setAttribute("aria-checked", String(active));
  }
  layoutVideoSize();
}

for (const button of fitButtons) {
  button.addEventListener("click", () => applyFitMode(normalizeFitMode(button.dataset.fit)));
}
video.addEventListener("loadedmetadata", layoutVideoSize);
video.addEventListener("resize", layoutVideoSize);
applyFitMode(fitMode);

function positionDisplayMenu() {
  const anchor = displayMenuButton.getBoundingClientRect();
  const gap = 8;
  const width = displayMenu.offsetWidth || 272;
  const height = displayMenu.offsetHeight || 320;
  const left = Math.max(12, Math.min(anchor.right - width, window.innerWidth - width - 12));
  const belowTop = anchor.bottom + gap;
  const top = belowTop + height > window.innerHeight - 12
    ? Math.max(12, anchor.top - height - gap)
    : belowTop;
  displayMenu.style.left = `${left}px`;
  displayMenu.style.top = `${top}px`;
}

function setDisplayMenu(open: boolean) {
  displayMenuOpen = open;
  displayMenu.hidden = !open;
  displayMenuButton.setAttribute("aria-expanded", String(open));
  displayMenuButton.classList.toggle("is-active", open);
  if (open) requestAnimationFrame(positionDisplayMenu);
}

displayMenuButton.addEventListener("click", (event) => {
  event.stopPropagation();
  setDisplayMenu(!displayMenuOpen);
});
displayMenu.addEventListener("click", (event) => event.stopPropagation());
window.addEventListener("pointerdown", (event) => {
  if (displayMenuOpen && !displayMenu.contains(event.target as Node)) setDisplayMenu(false);
});
window.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && displayMenuOpen) setDisplayMenu(false);
});
window.addEventListener("resize", () => {
  if (displayMenuOpen) positionDisplayMenu();
});

sessionResolution.addEventListener("change", () => {
  const match = /^(\d+)x(\d+)$/.exec(sessionResolution.value);
  if (!match || dc?.readyState !== "open" || resolutionPending) return;
  const width = Number(match[1]);
  const height = Number(match[2]);
  resolutionPending = true;
  sessionResolution.disabled = true;
  dc.send(JSON.stringify({ type: "set_display_mode", width, height }));
  clearTimeout(resolutionTimer);
  resolutionTimer = setTimeout(() => {
    resolutionPending = false;
    sessionResolution.disabled = false;
    toast("切换分辨率超时：被控端可能不支持系统分辨率切换，或未允许远程屏幕设置。");
  }, 8000);
});

// 上次实际渲染到分辨率下拉的内容签名；display_state 重发但模式集合不变时跳过重绘，
// 避免重建 <option> 打断用户展开的下拉或丢失焦点。
let lastResolutionRenderKey = "";

function updateResolutionState(message: any) {
  const displays: any[] = Array.isArray(message.displays) ? message.displays : [];
  const selected = displays.find((d) => d?.key === message.selected) ?? displays[0];
  const currentWidth = Number(selected?.width) || 0;
  const currentHeight = Number(selected?.height) || 0;
  const options = resolutionOptions(Array.isArray(message.modes) ? message.modes : []);
  const currentValue = currentWidth ? `${currentWidth}x${currentHeight}` : "";
  const currentInOptions = !!currentValue && options.some((o) => o.value === currentValue);
  // 空列表时把当前尺寸纳入键（占位文案随尺寸变化）；非空时仅当「列表外的当前值」
  // 变化（例如刚切到一个未上报的模式）才需要重建插入的临时选项。
  const renderKey = options.length === 0
    ? `empty:${currentValue}`
    : `${options.map((o) => `${o.value}@${o.label}`).join("|")}#${currentInOptions ? "in" : currentValue}`;

  if (renderKey !== lastResolutionRenderKey) {
    lastResolutionRenderKey = renderKey;
    sessionResolution.replaceChildren();
    if (options.length === 0) {
      sessionResolution.add(new Option(
        currentWidth ? `当前 ${currentWidth}×${currentHeight}（列表不可用）` : "被控端未上报分辨率",
        "",
      ));
    } else {
      for (const option of options) sessionResolution.add(new Option(option.label, option.value));
      if (currentValue && !currentInOptions) {
        sessionResolution.add(new Option(`当前 ${currentWidth}×${currentHeight}`, currentValue), 0);
      }
    }
  }

  if (options.length === 0) {
    sessionResolution.disabled = true;
    resolutionHint.textContent = "需要被控端在「设置 → 安全与隐私」允许远程切换屏幕；Linux 需 xrandr（Wayland 暂不支持）。";
  } else {
    if (currentValue) sessionResolution.value = currentValue;
    sessionResolution.disabled = resolutionPending;
    resolutionHint.textContent = "切换会临时修改被控端屏幕分辨率（不写系统持久配置），随后画面与鼠标映射自动跟随。";
  }

  const error = typeof message.error === "string" ? message.error : "";
  if (resolutionPending) {
    resolutionPending = false;
    clearTimeout(resolutionTimer);
    if (error) toast(error);
    else toast(`远程分辨率已切换为 ${currentWidth}×${currentHeight}`);
  } else if (error) {
    toast(error);
  }
}

async function adaptWindowToVideo() {
  if (!video.videoWidth || !video.videoHeight) {
    toast("画面尚未到达，请稍候再试。");
    return;
  }
  adaptSizeButton.disabled = true;
  try {
    await invoke("session_adjust_size", {
      videoWidth: video.videoWidth,
      videoHeight: video.videoHeight,
    });
    applyFitMode("contain");
    toast("窗口已适配远程画面尺寸。");
  } catch (error) {
    toast(String(error));
  } finally {
    adaptSizeButton.disabled = false;
  }
}
adaptSizeButton.addEventListener("click", () => {
  setDisplayMenu(false);
  adaptWindowToVideo();
});

function renderFullscreen() {
  fullscreenButton.setAttribute("aria-pressed", String(isFullscreen));
  fullscreenButton.title = isFullscreen ? "退出全屏" : "全屏";
  fullscreenButton.setAttribute("aria-label", isFullscreen ? "退出全屏" : "全屏");
  fullscreenIcon.setAttribute("href", isFullscreen ? "#i-compress" : "#i-expand");
  fullscreenMenuIcon.setAttribute("href", isFullscreen ? "#i-compress" : "#i-expand");
  fullscreenMenuLabel.textContent = isFullscreen ? "退出全屏" : "进入全屏";
}

async function toggleFullscreen() {
  try {
    isFullscreen = await invoke<boolean>("session_set_fullscreen", { fullscreen: !isFullscreen });
  } catch (error) {
    toast(String(error));
  }
  renderFullscreen();
}
fullscreenButton.addEventListener("click", toggleFullscreen);
fullscreenMenuButton.addEventListener("click", () => {
  setDisplayMenu(false);
  void toggleFullscreen();
});
// macOS 绿灯按钮/Ctrl+Cmd+F 等原生全屏变化也同步按钮状态（rAF 合帧，避免动画期刷屏 IPC）。
window.addEventListener("resize", () => {
  if (fullscreenQueryQueued) return;
  fullscreenQueryQueued = true;
  requestAnimationFrame(() => {
    fullscreenQueryQueued = false;
    invoke<boolean>("session_set_fullscreen", { fullscreen: null })
      .then((value) => { if (value !== isFullscreen) { isFullscreen = value; renderFullscreen(); } })
      .catch(() => { /* 普通浏览器预览环境无 Tauri 窗口 */ });
  });
});
renderFullscreen();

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
  if (message.type === "capabilities") {
    // 独立能力通告：不依赖被控端是否开启「允许远程切换屏幕」。
    remoteFileAllowed = message.file_transfer === true;
    updateFileManagerAvailability();
  } else if (message.type === "display_state" && Array.isArray(message.displays)
      && typeof message.selected === "string") {
    displayStateReceived = true;
    clearTimeout(displayStateWatchdog);
    clearTimeout(displayTimer);
    sessionDisplay.replaceChildren();
    for (const d of message.displays) {
      if (typeof d?.key !== "string" || typeof d.name !== "string") continue;
      sessionDisplay.add(new Option(`${d.name} · ${d.width}×${d.height}${d.primary ? " · 主屏" : ""}`, d.key));
    }
    sessionDisplay.value = message.selected;
    sessionDisplay.disabled = false;
    sessionDisplayRow.hidden = sessionDisplay.options.length === 0;
    updateResolutionState(message);
    // 仅显式 false 视为关闭；旧被控端缺字段（undefined）保持可用以兼容。
    remoteFileAllowed = message.file_transfer !== false;
    updateFileManagerAvailability();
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

/* ---------------- 双面板文件管理器 ---------------- */

const fileManager = mountFileManager({
  getChannel: () => fileChannel,
  onToast: toast,
});
openFileManagerButton.addEventListener("click", () => fileManager.open());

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

// 视频元素矩形缓存：mousemove 可达数百 Hz，每次 getBoundingClientRect 都会强制
// 刷新布局。元素尺寸只在窗口缩放/全屏/布局变化时改变，用 ResizeObserver 失效；
// 页面本身固定不滚动，仍监听 capture 阶段 scroll 兜底。
type Box = { left: number; top: number; width: number; height: number };
let videoBoxCache: Box | null = null;
function invalidateVideoBox() { videoBoxCache = null; }
function getVideoBox(): Box {
  if (!videoBoxCache) {
    const r = video.getBoundingClientRect();
    videoBoxCache = { left: r.left, top: r.top, width: r.width, height: r.height };
  }
  return videoBoxCache;
}
if (typeof ResizeObserver !== "undefined") {
  new ResizeObserver(invalidateVideoBox).observe(video);
}
window.addEventListener("scroll", invalidateVideoBox, true);

function flushMouseMove() {
  mouseMoveRaf = 0;
  const pending = pendingMouseMove;
  pendingMouseMove = null;
  if (!pending || !inputCaptured) return;
  // contain 模式下视频两侧可能有黑边：按实际内容矩形（而非整个元素框）归一化，
  // 保证窗口宽高比与远程屏幕不一致时点击位置仍准确。纯计算，开销可忽略。
  const content = videoContentRect(
    getVideoBox(),
    video.videoWidth,
    video.videoHeight,
    fitMode,
  );
  sendMouseMove(normalizePoint(pending.x, pending.y, content));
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
  // 只暂存最新的客户端坐标，归一化与发送由 requestAnimationFrame 合并为每帧至多一次。
  pendingMouseMove = { x: e.clientX, y: e.clientY };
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
    if (!toolbarCollapsed && overlay.hidden && !displayMenuOpen
        && !toolbar.matches(":hover") && !toolbar.matches(":focus-within")) {
      toolbar.classList.add("toolbar-hidden");
    }
  }, delay);
}

// 远程操作时鼠标会在画面上频繁移动：仅在顶部工具栏感应区内唤起，避免工具栏常驻遮挡画面。
// 感应区底边同样缓存（工具栏高度只在响应式断点/折叠态变化），ResizeObserver 失效。
let toolbarZoneBottomCache = 0;
function invalidateToolbarZone() { toolbarZoneBottomCache = 0; }
function getToolbarZoneBottom() {
  if (!toolbarZoneBottomCache) toolbarZoneBottomCache = toolbar.getBoundingClientRect().bottom + 24;
  return toolbarZoneBottomCache;
}
if (typeof ResizeObserver !== "undefined") {
  new ResizeObserver(invalidateToolbarZone).observe(toolbar);
}
window.addEventListener("resize", invalidateToolbarZone);

function handleWindowMouseMove(event: MouseEvent) {
  if (toolbarCollapsed) return;
  if (event.clientY <= getToolbarZoneBottom() || displayMenuOpen) toolbar.classList.remove("toolbar-hidden");
  armToolbarHide();
}

function collapseToolbar() {
  toolbarCollapsed = true;
  clearTimeout(toolbarHideTimer);
  setDisplayMenu(false);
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
  remoteFileAllowed = false;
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
  files.onopen = () => {
    if (fileChannel === files) {
      fileManager.setChannelOpen(true);
      updateFileManagerAvailability();
    }
  };
  files.onclose = () => {
    if (fileChannel === files) {
      fileManager.setChannelOpen(false);
      updateFileManagerAvailability();
    }
  };
  // 所有文件通道消息（JSON 控制/回复 + 下载二进制块）交给面板客户端统一路由。
  files.onmessage = (event) => fileManager.handleRaw(event.data);
  sessionQuality.value = qualities.includes(localStorage.getItem("defaultQuality") ?? "")
    ? localStorage.getItem("defaultQuality")!
    : "balanced";
  dc.onopen = () => {
    finishRequest();
    inputCaptured = true;
    sendQuality();
    // 新会话的被控端音频门控默认为有声：若观看端保留着静音状态，立即补同步。
    if (audioMuted) dc?.send(JSON.stringify({ type: "audio_mute", muted: true }));
    showConnected();
    // 被控端未开启「允许远程切换屏幕」时不会下发 display_state：超时后给出入口提示。
    displayStateReceived = false;
    clearTimeout(displayStateWatchdog);
    displayStateWatchdog = setTimeout(() => {
      if (displayStateReceived || dc?.readyState !== "open") return;
      if (sessionResolution.options.length === 0 || sessionResolution.value === "") {
        sessionResolution.replaceChildren(new Option("被控端未开放屏幕控制", ""));
        sessionResolution.disabled = true;
        resolutionHint.textContent = "请在被控端「设置 → 安全与隐私」开启「允许远程切换屏幕」后重新连接。";
      }
    }, 3500);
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
    // track 到达即应用最低延迟缓冲（接收端可能在 ontrack 后才完整就绪，故遍历所有 receiver）。
    applyPlayoutTier();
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
  clearTimeout(resolutionTimer);
  clearTimeout(displayStateWatchdog);
  displayStateReceived = false;
  resolutionPending = false;
  setDisplayMenu(false);
  sessionDisplayRow.hidden = true;
  sessionDisplay.disabled = false;
  sessionDisplay.replaceChildren();
  sessionResolution.disabled = false;
  sessionResolution.replaceChildren(new Option("等待画面…", ""));
  lastResolutionRenderKey = "";
  resolutionHint.textContent = "";
  fileManager.dispose();
  fileChannel = null;
  remoteFileAllowed = false;
  openFileManagerButton.disabled = true;
  openFileManagerButton.title = fileButtonDefaultTitle;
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
  resetPlayoutBuffer();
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

/* ---------------- 低延迟播放：jitter buffer 分档自适应 ---------------- */

// 以 0ms 最低延迟起步（远控桌面优先实时性）；持续丢包时升到 60/150ms 抗抖动，
// 连续恢复后逐级降回。Chrome 用 jitterBufferTarget（毫秒），Safari/WKWebView 用
// playoutDelayHint（秒）；两者都写，不支持的版本静默忽略。
const JITTER_TIERS_MS = [0, 60, 150] as const;
let jitterTier = 0;
let jitterHealthyTicks = 0;

type PlayoutReceiver = {
  jitterBufferTarget?: number;
  playoutDelayHint?: number;
};

function applyPlayoutTier() {
  const targetMs = JITTER_TIERS_MS[jitterTier];
  for (const receiver of pc?.getReceivers() ?? []) {
    const r = receiver as unknown as PlayoutReceiver;
    try {
      if ("jitterBufferTarget" in r) r.jitterBufferTarget = targetMs;
      if ("playoutDelayHint" in r) r.playoutDelayHint = targetMs / 1000;
    } catch { /* 个别 WebView 版本该属性只读或受限，忽略即可 */ }
  }
  video.dataset.jitterBufferMs = String(targetMs);
}

function resetPlayoutBuffer() {
  jitterTier = 0;
  jitterHealthyTicks = 0;
  delete video.dataset.jitterBufferMs;
}

// 复用每秒一次的 getStats 循环：丢包率 ≥8% 立即升档，<2% 连续 5 秒才降一档，
// 避免阈值边缘反复横跳。
function adaptPlayoutBuffer(lossPercentValue: number, hasDelta: boolean) {
  if (!hasDelta) return;
  if (lossPercentValue >= 8) {
    jitterHealthyTicks = 0;
    if (jitterTier < JITTER_TIERS_MS.length - 1) {
      jitterTier += 1;
      applyPlayoutTier();
    }
  } else if (lossPercentValue < 2) {
    jitterHealthyTicks += 1;
    if (jitterHealthyTicks >= 5 && jitterTier > 0) {
      jitterTier -= 1;
      jitterHealthyTicks = 0;
      applyPlayoutTier();
    }
  }
}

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
    adaptPlayoutBuffer(loss, previousStats !== null && elapsed > 0);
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
    sub.textContent = `丢帧 ${dropFps.toFixed(1)}/s（累计 ${now.dropped}） · 丢包 ${loss.toFixed(1)}% · jitter ${jitter} · 缓冲 ${JITTER_TIERS_MS[jitterTier]}ms · PLI ${pli} · NACK ${nack}`;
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
  // 通知被控端停止 Opus 编码/发送（可靠通道，状态不允许丢失）；未连接时 onopen 会补同步。
  if (dc?.readyState === "open") {
    dc.send(JSON.stringify({ type: "audio_mute", muted: audioMuted }));
  }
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
