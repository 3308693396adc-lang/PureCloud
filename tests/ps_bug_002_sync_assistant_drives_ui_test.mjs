import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { createServer } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function loadTs(relPath, dependencies = {}) {
  const file = new URL("../src/" + relPath + ".ts", import.meta.url);
  const source = fs.readFileSync(file, "utf8");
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

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

test("PS-BUG-002 网盘设置页 5 个已挂载网盘在 390px 手机端与 900px 桌面端行高与按钮严格齐平、零参差折行", async (t) => {
  const browserExe = [
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  ].find((p) => fs.existsSync(p));
  assert.ok(browserExe, "expected local Edge/Chrome binary for real DOM layout check");

  const port = await getFreePort();
  const dbgPort = await getFreePort();
  const userData = fs.mkdtempSync(path.join(os.tmpdir(), "ps002-drives-ui-"));
  const server = await createServer({
    root: REPO_ROOT,
    configFile: false,
    cacheDir: path.join(userData, "vite-cache"),
    logLevel: "silent",
    server: { host: "127.0.0.1", port, strictPort: true, watch: null },
    plugins: [
      react(),
      tailwindcss(),
      {
        name: "ps-bug-002-drives-ui-fixture",
        configureServer(srv) {
          srv.middlewares.use("/__ps002_drives__.html", async (_req, res) => {
            const html = await srv.transformIndexHtml(
              "/__ps002_drives__.html",
              `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"/></head><body><div id="root"></div><script>
                window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
                window.__TAURI_INTERNALS__ = {
                  transformCallback(){return 1;}, unregisterCallback(){},
                  async invoke(cmd){
                    if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
                    if (cmd === "list_driver_templates") return [];
                    return [];
                  }
                };
              </script><script type="module">
                import "/src/styles/index.css";
                import React from "react";
                import { createRoot } from "react-dom/client";
                import { DriveMountDrawer } from "/src/components/Drives/DriveMountDrawer.tsx";
                const drives = [
                  { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘 · 资源库", show_on_home: true },
                  { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘 · 陌雪", show_on_home: true },
                  { id: 3, mount_path: "/baidu", driver: "BaiduNetdisk", kind: "baidu", status: "work", status_message: "", disabled: false, order: 3, remark: "百度网盘", show_on_home: true },
                  { id: 4, mount_path: "/123pan", driver: "123Pan", kind: "pan123", status: "work", status_message: "", disabled: false, order: 4, remark: "123云盘", show_on_home: true },
                  { id: 5, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 5, remark: "Google Drive", show_on_home: true },
                ];
                createRoot(document.getElementById("root")).render(
                  React.createElement("div", { className: "p-3 w-full" },
                    React.createElement(DriveMountDrawer, {
                      open: true, embedded: true, initialBrand: "aliyun", drives,
                      engineStatus: null, onClose: () => {}, onMounted: () => {},
                      onDrivesChanged: () => {}, onReorderDrives: () => {},
                      onRefreshProbe: async () => {}, onToast: () => {},
                    })
                  )
                );
              </script></body></html>`,
            );
            res.statusCode = 200;
            res.setHeader("Content-Type", "text/html; charset=utf-8");
            res.end(html);
          });
        },
      },
    ],
  });
  await server.listen();

  const proc = spawn(
    browserExe,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      `--remote-debugging-port=${dbgPort}`,
      `--user-data-dir=${userData}`,
      "--window-size=390,844",
      "about:blank",
    ],
    { stdio: "ignore" },
  );

  let ws;
  let send;
  t.after(async () => {
    try { await Promise.race([send?.("Browser.close"), new Promise((r) => setTimeout(r, 800))]); } catch {}
    try { ws?.close(); } catch {}
    try { proc.kill(); } catch {}
    await Promise.race([
      server.close(),
      new Promise((r) => setTimeout(r, 1500)),
    ]);
    await new Promise((r) => setTimeout(r, 150));
    try { fs.rmSync(userData, { recursive: true, force: true }); } catch {}
  });

  let wsUrl = "";
  for (let i = 0; i < 60; i++) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${dbgPort}/json/list`)).json();
      const target = list.find((x) => x.type === "page" && x.webSocketDebuggerUrl);
      if (target) {
        wsUrl = target.webSocketDebuggerUrl;
        break;
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 150));
  }
  assert.ok(wsUrl, "CDP WebSocket endpoint must become reachable");

  ws = new WebSocket(wsUrl);
  await new Promise((res, rej) => {
    ws.addEventListener("open", res, { once: true });
    ws.addEventListener("error", rej, { once: true });
  });
  let seq = 1;
  send = (method, params = {}) =>
    new Promise((resolve) => {
      const id = seq++;
      const onMsg = (ev) => {
        const msg = JSON.parse(String(ev.data));
        if (msg.id === id) {
          ws.removeEventListener("message", onMsg);
          resolve(msg.result);
        }
      };
      ws.addEventListener("message", onMsg);
      ws.send(JSON.stringify({ id, method, params }));
    });
  await send("Page.enable");
  await send("Emulation.setDeviceMetricsOverride", {
    width: 390,
    height: 844,
    deviceScaleFactor: 1,
    mobile: true,
  });
  await send("Page.navigate", { url: `http://127.0.0.1:${port}/__ps002_drives__.html` });

  const measureRows = async () => {
    const res = await send("Runtime.evaluate", {
      returnByValue: true,
      expression: `(() => {
        const rows = [...document.querySelectorAll('[data-testid^="mounted-drive-row-"]')];
        return rows.map((r) => {
          const rr = r.getBoundingClientRect();
          const info = r.children[0].getBoundingClientRect();
          const actions = r.children[1].getBoundingClientRect();
          const btns = [...r.children[1].querySelectorAll('button')].map((b) => b.getBoundingClientRect());
          return {
            id: r.getAttribute("data-testid"),
            rowHeight: Math.round(rr.height),
            overflowX: r.scrollWidth > r.clientWidth + 1,
            actionsWrappedBelow: actions.top >= info.bottom - 2,
            firstBtnLeft: Math.round(btns[0].left),
            lastBtnRight: Math.round(btns[btns.length - 1].right),
          };
        });
      })()`,
    });
    return res.result.value;
  };

  await send("Emulation.setDeviceMetricsOverride", {
    width: 390,
    height: 844,
    deviceScaleFactor: 1,
    mobile: true,
  });
  for (let i = 0; i < 60; i++) {
    const probe = await send("Runtime.evaluate", {
      returnByValue: true,
      expression: `document.querySelectorAll('[data-testid^="mounted-drive-row-"]').length`,
    });
    if ((probe.result?.value || 0) >= 5) break;
    await new Promise((r) => setTimeout(r, 120));
  }
  await new Promise((r) => setTimeout(r, 150));

  const mobileRows = await measureRows();
  assert.equal(mobileRows.length, 5);
  const mobileHeights = mobileRows.map((r) => r.rowHeight);
  const mobileFirstLefts = mobileRows.map((r) => r.firstBtnLeft);
  const mobileLastRights = mobileRows.map((r) => r.lastBtnRight);
  assert.ok(
    Math.max(...mobileHeights) - Math.min(...mobileHeights) <= 2,
    `390px 手机端全部 5 个网盘行高必须统一，实测: ${JSON.stringify(mobileRows)}`,
  );
  assert.ok(
    Math.max(...mobileFirstLefts) - Math.min(...mobileFirstLefts) <= 2 &&
      Math.max(...mobileLastRights) - Math.min(...mobileLastRights) <= 2,
    `390px 手机端全部 5 个网盘按钮组必须齐平对齐，实测: ${JSON.stringify(mobileRows)}`,
  );
  assert.ok(
    mobileRows.every((r) => !r.overflowX && r.actionsWrappedBelow),
    `390px 手机端应统一为清晰两段式布局且无横向溢出，实测: ${JSON.stringify(mobileRows)}`,
  );

  // 切换到 900px 桌面端：全部 5 行必须严格单行左右对齐、零折行
  await send("Emulation.setDeviceMetricsOverride", {
    width: 900,
    height: 800,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await new Promise((r) => setTimeout(r, 200));
  const desktopRows = await measureRows();
  assert.equal(desktopRows.length, 5);
  const desktopHeights = desktopRows.map((r) => r.rowHeight);
  assert.ok(
    Math.max(...desktopHeights) - Math.min(...desktopHeights) <= 2 &&
      Math.max(...desktopHeights) <= 64,
    `900px 桌面端全部 5 行必须单行等高，实测: ${JSON.stringify(desktopRows)}`,
  );
  assert.ok(
    desktopRows.every((r) => !r.actionsWrappedBelow && !r.overflowX),
    `900px 桌面端按钮不得折行，实测: ${JSON.stringify(desktopRows)}`,
  );
});

test("PS-BUG-002 Read 助手已安全移除且字幕批注核心功能完好保留", () => {
  for (const rel of [
    "../src/library/read/Assistant.tsx",
    "../src/library/read/ModelPicker.tsx",
    "../src/library/read/answers.ts",
    "../src/library/read/Choice.tsx",
    "../src/library/LibrarySettings.tsx",
    "../src-tauri/src/library_ai.rs",
  ]) {
    assert.equal(fs.existsSync(new URL(rel, import.meta.url)), false, `${rel} 应已被安全删除`);
  }

  const libraryPageSrc = fs.readFileSync(
    new URL("../src/library/LibraryPage.tsx", import.meta.url),
    "utf8",
  );
  assert.doesNotMatch(libraryPageSrc, /Assistant|阅读助手/);

  const subtitleSrc = fs.readFileSync(
    new URL("../src/library/read/SubtitleArticle.tsx", import.meta.url),
    "utf8",
  );
  assert.doesNotMatch(subtitleSrc, /askReader/);
  assert.match(subtitleSrc, /save_subtitle_notes/);
  assert.match(subtitleSrc, /保存批注/);
});

test("PS-BUG-002 全量同步覆盖深浅色主题、阅读与播放器前端偏好并过滤已移除模型键", async (t) => {
  const localValues = new Map([
    ["cg_theme_mode", "dark"],
    ["cg_ink_color", "#6366F1"],
    ["pc.reader.model", "agy:gemini-4-neon"],
    ["pc.reader.font", "18"],
    ["pc.reader.line", "1.8"],
    ["pc.comic.layout", "vertical"],
    ["pc.library.layout.Read", "list"],
    ["cg_video_player_prefs_v1", "{\"rate\":1.5}"],
    ["unlisted_secret_token", "must_never_sync"],
  ]);
  const dispatched = [];
  const oldStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const oldWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (k) => localValues.get(k) ?? null,
      setItem: (k, v) => localValues.set(k, v),
      removeItem: (k) => localValues.delete(k),
    },
  });
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      dispatchEvent: (ev) => dispatched.push(ev),
      addEventListener: () => {},
      removeEventListener: () => {},
      setInterval: () => 1,
      clearInterval: () => {},
      setTimeout: () => 1,
      clearTimeout: () => {},
    },
  });
  t.after(() => {
    if (oldStorage) Object.defineProperty(globalThis, "localStorage", oldStorage);
    else delete globalThis.localStorage;
    if (oldWindow) Object.defineProperty(globalThis, "window", oldWindow);
    else delete globalThis.window;
  });

  const model = loadTs("library/model");
  const device = loadTs("library/deviceSync", { "./model": model });
  const store = { ready: Promise.resolve(), snapshot: () => new Map(), put: () => {} };
  const calls = [];
  const core = {
    invoke: async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === "fs_load_recent_activity_store") return [];
      if (cmd === "fs_save_recent_activity_store") return;
      if (cmd === "update_synced_frontend_prefs") return {};
      if (cmd === "unified_sync_pull_all") {
        return {
          imported_count: 5,
          created_count: 5,
          updated_count: 0,
          drive_paths: ["/aliyun", "/quark", "/baidu", "/123pan", "/gdrive"],
          synced_cookie_count: 8,
          synced_cookie_sites: ["Bilibili"],
          preferences_synced: true,
          applied_preferences: {
            ink_color: "#0EA5E9",
            theme_mode: "light",
            default_conflict_policy: "rename",
            auto_clear_completed: true,
            transfer_concurrency: 6,
            file_sort_by: "modified",
            file_sort_order: "desc",
            default_video_quality: "1080p",
            default_video_dir: "/quark/Video",
            hidden_drive_mounts: ["/baidu"],
            drive_order: ["/quark", "/aliyun"],
            frontend_prefs: {
              "pc.reader.model": "codex:gpt-6.3-astra",
              "pc.reader.line": "2.0",
              "pc.reader.paper": "sepia",
              "secret.cookie": "blocked",
            },
          },
          computer_connected: true,
          source_os: "windows",
          exported_at: "2026-12-15T08:00:00Z",
        };
      }
      if (cmd === "unified_sync_discover") {
        return {
          tailscale_available: true,
          tailscale_logged_in: true,
          tailscale_running: true,
          tailscale_state: "running",
          self_hostname: "purecloud-mobile",
          self_ip: "100.64.0.2",
          tailnet_name: "demo@example.com",
          auth_url: "",
          mode: "tailscale",
          connected_peer: {
            ip: "100.64.0.1",
            port: 5245,
            hostname: "purecloud-desktop",
            os: "windows",
            is_desktop: true,
            files_port: 5244,
            drives_count: 5,
          },
          same_account_peers: [],
          computer_configured: true,
          computer_host: "100.64.0.1",
          last_error: "",
        };
      }
      if (cmd === "library_exchange") return { items: [], files: [], removed: [] };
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
    react: { useEffect: () => {}, useSyncExternalStore: (_, get) => get() },
    "@tauri-apps/api/core": core,
    "@tauri-apps/api/event": { listen: async () => () => {} },
    "./model": model,
    "./store": store,
    "./deviceSync": device,
    "../utils/recentActivity": recent,
  });

  const collected = syncMod.collectSyncedFrontendPrefs();
  assert.equal(collected.cg_theme_mode, "dark");
  assert.equal(collected["pc.reader.font"], "18");
  assert.equal("pc.reader.model" in collected, false);
  assert.equal("unlisted_secret_token" in collected, false);

  await syncMod.pullAllUnifiedSync("100.64.0.1", true);

  const pushPrefsCall = calls.find((c) => c.cmd === "update_synced_frontend_prefs");
  assert.ok(pushPrefsCall, "pullAllUnifiedSync 应先持久化本机前端偏好以参与双向同步");
  assert.equal(pushPrefsCall.args.themeMode, "dark");
  assert.equal(localValues.get("cg_theme_mode"), "light");
  assert.equal(localValues.get("cg_ink_color"), "#0EA5E9");
  assert.equal(localValues.get("pc.reader.line"), "2.0");
  assert.equal(localValues.get("pc.reader.model"), "agy:gemini-4-neon");
  assert.equal(localValues.get("pc.reader.paper"), "sepia");
  assert.equal(localValues.has("secret.cookie"), false);
  assert.equal(dispatched.some((e) => e.type === "pc-model-change"), false);
  assert.ok(dispatched.some((e) => e.type === "purecloud-synced-prefs-applied"));
});
