import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

function load(name, dependencies = {}) {
  const file = new URL("../src/" + name + ".ts", import.meta.url);
  const source = readFileSync(file, "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
    },
  });
  const exports = {};
  Function(
    "exports",
    "require",
    outputText,
  )(exports, (id) => {
    assert.ok(id in dependencies, id);
    return dependencies[id];
  });
  return exports;
}
const model = load("library/model");
const at = Date.now() - 60000;
const file = {
  full_path: "/quark/洪武大案/第01集.mp4",
  name: "第01集.mp4",
  size: 4321,
  drive_kind: "quark",
  category: "video",
  modified: "2026",
};
const member = model.toggle(model.makeItem(file), at - 100);

const device = load("library/deviceSync", { "./model": model });
const doc = {
  ...file,
  name: "文档.pdf",
  full_path: "/quark/文档.pdf",
  category: "document",
};
const recentDoc = {
  ...doc,
  source: "opened",
  updatedAt: at,
  stream_url: "private-url",
  thumb: "private-thumb",
  coverDataUrl: "private-cover",
};
const history = model.progress(
  model.makeItem({ ...file, full_path: "/quark/第01集.mp4" }),
  60,
  1800,
  at,
);
const local = model.toggle(
  model.makeItem({
    ...file,
    drive_kind: "local",
    full_path: "/local/第01集.mp4",
  }),
  at,
);
const book = model.toggle(model.makeItem(doc), at);

test("PC-BUG-022 设备码、配置码和独立应用的中枢码分别处理", () => {
  assert.deepEqual(device.deviceCode(" pure-library://test#abc\n "), {
    kind: "library",
    value: "pure-library://test#abc",
  });
  assert.throws(
    () => device.deviceCode("cgbridge://connect?example"),
    /无效的设备码格式/,
  );
  assert.throws(() => device.deviceCode("incomplete#k=example"), /完整配置码/);
  for (const code of [
    "112 233",
    "CGV2.example#k=demo",
    "CGVAULT1.example#k=demo",
    "cloudglass://sync?u=a&k=b",
  ])
    assert.deepEqual(device.deviceCode(code), {
      kind: "settings",
      value: code.replaceAll(" ", ""),
    });
});
test("PC-BUG-022 已连接、暂停、登录过期和连接异常不能混淆", () => {
  for (const status of ["connected", "work", "online", "已连接", "success"])
    assert.equal(device.needsAttention({ status }), false);
  assert.equal(
    device.needsAttention({ status: "running", status_message: "已连接" }),
    false,
  );
  assert.equal(
    device.needsAttention({ status: "error", status_message: "已连接" }),
    true,
  );
  assert.equal(
    device.needsAttention({ status: "work", auth_expired: true }),
    true,
  );
  assert.equal(
    device.needsAttention({ status: "error", disabled: true }),
    false,
  );
});
test("PC-BUG-022 文件记录最小化，排除本地、离线和被动列举", () => {
  const value = device.recentMetadata(recentDoc);
  assert.equal(value.full_path, doc.full_path);
  assert.doesNotMatch(JSON.stringify(value), /private-/);
  for (const change of [
    { drive_kind: "computer" },
    { source: "synced" },
    { updatedAt: 0 },
    { full_path: "/.pure-offline/文档.pdf" },
    { full_path: "/quark/../文档.pdf" },
  ])
    assert.equal(device.recentMetadata({ ...recentDoc, ...change }), undefined);
  assert.equal(device.syncable(history), true);
  assert.equal(device.syncable(local), false);
  assert.equal(device.syncable(model.makeItem(file)), false);
});

function fixture(items, files, native) {
  const rows = new Map(items.map((item) => [item.ref.full_path, item]));
  const store = {
    ready: Promise.resolve(),
    snapshot: () => rows,
    put(entries) {
      for (const entry of entries) rows.set(entry.ref.full_path, entry);
    },
  };
  const core = {
    invoke: async (command, args) => {
      if (command === "fs_load_recent_activity_store")
        return files.map((f) => ({ ...f, updated_at_ms: f.updatedAt }));
      if (command === "fs_save_recent_activity_store") return;
      if (command === "fs_sync_cloud_recent_activity")
        return { items: [], watched: [], synced_drives: [] };
      return native(command, args);
    },
  };
  const recent = load("utils/recentActivity", {
    react: {},
    "../library/model": model,
    "../library/store": store,
    "@tauri-apps/api/core": core,
  });
  let receive;
  const link = load("library/sync", {
    react: { useEffect: (fn) => fn(), useSyncExternalStore: (_, get) => get() },
    "@tauri-apps/api/core": core,
    "@tauri-apps/api/event": {
      listen: async (event, fn) => {
        assert.equal(event, "library-request");
        receive = fn;
      },
    },
    "./model": model,
    "./store": store,
    "./deviceSync": device,
    "../utils/recentActivity": recent,
  });
  link.LibrarySync();
  return {
    rows,
    link,
    recent,
    respond: (payload) => receive({ payload: { id: "fixture", payload } }),
  };
}

