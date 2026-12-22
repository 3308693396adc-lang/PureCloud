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
    <title>PC-BUG-029 Harness</title>
  </head>
  <body>
    <div id="root"></div>
    <script>
      window.__PC029_INVOKES__ = [];
      window.__PC029_TOASTS__ = [];
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
        unregisterListener: () => {},
      };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC029_INVOKES__.push({ cmd, args });
          return window.__PC029_MOCK_INVOKE__ ? window.__PC029_MOCK_INVOKE__(cmd, args) : null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-029-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React, { Suspense, lazy, useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import LibraryPage from "/src/library/LibraryPage.tsx";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal.tsx";
import { addFiles } from "/src/library/store.ts";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";

const LazyApp = lazy(() => import("/src/App.tsx"));

const DEFAULT_DRIVES = [
  { id: 1, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 1, remark: "夸克网盘", show_on_home: true },
  { id: 2, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 2, remark: "阿里云盘", show_on_home: true },
  { id: 3, mount_path: "/gdrive166", driver: "GoogleDrive", kind: "gdrive", status: "work", status_message: "", disabled: false, order: 3, remark: "person@example.invalid", show_on_home: true },
];

let dirFailBudget = 0;
let createDirShouldFail = false;
let mockDrives = DEFAULT_DRIVES.map((d) => ({ ...d }));

window.__PC029_SET_CONFIG__ = (cfg) => {
  if (typeof cfg.dirFailBudget === "number") dirFailBudget = cfg.dirFailBudget;
  if (typeof cfg.createDirShouldFail === "boolean") createDirShouldFail = cfg.createDirShouldFail;
  if (Array.isArray(cfg.drives)) mockDrives = cfg.drives.map((d) => ({ ...d }));
};

window.__PC029_MOCK_INVOKE__ = async (cmd, args) => {
  if (cmd === "get_engine_status" || cmd === "refresh_network_probe") {
    return {
      state: "running",
      base_url: "http://127.0.0.1:5244",
      version: "OpenList v4.2.9",
      app_version: "1.0.0",
      data_dir: "C:/Fixture/data",
      pid: 1234,
      ink_color: "#4F46E5",
      theme_mode: "light",
      proxy: { mode: "auto", source_label: "系统代理", manual_proxy: "", no_proxy: "" },
      google_drive: { reachable: true, pill_text: "延迟 42ms", latency_ms: 42 },
      preferences: {
        startup_behavior: "custom",
        startup_custom_path: "/gdrive166",
        file_sort_by: "name",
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
  if (cmd === "list_drives") {
    return mockDrives;
  }
  if (cmd === "fs_list_dir") {
    if (dirFailBudget > 0) {
      dirFailBudget -= 1;
      throw new Error("connection reset by peer");
    }
    const p = args?.path || "/";
    if (p === "/gdrive166") {
      return {
        path: "/gdrive166",
        items: [
          { name: "已恢复目录", full_path: "/gdrive166/已恢复目录", is_dir: true, size: 0, modified: "2026-12-17T10:00:00Z", created: "", category: "folder", drive_kind: "gdrive", sign: "", thumb: "", stream_url: "" },
          { name: "演示视频.mp4", full_path: "/gdrive166/演示视频.mp4", is_dir: false, size: 1024000, modified: "2026-12-17T10:00:00Z", created: "", category: "video", drive_kind: "gdrive", sign: "", thumb: "", stream_url: "" },
        ],
        total: 2,
      };
    }
    return { path: p, items: [], total: 0 };
  }
  if (cmd === "fs_create_dir") {
    if (createDirShouldFail) {
      throw new Error("远端网盘权限不足，创建目录失败");
    }
    return { ok: true, full_path: args?.fullPath };
  }
  if (cmd === "video_get_toolchain_status") {
    return { platform: "android", ytdlp_ready: true, ffmpeg_ready: true };
  }
  if (cmd === "video_get_auth_status") {
    return { configured: true, cookie_count: 8, authorized_sites: ["YouTube", "Pornhub"] };
  }
  if (cmd === "baidu_get_auth_status") {
    return { configured: false, nickname: "", vip_label: "", has_bduss: false, has_stoken: false, updated_at: "" };
  }
  if (cmd === "ingest_classify_input") {
    const raw = String(args?.rawInput || "");
    return { kind: "video_url", clean_url: raw, passcode: null };
  }
  if (cmd === "video_inspect_url") {
    return {
      url: args?.url || "https://example.com/watch?v=demo",
      title: "PureCloud 极速测试样片 1080P",
      safe_base_name: "PureCloud_Demo",
      uploader: "PureLab",
      duration_sec: 125,
      thumbnail: null,
      is_direct_media: false,
      toolchain: { platform: "android", ytdlp_ready: true, ffmpeg_ready: true },
      qualities: [
        { id: "best", label: "最高画质", width: 1920, height: 1080, fps: 60 },
        { id: "1080", label: "1080P", width: 1920, height: 1080, fps: 30 },
        { id: "720", label: "720P", width: 1280, height: 720, fps: 30 },
      ],
    };
  }
  if (cmd === "video_submit_ingest") {
    return { task_id: "task-029", message: "已加入队列" };
  }
  if (cmd === "transfer_get_snapshot") {
    return { tasks: [], concurrency: 4 };
  }
  if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") {
    return 1;
  }
  return null;
};

function HarnessApp() {
  const [scene, setScene] = useState("idle");
  const [ingestOpen, setIngestOpen] = useState(false);
  const [drivesState, setDrivesState] = useState(DEFAULT_DRIVES);
  const [currentPath, setCurrentPath] = useState("/quark");

  window.__PC029_API__ = {
    loadAppModule: () => import("/src/App.tsx"),
    setScene: (s) => setScene(s),
    setIngestOpen: (v) => setIngestOpen(Boolean(v)),
    setDrives: (next) => setDrivesState(next.map((d) => ({ ...d }))),
    bumpDrivesRef: () => setDrivesState((prev) => prev.map((d) => ({ ...d }))),
    setCurrentPath: (p) => setCurrentPath(p),
    seedLibrary: async () => {
      const readBooks = [
        { name: "All Code Is Slop (Except Mine) — Lauren Tan, SpaceXSl.en.vtt", full_path: "/quark/All Code Is Slop.en.vtt", category: "document", size: 8200, modified: "2026-12-17", drive_kind: "quark", is_dir: false, created: "", sign: "", thumb: "", stream_url: "" },
        { name: "吞噬星空（全本·1487节）_我吃西红柿.txt", full_path: "/aliyun/吞噬星空.txt", category: "document", size: 6400000, modified: "2026-12-17", drive_kind: "aliyun", is_dir: false, created: "", sign: "", thumb: "", stream_url: "" },
        { name: "毛概2023版.pdf", full_path: "/aliyun/毛概2023版.pdf", category: "document", size: 12400000, modified: "2026-12-17", drive_kind: "aliyun", is_dir: false, created: "", sign: "", thumb: "", stream_url: "" },
        { name: "明朝那些事儿_全七卷_全文.txt", full_path: "/gdrive166/明朝那些事儿.txt", category: "document", size: 5200000, modified: "2026-12-17", drive_kind: "gdrive", is_dir: false, created: "", sign: "", thumb: "", stream_url: "" },
      ];
      const viewItems = [
        ...Array.from({ length: 84 }, (_, idx) => ({
          name: \`三国演义 \${String(idx + 1).padStart(2, "0")} 群雄逐鹿.mp4\`,
          full_path: \`/quark/三国演义 (1994) 4K 修复/三国演义 \${String(idx + 1).padStart(2, "0")}.mp4\`,
          category: "video",
          size: 800_000_000,
          modified: "2026-12-17",
          drive_kind: "quark",
          is_dir: false,
          created: "",
          sign: "",
          thumb: "",
          stream_url: "",
        })),
        { name: "All Code Is Slop (Except Mine) — Lauren Tan, SpaceXSl.ts", full_path: "/gdrive166/All Code Is Slop.ts", category: "video", size: 120_000_000, modified: "2026-12-17", drive_kind: "gdrive", is_dir: false, created: "", sign: "", thumb: "", stream_url: "" },
      ];
      await addFiles([...readBooks, ...viewItems]);
    },
    setTheme: (mode, hex) => {
      applyThemeMode(mode);
      if (hex) applyInkColor(hex);
    },
  };

  if (scene === "full_app") {
    return React.createElement(
      Suspense,
      { fallback: null },
      React.createElement(LazyApp, null)
    );
  }

  return React.createElement(
    "div",
    { className: "min-h-screen p-4", style: { background: "var(--cg-canvas-bg)" } },
    scene === "library_read"
      ? React.createElement(LibraryPage, {
          shelf: "Read",
          query: "",
          drives: drivesState,
          open: () => {},
          toast: (m) => window.__PC029_TOASTS__.push(m),
        })
      : null,
    scene === "library_view"
      ? React.createElement(LibraryPage, {
          shelf: "View",
          query: "",
          drives: drivesState,
          open: () => {},
          toast: (m) => window.__PC029_TOASTS__.push(m),
        })
      : null,
    React.createElement(LinkIngestModal, {
      open: ingestOpen,
      currentPath,
      drives: drivesState,
      onClose: () => setIngestOpen(false),
      onDirectoryMutated: () => {},
      onOpenTransferBasket: () => {},
      onToast: (m) => window.__PC029_TOASTS__.push(m),
    })
  );
}

applyThemeMode("light");
applyInkColor("#4F46E5");
createRoot(document.getElementById("root")).render(React.createElement(HarnessApp, null));
`;

describe("PC-BUG-029 弹性下拉、传输提速、封面去遮挡、静默重连与目录记忆回归测试", () => {
  let viteServer;
  let edgeProc;
  let userDataDir;
  let cdp;
  let baseUrl;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-029-edge-"));

    const harnessPlugin = {
      name: "pc-bug-029-harness",
      resolveId(id) {
        if (id === "/@pc-bug-029-entry.js") return "\0pc-bug-029-entry.js";
        return null;
      },
      load(id) {
        if (id === "\0pc-bug-029-entry.js") return HARNESS_ENTRY_JS;
        return null;
      },
      configureServer(srv) {
        srv.middlewares.use(async (req, res, next) => {
          if (req.url === "/pc-bug-029.html") {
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
      server: {
        host: "127.0.0.1",
        port: vitePort,
        strictPort: true,
        watch: null,
      },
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
      width: 412,
      height: 915,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send("Page.navigate", { url: `${baseUrl}/pc-bug-029.html` });

    const ready = await cdp.evalAsync(`
      new Promise((resolve) => {
        const start = Date.now();
        const tick = () => {
          if (window.__PC029_API__) return resolve(true);
          if (Date.now() - start > 15000) return resolve(false);
          setTimeout(tick, 60);
        };
        tick();
      })
    `);
    assert.equal(ready, true, "测试 Harness 启动超时");
  });

  after(async () => {
    try {
      cdp?.close();
    } catch {}
    try {
      edgeProc?.kill("SIGKILL");
    } catch {}
    try {
      await viteServer?.close();
    } catch {}
    try {
      fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
  });

  test("1. 源码契约：弹性下拉、HTTP/1.1 高速传输、封面去遮挡、静默重连与目录保护全部就位", () => {
    const primitives = readRepoFile("src/components/ui/Primitives.tsx");
    assert.match(primitives, /export const SPRING_SELECT_ELASTIC/);
    assert.match(primitives, /export function CgCollapse/);
    assert.match(primitives, /data-cg-select-spring="true"/);
    assert.doesNotMatch(primitives, /backdrop-filter|backdrop-blur/i);

    const mobileEngine = readRepoFile("src-tauri/src/mobile_video_engine.rs");
    assert.match(mobileEngine, /const HLS_DOWNLOAD_CONCURRENCY: usize = 16/);
    assert.match(mobileEngine, /const RANGE_DOWNLOAD_CHUNK_BYTES: u64 = 4 \* 1024 \* 1024/);
    assert.match(mobileEngine, /const RANGE_DOWNLOAD_CONCURRENCY: usize = 12/);
    assert.match(mobileEngine, /fn build_high_throughput_media_client/);
    assert.match(mobileEngine, /\.http1_only\(\)/);

    const gdriveDirect = readRepoFile("src-tauri/src/gdrive_direct.rs");
    assert.match(gdriveDirect, /const GDRIVE_RESUMABLE_CHUNK_BYTES: u64 = 64 \* 1024 \* 1024/);
    assert.match(gdriveDirect, /const STREAM_STEP_BYTES: usize = 1024 \* 1024/);

    const transferRs = readRepoFile("src-tauri/src/transfer.rs");
    assert.match(transferRs, /fn should_wake_standby_for_path/);
    assert.match(transferRs, /try_upload_local_file_to_gdrive_direct/);

    const cloudExport = readRepoFile("src-tauri/src/cloud_export.rs");
    assert.match(cloudExport, /fn build_google_http_client[\s\S]{0,220}\.http1_only\(\)/);

    const appTsx = readRepoFile("src/App.tsx");
    assert.match(appTsx, /maxSilentRetries/);
    assert.match(appTsx, /window\.addEventListener\("online", handleNetworkOnline\)/);

    const viewPlayer = readRepoFile("src/library/ViewVideoPlayer.tsx");
    assert.match(viewPlayer, /silentReconnectCountRef/);
    const webPlayer = readRepoFile("src/components/Preview/VideoPlayerView.tsx");
    assert.match(webPlayer, /silentReconnectCountRef/);
  });

  test("2. 问题三 & 问题一：Read/View 列表与网格封面 100% 零角标遮挡，网盘标移入副标题且卡片菜单具备弹簧动效", async () => {
    await cdp.evalAsync(`(async () => {
      localStorage.setItem("pc.library.layout.Read", "row");
      localStorage.setItem("pc.library.layout.View", "row");
      await window.__PC029_API__.seedLibrary();
      window.__PC029_API__.setScene("library_read");
      await new Promise((r) => setTimeout(r, 250));
    })()`);

    const readCheck = await cdp.evalAsync(`(() => {
      const cards = [...document.querySelectorAll("article")];
      return cards.map((card) => {
        const coverBox = card.querySelector('[data-testid="library-cover-box"]');
        const meta = card.querySelector('[data-testid="library-card-meta"]');
        const badge = meta?.querySelector('[data-testid="library-drive-badge"]');
        const coverRect = coverBox?.getBoundingClientRect();
        const badgeRect = badge?.getBoundingClientRect();
        const coverHasDriveBadge = Boolean(coverBox?.querySelector('[data-testid="library-drive-badge"]'));
        const coverHasTopLeftPill = Boolean(coverBox?.querySelector('.top-2.left-2'));
        const overlapsCover =
          coverRect && badgeRect
            ? !(
                badgeRect.left >= coverRect.right - 1 ||
                badgeRect.right <= coverRect.left + 1 ||
                badgeRect.top >= coverRect.bottom - 1 ||
                badgeRect.bottom <= coverRect.top + 1
              )
            : true;
        return { coverHasDriveBadge, coverHasTopLeftPill, hasBadgeInMeta: Boolean(badge), overlapsCover };
      });
    })()`);

    assert.ok(readCheck.length >= 4, `Read 卡片数量不足: ${readCheck.length}`);
    for (const item of readCheck) {
      assert.equal(item.coverHasDriveBadge, false, "Read 封面容器内不应存在网盘标");
      assert.equal(item.coverHasTopLeftPill, false, "Read 封面左上角不应存在遮挡角标");
      assert.equal(item.hasBadgeInMeta, true, "Read 副标题应包含网盘标");
      assert.equal(item.overlapsCover, false, "Read 网盘标与封面不得重叠");
    }

    // 点开 Read 第一张卡片的更多菜单，校验弹簧动效属性
    const moreSpring = await cdp.evalAsync(`(async () => {
      const btn = document.querySelector('button[aria-label^="管理 "]');
      btn.click();
      await new Promise((r) => setTimeout(r, 220));
      const menu = document.querySelector('[data-testid="library-card-more-menu"]');
      return menu ? menu.getAttribute("data-cg-select-spring") : null;
    })()`);
    assert.equal(moreSpring, "true", "书影音卡片更多菜单必须启用弹簧动效");

    // 关菜单截一张干净的 Read 单列图
    await cdp.evalAsync(`(async () => {
      document.querySelector('button[aria-label^="管理 "]')?.click();
      await new Promise((r) => setTimeout(r, 220));
    })()`);
    await cdp.screenshot("02_mobile_read_row_clean_covers.png");

    // 切到 View 列表模式检查 84 集《三国演义》与单视频
    const viewRowCheck = await cdp.evalAsync(`(async () => {
      window.__PC029_API__.setScene("library_view");
      await new Promise((r) => setTimeout(r, 260));
      const cards = [...document.querySelectorAll("article")];
      return cards.map((card) => {
        const coverBox = card.querySelector('[data-testid="library-cover-box"]');
        const meta = card.querySelector('[data-testid="library-card-meta"]');
        const badge = meta?.querySelector('[data-testid="library-drive-badge"]');
        const coverRect = coverBox?.getBoundingClientRect();
        const badgeRect = badge?.getBoundingClientRect();
        const coverText = (coverBox?.textContent || "").trim();
        const metaText = (meta?.textContent || "").trim();
        const overlapsCover =
          coverRect && badgeRect
            ? !(
                badgeRect.left >= coverRect.right - 1 ||
                badgeRect.right <= coverRect.left + 1 ||
                badgeRect.top >= coverRect.bottom - 1 ||
                badgeRect.bottom <= coverRect.top + 1
              )
            : true;
        return {
          coverHasTopLeftPill: Boolean(coverBox?.querySelector('.top-2.left-2')),
          coverHasEpisodePillInRow: /84\s*集/.test(coverText),
          hasBadgeInMeta: Boolean(badge),
          overlapsCover,
          metaText,
        };
      });
    })()`);
    assert.ok(viewRowCheck.length >= 2, `View 列表卡片数量不足: ${viewRowCheck.length}`);
    for (const item of viewRowCheck) {
      assert.equal(item.coverHasTopLeftPill, false, "View 封面左上角不得有网盘标遮挡");
      assert.equal(item.coverHasEpisodePillInRow, false, "View 列表小缩略图不应被 84 集徽标遮挡");
      assert.equal(item.hasBadgeInMeta, true, "View 副标题必须显示网盘标");
      assert.equal(item.overlapsCover, false, "View 网盘标与封面不得重叠");
    }
    assert.ok(
      viewRowCheck.some((x) => x.metaText.includes("84 集")),
      `剧集副标题应展示共 84 集，实际: ${JSON.stringify(viewRowCheck)}`
    );
    await cdp.screenshot("03_mobile_view_row_clean_covers.png");

    // 切到网格模式验证同样无左上角网盘遮挡
    const viewGridCheck = await cdp.evalAsync(`(async () => {
      document.querySelector('button[aria-label="切换到网格"]')?.click();
      await new Promise((r) => setTimeout(r, 220));
      const cards = [...document.querySelectorAll("article")];
      return cards.map((card) => {
        const coverBox = card.querySelector('[data-testid="library-cover-box"]');
        const meta = card.querySelector('[data-testid="library-card-meta"]');
        const badge = meta?.querySelector('[data-testid="library-drive-badge"]');
        return {
          coverHasTopLeftPill: Boolean(coverBox?.querySelector('.top-2.left-2')),
          hasBadgeInMeta: Boolean(badge),
        };
      });
    })()`);
    for (const item of viewGridCheck) {
      assert.equal(item.coverHasTopLeftPill, false, "View 网格封面左上角不得有网盘标遮挡");
      assert.equal(item.hasBadgeInMeta, true, "View 网格副标题应保留网盘标");
    }
    await cdp.screenshot("04_mobile_view_grid_clean_covers.png");
  });

  test("3. 问题一 & 问题五：弹性下拉菜单、保留 /gdrive166 路径（含待机态与 drives 刷新）及新建文件夹防落入根目录", async () => {
    const res = await cdp.evalAsync(`(async () => {
      localStorage.removeItem("cg_ingest_last_target_v1");
      window.__PC029_INVOKES__ = [];
      window.__PC029_TOASTS__ = [];
      window.__PC029_SET_CONFIG__({ createDirShouldFail: false });
      window.__PC029_API__.setCurrentPath("/quark");
      window.__PC029_API__.setIngestOpen(true);
      await new Promise((r) => setTimeout(r, 260));

      // 输入视频链接并点击解析
      const urlInput = document.querySelector('textarea, input[placeholder*="链接"], input[placeholder*="粘贴"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set
        || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter.call(urlInput, "https://example.com/watch?v=demo_029");
      urlInput.dispatchEvent(new Event("input", { bubbles: true }));
      urlInput.dispatchEvent(new Event("change", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 80));

      const resolveBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析");
      resolveBtn.click();
      await new Promise((r) => setTimeout(r, 320));

      // 检验清晰度 CgSelect 弹性下拉菜单
      const qualTrigger = document.querySelector('[data-cg-select-trigger="true"]');
      qualTrigger.click();
      await new Promise((r) => setTimeout(r, 260));
      const selectMenu = document.querySelector('[data-cg-select-menu="true"]');
      const springAttr = selectMenu?.getAttribute("data-cg-select-spring");
      const menuBackdrop = selectMenu ? getComputedStyle(selectMenu).backdropFilter : "";
      return { springAttr, menuBackdrop };
    })()`);

    assert.equal(res.springAttr, "true", "CgSelect 菜单必须启用弹簧弹性过渡标记");
    assert.ok(!res.menuBackdrop || res.menuBackdrop === "none", "下拉菜单严禁使用 backdrop-filter");
    await cdp.screenshot("01_mobile_spring_select.png");

    // 选盘为 /gdrive166，模拟后台 drives 轮询刷新数组引用，并校验路径不被重置，接着直接新建文件夹点「保存」
    const saveFlow = await cdp.evalAsync(`(async () => {
      // 关闭清晰度下拉
      document.querySelector('[data-cg-select-option="1080"]')?.click();
      await new Promise((r) => setTimeout(r, 220));

      // 展开目录选择器，校验 CgCollapse 弹簧属性
      document.querySelector('[data-testid="ingest-pick-dir-btn"]')?.click();
      await new Promise((r) => setTimeout(r, 260));
      const pickerCollapse = document.querySelector('[data-testid="ingest-folder-picker"]')?.closest('[data-cg-collapse-spring="true"]');

      // 通过下拉选盘切换到 /gdrive166
      const driveSelect = document.querySelector('select[data-testid="ingest-drive-select"]');
      const selSet = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set;
      selSet.call(driveSelect, "/gdrive166");
      driveSelect.dispatchEvent(new Event("change", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 260));

      // 模拟后台 drives 轮询触发父组件传入新数组引用
      window.__PC029_API__.bumpDrivesRef();
      await new Promise((r) => setTimeout(r, 150));
      const targetAfterDrivesRefresh = document.querySelector('[data-testid="ingest-target-dir-input"]')?.value;

      // 点「新建」，输入子文件夹名称后不点右侧小「创建」，直接点底部大「保存」
      const newBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === "新建");
      newBtn.click();
      await new Promise((r) => setTimeout(r, 220));
      const folderInput = document.querySelector('[data-testid="ingest-new-folder-input"]');
      const inpSet = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      inpSet.call(folderInput, "精选合集");
      folderInput.dispatchEvent(new Event("input", { bubbles: true }));
      folderInput.dispatchEvent(new Event("change", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 100));

      return {
        hasPickerCollapseSpring: Boolean(pickerCollapse),
        targetAfterDrivesRefresh,
      };
    })()`);

    assert.equal(saveFlow.hasPickerCollapseSpring, true, "目录选择器必须具备 CgCollapse 弹簧展开过渡");
    assert.equal(saveFlow.targetAfterDrivesRefresh, "/gdrive166", "后台刷新 drives 绝不能覆盖用户已选的 /gdrive166");
    await cdp.screenshot("05_mobile_ingest_new_folder_and_gdrive166.png");

    // 真正点击底部保存按钮，验证先建目录再提交到 /gdrive166/精选合集，且重开后（即使 /gdrive166 处于临时待机 disabled=true）依然保留该路径！
    const submitAndReopen = await cdp.evalAsync(`(async () => {
      window.__PC029_INVOKES__ = [];
      const saveBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim().startsWith("保存"));
      saveBtn.click();
      await new Promise((r) => setTimeout(r, 320));
      const firstInvokes = window.__PC029_INVOKES__.slice();

      // 模拟 /gdrive166 进入临时 VPN 待机保护态 (disabled: true)，再从 /quark 目录重新打开弹窗
      window.__PC029_API__.setCurrentPath("/quark");
      window.__PC029_API__.setDrives([
        { id: 1, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 1, remark: "夸克网盘", show_on_home: true },
        { id: 3, mount_path: "/gdrive166", driver: "GoogleDrive", kind: "gdrive", status: "standby", status_message: "", disabled: true, order: 3, remark: "person@example.invalid", show_on_home: true },
      ]);
      await new Promise((r) => setTimeout(r, 120));
      window.__PC029_API__.setIngestOpen(true);
      await new Promise((r) => setTimeout(r, 260));

      // 再解析一条新链接，校验保存路径依然保留 /gdrive166/精选合集
      const urlInput = document.querySelector('textarea, input[placeholder*="链接"], input[placeholder*="粘贴"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set
        || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter.call(urlInput, "https://example.com/watch?v=demo_029_second");
      urlInput.dispatchEvent(new Event("input", { bubbles: true }));
      urlInput.dispatchEvent(new Event("change", { bubbles: true }));
      const resolveBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析");
      resolveBtn.click();
      await new Promise((r) => setTimeout(r, 320));
      const preservedTarget = document.querySelector('[data-testid="ingest-target-dir-input"]')?.value;

      // 场景 5C：若新建文件夹后端报错失败，点保存必须中止，绝不偷偷存进根目录
      window.__PC029_SET_CONFIG__({ createDirShouldFail: true });
      window.__PC029_INVOKES__ = [];
      document.querySelector('[data-testid="ingest-pick-dir-btn"]')?.click();
      await new Promise((r) => setTimeout(r, 220));
      const newBtn2 = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === "新建");
      newBtn2.click();
      await new Promise((r) => setTimeout(r, 160));
      const folderInput2 = document.querySelector('[data-testid="ingest-new-folder-input"]');
      const inpSet = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      inpSet.call(folderInput2, "会失败的目录");
      folderInput2.dispatchEvent(new Event("input", { bubbles: true }));
      const saveBtn2 = [...document.querySelectorAll("button")].find((b) => b.textContent?.trim().startsWith("保存"));
      saveBtn2.click();
      await new Promise((r) => setTimeout(r, 300));
      const failedFlowInvokes = window.__PC029_INVOKES__.slice();

      window.__PC029_API__.setIngestOpen(false);
      return { firstInvokes, preservedTarget, failedFlowInvokes };
    })()`);

    const mkdirCall = submitAndReopen.firstInvokes.find((x) => x.cmd === "fs_create_dir");
    const submitCall = submitAndReopen.firstInvokes.find((x) => x.cmd === "video_submit_ingest");
    assert.equal(mkdirCall?.args?.fullPath, "/gdrive166/精选合集", "点击保存前应自动创建未确认的新建文件夹");
    assert.equal(submitCall?.args?.input?.target_dir, "/gdrive166/精选合集", "提交保存的目标目录必须为新建子文件夹而非根目录");
    assert.equal(submitAndReopen.preservedTarget, "/gdrive166/精选合集", "再次解析新链接必须保留上次保存路径（含待机中的 /gdrive166）");

    const failedMkdir = submitAndReopen.failedFlowInvokes.find((x) => x.cmd === "fs_create_dir");
    const failedSubmit = submitAndReopen.failedFlowInvokes.find((x) => x.cmd === "video_submit_ingest");
    assert.ok(failedMkdir, "失败分支应确实尝试创建目录");
    assert.equal(failedSubmit, undefined, "新建文件夹失败时严禁偷偷提交保存到根目录");
  });

  test("4. 问题四：目录连接偶发中断时自动静默退避刷新恢复，全程零错误页且零提示", async () => {
    const silentResult = await cdp.evalAsync(`(async () => {
      await window.__PC029_API__.loadAppModule();
      window.__PC029_INVOKES__ = [];
      window.__PC029_TOASTS__ = [];
      // 模拟前 2 次 fs_list_dir 均连接中断，第 3 次成功恢复
      window.__PC029_SET_CONFIG__({ dirFailBudget: 2 });
      window.__PC029_API__.setScene("full_app");
      // 冷启动和后台计时器调度也占时间。等待两次重试实际完成，保留失败上限。
      const deadline = performance.now() + 8000;
      while (performance.now() < deadline) {
        const calls = window.__PC029_INVOKES__.filter((x) => x.cmd === "fs_list_dir");
        if (calls.length >= 3 && /已恢复目录|演示视频[.]mp4/.test(document.body.innerText)) break;
        await new Promise((r) => setTimeout(r, 100));
      }
      const bodyText = document.body.innerText || "";
      const listCalls = window.__PC029_INVOKES__.filter((x) => x.cmd === "fs_list_dir");
      const hasErrorPanel = bodyText.includes("无法打开此目录");
      const hasRecoveredItem = bodyText.includes("已恢复目录") || bodyText.includes("演示视频.mp4");
      const toastCount = document.querySelectorAll('[role="status"]').length;
      return {
        listCallCount: listCalls.length,
        hasErrorPanel,
        hasRecoveredItem,
        toastCount,
      };
    })()`);

    assert.ok(
      silentResult.listCallCount >= 3,
      `偶发断连应触发至少 2 次静默自动重试，实际调用次数: ${silentResult.listCallCount}`
    );
    assert.equal(silentResult.hasErrorPanel, false, "静默自愈成功后不应展示无法打开此目录错误页");
    assert.equal(silentResult.hasRecoveredItem, true, "静默自愈后应无声渲染出目录文件");
    assert.equal(silentResult.toastCount, 0, "静默自动刷新不应弹出任何可见提示");
    assert.equal(cdp.pageErrors.length, 0, `页面存在未捕获异常: ${cdp.pageErrors.join("; ")}`);
  });
});
