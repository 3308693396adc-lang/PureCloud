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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-012 回归测试");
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
    name: "pc-bug-012-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_012__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-012 Link Ingest Minimal UI Regression</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const invokeLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const SAMPLE_DRIVES = [
      { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", remark: "阿里云盘·资源库", status: "work", disabled: false, order: 1, modified: "" },
      { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", remark: "夸克网盘·陌雪", status: "work", disabled: false, order: 2, modified: "" },
      { id: 3, mount_path: "/baidu", driver: "BaiduNetdisk", kind: "baidu", remark: "百度网盘", status: "work", disabled: false, order: 3, modified: "" },
      { id: 4, mount_path: "/gdrive", driver: "GoogleDrive", kind: "gdrive", remark: "Google Drive", status: "work", disabled: false, order: 4, modified: "" },
      { id: 5, mount_path: "/pan123", driver: "123Pan", kind: "pan123", remark: "123云盘", status: "work", disabled: false, order: 5, modified: "" },
      { id: 6, mount_path: "/local/C", driver: "Local", kind: "local", remark: "本地磁盘 (C:)", status: "work", disabled: false, order: 6, modified: "" },
      { id: 7, mount_path: "/local/D", driver: "Local", kind: "local", remark: "本地磁盘 (D:)", status: "work", disabled: false, order: 7, modified: "" },
      { id: 8, mount_path: "/local/E", driver: "Local", kind: "local", remark: "本地磁盘 (E:)", status: "work", disabled: false, order: 8, modified: "" },
      { id: 9, mount_path: "/local/F", driver: "Local", kind: "local", remark: "本地磁盘 (F:)", status: "work", disabled: false, order: 9, modified: "" },
      { id: 10, mount_path: "/local/G", driver: "Local", kind: "local", remark: "本地磁盘 (G:)", status: "work", disabled: false, order: 10, modified: "" },
      { id: 11, mount_path: "/local/H", driver: "Local", kind: "local", remark: "本地磁盘 (H:)", status: "work", disabled: false, order: 11, modified: "" },
    ];
    const state = {
      videoAuth: {
        configured: true,
        cookie_count: 14,
        authorized_sites: ["YouTube", "抖音"],
        storage_path: "F:\\\\Pure series\\\\PureCloud\\\\Release\\\\data\\\\video_cookies.txt",
      },
      baiduAuth: {
        configured: false,
        nickname: "",
        vip_label: "",
        has_bduss: false,
        has_stoken: false,
        updated_at: "",
      },
      dirs: {
        "/gdrive/Pure Series/PureView": [
          { name: "视频", full_path: "/gdrive/Pure Series/PureView/视频", is_dir: true, size: 0, modified: "" },
        ],
        "/quark": [
          { name: "学习资料", full_path: "/quark/学习资料", is_dir: true, size: 0, modified: "" },
          { name: "电影", full_path: "/quark/电影", is_dir: true, size: 0, modified: "" },
        ],
        "/quark/学习资料": [],
      },
      toasts: [],
      basketOpened: 0,
      closed: 0,
    };

    window.__PC012__ = { invokeLog, state, SAMPLE_DRIVES };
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
          if (cmd === "plugin:window|is_maximized") return false;
          return null;
        }
        if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
        if (cmd === "video_get_toolchain_status") {
          return {
            platform: "windows",
            bin_dir: "F:\\\\Pure series\\\\PureCloud\\\\Release\\\\data\\\\bin",
            ytdlp_ready: true,
            ytdlp_path: "yt-dlp.exe",
            ffmpeg_ready: true,
            ffmpeg_path: "ffmpeg.exe",
            direct_stream_supported: true,
          };
        }
        if (cmd === "video_get_auth_status") return state.videoAuth;
        if (cmd === "video_clear_auth_cookies") {
          state.videoAuth = { configured: false, cookie_count: 0, authorized_sites: [], storage_path: "" };
          return state.videoAuth;
        }
        if (cmd === "baidu_get_auth_status") return state.baiduAuth;
        if (cmd === "ingest_classify_input") {
          return {
            kind: "video_url",
            clean_url: payload.rawInput,
            passcode: "",
            share_id: "",
            folder_id_hint: null,
            is_overseas: true,
          };
        }
        if (cmd === "video_inspect_url") {
          return {
            url: payload.url,
            title: "Stanford CS221 | Autumn 2025 | Lecture 1: Course Overview and AI Foundations",
            safe_base_name: "Stanford CS221 Lecture 1",
            uploader: "Stanford Online",
            extractor: "Youtube",
            duration_secs: 3986,
            thumbnail: "",
            is_direct_media: false,
            is_overseas: true,
            qualities: [
              { id: "best", label: "最高画质", height: 9999, estimated_bytes: 368000000 },
              { id: "1080", label: "1080P", height: 1080, estimated_bytes: 368000000 },
              { id: "720", label: "720P", height: 720, estimated_bytes: 145000000 },
              { id: "480", label: "480P", height: 480, estimated_bytes: 78500000 },
              { id: "360", label: "360P", height: 360, estimated_bytes: 73000000 },
            ],
            toolchain: {
              platform: "windows",
              bin_dir: "F:\\\\Pure series\\\\PureCloud\\\\Release\\\\data\\\\bin",
              ytdlp_ready: true,
              ytdlp_path: "yt-dlp.exe",
              ffmpeg_ready: true,
              ffmpeg_path: "ffmpeg.exe",
              direct_stream_supported: true,
            },
          };
        }
        if (cmd === "fs_list_dir") {
          const items = state.dirs[payload.path] || [];
          return { path: payload.path, total: items.length, items };
        }
        if (cmd === "video_submit_ingest") {
          return {
            task_id: "vid-task-1",
            queue_snapshot: { concurrency_limit: 3, active_count: 1, total_speed_bps: 0, tasks: [] },
          };
        }
        if (cmd === "list_drives") return SAMPLE_DRIVES;
        if (cmd === "update_user_preferences") {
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
            mounted_storages_count: 11,
            proxy: { mode: "auto", effective_proxy: null, no_proxy: "", source_label: "直连", system_proxy: { enabled: false, raw_server: "", normalized_url: null } },
            google_drive: { reachable: true, pill_text: "Google 已连接", latency_ms: 20, detail: "", checked_at: "" },
            standby_drives: [],
            ink_color: "#09090B",
            close_to_tray: true,
            keep_alive_background: true,
            preferences: payload.preferences,
            last_error: null,
          };
        }
        return null;
      },
    };
  </script>
  <script type="module" src="/@pc-bug-012-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_012__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-012-entry.js") return "\0pc-bug-012-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-012-entry.js") return null;
      return `
import React from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal";
import { SettingsModal } from "/src/components/Settings/SettingsModal";
import { applyThemeMode, applyInkColor } from "/src/utils/theme";
import { openSettingsModal, closeSettingsModal } from "/src/utils/uiOverlayStore";

applyThemeMode("light");
applyInkColor("#09090B");

const root = createRoot(document.getElementById("root"));
const SAMPLE_STATUS = {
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
  mounted_storages_count: 11,
  proxy: { mode: "auto", effective_proxy: null, no_proxy: "", source_label: "直连", system_proxy: { enabled: false, raw_server: "", normalized_url: null } },
  google_drive: { reachable: true, pill_text: "Google 已连接", latency_ms: 20, detail: "", checked_at: "" },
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
  },
  last_error: null,
};

window.__PC012_API__ = {
  applyThemeMode,
  renderIngest(open = true) {
    closeSettingsModal();
    root.render(
      React.createElement(LinkIngestModal, {
        open,
        currentPath: window.__PC012_CURRENT_PATH__ ?? "/gdrive/Pure Series/PureView",
        drives: window.__PC012__.SAMPLE_DRIVES,
        defaultMediaRoot: "/gdrive/Pure Series/PureView",
        preferences: SAMPLE_STATUS.preferences,
        onClose: () => { window.__PC012__.state.closed += 1; },
        onDirectoryMutated: () => {},
        onOpenTransferBasket: () => { window.__PC012__.state.basketOpened += 1; },
        onToast: (m) => { window.__PC012__.state.toasts.push(m); },
      })
    );
  },
  renderSettingsTransfer() {
    openSettingsModal("transfer");
    root.render(
      React.createElement(SettingsModal, {
        open: true,
        status: SAMPLE_STATUS,
        drives: window.__PC012__.SAMPLE_DRIVES,
        currentPath: "/gdrive/Pure Series/PureView",
        inkColor: "#09090B",
        onInkColorChange: () => {},
        onClose: closeSettingsModal,
        onStatusUpdated: () => {},
        onToast: (m) => { window.__PC012__.state.toasts.push(m); },
      })
    );
  },
};
window.__PC012_READY__ = true;
`;
    },
  };
}

