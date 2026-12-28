// 会话窗口显示视图的纯逻辑：缩放模式、object-fit 内容矩形校准、
// 原始尺寸换算与远程分辨率列表去重。无 DOM 依赖，可直接被 node:test 覆盖。

export type FitMode = "contain" | "actual" | "fill";

export const FIT_MODES: readonly FitMode[] = ["contain", "actual", "fill"] as const;
export const FIT_STORAGE_KEY = "rpdesk.sessionFitMode";

export function normalizeFitMode(value: string | null | undefined): FitMode {
  return value === "actual" || value === "fill" ? value : "contain";
}

export function loadFitMode(storage: Pick<Storage, "getItem"> | undefined): FitMode {
  try {
    return normalizeFitMode(storage?.getItem(FIT_STORAGE_KEY));
  } catch {
    return "contain";
  }
}

export function saveFitMode(storage: Pick<Storage, "setItem"> | undefined, mode: FitMode): void {
  try {
    storage?.setItem(FIT_STORAGE_KEY, mode);
  } catch {
    /* 隐私模式/存储不可用时仅本次会话生效 */
  }
}

export interface RectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface Point {
  x: number;
  y: number;
}

const clamp01 = (value: number): number => Math.min(1, Math.max(0, value));

/**
 * 计算视频内容实际占据的矩形。
 *
 * `object-fit: contain` 会在元素框内保留黑边：鼠标坐标必须按内容矩形归一化，
 * 否则当窗口宽高比与远程屏幕不一致时，点击位置会整体偏移（RustDesk 同样按
 * 实际渲染区域做坐标映射）。fill/actual 模式下内容铺满/等于元素框。
 */
export function videoContentRect(
  element: RectLike,
  videoWidth: number,
  videoHeight: number,
  mode: FitMode,
): RectLike {
  if (
    mode !== "contain" ||
    videoWidth <= 0 ||
    videoHeight <= 0 ||
    element.width <= 0 ||
    element.height <= 0
  ) {
    return element;
  }
  const scale = Math.min(element.width / videoWidth, element.height / videoHeight);
  const width = videoWidth * scale;
  const height = videoHeight * scale;
  return {
    left: element.left + (element.width - width) / 2,
    top: element.top + (element.height - height) / 2,
    width,
    height,
  };
}

/** 把客户端坐标（相对视口）归一化为远程屏幕坐标 [0,1]，并钳制到画面范围内。 */
export function normalizePoint(clientX: number, clientY: number, content: RectLike): Point {
  if (content.width <= 0 || content.height <= 0) return { x: 0, y: 0 };
  return {
    x: clamp01((clientX - content.left) / content.width),
    y: clamp01((clientY - content.top) / content.height),
  };
}

/**
 * 「原始尺寸」模式下 video 元素的 CSS 像素尺寸：
 * 远程物理像素按本机缩放比（devicePixelRatio）映射为物理 1:1。
 */
export function actualCssSize(
  videoWidth: number,
  videoHeight: number,
  devicePixelRatio = 1,
): { width: number; height: number } {
  const dpr = Number.isFinite(devicePixelRatio) && devicePixelRatio > 0 ? devicePixelRatio : 1;
  return {
    width: Math.max(1, Math.round(videoWidth / dpr)),
    height: Math.max(1, Math.round(videoHeight / dpr)),
  };
}

export interface ResolutionInput {
  width?: number;
  height?: number;
  refresh?: number | null;
}

export interface ResolutionOption {
  value: string;
  width: number;
  height: number;
  refresh?: number;
  label: string;
}

/** 远程模式按 WxH 去重（被控端可能上报多个刷新率），保持被控端给出的排序。 */
export function resolutionOptions(modes: readonly ResolutionInput[]): ResolutionOption[] {
  const seen = new Set<string>();
  const options: ResolutionOption[] = [];
  for (const mode of modes) {
    const width = Number(mode?.width);
    const height = Number(mode?.height);
    if (!Number.isInteger(width) || !Number.isInteger(height) || width <= 0 || height <= 0) {
      continue;
    }
    const value = `${width}x${height}`;
    if (seen.has(value)) continue;
    seen.add(value);
    const refresh = typeof mode.refresh === "number" && mode.refresh > 0 ? mode.refresh : undefined;
    options.push({
      value,
      width,
      height,
      refresh,
      label: refresh ? `${width}×${height} · ${refresh}Hz` : `${width}×${height}`,
    });
  }
  return options;
}
