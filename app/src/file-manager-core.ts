/**
 * 双面板文件管理器的零依赖纯逻辑：线协议类型、hex 编解码、展示格式化与状态推导。
 * 本文件不得 import @tauri-apps/api，以便 node:test 直接转译加载。
 */

/** 与 rd-protocol FileEntry 线格式一致（snake_case）。 */
export interface FileEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
  modified_ms: number | null;
}

/** 与 rd-protocol DirListing 回复 / Rust LocalListing 命令一致。 */
export interface DirListing {
  path: string;
  parent: string | null;
  home: string;
  entries: FileEntry[];
}

/** 通道 Error 消息（req_id=0 为传输级错误）。 */
export interface FileErrorMessage {
  type: "error";
  req_id: number;
  message: string;
  code?: string | null;
}

export type TaskDirection = "upload" | "download";
export type TaskPhase =
  | "idle"
  | "hashing"
  | "connecting"
  | "transferring"
  | "finalizing"
  | "done"
  | "error"
  | "cancelled";

export interface TaskProgress {
  direction: TaskDirection;
  name: string;
  phase: TaskPhase;
  transferred: number;
  total: number;
  startedAt: number;
  /** 完成时为本机最终保存路径（下载）或远程目标路径（上传）。 */
  targetPath?: string;
  message?: string;
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) out += bytes[i].toString(16).padStart(2, "0");
  return out;
}

export function hexToBytes(hex: string): Uint8Array {
  const clean = hex.length % 2 === 0 ? hex : hex.slice(0, -1);
  const bytes = new Uint8Array(clean.length / 2);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = parseInt(clean.substr(i * 2, 2), 16);
  }
  return bytes;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`;
}

export function formatSpeed(bytesPerSecond: number): string {
  if (!Number.isFinite(bytesPerSecond) || bytesPerSecond <= 0) return "—";
  return `${formatBytes(bytesPerSecond)}/s`;
}

export function formatEta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  if (seconds < 60) return `${Math.ceil(seconds)} 秒`;
  const minutes = Math.floor(seconds / 60);
  const rest = Math.ceil(seconds % 60);
  if (minutes < 60) return `${minutes} 分 ${rest} 秒`;
  return `${Math.floor(minutes / 60)} 时 ${minutes % 60} 分`;
}

/** 从本机绝对路径取文件名，兼容 macOS/Linux 的 `/` 与 Windows 的 `\\`。 */
export function baseName(path: string): string {
  const parts = path.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, value));
}

export function progressPercent(p: Pick<TaskProgress, "transferred" | "total" | "phase">): number {
  if (p.phase === "done") return 100;
  if (p.total <= 0) return 0;
  return clampPercent((p.transferred / p.total) * 100);
}

/** 依据已传输字节与起始时间计算平均速率（字节/秒）。 */
export function averageSpeed(transferred: number, startedAt: number, now = Date.now()): number {
  const elapsedSeconds = (now - startedAt) / 1000;
  if (elapsedSeconds <= 0.05) return 0;
  return transferred / elapsedSeconds;
}

export function etaSeconds(p: Pick<TaskProgress, "transferred" | "total" | "startedAt">): number {
  const remaining = p.total - p.transferred;
  const speed = averageSpeed(p.transferred, p.startedAt);
  if (remaining <= 0 || speed <= 0) return Number.POSITIVE_INFINITY;
  return remaining / speed;
}

/** 列表行的修改时间展示（毫秒时间戳）。 */
export function formatModified(modifiedMs: number | null): string {
  if (!modifiedMs) return "";
  const date = new Date(modifiedMs);
  if (Number.isNaN(date.getTime())) return "";
  const now = new Date();
  const sameYear = date.getFullYear() === now.getFullYear();
  return date.toLocaleDateString("zh-CN", {
    year: sameYear ? undefined : "numeric",
    month: "2-digit",
    day: "2-digit",
  });
}

/** 转义文件名/路径中的 HTML 特殊字符，所有列表渲染必须经过它。 */
export function escapeHtml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}
