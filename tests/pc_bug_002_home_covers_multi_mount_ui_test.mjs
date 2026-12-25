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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-002 浏览器级回归测试");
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
    name: "pc-bug-002-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_002__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-002 Regression Suite</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const TINY_PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAADklEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    const invokeLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const mountState = {
      drives: [],
      recentStore: [],
      localEntries: [
        { mount_path: "/local/C盘", local_path: "C:\\\\", name: "本地磁盘 (C:)", enabled: true },
        { mount_path: "/local/D盘", local_path: "D:\\\\", name: "本地磁盘 (D:)", enabled: true },
        { mount_path: "/local/E盘", local_path: "E:\\\\", name: "本地磁盘 (E:)", enabled: true },
        { mount_path: "/local/F盘", local_path: "F:\\\\", name: "本地磁盘 (F:)", enabled: true },
        { mount_path: "/local/G盘", local_path: "G:\\\\", name: "本地磁盘 (G:)", enabled: true },
        { mount_path: "/local/H盘", local_path: "H:\\\\", name: "本地磁盘 (H:)", enabled: true }
      ],
      windowsDrives: [
        { letter: "C", root_path: "C:\\\\", label: "本地磁盘 (C:)", mount_path: "/pc_C" },
        { letter: "D", root_path: "D:\\\\", label: "本地磁盘 (D:)", mount_path: "/pc_D" },
        { letter: "E", root_path: "E:\\\\", label: "本地磁盘 (E:)", mount_path: "/pc_E" },
        { letter: "F", root_path: "F:\\\\", label: "本地磁盘 (F:)", mount_path: "/pc_F" },
        { letter: "G", root_path: "G:\\\\", label: "本地磁盘 (G:)", mount_path: "/pc_G" },
        { letter: "H", root_path: "H:\\\\", label: "本地磁盘 (H:)", mount_path: "/pc_H" }
      ],
      nextId: 100
    };
    window.__PC002_STATE__ = { invokeLog, mountState, TINY_PNG };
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
        if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
        if (cmd === "list_driver_templates") return [];
        if (cmd === "fs_load_recent_activity_store") return mountState.recentStore;
        if (cmd === "fs_save_recent_activity_store") {
          mountState.recentStore = payload?.items || [];
          return mountState.recentStore;
        }
        if (cmd === "fs_sync_cloud_recent_activity") {
          return { items: mountState.recentStore, synced_drives: [], drive_counts: {}, drive_notes: {}, synced_at_ms: Date.now() };
        }
        if (cmd === "fs_get_video_cover_url") {
          return TINY_PNG;
        }
        if (cmd === "mount_gdrive") {
          const inp = payload.input;
          const created = {
            id: mountState.nextId++,
            mount_path: inp.mount_path,
            driver: "GoogleDrive",
            kind: "gdrive",
            status: "work",
            status_message: "",
            disabled: false,
            order: mountState.drives.length + 1,
            remark: inp.remark || "Google Drive",
            show_on_home: true
          };
          mountState.drives = [...mountState.drives, created];
          return created;
        }
        if (cmd === "list_drives") {
          return mountState.drives;
        }
        if (cmd === "device_list_windows_drives") {
          return mountState.windowsDrives;
        }
        if (cmd === "device_detect_tailscale_ips") {
          return [];
        }
        if (cmd === "device_get_config") {
          return {
            is_android: false,
            local_root_path: "",
            local_mounts: mountState.localEntries,
            default_android_local_path: "/storage/emulated/0",
            computer_remote: {
              host: "",
              port: 5244,
              protocol: "openlist",
              username: "admin",
              password: "",
              token: "",
              root_folder_path: "/local",
              use_embedded_tailscale: false,
              embedded_ts_hostname: "cloudglass-mobile"
            },
            desktop_tailscale_share: {
              allow_remote_access: false,
              preferred_listen_ip: "",
              shared_folders: []
            }
          };
        }
        return null;
      }
    };
  </script>
  <script type="module" src="/@pc-bug-002-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_002__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-002-entry.js") return "\0pc-bug-002-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-002-entry.js") return null;
      return `
import React, { useState, useRef } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { HomeWorkspace } from "/src/components/Home/HomeWorkspace";
import { DriveMountDrawer } from "/src/components/Drives/DriveMountDrawer";
import { DevicesSettingsSection } from "/src/components/Settings/DevicesSettingsSection";
import { DesktopSidebar } from "/src/components/Layout/DesktopSidebar";
import { WorkspaceHeader } from "/src/components/Layout/WorkspaceHeader";
import { RightNavDrawer } from "/src/components/Layout/RightNavDrawer";
import { SettingsModal } from "/src/components/Settings/SettingsModal";
import {
  isOpenedOrWatchedVideo,
  recordFileOpened,
  recordSavedFiles,
  updateVideoPlaybackSnapshot,
  getRecentActivitySnapshot,
  clearRecentItems,
} from "/src/utils/recentActivity";
import {
  allocateBatchMountPlan,
  allocateUniqueMountPath,
  resolveDriveMenuLabel,
} from "/src/utils/multiMount";
import { openSettingsModal, openRightDrawer, closeSettingsModal, closeRightDrawer } from "/src/utils/uiOverlayStore";

const root = createRoot(document.getElementById("root"));

const SAMPLE_5_DRIVES = [
  { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘 · 资源库", show_on_home: true },
  { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘 · 陌雪", show_on_home: true },
  { id: 3, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "Google Drive", show_on_home: true },
  { id: 4, mount_path: "/baidu", driver: "BaiduNetdisk", kind: "baidu", status: "work", status_message: "", disabled: false, order: 4, remark: "百度网盘", show_on_home: true },
  { id: 5, mount_path: "/123pan", driver: "123Pan", kind: "pan123", status: "work", status_message: "", disabled: false, order: 5, remark: "123云盘", show_on_home: true },
];

const DEFAULT_PREFS = {
  default_conflict_policy: "rename",
  auto_clear_completed: false,
  transfer_concurrency: 4,
  startup_behavior: "home",
  startup_custom_path: "/",
  last_browsed_path: "/",
  file_sort_by: "name",
  file_sort_order: "asc",
  default_video_quality: "best",
  default_video_dir: "",
  default_save_companion_meta: false,
  hidden_drive_mounts: [],
};

function mountScene(node) {
  root.render(node);
}

window.__PC002_API__ = {
  isOpenedOrWatchedVideo,
  recordFileOpened,
  recordSavedFiles,
  updateVideoPlaybackSnapshot,
  getRecentActivitySnapshot,
  clearRecentItems,
  allocateBatchMountPlan,
  allocateUniqueMountPath,
  resolveDriveMenuLabel,

  renderHomeWithBatchSavedVideos() {
    localStorage.clear();
    const now = Date.now();
    const items = [
      {
        full_path: "/quark/drama/01.mp4",
        name: "01.mp4",
        size: 880 * 1024 * 1024,
        category: "video",
        drive_kind: "quark",
        thumb: "", // 故意置空，测试 fs_get_video_cover_url 自动自愈加载
        stream_url: "http://127.0.0.1:5244/d/quark/drama/01.mp4",
        modified: new Date(now - 3600_000).toISOString(),
        source: "opened",
        updated_at_ms: now - 1000,
        playback_time: 2641,
        duration: 2800,
      },
      ...Array.from({ length: 10 }, (_, idx) => {
        const ep = String(idx + 2).padStart(2, "0");
        return {
          full_path: "/quark/drama/" + ep + ".mp4",
          name: ep + ".mp4",
          size: 885 * 1024 * 1024,
          category: "video",
          drive_kind: "quark",
          thumb: "",
          stream_url: "http://127.0.0.1:5244/d/quark/drama/" + ep + ".mp4",
          modified: new Date(now - 7200_000).toISOString(),
          source: idx % 2 === 0 ? "synced" : "saved",
          updated_at_ms: now - (idx + 2) * 1000,
        };
      }),
      {
        full_path: "/aliyun/docs/report.pdf",
        name: "report.pdf",
        size: 120000,
        category: "document",
        drive_kind: "aliyun",
        thumb: "",
        stream_url: "http://127.0.0.1:5244/d/aliyun/docs/report.pdf",
        modified: new Date(now - 5000).toISOString(),
        source: "saved",
        updated_at_ms: now - 500,
      },
    ];
    localStorage.setItem("cg_recent_activity_v2", JSON.stringify(items));
    // 强制把新数据注入 recentActivity 模块内存（通过重新触发事件 / 渲染）
    // 先调用 clear + 写入再触发 storage 同步
    mountScene(
      React.createElement(HomeWorkspace, {
        drives: SAMPLE_5_DRIVES,
        onOpenEntry: () => {},
        onNavigateDir: () => {},
        onToast: () => {},
      })
    );
  },

  async renderHomeWithLiveRecordActions() {
    window.__PC002_STATE__.mountState.recentStore = [];
    await clearRecentItems("all");
    // 批量保存 10 集未看视频 + 1 份文档
    recordSavedFiles(
      Array.from({ length: 10 }, (_, i) => {
        const ep = String(i + 2).padStart(2, "0");
        return { full_path: "/quark/drama/" + ep + ".mp4", name: ep + ".mp4", size: 885_000_000 };
      }),
      "saved"
    );
    recordSavedFiles(
      [{ full_path: "/aliyun/docs/handbook.pptx", name: "handbook.pptx", size: 15_400_000 }],
      "saved"
    );
    // 仅点开观看第 1 集（且故意不给 thumb，触发封面自愈）
    const ep01Entry = {
      name: "01.mp4",
      full_path: "/quark/drama/01.mp4",
      is_dir: false,
      size: 880_000_000,
      modified: new Date().toISOString(),
      created: new Date().toISOString(),
      sign: "",
      category: "video",
      drive_kind: "quark",
      thumb: "",
      stream_url: "http://127.0.0.1:5244/d/quark/drama/01.mp4",
    };
    recordFileOpened(ep01Entry);
    updateVideoPlaybackSnapshot(ep01Entry, 2641, 2800);
    mountScene(
      React.createElement(HomeWorkspace, {
        drives: SAMPLE_5_DRIVES,
        onOpenEntry: () => {},
        onNavigateDir: () => {},
        onToast: () => {},
      })
    );
  },

  renderDriveMountDrawer(opts = {}) {
    window.__PC002_REORDER_CALLS__ = [];
    window.__PC002_DRIVES_CHANGED__ = [];
    const initDrives = opts.drives ?? SAMPLE_5_DRIVES;
    window.__PC002_STATE__.mountState.drives = initDrives.slice();
    if (opts.clearCollapsePref) {
      localStorage.removeItem("cg_settings_mounted_drives_collapsed");
    }
    function DrawerHost() {
      const [drives, setDrives] = useState(initDrives);
      return React.createElement(
        "div",
        { className: "p-6 max-w-2xl mx-auto" },
        React.createElement(DriveMountDrawer, {
          open: true,
          embedded: true,
          initialBrand: opts.initialBrand || "gdrive",
          drives,
          engineStatus: {
            state: "running",
            google_drive: { reachable: true, pill_text: "Google 已连通", latency_ms: 88 },
            standby_drives: [],
          },
          onClose: () => {},
          onMounted: (m) => setDrives((prev) => [...prev, m]),
          onDrivesChanged: (next) => {
            window.__PC002_DRIVES_CHANGED__.push(next);
            setDrives(next);
          },
          onReorderDrives: (ordered) => {
            window.__PC002_REORDER_CALLS__.push(ordered);
            const map = new Map(drives.map((d) => [d.mount_path, d]));
            setDrives(ordered.map((p) => map.get(p)).filter(Boolean));
          },
          onRefreshProbe: async () => {},
          onToast: () => {},
        })
      );
    }
    mountScene(React.createElement(DrawerHost));
  },

  renderDevicesSection(customFolders = [], keySuffix = "a") {
    const base = [
      { mount_path: "/local/C盘", local_path: "C:\\\\", name: "本地磁盘 (C:)", enabled: true },
      { mount_path: "/local/D盘", local_path: "D:\\\\", name: "本地磁盘 (D:)", enabled: true },
      { mount_path: "/local/E盘", local_path: "E:\\\\", name: "本地磁盘 (E:)", enabled: true },
      { mount_path: "/local/F盘", local_path: "F:\\\\", name: "本地磁盘 (F:)", enabled: true },
      { mount_path: "/local/G盘", local_path: "G:\\\\", name: "本地磁盘 (G:)", enabled: true },
      { mount_path: "/local/H盘", local_path: "H:\\\\", name: "本地磁盘 (H:)", enabled: true },
      ...customFolders,
    ];
    window.__PC002_STATE__.mountState.localEntries = base;
    mountScene(
      React.createElement(
        "div",
        { className: "p-6 max-w-2xl mx-auto" },
        React.createElement(DevicesSettingsSection, {
          key: "dev-" + keySuffix,
          onStatusUpdated: () => {},
          onDevicesChanged: async () => {},
          onToast: () => {},
        })
      )
    );
  },

  renderSidebarAndNavUi() {
    window.__PC002_SIDEBAR_SELECTED__ = [];
    window.__PC002_SIDEBAR_REORDERED__ = [];
    const tabs = [
      { key: "all", label: "首页", mobileLabel: "首页", rootPath: "/" },
      { key: "/aliyun", label: "阿里云盘", mobileLabel: "阿里", rootPath: "/aliyun", driveKind: "aliyun" },
      { key: "/quark", label: "夸克网盘", mobileLabel: "夸克", rootPath: "/quark", driveKind: "quark" },
      { key: "/gdrive", label: "Google Drive", mobileLabel: "Google", rootPath: "/gdrive", driveKind: "gdrive" },
    ];
    function ShellHost() {
      const [collapsed, setCollapsed] = useState(false);
      const [activeTab, setActiveTab] = useState("/quark");
      const [curTabs, setCurTabs] = useState(tabs);
      const dRef = useRef(null);
      const mRef = useRef(null);
      return React.createElement(
        "div",
        { className: "flex h-screen w-screen overflow-hidden bg-[#f4f6fb]" },
        React.createElement(DesktopSidebar, {
          visibleDriveTabs: curTabs,
          activeTab,
          drives: SAMPLE_5_DRIVES.slice(0, 3),
          engineStatus: { state: "running", google_drive: { reachable: true, pill_text: "Google 已连通", latency_ms: 88 }, standby_drives: [] },
          probingVpn: false,
          gdriveOk: true,
          hasConfiguredGdrive: true,
          isAndroidApp: false,
          localPermissionGranted: true,
          computerConfigured: false,
          stagingCount: 0,
          collapsed,
          sidebarWidth: 252,
          onPreviewSidebarWidth: () => {},
          onCommitSidebarWidth: () => {},
          onResetSidebarWidth: () => {},
          onToggleCollapse: () => setCollapsed((v) => !v),
          onSelectDriveTab: (tab) => {
            window.__PC002_SIDEBAR_SELECTED__.push(tab);
            setActiveTab(tab);
          },
          onReorderDrives: (ordered) => {
            window.__PC002_SIDEBAR_REORDERED__.push(ordered);
            const home = curTabs[0];
            const map = new Map(curTabs.slice(1).map((t) => [t.rootPath, t]));
            setCurTabs([home, ...ordered.map((p) => map.get(p)).filter(Boolean)]);
          },
          onPrefetchDir: () => {},
          onOpenSettings: () => openSettingsModal("drives"),
          onOpenDriveSettings: () => openSettingsModal("drives"),
          onToggleBasket: () => {},
          onRefreshProbe: () => {},
        }),
        React.createElement(
          "div",
          { className: "flex-1 flex flex-col min-w-0" },
          React.createElement(WorkspaceHeader, {
            currentPath: "/",
            currentHeaderTitle: "",
            isDriveRootOrHome: true,
            breadcrumbs: [],
            visibleDriveTabs: curTabs,
            activeTab,
            activeTabIndex: 1,
            drives: SAMPLE_5_DRIVES.slice(0, 3),
            engineStatus: null,
            displayedCount: 0,
            selectableCount: 0,
            showWelcomeOnboarding: false,
            unmountedBrand: null,
            hasConfiguredGdrive: true,
            gdriveOk: true,
            probingVpn: false,
            isAndroidApp: false,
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
            onOpenSettings: () => {},
            onOpenRightDrawer: () => openRightDrawer(),
            desktopSidebarCollapsed: collapsed,
            onToggleDesktopSidebar: () => setCollapsed((v) => !v),
            onRefreshProbe: () => {},
            onUploadFiles: () => {},
            onUploadFolders: () => {},
            onOpenMkdir: () => {},
            onCycleSortField: () => {},
            onToggleSortOrder: () => {},
            onToggleSelectionMode: () => {},
            onAddVisibleToBasket: () => {},
            onToggleViewMode: () => {},
          })
        ),
        React.createElement(RightNavDrawer, {
          visibleDriveTabs: curTabs,
          activeTab,
          drives: SAMPLE_5_DRIVES.slice(0, 3),
          hasConfiguredGdrive: true,
          isAndroidApp: false,
          localPermissionGranted: true,
          computerConfigured: false,
          onSelectDriveTab: () => {},
          onPrefetchDir: () => {},
          onOpenDriveSettings: () => {},
          onOpenSettings: () => {},
        }),
        React.createElement(SettingsModal, {
          status: {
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
            proxy: { mode: "auto", effective_url: null, source: "direct" },
            google_drive: { reachable: true, pill_text: "Google 已连通", latency_ms: 80 },
            standby_drives: [],
            ink_color: "#2E1065",
            close_to_tray: true,
            keep_alive_background: true,
            preferences: DEFAULT_PREFS,
            last_error: null,
          },
          drives: SAMPLE_5_DRIVES.slice(0, 3),
          currentPath: "/",
          inkColor: "#2E1065",
          onInkColorChange: () => {},
          onClose: closeSettingsModal,
          onOpenSync: () => {},
          onMountedDrive: () => {},
          onDrivesChanged: () => {},
          onRefreshProbe: async () => {},
          onStatusUpdated: () => {},
          onBridgeUpdated: () => {},
          onDevicesChanged: async () => {},
          onToast: () => {},
        })
      );
    }
    closeSettingsModal();
    closeRightDrawer();
    mountScene(React.createElement(ShellHost));
  },

  openSettingsForBarCheck() {
    openSettingsModal("drives");
  },
  openDrawerForBarCheck() {
    closeSettingsModal();
    openRightDrawer();
  },
  closeOverlays() {
    closeSettingsModal();
    closeRightDrawer();
  },
};
window.__PC002_READY__ = true;
`;
    },
  };
}

