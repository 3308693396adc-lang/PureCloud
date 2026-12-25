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
    } catch {}
  }
}

const HARNESS_HTML = `<!doctype html>
<html lang="zh-CN" data-theme="light">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>PC-BUG-030 Harness</title>
  </head>
  <body>
    <div id="root"></div>
    <script>
      window.__PC030_INVOKES__ = [];
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC030_INVOKES__.push({ cmd, args });
          return window.__PC030_MOCK_INVOKE__ ? window.__PC030_MOCK_INVOKE__(cmd, args) : null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-030-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import App from "/src/App.tsx";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";
import { appendTransferHistory, clearTransferHistory } from "/src/utils/transferHistory.ts";

const DRIVES = [
  { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
  { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘·陌雪", show_on_home: true },
  { id: 3, mount_path: "/gdrive214", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "2147293882adc@gmail.com", show_on_home: true },
];

const GDRIVE_ITEMS = [
  "Pure Series",
  "成人护理学期末复习",
  "护综教材",
  "家教课件",
  "杂事",
  "Google AI Studio",
  "ECMO-RAFT项目",
  "初三数学压轴120题",
  "六校卷子",
  "Colab Notebooks",
  "初中化学《必刷题》",
  "护理学教材",
].map((name, i) => ({
  name,
  full_path: "/gdrive214/" + name,
  is_dir: true,
  size: 0,
  modified: "2026-12-" + String(10 + (i % 8)).padStart(2, "0") + "T12:00:00Z",
  created: "",
  category: "folder",
  drive_kind: "gdrive",
  sign: "",
  thumb: "",
  stream_url: "",
})).concat([
  { name: "PureCloud-android-arm64.apk", full_path: "/gdrive214/PureCloud-android-arm64.apk", is_dir: false, size: 35839152, modified: "2026-12-18T00:39:00Z", created: "", category: "other", drive_kind: "gdrive", sign: "", thumb: "", stream_url: "" },
  { name: "毛概2023版.pdf", full_path: "/gdrive214/毛概2023版.pdf", is_dir: false, size: 123731968, modified: "2026-12-16T10:00:00Z", created: "", category: "document", drive_kind: "gdrive", sign: "", thumb: "", stream_url: "" },
]);

window.__PC030_MOCK_INVOKE__ = async (cmd, args) => {
  if (cmd === "get_engine_status" || cmd === "refresh_network_probe") {
    return {
      state: "running",
      base_url: "http://127.0.0.1:5244",
      version: "OpenList v4.2.9",
      app_version: "1.0.0",
      data_dir: "F:/Pure series/Release/data",
      pid: 1234,
      ink_color: "#10B981",
      theme_mode: "light",
      proxy: { mode: "auto", source_label: "系统代理", manual_proxy: "", no_proxy: "" },
      google_drive: { reachable: true, pill_text: "延迟 38ms", latency_ms: 38 },
      preferences: {
        startup_behavior: "home",
        startup_custom_path: "",
        file_sort_by: "modified",
        file_sort_order: "asc",
        default_conflict_policy: "rename",
        auto_clear_completed: false,
        transfer_concurrency: 4,
        default_video_quality: "1080",
        default_video_dir: "",
      },
      background: { close_to_tray: true, keep_alive_background: true },
    };
  }
  if (cmd === "list_drives") return DRIVES;
  if (cmd === "fs_list_dir") {
    const p = args?.path || "/";
    if (p === "/gdrive214") return { path: "/gdrive214", items: GDRIVE_ITEMS, total: GDRIVE_ITEMS.length };
    if (p === "/aliyun") return { path: "/aliyun", items: GDRIVE_ITEMS.slice(0, 2), total: 2 };
    return { path: p, items: [], total: 0 };
  }
  if (cmd === "unified_sync_discover") {
    return {
      tailscale_running: true,
      tailscale_logged_in: true,
      self_hostname: "purecloud-desktop",
      self_ip: "100.74.84.104",
      tailnet_name: "pure.ts.net",
      connected_peer: {
        hostname: "purecloud-mobile",
        ip: "100.99.188.6",
        online: true,
        is_desktop: false,
      },
      same_account_peers: [
        {
          hostname: "purecloud-mobile",
          ip: "100.99.188.6",
          online: true,
          is_desktop: false,
        },
      ],
      auth_url: "",
    };
  }
  if (cmd === "unified_sync_pull_all") {
    return {
      imported_count: 0,
      synced_cookie_count: 0,
      synced_cookie_sites: [],
      computer_connected: true,
      preferences_synced: false,
    };
  }
  if (cmd === "embedded_tailscale_status") {
    return { running: true, logged_in: true, self_ip: "100.74.84.104", auth_url: "" };
  }
  if (cmd === "staging_list_cloud_copy_jobs") return [];
  if (cmd === "get_transfer_queue") return { concurrency_limit: 4, active_count: 0, total_speed_bps: 0, tasks: [] };
  if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
  return null;
};

window.__PC030_API__ = {
  setTheme: (mode, hex) => {
    applyThemeMode(mode);
    if (hex) applyInkColor(hex);
  },
  seedHistory: () => {
    clearTransferHistory();
    appendTransferHistory({
      id: "hist-1",
      name: "毛概2023版.pdf",
      isDir: false,
      operation: "upload",
      srcLabel: "本地文件",
      dstDir: "/gdrive166/学习资料",
      sizeBytes: 123731968,
      state: "completed",
      finishedAt: Date.now() - 120000,
    });
    appendTransferHistory({
      id: "hist-2",
      name: "家教课件",
      isDir: true,
      operation: "move",
      srcLabel: "/aliyun",
      dstDir: "/gdrive214/归档",
      sizeBytes: 48200000,
      state: "completed",
      finishedAt: Date.now() - 30000,
    });
  },
};

applyThemeMode("light");
applyInkColor("#10B981");
createRoot(document.getElementById("root")).render(React.createElement(App, null));
`;

