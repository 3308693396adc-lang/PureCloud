import assert from "node:assert/strict";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { after, before, describe, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

const { createServer } = await import(
  pathToFileURL(path.join(REPO_ROOT, "node_modules/vite/dist/node/index.js")).href
);
const { default: react } = await import(
  pathToFileURL(path.join(REPO_ROOT, "node_modules/@vitejs/plugin-react/dist/index.js")).href
);
const { default: tailwindcss } = await import(
  pathToFileURL(path.join(REPO_ROOT, "node_modules/@tailwindcss/vite/dist/index.mjs")).href
);

function findFreePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const addr = s.address();
      const freePort = typeof addr === "object" && addr ? addr.port : 0;
      s.close((err) => (err ? reject(err) : resolve(freePort)));
    });
    s.on("error", reject);
  });
}

function readRepoFile(relPath) {
  return fs.readFileSync(path.join(REPO_ROOT, relPath), "utf8");
}

function findEdgeBinary() {
  const candidates = [
    process.env.EDGE_BIN,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error("未找到系统 Edge/Chrome 浏览器可执行文件");
}

async function waitForJson(url, timeoutMs = 12000) {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    try {
      const res = await fetch(url);
      if (res.ok) return await res.json();
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 120));
  }
  throw new Error(`等待调试端口超时: ${url}`);
}

class CdpSession {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.pageErrors = [];
    this.ready = new Promise((resolve, reject) => {
      this.ws.addEventListener("open", () => resolve());
      this.ws.addEventListener("error", (err) => reject(err));
    });
    this.ws.addEventListener("message", (evt) => {
      const msg = JSON.parse(String(evt.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
        else resolve(msg.result);
        return;
      }
      if (msg.method === "Runtime.exceptionThrown") {
        const det = msg.params?.exceptionDetails;
        this.pageErrors.push(det?.exception?.description || det?.text || "Runtime exception");
      }
    });
  }

