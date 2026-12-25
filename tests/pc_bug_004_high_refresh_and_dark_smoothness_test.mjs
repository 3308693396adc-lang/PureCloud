import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// 兼容 W:\PureCloud (subst 虚拟盘) 与物理路径 F:\Pure series\PureCloud 下 pnpm 符号链接解析
function resolveRepoRoot() {
  const localCandidate = path.resolve(__dirname, "..");
  const pnpmMarker = path.join(localCandidate, "node_modules", ".pnpm");
  if (fs.existsSync(pnpmMarker)) {
    try {
      const realPnpm = fs.realpathSync(pnpmMarker);
      return path.resolve(realPnpm, "..", "..");
    } catch {
      return localCandidate;
    }
  }
  return localCandidate;
}

const REPO_DIR = resolveRepoRoot();

const { createServer } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/vite/dist/node/index.js")).href
);
const { default: react } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/@vitejs/plugin-react/dist/index.js")).href
);
const { default: tailwindcss } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/@tailwindcss/vite/dist/index.mjs")).href
);

function findFreePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const addr = s.address();
      s.close(() => resolve(addr.port));
    });
    s.on("error", reject);
  });
}

function findBrowserExecutable() {
  const candidates = [
    process.env.PURECLOUD_TEST_BROWSER,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
  ].filter(Boolean);
  for (const exe of candidates) {
    if (fs.existsSync(exe)) return exe;
  }
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-004 浏览器级回归测试");
}

async function createCdpClient(wsUrl) {
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });
  let seq = 1;
  const pending = new Map();
  const pageErrors = [];
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (msg.method === "Runtime.exceptionThrown") {
      pageErrors.push(
        msg.params?.exceptionDetails?.exception?.description ||
          msg.params?.exceptionDetails?.text ||
          "Unknown page exception"
      );
    }
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error.message));
      else resolve(msg.result);
    }
  });
  return {
    pageErrors,
    send(method, params = {}) {
      const id = seq++;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    async evalAsync(expression) {
      const res = await this.send("Runtime.evaluate", {
        expression,
        awaitPromise: true,
        returnByValue: true,
      });
      if (res.exceptionDetails) {
        throw new Error(
          res.exceptionDetails.exception?.description ||
            res.exceptionDetails.text ||
            JSON.stringify(res.exceptionDetails)
        );
      }
      return res.result?.value;
    },
    close() {
      ws.close();
    },
  };
}

