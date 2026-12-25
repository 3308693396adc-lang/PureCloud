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
    <title>PC-BUG-034 Regression Harness</title>
  </head>
  <body class="cg-canvas-bg cg-text overflow-hidden">
    <div id="root"></div>
    <script>
      window.__PC034_INVOKES__ = [];
      window.__PC034_OPENED_URLS__ = [];
      window.__PC034_TOASTS__ = [];
      window.__PC034_DRIVES__ = [
        { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "已连接", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true, auth_expired: false, modified: "" },
        { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "已连接", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true, auth_expired: false, modified: "" },
        { id: 15, mount_path: "/gdrive166", driver: "GoogleDrive", kind: "gdrive", status: "invalid_grant", status_message: "Google 授权令牌已过期（invalid_grant）：若 Google Cloud 项目的「OAuth 同意屏幕 / Audience」处于「测试 (Testing)」状态，Google 会强制每 7 天吊销令牌。", disabled: false, order: 3, remark: "Google 盘 A", show_on_home: true, auth_expired: true, modified: "" },
        { id: 16, mount_path: "/gdrive214", driver: "GoogleDrive", kind: "gdrive", status: "invalid_grant", status_message: "Google 授权令牌已过期（invalid_grant）", disabled: false, order: 4, remark: "Google 盘 B", show_on_home: true, auth_expired: true, modified: "" },
        { id: 17, mount_path: "/gdrive_net", driver: "GoogleDrive", kind: "gdrive", status: "Post https://www.googleapis.com/oauth2/v4/token: dial tcp: i/o timeout", status_message: "网络波动暂时断连，VPN/代理稳定后将自动重连恢复", disabled: false, order: 5, remark: "Google 盘 C", show_on_home: true, auth_expired: false, modified: "" }
      ];
      window.CloudGlassAndroid = {
        openExternalUrl(url) {
          if (this !== window.CloudGlassAndroid) throw new TypeError("Illegal invocation");
          window.__PC034_OPENED_URLS__.push(url);
          return true;
        },
        copyToClipboard: () => true,
        getSafeAreaInsetsJson() {
          if (this !== window.CloudGlassAndroid) throw new TypeError("Illegal invocation");
          return JSON.stringify({ top: 38, right: 0, bottom: 24, left: 0 });
        },
      };
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC034_INVOKES__.push({ cmd, args });
          if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
          if (cmd === "list_drives") return window.__PC034_DRIVES__;
          if (cmd === "list_driver_templates") return [];
          if (cmd === "baidu_get_auth_status") {
            return { configured: false, nickname: "", vip_label: "", has_bduss: false, has_stoken: false, updated_at: "" };
          }
          if (cmd === "google_drive_reauth_start") {
            return {
              drive_id: args.driveId,
              mount_path: "/gdrive166",
              remark: "Google 盘 A",
              mode: "loopback",
              session: {
                session_id: "sess-reauth-15",
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth?client_id=saved-cid",
                redirect_uri: "http://127.0.0.1:43210/callback",
                port: 43210,
              },
              online_token_url: null,
              message: "已复用既有凭据，等待浏览器确认",
            };
          }
          if (cmd === "google_loopback_poll") {
            return {
              state: "completed",
              refresh_token: "1//0reauth_fresh_token",
              error: null,
              message: "成功获取 Google Drive Refresh Token",
            };
          }
          if (cmd === "google_drive_reauth_complete") {
            window.__PC034_DRIVES__ = window.__PC034_DRIVES__.map((d) =>
              d.id === args.driveId
                ? { ...d, status: "work", auth_expired: false, status_message: "已连接" }
                : d
            );
            return window.__PC034_DRIVES__.find((d) => d.id === args.driveId);
          }
          if (cmd === "mount_gdrive") {
            return {
              id: 25,
              mount_path: args?.input?.mount_path || "/gdrive-4",
              driver: "GoogleDrive",
              kind: "gdrive",
              remark: args?.input?.remark || "Google Drive",
              status: "work",
              disabled: false,
              order: 6,
              modified: "",
              show_on_home: true,
              auth_expired: false,
              status_message: "已连接",
            };
          }
          return null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-034-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { AmbientBackground } from "/src/components/LiquidGlass/AmbientBackground.tsx";
