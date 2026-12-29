import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/host-bar-core.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const { elapsedLabel, peerCaption } = await import(
  `data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`
);

test("elapsedLabel formats mm:ss and h:mm:ss", () => {
  assert.equal(elapsedLabel(1000, 1000), "00:00");
  assert.equal(elapsedLabel(1000, 1065.9), "01:05");
  assert.equal(elapsedLabel(1000, 4659), "1:00:59");
  assert.equal(elapsedLabel(1000, 1000 + 26 * 3600 + 61), "26:01:01");
});

test("elapsedLabel tolerates invalid and future timestamps", () => {
  assert.equal(elapsedLabel(NaN, 1000), "00:00");
  assert.equal(elapsedLabel(1000, NaN), "00:00");
  assert.equal(elapsedLabel(2000, 1000), "00:00");
});

test("peerCaption groups device id and ignores invalid peers", () => {
  assert.equal(peerCaption("123456789"), "来自 123 456 789");
  assert.equal(peerCaption("12-34 56789"), "来自 123 456 789");
  assert.equal(peerCaption(null), "");
  assert.equal(peerCaption(undefined), "");
  assert.equal(peerCaption("abc"), "");
});