async function settle(ms) {
  await new Promise((r) => setTimeout(r, ms));
}

describe("PC-BUG-012 链接解析紧凑布局（单行操作区 + 清晰度下拉）与默认回到上次导入目录回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-012-edge-"));

    viteServer = await createServer({
      root: REPO_DIR,
      configFile: false,
      cacheDir: path.join(userDataDir, "vite-cache"),
      plugins: [react(), tailwindcss(), buildHarnessPlugin()],
      server: { host: "127.0.0.1", port: vitePort, strictPort: true, watch: null },
      logLevel: "error",
    });
    await viteServer.listen();

    browserProc = spawn(
      findBrowserExecutable(),
      [
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${userDataDir}`,
        "--window-size=390,844",
        `http://127.0.0.1:${vitePort}/__pc_bug_012__.html`,
      ],
      { stdio: "ignore" }
    );

    let targetWs = null;
    for (let i = 0; i < 60 && !targetWs; i++) {
      await settle(150);
      try {
        const pages = await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json();
        targetWs = pages.find((p) => p.type === "page" && p.webSocketDebuggerUrl)?.webSocketDebuggerUrl ?? null;
      } catch {
        // 等待 DevTools 端口就绪
      }
    }
    assert.ok(targetWs, "应成功连接无头浏览器 CDP");
    cdp = await createCdpClient(targetWs);
    await cdp.send("Runtime.enable");
    // 模拟手机竖屏宽度（与用户截图同为约 368~390 CSS px），验证窄屏下操作区仍为单行
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2.5,
      mobile: true,
    });
    for (let i = 0; i < 60; i++) {
      if (await cdp.evalAsync("Boolean(window.__PC012_READY__)")) break;
      await settle(120);
    }
    assert.equal(await cdp.evalAsync("Boolean(window.__PC012_READY__)"), true);
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    try { browserProc?.kill("SIGKILL"); } catch {}
    try { await viteServer?.close(); } catch {}
    try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
  });

  // 页面内通用操作：渲染弹窗、输入链接并解析
  const PAGE_HELPERS = `
    const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
    async function openAndResolve(currentPath) {
      window.__PC012_API__.renderIngest(false);
      await sleep(420);
      window.__PC012_CURRENT_PATH__ = currentPath;
      window.__PC012_API__.renderIngest(true);
      await sleep(260);
      const dialog = document.querySelector('[role="dialog"]');
      const textarea = dialog.querySelector("textarea");
      const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value").set;
      setter.call(textarea, "https://youtu.be/O_zcc6Xl12g");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
      await sleep(60);
      const inspectCalls = () => window.__PC012__.invokeLog.filter((item) => item.cmd === "video_inspect_url").length;
      const previousCalls = inspectCalls();
      Array.from(dialog.querySelectorAll("button")).find((b) => b.textContent.trim() === "解析").click();
      const deadline = Date.now() + 3000;
      const targetSelector = '[data-testid="ingest-target-dir-input"]';
      const qualitySelector = '[data-testid="ingest-quality-select"]';
      while ((inspectCalls() <= previousCalls || !dialog.querySelector(qualitySelector) || !dialog.querySelector(targetSelector)) && Date.now() < deadline) {
        await sleep(30);
      }
      if (inspectCalls() <= previousCalls) throw new Error("未发起本次视频解析");
      const targetBefore = dialog.querySelector(targetSelector)?.value ?? null;
      return { dialog, targetBefore };
    }
  `;

  test("窄屏单行操作区 + 清晰度下拉 + 提交后记住保存目录", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        ${PAGE_HELPERS}
        localStorage.clear();
        window.__PC012__.invokeLog.length = 0;
        const { dialog, targetBefore } = await openAndResolve("/");

        // 1. 提取码 / 链接类型 / 粘贴 / 解析 同一行
        const row = document.querySelector('[data-testid="ingest-input-actions-row"]');
        const rowChildren = row ? Array.from(row.children) : [];
        const rects = rowChildren.map((el) => el.getBoundingClientRect());
        const centers = rects.map((r) => Math.round(r.top + r.height / 2));
        const rowLabels = rowChildren.map((el) => (el.placeholder || el.textContent || "").trim());
        const rowRight = row ? row.getBoundingClientRect().right : 0;
        const maxChildRight = Math.max(...rects.map((r) => r.right));

        // 2. 清晰度为下拉菜单，不再平铺按钮
        const qSelect = document.querySelector('[data-testid="ingest-quality-select"]');
        const qOptions = qSelect ? Array.from(qSelect.options).map((o) => ({ v: o.value, t: o.textContent })) : [];
        const qualityChipButtons = Array.from(dialog.querySelectorAll("button"))
          .map((b) => b.textContent.trim())
          .filter((t) => /^(最高画质|1080P|720P|480P|360P)/.test(t));
        const qRect = qSelect ? qSelect.getBoundingClientRect() : null;
        const selectedBefore = qSelect ? qSelect.value : null;

        const selSetter = Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, "value").set;
        selSetter.call(qSelect, "720");
        qSelect.dispatchEvent(new Event("change", { bubbles: true }));
        await sleep(80);
        const footerText = dialog.innerText;

        // 3. 手动改保存目录并提交
        const dirInput = document.querySelector('[data-testid="ingest-target-dir-input"]');
        const inSetter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
        inSetter.call(dirInput, "/quark/学习资料");
        dirInput.dispatchEvent(new Event("input", { bubbles: true }));
        await sleep(60);
        Array.from(dialog.querySelectorAll("button")).find((b) => b.textContent.trim() === "保存").click();
        await sleep(200);
        const submit = window.__PC012__.invokeLog.find((c) => c.cmd === "video_submit_ingest");
        return {
          targetBefore,
          centers,
          rowLabels,
          rowRight,
          maxChildRight,
          qOptions,
          qualityChipButtons,
          qHeight: qRect ? qRect.height : 0,
          selectedBefore,
          footerText,
          submitInput: submit ? submit.payload.input : null,
          memory: JSON.parse(localStorage.getItem("cg_ingest_last_target_v1") || "null"),
        };
      })()
    `);

    assert.equal(res.targetBefore, "/gdrive/Pure Series/PureView", "首次使用（无记忆）仍回退默认媒体目录");
    assert.equal(res.rowLabels.length, 4, "单行内应依次为：提取码、链接类型、粘贴、解析");
    assert.equal(res.rowLabels[0], "提取码（选填）");
    assert.equal(res.rowLabels[1], "视频链接");
    assert.equal(res.rowLabels[2], "粘贴");
    assert.equal(res.rowLabels[3], "解析");
    const spread = Math.max(...res.centers) - Math.min(...res.centers);
    assert.ok(spread <= 2, `390px 窄屏下四个控件必须同一行（垂直中心差 ${spread}px）`);
    assert.ok(res.maxChildRight <= res.rowRight + 0.5, "单行控件不得溢出卡片");

    assert.deepEqual(
      res.qOptions.map((o) => o.v),
      ["best", "1080", "720", "480", "360"],
      "清晰度下拉应包含全部档位"
    );
    assert.ok(res.qOptions[1].t.includes("1080P") && res.qOptions[1].t.includes("MB"), "选项需展示档位与预估体积");
    assert.deepEqual(res.qualityChipButtons, [], "清晰度不得再平铺为多行按钮");
    assert.ok(res.qHeight > 0 && res.qHeight <= 40, "清晰度下拉应为单行紧凑高度");
    assert.equal(res.selectedBefore, "1080", "默认选中偏好画质 1080P");
    assert.ok(res.footerText.includes("MP4 · 720P"), "切换下拉后底栏摘要同步为 720P");

    assert.ok(res.submitInput, "保存必须发起 video_submit_ingest");
    assert.equal(res.submitInput.quality_id, "720");
    assert.equal(res.submitInput.target_dir, "/quark/学习资料");
    assert.equal(res.memory.last, "/quark/学习资料", "提交成功后记住上次导入目录");
    assert.equal(res.memory.byKind.video_url, "/quark/学习资料");
  });

  test("再次打开默认回到上次导入目录，解析后不被默认 gdrive 目录覆盖；记忆所在网盘未挂载时安全回退", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        ${PAGE_HELPERS}
        const second = await openAndResolve("/");
        const afterResolveSecond = document.querySelector('[data-testid="ingest-target-dir-input"]').value;

        // 当前浏览其它目录时也优先回到上次导入目录
        const third = await openAndResolve("/aliyun");
        const afterResolveThird = document.querySelector('[data-testid="ingest-target-dir-input"]').value;

        localStorage.setItem("cg_ingest_last_target_v1", JSON.stringify({
          last: "/aliyun/最新导入", byKind: { video_url: "/quark/学习资料" }
        }));
        const otherKind = await openAndResolve("/");

        // 记忆指向已不存在的挂载盘 -> 回退默认目录
        localStorage.setItem("cg_ingest_last_target_v1", JSON.stringify({ last: "/onedrive/旧目录", byKind: { video_url: "/onedrive/旧目录" } }));
        const fourth = await openAndResolve("/");
        const afterResolveFourth = document.querySelector('[data-testid="ingest-target-dir-input"]').value;
        return {
          openSecond: second.targetBefore,
          afterResolveSecond,
          openThird: third.targetBefore,
          afterResolveThird,
          latestAcrossKinds: otherKind.targetBefore,
          openFourth: fourth.targetBefore,
          afterResolveFourth,
        };
      })()
    `);

    assert.equal(res.openSecond, "/quark/学习资料", "再次打开应默认上次导入目录，而非 gdrive 默认目录");
    assert.equal(res.afterResolveSecond, "/quark/学习资料", "解析视频后不得被强制改回默认媒体目录");
    assert.equal(res.openThird, "/quark/学习资料");
    assert.equal(res.afterResolveThird, "/quark/学习资料");
    assert.equal(res.latestAcrossKinds, "/aliyun/最新导入", "应使用最近一次导入的目录，即使链接类型不同");
    assert.equal(res.openFourth, "/gdrive/Pure Series/PureView", "记忆目录所在网盘未挂载时回退默认目录");
    assert.equal(res.afterResolveFourth, "/gdrive/Pure Series/PureView");
    assert.deepEqual(cdp.pageErrors, [], "测试全程页面不得产生未捕获异常");
  });
});