import { SettingsModal } from "/src/components/Settings/SettingsModal.tsx";
import { openSettingsModal, closeSettingsModal } from "/src/utils/uiOverlayStore.ts";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";

applyThemeMode("light");
applyInkColor("#EC4899");

const ENGINE_STATUS = {
  state: "running",
  pid: 1234,
  port: 5244,
  base_url: "http://127.0.0.1:5244",
  app_version: "1.0.3",
  version: "v4.2.9-lite",
  binary_path: "",
  data_dir: "",
  bin_dir: "",
  temp_dir: "",
  webview_dir: "",
  job_object_bound: true,
  zero_appdata_compliant: true,
  admin_authenticated: true,
  mounted_storages_count: 5,
  proxy: {
    mode: "auto",
    effective_proxy: null,
    no_proxy: "localhost,127.0.0.1",
    source_label: "已检测到系统 VPN 隧道",
    system_proxy: { enabled: false, raw_server: "", normalized_url: null, vpn_tun_active: true },
  },
  google_drive: {
    reachable: true,
    latency_ms: 120,
    pill_text: "Google 网络已连通 · 谷歌网盘就绪 (120ms)",
    detail: "ok",
    checked_at: "12:00:00",
  },
  standby_drives: [],
  ink_color: "#EC4899",
  theme_mode: "light",
  frontend_sync_prefs: {},
  close_to_tray: true,
  keep_alive_background: true,
  preferences: {
    default_conflict_policy: "rename",
    auto_clear_completed: false,
    transfer_concurrency: 4,
    file_sort_by: "name",
    file_sort_order: "asc",
    default_video_quality: "best",
    default_video_dir: "",
    startup_behavior: "home",
    startup_custom_path: "",
  },
  last_error: null,
};

function HarnessApp() {
  const [drives, setDrives] = useState(window.__PC034_DRIVES__);
  const [ink, setInk] = useState("#EC4899");

  window.__PC034_API__ = {
    openSettings: (sec = "drives", brand = "aliyun") => openSettingsModal(sec, brand),
    closeSettings: () => closeSettingsModal(),
    setDrives,
  };

  return React.createElement(
    "div",
    { className: "relative flex h-screen w-screen overflow-hidden" },
    React.createElement(AmbientBackground),
    React.createElement(
      "div",
      {
        "data-testid": "underlying-home",
        className: "cg-gpu-layer relative z-10 flex flex-1 flex-col p-4",
      },
      React.createElement("h2", { className: "cg-text font-bold" }, "最近视频 17")
    ),
    React.createElement(SettingsModal, {
      status: ENGINE_STATUS,
      drives,
      currentPath: "/",
      inkColor: ink,
      onInkColorChange: setInk,
      onClose: closeSettingsModal,
      onMountedDrive: () => {},
      onDrivesChanged: (next) => setDrives(next),
      onRefreshProbe: async () => {
        window.__PC034_INVOKES__.push({ cmd: "__refresh_probe_clicked__", args: {} });
      },
      onStatusUpdated: () => {},
      onToast: (msg) => window.__PC034_TOASTS__.push(msg),
    })
  );
}

