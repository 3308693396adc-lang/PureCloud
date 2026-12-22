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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-007 回归测试");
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
    name: "pc-bug-007-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_007__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-007 Link Ingest Minimal UI Regression</title>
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
        storage_path: "C:\\\\Fixture\\\\data\\\\video_cookies.txt",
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

    window.__PC007__ = { invokeLog, state, SAMPLE_DRIVES };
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
            bin_dir: "C:\\\\Fixture\\\\data\\\\bin",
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
            qualities: payload.url.includes("/note/") ? [
              { id: "image_1", label: "第 1 张", height: 0 },
              { id: "image_2", label: "第 2 张", height: 0 },
            ] : [
              { id: "best", label: "最高画质", height: 9999, estimated_bytes: 368000000 },
              { id: "1080", label: "1080P", height: 1080, estimated_bytes: 368000000 },
              { id: "720", label: "720P", height: 720, estimated_bytes: 145000000 },
              { id: "480", label: "480P", height: 480, estimated_bytes: 78500000 },
              { id: "360", label: "360P", height: 360, estimated_bytes: 73000000 },
            ],
            toolchain: {
              platform: "windows",
              bin_dir: "C:\\\\Fixture\\\\data\\\\bin",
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
  <script type="module" src="/@pc-bug-007-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_007__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-007-entry.js") return "\0pc-bug-007-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-007-entry.js") return null;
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

