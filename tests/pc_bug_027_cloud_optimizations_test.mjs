import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import ts from "typescript";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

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
const SCREENSHOT_DIR = process.env.PURECLOUD_CAPTURE_SCREENSHOTS || "";

const { createServer } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/vite/dist/node/index.js")).href
);
const { default: react } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/@vitejs/plugin-react/dist/index.js")).href
);
const { default: tailwindcss } = await import(
  pathToFileURL(path.join(REPO_DIR, "node_modules/@tailwindcss/vite/dist/index.mjs")).href
);

function loadTs(relPath, dependencies = {}) {
  const full = path.join(REPO_DIR, "src", `${relPath}.ts`);
  const source = fs.readFileSync(full, "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
    },
  });
  const exports = {};
  Function("exports", "require", outputText)(exports, (id) => {
    if (id in dependencies) return dependencies[id];
    throw new Error(`unexpected import ${id} in ${relPath}`);
  });
  return exports;
}

function readRepoFile(relPath) {
  return fs.readFileSync(path.join(REPO_DIR, relPath), "utf8");
}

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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-027 浏览器级回归测试");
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
        const timer = setTimeout(() => {
          pending.delete(id);
          reject(new Error(`CDP timeout (20s) on ${method}`));
        }, 20000);
        pending.set(id, {
          resolve: (val) => {
            clearTimeout(timer);
            resolve(val);
          },
          reject: (err) => {
            clearTimeout(timer);
            reject(err);
          },
        });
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
    async screenshot(fileName) {
      if (!SCREENSHOT_DIR) return;
      fs.mkdirSync(SCREENSHOT_DIR, { recursive: true });
      const { data } = await this.send("Page.captureScreenshot", {
        format: "png",
        fromSurface: true,
      });
      fs.writeFileSync(path.join(SCREENSHOT_DIR, fileName), Buffer.from(data, "base64"));
    },
    close() {
      ws.close();
    },
  };
}

