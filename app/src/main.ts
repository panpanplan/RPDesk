import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./style.css";
import { initAccount, setAccountOnline } from "./account";
import { formatId } from "./format";
import { HISTORY_KEY, loadPeers, togglePeerFavorite, type Peer } from "./history";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const conn = $<HTMLSpanElement>("conn");
const myid = $<HTMLElement>("myid");
const code = $<HTMLElement>("code");
const hoststatus = $<HTMLDivElement>("hoststatus");
const viewerstatus = $<HTMLDivElement>("viewerstatus");
const target = $<HTMLInputElement>("target");
const remotecode = $<HTMLInputElement>("remotecode");
const connectButton = $<HTMLButtonElement>("connect");

/* ---------------- 主导航（工作台 / 账号设备 / 设置） ---------------- */

type WorkspaceView = "connect" | "devices" | "settings";
const workspaceViews: WorkspaceView[] = ["connect", "devices", "settings"];

function showWorkspace(view: WorkspaceView) {
  $("connect-view").hidden = view !== "connect";
  $("account-view").hidden = view !== "devices";
  $("settings-view").hidden = view !== "settings";
  for (const name of workspaceViews) {
    const button = $("nav-" + name);
    const active = name === view;
    button.classList.toggle("active", active);
    button.setAttribute("aria-pressed", String(active));
  }
}
$("nav-connect").addEventListener("click", () => showWorkspace("connect"));
$("nav-devices").addEventListener("click", () => showWorkspace("devices"));
$("nav-settings").addEventListener("click", () => showWorkspace("settings"));

/* 设置页内部分类导航 */
const settingsNav = $<HTMLElement>("settings-nav");
let displaysLoaded = false;
settingsNav.addEventListener("click", (event) => {
  const button = (event.target as HTMLElement).closest<HTMLButtonElement>(".settings-nav-item[data-section]");
  if (!button) return;
  const section = button.dataset.section ?? "general";
  settingsNav.querySelectorAll<HTMLButtonElement>(".settings-nav-item").forEach(item => {
    const active = item === button;
    item.classList.toggle("active", active);
    item.setAttribute("aria-pressed", String(active));
  });
  document.querySelectorAll<HTMLElement>(".settings-panel[data-panel]").forEach(panel => {
    panel.hidden = panel.dataset.panel !== section;
  });
  if (section === "display" && !displaysLoaded) {
    displaysLoaded = true;
    void loadDisplays();
  }
});

initAccount((id) => {
  // 账号设备页的「连接」：以空验证码一键打开会话窗口，走被控端同账号免密校验。
  // 若会话窗口已存在/打开失败，则回退到主表单回填识别码，由用户手动输入验证码。
  invoke("open_session_window", { target: id, code: "" }).catch((error: unknown) => {
    showWorkspace("connect");
    target.value = formatId(id);
    remotecode.focus();
    toast(`未能发起免密连接：${String(error)}。可输入验证码后连接。`);
  });
});

let toastTimer: ReturnType<typeof setTimeout>;
function toast(message: string) {
  const el = $("toast");
  el.textContent = message;
  el.classList.add("visible");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("visible"), 2200);
}

function setIdentity(id: string) { myid.textContent = formatId(id); }

function feedback(message: string, error = false) {
  viewerstatus.textContent = message;
  viewerstatus.classList.toggle("error", error);
}

async function copyCredential(value: string, digitsOnly = false) {
  // 识别码只保留数字；一次性验证码是字母数字混合，不能按数字过滤。
  const text = digitsOnly ? value.replace(/\D/g, "") : value.trim();
  if (!text) { toast("信息尚未就绪"); return; }
  try {
    await navigator.clipboard.writeText(text);
    toast("已复制到剪贴板");
  } catch {
    const input = document.createElement("textarea");
    input.value = text;
    input.style.position = "fixed";
    input.style.opacity = "0";
    document.body.appendChild(input);
    input.select();
    const copied = document.execCommand("copy");
    input.remove();
    toast(copied ? "已复制到剪贴板" : "复制失败，请手动选择文本");
  }
}
$("copy-id").addEventListener("click", () => void copyCredential(myid.textContent ?? "", true));
$("copy-code").addEventListener("click", async () => {
  try { await invoke("copy_host_code"); toast("验证码已复制到剪贴板"); }
  catch (error) { toast(`复制失败：${String(error)}`); }
});
target.addEventListener("input", () => { target.value = formatId(target.value); });
// 允许 8 位无歧义大写验证码与 32 位 hex 固定密码的公共字符集；归一化和校验在提交时进行。
remotecode.addEventListener("input", () => {
  remotecode.value = remotecode.value.replace(/[^0-9A-Za-z]/g, "").slice(0, 32);
});

