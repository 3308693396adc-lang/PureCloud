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
const REPO_DIR = path.resolve(__dirname, "..");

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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-003 浏览器级回归测试");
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
    name: "pc-bug-003-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_003__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-003 Regression Suite</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const TINY_PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAADklEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    const invokeLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const state = {
      drives: [
        { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
        { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
        { id: 3, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "Google Drive", show_on_home: true },
      ],
      recentStore: [],
      savedPayloads: [],
    };
    window.__PC003_STATE__ = { invokeLog, state, TINY_PNG };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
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
        if (cmd === "fs_load_recent_activity_store") return state.recentStore;
        if (cmd === "fs_save_recent_activity_store") {
          state.savedPayloads.push(payload?.items || []);
          state.recentStore = payload?.items || [];
          return state.recentStore;
        }
        if (cmd === "fs_sync_cloud_recent_activity") {
          return { items: state.recentStore, synced_drives: [], drive_counts: {}, drive_notes: {}, synced_at_ms: Date.now() };
        }
        if (cmd === "fs_get_video_cover_url") return TINY_PNG;
        if (cmd === "list_drives") return state.drives;
        if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
        if (cmd === "list_driver_templates") return [];
        if (cmd === "update_ui_preferences") {
          return {
            state: "running",
            version: "v4.2.9",
            app_version: "1.0.0",
            port: 5244,
            base_url: "http://127.0.0.1:5244",
            binary_path: "",
            data_dir: "",
            bin_dir: "",
            temp_dir: "",
            webview_dir: "",
            job_object_bound: true,
            zero_appdata_compliant: true,
            admin_authenticated: true,
            mounted_storages_count: 3,
            proxy: { mode: "auto", effective_url: null, source_label: "直连", no_proxy: "", system_proxy: { enabled: false, raw_server: "", normalized_url: null } },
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
        return null;
      }
    };
  </script>
  <script type="module" src="/@pc-bug-003-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_003__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-003-entry.js") return "\0pc-bug-003-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-003-entry.js") return null;
      return `
import React, { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { AmbientBackground } from "/src/components/LiquidGlass/AmbientBackground";
import { HomeWorkspace } from "/src/components/Home/HomeWorkspace";
import { DesktopSidebar } from "/src/components/Layout/DesktopSidebar";
import { RightNavDrawer } from "/src/components/Layout/RightNavDrawer";
import { WorkspaceHeader } from "/src/components/Layout/WorkspaceHeader";
import { FloatingActionMenu } from "/src/components/Layout/FloatingActionMenu";
import { VirtualFileView } from "/src/components/Browser/VirtualFileView";
import { getFileTypeLabel } from "/src/components/ui/FileTypeIcon";
import { SettingsModal } from "/src/components/Settings/SettingsModal";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal";
import { DriveMountDrawer } from "/src/components/Drives/DriveMountDrawer";
import {
  isInternalSyncSystemFile,
  ensureRecentActivityHydrated,
  recordFileOpened,
  recordSavedFiles,
  getRecentActivitySnapshot,
} from "/src/utils/recentActivity";
import {
  applyInkColor,
  applyThemeMode,
  getCachedThemeMode,
} from "/src/utils/theme";
import {
  openRightDrawer,
  closeRightDrawer,
  openSettingsModal,
  closeSettingsModal,
} from "/src/utils/uiOverlayStore";

const root = createRoot(document.getElementById("root"));

const SAMPLE_DRIVES = [
  { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
  { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
  { id: 3, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "Google Drive", show_on_home: true },
];

const SAMPLE_STATUS = {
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
  ink_color: "#09090B",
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

window.__PC003_API__ = {
  isInternalSyncSystemFile,
  ensureRecentActivityHydrated,
  recordFileOpened,
  recordSavedFiles,
  getRecentActivitySnapshot,
  getFileTypeLabel,
  applyThemeMode,
  getCachedThemeMode,
  applyInkColor,

  async hydrateDirtyAndRenderHome(dirtyAndCleanItems) {
    window.__PC003_STATE__.state.recentStore = dirtyAndCleanItems;
    window.__PC003_STATE__.state.savedPayloads = [];
    await ensureRecentActivityHydrated();
    root.render(
      React.createElement(
        "div",
        { className: "cg-canvas-bg relative flex h-screen w-screen overflow-hidden lg:py-2.5 lg:pr-2.5" },
        React.createElement(AmbientBackground),
        React.createElement(
          "div",
          { className: "cg-floating-stage relative z-10 flex min-w-0 flex-1 flex-col overflow-hidden lg:rounded-[26px]" },
          React.createElement(
            "main",
            { className: "flex-1 overflow-y-auto px-4 py-4" },
            React.createElement(HomeWorkspace, {
              drives: SAMPLE_DRIVES,
              onOpenEntry: () => {},
              onNavigateDir: () => {},
              onToast: () => {},
            })
          )
        ),
        React.createElement(FloatingActionMenu, {
          visible: true,
          canMutateHere: false,
          isAndroidApp: false,
          hasCollapsedBasket: false,
          onUploadFiles: () => {},
          onUploadFolders: () => {},
          onOpenMkdir: () => {},
          onOpenIngest: () => {},
          onOpenSync: () => {},
          onOpenSettings: () => {},
          onRefreshDir: () => {},
        })
      )
    );
  },

  renderLocalMountEntries(viewMode) {
    const entries = [
      { name: "本地磁盘 (C:)", full_path: "/local/C盘", size: 0, is_dir: true, modified: "", created: "", thumb: "", sign: "NTFS", category: "folder", drive_kind: "local", stream_url: "" },
      { name: "本地磁盘 (D:)", full_path: "/local/D盘", size: 0, is_dir: true, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "local", stream_url: "" },
      { name: "我的电脑", full_path: "/computer", size: 0, is_dir: true, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "computer", stream_url: "" },
      { name: "WebDAV 空间", full_path: "/webdav", size: 0, is_dir: true, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "webdav", stream_url: "" },
      { name: "OneDrive", full_path: "/onedrive", size: 0, is_dir: true, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "onedrive", stream_url: "" },
    ];
    root.render(
      React.createElement(
        "div",
        { className: "cg-canvas-bg p-4" },
        React.createElement(VirtualFileView, {
          items: entries,
          viewMode,
          scrollContainer: null,
          basketPathSet: new Set(),
          isTopDriveMountEntry: () => true,
          onOpenOrPreview: () => {},
          onToggleBasket: () => {},
          onOpenContextMenu: () => {},
          onPrefetchDir: () => {},
        })
      )
    );
  },

  renderNarrowSidebarAndDrawer(opts = {}) {
    const tabs = [
      { key: "all", label: "首页", mobileLabel: "首页", rootPath: "/" },
      { key: "/aliyun", label: "阿里云盘", mobileLabel: "阿里", rootPath: "/aliyun", driveKind: "aliyun" },
      { key: "/quark", label: "夸克网盘", mobileLabel: "夸克", rootPath: "/quark", driveKind: "quark" },
      { key: "/gdrive", label: "Google Drive", mobileLabel: "Google", rootPath: "/gdrive", driveKind: "gdrive" },
    ];
    const width = opts.sidebarWidth ?? 188;
    function Host() {
      const [ink, setInk] = useState("#09090B");
      const dRef = useRef(null);
      const mRef = useRef(null);
      return React.createElement(
        "div",
        {
          className: "cg-canvas-bg relative flex h-screen w-screen overflow-hidden",
          style: { "--cg-sidebar-width": width + "px", "--cg-sidebar-offset": width + "px" },
        },
        React.createElement(AmbientBackground),
        React.createElement(DesktopSidebar, {
          visibleDriveTabs: tabs,
          activeTab: "all",
          drives: SAMPLE_DRIVES,
          engineStatus: SAMPLE_STATUS,
          probingVpn: false,
          gdriveOk: true,
          hasConfiguredGdrive: true,
          isAndroidApp: Boolean(opts.isAndroidApp),
          localPermissionGranted: true,
          computerConfigured: true,
          stagingCount: 0,
          collapsed: false,
          sidebarWidth: width,
          onSelectDriveTab: () => {},
          onPrefetchDir: () => {},
          onOpenSettings: () => openSettingsModal("appearance"),
          onOpenDriveSettings: () => openSettingsModal("drives"),
          onToggleBasket: () => {},
          onRefreshProbe: () => {},
        }),
        React.createElement(
          "div",
          { className: "cg-floating-stage relative z-10 flex min-w-0 flex-1 flex-col overflow-hidden" },
          React.createElement(WorkspaceHeader, {
            currentPath: "/",
            currentHeaderTitle: "",
            isDriveRootOrHome: true,
            breadcrumbs: [],
            visibleDriveTabs: tabs,
            activeTab: "all",
            activeTabIndex: 0,
            drives: SAMPLE_DRIVES,
            engineStatus: SAMPLE_STATUS,
            displayedCount: 0,
            selectableCount: 0,
            showWelcomeOnboarding: false,
            unmountedBrand: null,
            hasConfiguredGdrive: true,
            gdriveOk: true,
            probingVpn: false,
            isAndroidApp: Boolean(opts.isAndroidApp),
            uploading: false,
            loadingDir: false,
            revalidating: false,
            searching: false,
            searchQuery: "",
            hasDeepSearch: false,
            desktopSearchOpen: false,
            mobileSearchOpen: false,
            desktopSearchInputRef: dRef,
            mobileSearchInputRef: mRef,
            viewMode: "list",
            selectionMode: false,
            sortBy: "name",
            sortOrder: "asc",
            onNavigateUp: () => {},
            onNavigateTo: () => {},
            onPrefetchDir: () => {},
            onSelectDriveTab: () => {},
            onSearchQueryChange: () => {},
            onClearSearch: () => {},
            onRunDeepSearch: () => {},
            onOpenDesktopSearch: () => {},
            onCloseDesktopSearch: () => {},
            onToggleMobileSearch: () => {},
            onCloseMobileSearch: () => {},
            onOpenIngest: () => {},
            onOpenSync: () => {},
            onOpenSettings: () => openSettingsModal("appearance"),
            onOpenRightDrawer: () => openRightDrawer(),
            onRefreshProbe: () => {},
            onUploadFiles: () => {},
            onUploadFolders: () => {},
            onOpenMkdir: () => {},
            onCycleSortField: () => {},
            onToggleSortOrder: () => {},
            onToggleSelectionMode: () => {},
            onAddVisibleToBasket: () => {},
            onToggleViewMode: () => {},
          }),
          React.createElement(
            "main",
            { className: "flex-1 overflow-y-auto px-4 py-4" },
            React.createElement(HomeWorkspace, {
              drives: SAMPLE_DRIVES,
              onOpenEntry: () => {},
              onNavigateDir: () => {},
              onToast: () => {},
            })
          )
        ),
        React.createElement(FloatingActionMenu, {
          visible: true,
          canMutateHere: false,
          isAndroidApp: Boolean(opts.isAndroidApp),
          hasCollapsedBasket: false,
          onUploadFiles: () => {},
          onUploadFolders: () => {},
          onOpenMkdir: () => {},
          onOpenIngest: () => {},
          onOpenSync: () => {},
          onOpenSettings: () => openSettingsModal("appearance"),
          onRefreshDir: () => {},
        }),
        React.createElement(RightNavDrawer, {
          visibleDriveTabs: tabs,
          activeTab: "all",
          drives: SAMPLE_DRIVES,
          hasConfiguredGdrive: true,
          isAndroidApp: Boolean(opts.isAndroidApp),
          localPermissionGranted: true,
          computerConfigured: true,
          onSelectDriveTab: () => {},
          onPrefetchDir: () => {},
          onOpenDriveSettings: () => {},
          onOpenSettings: () => {},
        }),
        React.createElement(SettingsModal, {
          status: SAMPLE_STATUS,
          drives: SAMPLE_DRIVES,
          currentPath: "/",
          inkColor: ink,
          onInkColorChange: setInk,
          onClose: closeSettingsModal,
          onStatusUpdated: () => {},
          onToast: () => {},
        })
      );
    }
    closeRightDrawer();
    closeSettingsModal();
    root.render(React.createElement(Host));
  },

  openDrawer() {
    closeSettingsModal();
    openRightDrawer();
  },
  openSettings(sec = "appearance") {
    closeRightDrawer();
    openSettingsModal(sec);
  },
  closeAllOverlays() {
    closeRightDrawer();
    closeSettingsModal();
  },

  renderDarkSubviewModal(kind) {
    closeRightDrawer();
    closeSettingsModal();
    applyThemeMode("dark");
    if (kind === "ingest") {
      root.render(
        React.createElement(
          "div",
          { className: "cg-canvas-bg relative h-screen w-screen overflow-hidden" },
          React.createElement(AmbientBackground),
          React.createElement(LinkIngestModal, {
            open: true,
            currentPath: "/aliyun",
            drives: SAMPLE_DRIVES,
            onClose: () => {},
            onDirectoryMutated: () => {},
            onOpenTransferBasket: () => {},
            onToast: () => {},
          })
        )
      );
      return;
    }
    root.render(
      React.createElement(
        "div",
        { className: "cg-canvas-bg relative h-screen w-screen overflow-hidden" },
        React.createElement(AmbientBackground),
        React.createElement(DriveMountDrawer, {
          open: true,
          embedded: false,
          initialBrand: "aliyun",
          drives: SAMPLE_DRIVES,
          engineStatus: SAMPLE_STATUS,
          onClose: () => {},
          onMounted: () => {},
          onDrivesChanged: () => {},
          onRefreshProbe: async () => {},
          onToast: () => {},
        })
      )
    );
  },
};
window.__PC003_READY__ = true;
`;
    },
  };
}

