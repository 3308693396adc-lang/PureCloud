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

function resolveNodeModulesRoot() {
  for (const candidate of [REPO_ROOT, path.resolve(REPO_ROOT, "..", "..", "source")]) {
    if (fs.existsSync(path.join(candidate, "node_modules/vite/dist/node/index.js"))) {
      return candidate;
    }
  }
  return REPO_ROOT;
}

const NM_ROOT = resolveNodeModulesRoot();
const { createServer } = await import(
  pathToFileURL(path.join(NM_ROOT, "node_modules/vite/dist/node/index.js")).href
);
const { default: react } = await import(
  pathToFileURL(path.join(NM_ROOT, "node_modules/@vitejs/plugin-react/dist/index.js")).href
);
const { default: tailwindcss } = await import(
  pathToFileURL(path.join(NM_ROOT, "node_modules/@tailwindcss/vite/dist/index.mjs")).href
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
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>PC-BUG-032 Regression Harness</title>
  </head>
  <body>
    <div id="root"></div>
    <script>
      window.__PC032_INVOKES__ = [];
      window.__PC032_TOASTS__ = [];
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      window.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { label: "main", windowLabel: "main" },
        },
        invoke: async (cmd, args) => {
          window.__PC032_INVOKES__.push({ cmd, args });
          if (cmd === "plugin:event|listen" || cmd === "plugin:event|unlisten") return 1;
          if (cmd === "video_get_toolchain_status") {
            return { platform: "windows", bin_dir: "", ytdlp_ready: true, ffmpeg_ready: true, direct_stream_supported: true };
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
              url: args?.url || "https://www.douyin.com/video/7499999999999999999",
              title: "抖音多模态混排测试作品",
              safe_base_name: "抖音多模态混排测试作品",
              uploader: "演示作者",
              extractor: "Douyin",
              duration_secs: null,
              thumbnail: "",
              is_direct_media: false,
              is_overseas: false,
              qualities: [
                { id: "image_1", label: "第 1 项 · 照片", height: 0, estimated_bytes: null, media_kind: "image", thumbnail: null, duration_secs: null },
                { id: "slide_video_2", label: "第 2 项 · 视频 · 1080P", height: 1080, estimated_bytes: 4500000, media_kind: "video", thumbnail: null, duration_secs: 12.5 },
                { id: "image_3", label: "第 3 项 · 照片", height: 0, estimated_bytes: null, media_kind: "image", thumbnail: null, duration_secs: null },
              ],
              toolchain: { platform: "windows", bin_dir: "", ytdlp_ready: true, ffmpeg_ready: true, direct_stream_supported: true },
            };
          }
          if (cmd === "fs_list_dir") {
            const p = args?.path || "/";
            if (p === "/aliyun") {
              return {
                path: "/aliyun",
                total: 1,
                items: [{ name: "收藏", full_path: "/aliyun/收藏", is_dir: true, size: 0, modified: "" }],
              };
            }
            if (p === "/aliyun/收藏") {
              return {
                path: "/aliyun/收藏",
                total: 1,
                items: [{ name: "抖音", full_path: "/aliyun/收藏/抖音", is_dir: true, size: 0, modified: "" }],
              };
            }
            return { path: p, total: 0, items: [] };
          }
          if (cmd === "video_submit_ingest") {
            return { task_id: "t-032", queue_snapshot: { concurrency_limit: 3, active_count: 1, total_speed_bps: 0, tasks: [] } };
          }
          if (cmd === "update_synced_frontend_prefs") {
            return { state: "running" };
          }
          if (cmd === "check_public_update") {
            return {
              state: "available",
              version: "1.0.1",
              url: "https://github.com/demo/PureCloud/releases/download/v1.0.1/PureCloud-1.0.1-win64.zip",
              release_url: "https://github.com/demo/PureCloud/releases/tag/v1.0.1",
              notes: [
                "支持抖音多模态图文与视频混合解析并自由勾选保存",
                "修复链接解析保存路径无法记忆上次目录的问题",
              ],
            };
          }
          return null;
        },
        transformCallback: () => 1,
        unregisterCallback: () => {},
        convertFileSrc: (p) => p,
      };
    </script>
    <script type="module" src="/@pc-bug-032-entry.js"></script>
  </body>
</html>`;

const HARNESS_ENTRY_JS = `
import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { LinkIngestModal } from "/src/components/Ingest/LinkIngestModal.tsx";
import { PublicUpdates } from "/src/components/PublicUpdates.tsx";
import { applySyncedFrontendPrefs } from "/src/library/sync.ts";
import { loadIngestTargetMemory, mergeIngestTargetMemoryJson } from "/src/utils/ingestTargetMemory.ts";
import { applyInkColor, applyThemeMode } from "/src/utils/theme.ts";