/* ---------------- 连接记录（会话窗口写入，主窗口渲染） ---------------- */

let historyTab: "recent" | "favorite" = "recent";

function renderHistory() {
  const list = $("history-list");
  const peers: Peer[] = loadPeers();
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
    select.type = "button";
    select.className = "history-select";
    const name = document.createElement("strong");
    name.textContent = formatId(peer.id);
    const time = document.createElement("small");
    time.textContent = new Date(peer.last).toLocaleString("zh-CN", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    select.append(name, time);
    select.addEventListener("click", () => { target.value = formatId(peer.id); remotecode.focus(); });
    const favorite = document.createElement("button");
    favorite.type = "button";
    favorite.className = "small-icon" + (peer.favorite ? " is-favorite" : "");
    favorite.title = peer.favorite ? "取消收藏" : "收藏设备";
    favorite.setAttribute("aria-label", favorite.title);
    favorite.setAttribute("aria-pressed", String(peer.favorite));
    favorite.innerHTML = '<svg class="icon" aria-hidden="true"><use href="#i-star"/></svg>';
    favorite.addEventListener("click", () => { togglePeerFavorite(peer.id); renderHistory(); });
    row.append(select, favorite);
    list.appendChild(row);
  }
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
// 会话窗口认证成功后写入历史：同源 localStorage 的 storage 事件仅在其他窗口触发。
window.addEventListener("storage", (event) => { if (event.key === HISTORY_KEY) renderHistory(); });
window.addEventListener("focus", renderHistory);

/* ---------------- 连接发起：打开独立会话窗口 ---------------- */

$("connect-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const t = target.value.replace(/\D/g, "");
  // 归一化：验证码（8 位无歧义字符，不含 0/O/1/I）转大写；固定密码为 32 位小写 hex。
  const raw = remotecode.value.trim();
  const c = /^[0-9A-Fa-f]{32}$/.test(raw) ? raw.toLowerCase() : raw.toUpperCase();
  if (t.length !== 9 || !(/^[2-9A-HJ-NP-Z]{8}$/.test(c) || /^[0-9a-f]{32}$/.test(c))) {
    feedback("请输入 9 位识别码和 8 位验证码或 32 位固定密码", true);
    return;
  }
  connectButton.disabled = true;
  try {
    await invoke("open_session_window", { target: t, code: c });
    feedback("会话窗口已打开，连接进度与画面在新窗口中展示。");
    remotecode.value = "";
  } catch (error) {
    feedback(String(error), true);
  } finally {
    connectButton.disabled = false;
  }
});

$("refresh").addEventListener("click", async () => {
  try { code.textContent = await invoke<string>("refresh_code"); toast("验证码已刷新"); }
  catch (error) { toast(`刷新失败：${String(error)}`); }
});

/* ---------------- 设置：默认画质 ---------------- */

const defaultQuality = $<HTMLSelectElement>("default-quality");
const qualities = ["smooth", "balanced", "high"];
const savedQuality = localStorage.getItem("defaultQuality") ?? "balanced";
defaultQuality.value = qualities.includes(savedQuality) ? savedQuality : "balanced";
defaultQuality.addEventListener("change", () => localStorage.setItem("defaultQuality", defaultQuality.value));

/* ---------------- 设置：剪贴板 / 屏幕切换开关 ---------------- */

const clipboardStatus = $<HTMLElement>("clipboard-status");