test("PC-BUG-022 两端一次交换合并 View、Read、历史与文件，随后下拉刷新并同步删除", async (t) => {
  const localValues = new Map();
  const storage = {
    getItem: (key) => localValues.get(key),
    setItem: (k, v) => localValues.set(k, v),
  };
  const old = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, "localStorage", old);
    else delete globalThis.localStorage;
  });
  let reply;
  const packets = [];
  const host = fixture(
    [model.progress(member, 45, 1800, at), book],
    [],
    async (cmd, args) => {
      if (cmd === "library_pair")
        return { mode: args.action === "host" ? "host" : "off" };
      if (cmd === "library_reply") {
        reply(args.payload);
        return;
      }
      throw Error(cmd);
    },
  );
  await host.link.pair("host");
  assert.equal(host.link.useLink().last, undefined);
  const peer = fixture(
    [model.progress(member, 80, 1800, at + 50), history, local],
    [recentDoc],
    async (cmd, args) => {
      if (cmd === "library_pair")
        return { mode: args.action === "connect" ? "peer" : "off" };
      assert.equal(cmd, "library_exchange");
      packets.push(args.payload);
      return new Promise((resolve) => {
        reply = resolve;
        host.respond(args.payload);
      });
    },
  );
  await peer.link.pair("connect", "sample");
  assert.equal(packets.length, 1);
  assert.equal(packets[0].kind, "sync");
  assert.doesNotMatch(JSON.stringify(packets), /private-|\/local\//);
  assert.ok(host.link.useLink().last);
  assert.ok(peer.link.useLink().last);
  assert.equal(host.rows.get(file.full_path).position.value, 80);
  assert.equal(host.rows.get(history.ref.full_path).member.value, false);
  assert.equal(
    host.recent.getRecentActivitySnapshot()[0].full_path,
    doc.full_path,
  );
  assert.equal(peer.rows.get(doc.full_path).member.value, true);
  host.rows.set(file.full_path, model.progress(member, 19, 1800, at + 100));
  const manual = host.link.syncNow();
  const result = await peer.link.refreshTogether();
  await manual;
  assert.match(result.summaryText, /View、Read/);
  assert.equal(packets.length, 2);
  assert.equal(peer.rows.get(file.full_path).position.value, 19);
  await peer.recent.clearRecentItems("files");
  await peer.link.syncNow();
  assert.equal(packets[2].removed[0].full_path, doc.full_path);
  assert.equal(host.recent.getRecentActivitySnapshot().length, 0);
  host.recent.mergeDeviceRecents([recentDoc], []);
  assert.equal(host.recent.getRecentActivitySnapshot().length, 0);
  host.recent.mergeDeviceRecents(
    [{ ...recentDoc, updatedAt: Date.now() + 1 }],
    [],
  );
  assert.equal(host.recent.getRecentActivitySnapshot().length, 1);
});
test("PC-BUG-022 无响应、无效数据不返回成功，不用旧连接结果覆盖新会话", async () => {
  const responses = [
    { items: [member], files: [{ ...recentDoc, drive_kind: "local" }] },
    { items: [book] },
  ];
  let resolve;
  const peer = fixture([], [], async (cmd, args) => {
    if (cmd === "library_pair")
      return { mode: args.action === "connect" ? "peer" : "off" };
    return (
      responses.shift() ??
      new Promise((done) => {
        resolve = done;
      })
    );
  });
  await peer.link.pair("connect", "sample");
  assert.equal(peer.link.useLink().last, undefined);
  assert.match(peer.link.useLink().error, /无效/);
  assert.equal(peer.rows.size, 0);
  await peer.link.syncNow();
  assert.ok(peer.link.useLink().last);
  assert.equal(peer.link.useLink().error, undefined);
  const pending = peer.link.syncNow();
  await new Promise((done) => setImmediate(done));
  await peer.link.pair("off");
  resolve({ items: [member] });
  await pending;
  assert.equal(peer.link.useLink().mode, "off");
  assert.equal(peer.rows.has(member.ref.full_path), false);
});

test("PC-BUG-022 检查同名目录展示真实数量，不把部分列表当成唯一目录", () => {
  const dir = { name: "Pure Series", is_dir: true };
  const result = (items, total = items.length) =>
    device.describeSyncRoot(dir.name, { items, total });
  assert.match(result([]), /不会创建/);
  assert.match(result([dir]), /一个同名目录/);
  assert.match(result([dir], 4), /不完整/);
  assert.match(result(Array(4).fill(dir)), /4 个同名项/);
  assert.match(result([{ ...dir, is_dir: false }]), /同名文件/);
});
