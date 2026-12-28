import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/display-view.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const {
  normalizeFitMode, loadFitMode, saveFitMode,
  videoContentRect, normalizePoint, actualCssSize, resolutionOptions,
} = await import(`data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`);

test("normalizeFitMode only accepts known modes, defaults to contain", () => {
  assert.equal(normalizeFitMode("actual"), "actual");
  assert.equal(normalizeFitMode("fill"), "fill");
  assert.equal(normalizeFitMode("contain"), "contain");
  assert.equal(normalizeFitMode("stretch"), "contain");
  assert.equal(normalizeFitMode(null), "contain");
  assert.equal(normalizeFitMode(undefined), "contain");
});

test("fit mode persists through storage and tolerates missing storage", () => {
  const store = new Map();
  const storage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
  };
  assert.equal(loadFitMode(storage), "contain");
  saveFitMode(storage, "actual");
  assert.equal(loadFitMode(storage), "actual");
  assert.equal(loadFitMode(undefined), "contain");
  saveFitMode(undefined, "fill"); // 不抛异常
});

test("videoContentRect is the full element in fill/actual or when metadata missing", () => {
  const el = { left: 100, top: 50, width: 800, height: 600 };
  assert.deepEqual(videoContentRect(el, 1920, 1080, "fill"), el);
  assert.deepEqual(videoContentRect(el, 1920, 1080, "actual"), el);
  assert.deepEqual(videoContentRect(el, 0, 0, "contain"), el);
});

test("contain rect letterboxes a 16:9 stream inside a 4:3 window", () => {
  // 窗口 800x600（4:3），视频 1920x1080（16:9）：内容宽 800、高 450，上下各 75 黑边。
  const rect = videoContentRect({ left: 0, top: 0, width: 800, height: 600 }, 1920, 1080, "contain");
  assert.equal(rect.width, 800);
  assert.equal(rect.height, 450);
  assert.equal(rect.left, 0);
  assert.equal(rect.top, 75);
});

test("contain rect pillarboxes a 4:3 stream inside a 16:9 window", () => {
  // 窗口 1280x720（16:9），视频 1024x768（4:3）：内容高 720、宽 960，左右各 160 黑边。
  const rect = videoContentRect({ left: 0, top: 0, width: 1280, height: 720 }, 1024, 768, "contain");
  assert.equal(rect.height, 720);
  assert.equal(rect.width, 960);
  assert.equal(rect.left, 160);
  assert.equal(rect.top, 0);
});

test("normalizePoint maps corners and clamps letterbox clicks to edges", () => {
  const content = { left: 0, top: 75, width: 800, height: 450 };
  assert.deepEqual(normalizePoint(0, 75, content), { x: 0, y: 0 });
  assert.deepEqual(normalizePoint(800, 525, content), { x: 1, y: 1 });
  // 点在上侧黑边（y=0）被钳制到远程画面顶边，而不是得到负坐标。
  assert.deepEqual(normalizePoint(400, 0, content), { x: 0.5, y: 0 });
  // 左右黑边点击钳制到 x=0/1。
  assert.deepEqual(normalizePoint(-50, 300, content), { x: 0, y: 0.5 });
  assert.deepEqual(normalizePoint(900, 300, content), { x: 1, y: 0.5 });
  assert.deepEqual(normalizePoint(10, 10, { left: 0, top: 0, width: 0, height: 0 }), { x: 0, y: 0 });
});

test("actualCssSize divides remote pixels by local scale factor", () => {
  assert.deepEqual(actualCssSize(1920, 1080, 2), { width: 960, height: 540 });
  assert.deepEqual(actualCssSize(1920, 1080, 1), { width: 1920, height: 1080 });
  assert.deepEqual(actualCssSize(100, 100, 0), { width: 100, height: 100 });
});

test("resolutionOptions dedupes by WxH, skips invalid entries and labels refresh", () => {
  const options = resolutionOptions([
    { width: 1920, height: 1080, refresh: 60 },
    { width: 1920, height: 1080, refresh: 30 },
    { width: 1280, height: 720 },
    { width: 0, height: 720 },
    null,
    {},
  ]);
  assert.equal(options.length, 2);
  assert.deepEqual(options[0], { value: "1920x1080", width: 1920, height: 1080, refresh: 60, label: "1920×1080 · 60Hz" });
  assert.equal(options[1].value, "1280x720");
  assert.equal(options[1].label, "1280×720");
});