function setupSessionFlag(id: string, getCommand: string, saveCommand: string, status?: HTMLElement) {
  const statusEl = status ?? clipboardStatus;
  const checkbox = $<HTMLInputElement>(id);
  checkbox.disabled = true;
  invoke<boolean>(getCommand).then(enabled => { checkbox.checked = enabled; })
    .catch(error => { statusEl.textContent = String(error); })
    .finally(() => { checkbox.disabled = false; });
  checkbox.addEventListener("change", async () => {
    const enabled = checkbox.checked;
    checkbox.disabled = true;
    try {
      await invoke(saveCommand, { enabled });
      statusEl.textContent = "已保存，下次会话生效。";
    } catch (error) {
      checkbox.checked = !enabled;
      statusEl.textContent = String(error);
    } finally { checkbox.disabled = false; }
  });
}
setupSessionFlag("clipboard-share", "get_clipboard_share", "save_clipboard_share");
setupSessionFlag(
  "remote-display-switch",
  "get_remote_display_switch",
  "save_remote_display_switch",
  $("remote-display-status"),
);

/* ---------------- 设置：剪贴板接收 ---------------- */

const clipboardReceive = $<HTMLInputElement>("clipboard-receive");
clipboardReceive.disabled = true;
invoke<boolean>("get_clipboard_receive").then((enabled) => {
  clipboardReceive.checked = enabled;
  clipboardReceive.disabled = false;
}).catch((error) => { clipboardStatus.textContent = String(error); });
clipboardReceive.addEventListener("change", async () => {
  const enabled = clipboardReceive.checked;
  clipboardReceive.disabled = true;
  try {
    await invoke("save_clipboard_receive", { enabled });
    clipboardStatus.textContent = "已保存，下次会话生效，仅支持 8 KiB 以内文本。";
  } catch (error) {
    clipboardReceive.checked = !enabled;
    clipboardStatus.textContent = String(error);
  } finally { clipboardReceive.disabled = false; }
});

/* ---------------- 设置：文件接收 ---------------- */

const fileReceive = $<HTMLInputElement>("file-receive");
const fileStatus = $<HTMLElement>("file-status");
fileReceive.disabled = true;
invoke<[boolean, string]>("get_file_receive").then(([enabled, directory]) => {
  fileReceive.checked = enabled;
  fileReceive.disabled = false;
  fileStatus.textContent = `下次会话生效。接收目录 ${directory}`;
}).catch(error => { fileStatus.textContent = String(error); });
fileReceive.addEventListener("change", async () => {
  const enabled = fileReceive.checked;
  fileReceive.disabled = true;
  try {
    await invoke("save_file_receive", { enabled });
    fileStatus.textContent += " · 已保存";
  } catch (error) {
    fileReceive.checked = !enabled;
    fileStatus.textContent = String(error);
  } finally { fileReceive.disabled = false; }
});
$<HTMLButtonElement>("open-receive-dir").addEventListener("click", async () => {
  try {
    await invoke("local_reveal", { path: null });
  } catch (error) {
    fileStatus.textContent = `打开接收目录失败：${String(error)}`;
  }
});

/* ---------------- 设置：固定密码 / 无人值守 ---------------- */

const fixedAccess = $<HTMLInputElement>("fixed-access");
const fixedStatus = $<HTMLElement>("fixed-status");
const copyFixed = $<HTMLButtonElement>("copy-fixed");
const rotateFixed = $<HTMLButtonElement>("rotate-fixed");
const rotateConfirm = $<HTMLElement>("rotate-confirm");

