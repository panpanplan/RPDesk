import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./host-bar.css";
import { elapsedLabel, peerCaption } from "./host-bar-core";

type HostInfo = { session: string; peer: string | null; since: number };
type ActivePayload = { session: string; peer?: string | null; since?: number };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const bar = $("bar");
const pill = $("pill");
const subtitle = $("subtitle");
const pillTime = $("pill-time");
const disconnect = $<HTMLButtonElement>("disconnect");
const disconnectLabel = $("disconnect-label");

/** 展开态停留 6 秒、鼠标离开后停留 2.5 秒自动收起为胶囊。 */
const AUTO_COLLAPSE_MS = 6000;
const HOVER_COLLAPSE_MS = 2500;

let expanded = true;
let hovering = false;
let collapseTimer: ReturnType<typeof setTimeout> | undefined;
let armTimer: ReturnType<typeof setTimeout> | undefined;
let armed = false;
let since = Date.now() / 1000;
let caption = "";

const now = () => Date.now() / 1000;

function render() {
  const elapsed = elapsedLabel(since, now());
  subtitle.textContent = caption ? `${caption} · 已连接 ${elapsed}` : `已连接 ${elapsed}`;
  pillTime.textContent = elapsed;
}

function scheduleCollapse(delay: number) {
  clearTimeout(collapseTimer);
  collapseTimer = setTimeout(() => {
    if (!hovering && expanded) setExpanded(false);
  }, delay);
}

function setExpanded(next: boolean) {
  expanded = next;
  bar.hidden = !next;
  pill.hidden = next;
  void invoke("host_bar_set_expanded", { expanded: next }).catch(console.error);
}

function applyInfo(info: HostInfo | null) {
  // 会话已结束但窗口尚未被 Rust 侧关闭（例如竞态）：自行收尾。
  if (!info) {
    void invoke("host_bar_close").catch(console.error);
    return;
  }
  caption = peerCaption(info.peer);
  since = info.since > 0 ? info.since : now();
  render();
  setExpanded(true);
  scheduleCollapse(AUTO_COLLAPSE_MS);
}

document.documentElement.addEventListener("mouseenter", () => {
  hovering = true;
  clearTimeout(collapseTimer);
  if (!expanded) setExpanded(true);
});
document.documentElement.addEventListener("mouseleave", () => {
  hovering = false;
  scheduleCollapse(HOVER_COLLAPSE_MS);
});

$("grip").addEventListener("mousedown", (event) => {
  if (event.button === 0) void invoke("host_bar_start_drag").catch(console.error);
});
$("show-main").addEventListener("click", () => {
  void invoke("host_bar_show_main").catch(console.error);
});
$("collapse").addEventListener("click", () => {
  if (expanded) setExpanded(false);
});
pill.addEventListener("click", () => {
  if (!expanded) setExpanded(true);
});

// 二次确认避免误点结束会话；3.5 秒未确认自动复位。
disconnect.addEventListener("click", async () => {
  if (armed) {
    clearTimeout(armTimer);
    armed = false;
    disconnect.disabled = true;
    disconnectLabel.textContent = "正在结束…";
    try {
      await invoke("host_bar_disconnect");
    } catch (error) {
      disconnect.disabled = false;
      disconnectLabel.textContent = "重试结束";
      console.error(error);
    }
    return;
  }
  armed = true;
  disconnectLabel.textContent = "确认结束?";
  armTimer = setTimeout(() => {
    armed = false;
    disconnectLabel.textContent = "结束连接";
  }, 3500);
});

// 事件早于窗口创建，启动时主动拉取一次；后续会话切换用事件刷新。
listen<ActivePayload>("host://active", (event) => {
  applyInfo({
    session: event.payload.session,
    peer: event.payload.peer ?? null,
    since: event.payload.since ?? 0,
  });
});
listen("host://ended", () => void invoke("host_bar_close").catch(console.error));
void invoke<HostInfo | null>("get_host_session").then(applyInfo).catch(console.error);
setInterval(render, 1000);
