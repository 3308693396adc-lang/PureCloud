import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

function load(name, dependencies = {}) {
  const file = new URL("../src/" + name + ".ts", import.meta.url);
  const source = readFileSync(file, "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  });
  const exports = {};
  Function("exports", "require", outputText)(exports, (id) => {
    assert.ok(id in dependencies, id);
    return dependencies[id];
  });
  return exports;
}
const model = load("library/model");
const at = Date.now() - 60000;
const file = {
  full_path: "/quark/洪武大案/第01集.mp4", name: "第01集.mp4", size: 4321,
  drive_kind: "quark", category: "video", modified: "2026",
};
const member = model.toggle(model.makeItem(file), at - 100);
function library(initial, saved, incoming) {
  const rows = new Map(initial.map(item => [item.ref.full_path, item]));
  const store = {
    ready: Promise.resolve(), snapshot: () => rows,
    put(items) { for (const item of items) rows.set(item.ref.full_path, item); },
  };
  const recent = load("utils/recentActivity", {
    react: {}, "../library/model": model, "../library/store": store,
    "@tauri-apps/api/core": { invoke: async command => {
      if (command === "fs_load_recent_activity_store") return saved;
      if (command === "fs_sync_cloud_recent_activity") return incoming;
      if (command === "fs_save_recent_activity_store") return;
      throw new Error(command);
    }},
  });
  return { recent, rows, history: () => model.history([...rows.values()]) };
}
const watch = { ...file, updated_at_ms: at, playback_time: 330, duration: 2400, source: "opened" };

test("PC-BUG-021 刷新后已入库剧集立即出现在最近视频，文件时间不当作观看时间", async () => {
  const { recent, history } = library([member], [], {
    items: [{ ...watch, updated_at_ms: at + 5000 }], watched: [watch],
  });
  const result = await recent.syncCloudRecentActivity(true);
  assert.equal(result.items[0].full_path, file.full_path);
  assert.equal(history().length, 1);
  assert.deepEqual(history()[0].position, { at, value: 330, total: 2400 });
  assert.equal(history()[0].member.value, true);
});

test("PC-BUG-021 旧断点可补入空白书架记录，不恢复已清历史或覆盖较新的回退", async () => {
  const { recent, history } = library([member], [watch], {});
  await recent.ensureRecentActivityHydrated();
  assert.equal(history()[0]?.position.value, 330);
  for (const [item, expected] of [
    [{ ...member, hiddenAt: at + 1000 }, undefined],
    [model.progress(member, 9, 2400, at + 1), 9],
    [{ ...member, ref: { ...file, size: 12 } }, undefined],
  ]) {
    const state = library([item], [watch], { items: [watch], watched: [watch] });
    await state.recent.syncCloudRecentActivity(true);
    assert.equal(state.history()[0]?.position.value, expected);
  }
  const metadata = library([], [], { items: [watch], watched: [{ ...watch, playback_time: 0 }] });
  await metadata.recent.syncCloudRecentActivity(true);
  assert.deepEqual(metadata.history(), []);
});

test("PC-BUG-021 同亮度改色也推送顶部、底部和强调色，保留旧版原生桥", () => {
  const calls = [];
  globalThis.window = { CloudGlassAndroid: {
    syncThemeMode: mode => calls.push(mode),
    syncThemePalette(...args) { assert.equal(this, window.CloudGlassAndroid); calls.push(args); },
  }};
  try {
    const bridge = load("utils/androidBridge");
    for (const top of ["#EEEEEE", "#EFE0FD"]) {
      bridge.syncAndroidThemeMode("light", top, "#FFFFFF", "#564177");
      assert.deepEqual(calls.at(-1), ["light", top, "#FFFFFF", "#564177"]);
    }
    delete window.CloudGlassAndroid.syncThemePalette;
    bridge.syncAndroidThemeMode("dark", "#292929", "#111111", "#ABCDEF");
    assert.equal(calls.at(-1), "dark");
    bridge.syncAndroidThemeMode("dark", "#222222", "#161616", "#ABCDEF", false);
    assert.equal(calls.length, 3);
  } finally { delete globalThis.window; }
});

test("PC-BUG-021 分段路径保留网盘名、同名目录和特殊字符", () => {
  assert.deepEqual(model.folderTrail("/"), []);
  assert.deepEqual(model.folderTrail("/baidu/北京 #1/北京 #1"), [
    { name: "baidu", path: "/baidu" },
    { name: "北京 #1", path: "/baidu/北京 #1" },
    { name: "北京 #1", path: "/baidu/北京 #1/北京 #1" },
  ]);
});

test("PC-BUG-021 View 单独记忆画质和去色带，普通网盘预览保留原偏好", () => {
  const data = new Map();
  globalThis.window = { localStorage: { setItem: (k,v) => data.set(k,v), getItem: k => data.get(k) } };
  try {
    const { loadVideoPlayerPrefs: get, saveVideoPlayerPrefs: save } = load("utils/videoPlayerPresets");
    save({ ...get(), filterId: "warm_sun", enhanceStrength: 34 });
    save({ ...get(true), enhanceStrength: 82, deband: 72, filterId: "cinema" }, true);
    assert.equal(get(true).deband, 72);
    assert.equal(get(true).enhanceStrength, 82);
    assert.equal(get(true).filterId, "cinema");
    assert.equal(get().filterId, "warm_sun");
    assert.equal(get().enhanceStrength, 34);
    assert.equal(get().deband, 0);
    assert.equal(save({ ...get(true), deband: 666 }, true).deband, 100);
  } finally { delete globalThis.window; }
});

test("PC-BUG-021 书架选集自然排序，切集仍用 View 播放器", () => {
  const { episodes } = load("library/files", { "./model": model, "@tauri-apps/api/core": {} });
  const files = ["10", "2", "1"].map(n => model.toggle(model.makeItem({
    ...file, name: n + ".mp4", full_path: "/quark/洪武大案/" + n + ".mp4",
  })));
  const list = episodes(new Map(files.map(x => [x.ref.full_path, x])), file);
  assert.deepEqual(list.map(x => x.name), ["1.mp4", "2.mp4", "10.mp4"]);
  assert.ok(list.every(x => x.libraryOpen));
});

test("PC-BUG-021 书库同步白名单不接受自定义图片和机器路径", () => {
  const item = model.parseItem({ ...member, cover: "file:///tmp/local.png", coverBlob: "local" });
  assert.deepEqual(item, member);
  assert.equal(model.exportable(item), true);
  assert.equal(model.exportable({ ...member, ref: { ...file, drive_kind: "local" } }), false);
});
