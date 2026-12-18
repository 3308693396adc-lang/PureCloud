import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

function loadTs(relPath, dependencies = {}) {
  const file = new URL("../src/" + relPath + ".ts", import.meta.url);
  const source = readFileSync(file, "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
    },
  });
  const exports = {};
  Function("exports", "require", outputText)(exports, (id) => {
    assert.ok(id in dependencies, `unexpected import ${id} in ${relPath}`);
    return dependencies[id];
  });
  return exports;
}

const model = loadTs("library/model");
const filesMod = loadTs("library/files", {
  "@tauri-apps/api/core": { invoke: async () => { throw new Error("unexpected invoke"); } },
  "./model": model,
});

function makeEntry(full_path, is_dir = false, category = "other") {
  const name = full_path.split("/").at(-1) || "";
  return {
    name,
    full_path,
    size: is_dir ? 0 : 1024,
    is_dir,
    modified: "2026-12-14",
    created: "2026-12-14",
    sign: "",
    thumb: "",
    category,
    drive_kind: "quark",
    stream_url: "",
  };
}

test("PC-BUG-026 整文件夹递归导入 View 自动过滤非视频并按自然序排序，且拦截网盘根目录", async () => {
  assert.equal(filesMod.isDriveRootPath("/"), true);
  assert.equal(filesMod.isDriveRootPath("/quark"), true);
  assert.equal(filesMod.isDriveRootPath("/gdrive-2/"), true);
  assert.equal(filesMod.isDriveRootPath("/quark/三体"), false);

  const tree = {
    "/quark/电视剧/三体": [
      makeEntry("/quark/电视剧/三体/第10集.mp4", false, "video"),
      makeEntry("/quark/电视剧/三体/第2集.mp4", false, "video"),
      makeEntry("/quark/电视剧/三体/第1集.mp4", false, "video"),
      makeEntry("/quark/电视剧/三体/第1集.srt", false, "document"),
      makeEntry("/quark/电视剧/三体/poster.jpg", false, "image"),
      makeEntry("/quark/电视剧/三体/番外篇", true),
    ],
    "/quark/电视剧/三体/番外篇": [
      makeEntry("/quark/电视剧/三体/番外篇/SP01.mkv", false, "video"),
      makeEntry("/quark/电视剧/三体/番外篇/info.nfo", false, "other"),
    ],
  };

  const res = await filesMod.collectFolderMedia("/quark/电视剧/三体", "View", {
    listDir: async (p) => tree[p] ?? [],
  });
  assert.equal(res.truncated, false);
  assert.equal(res.scannedDirs, 2);
  assert.deepEqual(
    res.entries.map((e) => e.full_path),
    [
      "/quark/电视剧/三体/第1集.mp4",
      "/quark/电视剧/三体/第2集.mp4",
      "/quark/电视剧/三体/第10集.mp4",
      "/quark/电视剧/三体/番外篇/SP01.mkv",
    ],
  );

  // maxFiles 上限保护
  const capped = await filesMod.collectFolderMedia("/quark/电视剧/三体", "View", {
    maxFiles: 2,
    listDir: async (p) => tree[p] ?? [],
  });
  assert.equal(capped.truncated, true);
  assert.equal(capped.entries.length, 2);

  // 根目录直接返回空不递归
  const rootRes = await filesMod.collectFolderMedia("/", "View", {
    listDir: async () => {
      throw new Error("should not scan /");
    },
  });
  assert.equal(rootRes.entries.length, 0);
});