describe("PC-BUG-002 真实浏览器端到端回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-002-edge-"));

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
        // wait for browser
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.ok(wsUrl, "未能连接到 Headless Edge CDP 调试端口");

    cdp = await createCdpClient(wsUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_002__.html` });

    let ready = false;
    for (let i = 0; i < 160; i += 1) {
      ready = await cdp.evalAsync(`Boolean(window.__PC002_READY__)`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.equal(
      ready,
      true,
      `测试页面未在超时前初始化完成 (pageErrors=${cdp.pageErrors.join("; ")})`
    );
  });

  after(async () => {
    try {
      await cdp?.send("Browser.close");
    } catch {
      // ignore
    }
    try {
      cdp?.close();
    } catch {
      // ignore
    }
    if (browserProc && browserProc.exitCode === null) {
      try {
        browserProc.kill();
      } catch {
        // ignore
      }
      await Promise.race([
        new Promise((resolve) => browserProc.once("exit", resolve)),
        new Promise((resolve) => setTimeout(resolve, 1500)),
      ]);
    }
    try {
      await viteServer?.close();
    } catch {
      // ignore
    }
    if (userDataDir) {
      try {
        fs.rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 120 });
      } catch {
        // ignore Windows temp profile dir lock
      }
    }
  });

  test("1. 主页仅展示打开观看过的视频，并自动自愈缺失视频封面", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC002_STATE__.invokeLog.length = 0;
        await window.__PC002_API__.renderHomeWithLiveRecordActions();
        await new Promise((r) => setTimeout(r, 420));

        const sections = Array.from(document.querySelectorAll("section"));
        const videoSec = sections.find((s) => s.textContent && s.textContent.includes("最近视频"));
        const filesSec = sections.find((s) => s.textContent && s.textContent.includes("最近文件"));
        const videoCardsText = videoSec ? videoSec.textContent : "";
        const filesAllText = filesSec ? filesSec.textContent : "";

        // 检查最近视频区域中的 <img> 是否通过 fs_get_video_cover_url 自愈成功加载
        const posterImgs = videoSec ? Array.from(videoSec.querySelectorAll("img")) : [];
        const loadedImgs = posterImgs.filter((im) => im.complete && im.naturalWidth > 0).length;
        const coverInvokeCalls = window.__PC002_STATE__.invokeLog.filter(
          (c) => c.cmd === "fs_get_video_cover_url"
        ).length;

        // 切到「已保存」筛选标签，验证未看转存视频在「已保存」标签仍可追溯，不丢记录
        const savedTabBtn = filesSec
          ? Array.from(filesSec.querySelectorAll("button")).find((b) => b.textContent?.trim() === "已保存")
          : null;
        if (savedTabBtn) savedTabBtn.click();
        await new Promise((r) => setTimeout(r, 120));
        const filesSavedText = filesSec ? filesSec.textContent : "";

        // 验证刚保存 1 秒内的视频点开后立即升级为 opened（不被 60s 去重阻挡）
        window.__PC002_API__.recordFileOpened({
          name: "02.mp4",
          full_path: "/quark/drama/02.mp4",
          is_dir: false,
          size: 885000000,
          modified: new Date().toISOString(),
          category: "video",
          thumb: "",
          stream_url: "http://127.0.0.1:5244/d/quark/drama/02.mp4",
        });
        const ep02Now = window.__PC002_API__
          .getRecentActivitySnapshot()
          .find((it) => it.full_path === "/quark/drama/02.mp4");

        return {
          hasWatchedEp01: videoCardsText.includes("01.mp4"),
          hasUnwatchedEp02InVideos: videoCardsText.includes("02.mp4"),
          hasUnwatchedEp08InVideos: videoCardsText.includes("08.mp4"),
          hasCloudUpdateBadgeInVideos: videoCardsText.includes("云端更新"),
          hasUnwatchedEp02InAllFiles: filesAllText.includes("02.mp4"),
          hasDocInAllFiles: filesAllText.includes("handbook.pptx"),
          hasSavedRecordInSavedTab: filesSavedText.includes("02.mp4"),
          coverInvokeCalls,
          loadedImgs,
          ep02OpenedAfterClick: Boolean(ep02Now && window.__PC002_API__.isOpenedOrWatchedVideo(ep02Now)),
        };
      })()
    `);

    assert.equal(res.hasWatchedEp01, true, "观看过的 01.mp4 应显示在主页最近视频");
    assert.equal(res.hasUnwatchedEp02InVideos, false, "未打开看过的 02.mp4 不得出现在主页最近视频");
    assert.equal(res.hasUnwatchedEp08InVideos, false, "未打开看过的 08.mp4 不得出现在主页最近视频");
    assert.equal(res.hasCloudUpdateBadgeInVideos, false, "主页最近视频不应出现未看云端更新卡片");
    assert.equal(res.hasUnwatchedEp02InAllFiles, false, "最近文件·全部不应被批量保存的未看视频淹没");
    assert.equal(res.hasDocInAllFiles, true, "非视频文档仍应正常显示在最近文件");
    assert.equal(res.hasSavedRecordInSavedTab, true, "切到已保存标签应能追溯保存记录");
    assert.ok(res.coverInvokeCalls >= 1, "无缩略图视频卡片应自动调用 fs_get_video_cover_url 自愈封面");
    assert.ok(res.loadedImgs >= 1, "自愈后的视频封面 img 必须成功渲染且 naturalWidth > 0");
    assert.equal(res.ep02OpenedAfterClick, true, "点开刚保存的视频后应立即升级为已观看状态");
  });

  test("2. 支持一次挂载 3 个 Google Drive（互不冲突路径与独立别名）", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC002_STATE__.invokeLog.length = 0;
        window.__PC002_API__.renderDriveMountDrawer({ initialBrand: "gdrive", drives: [] });
        await new Promise((r) => setTimeout(r, 120));

        const batchBtn = document.querySelector('[data-testid="mount-mode-batch"]');
        if (!batchBtn) throw new Error("未找到一次挂多个切换按钮");
        batchBtn.click();
        await new Promise((r) => setTimeout(r, 120));

        const setInput = (selector, val) => {
          const el = document.querySelector(selector);
          if (!el) throw new Error("未找到输入框: " + selector);
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
          setter.call(el, val);
          el.dispatchEvent(new Event("input", { bubbles: true }));
          el.dispatchEvent(new Event("change", { bubbles: true }));
        };

        const rowCount = document.querySelectorAll('[data-testid^="batch-row-cred-"]').length;
        setInput('[data-testid="batch-gdrive-client-id"]', "cid-shared.apps.googleusercontent.com");
        setInput('[data-testid="batch-gdrive-client-secret"]', "fixture-shared-client-secret");

        setInput('[data-testid="batch-row-remark-0"]', "谷歌主力盘");
        setInput('[data-testid="batch-row-cred-0"]', "1//0refresh_token_account_1");
        setInput('[data-testid="batch-row-remark-1"]', "谷歌影视盘");
        setInput('[data-testid="batch-row-cred-1"]', "1//0refresh_token_account_2");
        setInput('[data-testid="batch-row-remark-2"]', "谷歌归档盘");
        setInput('[data-testid="batch-row-cred-2"]', "1//0refresh_token_account_3");

        await new Promise((r) => setTimeout(r, 80));
        const submitBtn = document.querySelector('[data-testid="batch-mount-submit-btn"]');
        submitBtn.click();
        await new Promise((r) => setTimeout(r, 350));

        const mountCalls = window.__PC002_STATE__.invokeLog
          .filter((c) => c.cmd === "mount_gdrive")
          .map((c) => ({
            mount_path: c.payload.input.mount_path,
            remark: c.payload.input.remark,
            refresh_token: c.payload.input.refresh_token,
          }));

        // 验证已有 3 个后再追加 2 个时，路径继续递增不冲突
        const nextPlan = window.__PC002_API__.allocateBatchMountPlan(
          "gdrive",
          window.__PC002_STATE__.mountState.drives,
          [{}, {}]
        );

        return { rowCount, mountCalls, nextPlan };
      })()
    `);

    assert.equal(res.rowCount, 3, "Google Drive 批量挂载模式默认应初始化 3 张账号卡片");
    assert.equal(res.mountCalls.length, 3, "点击一次挂载应向后端发出 3 次 mount_gdrive 调用");
    assert.deepEqual(
      res.mountCalls.map((c) => c.mount_path),
      ["/gdrive", "/gdrive-2", "/gdrive-3"],
      "3 个 Google Drive 应自动分配唯一且互不冲突的挂载路径"
    );
    assert.deepEqual(
      res.mountCalls.map((c) => c.remark),
      ["谷歌主力盘", "谷歌影视盘", "谷歌归档盘"]
    );
    assert.deepEqual(
      res.nextPlan.map((p) => p.mountPath),
      ["/gdrive-4", "/gdrive-5"],
      "已有 3 个后继续批量新增应自动分配 /gdrive-4 与 /gdrive-5"
    );
  });

  test("3. 设置中已挂载网盘支持优雅收起/展开（微标摘要 + 平滑过渡 + 记忆持久化）", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC002_API__.renderDriveMountDrawer({ initialBrand: "aliyun", clearCollapsePref: true });
        await new Promise((r) => setTimeout(r, 120));

        const toggle = document.querySelector('[data-testid="mounted-drives-collapse-toggle"]');
        const body = document.querySelector('[data-testid="mounted-drives-collapse-body"]');
        const initialExpanded = toggle.getAttribute("aria-expanded");
        const initialGridRows = body.style.gridTemplateRows;

        // 点击收起
        toggle.click();
        await new Promise((r) => setTimeout(r, 120));
        const collapsedExpanded = toggle.getAttribute("aria-expanded");
        const collapsedGridRows = body.style.gridTemplateRows;
        const summary = document.querySelector('[data-testid="mounted-drives-collapsed-summary"]');
        const summaryText = summary ? summary.textContent : "";
        const persistedVal = localStorage.getItem("cg_settings_mounted_drives_collapsed");

        // 检查无 backdrop-filter: blur 违规
        const card = toggle.closest("div");
        const backdropVal = getComputedStyle(card).backdropFilter || "";

        // 再次点击展开
        toggle.click();
        await new Promise((r) => setTimeout(r, 120));
        const reopenedExpanded = toggle.getAttribute("aria-expanded");
        const reopenedGridRows = body.style.gridTemplateRows;

        return {
          initialExpanded,
          initialGridRows,
          collapsedExpanded,
          collapsedGridRows,
          summaryText,
          persistedVal,
          backdropVal,
          reopenedExpanded,
          reopenedGridRows,
        };
      })()
    `);

    assert.equal(res.initialExpanded, "true");
    assert.equal(res.initialGridRows, "1fr");
    assert.equal(res.collapsedExpanded, "false");
    assert.equal(res.collapsedGridRows, "0fr");
    assert.ok(res.summaryText.includes("5 个在线"), "收起态应展示精致的在线数量摘要");
    assert.equal(res.persistedVal, "1", "收起状态应持久化写入 localStorage");
    assert.equal(res.backdropVal.includes("blur"), false, "严禁使用 backdrop-filter: blur");
    assert.equal(res.reopenedExpanded, "true");
    assert.equal(res.reopenedGridRows, "1fr");
  });

  test("4. 设置 → 设备去除本机磁盘重复列表，仅保留自定义文件夹", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        // 场景 A：只有 6 个 Windows 本机盘符，无自定义文件夹
        window.__PC002_API__.renderDevicesSection([], "only-drives");
        await new Promise((r) => setTimeout(r, 420));
        const localSecA = Array.from(document.querySelectorAll("section")).find(
          (s) => s.textContent && s.textContent.includes("本地文件")
        );
        const textOnlyDrives = localSecA ? localSecA.textContent || "" : "";

        // 场景 B：额外添加 1 个手动自定义文件夹 D:\\Work
        window.__PC002_API__.renderDevicesSection(
          [{ mount_path: "/local/Work", local_path: "D:\\\\Work", name: "Work", enabled: true }],
          "with-custom"
        );
        await new Promise((r) => setTimeout(r, 420));
        const localSecB = Array.from(document.querySelectorAll("section")).find(
          (s) => s.textContent && s.textContent.includes("本地文件")
        );
        const textWithCustom = localSecB ? localSecB.textContent || "" : "";

        return {
          hasDuplicate6List: textOnlyDrives.includes("已添加的目录") || textOnlyDrives.includes("本地磁盘 (C:)"),
          hasTopDriveCapsules: textOnlyDrives.includes("C:\\\\") && textOnlyDrives.includes("H:\\\\"),
          hasCustomFolderHeader: textWithCustom.includes("已添加的文件夹（1）"),
          hasCustomWorkPath: textWithCustom.includes("D:\\\\Work"),
          stillNoDuplicateDriveRows: !textWithCustom.includes("本地磁盘 (C:)"),
        };
      })()
    `);

    assert.equal(res.hasTopDriveCapsules, true, "上方本机磁盘快捷胶囊应正常展示 C:\\ ~ H:\\");
    assert.equal(res.hasDuplicate6List, false, "下方不得再重复展示已添加的 6 个本机磁盘");
    assert.equal(res.hasCustomFolderHeader, true, "添加自定义文件夹后应展示「已添加的文件夹 (1)」");
    assert.equal(res.hasCustomWorkPath, true, "自定义文件夹路径 D:\\Work 应正确展示");
    assert.equal(res.stillNoDuplicateDriveRows, true, "展示自定义文件夹时依然不重复渲染盘符行");
  });

  test("5. 长按网盘可拖动调整位置，且短按正常切换不误触拖拽", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC002_API__.renderSidebarAndNavUi();
        await new Promise((r) => setTimeout(r, 150));

        const findDriveBtn = (label) =>
          Array.from(document.querySelectorAll("aside button")).find(
            (b) => b.textContent && b.textContent.includes(label)
          );

        const aliBtn = findDriveBtn("阿里云盘");
        if (!aliBtn) throw new Error("未找到侧栏阿里云盘按钮");
        const rect = aliBtn.getBoundingClientRect();

        // A. 普通短按（40ms）-> 仅切换网盘，绝不触发排序
        aliBtn.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerId: 1, pointerType: "mouse", button: 0, clientX: rect.left + 20, clientY: rect.top + 10 }));
        await new Promise((r) => setTimeout(r, 40));
        aliBtn.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, pointerId: 1, pointerType: "mouse", button: 0, clientX: rect.left + 20, clientY: rect.top + 10 }));
        aliBtn.click();
        await new Promise((r) => setTimeout(r, 80));
        const selectedAfterShortClick = window.__PC002_SIDEBAR_SELECTED__.slice();
        const reorderedAfterShortClick = window.__PC002_SIDEBAR_REORDERED__.length;

        // B. 长按（340ms > 280ms 阈值）后向下拖动 115px 越过夸克与 Google Drive -> 松手提交排序
        const rect2 = aliBtn.getBoundingClientRect();
        aliBtn.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerId: 2, pointerType: "mouse", button: 0, clientX: rect2.left + 20, clientY: rect2.top + 12 }));
        await new Promise((r) => setTimeout(r, 340));
        aliBtn.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerId: 2, pointerType: "mouse", button: 0, clientX: rect2.left + 20, clientY: rect2.top + 127 }));
        await new Promise((r) => setTimeout(r, 60));
        aliBtn.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, pointerId: 2, pointerType: "mouse", button: 0, clientX: rect2.left + 20, clientY: rect2.top + 127 }));
        await new Promise((r) => setTimeout(r, 100));

        return {
          selectedAfterShortClick,
          reorderedAfterShortClick,
          reorderedCalls: window.__PC002_SIDEBAR_REORDERED__,
        };
      })()
    `);

    assert.deepEqual(res.selectedAfterShortClick, ["/aliyun"], "普通短按应直接切换至阿里云盘");
    assert.equal(res.reorderedAfterShortClick, 0, "普通短按不应误触发拖拽排序");
    assert.equal(res.reorderedCalls.length, 1, "长按拖动松手应触发一次 onReorderDrives");
    assert.deepEqual(
      res.reorderedCalls[0],
      ["/quark", "/gdrive", "/aliyun"],
      "拖动阿里云盘越过两项后应准确落位至最末"
    );
  });

  test("6. 侧栏收起按钮平滑克制弹性过渡，且全站选中态无左侧竖杠", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC002_API__.renderSidebarAndNavUi();
        await new Promise((r) => setTimeout(r, 150));

        const countLeftAccentBars = () => {
          const allNavBtns = Array.from(document.querySelectorAll("button span"));
          return allNavBtns.filter((el) => {
            if (el.closest('[role="separator"]')) return false;
            const cls = typeof el.className === "string" ? el.className : "";
            return cls.includes("w-[3px]") || (cls.includes("w-0.5") && cls.includes("left-"));
          }).length;
        };

        const barsInDesktopSidebar = countLeftAccentBars();

        // 点击左上角收起侧栏按钮
        const collapseBtn = document.querySelector('button[aria-label="收起侧栏"]');
        if (!collapseBtn) throw new Error("未找到收起侧栏按钮");
        const aside = document.querySelector("aside");
        const beforeCollapsedAttr = aside.getAttribute("data-collapsed");
        const transitionProp = aside.style.transition || "";

        collapseBtn.click();
        await new Promise((r) => setTimeout(r, 340));

        const asideStillMounted = Boolean(document.querySelector("aside"));
        const afterCollapsedAttr = document.querySelector("aside")?.getAttribute("data-collapsed");
        const afterWidth = getComputedStyle(document.querySelector("aside")).width;
        const expandBtnAppeared = Boolean(document.querySelector('button[aria-label="展开左侧导航栏"]'));

        // 检查设置导航与移动端抽屉选中态也零左侧竖杠
        window.__PC002_API__.openSettingsForBarCheck();
        await new Promise((r) => setTimeout(r, 150));
        const barsInSettings = countLeftAccentBars();

        window.__PC002_API__.openDrawerForBarCheck();
        await new Promise((r) => setTimeout(r, 150));
        const barsInMobileDrawer = countLeftAccentBars();
        window.__PC002_API__.closeOverlays();

        return {
          beforeCollapsedAttr,
          afterCollapsedAttr,
          asideStillMounted,
          afterWidth,
          transitionProp,
          expandBtnAppeared,
          barsInDesktopSidebar,
          barsInSettings,
          barsInMobileDrawer,
        };
      })()
    `);

    assert.equal(res.beforeCollapsedAttr, "false");
    assert.equal(res.asideStillMounted, true, "点击收起按钮后侧栏应平滑过渡而非硬卸载");
    assert.equal(res.afterCollapsedAttr, "true");
    assert.equal(res.afterWidth, "0px", "收起后宽度应平滑过渡至 0px");
    assert.ok(
      res.transitionProp.includes("cubic-bezier(0.22, 1.04, 0.36, 1)"),
      "侧栏收起应采用克制自然的微弹性贝塞尔曲线"
    );
    assert.equal(res.expandBtnAppeared, true, "收起后顶栏应弹性嵌入展开左侧导航栏按钮");
    assert.equal(res.barsInDesktopSidebar, 0, "桌面侧栏选中态不得再显示左侧竖杠");
    assert.equal(res.barsInSettings, 0, "设置导航选中态不得再显示左侧竖杠");
    assert.equal(res.barsInMobileDrawer, 0, "移动端抽屉选中态不得再显示左侧竖杠");
    assert.deepEqual(cdp.pageErrors, [], "测试全程页面不得产生未捕获运行时异常");
  });
});