function buildHarnessPlugin() {
  return {
    name: "pc-bug-027-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_027__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-027 Cloud Optimizations Harness</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const invokeLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const state = {
      scene: "settings",
      section: "drives",
      shelf: "Read",
      drives: [
        { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
        { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
        { id: 3, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "Google Drive", show_on_home: true },
        { id: 4, mount_path: "/baidu", driver: "BaiduNetdisk", kind: "baidu", status: "work", status_message: "", disabled: false, order: 4, remark: "百度网盘", show_on_home: true },
        { id: 5, mount_path: "/123", driver: "123Pan", kind: "pan123", status: "work", status_message: "", disabled: false, order: 5, remark: "123云盘", show_on_home: true }
      ],
      renamedEvents: [],
      toasts: []
    };
    window.__PC027__ = { state, invokeLog };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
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
        if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
        if (cmd === "list_drives") return state.drives;
        if (cmd === "rename_drive") {
          const input = payload?.input || {};
          const idx = state.drives.findIndex((d) => d.id === input.id);
          if (idx < 0) throw new Error("drive not found");
          const oldPath = state.drives[idx].mount_path;
          const newPath = input.mount_path || oldPath;
          const updated = {
            ...state.drives[idx],
            remark: input.remark,
            mount_path: newPath,
          };
          state.drives = state.drives.map((d, i) => (i === idx ? updated : d));
          return { drive: updated, old_mount_path: oldPath, new_mount_path: newPath };
        }
        if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
        if (cmd === "list_driver_templates") return [];
        if (cmd === "media_toolchain_status") {
          return { ffmpeg_ready: true, yt_dlp_ready: true, ffmpeg_version: "7.0", yt_dlp_version: "2026.12" };
        }
        if (cmd === "ingest_list_auth_sites") return [];
        if (cmd === "unified_sync_discover") {
          return {
            tailscale_available: true,
            tailscale_logged_in: true,
            tailscale_running: true,
            tailscale_state: "running",
            self_hostname: "purecloud-desktop",
            self_ip: "100.74.84.104",
            tailnet_name: "demo@example.com",
            auth_url: "",
            mode: "tailscale",
            connected_peer: null,
            same_account_peers: [],
            computer_configured: false,
            computer_host: "",
            last_error: "",
          };
        }
        if (cmd === "fs_load_recent_activity_store") return [];
        if (cmd === "fs_save_recent_activity_store") return [];
        if (cmd === "fs_sync_cloud_recent_activity") {
          return { items: [], synced_drives: [], drive_counts: {}, drive_notes: {}, synced_at_ms: Date.now() };
        }
        if (cmd === "library_offline") return null;
        if (cmd === "fs_get_video_cover_url") return "";
        if (cmd === "fs_get_video_fast_start") {
          return {
            stream_url: "",
            mime: "video/mp4",
            can_direct_play: true,
            prefer_hls: false,
            duration_hint_sec: 2740,
            need_resolve_sources: false,
            drive_kind: "quark",
          };
        }
        if (cmd === "fs_get_video_play_sources") {
          return {
            sources: [
              { id: "1080p", label: "1080P 原画", url: "", kind: "mp4", width: 1920, height: 1080, fps: 60, bitrate: 8500000, size_bytes: 1450000000, is_default: true },
              { id: "720p", label: "720P 高清", url: "", kind: "mp4", width: 1280, height: 720, fps: 30, bitrate: 3200000, size_bytes: 620000000, is_default: false }
            ],
            subtitles: [],
            duration_sec: 2740,
            quark_svip_unlocked: true,
          };
        }
        if (cmd === "fs_list_video_subtitles") return [];
        if (cmd === "update_ui_preferences") {
          return {
            engine_state: "running",
            engine_port: 5244,
            engine_version: "v4.0.0",
            engine_message: "",
            local_lan_ip: "192.168.1.10",
            admin_authenticated: true,
            mounted_storages_count: state.drives.length,
            proxy: {
              mode: "auto",
              effective_proxy: null,
              no_proxy: "",
              source_label: "直连",
              system_proxy: { enabled: false, raw_server: "", normalized_url: null },
            },
            google_drive: {
              reachable: true,
              pill_text: "Google 已连通",
              latency_ms: 42,
              detail: "",
              checked_at: "",
            },
            standby_drives: [],
            ink_color: payload?.inkColor || "#09090B",
            close_to_tray: true,
            keep_alive_background: true,
            last_error: null,
            preferences: payload?.preferences || {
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
          };
        }
        if (cmd === "plugin:window|is_fullscreen") return false;
        if (cmd === "plugin:window|set_fullscreen") return;
        return null;
      }
    };
  </script>
  <script type="module" src="/@pc-bug-027-entry.js"></script>
</body>
</html>`;
        const transformed = await server.transformIndexHtml("/__pc_bug_027__.html", rawHtml);
        res.statusCode = 200;
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(transformed);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-027-entry.js") return "\0pc-bug-027-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-027-entry.js") return null;
      return `
import React, { Suspense, lazy, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { applyInkColor, applyThemeMode } from "/src/utils/theme";
import { openSettingsModal } from "/src/utils/uiOverlayStore";
import { SettingsModal } from "/src/components/Settings/SettingsModal";
import LibraryPage from "/src/library/LibraryPage";
import { addFiles, useLibrary } from "/src/library/store";

const ViewVideoPlayer = lazy(() => import("/src/library/ViewVideoPlayer"));
const VideoPlayerView = lazy(() => import("/src/components/Preview/VideoPlayerView"));

applyThemeMode("light");
applyInkColor("#09090B");

const BASE_STATUS = {
  engine_state: "running",
  engine_port: 5244,
  engine_version: "v4.0.0",
  engine_message: "",
  local_lan_ip: "192.168.1.10",
  admin_authenticated: true,
  mounted_storages_count: 5,
  proxy: {
    mode: "auto",
    effective_proxy: null,
    no_proxy: "",
    source_label: "直连",
    system_proxy: { enabled: false, raw_server: "", normalized_url: null },
  },
  google_drive: {
    reachable: true,
    pill_text: "Google 已连通",
    latency_ms: 42,
    detail: "",
    checked_at: "",
  },
  standby_drives: [],
  ink_color: "#09090B",
  close_to_tray: true,
  keep_alive_background: true,
  last_error: null,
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
};

const READ_SAMPLES = [
  { name: "三体全集.epub", full_path: "/aliyun/小说/三体全集.epub", size: 4200000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "document", drive_kind: "aliyun", stream_url: "" },
  { name: "深入理解计算机系统 第三版.pdf", full_path: "/quark/技术/深入理解计算机系统 第三版.pdf", size: 38200000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "document", drive_kind: "quark", stream_url: "" },
  { name: "诡秘之主.txt", full_path: "/baidu/书库/诡秘之主.txt", size: 12400000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "document", drive_kind: "baidu", stream_url: "" },
  { name: "星际穿越 中英双语字幕.srt", full_path: "/123/字幕/星际穿越 中英双语字幕.srt", size: 96000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "document", drive_kind: "pan123", stream_url: "" },
];

const VIEW_SAMPLES = [
  { name: "沙丘2 4K重制版.mp4", full_path: "/quark/电影/沙丘2 4K重制版.mp4", size: 4800000000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "video", drive_kind: "quark", stream_url: "" },
  { name: "第01集 科学边界.mp4", full_path: "/aliyun/剧集/三体电视剧/第01集 科学边界.mp4", size: 1400000000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "video", drive_kind: "aliyun", stream_url: "" },
  { name: "第02集 台球.mp4", full_path: "/aliyun/剧集/三体电视剧/第02集 台球.mp4", size: 1450000000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "video", drive_kind: "aliyun", stream_url: "" },
  { name: "第03集 射手和农场主.mp4", full_path: "/aliyun/剧集/三体电视剧/第03集 射手和农场主.mp4", size: 1420000000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "video", drive_kind: "aliyun", stream_url: "" },
  { name: "进击的巨人 终章.cbz", full_path: "/baidu/漫画/进击的巨人 终章.cbz", size: 185000000, is_dir: false, modified: "2026-12-17", created: "", sign: "", thumb: "", category: "archive", drive_kind: "baidu", stream_url: "" },
];

function HarnessApp() {
  const [scene, setScene] = useState("settings");
  const [shelf, setShelf] = useState("Read");
  const [drives, setDrives] = useState(() => window.__PC027__.state.drives);
  const [inkColor, setInkColor] = useState("#09090B");
  const [status, setStatus] = useState(BASE_STATUS);
  const [activeEp, setActiveEp] = useState(VIEW_SAMPLES[1]);
  const lib = useLibrary();

  useEffect(() => {
    window.__PC027_API__ = {
      setTheme(mode) {
        applyThemeMode(mode);
      },
      setScene(nextScene, opts = {}) {
        if (opts.shelf) setShelf(opts.shelf);
        if (opts.section) openSettingsModal(opts.section, "aliyun");
        setScene(nextScene);
      },
      async seedLibrary() {
        await addFiles([...READ_SAMPLES, ...VIEW_SAMPLES]);
        return true;
      },
      getLibraryCount() {
        return lib.size;
      },
      getDrives() {
        return drives;
      },
    };
  }, [drives, lib]);

  useEffect(() => {
    openSettingsModal("drives", "aliyun");
  }, []);

  if (scene === "settings") {
    return React.createElement(SettingsModal, {
      open: true,
      status,
      drives,
      inkColor,
      onInkColorChange: (hex) => {
        setInkColor(hex);
        applyInkColor(hex);
      },
      onDrivesChanged: (next) => {
        window.__PC027__.state.drives = next;
        setDrives(next);
      },
      onDriveRenamed: (oldPath, newPath) => {
        window.__PC027__.state.renamedEvents.push({ oldPath, newPath });
      },
      onReorderDrives: () => {},
      onRefreshProbe: async () => {},
      onStatusUpdated: setStatus,
      onToast: (msg) => window.__PC027__.state.toasts.push(msg),
    });
  }

  if (scene === "library") {
    return React.createElement(
      "div",
      { className: "cg-canvas-bg min-h-screen p-5" },
      React.createElement(LibraryPage, {
        drives,
        shelf,
        query: "",
        open: () => {},
        toast: (msg) => window.__PC027__.state.toasts.push(msg),
      })
    );
  }

  if (scene === "view-player") {
    return React.createElement(
      Suspense,
      { fallback: null },
      React.createElement(ViewVideoPlayer, {
        entry: activeEp,
        episodes: [VIEW_SAMPLES[1], VIEW_SAMPLES[2], VIEW_SAMPLES[3]],
        onSelectEpisode: (ep) => setActiveEp(ep),
        onClose: () => {},
        onToast: (msg) => window.__PC027__.state.toasts.push(msg),
      })
    );
  }

  return React.createElement(
    "div",
    { className: "fixed inset-0 bg-black flex flex-col" },
    React.createElement(
      Suspense,
      { fallback: null },
      React.createElement(VideoPlayerView, {
        entry: VIEW_SAMPLES[0],
        hasPrev: false,
        hasNext: true,
        onPrev: () => {},
        onNext: () => {},
        onClose: () => {},
        onToast: (msg) => window.__PC027__.state.toasts.push(msg),
      })
    )
  );
}

createRoot(document.getElementById("root")).render(React.createElement(HarnessApp));
`;
    },
  };
}

describe("PC-BUG-027 PureCloud 8 项综合优化全链路回归测试", () => {
  let server;
  let browser;
  let cdp;
  let userDataDir;
  let viteCacheDir;
  let port;

  before(async () => {
    port = await findFreePort();
    const debugPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-027-edge-"));
    viteCacheDir = path.join(userDataDir, "vite-cache");
    server = await createServer({
      root: REPO_DIR,
      configFile: false,
      cacheDir: viteCacheDir,
      plugins: [react(), tailwindcss(), buildHarnessPlugin()],
      server: { host: "127.0.0.1", port, strictPort: true, watch: null },
      logLevel: "silent",
    });
    await server.listen();

    const exe = findBrowserExecutable();
    browser = spawn(
      exe,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-extensions",
        "--disable-background-networking",
        `--remote-debugging-port=${debugPort}`,
        `--user-data-dir=${userDataDir}`,
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    let wsUrl = "";
    for (let i = 0; i < 60; i += 1) {
      try {
        const list = await fetch(`http://127.0.0.1:${debugPort}/json/list`).then((r) => r.json());
        const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
        if (page) {
          wsUrl = page.webSocketDebuggerUrl;
          break;
        }
      } catch {
        // wait
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.ok(wsUrl, "未能连接到 Headless Edge CDP");
    cdp = await createCdpClient(wsUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
  });

  after(async () => {
    try {
      cdp?.close();
    } catch {}
    try {
      browser?.kill("SIGKILL");
    } catch {}
    try {
      await server?.close();
    } catch {}
    try {
      fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
  });

  test("1. 跨层契约与纯逻辑核验：书名初始封面、AI与PureNote安全删除、Android防黑闪、改名与播放器分流", () => {
    // ① 书名初始封面纯函数
    const titleCover = loadTs("library/titleCover");
    assert.equal(titleCover.extractCoverTitle("三体全集.epub"), "三体全集");
    assert.equal(titleCover.extractCoverTitle("深入理解计算机系统.PDF"), "深入理解计算机系统");
    assert.equal(titleCover.extractCoverTitle("第01集.mp4"), "第01集");
    assert.equal(titleCover.extractCoverTitle("   "), "未命名");
    assert.equal(titleCover.resolveCoverFormatBadge("a.pdf", "pdf"), "PDF");
    assert.equal(titleCover.resolveCoverFormatBadge("a.epub", "novel"), "EPUB");
    assert.equal(titleCover.resolveCoverFormatBadge("a.srt", "novel"), "字幕");
    assert.equal(titleCover.resolveCoverFormatBadge("三体", "series"), "剧集");
    const m1 = titleCover.resolveTitleCoverMeta("三体全集.epub", "novel", false);
    const m2 = titleCover.resolveTitleCoverMeta("三体全集.epub", "novel", false);
    const mLong = titleCover.resolveTitleCoverMeta("这是一本名字特别特别长的计算机科学原理与工程实践导论.pdf", "pdf", false);
    assert.equal(m1.palette.id, m2.palette.id, "相同书名初始封面配色应保持确定性");
    assert.ok(mLong.fontSizePx < m1.fontSizePx, "较长书名应自动下调字号以防截断过多");

    // ② 安全删除 Read AI 助手
    for (const removed of [
      "src/library/read/Assistant.tsx",
      "src/library/read/ModelPicker.tsx",
      "src/library/read/answers.ts",
      "src/library/read/Choice.tsx",
      "src/library/LibrarySettings.tsx",
      "src-tauri/src/library_ai.rs",
    ]) {
      assert.equal(fs.existsSync(path.join(REPO_DIR, removed)), false, `${removed} 必须已彻底删除`);
    }
    const libRs = readRepoFile("src-tauri/src/lib.rs");
    assert.doesNotMatch(libRs, /mod\s+library_ai|library_answer|library_models/);
    const configProdRs = readRepoFile("src-tauri/src/config.rs").split("#[cfg(test)]")[0];
    assert.doesNotMatch(configProdRs, /"pc\.reader\.model"/);
    const subtitleTsx = readRepoFile("src/library/read/SubtitleArticle.tsx");
    assert.doesNotMatch(subtitleTsx, /askReader/);
    assert.match(subtitleTsx, /save_subtitle_notes/);

    // ③ Android 启动防黑闪
    const indexHtml = readRepoFile("index.html");
    assert.match(indexHtml, /cg_theme_mode/);
    assert.match(indexHtml, /#EBECEE/);
    assert.match(indexHtml, /#121214/);
    const mainActivityKt = readRepoFile("src-tauri/gen/android/app/src/main/java/com/cloudglass/app/MainActivity.kt");
    assert.match(mainActivityKt, /cg_theme_boot/);
    assert.match(mainActivityKt, /notifyFirstPaintReady/);
    assert.match(mainActivityKt, /postVisualStateCallback/);
    assert.match(mainActivityKt, /bootVeilView/);
    assert.match(mainActivityKt, /activeResModes/);
    assert.doesNotMatch(mainActivityKt, /handleBridgeWakeupIntent/);
    assert.match(readRepoFile("src-tauri/gen/android/app/src/main/res/values/themes.xml"), /forceDarkAllowed[^>]*>false/);
    assert.match(readRepoFile("src-tauri/gen/android/app/src/main/res/values-night/themes.xml"), /#121214/);
    assert.match(readRepoFile("src-tauri/gen/android/app/src/main/res/values-v31/themes.xml"), /windowSplashScreenBackground/);
    assert.match(readRepoFile("src-tauri/gen/android/app/src/main/res/values-night-v31/themes.xml"), /#121214/);

    // ⑤ 直接修改网盘名称与 ID
    const cloudTypes = loadTs("types/cloud");
    const multiMount = loadTs("utils/multiMount", {
      "../types/cloud": cloudTypes,
    });
    const renamedDrive = {
      id: 1,
      mount_path: "/xxx",
      driver: "AliyundriveOpen",
      kind: "aliyun",
      status: "work",
      status_message: "",
      disabled: false,
      order: 1,
      remark: "XXX",
      show_on_home: true,
    };
    assert.equal(multiMount.resolveDriveMenuLabel(renamedDrive, [renamedDrive]), "XXX");
    assert.match(libRs, /rename_drive/);
    assert.match(readRepoFile("src-tauri/src/storage.rs"), /pub async fn rename_mounted_drive/);
    assert.match(readRepoFile("src/library/store.ts"), /export function renameLibraryMountPrefix/);

    // ⑥ 安全删除 PureCloud 与 PureNote 同步
    assert.doesNotMatch(libRs, /bridge_get_status|bridge_update_config/);
    const settingsSrc = readRepoFile("src/components/Settings/SettingsModal.tsx");
    assert.doesNotMatch(settingsSrc, /bridge_get_status|bridge_update_config|PureNote/);
    const appSrc = readRepoFile("src/App.tsx");
    assert.doesNotMatch(appSrc, /bridge_get_status|bridgeMediaRoot/);
    const manifestXml = readRepoFile("src-tauri/gen/android/app/src/main/AndroidManifest.xml");
    assert.doesNotMatch(manifestXml, /android:host="bridge"/);
    assert.match(manifestXml, /android:host="oauth-done"/);
    const tsbridgeGo = readRepoFile("tsbridge/library.go");
    assert.doesNotMatch(tsbridgeGo, /strings\.HasPrefix\(path,\s*"\/v1\/"\)/);
    const companionRs = readRepoFile("src-tauri/src/companion_bridge.rs");
    assert.match(companionRs, /PureCloud 与 PureNote 的同步功能已移除/);
    assert.match(companionRs, /write_json_response\([\s\S]{0,80}\b410\b/);
    assert.match(
      companionRs,
      /UNIFIED_HELLO_ROUTE[\s\S]{0,120}UNIFIED_LIBRARY_ROUTE[\s\S]{0,120}UNIFIED_VAULT_ROUTE/
    );

    // ⑦ 外观文案简洁化
    const themeMod = loadTs("utils/theme", {
      react: {},
      "./androidBridge": { syncAndroidThemeMode() {} },
    });
    assert.deepEqual(
      themeMod.INK_PRESETS.map((p) => p.name),
      ["黑色", "蓝色", "青色", "紫色", "绿色", "橙色"]
    );
    assert.deepEqual(
      themeMod.INK_PRESETS.map((p) => p.shortName),
      ["黑色", "蓝色", "青色", "紫色", "绿色", "橙色"]
    );
    assert.doesNotMatch(settingsSrc, /冰川极光|黑曜水晶|曜石黑|冰川蓝|极光青|薰衣草|翠微绿|珊瑚琥珀/);

    // ⑧ View 播放器与网盘直开播放器严格区分
    assert.match(appSrc, /ViewVideoPlayer/);
    assert.match(appSrc, /previewEntry\?\.libraryOpen && \(previewEntry\.category === "video"/);
    assert.match(
      readRepoFile("src/components/Home/HomeWorkspace.tsx"),
      /libraryOpen:\s*inView/
    );
    const nativePlayerKt = readRepoFile("src-tauri/gen/android/app/src/main/java/com/cloudglass/app/NativeVideoPlayerOverlay.kt");
    assert.match(nativePlayerKt, /playerMode/);
    assert.match(nativePlayerKt, /PREFS_NAME\}_view/);
  });

  test("2. 真实浏览器验收：设置网盘 UI 对齐与 5 大品牌底托、直接原地改名/改 ID、简洁外观文案与零 PureNote 同步项", async () => {
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 360,
      height: 820,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${port}/__pc_bug_027__.html` });

    // 等待网盘网格与 5 个已挂载网盘渲染就绪
    for (let i = 0; i < 60; i += 1) {
      if (cdp.pageErrors.length > 0) {
        throw new Error(`页面异常: ${cdp.pageErrors.join("; ")}`);
      }
      const ready = await cdp.evalAsync(
        `document.querySelectorAll('[data-testid^="drive-brand-card-"]').length === 6 && document.querySelectorAll('[data-testid^="mounted-drive-row-"]').length === 5`
      );
      if (ready) break;
      await new Promise((r) => setTimeout(r, 120));
    }
    await new Promise((r) => setTimeout(r, 250));

    // 360px 浅色：6 张品牌卡规整 3×2、5 大网盘（含百度与 123）底托完全等宽等高、零横向溢出
    const m360 = await cdp.evalAsync(`(() => {
      const cards = [...document.querySelectorAll('[data-testid^="drive-brand-card-"]')].map((el) => {
        const r = el.getBoundingClientRect();
        const tile = el.querySelector('[data-drive-tile]');
        const tr = tile ? tile.getBoundingClientRect() : null;
        return {
          id: el.getAttribute('data-testid'),
          left: Math.round(r.left),
          top: Math.round(r.top),
          width: Math.round(r.width),
          height: Math.round(r.height),
          tileW: tr ? Math.round(tr.width) : null,
          tileH: tr ? Math.round(tr.height) : null,
        };
      });
      const rows = [...document.querySelectorAll('[data-testid^="mounted-drive-row-"]')].map((r) => {
        const rr = r.getBoundingClientRect();
        const tile = r.querySelector('[data-drive-tile]');
        const tr = tile ? tile.getBoundingClientRect() : null;
        return {
          id: r.getAttribute('data-testid'),
          height: Math.round(rr.height),
          overflowX: r.scrollWidth > r.clientWidth + 1,
          tileW: tr ? Math.round(tr.width) : 0,
          tileH: tr ? Math.round(tr.height) : 0,
        };
      });
      return {
        cards,
        rows,
        pageOverflowX: document.documentElement.scrollWidth > document.documentElement.clientWidth + 1,
      };
    })()`);

    assert.equal(m360.cards.length, 6);
    assert.equal(m360.rows.length, 5);
    assert.equal(m360.pageOverflowX, false, "360px 网盘设置页不得横向溢出");
    const cardTiles = m360.cards.filter((c) => c.tileW !== null);
    assert.equal(cardTiles.length, 5, "5 大核心网盘卡片必须均使用统一 DriveBrandTile");
    assert.ok(
      cardTiles.every((c) => c.tileW === 36 && c.tileH === 36),
      `百度/123 等全部 5 大品牌底托尺寸必须严格统一为 36x36，实测: ${JSON.stringify(cardTiles)}`
    );
    const cardWidths = m360.cards.map((c) => c.width);
    const cardHeights = m360.cards.map((c) => c.height);
    assert.ok(Math.max(...cardWidths) - Math.min(...cardWidths) <= 2, `品牌网格 6 张卡片宽度必须一致: ${JSON.stringify(m360.cards)}`);
    assert.ok(Math.max(...cardHeights) - Math.min(...cardHeights) <= 2, `品牌网格 6 张卡片高度必须一致: ${JSON.stringify(m360.cards)}`);
    assert.ok(
      m360.rows.every((r) => r.tileW === 34 && r.tileH === 34 && !r.overflowX),
      `已挂载 5 个网盘图标底托必须统一 34x34 且零溢出: ${JSON.stringify(m360.rows)}`
    );
    await cdp.screenshot("drives-360-light.png");

    // 390px 深色模式截图与无硬编码白底校验
    await cdp.evalAsync(`window.__PC027_API__.setTheme("dark")`);
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await new Promise((r) => setTimeout(r, 250));
    await cdp.screenshot("drives-390-dark.png");

    // 900px 桌面深色 + 原地直接改名/改 ID（阿里云盘 -> XXX / /xxx）
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 900,
      height: 780,
      deviceScaleFactor: 2,
      mobile: false,
    });
    await new Promise((r) => setTimeout(r, 250));
    await cdp.screenshot("drives-900-dark.png");

    await cdp.evalAsync(`window.__PC027_API__.setTheme("light")`);
    await new Promise((r) => setTimeout(r, 220));

    // 点击阿里云盘「改名」按钮并截展开编辑器态
    await cdp.evalAsync(`document.querySelector('[data-testid="rename-drive-btn-/aliyun"]').click()`);
    await new Promise((r) => setTimeout(r, 180));
    await cdp.screenshot("drives-900-light-rename.png");

    const renameResult = await cdp.evalAsync(`(async () => {
      const remarkInput = document.querySelector('[data-testid="rename-drive-remark-input"]');
      const pathInput = document.querySelector('[data-testid="rename-drive-path-input"]');
      const saveBtn = document.querySelector('[data-testid="rename-drive-save-btn"]');
      if (!remarkInput || !pathInput || !saveBtn) return { ok: false, reason: "missing inputs" };
      const setNative = (el, value) => {
        const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
        setter.call(el, value);
        el.dispatchEvent(new Event("input", { bubbles: true }));
      };
      setNative(remarkInput, "XXX");
      setNative(pathInput, "/xxx");
      await new Promise((r) => setTimeout(r, 40));
      saveBtn.click();
      await new Promise((r) => setTimeout(r, 160));
      const renameCall = window.__PC027__.invokeLog.find((c) => c.cmd === "rename_drive");
      const newRow = document.querySelector('[data-testid="mounted-drive-row-/xxx"]');
      return {
        ok: true,
        renameCall,
        newRowText: newRow ? newRow.innerText : "",
        renamedEvents: window.__PC027__.state.renamedEvents,
      };
    })()`);

    assert.equal(renameResult.ok, true);
    assert.deepEqual(renameResult.renameCall?.payload?.input, {
      id: 1,
      remark: "XXX",
      mount_path: "/xxx",
    });
    assert.match(renameResult.newRowText, /XXX/);
    assert.match(renameResult.newRowText, /\/xxx/);
    assert.deepEqual(renameResult.renamedEvents, [{ oldPath: "/aliyun", newPath: "/xxx" }]);

    // 切换到「同步」页：确认零 PureNote 同步选项，保留 PureCloud 设备同步
    await cdp.evalAsync(`window.__PC027_API__.setScene("settings", { section: "companion" })`);
    await new Promise((r) => setTimeout(r, 220));
    const syncText = await cdp.evalAsync(`document.body.innerText`);
    assert.doesNotMatch(syncText, /PureNote|自动同步根目录|连接手机端 PureNote|中枢连接码/);

    // 切换到「外观」页：确认简洁文案（浅色/深色 + 黑色/蓝色/青色/紫色/绿色/橙色）
    await cdp.evalAsync(`window.__PC027_API__.setScene("settings", { section: "appearance" })`);
    await new Promise((r) => setTimeout(r, 220));
    const appearance = await cdp.evalAsync(`(() => {
      const modeBtns = [...document.querySelectorAll('[data-testid="appearance-mode-section"] button')].map((b) => b.innerText.trim());
      const swatches = [...document.querySelectorAll('[data-testid="theme-swatch-grid"] button')].map((b) => b.innerText.trim());
      return { modeBtns, swatches, body: document.body.innerText };
    })()`);
    assert.deepEqual(appearance.modeBtns, ["浅色", "深色"]);
    assert.deepEqual(appearance.swatches, ["黑色", "蓝色", "青色", "紫色", "绿色", "橙色"]);
    assert.doesNotMatch(appearance.body, /冰川极光|黑曜水晶|曜石黑|冰川蓝|极光青|薰衣草|翠微绿|珊瑚琥珀/);
    await cdp.screenshot("appearance-900-light.png");
  });

  test("3. 真实浏览器验收：Read/View 书名初始封面、零 AI 助手入口、独立 View 播放器 vs 网盘直开播放器", async () => {
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 960,
      height: 760,
      deviceScaleFactor: 2,
      mobile: false,
    });
    await cdp.evalAsync(`window.__PC027_API__.setTheme("light")`);
    await cdp.evalAsync(`window.__PC027_API__.seedLibrary()`);
    await cdp.evalAsync(`window.__PC027_API__.setScene("library", { shelf: "Read" })`);
    await new Promise((r) => setTimeout(r, 320));

    const readCovers = await cdp.evalAsync(`(() => {
      const covers = [...document.querySelectorAll('[data-testid="title-initial-cover"]')].map((el) => ({
        title: el.getAttribute('data-cover-title'),
        badge: el.getAttribute('data-cover-badge'),
        text: el.innerText.trim(),
        w: Math.round(el.getBoundingClientRect().width),
        h: Math.round(el.getBoundingClientRect().height),
      }));
      return { covers, bodyText: document.body.innerText };
    })()`);
    assert.equal(readCovers.covers.length, 4, `Read 书架 4 项刚导入作品均应显示书名初始封面，实测: ${JSON.stringify(readCovers.covers)}`);
    assert.ok(readCovers.covers.some((c) => c.title === "三体全集" && c.badge === "EPUB"));
    assert.ok(readCovers.covers.some((c) => c.title === "深入理解计算机系统 第三版" && c.badge === "PDF"));
    assert.ok(readCovers.covers.some((c) => c.title === "诡秘之主" && c.badge === "TXT"));
    assert.ok(readCovers.covers.some((c) => c.title === "星际穿越 中英双语字幕" && c.badge === "字幕"));
    assert.doesNotMatch(readCovers.bodyText, /阅读助手|AI 助手/);
    await cdp.screenshot("library-read-covers-light.png");

    // 切到 View 影库（深色模式）：电影、剧集卡片与漫画均展示清晰书名/片名初始封面
    await cdp.evalAsync(`window.__PC027_API__.setTheme("dark")`);
    await cdp.evalAsync(`window.__PC027_API__.setScene("library", { shelf: "View" })`);
    await new Promise((r) => setTimeout(r, 320));
    const viewCovers = await cdp.evalAsync(`(() => {
      return [...document.querySelectorAll('[data-testid="title-initial-cover"]')].map((el) => ({
        title: el.getAttribute('data-cover-title'),
        badge: el.getAttribute('data-cover-badge'),
      }));
    })()`);
    assert.equal(viewCovers.length, 3, `View 影库（1 剧集 + 1 电影 + 1 漫画）均应渲染书名初始封面，实测: ${JSON.stringify(viewCovers)}`);
    assert.ok(viewCovers.some((c) => c.title === "三体电视剧" && c.badge === "剧集"));
    assert.ok(viewCovers.some((c) => c.title === "沙丘2 4K重制版" && c.badge === "视频"));
    assert.ok(viewCovers.some((c) => c.title === "进击的巨人 终章" && c.badge === "漫画"));
    await cdp.screenshot("library-view-covers-dark.png");

    // 独立 View 播放器验收
    await cdp.evalAsync(`window.__PC027_API__.setScene("view-player")`);
    for (let i = 0; i < 50; i += 1) {
      const hasVp = await cdp.evalAsync(`Boolean(document.querySelector('[data-testid="view-video-player"]'))`);
      if (hasVp) break;
      await new Promise((r) => setTimeout(r, 120));
    }
    await new Promise((r) => setTimeout(r, 250));
    const viewPlayerCheck = await cdp.evalAsync(`(() => {
      const root = document.querySelector('[data-testid="view-video-player"]');
      const mode = root?.getAttribute('data-player-mode') || "";
      const hasViewBadge = root ? root.innerText.includes("View") : false;
      const backdropBlurCount = [...document.querySelectorAll('*')].filter((el) => {
        const bf = getComputedStyle(el).backdropFilter;
        return bf && bf !== 'none';
      }).length;
      return { found: Boolean(root), mode, hasViewBadge, backdropBlurCount };
    })()`);
    assert.equal(viewPlayerCheck.found, true);
    assert.equal(viewPlayerCheck.mode, "view");
    assert.equal(viewPlayerCheck.hasViewBadge, true);
    assert.equal(viewPlayerCheck.backdropBlurCount, 0, "View 播放器严禁任何 backdrop-filter");
    // 打开右侧选集抽屉截图验证交互
    await cdp.evalAsync(`(() => {
      const btn = [...document.querySelectorAll('button')].find((b) => b.innerText.includes('选集'));
      btn?.click();
    })()`);
    await new Promise((r) => setTimeout(r, 200));
    const epDrawerVisible = await cdp.evalAsync(`document.body.innerText.includes('第02集 台球') && document.body.innerText.includes('第03集 射手和农场主')`);
    assert.equal(epDrawerVisible, true, "View 播放器点击选集应展开全部剧集列表");
    await cdp.screenshot("view-player-cinema.png");

    // 网盘直开播放器验收：与 View 播放器完全区分
    await cdp.evalAsync(`window.__PC027_API__.setScene("cloud-player")`);
    for (let i = 0; i < 150; i += 1) {
      if (cdp.pageErrors.length > 0) {
        throw new Error(`切换至网盘播放器后页面异常: ${cdp.pageErrors.join("; ")}`);
      }
      const hasCp = await cdp.evalAsync(`Boolean(document.querySelector('[data-testid="cloud-video-player"]'))`);
      if (hasCp) break;
      await new Promise((r) => setTimeout(r, 150));
    }
    await new Promise((r) => setTimeout(r, 250));
    const cloudPlayerCheck = await cdp.evalAsync(`(() => {
      const root = document.querySelector('[data-testid="cloud-video-player"]');
      const viewRoot = document.querySelector('[data-testid="view-video-player"]');
      return {
        foundCloud: Boolean(root),
        foundView: Boolean(viewRoot),
        mode: root?.getAttribute('data-player-mode') || "",
      };
    })()`);
    assert.equal(cloudPlayerCheck.foundCloud, true);
    assert.equal(cloudPlayerCheck.foundView, false);
    assert.equal(cloudPlayerCheck.mode, "cloud");
    await cdp.screenshot("cloud-player-preview.png");

    assert.equal(cdp.pageErrors.length, 0, `不得存在未捕获页面异常: ${cdp.pageErrors.join("; ")}`);
  });
});
