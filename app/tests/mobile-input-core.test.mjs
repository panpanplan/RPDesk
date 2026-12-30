import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

async function load(relative) {
  const source = await readFile(new URL(relative, import.meta.url), "utf8");
  const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
  return import(`data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`);
}
const core = await load("../src/mobile-input-core.ts");
const view = await load("../src/display-view.ts");
const {
  twoPointerWheel, accumulateWheel, shouldEmitWheel, keyCodeForChar, keyStrokesForText,
  MODIFIER_KEYS, TOOLBAR_KEYS, WHEEL_MAX_DELTA, WHEEL_EMIT_THRESHOLD,
} = core;

const pair = (ax, ay, bx, by) => [{ x: ax, y: ay }, { x: bx, y: by }];

test("双指平移按自然滚动方向输出 wheel delta", () => {
  const from = pair(100, 300, 200, 300);
  const up = pair(100, 290, 200, 290);
  assert.deepEqual(twoPointerWheel(from, up), { dx: 0, dy: 80 });
  const down = pair(100, 310, 200, 310);
  assert.deepEqual(twoPointerWheel(from, down), { dx: 0, dy: -80 });
  const left = pair(90, 300, 190, 300);
  assert.deepEqual(twoPointerWheel(from, left), { dx: 80, dy: 0 });
});

test("捏合放大输出上滚，缩小输出下滚，中心不动不产生额外平移", () => {
  const from = pair(100, 200, 200, 200);
  const outward = pair(75, 200, 225, 200); // 100 → 150
  assert.deepEqual(twoPointerWheel(from, outward), { dx: 0, dy: -200 });
  const inward = pair(120, 200, 180, 200); // 100 → 60
  assert.deepEqual(twoPointerWheel(from, inward), { dx: 0, dy: 160 });
});

test("wheel 累积达到一个刻度才发送，并限制单帧上限", () => {
  assert.equal(shouldEmitWheel({ dx: 0, dy: WHEEL_EMIT_THRESHOLD - 1 }), false);
  assert.equal(shouldEmitWheel({ dx: 0, dy: WHEEL_EMIT_THRESHOLD }), true);
  assert.equal(shouldEmitWheel({ dx: -WHEEL_EMIT_THRESHOLD, dy: 0 }), true);
  let total = { dx: 0, dy: 0 };
  for (let i = 0; i < 100; i += 1) total = accumulateWheel(total, { dx: 30, dy: 30 });
  assert.deepEqual(total, { dx: WHEEL_MAX_DELTA, dy: WHEEL_MAX_DELTA });
});

test("字符只映射到被控端 keymap 支持的 code", () => {
  assert.equal(keyCodeForChar("a"), "KeyA");
  assert.equal(keyCodeForChar("Z"), "KeyZ");
  assert.equal(keyCodeForChar("7"), "Digit7");
  assert.equal(keyCodeForChar(" "), "Space");
  assert.equal(keyCodeForChar("\n"), "Enter");
  assert.equal(keyCodeForChar("/"), "Slash");
  assert.equal(keyCodeForChar("你"), null);
  assert.equal(keyCodeForChar("😀"), null);
  assert.equal(keyCodeForChar(""), null);
});

test("文本展开为成对按下/抬起， unsupported 字符跳过", () => {
  assert.deepEqual(keyStrokesForText("A1 "), [
    { type: "key", code: "KeyA", pressed: true },
    { type: "key", code: "KeyA", pressed: false },
    { type: "key", code: "Digit1", pressed: true },
    { type: "key", code: "Digit1", pressed: false },
    { type: "key", code: "Space", pressed: true },
    { type: "key", code: "Space", pressed: false },
  ]);
  assert.deepEqual(keyStrokesForText("你"), []);
});

test("修饰键与工具栏特殊键全部在 browser_code_to_vk 的集合内", async () => {
  const keymap = await readFile(new URL("../../crates/core/src/keymap.rs", import.meta.url), "utf8");
  const codes = new Set([...keymap.matchAll(/"([A-Za-z][A-Za-z0-9]*)"\s*=>/g)].map(m => m[1]));
  for (const code of [...Object.values(MODIFIER_KEYS), ...Object.values(TOOLBAR_KEYS)]) {
    assert.ok(codes.has(code), `keymap 缺少 ${code}`);
  }
});

test("旋转屏幕与不同宽高比下归一化坐标不偏移", () => {
  // 横屏：1920×1080 画面放在 800×600 元素内，上下黑边各 75px。
  const landscape = { left: 0, top: 0, width: 800, height: 600 };
  const rect = view.videoContentRect(landscape, 1920, 1080, "contain");
  assert.equal(rect.height, 450);
  assert.equal(rect.top, 75);
  assert.deepEqual(view.normalizePoint(0, 75, rect), { x: 0, y: 0 });
  assert.deepEqual(view.normalizePoint(800, 525, rect), { x: 1, y: 1 });
  // 竖屏旋转后内容矩形随元素变化，中心点击仍是 (0.5, 0.5)。
  const portrait = { left: 0, top: 0, width: 400, height: 800 };
  const rotated = view.videoContentRect(portrait, 1920, 1080, "contain");
  assert.deepEqual(view.normalizePoint(200, 400, rotated), { x: 0.5, y: 0.5 });
  assert.deepEqual(view.normalizePoint(-100, 900, rotated), { x: 0, y: 1 });
});