function buildHarnessPlugin() {
  return {
    name: "pc-bug-004-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_004__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-004 Regression Suite</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const TINY_PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAADklEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    const invokeLog = [];
    const windowCmdLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const state = {
      isMaximized: false,
      drives: [
        { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
        { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
        { id: 3, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "Google Drive", show_on_home: true },
      ],
      dirItems: [
        { name: "架构设计白皮书.pdf", full_path: "/aliyun/架构设计白皮书.pdf", size: 8420000, is_dir: false, modified: "2026-12-06T10:00:00Z", created: "", thumb: "", sign: "", category: "document", drive_kind: "aliyun", stream_url: "http://127.0.0.1:5244/d/aliyun/a.pdf" },
        { name: "4K高刷样片_120fps.mp4", full_path: "/aliyun/4K高刷样片_120fps.mp4", size: 512000000, is_dir: false, modified: "2026-12-06T11:00:00Z", created: "", thumb: TINY_PNG, sign: "", category: "video", drive_kind: "aliyun", stream_url: "http://127.0.0.1:5244/d/aliyun/v.mp4" },
        { name: "课程资料归档", full_path: "/aliyun/课程资料归档", size: 0, is_dir: true, modified: "2026-12-06T09:00:00Z", created: "", thumb: "", sign: "", category: "folder", drive_kind: "aliyun", stream_url: "" },
      ],
      recentStore: [
        { full_path: "/aliyun/4K高刷样片_120fps.mp4", name: "4K高刷样片_120fps.mp4", size: 512000000, category: "video", drive_kind: "aliyun", thumb: TINY_PNG, stream_url: "", modified: "2026-12-06T11:00:00Z", source: "opened", playbackTime: 120, duration: 600, updated_at_ms: Date.now() - 1000 },
        { full_path: "/quark/纪录片_深海极光.mp4", name: "纪录片_深海极光.mp4", size: 920000000, category: "video", drive_kind: "quark", thumb: TINY_PNG, stream_url: "", modified: "2026-12-06T08:00:00Z", source: "opened", playbackTime: 300, duration: 1800, updated_at_ms: Date.now() - 2000 },
        { full_path: "/aliyun/架构设计白皮书.pdf", name: "架构设计白皮书.pdf", size: 8420000, category: "document", drive_kind: "aliyun", thumb: "", stream_url: "", modified: "2026-12-06T10:00:00Z", source: "opened", updated_at_ms: Date.now() - 3000 },
        { full_path: "/gdrive/临床笔记汇总.docx", name: "临床笔记汇总.docx", size: 420000, category: "document", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "2026-12-06T07:00:00Z", source: "saved", updated_at_ms: Date.now() - 4000 },
      ],
    };

    window.__PC004_STATE__ = { invokeLog, windowCmdLog, state, TINY_PNG };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { windowLabel: "main", label: "main" },
      },
      transformCallback(fn) {
        const id = cbId++;
        callbacks.set(id, fn);
        return id;
      },
      unregisterCallback(id) {
        callbacks.delete(id);
      },
      async invoke(cmd, payload) {
        invokeLog.push({ cmd, payload });
        if (cmd.startsWith("plugin:window|")) {
          windowCmdLog.push({ cmd, payload });
          if (cmd === "plugin:window|is_maximized") return state.isMaximized;
          if (cmd === "plugin:window|toggle_maximize") {
            state.isMaximized = !state.isMaximized;
            return null;
          }
          if (cmd === "plugin:window|minimize" || cmd === "plugin:window|close" || cmd === "plugin:window|start_dragging") {
            return null;
          }
          return null;
        }
        if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
        if (cmd === "get_engine_status" || cmd === "update_ui_preferences") {
          return {
            state: "running",
            version: "v4.2.9",
            app_version: "1.0.0",
            port: 5244,
            base_url: "http://127.0.0.1:5244",
            binary_path: "",
            data_dir: "F:\\\\Pure series\\\\PureCloud\\\\Release\\\\data",
            bin_dir: "",
            temp_dir: "",
            webview_dir: "",
            job_object_bound: true,
            zero_appdata_compliant: true,
            admin_authenticated: true,
            mounted_storages_count: 3,
            proxy: { mode: "auto", effective_proxy: null, no_proxy: "", source_label: "直连", system_proxy: { enabled: false, raw_server: "", normalized_url: null } },
            google_drive: { reachable: true, pill_text: "Google 已连通", latency_ms: 18, detail: "", checked_at: "" },
            standby_drives: [],
            ink_color: payload?.inkColor || "#09090B",
            close_to_tray: true,
            keep_alive_background: true,
            preferences: {
              default_conflict_policy: "rename",
              auto_clear_completed: false,
              transfer_concurrency: 3,
              startup_behavior: "home",
              startup_custom_path: "/",
              last_browsed_path: "/",
              file_sort_by: "name",
              file_sort_order: "asc",
              default_video_quality: "1080",
              default_video_dir: "",
              default_save_companion_meta: false,
            },
            last_error: null,
          };
        }
        if (cmd === "list_drives") return state.drives;
        if (cmd === "fs_list_dir") {
          return {
            path: payload?.path || "/aliyun",
            total: state.dirItems.length,
            items: state.dirItems,
          };
        }
        if (cmd === "fs_load_recent_activity_store") return state.recentStore;
        if (cmd === "fs_save_recent_activity_store") {
          state.recentStore = payload?.items || [];
          return state.recentStore;
        }
        if (cmd === "fs_sync_cloud_recent_activity") {
          return { items: state.recentStore, synced_drives: [], drive_counts: {}, drive_notes: {}, synced_at_ms: Date.now() };
        }
        if (cmd === "fs_get_video_cover_url") return TINY_PNG;
        if (cmd === "staging_list_cloud_copy_jobs" || cmd === "list_driver_templates") return [];
        if (cmd === "get_transfer_queue") {
          return { concurrency_limit: 3, active_count: 0, total_speed_bps: 0, tasks: [] };
        }
        if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
        if (cmd === "device_get_config") {
          return { local_mounts: [], computer_remote: { host: "", port: 5245, protocol: "openlist", username: "", password: "", token: "", root_folder_path: "", use_embedded_tailscale: false, embedded_ts_hostname: "" } };
        }
        if (cmd === "bridge_get_status") {
          return {
            running: true,
            config: { enabled: true, port: 5245, allow_lan: true, sync_root: "/gdrive/Pure Series" },
            sync_root: "/gdrive/Pure Series",
            revisions: { purenote: 12, pureread: 8, pureview: 5 },
            local_endpoint: "http://127.0.0.1:5245",
            lan_endpoint: "http://192.168.1.10:5245",
            tailscale_endpoint: "http://100.88.1.2:5245",
            qr_pairing_uri: "purecloud://pair",
            connection_uri: "purecloud://local",
            last_error: null,
          };
        }
        if (cmd === "video_get_toolchain_status") {
          return { platform: "windows", ytdlp_ready: true, ffmpeg_ready: true, ytdlp_version: "2026.01", ffmpeg_version: "7.1", bin_dir: "" };
        }
        return null;
      }
    };
  </script>
  <script type="module" src="/@pc-bug-004-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_004__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-004-entry.js") return "\0pc-bug-004-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-004-entry.js") return null;
      return `
import React from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import App from "/src/App";
import {
  applyInkColor,
  applyThemeMode,
  getCachedInkColor,
  getCachedThemeMode,
  isThemeSwitchingTransient,
} from "/src/utils/theme";
import {
  estimateSmoothedRefreshRate,
  getActiveRefreshSamplerCount,
  selectPeakAndroidDisplayMode,
  startRefreshRateSampler,
} from "/src/utils/refreshRateProbe";
import {
  closeRightDrawer,
  closeSettingsModal,
  openSettingsModal,
} from "/src/utils/uiOverlayStore";

applyThemeMode("light");
applyInkColor("#09090B");

const root = createRoot(document.getElementById("root"));
root.render(React.createElement(App));

window.__PC004_API__ = {
  applyThemeMode,
  applyInkColor,
  getCachedThemeMode,
  getCachedInkColor,
  isThemeSwitchingTransient,
  estimateSmoothedRefreshRate,
  getActiveRefreshSamplerCount,
  selectPeakAndroidDisplayMode,
  startRefreshRateSampler,
  openSettingsModal,
  closeSettingsModal,
  closeRightDrawer,
};
window.__PC004_READY__ = true;
`;
    },
  };
}