createRoot(document.getElementById("root")).render(React.createElement(HarnessApp));
`;

let viteServer;
let browserProc;
let cdp;
let userDataDir;

describe("PC-BUG-034: 设置页零闪屏与 Google Drive 长期挂载保活回归", () => {
  before(async () => {
    const vitePort = await findFreePort();
    const debugPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-034-edge-"));

    const harnessPlugin = {
      name: "pc-bug-034-harness",
      resolveId(id) {
        if (id === "/@pc-bug-034-entry.js") return "\0pc-bug-034-entry.js";
        return null;
      },
      load(id) {
        if (id === "\0pc-bug-034-entry.js") return HARNESS_ENTRY_JS;
        return null;
      },
      configureServer(server) {
        server.middlewares.use(async (req, res, next) => {
          if (req.url === "/__pc_bug_034__.html") {
            const html = await server.transformIndexHtml(req.url, HARNESS_HTML);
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
      logLevel: "silent",
      server: { host: "127.0.0.1", port: vitePort, strictPort: true, watch: null },
      plugins: [react(), tailwindcss(), harnessPlugin],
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
        `--remote-debugging-port=${debugPort}`,
        `--user-data-dir=${path.join(userDataDir, "profile")}`,
        "--window-size=390,844",
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    const targets = await waitForJson(`http://127.0.0.1:${debugPort}/json/list`);
    const pageTarget = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl) || targets[0];
    assert.ok(pageTarget, "应成功获取 Headless Edge 页面调试目标");
    cdp = new CdpSession(pageTarget.webSocketDebuggerUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_034__.html` });

    await cdp.evalAsync(`(async () => {
      for (let i = 0; i < 120; i++) {
        if (window.__PC034_API__) return true;
        await new Promise((r) => setTimeout(r, 80));
      }
      throw new Error("Harness 未在超时内挂载");
    })()`);
  });

  after(async () => {
    try {
      cdp?.close();
    } catch {}
    try {
      browserProc?.kill();
    } catch {}
    try {
      await viteServer?.close();
    } catch {}
    try {
      if (userDataDir) fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
  });

  test("1. Android 窄屏打开设置页：首帧直出无骨架跳闪、全程实底不透明且 450ms 后绝不发生合成层降级闪穿", async () => {
    const report = await cdp.evalAsync(`(async () => {
      window.__PC034_INVOKES__.length = 0;
      window.__PC034_API__.openSettings("drives", "aliyun");

      const sampleAt = (label) => {
        const sheet = document.querySelector('[data-testid="settings-modal-sheet"]');
        const header = document.querySelector('[data-testid="settings-modal-header"]');
        const banner = document.querySelector('[data-testid="gdrive-7day-fix-banner"]');
        const tabBtns = [...(header?.querySelectorAll("button[aria-pressed]") || [])];
        const sheetCs = sheet ? getComputedStyle(sheet) : null;
        const headerCs = header ? getComputedStyle(header) : null;
        const headerRect = header ? header.getBoundingClientRect() : null;
        return {
          label,
          sheetPresent: Boolean(sheet),
          headerPresent: Boolean(header),
          bannerPresent: Boolean(banner),
          sheetOpacity: sheetCs?.opacity ?? null,
          sheetBgColor: sheetCs?.backgroundColor ?? null,
          sheetTransform: sheetCs?.transform ?? null,
          sheetIsolation: sheetCs?.isolation ?? null,
          headerOpacity: headerCs?.opacity ?? null,
          headerBgColor: headerCs?.backgroundColor ?? null,
          headerTransform: headerCs?.transform ?? null,
          headerZIndex: headerCs?.zIndex ?? null,
          headerHeight: headerRect ? Math.round(headerRect.height) : 0,
          anyTabHasPcSpring: tabBtns.some((b) => b.classList.contains("pc-spring")),
        };
      };

      // 等待 React 提交首帧后立即采样，并在 16/120/260/460ms 连续采样
      await new Promise((r) => requestAnimationFrame(r));
      const samples = [sampleAt("raf1")];
      for (const waitMs of [20, 120, 260, 480]) {
        await new Promise((r) => setTimeout(r, waitMs));
        samples.push(sampleAt("t+" + waitMs));
      }

      // 主动点击切换分类后才启用 pc-spring 触感反馈
      const appearanceBtn = [...document.querySelectorAll('[data-testid="settings-modal-header"] button')].find(
        (b) => b.textContent?.trim() === "外观"
      );
      appearanceBtn?.click();
      await new Promise((r) => setTimeout(r, 40));
      const afterSwitchHasSpring = [...document.querySelectorAll('[data-testid="settings-modal-header"] button[aria-pressed]')].some(
        (b) => b.classList.contains("pc-spring")
      );

      // 切回网盘页供后续测试使用
      const drivesBtn = [...document.querySelectorAll('[data-testid="settings-modal-header"] button')].find(
        (b) => b.textContent?.trim() === "网盘"
      );
      drivesBtn?.click();
      await new Promise((r) => setTimeout(r, 40));

      const invokedCmds = window.__PC034_INVOKES__.map((x) => x.cmd);
      return { samples, afterSwitchHasSpring, invokedCmds };
    })()`);

    assert.equal(report.samples.length, 5);
    for (const s of report.samples) {
      assert.equal(s.sheetPresent, true, `${s.label}: 设置主体必须存在`);
      assert.equal(s.headerPresent, true, `${s.label}: 设置顶栏必须存在`);
      assert.equal(s.bannerPresent, true, `${s.label}: 首帧即应直出完整内容（禁止 bodyReady 骨架闪烁）`);
      assert.equal(s.sheetOpacity, "1", `${s.label}: 设置主体全程必须不透明，杜绝半透明叠影`);
      assert.equal(s.headerOpacity, "1", `${s.label}: 顶栏全程必须不透明`);
      assert.match(s.sheetBgColor, /^rgb\(/, `${s.label}: 设置主体必须有 100% 不透明 rgb() 实底垫色`);
      assert.match(s.headerBgColor, /^rgb\(/, `${s.label}: 设置顶栏必须有 100% 不透明 rgb() 实底垫色`);
      assert.notEqual(
        s.sheetTransform,
        "none",
        `${s.label}: 设置主体必须保持矩阵合成态而绝不退回 transform: none（防 450ms 降级闪穿）`
      );
      assert.notEqual(
        s.headerTransform,
        "none",
        `${s.label}: 设置顶栏必须处于独立稳态 GPU 合成层`
      );
      assert.equal(s.sheetIsolation, "isolate", `${s.label}: 设置主体需隔离层叠上下文`);
      assert.ok(s.headerHeight >= 60, `${s.label}: 顶栏高度必须稳定可见`);
      assert.equal(s.anyTabHasPcSpring, false, `${s.label}: 首次打开设置不得自动触发 pc-spring 380ms 缩放动画`);
    }
    assert.equal(report.afterSwitchHasSpring, true, "用户主动切换分类后才应启用 pc-spring 反馈");
    assert.equal(
      report.invokedCmds.includes("list_driver_templates"),
      false,
      "打开默认阿里云盘设置页时不得无条件拉取大体积 list_driver_templates"
    );
    assert.equal(
      report.invokedCmds.includes("baidu_get_auth_status"),
      false,
      "打开默认阿里云盘设置页时不得无条件拉取 baidu_get_auth_status"
    );
  });

  test("2. Google Drive 失效诊断引导、一键原地续签与免建项目在线令牌挂载端到端回归", async () => {
    const res = await cdp.evalAsync(`(async () => {
      window.__PC034_INVOKES__.length = 0;
      window.__PC034_OPENED_URLS__.length = 0;

      // 确认已挂载列表默认展开且展示 7 天过期诊断卡
      const collapseToggle = document.querySelector('[data-testid="mounted-drives-collapse-toggle"]');
      if (collapseToggle?.getAttribute("aria-expanded") === "false") {
        collapseToggle.click();
        await new Promise((r) => setTimeout(r, 60));
      }

      const bannerText = document.querySelector('[data-testid="gdrive-7day-fix-banner"]')?.textContent || "";
      document.querySelector('[data-testid="gdrive-banner-publish-btn"]')?.click();
      await new Promise((r) => setTimeout(r, 40));

      // 验证网络瞬断的 /gdrive_net 显示「重连」按钮而非「一键续签」
      const hasReconnectNet = Boolean(document.querySelector('[data-testid="reconnect-gdrive-btn-/gdrive_net"]'));
      const hasReauthNet = Boolean(document.querySelector('[data-testid="reauth-gdrive-btn-/gdrive_net"]'));

      // 点击 /gdrive166 的「一键续签」按钮 -> 后端复用已存凭据启动闭环 -> 自动轮询并调用 google_drive_reauth_complete
      const reauthBtn = document.querySelector('[data-testid="reauth-gdrive-btn-/gdrive166"]');
      const hadReauth166 = Boolean(reauthBtn);
      reauthBtn?.click();
      for (let i = 0; i < 30; i++) {
        if (window.__PC034_INVOKES__.some((x) => x.cmd === "google_drive_reauth_complete")) {
          break;
        }
        await new Promise((r) => setTimeout(r, 120));
      }
      await new Promise((r) => setTimeout(r, 80));
      const reauthStillVisibleAfterHeal = Boolean(
        document.querySelector('[data-testid="reauth-gdrive-btn-/gdrive166"]')
      );

      // 切换到 Google Drive 品牌向导 -> 测试免建项目在线令牌模式 (use_online_api: true)
      document.querySelector('[data-testid="drive-brand-card-gdrive"]')?.click();
      await new Promise((r) => setTimeout(r, 50));
      const hasAudienceGuideInWizard = Boolean(
        document.querySelector('[data-testid="gdrive-open-audience-btn"]')
      );
      document.querySelector('[data-testid="gdrive-mode-online-api"]')?.click();
      await new Promise((r) => setTimeout(r, 50));
      const tokenInput = document.querySelector('[data-testid="gdrive-online-token-input"]');
      const setVal = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setVal.call(tokenInput, "1//0online_api_demo_token");
      tokenInput.dispatchEvent(new Event("input", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 40));

      const mountBtn = [...document.querySelectorAll("button")].find((b) =>
        b.textContent?.includes("立即挂载 Google Drive")
      );
      mountBtn?.click();
      await new Promise((r) => setTimeout(r, 120));

      return {
        bannerText,
        openedUrls: [...window.__PC034_OPENED_URLS__],
        hasReconnectNet,
        hasReauthNet,
        hadReauth166,
        reauthStillVisibleAfterHeal,
        hasAudienceGuideInWizard,
        invokes: [...window.__PC034_INVOKES__],
      };
    })()`);

    assert.match(res.bannerText, /测试 \(Testing\)/);
    assert.match(res.bannerText, /7 天/);
    assert.match(res.bannerText, /Publish App/);
    assert.ok(
      res.openedUrls.includes("https://console.cloud.google.com/auth/audience"),
      "点击发布按钮应直达 Google Cloud Console Audience 发布页"
    );
    assert.equal(res.hasReconnectNet, true, "网络瞬断的 Google Drive 应显示「重连」按钮");
    assert.equal(res.hasReauthNet, false, "非鉴权失效的网络波动盘不应误显示「一键续签」");
    assert.equal(res.hadReauth166, true, "invalid_grant 的 Google Drive 必须显示「一键续签」");
    assert.equal(res.reauthStillVisibleAfterHeal, false, "一键续签恢复在线后应自动移除失效按钮");

    const reauthStartCall = res.invokes.find((x) => x.cmd === "google_drive_reauth_start");
    const reauthCompleteCall = res.invokes.find((x) => x.cmd === "google_drive_reauth_complete");
    assert.equal(reauthStartCall?.args?.driveId, 15);
    assert.equal(reauthCompleteCall?.args?.driveId, 15);
    assert.equal(reauthCompleteCall?.args?.sessionId, "sess-reauth-15");

    assert.equal(res.hasAudienceGuideInWizard, true, "Google Drive 自有客户端向导应包含生产环境发布直达按钮");
    const onlineMountCall = res.invokes.find((x) => x.cmd === "mount_gdrive");
    assert.ok(onlineMountCall, "免建项目在线令牌模式应能直接提交 mount_gdrive");
    assert.equal(onlineMountCall.args.input.use_online_api, true);
    assert.equal(onlineMountCall.args.input.refresh_token, "1//0online_api_demo_token");
    assert.equal(onlineMountCall.args.input.client_id, "");
    assert.equal(onlineMountCall.args.input.client_secret, "");
  });

  test("3. Android 原生 VPN 防抖与代理热重载源码契约校验", () => {
    const vpnKt = fs.readFileSync(
      path.join(
        REPO_ROOT,
        "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/AndroidVpnState.kt"
      ),
      "utf8"
    );
    const svcKt = fs.readFileSync(
      path.join(
        REPO_ROOT,
        "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/OpenListForegroundService.kt"
      ),
      "utf8"
    );
    assert.match(vpnKt, /VPN_DROP_DEBOUNCE_MS/, "AndroidVpnState 必须具备 VPN 瞬断时间戳防抖");
    assert.match(svcKt, /appliedProxyUrl/, "OpenListForegroundService 必须跟踪当前生效代理");
    assert.match(
      svcKt,
      /restartOpenListSubprocessOnly/,
      "系统代理稳定切换后必须热重载 OpenList 子进程"
    );
    assert.deepEqual(cdp.pageErrors, [], "回归测试期间前端不得出现任何未捕获异常");
  });
});