describe("PC-BUG-030 桌面顶栏与侧栏去冗余、网格文件夹艺术字与弹性切换、中转历史与同步备选回归测试", () => {
  let viteServer;
  let edgeProc;
  let userDataDir;
  let cdp;
  let baseUrl;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-030-edge-"));

    const harnessPlugin = {
      name: "pc-bug-030-harness",
      resolveId(id) {
        if (id === "/@pc-bug-030-entry.js") return "\0pc-bug-030-entry.js";
        return null;
      },
      load(id) {
        if (id === "\0pc-bug-030-entry.js") return HARNESS_ENTRY_JS;
        return null;
      },
      configureServer(srv) {
        srv.middlewares.use(async (req, res, next) => {
          if (req.url === "/pc-bug-030.html") {
            const transformed = await srv.transformIndexHtml(req.url, HARNESS_HTML);
            res.statusCode = 200;
            res.setHeader("Content-Type", "text/html; charset=utf-8");
            res.end(transformed);
            return;
          }
          next();
        });
      },
    };

    viteServer = await createServer({
      root: REPO_ROOT,
      configFile: false,
      cacheDir: path.join(userDataDir, "vite-cache"),
      plugins: [react(), tailwindcss(), harnessPlugin],
      server: { host: "127.0.0.1", port: vitePort, strictPort: true, watch: null },
      logLevel: "silent",
    });
    await viteServer.listen();
    baseUrl = `http://127.0.0.1:${vitePort}`;

    const edgeBin = findEdgeBinary();
    edgeProc = spawn(
      edgeBin,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--no-first-run",
        "--no-default-browser-check",
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${path.join(userDataDir, "profile")}`,
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    const targets = await waitForJson(`http://127.0.0.1:${cdpPort}/json/list`);
    const pageTarget = targets.find((t) => t.type === "page") || targets[0];
    assert.ok(pageTarget?.webSocketDebuggerUrl, "未获取到 Edge CDP 页面目标");

    cdp = new CdpSession(pageTarget.webSocketDebuggerUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 820,
      deviceScaleFactor: 1.5,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `${baseUrl}/pc-bug-030.html` });

    const ready = await cdp.evalAsync(`
      new Promise((resolve) => {
        const start = Date.now();
        const tick = () => {
          if (window.__PC030_API__ && document.querySelector("aside")) return resolve(true);
          if (Date.now() - start > 15000) return resolve(false);
          setTimeout(tick, 60);
        };
        tick();
      })
    `);
    assert.equal(ready, true, "PC-BUG-030 Harness 启动超时");
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    try { edgeProc?.kill("SIGKILL"); } catch {}
    try { await viteServer?.close(); } catch {}
    try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
  });

  test("1. 源码契约：顶栏/侧栏去冗余、纯图标多选、移除首页加号、网格艺术字与弹性切换、中转历史及同步空下拉修复", () => {
    const wh = readRepoFile("src/components/Layout/WorkspaceHeader.tsx");
    assert.doesNotMatch(wh, /title="上传文件"/);
    assert.doesNotMatch(wh, /title="上传文件夹"/);
    assert.doesNotMatch(wh, /title="新建"/);
    assert.doesNotMatch(wh, /title="刷新"/);
    assert.match(wh, /data-testid="desktop-multiselect-btn"/);
    assert.doesNotMatch(wh, /\{selectionMode \? "完成" : "多选"\}/);

    const sb = readRepoFile("src/components/Layout/DesktopSidebar.tsx");
    const topBrandChunk = sb.split("2. 网盘导航主区")[0];
    assert.doesNotMatch(topBrandChunk, /aria-label="设置"/);

    const app = readRepoFile("src/App.tsx");
    assert.match(app, /hiddenOnHome=\{!shelf && currentPath === "\/"\}/);

    const vf = readRepoFile("src/components/Browser/VirtualFileView.tsx");
    assert.match(vf, /data-testid="folder-art-cover"/);
    assert.match(vf, /data-view-mode-spring="list"/);
    assert.match(vf, /data-view-mode-spring="grid"/);
    assert.match(vf, /VIEW_MODE_SPRING/);

    const tb = readRepoFile("src/components/Transfer/TransferBasket.tsx");
    assert.match(tb, /data-testid="transfer-history-toggle"/);
    assert.match(tb, /data-testid="transfer-history-panel"/);

    const ds = readRepoFile("src/library/DeviceSyncCard.tsx");
    assert.match(ds, /\{!manualPaired && \(/);
    assert.doesNotMatch(ds, /const off = link\.mode === "off"/);
  });

  test("2. 真实桌面渲染：首页无加号、侧栏顶部无重复设置、网盘顶栏去 4 按钮且纯图标多选、网格艺术字封面与弹性视图切换", async () => {
    await new Promise((r) => setTimeout(r, 350));

    // 2.1 首页状态检查
    const homeCheck = await cdp.evalAsync(`(() => {
      const fab = document.querySelector('[data-testid="floating-action-fab"]');
      const collapseBtn = document.querySelector('aside button[aria-label="收起侧栏"]');
      const topBarParent = collapseBtn?.parentElement;
      const topBarSettings = topBarParent?.querySelector('button[aria-label="设置"]');
      return {
        hasHomeFab: Boolean(fab),
        hasCollapseBtn: Boolean(collapseBtn),
        hasTopBarSettings: Boolean(topBarSettings),
      };
    })()`);
    assert.equal(homeCheck.hasHomeFab, false, "首页右下角不得显示加号悬浮按钮");
    assert.equal(homeCheck.hasCollapseBtn, true, "侧栏顶部应保留收起侧栏按钮");
    assert.equal(homeCheck.hasTopBarSettings, false, "侧栏折叠按钮右侧不应有多余设置按钮");
    await cdp.screenshot("01_desktop_home_no_fab_clean_sidebar.png");

    // 2.2 进入 Google Drive 目录（列表模式）
    const listCheck = await cdp.evalAsync(`(async () => {
      const driveBtn = [...document.querySelectorAll("aside button")].find((b) =>
        b.textContent?.includes("2147293882adc")
      );
      driveBtn?.click();
      await new Promise((r) => setTimeout(r, 320));
      const headerBtns = [...document.querySelectorAll("header button")];
      const forbiddenTitles = ["上传文件", "上传文件夹", "新建", "刷新"];
      const presentForbidden = headerBtns
        .map((b) => b.getAttribute("title") || "")
        .filter((t) => forbiddenTitles.includes(t));
      const multiBtn = document.querySelector('[data-testid="desktop-multiselect-btn"]');
      const multiText = (multiBtn?.textContent || "").trim();
      const fabInDrive = document.querySelector('[data-testid="floating-action-fab"]');
      const listSpringEl = document.querySelector('[data-view-mode-spring="list"]');
      return {
        presentForbidden,
        hasMultiBtn: Boolean(multiBtn),
        multiText,
        hasFabInDrive: Boolean(fabInDrive),
        hasListSpring: Boolean(listSpringEl),
      };
    })()`);
    assert.deepEqual(listCheck.presentForbidden, [], "网盘顶栏不应再包含上传/传夹/新建/刷新按钮");
    assert.equal(listCheck.hasMultiBtn, true, "网盘顶栏应保留多选图标按钮");
    assert.equal(listCheck.multiText, "", "多选按钮应为纯图标，不得显示文字");
    assert.equal(listCheck.hasFabInDrive, true, "网盘目录内应保留右下角加号快捷操作按钮");
    assert.equal(listCheck.hasListSpring, true, "列表视图应包裹在弹性切换容器中");
    await cdp.screenshot("02_desktop_drive_list_clean_header.png");

    // 2.3 切换到网格视图：验证弹性切换标记 + 12 个文件夹全部使用艺术字封面
    const gridCheck = await cdp.evalAsync(`(async () => {
      const gridBtn = document.querySelector('header button[aria-label="网格视图"]');
      gridBtn?.click();
      await new Promise((r) => setTimeout(r, 360));
      const gridSpringEl = document.querySelector('[data-view-mode-spring="grid"]');
      const artCovers = [...document.querySelectorAll('[data-testid="folder-art-cover"]')].map((el) => ({
        name: el.getAttribute("data-folder-name"),
        text: (el.textContent || "").trim(),
      }));
      return {
        hasGridSpring: Boolean(gridSpringEl),
        artCoverCount: artCovers.length,
        sampleNames: artCovers.slice(0, 4).map((x) => x.name),
      };
    })()`);
    assert.equal(gridCheck.hasGridSpring, true, "网格视图应通过弹性过渡渲染");
    assert.equal(gridCheck.artCoverCount, 12, "网格视图中 12 个文件夹应全部展示艺术字封面");
    assert.ok(gridCheck.sampleNames.includes("Pure Series"), "艺术字封面应包含真实文件夹名称");
    await cdp.screenshot("03_desktop_drive_grid_folder_art.png");

    // 深色主题同步截一张，核对深色网格文件夹艺术字美感
    await cdp.evalAsync(`(async () => {
      window.__PC030_API__.setTheme("dark", "#10B981");
      await new Promise((r) => setTimeout(r, 180));
    })()`);
    await cdp.screenshot("04_desktop_drive_grid_folder_art_dark.png");
    await cdp.evalAsync(`window.__PC030_API__.setTheme("light", "#10B981")`);
  });

  test("3. 中转栏隐蔽历史记录入口：默认隐藏、点开查看过往记录且支持清空", async () => {
    const historyCheck = await cdp.evalAsync(`(async () => {
      window.__PC030_API__.seedHistory();
      const basketNav = [...document.querySelectorAll("aside button")].find((b) =>
        b.textContent?.includes("中转栏")
      );
      basketNav?.click();
      await new Promise((r) => setTimeout(r, 260));

      const hiddenByDefault = !document.querySelector('[data-testid="transfer-history-panel"]');
      const toggleBtn = document.querySelector('[data-testid="transfer-history-toggle"]');
      const toggleText = (toggleBtn?.textContent || "").trim();
      toggleBtn?.click();
      await new Promise((r) => setTimeout(r, 260));

      const rows = [...document.querySelectorAll('[data-testid="transfer-history-row"]')].map(
        (el) => (el.textContent || "").trim()
      );
      return { hiddenByDefault, hasToggle: Boolean(toggleBtn), toggleText, rows };
    })()`);

    assert.equal(historyCheck.hiddenByDefault, true, "中转历史记录默认必须隐藏不抢占主界面");
    assert.equal(historyCheck.hasToggle, true, "中转栏顶栏应提供隐蔽的时钟图标入口");
    assert.equal(historyCheck.toggleText, "", "隐蔽历史入口应为纯小图标按钮不堆砌文字");
    assert.equal(historyCheck.rows.length, 2, "点开历史记录应展示 2 条持久化的过往中转记录");
    assert.ok(historyCheck.rows.some((r) => r.includes("毛概2023版.pdf") && r.includes("/gdrive166/学习资料")));
    assert.ok(historyCheck.rows.some((r) => r.includes("家教课件") && r.includes("/gdrive214/归档")));
    await cdp.screenshot("05_desktop_basket_history_open.png");

    const afterClear = await cdp.evalAsync(`(async () => {
      document.querySelector('[data-testid="transfer-history-clear"]')?.click();
      await new Promise((r) => setTimeout(r, 150));
      const panelText = document.querySelector('[data-testid="transfer-history-panel"]')?.textContent || "";
      // 收起中转栏避免遮挡后续测试
      document.querySelector('[data-staging-bar] button[title="收起"]')?.click();
      await new Promise((r) => setTimeout(r, 200));
      return { panelText };
    })()`);
    assert.ok(afterClear.panelText.includes("暂无历史中转记录"), "清空历史后应展示空态提示");
  });

  test("4. 设置 → 同步：Tailscale 已连接状态下展开「手动设备码 / 局域网备选」必须显示真实配对控件而非空框", async () => {
    const syncRes = await cdp.evalAsync(`(async () => {
      window.__PC030_API__.setTheme("dark", "#10B981");
      const waitForEl = (selector, timeoutMs = 6000) =>
        new Promise((resolve) => {
          const t0 = Date.now();
          const poll = () => {
            const el = document.querySelector(selector);
            if (el) return resolve(el);
            if (Date.now() - t0 > timeoutMs) return resolve(null);
            setTimeout(poll, 60);
          };
          poll();
        });

      const settingsNav = [...document.querySelectorAll("aside button")].find((b) =>
        b.textContent?.trim() === "设置"
      );
      settingsNav?.click();
      await new Promise((r) => setTimeout(r, 260));

      const syncTab = await new Promise((resolve) => {
        const t0 = Date.now();
        const poll = () => {
          const btn = [...document.querySelectorAll("aside nav button")].find((b) =>
            b.textContent?.trim() === "同步"
          );
          if (btn) return resolve(btn);
          if (Date.now() - t0 > 6000) return resolve(null);
          setTimeout(poll, 60);
        };
        poll();
      });
      syncTab?.click();

      const toggle = await waitForEl('[data-testid="sync-manual-fallback-toggle"]', 6000);
      const beforeLabel = (toggle?.textContent || "").trim();
      toggle?.click();
      const panel = await waitForEl('[data-testid="sync-manual-fallback-panel"]', 4000);
      await new Promise((r) => setTimeout(r, 260));

      const afterLabel = (toggle?.textContent || "").trim();
      const rect = panel?.getBoundingClientRect();
      const panelText = (panel?.textContent || "").trim();
      const hasInput = Boolean(panel?.querySelector('input[aria-label="设备码"]'));
      return {
        beforeLabel,
        afterLabel,
        panelHeight: rect?.height || 0,
        panelText,
        hasInput,
      };
    })()`);

    assert.ok(syncRes.beforeLabel.includes("手动设备码 / 局域网备选"));
    assert.ok(syncRes.afterLabel.includes("收起局域网备选"));
    assert.ok(syncRes.panelHeight >= 80, `展开区域高度异常（仍为空框）: ${syncRes.panelHeight}px`);
    assert.ok(syncRes.panelText.includes("生成设备码"), "展开后应显示「生成设备码」按钮");
    assert.ok(syncRes.panelText.includes("扫码与导入"), "展开后应显示「扫码与导入」按钮");
    assert.ok(syncRes.panelText.includes("局域网 6 位码"), "展开后应显示「局域网 6 位码」按钮");
    assert.equal(syncRes.hasInput, true, "展开后应显示设备码输入框");
    await cdp.screenshot("06_desktop_sync_fallback_fixed_dark.png");
    assert.equal(cdp.pageErrors.length, 0, `页面存在未捕获异常: ${cdp.pageErrors.join("; ")}`);
  });
});