const INITIAL_DRIVES = [
  { id: 1, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 1, remark: "夸克网盘", show_on_home: true },
  { id: 2, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 2, remark: "阿里云盘", show_on_home: true },
];

function App() {
  const [open, setOpen] = useState(false);
  const [drives, setDrives] = useState(INITIAL_DRIVES);
  const [currentPath, setCurrentPath] = useState("/quark");

  window.__PC032_API__ = {
    setOpen: (v) => setOpen(Boolean(v)),
    setDrives: (list) => setDrives(list.map((d) => ({ ...d }))),
    setCurrentPath: (p) => setCurrentPath(p),
    applySyncedFrontendPrefs,
    loadIngestTargetMemory,
    mergeIngestTargetMemoryJson,
  };

  return React.createElement(
    "div",
    { className: "min-h-screen p-4", style: { background: "var(--cg-canvas-bg)" } },
    React.createElement(LinkIngestModal, {
      open,
      currentPath,
      drives,
      onClose: () => setOpen(false),
      onDirectoryMutated: () => {},
      onOpenTransferBasket: () => {},
      onToast: (m) => window.__PC032_TOASTS__.push(m),
    }),
    React.createElement(PublicUpdates, {
      notify: (m) => window.__PC032_TOASTS__.push(m),
    })
  );
}

