import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/file-manager-core.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const core = await import(
  `data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`
);

test("bytesToHex / hexToBytes round trips binary chunks", () => {
  const bytes = new Uint8Array([0, 15, 16, 31, 32, 127, 128, 255]);
  const hex = core.bytesToHex(bytes);
  assert.equal(hex, "000f101f207f80ff");
  assert.deepEqual(core.hexToBytes(hex), bytes);
  assert.deepEqual(core.hexToBytes(""), new Uint8Array(0));
});

test("formatBytes scales units and handles invalid input", () => {
  assert.equal(core.formatBytes(0), "0 B");
  assert.equal(core.formatBytes(512), "512 B");
  assert.equal(core.formatBytes(1024), "1.0 KB");
  assert.equal(core.formatBytes(1536), "1.5 KB");
  assert.equal(core.formatBytes(1024 * 1024 * 3.2), "3.2 MB");
  assert.equal(core.formatBytes(1024 ** 3 * 2), "2.0 GB");
  assert.equal(core.formatBytes(-1), "—");
  assert.equal(core.formatBytes(Number.NaN), "—");
});

test("formatSpeed and formatEta guard zero and non-finite values", () => {
  assert.equal(core.formatSpeed(0), "—");
  assert.equal(core.formatSpeed(Number.NaN), "—");
  assert.match(core.formatSpeed(2048), /KB\/s/);
  assert.equal(core.formatEta(-1), "—");
  assert.equal(core.formatEta(0), "0 秒");
  assert.match(core.formatEta(45), /秒/);
  assert.match(core.formatEta(125), /分/);
});

test("baseName handles posix and windows separators", () => {
  assert.equal(core.baseName("/Users/demo/Downloads/a.zip"), "a.zip");
  assert.equal(core.baseName("C:\\Users\\demo\\a.zip"), "a.zip");
  assert.equal(core.baseName("a.zip"), "a.zip");
  assert.equal(core.baseName("/"), "/");
});

test("progressPercent clamps and completes at done phase", () => {
  assert.equal(core.progressPercent({ phase: "transferring", transferred: 50, total: 200 }), 25);
  assert.equal(core.progressPercent({ phase: "transferring", transferred: 999, total: 10 }), 100);
  assert.equal(core.progressPercent({ phase: "done", transferred: 1, total: 2 }), 100);
  assert.equal(core.progressPercent({ phase: "connecting", transferred: 0, total: 0 }), 0);
});

test("averageSpeed and etaSeconds derive transfer estimates", () => {
  const startedAt = 1_000_000;
  assert.equal(core.averageSpeed(10_000, startedAt, startedAt + 2000), 5000);
  assert.equal(core.averageSpeed(10_000, startedAt, startedAt + 10), 0); // 间隔过小不估算
  const eta = core.etaSeconds({ transferred: 5000, total: 15000, startedAt });
  assert.ok(Number.isFinite(eta) && eta > 0);
  assert.equal(
    core.etaSeconds({ transferred: 100, total: 100, startedAt }),
    Number.POSITIVE_INFINITY,
  );
});

test("formatModified tolerates null and invalid timestamps", () => {
  assert.equal(core.formatModified(null), "");
  assert.equal(core.formatModified(Number.NaN), "");
  assert.match(core.formatModified(Date.UTC(2026, 11, 28)), /2026|12|28/);
});

test("escapeHtml neutralizes markup injection in file names", () => {
  assert.equal(
    core.escapeHtml(`<img src=x onerror="alert('x')">`),
    "&lt;img src=x onerror=&quot;alert(&#39;x&#39;)&quot;&gt;",
  );
});
