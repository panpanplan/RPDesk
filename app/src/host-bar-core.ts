/** 被控端提示条的纯展示逻辑，独立于 WebView 便于单测。 */

/** 已连接时长：不足一小时显示 mm:ss，超过显示 h:mm:ss；异常或未来时间按 0 处理。 */
export function elapsedLabel(since: number, now: number): string {
  if (!Number.isFinite(since) || !Number.isFinite(now)) return "00:00";
  const seconds = Math.max(0, Math.floor(now - since));
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const secs = seconds % 60;
  const mm = String(minutes).padStart(2, "0");
  const ss = String(secs).padStart(2, "0");
  return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
}

/** 来源设备的可读说明；识别码按 3-3-3 分组，缺失时返回空串。 */
export function peerCaption(peer: string | null | undefined): string {
  const digits = (peer ?? "").replace(/\D/g, "").slice(0, 9);
  return digits ? `来自 ${digits.replace(/(\d{3})(?=\d)/g, "$1 ")}` : "";
}