applyThemeMode("light");
applyInkColor("#4F46E5");
createRoot(document.getElementById("root")).render(React.createElement(App, null));
`;

describe("PC-BUG-032 抖音多模态混排解析选择、路径记忆防覆写与更新说明弹窗回归测试", () => {
  let viteServer;
  let browserProc;
  let userDataDir;
  let cdp;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-032-edge-"));

    const harnessPlugin = {
      name: "pc-bug-032-harness",
      resolveId(id) {
        if (id === "/@pc-bug-032-entry.js") return "\0pc-bug-032-entry.js";
        return null;
      },
      load(id) {
        if (id === "\0pc-bug-032-entry.js") return HARNESS_ENTRY_JS;
        return null;
      },
      configureServer(srv) {
        srv.middlewares.use(async (req, res, next) => {
          if (req.url === "/pc-bug-032.html") {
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
        "--window-size=430,900",
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    const targets = await waitForJson(`http://127.0.0.1:${cdpPort}/json/list`);
    const pageTarget = targets.find((t) => t.type === "page") || targets[0];
    cdp = new CdpSession(pageTarget.webSocketDebuggerUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/pc-bug-032.html` });

    const ready = await cdp.evalAsync(`
      new Promise((resolve) => {
        const start = Date.now();
        const tick = () => {
          if (window.__PC032_API__) return resolve(true);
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

  test("1. 抖音多模态（照片+视频混排）展示全部项，支持仅照片/仅视频/自由混选并按不同 spec 提交", async () => {
    const res = await cdp.evalAsync(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      localStorage.clear();
      window.__PC032_INVOKES__ = [];
      window.__PC032_TOASTS__ = [];
      window.__PC032_API__.setOpen(true);
      await wait(240);

      const dialog = document.querySelector('[role="dialog"]');
      const textarea = dialog.querySelector("textarea");
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set
        .call(textarea, "https://v.douyin.com/multimodal-demo/");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
      await wait(60);

      const resolveBtn = [...dialog.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析");
      resolveBtn.click();
      await wait(300);

      const initialText = dialog.innerText;
      const checkedAll = [
        dialog.querySelector('[data-testid="ingest-media-item-image_1"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-slide_video_2"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-image_3"]')?.getAttribute("aria-checked"),
      ];

      // 快捷切到「仅照片」
      dialog.querySelector('[data-testid="ingest-select-only-photos"]').click();
      await wait(60);
      const onlyPhotosChecked = [
        dialog.querySelector('[data-testid="ingest-media-item-image_1"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-slide_video_2"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-image_3"]')?.getAttribute("aria-checked"),
      ];

      // 快捷切到「仅视频」，再单独勾选第 1 项照片，形成“照片 1 + 视频 2”混选
      dialog.querySelector('[data-testid="ingest-select-only-videos"]').click();
      await wait(60);
      dialog.querySelector('[data-testid="ingest-media-item-image_1"]').click();
      await wait(60);
      const mixedChecked = [
        dialog.querySelector('[data-testid="ingest-media-item-image_1"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-slide_video_2"]')?.getAttribute("aria-checked"),
        dialog.querySelector('[data-testid="ingest-media-item-image_3"]')?.getAttribute("aria-checked"),
      ];

      // 取消全选时保存按钮应禁用（全选 -> 取消全选）
      dialog.querySelector('[data-testid="ingest-select-all-media"]').click();
      await wait(40);
      dialog.querySelector('[data-testid="ingest-select-all-media"]').click();
      await wait(40);
      const saveBtnDisabledWhenEmpty = [...dialog.querySelectorAll("button")]
        .find((b) => b.textContent?.trim().startsWith("保存"))?.disabled;

      // 重新选中第 1 项照片与第 2 项视频并提交保存
      dialog.querySelector('[data-testid="ingest-media-item-image_1"]').click();
      dialog.querySelector('[data-testid="ingest-media-item-slide_video_2"]').click();
      await wait(60);
      window.__PC032_INVOKES__ = [];
      const saveBtn = [...dialog.querySelectorAll("button")].find((b) => b.textContent?.trim().startsWith("保存"));
      const saveLabelBeforeClick = saveBtn.textContent.trim();
      saveBtn.click();
      await wait(260);

      const submits = window.__PC032_INVOKES__
        .filter((x) => x.cmd === "video_submit_ingest")
        .map((x) => [x.args.input.spec, x.args.input.quality_id, x.args.input.save_subtitles]);

      return {
        hasMultimodalBadge: initialText.includes("多模态链接"),
        hasMixedSummary: initialText.includes("2 照片 · 1 视频"),
        checkedAll,
        onlyPhotosChecked,
        mixedChecked,
        saveBtnDisabledWhenEmpty,
        saveLabelBeforeClick,
        submits,
        toasts: window.__PC032_TOASTS__.slice(),
      };
    })()`);

    assert.equal(res.hasMultimodalBadge, true, "混排作品顶部应标识为「多模态链接」");
    assert.equal(res.hasMixedSummary, true, "应展示照片与视频构成数量");
    assert.deepEqual(res.checkedAll, ["true", "true", "true"]);
    assert.deepEqual(res.onlyPhotosChecked, ["true", "false", "true"]);
    assert.deepEqual(res.mixedChecked, ["true", "true", "false"]);
    assert.equal(res.saveBtnDisabledWhenEmpty, true, "未选任何项时保存按钮应禁用");
    assert.equal(res.saveLabelBeforeClick, "保存 (2)");
    assert.deepEqual(res.submits, [
      ["image", "image_1", false],
      ["hd_video_mp4", "slide_video_2", false],
    ]);
    assert.ok(
      res.toasts.some((t) => t.includes("1 张照片") && t.includes("1 个视频")),
      `提示语应清晰反馈照片与视频入队数，实际: ${JSON.stringify(res.toasts)}`
    );
  });

  test("2. 上次选择路径持久化至后端，且不会被陈旧 engine-status-updated / 跨设备同步或临时离线盘覆写回固定路径", async () => {
    const res = await cdp.evalAsync(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      localStorage.clear();
      window.__PC032_INVOKES__ = [];

      // 预置一条陈旧无时间戳固定路径 /quark
      localStorage.setItem("cg_ingest_last_target_v1", JSON.stringify({ last: "/quark", byKind: { video_url: "/quark" } }));
      window.__PC032_API__.setCurrentPath("/quark");
      window.__PC032_API__.setOpen(true);
      await wait(240);

      // 解析后展开目录选择器，切到 /aliyun -> 收藏 -> 抖音
      const dialog = document.querySelector('[role="dialog"]');
      const textarea = dialog.querySelector("textarea");
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set
        .call(textarea, "https://v.douyin.com/path-memory-demo/");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
      await wait(50);
      [...dialog.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析").click();
      await wait(260);

      dialog.querySelector('[data-testid="ingest-pick-dir-btn"]').click();
      await wait(200);
      const driveSel = dialog.querySelector('select[data-testid="ingest-drive-select"]');
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(driveSel, "/aliyun");
      driveSel.dispatchEvent(new Event("change", { bubbles: true }));
      await wait(220);

      const favBtn = [...dialog.querySelectorAll('[data-testid="ingest-folder-picker"] button')]
        .find((b) => b.textContent?.includes("收藏"));
      favBtn.click();
      await wait(200);
      const dyBtn = [...dialog.querySelectorAll('[data-testid="ingest-folder-picker"] button')]
        .find((b) => b.textContent?.includes("抖音"));
      dyBtn.click();
      await wait(240);

      const memAfterPick = window.__PC032_API__.loadIngestTargetMemory();
      const syncedToBackend = window.__PC032_INVOKES__.some(
        (x) => x.cmd === "update_synced_frontend_prefs" && String(x.args?.prefs?.cg_ingest_last_target_v1 || "").includes("/aliyun/收藏/抖音")
      );

      // 关闭弹窗后，模拟后端旧快照（无时间戳 / 更旧时间戳）通过 applySyncedFrontendPrefs 反冲
      window.__PC032_API__.setOpen(false);
      await wait(160);
      window.__PC032_API__.applySyncedFrontendPrefs({
        cg_ingest_last_target_v1: JSON.stringify({ last: "/quark", byKind: { video_url: "/quark" } }),
      });
      window.__PC032_API__.applySyncedFrontendPrefs({
        cg_ingest_last_target_v1: JSON.stringify({ last: "/quark/旧目录", byKind: { video_url: "/quark/旧目录" }, updatedAt: 1000 }),
      });

      // 同时模拟 /aliyun 临时处于 disabled: true 待机态，再次从 /quark 重开弹窗
      window.__PC032_API__.setDrives([
        { id: 1, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 1, remark: "夸克网盘", show_on_home: true },
        { id: 2, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "standby", status_message: "", disabled: true, order: 2, remark: "阿里云盘", show_on_home: true },
      ]);
      await wait(80);
      window.__PC032_API__.setOpen(true);
      await wait(260);

      const dialog2 = document.querySelector('[role="dialog"]');
      const ta2 = dialog2.querySelector("textarea");
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set
        .call(ta2, "https://v.douyin.com/path-memory-reopen/");
      ta2.dispatchEvent(new Event("input", { bubbles: true }));
      await wait(50);
      [...dialog2.querySelectorAll("button")].find((b) => b.textContent?.trim() === "解析").click();
      await wait(260);
      const reopenedTarget = dialog2.querySelector('[data-testid="ingest-target-dir-input"]')?.value;

      // 确认真正更新时间戳的同步值仍可正常采纳
      const newerTs = (memAfterPick.updatedAt || Date.now()) + 60000;
      window.__PC032_API__.applySyncedFrontendPrefs({
        cg_ingest_last_target_v1: JSON.stringify({ last: "/quark/新同步目录", byKind: { video_url: "/quark/新同步目录" }, updatedAt: newerTs }),
      });
      const memAfterNewerSync = window.__PC032_API__.loadIngestTargetMemory();

      window.__PC032_API__.setOpen(false);
      return { memAfterPick, syncedToBackend, reopenedTarget, memAfterNewerSync };
    })()`);

    assert.equal(res.memAfterPick.last, "/aliyun/收藏/抖音");
    assert.ok(Number.isSafeInteger(res.memAfterPick.updatedAt) && res.memAfterPick.updatedAt > 0);
    assert.equal(res.syncedToBackend, true, "选择路径后应防抖持久化至后端 frontend_sync_prefs");
    assert.equal(
      res.reopenedTarget,
      "/aliyun/收藏/抖音",
      "经历旧快照同步与临时待机盘后，重开弹窗必须依然保留上次选择的 /aliyun/收藏/抖音"
    );
    assert.equal(res.memAfterNewerSync.last, "/quark/新同步目录", "更新时间戳的新路径应正常合并生效");
  });

  test("3. 更新提醒弹窗清晰展示版本号、改动要点列表且零 backdrop-filter", async () => {
    const res = await cdp.evalAsync(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      window.dispatchEvent(new Event("purecloud-check-update"));
      await wait(240);
      const banner = document.querySelector('[data-testid="public-update-banner"]');
      const notesEl = document.querySelector('[data-testid="public-update-notes"]');
      const bf = banner ? getComputedStyle(banner).backdropFilter : "";
      return {
        text: banner?.innerText || "",
        hasNotes: Boolean(notesEl),
        hasBlur: Boolean(bf && bf !== "none"),
      };
    })()`);

    assert.ok(res.text.includes("PureCloud 1.0.1 已发布"));
    assert.equal(res.hasNotes, true);
    assert.ok(res.text.includes("支持抖音多模态图文与视频混合解析并自由勾选保存"));
    assert.ok(res.text.includes("修复链接解析保存路径无法记忆上次目录的问题"));
    assert.ok(res.text.includes("更新说明"));
    assert.equal(res.hasBlur, false);
    assert.deepEqual(cdp.pageErrors, [], "回归测试全程不应产生页面异常");
  });
});