test("PC-BUG-026 View 电视剧同目录多集自动聚合为剧集卡片并定位续播集数", () => {
  const baseAt = Date.now() - 120000;
  const ep1 = model.toggle(
    model.makeItem(makeEntry("/quark/三体/第1集.mp4", false, "video")),
    baseAt,
  );
  const ep2 = model.progress(
    model.toggle(
      model.makeItem(makeEntry("/quark/三体/第2集.mp4", false, "video")),
      baseAt + 10,
    ),
    600,
    2400,
    baseAt + 500,
  );
  const ep10 = model.progress(
    model.toggle(
      model.makeItem(makeEntry("/quark/三体/第10集.mp4", false, "video")),
      baseAt + 20,
    ),
    120,
    2400,
    baseAt + 900,
  );
  const movie = model.toggle(
    model.makeItem(makeEntry("/quark/电影/星际穿越.mp4", false, "video")),
    baseAt + 100,
  );
  const rootVideo = model.toggle(
    model.makeItem(makeEntry("/quark/散落片.mp4", false, "video")),
    baseAt + 50,
  );
  const comic = model.toggle(
    model.makeItem(makeEntry("/quark/漫画/进击的巨人.cbz", false, "archive")),
    baseAt + 80,
  );

  const grouped = filesMod.groupViewItems([ep10, movie, ep1, rootVideo, ep2, comic]);
  assert.equal(grouped.length, 4);
  assert.equal(grouped[0].type, "series");
  assert.equal(grouped[0].title, "三体");
  assert.deepEqual(
    grouped[0].episodes.map((e) => e.ref.name),
    ["第1集.mp4", "第2集.mp4", "第10集.mp4"],
  );
  assert.equal(grouped[0].active.ref.name, "第10集.mp4");
  assert.equal(grouped[0].watchedCount, 2);

  const singles = grouped.filter((g) => g.type === "single").map((g) => g.item.ref.name);
  assert.deepEqual(singles, ["星际穿越.mp4", "进击的巨人.cbz", "散落片.mp4"]);
});