function fixedMode(enabled: boolean, unavailable: boolean) {
  fixedAccess.checked = enabled || unavailable;
  copyFixed.disabled = !enabled || unavailable;
  rotateFixed.disabled = !enabled || unavailable;
  rotateConfirm.hidden = true;
  $<HTMLButtonElement>("copy-code").disabled = enabled || unavailable;
  $<HTMLButtonElement>("refresh").disabled = enabled || unavailable;
  if (unavailable) fixedStatus.textContent = "系统凭据库不可用，远程认证已暂停。请检查凭据库或关闭固定密码。";
}
fixedAccess.disabled = true;
invoke<[boolean, boolean]>("get_fixed_access").then(([enabled, unavailable]) => {
  fixedMode(enabled, unavailable);
  fixedAccess.disabled = false;
}).catch(error => { fixedStatus.textContent = String(error); });
fixedAccess.addEventListener("change", async () => {
  const enabled = fixedAccess.checked;
  fixedAccess.disabled = true;
  try {
    await invoke("set_fixed_access", { enabled });
    fixedMode(enabled, false);
    fixedStatus.textContent = enabled ? "已启用，复制密码并安全交给可信连接方。" : "已关闭固定密码，恢复一次性验证码。";
  } catch (error) {
    const [active, unavailable] = await invoke<[boolean, boolean]>("get_fixed_access");
    fixedMode(active, unavailable);
    fixedStatus.textContent = String(error);
  } finally { fixedAccess.disabled = false; }
});
copyFixed.addEventListener("click", async () => {
  try { await invoke("copy_fixed_secret"); toast("固定密码已复制到剪贴板"); }
  catch (error) { toast(String(error)); }
});
rotateFixed.addEventListener("click", () => { rotateConfirm.hidden = false; });
$("cancel-rotate").addEventListener("click", () => { rotateConfirm.hidden = true; });
$("confirm-rotate").addEventListener("click", async () => {
  rotateConfirm.hidden = true;
  rotateFixed.disabled = true;
  try {
    await invoke("rotate_fixed_access");
    fixedStatus.textContent = "密码已重新生成，旧密码已失效。";
  } catch (error) { fixedStatus.textContent = String(error); }
  finally { rotateFixed.disabled = !fixedAccess.checked; }
});

/* ---------------- 设置：同账号免密 ---------------- */

const sameAccountFree = $<HTMLInputElement>("same-account-free");
const sameAccountStatus = $<HTMLElement>("same-account-status");
sameAccountFree.disabled = true;
invoke<boolean>("get_same_account_free").then((enabled) => {
  sameAccountFree.checked = enabled;
  sameAccountFree.disabled = false;
  sameAccountStatus.textContent = enabled
    ? "已开启：本机登录账号后，账号内已绑定设备可免密连入；校验不通过仍需验证码。"
    : "需在「账号与设备」登录账号并把本机绑定到该账号后生效。";
}).catch((error) => { sameAccountStatus.textContent = String(error); });
sameAccountFree.addEventListener("change", async () => {
  const enabled = sameAccountFree.checked;
  sameAccountFree.disabled = true;
  try {
    await invoke("save_same_account_free", { enabled });
    sameAccountStatus.textContent = enabled
      ? "已保存并生效：同账号绑定设备可免密连接本机。"
      : "已关闭，所有连接均需验证码或固定密码。";
  } catch (error) {
    sameAccountFree.checked = !enabled;
    sameAccountStatus.textContent = String(error);
  } finally { sameAccountFree.disabled = false; }
});

/* ---------------- 设置：访问记录 ---------------- */

const accessLog = $<HTMLUListElement>("access-log");
$("show-access-log").addEventListener("click", async () => {
  accessLog.hidden = false;
  accessLog.replaceChildren();
  try {
    const entries = await invoke<{ timestamp: number; peer: string; outcome: string }[]>("get_access_log");
    for (const entry of entries) {
      const item = document.createElement("li");
      item.textContent = `${new Date(entry.timestamp * 1000).toLocaleString()} · ${entry.peer} · ${entry.outcome === "authorized" ? "已授权" : "已拒绝"}`;
      accessLog.appendChild(item);
    }
    if (!entries.length) accessLog.textContent = "暂无访问记录";
  } catch (error) { accessLog.textContent = String(error); }
});

/* ---------------- 设置：被控屏幕 ---------------- */

type DisplayInfo = { key: string; name: string; width: number; height: number; primary: boolean };
const displaySelect = $<HTMLSelectElement>("display-select");
const displayStatus = $<HTMLElement>("display-status");
const saveDisplay = $<HTMLButtonElement>("save-display");

