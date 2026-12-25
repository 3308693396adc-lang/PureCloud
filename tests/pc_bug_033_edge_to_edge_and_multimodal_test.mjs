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
      s.close((err) => (err ? reject(err) : resolve(addr.port)));
    });
    s.on("error", reject);
  });
}

function findBrowser() {
  const candidates = [
    process.env.PURECLOUD_TEST_BROWSER,
    process.env.EDGE_BIN,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  ].filter(Boolean);
  for (const exe of candidates) {
    if (fs.existsSync(exe)) return exe;
  }
  throw new Error("未找到 Edge 或 Chrome 可执行文件");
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
      this.ws.addEventListener("open", () => resolve(), { once: true });
      this.ws.addEventListener("error", (err) => reject(err), { once: true });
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
    <meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover" />
    <title>PC-BUG-033 Regression Harness</title>
  </head>
  <body class="cg-canvas-bg cg-text overflow-hidden">
    <div id="root"></div>
    <script>
      window.__PC033_INVOKES__ = [];
      window.__PC033_TOASTS__ = [];
      window.CloudGlassAndroid = {
        openExternalUrl: () => true,
        copyToClipboard: () => true,
        getSafeAreaInsetsJson() {
          if (this !== window.CloudGlassAndroid) throw new TypeError("Illegal invocation");
          return JSON.stringify({ top: 38, right: 0, bottom: 24, left: 0 });
        },
        syncThemePalette() {
          if (this !== window.CloudGlassAndroid) throw new TypeError("Illegal invocation");
          return true;
        },
      };
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC033_INVOKES__.push({ cmd, args });
          if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
          if (cmd === "video_get_toolchain_status") {
            return { platform: "android", bin_dir: "", ytdlp_ready: false, ffmpeg_ready: false, direct_stream_supported: true };
          }
          if (cmd === "video_get_auth_status") {
            return { configured: false, cookie_count: 0, authorized_sites: [], storage_path: "" };
          }
          if (cmd === "baidu_get_auth_status") {
            return { configured: false, nickname: "", vip_label: "", has_bduss: false, has_stoken: false, updated_at: "" };
          }
          if (cmd === "ingest_classify_input") {
            return {
              kind: "video_url",
              clean_url: String(args?.rawInput || "").trim(),
              passcode: "",
              share_id: "",
              folder_id_hint: null,
              is_overseas: false,
            };
          }
          if (cmd === "video_inspect_url") {
            return {
              url: args?.url || "https://www.xiaohongshu.com/explore/demo123",
              title: "图片加一个视频混排作品",
              safe_base_name: "图片加一个视频混排作品",
              uploader: "作者",
              extractor: "XiaoHongShu",
              duration_secs: null,
              thumbnail: "",
              is_direct_media: false,
              is_overseas: false,
              qualities: [
                { id: "image_1", label: "第 1 项 · 照片", height: 0, estimated_bytes: null, media_kind: "image", thumbnail: null, duration_secs: null },
                { id: "image_2", label: "第 2 项 · 照片", height: 0, estimated_bytes: null, media_kind: "image", thumbnail: null, duration_secs: null },
                { id: "slide_video_3", label: "第 3 项 · 视频 · 1080P", height: 1080, estimated_bytes: 5200000, media_kind: "video", thumbnail: null, duration_secs: 11.0 },
              ],
              toolchain: { platform: "android", bin_dir: "", ytdlp_ready: false, ffmpeg_ready: false, direct_stream_supported: true },
            };
          }
          if (cmd === "video_submit_ingest") {
            return { task_id: "t-033", queue_snapshot: { concurrency_limit: 3, active_count: 1, total_speed_bps: 0, tasks: [] } };
          }
          if (cmd === "update_synced_frontend_prefs") {
            return { state: "running" };
          }
          return null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-033-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { AmbientBackground } from "/src/components/LiquidGlass/AmbientBackground.tsx";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal.tsx";
import { syncAndroidSafeAreaInsetsFromBridge } from "/src/utils/androidBridge.ts";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";

const DRIVES = [
  { id: 1, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 1, remark: "夸克网盘", show_on_home: true },
];

syncAndroidSafeAreaInsetsFromBridge();
applyThemeMode("light");
applyInkColor("#EC4899");

function App() {
  const [ingestOpen, setIngestOpen] = useState(false);

  window.__PC033_API__ = {
    setIngestOpen: (v) => setIngestOpen(Boolean(v)),
    applyThemeMode,
    applyInkColor,
  };

  return React.createElement(
    "div",
    {
      "data-testid": "app-shell",
      className: "cg-canvas-bg cg-text cg-safe-shell relative flex h-full w-full overflow-hidden",
    },
    React.createElement(AmbientBackground, null),
    React.createElement(
      "div",
      { className: "cg-floating-stage relative z-10 flex min-w-0 flex-1 flex-col overflow-hidden" },
      React.createElement(
        "header",
        { "data-testid": "mock-header", className: "px-3.5 pt-2.5 pb-2" },
        React.createElement("button", { type: "button", "data-testid": "menu-btn", className: "liquid-glass h-9 w-9 rounded-full" }, "M")
      )
    ),
    React.createElement(LinkIngestModal, {
      open: ingestOpen,
      currentPath: "/quark",
      drives: DRIVES,
      onClose: () => setIngestOpen(false),
      onDirectoryMutated: () => {},
      onOpenTransferBasket: () => {},
      onToast: (m) => window.__PC033_TOASTS__.push(m),
    })
  );
}

createRoot(document.getElementById("root")).render(React.createElement(App, null));
`;

describe("PC-BUG-033 Android 顶部色差断层根治与多模态图片+视频全链路回归测试", () => {
  let viteServer;
  let browserProc;
  let userDataDir;
  let cdp;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-033-edge-"));

    const harnessPlugin = {
      name: "pc-bug-033-harness",
      resolveId(id) {
        if (id === "/@pc-bug-033-entry.js") return "\0pc-bug-033-entry.js";
        return null;
      },
      load(id) {
        if (id === "\0pc-bug-033-entry.js") return HARNESS_ENTRY_JS;
        return null;
      },
      configureServer(srv) {
        srv.middlewares.use(async (req, res, next) => {
          if (req.url === "/pc-bug-033.html") {
            const html = await srv.transformIndexHtml(req.url, HARNESS_HTML);
            res.statusCode = 200;
            res.setHeader("Content-Type", "text/html; charset=utf-8");
            res.end(html);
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

    browserProc = spawn(
      findBrowser(),
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--no-first-run",
        "--no-default-browser-check",
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${path.join(userDataDir, "profile")}`,
        "--window-size=390,844",
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    const targets = await waitForJson(`http://127.0.0.1:${cdpPort}/json/list`);
    const pageTarget = targets.find((t) => t.type === "page") || targets[0];
    cdp = new CdpSession(pageTarget.webSocketDebuggerUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/pc-bug-033.html` });

    const ready = await cdp.evalAsync(`
      new Promise((resolve) => {
        const start = Date.now();
        const tick = () => {
          if (window.__PC033_API__) return resolve(true);
          if (Date.now() - start > 15000) return resolve(false);
          setTimeout(tick, 60);
        };
        tick();
      })
    `);
    assert.equal(ready, true, "测试页面加载超时");
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    try { browserProc?.kill("SIGKILL"); } catch {}
    try { await viteServer?.close(); } catch {}
    try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
  });

  test("1. Edge-to-Edge 极光底幕从物理 y=0 到 y=844 无缝铺满状态栏与底部导航区，且前景安全区精准避让", async () => {
    const geom = await cdp.evalAsync(`(() => {
      const rootStyle = getComputedStyle(document.documentElement);
      const bg = document.querySelector('[data-testid="ambient-background"]');
      const shell = document.querySelector('[data-testid="app-shell"]');
      const menuBtn = document.querySelector('[data-testid="menu-btn"]');
      const bgRect = bg.getBoundingClientRect();
      const shellStyle = getComputedStyle(shell);
      const menuRect = menuBtn.getBoundingClientRect();
      return {
        edgeFlag: document.documentElement.getAttribute("data-cg-edge-to-edge"),
        safeTopVar: rootStyle.getPropertyValue("--cg-safe-top").trim(),
        safeBottomVar: rootStyle.getPropertyValue("--cg-safe-bottom").trim(),
        bgTop: Math.round(bgRect.top),
        bgBottom: Math.round(bgRect.bottom),
        bgHeight: Math.round(bgRect.height),
        viewportHeight: window.innerHeight,
        shellPaddingTop: shellStyle.paddingTop,
        shellPaddingBottom: shellStyle.paddingBottom,
        menuTop: Math.round(menuRect.top),
      };
    })()`);

    assert.equal(geom.edgeFlag, "1");
    assert.equal(geom.safeTopVar, "38px");
    assert.equal(geom.safeBottomVar, "24px");
    assert.equal(geom.bgTop, 0, "AmbientBackground 必须从屏幕物理顶端 y=0 开始渲染，消除顶部色差条");
    assert.equal(geom.bgBottom, geom.viewportHeight, "AmbientBackground 必须延伸到底部物理边缘");
    assert.equal(geom.shellPaddingTop, "38px", "主界面内容外壳必须下移避让状态栏");
    assert.equal(geom.shellPaddingBottom, "24px", "主界面内容外壳必须上移避让底部手势栏");
    assert.ok(geom.menuTop >= 38, `顶栏菜单按钮不得被状态栏遮挡，实际 top=${geom.menuTop}`);
  });

  test("2. 图片+一个视频混排作品（跨抖音/小红书/X）支持自由勾选并同时按 image 与 hd_video_mp4 提交", async () => {
    const res = await cdp.evalAsync(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      window.__PC033_INVOKES__ = [];
      window.__PC033_TOASTS__ = [];
      window.__PC033_API__.setIngestOpen(true);
      await wait(240);

      const dialog = document.querySelector('[role="dialog"]');
      const dialogStyle = getComputedStyle(dialog);
      const textarea = dialog.querySelector("textarea");
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set
        .call(textarea, "https://www.xiaohongshu.com/explore/demo123");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
      await wait(50);

      [...dialog.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析").click();
      await wait(260);

      // 取消勾选第 2 张照片，保留第 1 张照片 + 第 3 项视频
      dialog.querySelector('[data-testid="ingest-media-item-image_2"]').click();
      await wait(60);
      window.__PC033_INVOKES__ = [];
      const saveBtn = [...dialog.querySelectorAll("button")].find((b) => b.textContent?.trim().startsWith("保存"));
      const footerPaddingBottom = getComputedStyle(saveBtn.closest('.cg-safe-sheet-bottom')).paddingBottom;
      saveBtn.click();
      await wait(260);

      const submits = window.__PC033_INVOKES__
        .filter((x) => x.cmd === "video_submit_ingest")
        .map((x) => [x.args.input.spec, x.args.input.quality_id]);

      return {
        dialogPaddingTop: dialogStyle.paddingTop,
        footerPaddingBottom,
        submits,
        toasts: window.__PC033_TOASTS__.slice(),
      };
    })()`);

    assert.equal(res.dialogPaddingTop, "38px", "弹窗外框必须避让顶部状态栏");
    assert.equal(res.footerPaddingBottom, "36px", "弹窗底栏必须叠加 24px 底部安全区 (12px + 24px = 36px)");
    assert.deepEqual(res.submits, [
      ["image", "image_1"],
      ["hd_video_mp4", "slide_video_3"],
    ]);
    assert.ok(res.toasts.some((t) => t.includes("1 张照片") && t.includes("1 个视频")));
  });

  test("3. Android 原生 Edge-to-Edge 契约与后端跨平台图片保存源码门禁", () => {
    const mainKt = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/MainActivity.kt"),
      "utf8"
    );
    const themesV31 = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/gen/android/app/src/main/res/values-v31/themes.xml"),
      "utf8"
    );
    const ingestRs = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/src/video_ingest.rs"),
      "utf8"
    );
    const indexHtml = fs.readFileSync(path.join(REPO_ROOT, "index.html"), "utf8");

    const onCreateBlock = mainKt.slice(
      mainKt.indexOf("override fun onCreate("),
      mainKt.indexOf("override fun onNewIntent(")
    );
    assert.equal(
      onCreateBlock.includes("v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))"),
      false,
      "MainActivity.onCreate 不得再给 contentRoot 设置顶部/底部系统栏物理 padding，防止把 WebView 极光底幕裁切出顶部色差带"
    );
    assert.ok(onCreateBlock.includes("v.setPadding(0, 0, 0, imeBottomPx)"));
    assert.ok(mainKt.includes("isStatusBarContrastEnforced = false"));
    assert.ok(mainKt.includes("isNavigationBarContrastEnforced = false"));
    assert.ok(mainKt.includes("fun getSafeAreaInsetsJson(): String"));
    assert.ok(mainKt.includes("--cg-safe-top"));
    assert.ok(themesV31.includes("enforceStatusBarContrast"));
    assert.ok(themesV31.includes("windowLayoutInDisplayCutoutMode"));
    assert.ok(indexHtml.includes("getSafeAreaInsetsJson"));
    assert.equal(
      ingestRs.includes("if !is_douyin_video_url(&clean_url)"),
      false,
      "VideoIngestSpec::Image 不得硬编码拦截小红书/X等非抖音多模态图片"
    );
    assert.deepEqual(cdp.pageErrors, [], "回归测试全程不应产生页面异常");
  });

  test("4. 全端 Pure Cloud 品牌治理：PE 发布者、Rust Crate/Lib、OAuth 回调与 Android 零 cloudglass 残留", () => {
    const tauriConf = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, "src-tauri/tauri.conf.json"), "utf8")
    );
    const androidConf = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, "src-tauri/tauri.android.conf.json"), "utf8")
    );
    const pkgJson = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, "package.json"), "utf8"));
    const cargoToml = fs.readFileSync(path.join(REPO_ROOT, "src-tauri/Cargo.toml"), "utf8");
    const storageRs = fs.readFileSync(path.join(REPO_ROOT, "src-tauri/src/storage.rs"), "utf8");
    const manifestXml = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/gen/android/app/src/main/AndroidManifest.xml"),
      "utf8"
    );
    const rustKt = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/generated/Rust.kt"),
      "utf8"
    );
    const fgSvcKt = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/OpenListForegroundService.kt"),
      "utf8"
    );
    const syncModalTsx = fs.readFileSync(
      path.join(REPO_ROOT, "src/components/Sync/SyncModal.tsx"),
      "utf8"
    );

    assert.equal(tauriConf.identifier, "com.cloudglass.app", "不可变身份锁 com.cloudglass.app 必须保留以支持覆盖升级");
    assert.equal(tauriConf.bundle?.publisher, "Pure Cloud", "Windows PE CompanyName 必须为 Pure Cloud 而非 cloudglass");
    assert.equal(androidConf.app?.windows?.[0]?.title, "Pure Cloud");
    assert.equal(pkgJson.name, "purecloud");
    assert.equal(/cloudglass/i.test(pkgJson.description || ""), false);
    assert.match(cargoToml, /^name\s*=\s*"purecloud"/m);
    assert.match(cargoToml, /^name\s*=\s*"purecloud_lib"/m);
    assert.equal(/cloudglass/i.test(cargoToml), false, "Cargo.toml 不得残留 cloudglass");
    assert.ok(storageRs.includes("purecloud://oauth-done"));
    assert.equal(storageRs.includes("cloudglass://oauth-done"), false);
    assert.ok(manifestXml.includes('android:theme="@style/Theme.purecloud"'));
    assert.ok(manifestXml.includes('android:scheme="purecloud" android:host="oauth-done"'));
    assert.ok(rustKt.includes('System.loadLibrary("purecloud_lib")'));
    assert.ok(fgSvcKt.includes('System.loadLibrary("purecloud_lib")'));
    assert.ok(fgSvcKt.includes('CHANNEL_ID = "purecloud_openlist_daemon"'));
    assert.ok(syncModalTsx.includes("/PureCloudBackup"));
    assert.equal(syncModalTsx.includes("/CloudGlassBackup"), false);
  });
});