test("PC-BUG-026 同 Tailscale 账号零配对自动发现、免生成设备码响应助手与一键全量拉取", async (t) => {
  const localValues = new Map();
  const oldStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (k) => localValues.get(k) ?? null,
      setItem: (k, v) => localValues.set(k, v),
      removeItem: (k) => localValues.delete(k),
    },
  });
  t.after(() => {
    if (oldStorage) Object.defineProperty(globalThis, "localStorage", oldStorage);
    else delete globalThis.localStorage;
  });

  const device = loadTs("library/deviceSync", { "./model": model });
  const rows = new Map();
  const store = {
    ready: Promise.resolve(),
    snapshot: () => rows,
    put(entries) {
      for (const e of entries) rows.set(e.ref.full_path, e);
    },
  };
  const calls = [];
  let libraryAuthorized = false;
  let replyWaiter = null;
  let listener = null;
  const waitReply = () =>
    new Promise((resolve) => {
      replyWaiter = resolve;
    });

  const core = {
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === "fs_load_recent_activity_store") return [];
      if (cmd === "fs_save_recent_activity_store") return;
      if (cmd === "fs_sync_cloud_recent_activity")
        return { items: [], watched: [], synced_drives: [] };
      if (cmd === "library_pair") return { mode: "off" };
      if (cmd === "unified_sync_discover") {
        return {
          tailscale_available: true,
          tailscale_logged_in: true,
          tailscale_running: true,
          tailscale_state: "running",
          self_hostname: "purecloud-mobile",
          self_ip: "100.99.188.6",
          tailnet_name: "demo@example.com",
          auth_url: "",
          mode: "tailscale",
          library_authorized: libraryAuthorized,
          connected_peer: {
            ip: "100.64.0.70",
            port: 5245,
            hostname: "purecloud-desktop",
            os: "windows",
            is_desktop: true,
            files_port: 5244,
            drives_count: 4,
          },
          same_account_peers: [],
          computer_configured: true,
          computer_host: "100.64.0.70",
          last_error: "",
        };
      }
      if (cmd === "unified_sync_pull_all") {
        return {
          imported_count: 3,
          created_count: 2,
          updated_count: 1,
          drive_paths: ["/aliyun", "/quark", "/baidu"],
          synced_cookie_count: 12,
          synced_cookie_sites: ["YouTube"],
          preferences_synced: true,
          applied_sync_root: "/quark/Pure Series",
          computer_connected: true,
          source_os: "windows",
          exported_at: "2026-12-14T08:00:00Z",
        };
      }
      if (cmd === "library_exchange") return { items: [], files: [], removed: [] };
      if (cmd === "library_models") return { models: ["gpt-6.3-astra", "gemini-4-neon"] };
      if (cmd === "library_reply") {
        replyWaiter?.(args.payload);
        replyWaiter = null;
        return;
      }
      throw new Error(`unexpected cmd: ${cmd}`);
    },
  };

  const recent = loadTs("utils/recentActivity", {
    react: {},
    "../library/model": model,
    "../library/store": store,
    "@tauri-apps/api/core": core,
  });

  const syncMod = loadTs("library/sync", {
    react: { useEffect: (fn) => fn(), useSyncExternalStore: (_, get) => get() },
    "@tauri-apps/api/core": core,
    "@tauri-apps/api/event": {
      listen: async (_event, fn) => {
        listener = fn;
        return () => {};
      },
    },
    "./model": model,
    "./store": store,
    "./deviceSync": device,
    "../utils/recentActivity": recent,
  });

  syncMod.LibrarySync();
  const visible = await syncMod.discoverUnifiedSync();
  assert.ok(visible.connected_peer);
  assert.equal(syncMod.remote(), false);
  await syncMod.syncNow();
  assert.ok(!calls.some(c => ["library_exchange", "unified_sync_pull_all"].includes(c.cmd)));
  libraryAuthorized = true;
  const discovered = await syncMod.discoverUnifiedSync();
  assert.equal(discovered.connected_peer.hostname, "purecloud-desktop");
  assert.equal(syncMod.useLink().mode, "tailscale");
  assert.equal(syncMod.remote(), true);

  // 一键拉取全部网盘/登录记录/电脑/外观并串联 View/Read 同步
  const report = await syncMod.pullAllUnifiedSync("100.64.0.70", true);
  assert.equal(report.imported_count, 3);
  assert.equal(report.computer_connected, true);
  assert.ok(calls.some((c) => c.cmd === "unified_sync_pull_all"));
  assert.ok(calls.some((c) => c.cmd === "library_exchange"));

  // PC-BUG-027: Read AI 助手已移除，收到旧端 models/ask 请求必须明确返回已移除提示，且 trusted=true 的 sync 仍正常互通
  const firstReply = waitReply();
  listener({
    payload: { id: "req-1", trusted: true, payload: { kind: "models" } },
  });
  assert.match((await firstReply).error, /阅读助手功能已移除/);

  const secondReply = waitReply();
  listener({
    payload: { id: "req-2", trusted: true, payload: { kind: "ask", question: "hi", path: "/a.txt" } },
  });
  assert.match((await secondReply).error, /阅读助手功能已移除/);

  const syncReply = waitReply();
  listener({
    payload: { id: "req-3", trusted: true, payload: { kind: "sync", items: [], files: [], removed: [] } },
  });
  const syncPayload = await syncReply;
  assert.equal(Array.isArray(syncPayload.items), true);
  assert.equal(Array.isArray(syncPayload.files), true);
});

test("PC-BUG-026 消除旧品牌节点名残留并统一同步页与文件夹菜单入口", () => {
  const devicesSrc = readFileSync(
    new URL("../src/components/Settings/DevicesSettingsSection.tsx", import.meta.url),
    "utf8",
  );
  assert.doesNotMatch(devicesSrc, /cloudglass-mobile/i);
  assert.match(devicesSrc, /purecloud-mobile/);
  assert.match(devicesSrc, /purecloud-desktop/);

  const settingsSrc = readFileSync(
    new URL("../src/components/Settings/SettingsModal.tsx", import.meta.url),
    "utf8",
  );
  assert.doesNotMatch(settingsSrc, /传输网盘账号与外观设置/);
  assert.doesNotMatch(settingsSrc, /PureNote/);
  assert.match(settingsSrc, /更多同步方式与网盘状态/);

  const membershipSrc = readFileSync(
    new URL("../src/library/MembershipAction.tsx", import.meta.url),
    "utf8",
  );
  assert.match(membershipSrc, /整个文件夹加入 View/);
  assert.match(membershipSrc, /collectFolderMedia/);
});
