import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/clipboard-sync.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const { hasLocalChange, shouldApplyRemote } = await import(
  `data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`
);

test("unchanged clipboard text does not echo back", () => {
  assert.equal(hasLocalChange("hello", "hello"), false);
  assert.equal(shouldApplyRemote("hello", "hello", "hello"), false);
});

test("local edits made during a remote request are preserved", () => {
  assert.equal(hasLocalChange("new", "old"), true);
  assert.equal(shouldApplyRemote("new", "old", "remote"), false);
  assert.equal(shouldApplyRemote("old", "old", "remote"), true);
});

test("empty clipboard contents do not clear the other side", () => {
  assert.equal(hasLocalChange(null, "old"), false);
  assert.equal(shouldApplyRemote("old", "old", ""), false);
});
