import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";

test("PS-BUG-001 -> PC-BUG-027 Read AI 助手模型选择器已安全移除且同步通道优雅拒绝旧端模型请求", () => {
  assert.equal(existsSync(new URL("../src/library/read/ModelPicker.tsx", import.meta.url)), false);
  assert.equal(existsSync(new URL("../src/library/read/Assistant.tsx", import.meta.url)), false);
  assert.equal(existsSync(new URL("../src/library/LibrarySettings.tsx", import.meta.url)), false);
  assert.equal(existsSync(new URL("../src-tauri/src/library_ai.rs", import.meta.url)), false);

  const syncSource = readFileSync(new URL("../src/library/sync.ts", import.meta.url), "utf8");
  assert.doesNotMatch(syncSource, /library_models/);
  assert.doesNotMatch(syncSource, /pc\.reader\.model/);
  assert.match(syncSource, /阅读助手功能已移除/);
});
