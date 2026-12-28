/** 将 9 位识别码格式化为 3-3-3 分组展示；非数字字符一律剔除。 */
export const formatId = (id: string): string =>
  id.replace(/\D/g, "").slice(0, 9).replace(/(\d{3})(?=\d)/g, "$1 ");

export type DecoderKind = "hardware" | "software" | "system" | "unknown";

export interface DecoderInfo {
  kind: DecoderKind;
  badge: string;
  /** getStats 给出的原始 decoderImplementation；不可用时为 null。 */
  raw: string | null;
}

// 解码器实现名是各浏览器/平台自由字符串，只能按关键词启发式分类。
const HARDWARE_DECODER_HINTS = [
  "videotoolbox",
  "toolbox", // 兼容 "Video Toolbox" 这类带空格写法
  "d3d11",
  "dxva",
  "nvdec",
  "cuvid",
  "qsv",
  "mediacodec",
  "vaapi",
  "vdpau",
  "amf",
  "metal",
  "hardware",
];

const SOFTWARE_DECODER_HINTS = [
  "openh264",
  "ffmpeg",
  "libvpx",
  "libgav1",
  "dav1d",
  "software",
];

/**
 * 依据 WebRTC inbound-rtp 统计推断观看端解码后端形态。
 * 字段缺失（如 macOS WKWebView 不暴露 decoderImplementation）时返回中性的
 * "系统解码"，绝不武断判定为软解；无法识别的实现名保留原文并标记 unknown。
 */
export function classifyDecoder(input: {
  decoderImplementation?: unknown;
  powerEfficientDecoder?: unknown;
}): DecoderInfo {
  const raw =
    typeof input.decoderImplementation === "string" && input.decoderImplementation.trim()
      ? input.decoderImplementation.trim()
      : null;

  if (raw) {
    const id = raw.toLowerCase();
    if (HARDWARE_DECODER_HINTS.some((hint) => id.includes(hint))) {
      return { kind: "hardware", badge: "硬解", raw };
    }
    if (SOFTWARE_DECODER_HINTS.some((hint) => id.includes(hint))) {
      return { kind: "software", badge: "软解", raw };
    }
    return { kind: "unknown", badge: "解码", raw };
  }

  // powerEfficientDecoder=true 通常意味着硬件加速解码；false 仅表示"不节能"，
  // 可能是软解也可能是硬解但不节能，无实现名时统一按系统解码处理。
  if (input.powerEfficientDecoder === true) {
    return { kind: "hardware", badge: "硬解", raw: null };
  }
  return { kind: "system", badge: "系统解码", raw: null };
}

/** 按统计增量计算丢包百分比；零样本或非法输入返回 0，绝不除零。 */
export function lossPercent(deltaLost: number, deltaReceived: number): number {
  const lost = Number.isFinite(deltaLost) ? Math.max(0, deltaLost) : 0;
  const received = Number.isFinite(deltaReceived) ? Math.max(0, deltaReceived) : 0;
  const total = lost + received;
  if (total <= 0) return 0;
  return Math.min(100, (lost / total) * 100);
}

/** inbound-rtp.jitter 单位为秒，HUD 统一展示毫秒；缺失/非法时显示占位符。 */
export function formatJitter(jitterSeconds: unknown): string {
  if (
    typeof jitterSeconds !== "number" ||
    !Number.isFinite(jitterSeconds) ||
    jitterSeconds < 0
  ) {
    return "—";
  }
  return `${Math.round(jitterSeconds * 1000)} ms`;
}

/** 会话窗口认证失败的用户可见文案；免密发起（空验证码）时给出可操作的回退指引。 */
export function authFailureMessage(
  reason: string | null | undefined,
  passwordless: boolean,
): string {
  if (reason === "too_many_attempts") return "验证失败次数过多，请稍后再试";
  if (passwordless) {
    return "免密连接被拒：对方未开启「同账号免密」、被控端未登录同一账号，或本机设备未绑定到该账号。请回到主界面输入验证码连接。";
  }
  return `认证失败：${reason ?? "验证码错误"}`;
}