describe("PC-BUG-004 双端原生峰值高刷解锁、设置页低调实时刷新率、深浅色零卡顿与窗口控制栏全视图回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-004-edge-"));

    viteServer = await createServer({
      root: REPO_DIR,
      configFile: false,
      cacheDir: path.join(userDataDir, "vite-cache"),
      plugins: [react(), tailwindcss(), buildHarnessPlugin()],
      server: { host: "127.0.0.1", port: vitePort, strictPort: true, watch: null },
      logLevel: "error",
    });
    await viteServer.listen();

    const browserExe = findBrowserExecutable();
    browserProc = spawn(
      browserExe,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--window-size=1360,860",
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${userDataDir}`,
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    let wsUrl = null;
    for (let i = 0; i < 60; i += 1) {
      try {
        const resp = await fetch(`http://127.0.0.1:${cdpPort}/json/list`);
        const pages = await resp.json();
        const page = pages.find((p) => p.type === "page" && p.webSocketDebuggerUrl);
        if (page) {
          wsUrl = page.webSocketDebuggerUrl;
          break;
        }
      } catch {
        // wait
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.ok(wsUrl, "未能连接到 Headless 浏览器 CDP");

    cdp = await createCdpClient(wsUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1360,
      height: 860,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_004__.html` });

    let ready = false;
    for (let i = 0; i < 160; i += 1) {
      ready = await cdp.evalAsync(
        `Boolean(window.__PC004_READY__ && document.querySelector('button[aria-label="最小化窗口"]'))`
      );
      if (ready) break;
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.equal(ready, true, `页面初始化超时: ${cdp.pageErrors.join("; ")}`);
  });

  after(async () => {
    try { await cdp?.send("Browser.close"); } catch {}
    try { cdp?.close(); } catch {}
    if (browserProc && browserProc.exitCode === null) {
      try { browserProc.kill(); } catch {}
      await Promise.race([
        new Promise((r) => browserProc.once("exit", r)),
        new Promise((r) => setTimeout(r, 1500)),
      ]);
    }
    try { await viteServer?.close(); } catch {}
    if (userDataDir) {
      try { fs.rmSync(userDataDir, { recursive: true, force: true, maxRetries: 4, retryDelay: 100 }); } catch {}
    }
  });

  test("1. Android + Windows 原生峰值高刷解锁契约核验与多分辨率峰值档位选择矩阵", async () => {
    const ktPath = path.join(
      REPO_DIR,
      "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/MainActivity.kt"
    );
    const rsPath = path.join(REPO_DIR, "src-tauri/src/lib.rs");
    const ktSource = fs.readFileSync(ktPath, "utf8");
    const rsSource = fs.readFileSync(rsPath, "utf8");

    // Android 端：必须移除旧版 119f..121f (120Hz) 硬编码封顶截断，并在全生命周期枚举 supportedModes 写入 preferredDisplayModeId
    assert.equal(
      ktSource.includes("119f..121f"),
      false,
      "MainActivity.kt 严禁残留将 144Hz/165Hz/185Hz 压回 120Hz 的 119f..121f 截断逻辑"
    );
    assert.ok(ktSource.includes("selectPeakDisplayMode("), "应包含同最高分辨率峰值高刷筛选函数");
    assert.ok(ktSource.includes("attrs.preferredDisplayModeId = bestMode.modeId"), "应写入 preferredDisplayModeId");
    assert.ok(ktSource.includes("attrs.preferredRefreshRate = bestMode.refreshRate"), "应同步写入 preferredRefreshRate");
    assert.ok(ktSource.includes("DisplayManager.DisplayListener"), "应注册 DisplayListener 动态重申峰值高刷");
    assert.ok(ktSource.includes("Build.VERSION_CODES.UPSIDE_DOWN_CAKE"), "应覆盖 Android 14+ 具体峰值帧率提示");

    // Windows 端：WebView2 参数不得包含 60fps 帧率上限节流，且应禁用电池省电锁 60Hz
    assert.ok(rsSource.includes("windows_webview2_browser_args()"), "Tauri Windows 应注入高刷保障浏览器参数");
    assert.ok(rsSource.includes("msEdgeBatterySaver,BatterySaverModeAvailable"), "应禁用 WebView2 省电锁 60Hz 特性");
    assert.equal(rsSource.includes("--frame-rate-limit"), false, "严禁配置帧率上限节流参数");

    // 验证多分辨率 + 超高刷选择矩阵
    const matrixRes = await cdp.evalAsync(`
      (() => {
        const pick = window.__PC004_API__.selectPeakAndroidDisplayMode;
        // 场景 A：2K 165Hz 旗舰机（含 60/90/120/144/165Hz 与 FHD 降级档），当前系统在 60Hz，应直达 2K@165Hz
        const modes165 = [
          { modeId: 1, physicalWidth: 1080, physicalHeight: 2400, refreshRate: 60 },
          { modeId: 2, physicalWidth: 1080, physicalHeight: 2400, refreshRate: 120 },
          { modeId: 3, physicalWidth: 1440, physicalHeight: 3200, refreshRate: 60 },
          { modeId: 4, physicalWidth: 1440, physicalHeight: 3200, refreshRate: 120 },
          { modeId: 5, physicalWidth: 1440, physicalHeight: 3200, refreshRate: 144 },
          { modeId: 6, physicalWidth: 1440, physicalHeight: 3200, refreshRate: 165 },
        ];
        const chosen165 = pick(modes165, modes165[2]);

        // 场景 B：185Hz 电竞平板/手机，即使当前分辨率在低档也应升至最高分辨率峰值 185Hz
        const modes185 = [
          { modeId: 10, physicalWidth: 1200, physicalHeight: 2680, refreshRate: 60 },
          { modeId: 11, physicalWidth: 1200, physicalHeight: 2680, refreshRate: 120 },
          { modeId: 12, physicalWidth: 1200, physicalHeight: 2680, refreshRate: 185 },
        ];
        const chosen185 = pick(modes185, modes185[0]);

        // 场景 C：特殊双模屏（4K 仅支持 60Hz，FHD 支持 120Hz，用户当前处于 FHD），应保留更高刷 120Hz 而非掉回 60Hz
        const modesDual = [
          { modeId: 21, physicalWidth: 1644, physicalHeight: 3840, refreshRate: 60 },
          { modeId: 22, physicalWidth: 1096, physicalHeight: 2560, refreshRate: 60 },
          { modeId: 23, physicalWidth: 1096, physicalHeight: 2560, refreshRate: 120 },
        ];
        const chosenDual = pick(modesDual, modesDual[1]);

        return { chosen165, chosen185, chosenDual };
      })()
    `);

    assert.equal(matrixRes.chosen165.modeId, 6);
    assert.equal(matrixRes.chosen165.refreshRate, 165);
    assert.equal(matrixRes.chosen185.modeId, 12);
    assert.equal(matrixRes.chosen185.refreshRate, 185);
    assert.equal(matrixRes.chosenDual.modeId, 23);
    assert.equal(matrixRes.chosenDual.refreshRate, 120);
  });

  test("2. 设置页低调实时刷新率采样精度（60~240Hz）与离开设置页立即 cancelAnimationFrame 零空闲开销", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const {
          estimateSmoothedRefreshRate,
          startRefreshRateSampler,
          getActiveRefreshSamplerCount,
          openSettingsModal,
          closeSettingsModal,
        } = window.__PC004_API__;

        const mkJittered = (hz) => {
          const base = 1000 / hz;
          const arr = [0.4, 185]; // 混入非法极短帧与后台长卡顿离群帧
          for (let i = 0; i < 20; i += 1) {
            const jitter = ((i % 5) - 2) * (base * 0.012);
            arr.push(base + jitter);
          }
          return arr;
        };

        const sampledTiers = {
          hz60: estimateSmoothedRefreshRate(mkJittered(60)),
          hz90: estimateSmoothedRefreshRate(mkJittered(90)),
          hz120: estimateSmoothedRefreshRate(mkJittered(120)),
          hz144: estimateSmoothedRefreshRate(mkJittered(144)),
          hz165: estimateSmoothedRefreshRate(mkJittered(165)),
          hz180: estimateSmoothedRefreshRate(mkJittered(180)),
          hz185: estimateSmoothedRefreshRate(mkJittered(185)),
          hz240: estimateSmoothedRefreshRate(mkJittered(240)),
        };

        // 注入确定性虚拟 rAF 调度器验证采样启动、隐藏挂起与 stop 销毁
        let nextId = 1;
        let pendingCb = null;
        let cancelCalls = 0;
        let hidden = false;
        const observed = [];
        const stopVirtual = startRefreshRateSampler(
          (hz) => observed.push(hz),
          {
            requestAnimationFrame(cb) {
              pendingCb = cb;
              return nextId++;
            },
            cancelAnimationFrame() {
              cancelCalls += 1;
              pendingCb = null;
            },
            isHidden: () => hidden,
          }
        );
        const activeDuringVirtual = getActiveRefreshSamplerCount();
        let now = 1000;
        for (let i = 0; i < 16; i += 1) {
          now += 1000 / 144;
          const fn = pendingCb;
          pendingCb = null;
          if (fn) fn(now);
        }
        stopVirtual();
        const activeAfterVirtualStop = getActiveRefreshSamplerCount();
        const pendingClearedAfterStop = pendingCb === null;

        // 验证真实 UI：首页默认状态下零活跃采样器
        closeSettingsModal();
        await new Promise((r) => setTimeout(r, 120));
        const activeOnHome = getActiveRefreshSamplerCount();
        const hzNodeOnHome = Boolean(document.querySelector('[data-testid="settings-live-hz"]'));

        // 打开「设置 -> 外观」：启动唯一采样器并渲染低调次要读数
        openSettingsModal("appearance");
        let hzText = "";
        for (let i = 0; i < 30; i += 1) {
          await new Promise((r) => setTimeout(r, 40));
          const el = document.querySelector('[data-testid="settings-live-hz"]');
          if (el && el.textContent && el.textContent.trim()) {
            hzText = el.textContent.trim();
            break;
          }
        }
        const activeInAppearance = getActiveRefreshSamplerCount();
        const hzEl = document.querySelector('[data-testid="settings-live-hz"]');
        const hzStyle = hzEl ? getComputedStyle(hzEl) : null;
        const styleMetrics = hzStyle
          ? {
              fontSizePx: parseFloat(hzStyle.fontSize),
              opacity: parseFloat(hzStyle.opacity),
              backgroundColor: hzStyle.backgroundColor,
              borderTopWidth: parseFloat(hzStyle.borderTopWidth) || 0,
            }
          : null;

        // 在设置内切换到「网络」分区：外观卸载，采样器立即归零
        const netNavBtn = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent && b.textContent.trim() === "网络"
        );
        netNavBtn?.click();
        await new Promise((r) => setTimeout(r, 80));
        const activeInNetworkTab = getActiveRefreshSamplerCount();

        // 切回「外观」后再关闭整个设置模态框：采样器必须立即 cancelAnimationFrame 归零
        const appNavBtn = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent && b.textContent.trim() === "外观"
        );
        appNavBtn?.click();
        await new Promise((r) => setTimeout(r, 80));
        const activeBackInAppearance = getActiveRefreshSamplerCount();

        closeSettingsModal();
        await new Promise((r) => setTimeout(r, 260));
        const activeAfterCloseSettings = getActiveRefreshSamplerCount();

        return {
          sampledTiers,
          observed,
          cancelCalls,
          activeDuringVirtual,
          activeAfterVirtualStop,
          pendingClearedAfterStop,
          activeOnHome,
          hzNodeOnHome,
          activeInAppearance,
          hzText,
          styleMetrics,
          activeInNetworkTab,
          activeBackInAppearance,
          activeAfterCloseSettings,
        };
      })()
    `);

    assert.deepEqual(res.sampledTiers, {
      hz60: 60,
      hz90: 90,
      hz120: 120,
      hz144: 144,
      hz165: 165,
      hz180: 180,
      hz185: 185,
      hz240: 240,
    });
    assert.deepEqual(res.observed, [144]);
    assert.equal(res.activeDuringVirtual, 1);
    assert.equal(res.activeAfterVirtualStop, 0);
    assert.ok(res.cancelCalls >= 1, "stop() 必须显式调用 cancelAnimationFrame");
    assert.equal(res.pendingClearedAfterStop, true);

    assert.equal(res.activeOnHome, 0, "首页空闲态不得运行任何刷新率采样 rAF");
    assert.equal(res.hzNodeOnHome, false);
    assert.equal(res.activeInAppearance, 1, "进入设置外观页应启动唯一采样循环");
    assert.match(res.hzText, /^\d{2,3}\s*Hz$/, `设置外观页应显示实时 Hz 读数，实际为: ${res.hzText}`);
    assert.ok(res.styleMetrics, "应能读取刷新率角标样式");
    assert.ok(res.styleMetrics.fontSizePx <= 11, `刷新率读数字号应低调 <= 11px，实际 ${res.styleMetrics.fontSizePx}px`);
    assert.ok(res.styleMetrics.opacity <= 0.75, `刷新率读数应保持低对比度 opacity <= 0.75，实际 ${res.styleMetrics.opacity}`);
    assert.equal(res.styleMetrics.backgroundColor, "rgba(0, 0, 0, 0)", "低调读数不应带显眼胶囊背景色");
    assert.equal(res.styleMetrics.borderTopWidth, 0);

    assert.equal(res.activeInNetworkTab, 0, "离开外观页签应立即停止采样");
    assert.equal(res.activeBackInAppearance, 1);
    assert.equal(res.activeAfterCloseSettings, 0, "关闭设置弹窗后必须立即销毁 rAF 采样");
  });

  test("3. 深浅色与主题色切换单帧零非合成器重绘风暴、滑块 GPU 丝滑保留且不误触发 DistortionWave 快照", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const {
          applyThemeMode,
          openSettingsModal,
          closeSettingsModal,
          isThemeSwitchingTransient,
        } = window.__PC004_API__;

        applyThemeMode("light");
        await new Promise((r) => setTimeout(r, 120));

        // 先点击侧栏「中转栏」将其展开，使页面同时挂载 DistortionWave + 首页卡片 + 设置弹窗
        const basketNavBtn = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent && b.textContent.includes("中转栏")
        );
        basketNavBtn?.click();
        await new Promise((r) => setTimeout(r, 180));

        const dwEl = document.querySelector("[data-distortion-wave]");
        assert_dw: if (!dwEl) {
          throw new Error("展开中转栏后未找到 DistortionWave 容器");
        }

        // 记录 Android 桥接同步回调
        const androidThemeCalls = [];
        window.CloudGlassAndroid = {
          openExternalUrl: () => true,
          copyToClipboard: () => true,
          syncThemeMode: (m) => {
            androidThemeCalls.push(m);
            return true;
          },
        };

        openSettingsModal("appearance");
        await new Promise((r) => setTimeout(r, 220));

        // 统计切换深色瞬间：1) 同步瞬态标记；2) 微任务后 React commit 滑块位移动画与全树非合成器动画数
        const darkBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "深色"
        );
        darkBtn?.click();
        const transientRightAfterClick = isThemeSwitchingTransient();
        const syncAnims = document.getAnimations({ subtree: true }).map((a) => a.transitionProperty || "");

        await new Promise((r) => setTimeout(r, 16));
        const commitAnims = document.getAnimations({ subtree: true }).map((a) => a.transitionProperty || "");

        const isNonCompositor = (prop) =>
          Boolean(prop && prop !== "transform" && prop !== "opacity");
        const nonCompositorSync = syncAnims.filter(isNonCompositor);
        const nonCompositorCommit = commitAnims.filter(isNonCompositor);
        const hasThumbTransformAnim = commitAnims.includes("transform");

        // 等待瞬态自动释放（<= 140ms）后，核验 data-theme-switching 已清除，日常交互微动效恢复
        await new Promise((r) => setTimeout(r, 150));
        const transientClearedAfterFrames = !isThemeSwitchingTransient();
        const rootThemeAfterDark = document.documentElement.dataset.theme;
        const normalTapTransitionRestored = getComputedStyle(darkBtn).transitionProperty.includes("transform");

        // 再切换主题强调色「蓝色」与切回浅色模式
        const glacierBtn = document.querySelector('[data-testid="theme-swatch-glacier"]') || Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "蓝色"
        );
        glacierBtn?.click();
        const nonCompositorOnAccent = document
          .getAnimations({ subtree: true })
          .map((a) => a.transitionProperty || "")
          .filter(isNonCompositor);

        await new Promise((r) => setTimeout(r, 150));
        const lightBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "浅色"
        );
        lightBtn?.click();
        const nonCompositorBackToLight = document
          .getAnimations({ subtree: true })
          .map((a) => a.transitionProperty || "")
          .filter(isNonCompositor);

        await new Promise((r) => setTimeout(r, 150));

        // 还原桌面环境（移除临时注入的 CloudGlassAndroid 并收起中转栏与设置）
        delete window.CloudGlassAndroid;
        closeSettingsModal();
        const collapseBtn = document.querySelector('[data-staging-bar] button[title*="收起"], [data-staging-bar] button');
        basketNavBtn?.click();
        await new Promise((r) => setTimeout(r, 120));

        return {
          transientRightAfterClick,
          nonCompositorSync,
          nonCompositorCommit,
          hasThumbTransformAnim,
          transientClearedAfterFrames,
          rootThemeAfterDark,
          normalTapTransitionRestored,
          nonCompositorOnAccent,
          nonCompositorBackToLight,
          androidThemeCalls,
        };
      })()
    `);

    assert.equal(res.transientRightAfterClick, true, "点击切换深色瞬间应激活 data-theme-switching 瞬态冻结");
    assert.deepEqual(res.nonCompositorSync, [], "切换深色同步阶段全树不得产生任何 color/background/box-shadow 过渡动画");
    assert.deepEqual(res.nonCompositorCommit, [], "切换深色提交阶段全树不得产生任何非合成器过渡动画");
    assert.equal(res.hasThumbTransformAnim, true, "外观分段器胶囊滑块应保留纯 GPU transform 丝滑滑动动画");
    assert.equal(res.transientClearedAfterFrames, true, "首帧合成后应自动移除 data-theme-switching 恢复常态微动效");
    assert.equal(res.rootThemeAfterDark, "dark");
    assert.equal(res.normalTapTransitionRestored, true);
    assert.deepEqual(res.nonCompositorOnAccent, [], "切换主题强调色同样不得产生全树颜色重绘过渡风暴");
    assert.deepEqual(res.nonCompositorBackToLight, [], "切回浅色模式同样应保持零非合成器过渡风暴");
    assert.deepEqual(res.androidThemeCalls, ["dark", "light"], "应异步同步 Android 原生状态栏深浅色");
  });

  test("4. 内嵌窗口控制栏全视图（首页 / 网盘目录 / 中转栏 / 设置页 / 对话框 / 窄窗口）无死角与纯 transform/opacity 微动效", async () => {
    const inspectControlsInCurrentView = `
      (() => {
        const groups = Array.from(document.querySelectorAll("[data-window-controls]")).filter((el) => {
          const cs = getComputedStyle(el);
          const r = el.getBoundingClientRect();
          return cs.display !== "none" && cs.visibility !== "hidden" && parseFloat(cs.opacity) > 0 && r.width > 0 && r.height > 0;
        });
        if (groups.length !== 1) {
          return { ok: false, reason: "可见窗口控制栏组数不为 1: " + groups.length };
        }
        const group = groups[0];
        const minBtn = group.querySelector('button[aria-label="最小化窗口"]');
        const maxBtn = group.querySelector('button[aria-label="最大化窗口"], button[aria-label="还原窗口"]');
        const closeBtn = group.querySelector('button[aria-label="关闭窗口"]');
        if (!minBtn || !maxBtn || !closeBtn) {
          return { ok: false, reason: "缺少最小化/最大化/关闭按钮" };
        }
        const checkHitAndTransition = (btn) => {
          const r = btn.getBoundingClientRect();
          const cx = r.left + r.width / 2;
          const cy = r.top + r.height / 2;
          const topEl = document.elementFromPoint(cx, cy);
          const hitSelf = Boolean(topEl && (topEl === btn || btn.contains(topEl)));
          const cs = getComputedStyle(btn);
          const beforeCs = getComputedStyle(btn, "::before");
          return {
            hitSelf,
            topTag: topEl ? topEl.tagName + "." + String(topEl.className) : "null",
            transitionProperty: cs.transitionProperty,
            beforeTransitionProperty: beforeCs.transitionProperty,
            rightEdgeDist: window.innerWidth - r.right,
            topEdgeDist: r.top,
          };
        };
        return {
          ok: true,
          mode: group.getAttribute("data-window-controls"),
          maximizedAttr: maxBtn.getAttribute("data-maximized"),
          min: checkHitAndTransition(minBtn),
          max: checkHitAndTransition(maxBtn),
          close: checkHitAndTransition(closeBtn),
        };
      })()
    `;

    // 4.1 首页视图（1360x860）
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1360,
      height: 860,
      deviceScaleFactor: 1,
      mobile: false,
    });
    const homeView = await cdp.evalAsync(inspectControlsInCurrentView);
    assert.equal(homeView.ok, true, homeView.reason);
    assert.equal(homeView.mode, "inline");
    for (const key of ["min", "max", "close"]) {
      assert.equal(homeView[key].hitSelf, true, `首页 ${key} 按钮不得被遮挡: ${homeView[key].topTag}`);
      assert.equal(homeView[key].transitionProperty, "transform, opacity", `首页 ${key} 按钮过渡仅允许 transform, opacity`);
      assert.equal(homeView[key].beforeTransitionProperty, "transform, opacity", `首页 ${key} ::before 过渡仅允许 transform, opacity`);
    }
    assert.ok(homeView.close.rightEdgeDist <= 48 && homeView.close.topEdgeDist <= 40, "窗口控制栏必须位于右上角");

    // 4.2 切换至网盘目录页 (/aliyun) + 打开「新建文件夹」轻对话框 + 展开中转栏 + 打开设置页
    const multiViewRes = await cdp.evalAsync(`
      (async () => {
        const inspect = () => ${inspectControlsInCurrentView};
        const cmdLog = window.__PC004_STATE__.windowCmdLog;
        cmdLog.length = 0;

        // 进入阿里云盘目录页
        const aliBtn = Array.from(document.querySelectorAll("aside nav button")).find(
          (b) => b.textContent && b.textContent.includes("阿里云盘")
        );
        aliBtn?.click();
        await new Promise((r) => setTimeout(r, 220));
        const driveDirCheck = inspect();

        // 在目录页顶栏空白处验证拖拽与双击最大化
        const headerBar = document.querySelector("header > div.lg\\\\:flex");
        if (headerBar) {
          const hr = headerBar.getBoundingClientRect();
          headerBar.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0, detail: 1, clientX: hr.left + hr.width * 0.45, clientY: hr.top + hr.height / 2 }));
          headerBar.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, button: 0, detail: 2, clientX: hr.left + hr.width * 0.45, clientY: hr.top + hr.height / 2 }));
        }
        await new Promise((r) => setTimeout(r, 80));
        const cmdsAfterHeaderDrag = cmdLog.map((x) => x.cmd);

        // 点击右上角最大化/还原按钮，校验图标状态切换
        const maxBtn = document.querySelector('[data-window-controls="inline"] button[aria-label="最大化窗口"], [data-window-controls="inline"] button[aria-label="还原窗口"]');
        const beforeMaxAttr = maxBtn?.getAttribute("data-maximized");
        maxBtn?.click();
        await new Promise((r) => setTimeout(r, 80));
        const afterMaxAttr = maxBtn?.getAttribute("data-maximized");

        // 打开「新建文件夹」轻对话框（经右下角 + 号菜单进入，验证 CgDialogFrame 模态浮层窗口控制栏零遮挡零重影）
        const fabBtn = document.querySelector('[data-testid="floating-action-fab"]');
        fabBtn?.click();
        await new Promise((r) => setTimeout(r, 180));
        const mkdirBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.trim() === "新建文件夹"
        );
        mkdirBtn?.click();
        await new Promise((r) => setTimeout(r, 200));
        const mkdirModalCheck = inspect();
        const cancelMkdirBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.trim() === "取消"
        );
        cancelMkdirBtn?.click();
        await new Promise((r) => setTimeout(r, 180));

        // 展开中转栏视图
        const basketNavBtn = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent && b.textContent.includes("中转栏")
        );
        basketNavBtn?.click();
        await new Promise((r) => setTimeout(r, 200));
        const basketCheck = inspect();

        // 在中转栏展开面板顶栏空白处验证拖拽支持
        const basketHeader = document.querySelector("[data-staging-bar] .cg-panel-header");
        const countBeforeBasketDrag = cmdLog.length;
        if (basketHeader) {
          basketHeader.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0, detail: 1 }));
        }
        const basketDragTriggered = cmdLog.slice(countBeforeBasketDrag).some((x) => x.cmd === "plugin:window|start_dragging");
        basketNavBtn?.click();
        await new Promise((r) => setTimeout(r, 160));

        // 打开「设置」页：验证浮层窗口控制栏接管、底层原位按钮隐藏（零双影）且点击最小化/关闭正常发 IPC，设置顶栏空白处可拖拽
        window.__PC004_API__.openSettingsModal("appearance");
        await new Promise((r) => setTimeout(r, 220));
        const settingsCheck = inspect();

        const settingsHeader = document.querySelector(".liquid-glass-elevated .cg-panel-header");
        const countBeforeSettingsOps = cmdLog.length;
        if (settingsHeader) {
          settingsHeader.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0, detail: 1 }));
        }
        const floatingGroup = document.querySelector('[data-window-controls="floating"]');
        floatingGroup?.querySelector('button[aria-label="最小化窗口"]')?.click();
        floatingGroup?.querySelector('button[aria-label="关闭窗口"]')?.click();
        await new Promise((r) => setTimeout(r, 80));
        const settingsWindowCmds = cmdLog.slice(countBeforeSettingsOps).map((x) => x.cmd);

        window.__PC004_API__.closeSettingsModal();
        await new Promise((r) => setTimeout(r, 180));

        return {
          driveDirCheck,
          cmdsAfterHeaderDrag,
          beforeMaxAttr,
          afterMaxAttr,
          mkdirModalCheck,
          basketCheck,
          basketDragTriggered,
          settingsCheck,
          settingsWindowCmds,
        };
      })()
    `);

    assert.equal(multiViewRes.driveDirCheck.ok, true, multiViewRes.driveDirCheck.reason);
    assert.equal(multiViewRes.driveDirCheck.min.hitSelf, true);
    assert.equal(multiViewRes.driveDirCheck.close.hitSelf, true);
    assert.ok(multiViewRes.cmdsAfterHeaderDrag.includes("plugin:window|start_dragging"), "目录顶栏空白处应触发窗口拖拽");
    assert.ok(multiViewRes.cmdsAfterHeaderDrag.includes("plugin:window|toggle_maximize"), "目录顶栏空白处双击应触发最大化切换");
    assert.notEqual(multiViewRes.beforeMaxAttr, multiViewRes.afterMaxAttr, "点击最大化/还原按钮应同步切换图标状态");

    assert.equal(multiViewRes.mkdirModalCheck.ok, true, multiViewRes.mkdirModalCheck.reason);
    assert.equal(multiViewRes.mkdirModalCheck.mode, "floating");
    assert.equal(multiViewRes.mkdirModalCheck.close.hitSelf, true);

    assert.equal(multiViewRes.basketCheck.ok, true, multiViewRes.basketCheck.reason);
    assert.equal(multiViewRes.basketCheck.close.hitSelf, true);
    assert.equal(multiViewRes.basketDragTriggered, true, "中转栏展开面板顶栏空白处应支持窗口拖拽");

    assert.equal(multiViewRes.settingsCheck.ok, true, multiViewRes.settingsCheck.reason);
    assert.equal(multiViewRes.settingsCheck.mode, "floating", "打开设置页时应由顶层浮窗控制栏无缝接管且零重影");
    assert.equal(multiViewRes.settingsCheck.min.hitSelf, true);
    assert.equal(multiViewRes.settingsCheck.max.hitSelf, true);
    assert.equal(multiViewRes.settingsCheck.close.hitSelf, true);
    assert.equal(multiViewRes.settingsCheck.close.transitionProperty, "transform, opacity");
    assert.deepEqual(multiViewRes.settingsWindowCmds, [
      "plugin:window|start_dragging",
      "plugin:window|minimize",
      "plugin:window|close",
    ]);

    // 4.3 窄桌面窗口视口（960x660, < lg）验证 compact 内嵌控制栏同样可达
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 960,
      height: 660,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await new Promise((r) => setTimeout(r, 120));
    const compactView = await cdp.evalAsync(inspectControlsInCurrentView);
    assert.equal(compactView.ok, true, compactView.reason);
    assert.equal(compactView.close.hitSelf, true);
    assert.equal(compactView.close.transitionProperty, "transform, opacity");

    // 恢复 1360x860 桌面视口
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1360,
      height: 860,
      deviceScaleFactor: 1,
      mobile: false,
    });
  });

  test("5. 全站零 backdrop-filter 红线复核与零未捕获页面异常", async () => {
    const scanRes = await cdp.evalAsync(`
      (async () => {
        window.__PC004_API__.applyThemeMode("dark");
        window.__PC004_API__.openSettingsModal("appearance");
        await new Promise((r) => setTimeout(r, 180));

        const badNodes = [];
        for (const el of document.querySelectorAll("*")) {
          for (const pseudo of [null, "::before", "::after"]) {
            const cs = getComputedStyle(el, pseudo);
            const bf = cs.backdropFilter || cs.webkitBackdropFilter || "none";
            if (bf !== "none") {
              badNodes.push({ tag: el.tagName, cls: String(el.className), pseudo, bf });
            }
          }
        }
        window.__PC004_API__.closeSettingsModal();
        window.__PC004_API__.applyThemeMode("light");
        return badNodes;
      })()
    `);

    assert.deepEqual(scanRes, [], `严禁引入任何 backdrop-filter 模糊滤镜: ${JSON.stringify(scanRes)}`);
    assert.deepEqual(cdp.pageErrors, [], `运行期间不得产生任何未捕获前端异常: ${cdp.pageErrors.join("; ")}`);
  });
});
