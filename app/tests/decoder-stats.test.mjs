import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/format.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const { classifyDecoder, lossPercent, formatJitter } = await import(
  `data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`
);

test("classifyDecoder recognizes platform hardware decoder names", () => {
  for (const name of ["VideoToolboxDecoder", "Video Toolbox", "d3d11va", "DXVA2", "NVDEC", "VAAPI", "MediaCodec"]) {
    const info = classifyDecoder({ decoderImplementation: name });
    assert.equal(info.kind, "hardware", `${name} should be hardware`);
    assert.equal(info.badge, "硬解");
    assert.equal(info.raw, name.trim());
  }
});

test("classifyDecoder recognizes software decoder names", () => {
  for (const name of ["OpenH264", "ffmpeg h264", "libvpx-vp9", "dav1d", "SoftwareDecoder"]) {
    const info = classifyDecoder({ decoderImplementation: name });
    assert.equal(info.kind, "software", `${name} should be software`);
    assert.equal(info.badge, "软解");
  }
});

test("classifyDecoder keeps unknown implementation name without guessing", () => {
  const info = classifyDecoder({ decoderImplementation: "MyFutureCodec v2" });
  assert.equal(info.kind, "unknown");
  assert.equal(info.badge, "解码");
  assert.equal(info.raw, "MyFutureCodec v2");
});

test("classifyDecoder falls back to powerEfficientDecoder then neutral system label", () => {
  assert.equal(classifyDecoder({ powerEfficientDecoder: true }).kind, "hardware");
  assert.equal(classifyDecoder({ powerEfficientDecoder: true }).badge, "硬解");
  // false 只代表"不节能"，不等于软解：无实现名时保持中性。
  assert.equal(classifyDecoder({ powerEfficientDecoder: false }).kind, "system");
  assert.equal(classifyDecoder({}).kind, "system");
  assert.equal(classifyDecoder({}).badge, "系统解码");
  // 空白字符串等同于缺失。
  assert.equal(classifyDecoder({ decoderImplementation: "   " }).raw, null);
  assert.equal(classifyDecoder({ decoderImplementation: "   " }).kind, "system");
});

test("lossPercent computes ratio from incremental counters", () => {
  assert.equal(lossPercent(1, 99), 1);
  assert.equal(lossPercent(0, 100), 0);
  assert.equal(lossPercent(50, 0), 100);
});

test("lossPercent never divides by zero and clamps bad input", () => {
  assert.equal(lossPercent(0, 0), 0);
  assert.equal(lossPercent(-3, 100), 0);
  assert.equal(lossPercent(Number.NaN, Number.NaN), 0);
  // 非有限计数器无意义，按 0 处理而不是产生 NaN/Infinity 百分比。
  assert.equal(lossPercent(Number.POSITIVE_INFINITY, 10), 0);
});

test("formatJitter converts seconds to milliseconds", () => {
  assert.equal(formatJitter(0.012), "12 ms");
  assert.equal(formatJitter(0), "0 ms");
  assert.equal(formatJitter(undefined), "—");
  assert.equal(formatJitter(null), "—");
  assert.equal(formatJitter(Number.NaN), "—");
  assert.equal(formatJitter(-0.5), "—");
});