async function loadDisplays() {
  saveDisplay.disabled = true;
  try {
    const [displays, selected] = await invoke<[DisplayInfo[], string | null]>("get_displays");
    displaySelect.replaceChildren(new Option("主屏幕", ""));
    for (const display of displays) {
      displaySelect.add(new Option(`${display.name} · ${display.width}×${display.height}${display.primary ? " · 主屏" : ""}`, display.key));
    }
    if (selected && !displays.some(display => display.key === selected)) {
      const missing = new Option("已保存的屏幕不可用", selected);
      missing.disabled = true;
      displaySelect.add(missing);
      displayStatus.textContent = "已保存的屏幕不可用，请重新选择。";
    } else { displayStatus.textContent = "下次会话生效。"; }
    displaySelect.value = selected ?? "";
    saveDisplay.disabled = false;
  } catch (error) { displayStatus.textContent = String(error); }
}
saveDisplay.addEventListener("click", async () => {
  try {
    await invoke("save_display", { key: displaySelect.value });
    displayStatus.textContent = "已保存，下次会话生效。";
  } catch (error) { displayStatus.textContent = String(error); }
});

/* ---------------- 设置：开机自启 ---------------- */

const autostart = $<HTMLInputElement>("autostart");
const autostartStatus = $<HTMLElement>("autostart-status");
autostart.disabled = true;
invoke<boolean>("get_autostart").then(enabled => {
  autostart.checked = enabled;
  autostart.disabled = false;
}).catch(error => { autostartStatus.textContent = String(error); });
autostart.addEventListener("change", async () => {
  const requested = autostart.checked;
  autostart.disabled = true;
  try {
    autostart.checked = await invoke<boolean>("set_autostart", { enabled: requested });
    autostartStatus.textContent = autostart.checked ? "已启用开机自启" : "已关闭开机自启";
  } catch (error) {
    autostart.checked = !requested;
    autostartStatus.textContent = String(error);
  } finally { autostart.disabled = false; }
});

/* ---------------- 设置：信令服务器 ---------------- */

const serverUrl = $<HTMLInputElement>("server-url");
invoke<string>("get_server_url").then((url) => { serverUrl.value = url; }).catch(console.error);
$("save-server").addEventListener("click", async () => {
  const status = $<HTMLElement>("server-status");
  try {
    await invoke("save_server_url", { url: serverUrl.value });
    status.textContent = "已保存，重启后生效。RD_SERVER 环境变量优先。";
  } catch (error) { status.textContent = String(error); }
});

/* ---------------- macOS 权限横幅 ---------------- */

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

/* ---------------- 信令 / 被控端事件（观看端事件由会话窗口监听） ---------------- */

listen<{ state: string }>("sig://state", (e) => {
  setAccountOnline(e.payload.state === "online");
  conn.textContent = e.payload.state === "online" ? "在线" : e.payload.state === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", e.payload.state === "online");
  $<HTMLElement>("hoststatus").parentElement?.classList.toggle("ready", e.payload.state === "online");
  if (e.payload.state !== "online") hoststatus.textContent = e.payload.state === "connecting" ? "正在连接信令服务器" : "信令服务器离线";
  else hoststatus.textContent = "等待连接";
});
listen<{ id: string }>("sig://registered", (e) => { setIdentity(e.payload.id); });
listen<{ code: string }>("host://code", (e) => { code.textContent = e.payload.code; });
listen<{ session: string }>("host://incoming", () => { hoststatus.textContent = "收到连接请求，认证中…"; });
listen<{ session: string; peer?: string | null }>("host://active", (e) => {
  hoststatus.textContent = e.payload.peer
    ? `正在被远程控制 · 来自 ${formatId(e.payload.peer)}`
    : "正在被远程控制";
});
listen<{ session: string }>("host://ended", () => { hoststatus.textContent = "等待连接"; });

/* ---------------- 启动时拉取初始状态 ---------------- */

invoke<string>("get_code").then((c) => (code.textContent = c));
invoke<string | null>("get_identity").then((id) => { if (id) setIdentity(id); });
invoke<string>("get_state").then((s) => {
  conn.textContent = s === "online" ? "在线" : s === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", s === "online");
  hoststatus.parentElement?.classList.toggle("ready", s === "online");
  hoststatus.textContent = s === "online" ? "等待连接" : s === "connecting" ? "正在连接信令服务器" : "信令服务器离线";
  setAccountOnline(s === "online");
}).catch(console.error);