  async send(method, params = {}) {
    await this.ready;
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP 调用超时: ${method}`));
      }, 45000);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
      });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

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
          "页面脚本异常"
      );
    }
    return res.result?.value;
  }

  async screenshot(fileName) {
    const dir = process.env.PURECLOUD_CAPTURE_SCREENSHOTS;
    if (!dir) return;
    fs.mkdirSync(dir, { recursive: true });
    const res = await this.send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(path.join(dir, fileName), Buffer.from(res.data, "base64"));
  }

  close() {
    try {
      this.ws.close();
    } catch {
      // ignore
    }
  }
}

const HARNESS_HTML = `<!doctype html>
<html lang="zh-CN" data-theme="light">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>PC-BUG-028 Harness</title>
  </head>
  <body>
    <div id="root"></div>
    <script>
      window.__PC028_INVOKES__ = [];
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
        unregisterListener: () => {},
      };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC028_INVOKES__.push({ cmd, args });
          return window.__PC028_MOCK_INVOKE__ ? window.__PC028_MOCK_INVOKE__(cmd, args) : null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-028-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React, { Suspense, lazy, useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { DesktopSidebar } from "/src/components/Layout/DesktopSidebar.tsx";
import { SettingsModal } from "/src/components/Settings/SettingsModal.tsx";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal.tsx";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";
import { closeSettingsModal, openSettingsModal } from "/src/utils/uiOverlayStore.ts";

const ViewVideoPlayer = lazy(() => import("/src/library/ViewVideoPlayer.tsx"));

const DRIVES = [
  { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
  { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
  { id: 3, mount_path: "/baidu", driver: "BaiduNetdisk", kind: "baidu", status: "work", status_message: "", disabled: false, order: 3, remark: "百度网盘", show_on_home: true },
  { id: 4, mount_path: "/123pan", driver: "123Pan", kind: "pan123", status: "work", status_message: "", disabled: false, order: 4, remark: "123云盘", show_on_home: true },
  { id: 5, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 5, remark: "Google Drive", show_on_home: true },
];

const DRIVE_TABS = [
  { key: "all", label: "首页", mobileLabel: "首页", rootPath: "/" },
  ...DRIVES.map((d) => ({
    key: d.mount_path,
    label: d.remark,
    mobileLabel: d.remark,
    rootPath: d.mount_path,
    driveKind: d.kind,
  })),
];

const STATUS = {
  state: "running",
  version: "1.0.0",
  port: 5244,
  base_url: "http://127.0.0.1:5244",
  theme_mode: "light",
  ink_color: "#7C3AED",
  close_behavior: "tray",
  minimize_to_tray: true,
  google_drive: { reachable: true, latency_ms: 680, pill_text: "Google 已连接", detail: "", checked_at: "" },
  proxy: { mode: "auto", manual_proxy: "", effective_proxy: "http://127.0.0.1:7897", source_label: "系统代理" },
  standby_drives: [],
  preferences: {
    startup_behavior: "home",
    startup_custom_path: "/",
    last_browsed_path: "/",
    default_conflict_policy: "rename",
    auto_clear_completed: false,
    max_concurrent_transfers: 8,
    default_video_quality: "1080",
    default_video_dir: "",
    file_sort_by: "name",
    file_sort_order: "asc",
    show_home_recent: true,
    drive_order: [],
    hidden_drive_mounts: [],
  },
};

const SHARE_TREE = {
  root: {
    kind: "quark_share",
    title: "综合学习大合集",
    share_id: "demo_share_028",
    session_token: "stoken_028",
    current_parent_id: "root",
    items: [
      { id: "dir_big_1", name: "大合集_50GB", is_dir: true, size: 0, extra_token: "" },
      { id: "dir_big_2", name: "附赠资料_10GB", is_dir: true, size: 0, extra_token: "" },
    ],
  },
  dir_big_1: {
    kind: "quark_share",
    title: "综合学习大合集",
    share_id: "demo_share_028",
    session_token: "stoken_028",
    current_parent_id: "dir_big_1",
    items: [
      { id: "file_40g", name: "超大原盘.mkv", is_dir: false, size: 40 * 1024 * 1024 * 1024, extra_token: "" },
      { id: "file_pdf", name: "精华讲义.pdf", is_dir: false, size: 2621440, extra_token: "" },
      { id: "file_srt", name: "字幕包.zip", is_dir: false, size: 1258291, extra_token: "" },
    ],
  },
  dir_big_2: {
    kind: "quark_share",
    title: "综合学习大合集",
    share_id: "demo_share_028",
    session_token: "stoken_028",
    current_parent_id: "dir_big_2",
    items: [
      { id: "file_code", name: "配套源码.zip", is_dir: false, size: 819200, extra_token: "" },
      { id: "file_9g", name: "备用视频.mp4", is_dir: false, size: 9 * 1024 * 1024 * 1024, extra_token: "" },
    ],
  },
};

const VIEW_EPISODES = [
  { name: "三国演义 05.mp4", full_path: "/quark/三国演义/三国演义 05.mp4", is_dir: false, size: 1800000000, category: "video", drive_kind: "quark", modified: "", created: "", sign: "", thumb: "", stream_url: "" },
  { name: "三国演义 06 第一部 群雄逐鹿 连环计.mp4", full_path: "/quark/三国演义/三国演义 06.mp4", is_dir: false, size: 1950000000, category: "video", drive_kind: "quark", modified: "", created: "", sign: "", thumb: "", stream_url: "", libraryOpen: true },
  { name: "三国演义 07.mp4", full_path: "/quark/三国演义/三国演义 07.mp4", is_dir: false, size: 1850000000, category: "video", drive_kind: "quark", modified: "", created: "", sign: "", thumb: "", stream_url: "" },
];

window.__PC028_MOCK_INVOKE__ = async (cmd, args) => {
  if (cmd === "plugin:window|is_maximized") return false;
  if (cmd === "plugin:window|start_dragging") return null;
  if (cmd === "plugin:window|toggle_maximize") return null;
  if (cmd === "plugin:window|set_fullscreen") return null;
  if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
  if (cmd === "list_drives") return DRIVES;
  if (cmd === "get_engine_status") return STATUS;
  if (cmd === "video_get_auth_status") {
    return { configured: true, cookie_count: 14, authorized_sites: ["YouTube", "抖音", "小红书", "X (Twitter)", "Telegram"], storage_path: "" };
  }
  if (cmd === "baidu_get_auth_status") {
    return { configured: true, nickname: "百度网盘用户", updated_at: "" };
  }
  if (cmd === "video_get_toolchain_status") {
    return { platform: "windows", ytdlp_ready: true, ffmpeg_ready: true, ytdlp_path: "", ffmpeg_path: "" };
  }
  if (cmd === "update_user_preferences") {
    STATUS.preferences = { ...STATUS.preferences, ...(args?.preferences || {}) };
    return STATUS;
  }
  if (cmd === "video_get_play_sources" || cmd === "video_fast_start_source") {
    return {
      sources: [
        { id: "raw", label: "原画母片", sub_label: "1.95 GB", url: "", is_hls: false, is_raw_source: true, container_ext: "mp4" },
        { id: "4k", label: "4K 超清", sub_label: "3840x2160", url: "", is_hls: true, is_raw_source: false, container_ext: "m3u8" },
        { id: "1080", label: "超清", sub_label: "1080P", url: "", is_hls: true, is_raw_source: false, container_ext: "m3u8" },
        { id: "720", label: "高清", sub_label: "720P", url: "", is_hls: true, is_raw_source: false, container_ext: "m3u8" },
      ],
      default_source_id: "raw",
    };
  }
  if (cmd === "ingest_classify_input") {
    return { kind: "quark_share", clean_url: "https://pan.quark.cn/s/demo028", passcode: "", share_id: "demo_share_028", folder_id_hint: null, is_overseas: false };
  }
  if (cmd === "share_resolve_dir") {
    const pid = args?.parentId || "root";
    return SHARE_TREE[pid] || SHARE_TREE.root;
  }
  if (cmd === "share_save_items") {
    return { mode: "native_instant", message: "已保存", saved_count: (args?.selectedNodes || []).length };
  }
  if (cmd === "fs_list_dir") return { items: [], total: 0 };
  if (cmd === "library_sync_status") return { paired: false, enabled: false };
  if (cmd === "embedded_tailscale_status") return { running: false, connected: false };
  if (cmd === "device_bridge_get_config") return { enabled: false, devices: [] };
  return null;
};

function App() {
  const [scene, setScene] = useState("sidebar");
  const [settingsTab, setSettingsTab] = useState("transfer");
  const [status, setStatus] = useState(STATUS);

  window.__PC028_API__ = {
    setScene: (next, tab = "transfer") => {
      if (next === "settings") {
        openSettingsModal(tab);
      } else {
        closeSettingsModal();
      }
      setScene(next);
    },
    setSettingsTab,
    setTheme: (mode, ink) => {
      applyThemeMode(mode);
      if (ink) applyInkColor(ink);
    },
  };

  if (scene === "sidebar") {
    return React.createElement(
      "div",
      { className: "flex h-screen w-screen bg-[var(--cg-canvas-bg)]" },
      React.createElement(DesktopSidebar, {
        visibleDriveTabs: DRIVE_TABS,
        activeTab: "/gdrive",
        drives: DRIVES,
        engineStatus: status,
        probingVpn: false,
        gdriveOk: true,
        hasConfiguredGdrive: true,
        stagingCount: 3,
        onSelectDriveTab: () => {},
        onPrefetchDir: () => {},
        onOpenSettings: () => {},
        onOpenDriveSettings: () => {},
        onToggleBasket: () => {},
        onRefreshProbe: () => {},
      }),
      React.createElement("main", { className: "flex-1 p-6" })
    );
  }

  if (scene === "view-player") {
    return React.createElement(
      Suspense,
      { fallback: null },
      React.createElement(ViewVideoPlayer, {
        entry: VIEW_EPISODES[1],
        episodes: VIEW_EPISODES,
        onSelectEpisode: () => {},
        onClose: () => {},
        onToast: () => {},
      })
    );
  }

  if (scene === "settings") {
    return React.createElement(SettingsModal, {
      open: true,
      status,
      drives: DRIVES,
      inkColor: "#7C3AED",
      onInkColorChange: () => {},
      onStatusUpdated: (next) => setStatus(next),
      onDrivesChanged: () => {},
      onClose: () => {},
      onToast: () => {},
    });
  }

  if (scene === "ingest") {
    return React.createElement(LinkIngestModal, {
      open: true,
      currentPath: "/quark",
      drives: DRIVES,
      preferences: status.preferences,
      onClose: () => {},
      onDirectoryMutated: () => {},
      onOpenTransferBasket: () => {},
      onToast: () => {},
    });
  }

  return null;
}

applyThemeMode("light");
applyInkColor("#7C3AED");
createRoot(document.getElementById("root")).render(React.createElement(App));
`;

describe("PC-BUG-028 View 播放器融合与窗口拖动、侧栏主题图标、自定义下拉菜单、视频站点与网盘精准选文件回归测试", () => {
  let server;
  let port;
  let edgeProc;
  let cdp;
  let tmpDir;

  before(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-028-edge-"));
    port = await findFreePort();
    const debugPort = await findFreePort();
    server = await createServer({
      root: REPO_ROOT,
      configFile: false,
      cacheDir: path.join(tmpDir, "vite-cache"),
      logLevel: "silent",
      server: { port, host: "127.0.0.1", strictPort: true, watch: null },
      plugins: [
        react(),
        tailwindcss(),
        {
          name: "pc-bug-028-harness",
          resolveId(id) {
            if (id === "/@pc-bug-028-entry.js") return "\0pc-bug-028-entry.js";
            return null;
          },
          load(id) {
            if (id === "\0pc-bug-028-entry.js") return HARNESS_ENTRY_JS;
            return null;
          },
          configureServer(srv) {
            srv.middlewares.use((req, res, next) => {
              if (req.url === "/__pc_bug_028__.html") {
                srv
                  .transformIndexHtml(req.url, HARNESS_HTML)
                  .then((html) => {
                    res.setHeader("Content-Type", "text/html; charset=utf-8");
                    res.end(html);
                  })
                  .catch(next);
                return;
              }
              next();
            });
          },
        },
      ],
    });
    await server.listen();

    const edgeBin = findEdgeBinary();
    edgeProc = spawn(
      edgeBin,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        `--remote-debugging-port=${debugPort}`,
        `--user-data-dir=${path.join(tmpDir, "profile")}`,
        "about:blank",
      ],
      { stdio: "ignore" }
    );
    const targets = await waitForJson(`http://127.0.0.1:${debugPort}/json/list`);
    const pageTarget = targets.find((t) => t.type === "page") || targets[0];
    cdp = new CdpSession(pageTarget.webSocketDebuggerUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
  });

  after(async () => {
    cdp?.close();
    if (edgeProc) {
      try {
        edgeProc.kill();
      } catch {
        // ignore
      }
    }
    if (server) await server.close();
    if (tmpDir) {
      try {
        fs.rmSync(tmpDir, { recursive: true, force: true });
      } catch {
        // ignore
      }
    }
  });

  test("1. 跨层契约核验：View 窗口拖拽与液态主题、侧栏图标与零谷歌卡、零裸原生下拉、8 大视频站点与网盘选文件", () => {
    const viewPlayerSrc = readRepoFile("src/library/ViewVideoPlayer.tsx");
    assert.match(viewPlayerSrc, /startDesktopWindowDragIfBlank/);
    assert.match(viewPlayerSrc, /toggleDesktopWindowMaximizeIfBlank/);
    assert.match(viewPlayerSrc, /DesktopWindowControls[^>]*ignoreModalSuppression/);
    assert.match(viewPlayerSrc, /bg-\[var\(--cg-surface-card-solid\)\]/);
    assert.doesNotMatch(viewPlayerSrc, /bg-\[#14161D\]|bg-\[#12141B\]/);

    const cloudPlayerSrc = readRepoFile("src/components/Preview/VideoPlayerView.tsx");
    assert.match(cloudPlayerSrc, /startDesktopWindowDragIfBlank/);

    const sidebarSrc = readRepoFile("src/components/Layout/DesktopSidebar.tsx");
    assert.doesNotMatch(sidebarSrc, /Google 已连接/);
    assert.match(sidebarSrc, /ShoppingBasket className="cg-accent-text/);
    assert.match(sidebarSrc, /Settings2 className="cg-accent-text/);
    const drawerSrc = readRepoFile("src/components/Layout/RightNavDrawer.tsx");
    assert.match(drawerSrc, /kind="all"[\s\S]{0,80}className="cg-accent-text"/);

    // 除 Primitives.tsx 内部的不可交互镜像 <select> 外，全前端严禁残留裸原生 <select>
    const srcRoot = path.join(REPO_ROOT, "src");
    const rawSelectFiles = [];
    const walk = (dir) => {
      for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, ent.name);
        if (ent.isDirectory()) walk(full);
        else if (ent.name.endsWith(".tsx")) {
          const text = fs.readFileSync(full, "utf8");
          if (/<select\b/.test(text)) {
            rawSelectFiles.push(path.relative(REPO_ROOT, full).replace(/\\/g, "/"));
          }
        }
      }
    };
    walk(srcRoot);
    assert.deepEqual(rawSelectFiles, ["src/components/ui/Primitives.tsx"]);

    const primitivesSrc = readRepoFile("src/components/ui/Primitives.tsx");
    assert.match(primitivesSrc, /createPortal/);
    assert.match(primitivesSrc, /data-cg-select-menu="true"/);

    const authSrc = readRepoFile("src/components/Ingest/IngestAuthControls.tsx");
    for (const key of ["youtube", "douyin", "xiaohongshu", "bilibili", "x", "telegram", "tiktok", "pornhub"]) {
      assert.match(authSrc, new RegExp(`key:\\s*"${key}"`));
    }
    assert.match(authSrc, /夸克、阿里云盘、Google Drive 直接复用已挂载账号/);

    const libRs = readRepoFile("src-tauri/src/lib.rs");
    assert.match(libRs, /"xiaohongshu"\s*\|\s*"xhs"/);
    assert.match(libRs, /"x"\s*\|\s*"twitter"/);
    assert.match(libRs, /"telegram"\s*\|\s*"tg"/);

    const proxyRs = readRepoFile("src-tauri/src/proxy.rs");
    assert.match(proxyRs, /"t\.me"/);
    assert.match(proxyRs, /"telegram\.org"/);

    const mainActivityKt = readRepoFile(
      "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/MainActivity.kt"
    );
    assert.match(mainActivityKt, /"xiaohongshu"\s*->/);
    assert.match(mainActivityKt, /"x"\s*->/);
    assert.match(mainActivityKt, /"telegram"\s*->/);

    const ingestSrc = readRepoFile("src/components/Ingest/LinkIngestModal.tsx");
    assert.match(ingestSrc, /selectedNodesMap/);
    assert.match(ingestSrc, /data-testid="share-selection-summary"/);
  });

  test("2. 真实浏览器验收（紫色主题）：侧栏主题图标与零谷歌卡、View 播放器液态融合与窗口拖拽、统一主题下拉菜单", async () => {
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 820,
      deviceScaleFactor: 2,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${port}/__pc_bug_028__.html` });

    for (let i = 0; i < 60; i += 1) {
      if (cdp.pageErrors.length > 0) throw new Error(`页面异常: ${cdp.pageErrors.join("; ")}`);
      const ready = await cdp.evalAsync(`Boolean(window.__PC028_API__) && document.querySelectorAll("aside button").length >= 8`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 120));
    }
    await new Promise((r) => setTimeout(r, 220));

    // A. 侧栏检查：无 Google 已连接、首页/中转栏/设置图标颜色 === View/Read 图标颜色（紫色主题色）
    const sidebarRes = await cdp.evalAsync(`
      (() => {
        const hasGoogleCard = document.body.innerText.includes("Google 已连接");
        const colorOf = (label) => {
          const btn = Array.from(document.querySelectorAll("aside button")).find(
            (b) => b.textContent && b.textContent.trim().startsWith(label)
          );
          const svg = btn?.querySelector("svg");
          return svg ? getComputedStyle(svg).color : "";
        };
        return {
          hasGoogleCard,
          viewColor: colorOf("View"),
          readColor: colorOf("Read"),
          homeColor: colorOf("首页"),
          basketColor: colorOf("中转栏"),
          settingsColor: colorOf("设置"),
        };
      })()
    `);
    await cdp.screenshot("sidebar-purple-light.png");

    assert.equal(sidebarRes.hasGoogleCard, false, "侧边栏底部不得再显示 Google 已连接卡片");
    assert.ok(sidebarRes.viewColor.length > 0, "View 图标应具备主题计算颜色");
    assert.equal(sidebarRes.homeColor, sidebarRes.viewColor, "首页图标颜色应与 View 一致跟随主题色");
    assert.equal(sidebarRes.basketColor, sidebarRes.viewColor, "中转栏图标颜色应与 View 一致跟随主题色");
    assert.equal(sidebarRes.settingsColor, sidebarRes.viewColor, "设置图标颜色应与 View 一致跟随主题色");

    // B. View 播放器检查：浅色紫色主题下液态融合 + 窗口控制三键 + 顶栏拖拽 + 底栏与右侧抽屉不重叠
    await cdp.evalAsync(`
      (async () => {
        window.__PC028_INVOKES__.length = 0;
        window.__PC028_API__.setScene("view-player");
        for (let i = 0; i < 40; i++) {
          if (document.querySelector('[data-testid="view-tune-btn"]')) break;
          await new Promise((r) => setTimeout(r, 80));
        }
        document.querySelector('[data-testid="view-tune-btn"]')?.click();
        await new Promise((r) => setTimeout(r, 250));
      })()
    `);
    const viewLight = await cdp.evalAsync(`
      (() => {
        const header = document.querySelector('[data-testid="view-player-header"]');
        const winControls = header?.querySelector('[data-window-controls="inline"]');
        const drawer = document.querySelector('[data-testid="view-drawer-tune"]');
        const dock = document.querySelector('[data-testid="view-floating-dock"]');
        // 触发顶栏空白处拖拽
        header?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0, detail: 1 }));
        const dragCalled = window.__PC028_INVOKES__.some((x) => x.cmd === "plugin:window|start_dragging");
        const headerRect = header?.getBoundingClientRect();
        const drawerRect = drawer?.getBoundingClientRect();
        const dockRect = dock?.getBoundingClientRect();
        return {
          hasWindowControls: Boolean(winControls),
          dragCalled,
          drawerBg: drawer ? getComputedStyle(drawer).backgroundColor : "",
          drawerBelowHeader: Boolean(headerRect && drawerRect && drawerRect.top >= headerRect.bottom - 2),
          dockClearsDrawer: Boolean(dockRect && drawerRect && dockRect.right <= drawerRect.left + 2),
        };
      })()
    `);
    await cdp.screenshot("view-player-purple-light.png");

    assert.equal(viewLight.hasWindowControls, true, "View 播放器顶栏必须内置桌面窗口控制三键");
    assert.equal(viewLight.dragCalled, true, "拖动 View 播放器顶栏空白处必须调用原生窗口拖拽");
    assert.notEqual(viewLight.drawerBg, "rgb(20, 22, 29)", "浅色主题下 View 抽屉不得再硬编码死黑背景");
    assert.equal(viewLight.drawerBelowHeader, true, "View 右侧抽屉应位于顶栏下方，绝不遮挡窗口控制按钮");
    assert.equal(viewLight.dockClearsDrawer, true, "View 底部控制岛在抽屉打开时应智能避让不重叠");

    // 切深色紫色再拍一张供目视复查
    await cdp.evalAsync(`window.__PC028_API__.setTheme("dark", "#7C3AED")`);
    await new Promise((r) => setTimeout(r, 150));
    await cdp.screenshot("view-player-purple-dark.png");

    // C. 设置页：8 大视频站点账号 + 网盘分享复用说明 + 统一液态主题自定义下拉菜单
    await cdp.evalAsync(`
      (async () => {
        window.__PC028_API__.setTheme("light", "#7C3AED");
        window.__PC028_API__.setSettingsTab("transfer");
        window.__PC028_API__.setScene("settings", "transfer");
        for (let i = 0; i < 40; i++) {
          if (document.querySelector('[data-testid="toggle-video-auth-panel"]')) break;
          await new Promise((r) => setTimeout(r, 60));
        }
        // 展开视频站点账号
        document.querySelector('[data-testid="toggle-video-auth-panel"]')?.click();
        // 展开更多高级设置
        const advBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "更多高级设置"
        );
        advBtn?.click();
        await new Promise((r) => setTimeout(r, 200));
      })()
    `);
    if (cdp.pageErrors.length > 0) {
      throw new Error(`页面异常(Settings): ${cdp.pageErrors.join(" | ")}`);
    }

    const settingsRes = await cdp.evalAsync(`
      (async () => {
        const bodyText = document.body.innerText;
        const siteLabels = ["YouTube", "抖音", "小红书", "B站", "X", "Telegram", "TikTok", "Pornhub"].filter(
          (label) => Array.from(document.querySelectorAll("button")).some((b) => b.textContent?.trim() === label)
        );
        // 打开「视频默认画质」自定义主题下拉框
        const qualityTrigger = document.querySelector('[aria-label="默认视频画质"][data-cg-select-trigger="true"]');
        qualityTrigger?.scrollIntoView({ block: "center" });
        await new Promise((r) => setTimeout(r, 100));
        qualityTrigger?.click();
        await new Promise((r) => setTimeout(r, 120));
        const menu = document.querySelector('[data-cg-select-menu="true"]');
        const menuCs = menu ? getComputedStyle(menu) : null;
        const menuOpts = menu
          ? Array.from(menu.querySelectorAll('[role="option"]')).map((o) => o.textContent?.trim())
          : [];
        return {
          siteLabels,
          hasReuseHint: bodyText.includes("夸克、阿里云盘、Google Drive 直接复用已挂载账号"),
          menuOpen: Boolean(menu),
          menuBorderRadius: menuCs ? menuCs.borderRadius : "",
          menuBg: menuCs ? menuCs.backgroundColor : "",
          menuOpts,
        };
      })()
    `);
    await cdp.screenshot("settings-select-purple-light.png");

    assert.deepEqual(
      settingsRes.siteLabels,
      ["YouTube", "抖音", "小红书", "B站", "X", "Telegram", "TikTok", "Pornhub"],
      "视频站点账号必须完整包含小红书、Telegram、X 等全部 8 大主流站点"
    );
    assert.equal(settingsRes.hasReuseHint, true, "网盘授权栏应清晰说明已挂载网盘自动复用");
    assert.equal(settingsRes.menuOpen, true, "点击 CgSelect 触发器必须弹出统一主题的 Portal 浮层菜单");
    assert.ok(parseFloat(settingsRes.menuBorderRadius) >= 12, "自定义下拉菜单应具备圆角微晶造型");
    assert.deepEqual(settingsRes.menuOpts, ["最高画质", "1080P", "720P", "480P"]);

    // 选 720P 后验证选中与关闭，再展开分组下拉「视频默认保存目录」截图验证
    const afterPick = await cdp.evalAsync(`
      (async () => {
        document.querySelector('[data-cg-select-option="720"]')?.click();
        await new Promise((r) => setTimeout(r, 120));
        const closedAfterPick = !document.querySelector('[data-cg-select-menu="true"]');
        const qualityTriggerText = document.querySelector('[aria-label="默认视频画质"][data-cg-select-trigger="true"]')?.textContent?.trim();

        const dirTrigger = document.querySelector('[aria-label="视频默认保存目录"][data-cg-select-trigger="true"]');
        dirTrigger?.scrollIntoView({ block: "center" });
        await new Promise((r) => setTimeout(r, 80));
        dirTrigger?.click();
        await new Promise((r) => setTimeout(r, 120));
        const dirMenuText = document.querySelector('[data-cg-select-menu="true"]')?.innerText || "";
        return { closedAfterPick, qualityTriggerText, dirMenuText };
      })()
    `);
    await cdp.screenshot("settings-select-group-purple-light.png");

    assert.equal(afterPick.closedAfterPick, true, "选中下拉选项后应立即关闭菜单");
    assert.equal(afterPick.qualityTriggerText, "720P", "选中后触发器文案应更新为 720P");
    assert.ok(afterPick.dirMenuText.includes("已挂载网盘"), "分组下拉菜单应优雅展示 optgroup 分组标题");

    // 切深色主题验证深色下拉菜单
    await cdp.evalAsync(`window.__PC028_API__.setTheme("dark", "#7C3AED")`);
    await new Promise((r) => setTimeout(r, 150));
    await cdp.screenshot("settings-select-purple-dark.png");
  });

  test("3. 真实浏览器验收：网盘分享链接进入大文件夹精准单选小文件，并跨子目录累积保存", async () => {
    await cdp.evalAsync(`
      (async () => {
        window.__PC028_API__.setTheme("light", "#7C3AED");
        window.__PC028_INVOKES__.length = 0;
        window.__PC028_API__.setScene("ingest");
        let ta = null;
        for (let i = 0; i < 40; i++) {
          ta = document.querySelector("textarea");
          if (ta) break;
          await new Promise((r) => setTimeout(r, 60));
        }
        const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value").set;
        setter.call(ta, "https://pan.quark.cn/s/demo028");
        ta.dispatchEvent(new Event("input", { bubbles: true }));
        await new Promise((r) => setTimeout(r, 60));
        const parseBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "解析"
        );
        parseBtn?.click();
        for (let i = 0; i < 40; i++) {
          if (document.querySelector('[data-testid="share-enter-dir_big_1"]')) break;
          await new Promise((r) => setTimeout(r, 60));
        }
      })()
    `);

    const shareFlow = await cdp.evalAsync(`
      (async () => {
        // 1. 根目录两个大文件夹默认不被盲目全选
        const initialSummary = document.querySelector('[data-testid="share-selection-summary"]')?.textContent?.trim() || "";
        const initialSaveDisabled = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim().startsWith("保存")
        )?.disabled;

        // 2. 直接点击文件夹名称进入「大合集_50GB」
        document.querySelector('[data-testid="share-enter-dir_big_1"]')?.click();
        for (let i = 0; i < 30; i++) {
          if (document.querySelector('[data-testid="share-row-file_pdf"]')) break;
          await new Promise((r) => setTimeout(r, 60));
        }
        // 只勾选其中 2.5MB 的「精华讲义.pdf」
        document.querySelector('[data-testid="share-row-file_pdf"]')?.click();
        await new Promise((r) => setTimeout(r, 80));
        const summaryAfterFirst = document.querySelector('[data-testid="share-selection-summary"]')?.textContent?.trim() || "";

        // 3. 返回根目录并进入第二个大文件夹「附赠资料_10GB」
        const backBtn = document.querySelector('button[title="返回上级"]');
        backBtn?.click();
        for (let i = 0; i < 30; i++) {
          if (document.querySelector('[data-testid="share-enter-dir_big_2"]')) break;
          await new Promise((r) => setTimeout(r, 60));
        }
        document.querySelector('[data-testid="share-enter-dir_big_2"]')?.click();
        for (let i = 0; i < 30; i++) {
          if (document.querySelector('[data-testid="share-row-file_code"]')) break;
          await new Promise((r) => setTimeout(r, 60));
        }
        // 再勾选 800KB 的「配套源码.zip」
        document.querySelector('[data-testid="share-row-file_code"]')?.click();
        await new Promise((r) => setTimeout(r, 100));
        const summaryAfterSecond = document.querySelector('[data-testid="share-selection-summary"]')?.textContent?.trim() || "";

        return {
          initialSummary,
          initialSaveDisabled,
          summaryAfterFirst,
          summaryAfterSecond,
        };
      })()
    `);
    await cdp.screenshot("share-pick-small-file.png");

    assert.equal(shareFlow.initialSummary, "", "根目录为多个大文件夹时默认不得自动全选");
    assert.equal(shareFlow.initialSaveDisabled, true, "未勾选任何文件时保存按钮应禁用");
    assert.ok(shareFlow.summaryAfterFirst.includes("已跨目录挑选 1 项"), `选中第 1 个小文件后摘要异常: ${shareFlow.summaryAfterFirst}`);
    assert.ok(shareFlow.summaryAfterSecond.includes("已跨目录挑选 2 项"), `跨目录再选第 2 个小文件后摘要应保留此前勾选: ${shareFlow.summaryAfterSecond}`);

    // 4. 提交保存并断言后端只收到精确选中的 2 个小文件
    const savedNames = await cdp.evalAsync(`
      (async () => {
        const saveBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "保存 (2)"
        );
        saveBtn?.click();
        await new Promise((r) => setTimeout(r, 120));
        const call = window.__PC028_INVOKES__.find((x) => x.cmd === "share_save_items");
        return call ? (call.args?.selectedNodes || []).map((n) => n.name) : [];
      })()
    `);
    assert.deepEqual(
      savedNames,
      ["精华讲义.pdf", "配套源码.zip"],
      "提交给后端的保存节点必须精准为跨大文件夹挑选的 2 个指定小文件"
    );
  });
});