describe("PC-BUG-003 PureCloud 全量视觉重构与三大缺陷回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-003-edge-"));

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
        "--window-size=1440,900",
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
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_003__.html` });

    let ready = false;
    for (let i = 0; i < 160; i += 1) {
      ready = await cdp.evalAsync(`Boolean(window.__PC003_READY__)`);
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

  test("1. 缺陷 #1：最近文件双端过滤后台同步系统文件并在启动加载时自清洗历史脏数据", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const now = Date.now();
        const dirtyItems = [
          { full_path: "/gdrive/Pure Series/PureNote/_recording_sync_manifest.json", name: "_recording_sync_manifest.json", size: 120, category: "code", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 100 },
          { full_path: "/gdrive/Pure Series/PureRead/manifest.json", name: "manifest.json", size: 420, category: "code", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 200 },
          { full_path: "/gdrive/Pure Series/PureView/workspace_state.json", name: "workspace_state.json", size: 220, category: "code", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 300 },
          { full_path: "/gdrive/Pure Series/PureView/meta.json", name: "meta.json", size: 80, category: "code", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 400 },
          { full_path: "/gdrive/Pure Series/PureNote/objects/data.blob", name: "data.blob", size: 5120, category: "other", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 500 },
          { full_path: "/gdrive/Pure Series/PureRead/books/book1/knowledge.md", name: "knowledge.md", size: 320, category: "document", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 600 },
          { full_path: "/gdrive/Pure Series/PureRead/state/progress.json", name: "progress.json", size: 150, category: "code", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "synced", updated_at_ms: now - 700 },
          { full_path: "/gdrive/Pure Series/PureRead/内科护理学.pdf", name: "内科护理学.pdf", size: 48600000, category: "document", drive_kind: "gdrive", thumb: "", stream_url: "", modified: "", source: "opened", updated_at_ms: now - 800 },
          { full_path: "/quark/旅行相册/thumbs/2026_01.jpg", name: "2026_01.jpg", size: 1200000, category: "image", drive_kind: "quark", thumb: "", stream_url: "", modified: "", source: "opened", updated_at_ms: now - 900 },
        ];

        await window.__PC003_API__.hydrateDirtyAndRenderHome(dirtyItems);
        await new Promise((r) => setTimeout(r, 240));

        // 尝试再通过 recordFileOpened / recordSavedFiles 写入脏项，验证入口拦截
        window.__PC003_API__.recordFileOpened({
          name: "meta.json",
          full_path: "/gdrive/Pure Series/PureNote/meta.json",
          is_dir: false,
          size: 80,
          modified: new Date().toISOString(),
          category: "code",
          drive_kind: "gdrive",
        });
        window.__PC003_API__.recordSavedFiles([
          { full_path: "/gdrive/Pure Series/PureRead/abc.blob", name: "abc.blob", size: 100 },
          { full_path: "/gdrive/Pure Series/PureNote/12.3 临床情景模拟复盘与核对记录.md", name: "12.3 临床情景模拟复盘与核对记录.md", size: 146000 },
        ], "saved");
        await new Promise((r) => setTimeout(r, 150));

        const filesSec = Array.from(document.querySelectorAll("section")).find(
          (s) => s.textContent && s.textContent.includes("最近文件")
        );
        const filesText = filesSec ? filesSec.textContent : "";
        const snapshotNames = window.__PC003_API__.getRecentActivitySnapshot().map((x) => x.name);

        return {
          filesText,
          snapshotNames,
          savedBackCount: window.__PC003_STATE__.state.savedPayloads.length,
          latestSavedNames: (window.__PC003_STATE__.state.savedPayloads.at(-1) || []).map((x) => x.name),
          isNormalThumbsAllowed: !window.__PC003_API__.isInternalSyncSystemFile("/quark/旅行相册/thumbs/2026_01.jpg", "2026_01.jpg"),
          isPureNoteThumbsBlocked: window.__PC003_API__.isInternalSyncSystemFile("/gdrive/Pure Series/PureNote/thumbs/a.jpg", "a.jpg"),
        };
      })()
    `);

    for (const bad of [
      "_recording_sync_manifest.json",
      "manifest.json",
      "workspace_state.json",
      "meta.json",
      "data.blob",
      "abc.blob",
      "knowledge.md",
      "progress.json",
    ]) {
      assert.equal(res.filesText.includes(bad), false, `最近文件列表不得出现内部同步文件: ${bad}`);
      assert.equal(res.snapshotNames.includes(bad), false, `内存快照不得保留内部同步文件: ${bad}`);
    }
    assert.ok(res.filesText.includes("内科护理学.pdf"), "合法用户 PDF 应正常展示");
    assert.ok(res.filesText.includes("2026_01.jpg"), "普通目录下的正常图片不得被误伤");
    assert.ok(res.filesText.includes("12.3 临床情景模拟复盘与核对记录.md"), "PureNote 下合法用户笔记应正常展示");
    assert.ok(res.savedBackCount >= 1, "发现历史脏数据后应主动回写持久化存储");
    assert.equal(res.isNormalThumbsAllowed, true);
    assert.equal(res.isPureNoteThumbsBlocked, true);
  });

  test("2. 缺陷 #2：本地磁盘 (/local/*) 与我的电脑正确标注，不再误标云端存储", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC003_API__.renderLocalMountEntries("list");
        await new Promise((r) => setTimeout(r, 150));
        const desktopText = document.body.textContent || "";

        const labelC = window.__PC003_API__.getFileTypeLabel(
          { name: "本地磁盘 (C:)", full_path: "/local/C盘", is_dir: true, size: 0, modified: "", created: "", thumb: "", sign: "NTFS", category: "folder", drive_kind: "local", stream_url: "" },
          true
        );
        const labelD = window.__PC003_API__.getFileTypeLabel(
          { name: "本地磁盘 (D:)", full_path: "/local/D盘", is_dir: true, size: 0, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "local", stream_url: "" },
          true
        );
        const labelComp = window.__PC003_API__.getFileTypeLabel(
          { name: "我的电脑", full_path: "/computer", is_dir: true, size: 0, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "computer", stream_url: "" },
          true
        );
        const labelWebdav = window.__PC003_API__.getFileTypeLabel(
          { name: "WebDAV", full_path: "/webdav", is_dir: true, size: 0, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "webdav", stream_url: "" },
          true
        );
        const labelPikpak = window.__PC003_API__.getFileTypeLabel(
          { name: "PikPak", full_path: "/pikpak", is_dir: true, size: 0, modified: "", created: "", thumb: "", sign: "", category: "folder", drive_kind: "pikpak", stream_url: "" },
          true
        );

        return { desktopText, labelC, labelD, labelComp, labelWebdav, labelPikpak };
      })()
    `);

    assert.equal(res.labelC, "本地磁盘 (NTFS)");
    assert.equal(res.labelD, "本地磁盘");
    assert.equal(res.labelComp, "我的电脑");
    assert.equal(res.labelWebdav, "WebDAV");
    assert.equal(res.labelPikpak, "PikPak");
    assert.equal(res.desktopText.includes("云端存储"), false, "本机物理磁盘绝不能显示为云端存储");
    assert.equal(res.desktopText.includes("已挂载云盘"), false, "本机物理磁盘绝不能显示为已挂载云盘");
    assert.ok(res.desktopText.includes("本机物理磁盘 · 点击浏览"), "移动端副标题应准确标注本机物理磁盘");
  });

  test("3. 缺陷 #3 & 外凸内平 + 零 backdrop-filter + 188px 延迟卡无截断 + 720px 设置与主题切换", async () => {
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });

    const desktopRes = await cdp.evalAsync(`
      (async () => {
        window.__PC003_API__.renderNarrowSidebarAndDrawer({ sidebarWidth: 188, isAndroidApp: false });
        await new Promise((r) => setTimeout(r, 220));

        // 1. 188px 窄侧栏下已移除底部 Google 已连接状态卡，且首页/中转栏/设置图标跟随主题色
        const latencyBtn = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent && b.textContent.includes("Google 已连接")
        );
        const navItems = ["首页", "中转栏", "设置"].map((label) => {
          const btn = Array.from(document.querySelectorAll("aside button")).find(
            (b) => b.textContent && b.textContent.includes(label)
          );
          const svg = btn?.querySelector("svg");
          return {
            label,
            found: Boolean(btn),
            accentClass: Boolean(svg?.getAttribute("class")?.includes("cg-accent-text")),
            overflow: btn ? btn.scrollWidth > btn.clientWidth + 1 : true,
          };
        });

        // 2. 桌面 FAB 形状（圆形）
        const fabBtn = document.querySelector('button[aria-label="快捷操作"]');
        const fabBorderRadius = fabBtn ? getComputedStyle(fabBtn).borderRadius : "";

        // 3. 零 backdrop-filter 检查
        const hasBlur = Array.from(document.querySelectorAll("*")).some((el) => {
          const bf = getComputedStyle(el).backdropFilter || "";
          return bf && bf !== "none";
        });

        // 4. 打开设置页检查 720px max-width、深色黑曜模式与主题色切换、高级设置默认折叠
        window.__PC003_API__.openSettings("appearance");
        await new Promise((r) => setTimeout(r, 220));
        const settingsMaxWContainer = Array.from(document.querySelectorAll("div")).find(
          (el) => el.className && typeof el.className === "string" && el.className.includes("max-w-[720px]")
        );
        const settingsComputedMaxW = settingsMaxWContainer ? getComputedStyle(settingsMaxWContainer).maxWidth : "";

        // 切到深色模式
        const darkBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "深色"
        );
        darkBtn?.click();
        await new Promise((r) => setTimeout(r, 120));
        const themeAfterDark = document.documentElement.dataset.theme;

        // 切主题色为蓝色
        const blueBtn = document.querySelector('[data-testid="theme-swatch-glacier"]') || Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "蓝色"
        );
        blueBtn?.click();
        await new Promise((r) => setTimeout(r, 120));
        const accentAfterBlue = getComputedStyle(document.documentElement).getPropertyValue("--cg-accent").trim();

        // 切回浅色模式
        const lightBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "浅色"
        );
        lightBtn?.click();
        await new Promise((r) => setTimeout(r, 120));
        const themeAfterLight = document.documentElement.dataset.theme;

        // 切到传输设置，验证「更多高级设置」默认折叠
        const transferNav = Array.from(document.querySelectorAll("aside button")).find(
          (b) => b.textContent?.trim() === "传输"
        );
        transferNav?.click();
        await new Promise((r) => setTimeout(r, 120));
        const advVisibleBefore = document.body.textContent.includes("同时传输数");
        const moreAdvBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "更多高级设置"
        );
        moreAdvBtn?.click();
        await new Promise((r) => setTimeout(r, 120));
        const advVisibleAfter = document.body.textContent.includes("同时传输数");

        window.__PC003_API__.closeAllOverlays();
        return {
          latencyFound: Boolean(latencyBtn),
          navItems,
          fabBorderRadius,
          hasBlur,
          settingsComputedMaxW,
          themeAfterDark,
          accentAfterBlue,
          themeAfterLight,
          advVisibleBefore,
          advVisibleAfter,
        };
      })()
    `);

    assert.equal(desktopRes.latencyFound, false, "188px 侧栏左下角不应再展示冗余的 Google 已连接状态卡");
    assert.equal(desktopRes.navItems.length, 3, "侧栏应包含首页、中转栏、设置三项导航");
    for (const item of desktopRes.navItems) {
      assert.equal(item.found, true, `侧栏必须渲染 ${item.label}`);
      assert.equal(item.accentClass, true, `${item.label} 图标必须使用 cg-accent-text 跟随主题色`);
      assert.equal(item.overflow, false, `188px 窄侧栏下 ${item.label} 不得水平溢出`);
    }
    assert.ok(
      desktopRes.fabBorderRadius === "9999px" || parseFloat(desktopRes.fabBorderRadius) >= 24,
      `桌面端 FAB 应为正圆形 (actual=${desktopRes.fabBorderRadius})`
    );
    assert.equal(desktopRes.hasBlur, false, "全站严格禁止出现 backdrop-filter 模糊");
    assert.equal(desktopRes.settingsComputedMaxW, "720px", "桌面端设置内容区必须受 max-width: 720px 居中约束");
    assert.equal(desktopRes.themeAfterDark, "dark");
    assert.ok(desktopRes.accentAfterBlue.length > 0);
    assert.equal(desktopRes.themeAfterLight, "light");
    assert.equal(desktopRes.advVisibleBefore, false, "传输低频高级参数默认应折叠在「更多高级设置」内");
    assert.equal(desktopRes.advVisibleAfter, true, "点击「更多高级设置」后应正常展开");

    // 移动端 390x844 验证：Android 抽屉无延迟卡、圆角方形 FAB
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });

    const mobileRes = await cdp.evalAsync(`
      (async () => {
        window.__PC003_API__.renderNarrowSidebarAndDrawer({ sidebarWidth: 252, isAndroidApp: true });
        await new Promise((r) => setTimeout(r, 150));

        const fabBtn = document.querySelector('button[aria-label="快捷操作"]');
        const mobileFabRadius = fabBtn ? getComputedStyle(fabBtn).borderRadius : "";

        window.__PC003_API__.openDrawer();
        await new Promise((r) => setTimeout(r, 240));
        const drawerEl = document.querySelector('[role="dialog"][aria-label="导航菜单"] aside');
        const drawerText = drawerEl ? drawerEl.textContent || "" : "";

        const hasBlurMobile = Array.from(document.querySelectorAll("*")).some((el) => {
          const bf = getComputedStyle(el).backdropFilter || "";
          return bf && bf !== "none";
        });
        const drawerCs = drawerEl ? getComputedStyle(drawerEl) : null;
        const drawerBgImage = drawerCs ? drawerCs.backgroundImage || drawerCs.backgroundColor || "" : "";

        // 在深色模式下打开 Android 抽屉检查对比度与不透明度
        window.__PC003_API__.applyThemeMode("dark");
        await new Promise((r) => setTimeout(r, 120));
        const drawerDarkEl = document.querySelector('[role="dialog"][aria-label="导航菜单"] aside');
        const drawerDarkCs = drawerDarkEl ? getComputedStyle(drawerDarkEl) : null;
        const drawerDarkBg = drawerDarkCs ? drawerDarkCs.backgroundImage || drawerDarkCs.backgroundColor || "" : "";
        const drawerDarkColor = drawerDarkCs ? drawerDarkCs.color || "" : "";

        // 检查深色模式下 LinkIngestModal 与 DriveMountDrawer 对比度（防白底白字）
        window.__PC003_API__.renderDarkSubviewModal("ingest");
        await new Promise((r) => setTimeout(r, 180));
        function parseRgba(str) {
          if (!str) return null;
          const m = String(str).match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/i);
          if (m) {
            return { r: Number(m[1]), g: Number(m[2]), b: Number(m[3]), a: m[4] === undefined ? 1 : Number(m[4]) };
          }
          const ctx = document.createElement("canvas").getContext("2d");
          if (!ctx) return null;
          ctx.fillStyle = "#000000";
          ctx.fillStyle = String(str);
          const hex = ctx.fillStyle;
          if (/^#[0-9a-f]{6}$/i.test(hex)) {
            return {
              r: parseInt(hex.slice(1, 3), 16),
              g: parseInt(hex.slice(3, 5), 16),
              b: parseInt(hex.slice(5, 7), 16),
              a: 1,
            };
          }
          return null;
        }
        function effectiveBgRgb(el) {
          let cur = el;
          while (cur && cur !== document.documentElement) {
            const cs = getComputedStyle(cur);
            const c = parseRgba(cs.backgroundColor);
            if (c && c.a > 0.25) return c;
            if (cs.backgroundImage && cs.backgroundImage !== "none") {
              const stop = cs.backgroundImage.match(/rgba?\([^)]+\)/i);
              if (stop) {
                const gc = parseRgba(stop[0]);
                if (gc && gc.a > 0.25) return gc;
              }
            }
            cur = cur.parentElement;
          }
          return { r: 13, g: 19, b: 34, a: 1 };
        }
        function relLum(c) {
          if (!c) return -1;
          return (0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b) / 255;
        }
        const ingestDialog = document.querySelector('[role="dialog"]') || document.body;
        const ingestTextarea = ingestDialog.querySelector("textarea");
        const ingestInput = ingestDialog.querySelector("input");
        const ingestTextareaBg = ingestTextarea ? effectiveBgRgb(ingestTextarea) : null;
        const ingestTextareaColor = ingestTextarea ? parseRgba(getComputedStyle(ingestTextarea).color) : null;
        const ingestInputBg = ingestInput ? effectiveBgRgb(ingestInput) : null;
        const ingestInputColor = ingestInput ? parseRgba(getComputedStyle(ingestInput).color) : null;
        const ingestHasBlur = Array.from(document.querySelectorAll("*")).some((el) => {
          const bf = getComputedStyle(el).backdropFilter || "";
          return bf && bf !== "none";
        });

        window.__PC003_API__.renderDarkSubviewModal("mount-drawer");
        await new Promise((r) => setTimeout(r, 180));
        const backupBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.includes("备份盘")
        );
        const backupBtnBg = backupBtn ? effectiveBgRgb(backupBtn) : null;
        const backupTitleEl = backupBtn ? (backupBtn.querySelector("div") || backupBtn) : null;
        const backupTitleColor = backupTitleEl ? parseRgba(getComputedStyle(backupTitleEl).color) : null;
        const drawerBodyParent = backupBtn ? backupBtn.closest("div.overflow-y-auto") : null;
        const drawerBodyBg = drawerBodyParent ? effectiveBgRgb(drawerBodyParent) : null;

        window.__PC003_API__.applyThemeMode("light");
        window.__PC003_API__.closeAllOverlays();
        return {
          mobileFabRadius,
          drawerText,
          hasBlurMobile,
          drawerBgImage,
          drawerDarkBg,
          drawerDarkColor,
          ingestTextareaLum: ingestTextareaBg ? { bg: relLum(ingestTextareaBg), fg: relLum(ingestTextareaColor) } : null,
          ingestInputLum: ingestInputBg ? { bg: relLum(ingestInputBg), fg: relLum(ingestInputColor) } : null,
          ingestHasBlur,
          mountBackupLum: backupBtnBg ? { bg: relLum(backupBtnBg), fg: relLum(backupTitleColor), bodyBg: drawerBodyBg ? relLum(drawerBodyBg) : null } : null,
        };
      })()
    `);

    assert.equal(mobileRes.mobileFabRadius, "18px", "Android 端右下角 FAB 应为 18px 圆角方形");
    assert.ok(mobileRes.drawerText.includes("PureCloud"), "抽屉应含 PureCloud 标题");
    assert.ok(mobileRes.drawerText.includes("首页"), "抽屉应含首页");
    assert.ok(mobileRes.drawerText.includes("网盘") && mobileRes.drawerText.includes("设备"), "抽屉应含网盘与设备分组");
    assert.ok(mobileRes.drawerText.includes("设置"), "抽屉底部应含设置胶囊");
    assert.equal(mobileRes.drawerText.includes("延迟"), false, "Android 抽屉绝不能包含连接延迟卡片");
    assert.equal(mobileRes.drawerText.includes("Google 已连接"), false, "Android 抽屉绝不能包含延迟状态卡");
    assert.equal(mobileRes.hasBlurMobile, false, "移动端严禁任何 backdrop-filter");
    assert.ok(
      mobileRes.drawerBgImage.includes("0.988") || mobileRes.drawerBgImage.includes("0.972") || mobileRes.drawerBgImage.includes("gradient"),
      `浅色抽屉应使用高纯度不透明光学表层 (${mobileRes.drawerBgImage})`
    );
    assert.ok(
      mobileRes.drawerDarkBg.includes("0.988") || mobileRes.drawerDarkBg.includes("0.975") || mobileRes.drawerDarkBg.includes("gradient"),
      `深色抽屉应使用黑曜高纯度不透明光学表层 (${mobileRes.drawerDarkBg})`
    );
    assert.ok(mobileRes.ingestTextareaLum, "LinkIngestModal 文本域必须渲染");
    assert.ok(
      mobileRes.ingestTextareaLum.bg < 0.25 && mobileRes.ingestTextareaLum.fg > 0.7,
      `深色模式 LinkIngestModal 文本域必须深底亮字 (bg=${mobileRes.ingestTextareaLum.bg.toFixed(2)}, fg=${mobileRes.ingestTextareaLum.fg.toFixed(2)})`
    );
    assert.ok(mobileRes.ingestInputLum, "LinkIngestModal 输入框必须渲染");
    assert.ok(
      mobileRes.ingestInputLum.bg < 0.25 && mobileRes.ingestInputLum.fg > 0.7,
      `深色模式 LinkIngestModal 提取码框必须深底亮字 (bg=${mobileRes.ingestInputLum.bg.toFixed(2)}, fg=${mobileRes.ingestInputLum.fg.toFixed(2)})`
    );
    assert.equal(mobileRes.ingestHasBlur, false, "子模态窗同样零 backdrop-filter");
    assert.ok(mobileRes.mountBackupLum, "DriveMountDrawer 备份盘卡片必须渲染");
    assert.ok(
      mobileRes.mountBackupLum.bg < 0.25 &&
        mobileRes.mountBackupLum.fg > 0.7 &&
        (mobileRes.mountBackupLum.bodyBg === null || mobileRes.mountBackupLum.bodyBg < 0.25),
      `深色模式 DriveMountDrawer 必须深底亮字 (${JSON.stringify(mobileRes.mountBackupLum)})`
    );
    assert.deepEqual(cdp.pageErrors, [], "测试全程页面不得产生未捕获异常");
  });
});