window.__PC007_API__ = {
  applyThemeMode,
  renderIngest(open = true) {
    closeSettingsModal();
    root.render(
      React.createElement(LinkIngestModal, {
        open,
        currentPath: "/gdrive/Pure Series/PureView",
        drives: window.__PC007__.SAMPLE_DRIVES,
        defaultMediaRoot: "/gdrive/Pure Series/PureView",
        preferences: SAMPLE_STATUS.preferences,
        onClose: () => { window.__PC007__.state.closed += 1; },
        onDirectoryMutated: () => {},
        onOpenTransferBasket: () => { window.__PC007__.state.basketOpened += 1; },
        onToast: (m) => { window.__PC007__.state.toasts.push(m); },
      })
    );
  },
  renderSettingsTransfer() {
    openSettingsModal("transfer");
    root.render(
      React.createElement(SettingsModal, {
        open: true,
        status: SAMPLE_STATUS,
        drives: window.__PC007__.SAMPLE_DRIVES,
        currentPath: "/gdrive/Pure Series/PureView",
        inkColor: "#09090B",
        onInkColorChange: () => {},
        onClose: closeSettingsModal,
        onStatusUpdated: () => {},
        onToast: (m) => { window.__PC007__.state.toasts.push(m); },
      })
    );
  },
};
window.__PC007_READY__ = true;
`;
    },
  };
}

describe("PC-BUG-007 链接解析极简 UI、目录按需选择、倒三角收纳与安全删除同步伴学回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-007-edge-"));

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
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${userDataDir}`,
        "--window-size=1280,900",
        `http://127.0.0.1:${vitePort}/__pc_bug_007__.html`,
      ],
      { stdio: "ignore" }
    );

    let targetWs = null;
    for (let i = 0; i < 60; i++) {
      await new Promise((r) => setTimeout(r, 150));
      try {
        const listResp = await fetch(`http://127.0.0.1:${cdpPort}/json/list`);
        const pages = await listResp.json();
        const page = pages.find((p) => p.type === "page" && p.webSocketDebuggerUrl);
        if (page) {
          targetWs = page.webSocketDebuggerUrl;
          break;
        }
      } catch {
        // 等待 DevTools 端口就绪
      }
    }
    assert.ok(targetWs, "应成功连接无头浏览器 CDP");
    cdp = await createCdpClient(targetWs);
    await cdp.send("Runtime.enable");

    for (let i = 0; i < 60; i++) {
      const ready = await cdp.evalAsync("Boolean(window.__PC007_READY__)");
      if (ready) break;
      await new Promise((r) => setTimeout(r, 120));
    }
    assert.equal(await cdp.evalAsync("Boolean(window.__PC007_READY__)"), true);
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    try { browserProc?.kill("SIGKILL"); } catch {}
    try { await viteServer?.close(); } catch {}
    try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
  });

  test("链接解析弹窗：文案极简、同步伴学已删、目录按需分组选择、倒三角收纳授权与记录", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        localStorage.clear();
        window.__PC007__.invokeLog.length = 0;
        window.__PC007_API__.renderIngest(true);
        await new Promise((r) => setTimeout(r, 260));

        const dialog = document.querySelector('[role="dialog"]');
        const initialText = dialog ? dialog.innerText : "";
        const moreToggle = document.querySelector('[data-testid="ingest-more-toggle"]');
        const initialMoreExpanded = moreToggle?.getAttribute("aria-expanded");
        const initialMorePanelExists = Boolean(document.querySelector('[data-testid="ingest-more-panel"]'));

        // 输入 YouTube 链接并点击解析
        const textarea = dialog.querySelector("textarea");
        const nativeSetter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value").set;
        nativeSetter.call(textarea, "https://youtu.be/yaLEGZuIIgE");
        textarea.dispatchEvent(new Event("input", { bubbles: true }));
        await new Promise((r) => setTimeout(r, 60));

        const resolveBtn = Array.from(dialog.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.trim() === "解析"
        );
        resolveBtn.click();
        await new Promise((r) => setTimeout(r, 260));

        const afterResolveText = dialog.innerText;
        const folderPickerBeforeClick = Boolean(document.querySelector('[data-testid="ingest-folder-picker"]'));

        // 检查明面上是否铺满所有盘符按钮
        const visibleDiskButtonsBefore = Array.from(dialog.querySelectorAll("button"))
          .map((b) => b.textContent?.trim() || "")
          .filter((t) => t.includes("本地磁盘") || t.includes("阿里云盘") || t.includes("123云盘"));

        // 点击「选择目录」展开目录选择器
        document.querySelector('[data-testid="ingest-pick-dir-btn"]').click();
        await new Promise((r) => setTimeout(r, 200));

        const driveSelect = document.querySelector('[data-testid="ingest-drive-select"]');
        const optgroupLabels = driveSelect
          ? Array.from(driveSelect.querySelectorAll("optgroup")).map((g) => g.label)
          : [];
        const optionCount = driveSelect ? driveSelect.querySelectorAll("option").length : 0;

        // 切换到夸克网盘并点击进入子文件夹「学习资料」
        const selectSetter = Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, "value").set;
        selectSetter.call(driveSelect, "/quark");
        driveSelect.dispatchEvent(new Event("change", { bubbles: true }));
        await new Promise((r) => setTimeout(r, 180));

        const pickerTextAfterQuark = document.querySelector('[data-testid="ingest-folder-picker"]')?.innerText || "";
        const studyFolderBtn = Array.from(
          document.querySelectorAll('[data-testid="ingest-folder-picker"] button')
        ).find((b) => b.textContent && b.textContent.includes("学习资料"));
        studyFolderBtn.click();
        await new Promise((r) => setTimeout(r, 180));
        const targetPathAfterPick = document.querySelector('[data-testid="ingest-target-dir-input"]')?.value || "";

        // 展开倒三角「授权与记录」，查看授权、同名策略与解析记录
        moreToggle.click();
        await new Promise((r) => setTimeout(r, 120));
        const morePanel = document.querySelector('[data-testid="ingest-more-panel"]');
        const morePanelText = morePanel ? morePanel.innerText : "";

        // 修改同名文件策略为 overwrite
        const conflictSelect = document.querySelector('[data-testid="ingest-conflict-select"]');
        selectSetter.call(conflictSelect, "overwrite");
        conflictSelect.dispatchEvent(new Event("change", { bubbles: true }));
        await new Promise((r) => setTimeout(r, 80));

        // 提交保存
        const saveBtn = Array.from(dialog.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.trim() === "保存"
        );
        saveBtn.click();
        await new Promise((r) => setTimeout(r, 180));

        const submitCall = window.__PC007__.invokeLog.find((c) => c.cmd === "video_submit_ingest");

        // 清空历史记录测试
        const clearHistBtn = document.querySelector('[data-testid="ingest-clear-history"]');
        const historyHadItemBeforeClear = Boolean(clearHistBtn);
        if (clearHistBtn) {
          clearHistBtn.click();
          await new Promise((r) => setTimeout(r, 80));
        }
        const historyAfterClearText = document.querySelector('[data-testid="ingest-more-panel"]')?.innerText || "";

        return {
          initialText,
          initialMoreExpanded,
          initialMorePanelExists,
          afterResolveText,
          subtitleOptionText: document.querySelector('[data-testid="ingest-save-subtitles"]')?.closest('label')?.innerText.trim(),
          folderPickerBeforeClick,
          visibleDiskButtonsBefore,
          optgroupLabels,
          optionCount,
          pickerTextAfterQuark,
          targetPathAfterPick,
          morePanelText,
          submitInput: submitCall ? submitCall.payload.input : null,
          historyHadItemBeforeClear,
          historyAfterClearText,
        };
      })()
    `);

    // 1. 标题与初始界面极简、授权不摆在明面上
    assert.ok(res.initialText.includes("链接解析"), "弹窗标题应简洁为「链接解析」");
    assert.equal(res.initialText.includes("流式入盘"), false, "不应包含「流式入盘」等高大上词");
    assert.equal(res.initialText.includes("全平台免登录解析"), false, "不应包含冗长平台罗列副标题");
    assert.equal(res.initialText.includes("百度转存授权"), false, "授权按钮不应摆在明面上");
    assert.equal(res.initialText.includes("账号已绑"), false, "账号绑定状态不应摆在明面上");
    assert.equal(res.initialMoreExpanded, "false", "倒三角收纳区默认应为收起状态");
    assert.equal(res.initialMorePanelExists, false, "收起状态下不应渲染授权与记录面板");

    // 2. 解析后：已安全删除同步伴学、文案精简、不铺满所有盘
    assert.equal(res.afterResolveText.includes("伴随学习"), false, "同步伴学选项必须已彻底删除");
    assert.equal(res.subtitleOptionText, "同时保存字幕", "只提供独立的字幕保存选项");
    assert.equal(res.afterResolveText.replace(res.subtitleOptionText, "").includes("字幕"), false, "不应再显示同步伴学相关字幕徽章");
    assert.equal(res.afterResolveText.includes("章节"), false, "不应再显示同步伴学相关章节徽章");
    assert.equal(res.afterResolveText.includes("入盘名"), false, "不应再显示冗余的「入盘名」");
    assert.equal(res.afterResolveText.includes("推荐学习同步"), false, "清晰度标签不应再含「推荐学习同步」");
    assert.equal(res.afterResolveText.includes("标清省流"), false, "清晰度标签不应再含「标清省流」");
    assert.equal(res.afterResolveText.includes("Auto Best MP4"), false, "清晰度标签不应再含英文冗余后缀");
    assert.ok(res.afterResolveText.includes("MP4 视频") && res.afterResolveText.includes("M4A 音频") && res.afterResolveText.includes("MP3 音频"));
    assert.ok(res.afterResolveText.includes("最高画质") && res.afterResolveText.includes("1080P") && res.afterResolveText.includes("720P"));
    assert.equal(res.folderPickerBeforeClick, false, "保存目录浏览器默认应收起，避免占据整屏");
    assert.deepEqual(res.visibleDiskButtonsBefore, [], "明面上严禁把所有网盘与本地磁盘全部平铺显示");

    // 3. 按需展开目录选择器：分组下拉 + 逐级选择，无「选择并进入」多余字样
    assert.deepEqual(res.optgroupLabels, ["网盘", "本地磁盘"], "目录选择器应通过分组下拉框收纳网盘与本地磁盘");
    assert.equal(res.optionCount, 11, "11 个挂载盘应全部收纳在下拉框内供用户按需选择");
    assert.equal(res.pickerTextAfterQuark.includes("选择并进入"), false, "子文件夹行不应包含冗长「选择并进入」文字");
    assert.equal(res.targetPathAfterPick, "/quark/学习资料", "选择子文件夹后保存路径应准确更新");

    // 4. 倒三角展开：可见已授权状态、同名策略和解析记录
    assert.ok(res.morePanelText.includes("YouTube · 抖音"), "倒三角展开后应显示已登录站点状态");
    assert.ok(res.morePanelText.includes("百度网盘授权"), "倒三角展开后应包含百度网盘授权管理");
    assert.ok(res.morePanelText.includes("同名文件处理"), "倒三角展开后应包含同名文件处理");
    assert.ok(res.morePanelText.includes("Stanford CS221"), "倒三角展开后应记录最近解析的链接");
    assert.equal(res.historyHadItemBeforeClear, true, "应显示清空记录按钮");
    assert.ok(res.historyAfterClearText.includes("暂无记录"), "清空记录后应显示暂无记录");

    // 5. 真实提交 IPC 载荷不包含同步伴学字段
    assert.ok(res.submitInput, "点击保存后必须发起 video_submit_ingest IPC 调用");
    assert.equal(res.submitInput.target_dir, "/quark/学习资料");
    assert.equal(res.submitInput.conflict_policy, "overwrite");
    assert.equal(res.submitInput.save_subtitles, true);
    assert.equal("save_companion_metadata" in res.submitInput, false, "提交载荷绝不能包含已删除的 save_companion_metadata");
    assert.equal("preferred_subtitle_langs" in res.submitInput, false, "提交载荷绝不能包含已删除的 preferred_subtitle_langs");
  });

  test("图集不显示视频选项，支持勾选保存全部或单张", async () => {
    const result = await cdp.evalAsync(`
      (async () => {
        const wait = (ms) => new Promise(r => setTimeout(r, ms));
        window.__PC007_API__.renderIngest(false);
        await wait(120);
        window.__PC007_API__.renderIngest(true);
        await wait(280);
        const dialog = document.querySelector('[role="dialog"]');
        const clickPrefix = prefix => Array.from(dialog.querySelectorAll("button"))
          .find(b => b.textContent.trim().startsWith(prefix)).click();
        const field = dialog.querySelector("textarea");
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set
          .call(field, "https://www.douyin.com/note/1000000000000000");
        field.dispatchEvent(new Event("input", { bubbles: true }));
        await wait(100);
        clickPrefix("解析");
        await wait(350);
        const item1 = dialog.querySelector('[data-testid="ingest-media-item-image_1"]');
        const item2 = dialog.querySelector('[data-testid="ingest-media-item-image_2"]');
        const before = [
          item1?.getAttribute("aria-checked") === "true" && item2?.getAttribute("aria-checked") === "true",
          dialog.innerText.includes("图片链接"),
          /MP4 视频|最高画质|清晰度|同时保存字幕/.test(dialog.innerText),
        ];
        window.__PC007__.invokeLog.length = 0;
        clickPrefix("保存");
        await wait(240);
        // 取消勾选第 1 张，仅保留第 2 张再保存
        item1.click();
        await wait(120);
        clickPrefix("保存");
        await wait(220);
        return { before, inputs: window.__PC007__.invokeLog.filter(c => c.cmd === "video_submit_ingest")
          .map(c => [c.payload.input.spec, c.payload.input.quality_id, c.payload.input.save_subtitles]) };
      })()
    `);
    assert.deepEqual(result.before, [true, true, false]);
    assert.deepEqual(result.inputs, [
      ["image", "image_1", false], ["image", "image_2", false], ["image", "image_2", false],
    ]);
  });

  test("设置页传输分区：已删除同步伴学开关、提供账号授权管理，且深色模式零 backdrop-filter", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        window.__PC007_API__.renderSettingsTransfer();
        await new Promise((r) => setTimeout(r, 260));

        // 展开「更多高级设置」确认「同时保存字幕与章节」已彻底删除
        const advBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent && b.textContent.includes("更多高级设置")
        );
        if (advBtn) {
          advBtn.click();
          await new Promise((r) => setTimeout(r, 120));
        }

        const settingsText = document.body.innerText;
        const authSection = document.querySelector('[data-testid="settings-ingest-auth-section"]');
        const authSectionText = authSection ? authSection.innerText : "";

        // 展开设置页视频账号管理面板并确认站点与清除入口可用
        const manageBtn = authSection?.querySelector('[data-testid="toggle-video-auth-panel"]');
        if (manageBtn) {
          manageBtn.click();
          await new Promise((r) => setTimeout(r, 100));
        }
        const expandedAuthText = authSection ? authSection.innerText : "";

        // 切换深色模式验证链接解析弹窗零 backdrop-filter
        window.__PC007_API__.applyThemeMode("dark");
        window.__PC007_API__.renderIngest(true);
        await new Promise((r) => setTimeout(r, 180));
        const hasBlur = Array.from(document.querySelectorAll("*")).some((el) => {
          const bf = getComputedStyle(el).backdropFilter || "";
          return bf && bf !== "none";
        });
        window.__PC007_API__.applyThemeMode("light");

        return { settingsText, authSectionText, expandedAuthText, hasBlur };
      })()
    `);

    assert.equal(res.settingsText.includes("同时保存字幕与章节"), false, "设置页必须已删除「同时保存字幕与章节」开关");
    assert.equal(res.settingsText.includes("伴随学习"), false, "设置页不应残留伴随学习文案");
    assert.ok(res.authSectionText.includes("链接解析账号"), "设置页应提供链接解析账号管理入口");
    assert.ok(res.authSectionText.includes("YouTube · 抖音"), "设置页应展示当前已绑定的视频账号");
    assert.ok(res.authSectionText.includes("百度网盘授权"), "设置页应展示百度网盘授权管理");
    assert.ok(res.expandedAuthText.includes("打开登录窗口"), "设置页点击管理应可打开视频登录操作");
    assert.equal(res.hasBlur, false, "深色模式下严禁引入任何 backdrop-filter");
    assert.deepEqual(cdp.pageErrors, [], "测试全程页面不得产生未捕获异常");
  });
});
