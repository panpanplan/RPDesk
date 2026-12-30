// 移动端触摸/虚拟键盘 → 现有 InputEvent 的纯逻辑。无 DOM 依赖，可直接被 node:test 覆盖。

export interface GesturePoint {
  x: number;
  y: number;
}

export interface WheelDelta {
  dx: number;
  dy: number;
}

export interface KeyStroke {
  type: "key";
  code: string;
  pressed: boolean;
}

/** CSS 像素 → 浏览器 wheel delta 量级；被控端按 100 delta = 1 个滚动刻度换算。 */
export const PAN_WHEEL_SCALE = 8;
export const PINCH_WHEEL_SCALE = 4;
export const WHEEL_EMIT_THRESHOLD = 60;
export const WHEEL_MAX_DELTA = 600;

function panWheel(previous: readonly GesturePoint[], current: readonly GesturePoint[]): WheelDelta {
  const prev = center(previous);
  const curr = center(current);
  return {
    dx: clampWheel(-(curr.x - prev.x) * PAN_WHEEL_SCALE),
    dy: clampWheel(-(curr.y - prev.y) * PAN_WHEEL_SCALE),
  };
}

function center(points: readonly GesturePoint[]): GesturePoint {
  if (points.length === 0) return { x: 0, y: 0 };
  let x = 0;
  let y = 0;
  for (const p of points) { x += p.x; y += p.y; }
  return { x: x / points.length, y: y / points.length };
}

function distance(points: readonly [GesturePoint, GesturePoint]): number {
  return Math.hypot(points[1].x - points[0].x, points[1].y - points[0].y);
}

function clampWheel(value: number): number {
  const clamped = Math.max(-WHEEL_MAX_DELTA, Math.min(WHEEL_MAX_DELTA, value));
  return clamped === 0 ? 0 : clamped; // 规避 -0，避免 JSON 载荷与断言出现符号差异
}

/**
 * 双指平移/捏合 → `mouse_wheel`。中心点上移/左移表示向下/向右滚动（自然滚动），
 * 指距增大表示放大（滚轮上滚，dy 为负）。两者叠加，捏合时中心基本不动不会误滚。
 */
export function twoPointerWheel(
  previous: readonly [GesturePoint, GesturePoint],
  current: readonly [GesturePoint, GesturePoint],
): WheelDelta {
  const pan = panWheel(previous, current);
  const pinch = (distance(current) - distance(previous)) * PINCH_WHEEL_SCALE;
  return { dx: pan.dx, dy: clampWheel(pan.dy - pinch) };
}

/** 累积到至少一个滚动刻度再发送，避免高频 pointermove 产生大量无效小包。 */
export function accumulateWheel(total: WheelDelta, delta: WheelDelta): WheelDelta {
  return {
    dx: clampWheel(total.dx + delta.dx),
    dy: clampWheel(total.dy + delta.dy),
  };
}

export function shouldEmitWheel(total: WheelDelta): boolean {
  return Math.abs(total.dx) >= WHEEL_EMIT_THRESHOLD || Math.abs(total.dy) >= WHEEL_EMIT_THRESHOLD;
}

/** 常驻修饰键，按下后一直保持，直到再次点击或会话结束释放。 */
export const MODIFIER_KEYS: Readonly<Record<string, string>> = {
  ctrl: "ControlLeft",
  shift: "ShiftLeft",
  alt: "AltLeft",
  win: "MetaLeft",
};

/** 工具栏上的特殊键，code 必须在 crates/core/src/keymap.rs 的集合内。 */
export const TOOLBAR_KEYS: Readonly<Record<string, string>> = {
  esc: "Escape",
  tab: "Tab",
  enter: "Enter",
  backspace: "Backspace",
  delete: "Delete",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pagedown: "PageDown",
  up: "ArrowUp",
  down: "ArrowDown",
  left: "ArrowLeft",
  right: "ArrowRight",
};

const PUNCTUATION: Readonly<Record<string, string>> = {
  "-": "Minus", "=": "Equal", "[": "BracketLeft", "]": "BracketRight",
  "\\": "Backslash", ";": "Semicolon", "'": "Quote", ",": "Comma",
  ".": "Period", "/": "Slash", "`": "Backquote",
  " ": "Space", "\n": "Enter", "\t": "Tab",
};

/** 字符 → `KeyboardEvent.code`；仅返回被控端 keymap 认识的 code，其余字符直接丢弃。 */
export function keyCodeForChar(char: string): string | null {
  if (/^[a-zA-Z]$/.test(char)) return `Key${char.toUpperCase()}`;
  if (/^[0-9]$/.test(char)) return `Digit${char}`;
  return PUNCTUATION[char] ?? null;
}

/** 一次输入法提交展开为按下/抬起的按键序列，配合常驻修饰键即可产生组合键。 */
export function keyStrokesForText(text: string): KeyStroke[] {
  const strokes: KeyStroke[] = [];
  for (const char of text) {
    const code = keyCodeForChar(char);
    if (!code) continue;
    strokes.push({ type: "key", code, pressed: true });
    strokes.push({ type: "key", code, pressed: false });
  }
  return strokes;
}
