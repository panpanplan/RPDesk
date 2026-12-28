import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("../src/format.ts", import.meta.url), "utf8");
const javascript = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } }).outputText;
const { authFailureMessage } = await import(
  `data:text/javascript;base64,${Buffer.from(javascript).toString("base64")}`
);

test("authFailureMessage maps rate limiting regardless of launch mode", () => {
  const expected = "验证失败次数过多，请稍后再试";
  assert.equal(authFailureMessage("too_many_attempts", false), expected);
  assert.equal(authFailureMessage("too_many_attempts", true), expected);
});

test("authFailureMessage gives actionable guidance for passwordless rejects", () => {
  for (const reason of ["bad_code", undefined, null]) {
    const message = authFailureMessage(reason, true);
    assert.match(message, /免密连接被拒/);
    assert.match(message, /同账号免密/);
    assert.match(message, /验证码/);
  }
});

test("authFailureMessage keeps plain code flow message", () => {
  assert.equal(authFailureMessage("bad_code", false), "认证失败：bad_code");
  assert.equal(authFailureMessage(undefined, false), "认证失败：验证码错误");
});
