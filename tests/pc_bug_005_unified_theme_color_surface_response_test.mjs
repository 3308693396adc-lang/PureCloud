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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-005 浏览器级回归测试");
}

function hexToRgb(hex) {
  const s = hex.replace(/^#/, "");
  return [
    parseInt(s.slice(0, 2), 16),
    parseInt(s.slice(2, 4), 16),
    parseInt(s.slice(4, 6), 16),
  ];
}

function rgbDist(hexA, hexB) {
  const a = hexToRgb(hexA);
  const b = hexToRgb(hexB);
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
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
    name: "pc-bug-005-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_005__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta name="theme-color" content="#EBECEE" />
  <title>PC-BUG-005 Unified Theme & Appearance Regression</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <script>
    const invokeLog = [];
    let cbId = 1;
    const callbacks = new Map();
    const state = {
      inkColor: "#09090B",
      drives: [
        { id: 1, mount_path: "/aliyun", driver: "AliyundriveOpen", kind: "aliyun", status: "work", status_message: "", disabled: false, order: 1, remark: "阿里云盘", show_on_home: true },
        { id: 2, mount_path: "/quark", driver: "Quark", kind: "quark", status: "work", status_message: "", disabled: false, order: 2, remark: "夸克网盘", show_on_home: true },
      ],
    };

    window.__PC005_STATE__ = { invokeLog, state };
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
        if (cmd === "get_engine_status" || cmd === "update_ui_preferences") {
          if (cmd === "update_ui_preferences" && payload?.inkColor) {
            state.inkColor = payload.inkColor;
          }
          return {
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
            mounted_storages_count: 2,
            proxy: { mode: "auto", effective_proxy: null, no_proxy: "", source_label: "直连", system_proxy: { enabled: false, raw_server: "", normalized_url: null } },
            google_drive: { reachable: true, pill_text: "Google 已连通", latency_ms: 18, detail: "", checked_at: "" },
            standby_drives: [],
            ink_color: state.inkColor,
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
        if (cmd === "list_drives") return state.drives;
        if (cmd === "fs_load_recent_activity_store") return [];
        if (cmd === "fs_sync_cloud_recent_activity") {
          return { items: [], synced_drives: [], drive_counts: {}, drive_notes: {}, synced_at_ms: Date.now() };
        }
        if (cmd === "staging_list_cloud_copy_jobs" || cmd === "list_driver_templates") return [];
        if (cmd === "get_transfer_queue") {
          return { concurrency_limit: 3, active_count: 0, total_speed_bps: 0, tasks: [] };
        }
        if (cmd === "baidu_get_auth_status") return { configured: false, nickname: "", vip_label: "" };
        if (cmd === "device_get_config") {
          return { local_mounts: [], computer_remote: { host: "", port: 5245, protocol: "openlist", username: "", password: "", token: "", root_folder_path: "", use_embedded_tailscale: false, embedded_ts_hostname: "" } };
        }
        return null;
      },
    };
  </script>
  <script type="module" src="/@pc-bug-005-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_005__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-005-entry.js") return "\0pc-bug-005-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-005-entry.js") return null;
      return `
import React from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import App from "/src/App";
import {
  INK_PRESETS,
  applyInkColor,
  applyThemeMode,
  derivePureThemeTokens,
  getContrastRatio,
  isPresetInkColor,
  isThemeSwitchingTransient,
} from "/src/utils/theme";
import {
  closeSettingsModal,
  openSettingsModal,
} from "/src/utils/uiOverlayStore";

applyThemeMode("light");
applyInkColor("#09090B");

const root = createRoot(document.getElementById("root"));
root.render(React.createElement(App));

window.__PC005_API__ = {
  INK_PRESETS,
  applyThemeMode,
  applyInkColor,
  derivePureThemeTokens,
  getContrastRatio,
  isPresetInkColor,
  isThemeSwitchingTransient,
  openSettingsModal,
  closeSettingsModal,
};
window.__PC005_READY__ = true;
`;
    },
  };
}

describe("PC-BUG-005 跨四端统一外观 UI 与全局主题变色回归测试", () => {
  let viteServer;
  let browserProc;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-bug-005-edge-"));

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
        "--window-size=1360,860",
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
      width: 1360,
      height: 860,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_005__.html` });

    let ready = false;
    for (let i = 0; i < 160; i += 1) {
      ready = await cdp.evalAsync(
        `Boolean(window.__PC005_READY__ && document.querySelector('[data-testid="ambient-background"]'))`
      );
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

  test("1. 6 预设色表精确对拍规范 §3/§4.6，且 6 预设 + 4 自定义色浅/深双态 WCAG 对比度全达标", async () => {
    const res = await cdp.evalAsync(`
      (() => {
        const { INK_PRESETS, derivePureThemeTokens, getContrastRatio } = window.__PC005_API__;
        const customCases = ["#EC4899", "#9F1239", "#FACC15", "#6B7280"];
        const allHexes = [...INK_PRESETS.map((p) => p.hex), ...customCases];
        const table = { light: {}, dark: {} };
        const contrastAudit = [];

        for (const mode of ["light", "dark"]) {
          for (const hex of allHexes) {
            const t = derivePureThemeTokens(hex, mode);
            table[mode][hex] = t;
            contrastAudit.push({
              mode,
              hex,
              btnContrast: Number(getContrastRatio(t.onAccentHex, t.accentHex).toFixed(2)),
              textOnCard: Number(getContrastRatio(t.accentTextHex, t.surfaceCardBottomHex).toFixed(2)),
              textOnTray: Number(getContrastRatio(t.accentTextHex, t.iconTrayBgHex).toFixed(2)),
            });
          }
        }
        return { presets: INK_PRESETS, table, contrastAudit };
      })()
    `);

    // 校验 6 预设顺序、ID、名称与 HEX 严格一致
    assert.deepEqual(
      res.presets.map((p) => [p.id, p.name, p.hex]),
      [
        ["obsidian", "黑色", "#09090B"],
        ["glacier", "蓝色", "#2563EB"],
        ["aurora", "青色", "#0284C7"],
        ["lavender", "紫色", "#6366F1"],
        ["emerald", "绿色", "#10B981"],
        ["amber", "橙色", "#F59E0B"],
      ]
    );

    // 校验规范 §4.6 精确色值对拍（浅色 + 深色）
    const expectedLight = {
      "#09090B": { accentHex: "#141923", onAccentHex: "#FFFFFF", accentTextHex: "#141923", canvasMidHex: "#EBECEE", auroraAHex: "#C7CBD1", surfaceCardBottomHex: "#FAFAFB", iconTrayBgHex: "#F5F5F6" },
      "#2563EB": { accentHex: "#2563EB", onAccentHex: "#FFFFFF", accentTextHex: "#1556E5", canvasMidHex: "#D5DFF6", auroraAHex: "#80A3EF", surfaceCardBottomHex: "#E5ECFB", iconTrayBgHex: "#DCE5FA" },
      "#0284C7": { accentHex: "#0284C7", onAccentHex: "#FFFFFF", accentTextHex: "#04689C", canvasMidHex: "#D3ECF8", auroraAHex: "#7ACBF5", surfaceCardBottomHex: "#E3F4FC", iconTrayBgHex: "#DBF0FB" },
      "#6366F1": { accentHex: "#6366F1", onAccentHex: "#FFFFFF", accentTextHex: "#474AEE", canvasMidHex: "#D4D5F7", auroraAHex: "#8082F0", surfaceCardBottomHex: "#E5E5FB", iconTrayBgHex: "#DCDDFA" },
      "#10B981": { accentHex: "#10B981", onAccentHex: "#0B101B", accentTextHex: "#0A714F", canvasMidHex: "#D4F7EB", auroraAHex: "#7FF0CB", surfaceCardBottomHex: "#E4FBF4", iconTrayBgHex: "#DCFAF0" },
      "#F59E0B": { accentHex: "#F59E0B", onAccentHex: "#0B101B", accentTextHex: "#8A5806", canvasMidHex: "#F8EAD3", auroraAHex: "#F5C77A", surfaceCardBottomHex: "#FCF3E3", iconTrayBgHex: "#FBEFDB" },
    };
    const expectedDark = {
      "#09090B": { accentHex: "#F1F5FF", onAccentHex: "#0B101B", accentTextHex: "#F1F5FF", canvasMidHex: "#111214", auroraAHex: "#42464C", surfaceCardBottomHex: "#101217", iconTrayBgHex: "#191B20" },
      "#2563EB": { accentHex: "#6793F1", onAccentHex: "#0B101B", accentTextHex: "#9CB8F6", canvasMidHex: "#0E1422", auroraAHex: "#1E52C2", surfaceCardBottomHex: "#101828", iconTrayBgHex: "#14223D" },
      "#0284C7": { accentHex: "#0C9DE8", onAccentHex: "#0B101B", accentTextHex: "#5EC3F7", canvasMidHex: "#0D1C23", auroraAHex: "#158DCB", surfaceCardBottomHex: "#101D29", iconTrayBgHex: "#132E3F" },
      "#6366F1": { accentHex: "#888BF4", onAccentHex: "#0B101B", accentTextHex: "#B1B3F8", canvasMidHex: "#0E0E22", auroraAHex: "#1E21C3", surfaceCardBottomHex: "#101328", iconTrayBgHex: "#14173D" },
      "#10B981": { accentHex: "#10B981", onAccentHex: "#0B101B", accentTextHex: "#12D292", canvasMidHex: "#0D221C", auroraAHex: "#1DC38C", surfaceCardBottomHex: "#102223", iconTrayBgHex: "#143932" },
      "#F59E0B": { accentHex: "#F59E0B", onAccentHex: "#0B101B", accentTextHex: "#F4AA2C", canvasMidHex: "#231B0D", auroraAHex: "#CB8715", surfaceCardBottomHex: "#211D18", iconTrayBgHex: "#392D1A" },
    };

    for (const [hex, exp] of Object.entries(expectedLight)) {
      const actual = res.table.light[hex];
      for (const [k, v] of Object.entries(exp)) {
        assert.equal(actual[k], v, `浅色模式 ${hex} 字段 ${k} 应匹配规范`);
      }
    }
    for (const [hex, exp] of Object.entries(expectedDark)) {
      const actual = res.table.dark[hex];
      for (const [k, v] of Object.entries(exp)) {
        assert.equal(actual[k], v, `深色模式 ${hex} 字段 ${k} 应匹配规范`);
      }
    }

    // 校验 曜石黑 vs 冰川蓝 与其他彩色预设在底幕与极光上有明确肉眼可辨色差
    for (const hex of ["#2563EB", "#0284C7", "#6366F1", "#10B981", "#F59E0B", "#EC4899"]) {
      const dLightCanvas = rgbDist(res.table.light["#09090B"].canvasMidHex, res.table.light[hex].canvasMidHex);
      const dLightAurora = rgbDist(res.table.light["#09090B"].auroraAHex, res.table.light[hex].auroraAHex);
      const dDarkAurora = rgbDist(res.table.dark["#09090B"].auroraAHex, res.table.dark[hex].auroraAHex);
      assert.ok(dLightCanvas >= 24, `浅色下 ${hex} 与曜石黑画布色差应 >= 24，实际 ${dLightCanvas}`);
      assert.ok(dLightAurora >= 75, `浅色下 ${hex} 与曜石黑主极光色差应 >= 75，实际 ${dLightAurora}`);
      assert.ok(dDarkAurora >= 100, `深色下 ${hex} 与曜石黑主极光色差应 >= 100，实际 ${dDarkAurora}`);
    }

    // 校验柠檬黄极浅色在浅色模式触发可读性自动加深
    assert.equal(res.table.light["#FACC15"].autoAdjustedLight, true, "极浅自定义色 #FACC15 应触发自动明度优化");

    // 校验所有 20 组（10 色 × 浅/深）WCAG 对比度严格达标
    for (const item of res.contrastAudit) {
      assert.ok(
        item.btnContrast >= 4.0,
        `${item.mode} ${item.hex} 主按钮前景对比度不足: ${item.btnContrast}`
      );
      assert.ok(
        item.textOnCard >= 4.5,
        `${item.mode} ${item.hex} 强调文本在卡片底上对比度不足 WCAG AA 4.5: ${item.textOnCard}`
      );
      assert.ok(
        item.textOnTray >= 4.5,
        `${item.mode} ${item.hex} 强调文本在图标底托上对比度不足 WCAG AA 4.5: ${item.textOnTray}`
      );
      if (item.mode === "dark") {
        assert.ok(item.btnContrast >= 6.0, `深色 ${item.hex} 主按钮对比度应 >= 6.0，实际 ${item.btnContrast}`);
      }
    }
  });

  test("2. 真实浏览器浅/深双态切换 6 预设色与自定义色时，底幕、三层极光、卡片、凹槽、边框与选中态全量真实变化", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const { applyThemeMode, openSettingsModal } = window.__PC005_API__;
        openSettingsModal("appearance");
        await new Promise((r) => setTimeout(r, 260));

        const readSnapshot = () => {
          const rootStyle = getComputedStyle(document.documentElement);
          const ambient = document.querySelector('[data-testid="ambient-background"]');
          const layerA = document.querySelector('[data-aurora-layer="a"]');
          const layerB = document.querySelector('[data-aurora-layer="b"]');
          const layerC = document.querySelector('[data-aurora-layer="c"]');
          const swatchCard = document.querySelector('[data-testid="theme-swatch-grid"]');
          const activeNav = document.querySelector('aside .cg-nav-active');
          const themeMeta = document.querySelector('meta[name="theme-color"]');
          return {
            theme: document.documentElement.dataset.theme,
            ink: document.documentElement.dataset.ink,
            canvasVar: rootStyle.getPropertyValue("--cg-canvas").trim(),
            canvasBg: ambient ? getComputedStyle(ambient).backgroundImage : "",
            auroraA: layerA ? getComputedStyle(layerA).backgroundImage : "",
            auroraB: layerB ? getComputedStyle(layerB).backgroundImage : "",
            auroraC: layerC ? getComputedStyle(layerC).backgroundImage : "",
            cardBg: swatchCard ? getComputedStyle(swatchCard).backgroundImage : "",
            cardShadow: swatchCard ? getComputedStyle(swatchCard).boxShadow : "",
            navBg: activeNav ? getComputedStyle(activeNav).backgroundImage : "",
            navShadow: activeNav ? getComputedStyle(activeNav).boxShadow : "",
            borderVar: rootStyle.getPropertyValue("--cg-border").trim(),
            refractVar: rootStyle.getPropertyValue("--cg-refract-bottom").trim(),
            wellVar: rootStyle.getPropertyValue("--cg-well-bg").trim(),
            trayVar: rootStyle.getPropertyValue("--cg-icon-tray-bg").trim(),
            metaThemeColor: themeMeta ? themeMeta.getAttribute("content") : "",
          };
        };

        const snapshots = { light: {}, dark: {} };
        const presetIds = ["obsidian", "glacier", "aurora", "lavender", "emerald", "amber"];

        for (const mode of ["light", "dark"]) {
          applyThemeMode(mode);
          await new Promise((r) => setTimeout(r, 150));
          for (const id of presetIds) {
            const btn = document.querySelector('[data-testid="theme-swatch-' + id + '"]');
            btn?.click();
            await new Promise((r) => setTimeout(r, 60));
            snapshots[mode][id] = readSnapshot();
          }

          // 输入并应用自定义色 #EC4899
          const trigger = document.querySelector('[data-testid="custom-color-trigger"]');
          if (!document.querySelector('[data-testid="custom-color-panel"]')) {
            trigger?.click();
            await new Promise((r) => setTimeout(r, 60));
          }
          const hexInput = document.querySelector('[data-testid="custom-color-panel"] input:not([type="color"])');
          const nativeSetter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
          nativeSetter.call(hexInput, "#EC4899");
          hexInput.dispatchEvent(new Event("input", { bubbles: true }));
          await new Promise((r) => setTimeout(r, 40));
          const applyBtn = Array.from(document.querySelectorAll('[data-testid="custom-color-panel"] button')).find(
            (b) => b.textContent?.trim() === "应用"
          );
          applyBtn?.click();
          await new Promise((r) => setTimeout(r, 80));
          snapshots[mode].customPink = readSnapshot();
        }

        const uiPrefCalls = window.__PC005_STATE__.invokeLog.filter(
          (x) => x.cmd === "update_ui_preferences"
        );
        return { snapshots, uiPrefCalls };
      })()
    `);

    for (const mode of ["light", "dark"]) {
      const m = res.snapshots[mode];
      const keys = ["obsidian", "glacier", "aurora", "lavender", "emerald", "amber", "customPink"];
      // 7 种主题色的底幕、极光 A/B/C、卡片渐变、边框、图标底托全部彼此唯一不重复！
      const uniqueCanvas = new Set(keys.map((k) => m[k].canvasBg));
      const uniqueAuroraA = new Set(keys.map((k) => m[k].auroraA));
      const uniqueAuroraB = new Set(keys.map((k) => m[k].auroraB));
      const uniqueAuroraC = new Set(keys.map((k) => m[k].auroraC));
      const uniqueCardBg = new Set(keys.map((k) => m[k].cardBg));
      const uniqueBorder = new Set(keys.map((k) => m[k].borderVar));
      const uniqueTray = new Set(keys.map((k) => m[k].trayVar));
      const uniqueNav = new Set(keys.map((k) => m[k].navBg));

      assert.equal(uniqueCanvas.size, 7, `${mode} 下 7 种主题色画布渐变应各不相同`);
      assert.equal(uniqueAuroraA.size, 7, `${mode} 下 7 种主题色主极光应各不相同`);
      assert.equal(uniqueAuroraB.size, 7, `${mode} 下 7 种主题色右上极光应各不相同`);
      assert.equal(uniqueAuroraC.size, 7, `${mode} 下 7 种主题色底部极光应各不相同`);
      assert.equal(uniqueCardBg.size, 7, `${mode} 下 7 种主题色卡片渐变应各不相同`);
      assert.equal(uniqueBorder.size, 7, `${mode} 下 7 种主题色微光边框应各不相同`);
      assert.equal(uniqueTray.size, 7, `${mode} 下 7 种主题色图标底托应各不相同`);
      assert.equal(uniqueNav.size, 7, `${mode} 下 7 种主题色导航选中态底色应各不相同`);

      // 校验 meta[name="theme-color"] 与 --cg-canvas 同步
      for (const k of keys) {
        assert.equal(m[k].metaThemeColor, m[k].canvasVar, `${mode} ${k} 的 theme-color meta 应同步画布主色`);
      }
    }

    assert.ok(
      res.uiPrefCalls.some((c) => c.payload?.inkColor === "#EC4899"),
      "应用自定义色 #EC4899 应真实调用 update_ui_preferences IPC 持久化"
    );
  });

  test("3. 外观设置 UI 标杆结构、深色曜石黑可见度保护、自定义色选中反馈与一键恢复默认", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const { applyThemeMode, openSettingsModal } = window.__PC005_API__;
        openSettingsModal("appearance");
        await new Promise((r) => setTimeout(r, 200));

        // 当前在深色 + #EC4899 自定义色状态下，核验自定义按钮高亮反馈且 6 预设全部未选中
        applyThemeMode("dark");
        await new Promise((r) => setTimeout(r, 150));

        // 先收起自定义面板检查按钮文案
        const trigger = document.querySelector('[data-testid="custom-color-trigger"]');
        if (document.querySelector('[data-testid="custom-color-panel"]')) {
          trigger?.click();
          await new Promise((r) => setTimeout(r, 60));
        }

        const customTriggerText = trigger?.textContent?.trim() || "";
        const customTriggerSelected = trigger?.getAttribute("data-custom-selected");
        const customTriggerBoxShadow = trigger ? getComputedStyle(trigger).boxShadow : "";
        const selectedPresetsWhenCustom = Array.from(
          document.querySelectorAll('button[data-testid^="theme-swatch-"]')
        ).filter((el) => el.getAttribute("data-selected") === "true").length;

        // 核验深色模式下未选中态「曜石黑」色点带银白微光内描边防隐身
        const obsidianDotUnselected = document.querySelector('[data-testid="theme-swatch-obsidian"] > span');
        const obsidianUnselectedShadow = obsidianDotUnselected
          ? getComputedStyle(obsidianDotUnselected).boxShadow
          : "";

        // 点击「恢复默认」切回曜石黑
        const resetBtn = Array.from(document.querySelectorAll("button")).find(
          (b) => b.textContent?.trim() === "恢复默认"
        );
        resetBtn?.click();
        await new Promise((r) => setTimeout(r, 120));

        const obsidianSelectedAttr = document
          .querySelector('[data-testid="theme-swatch-obsidian"]')
          ?.getAttribute("data-selected");
        const obsidianSelectedHasCheck = Boolean(
          document.querySelector('[data-testid="theme-swatch-obsidian"] svg')
        );
        const obsidianSelectedShadow = obsidianDotUnselected
          ? getComputedStyle(obsidianDotUnselected).boxShadow
          : "";
        const customTriggerAfterReset = document
          .querySelector('[data-testid="custom-color-trigger"]')
          ?.getAttribute("data-custom-selected");

        // 核验外观页文案与 6 预设中文名
        const sectionText =
          document.querySelector('[data-testid="appearance-theme-color-section"]')?.textContent || "";
        const swatchLabels = Array.from(
          document.querySelectorAll('button[data-testid^="theme-swatch-"]')
        ).map((b) => b.textContent?.trim());

        return {
          customTriggerText,
          customTriggerSelected,
          customTriggerBoxShadow,
          selectedPresetsWhenCustom,
          obsidianUnselectedShadow,
          obsidianSelectedAttr,
          obsidianSelectedHasCheck,
          obsidianSelectedShadow,
          customTriggerAfterReset,
          sectionText,
          swatchLabels,
        };
      })()
    `);

    assert.equal(res.customTriggerSelected, "true", "选中自定义色时自定义按钮应标记选中态");
    assert.ok(res.customTriggerText.includes("#EC4899"), `自定义按钮应展示当前色值 #EC4899，实际: ${res.customTriggerText}`);
    assert.ok(res.customTriggerBoxShadow && res.customTriggerBoxShadow !== "none", "自定义按钮选中态应带主题高亮描边");
    assert.equal(res.selectedPresetsWhenCustom, 0, "选中自定义色时 6 个预设不应处于选中态");

    assert.ok(
      res.obsidianUnselectedShadow.includes("241, 245, 255"),
      `深色模式下未选中曜石黑圆点应带银白可见描边，实际: ${res.obsidianUnselectedShadow}`
    );
    assert.equal(res.obsidianSelectedAttr, "true", "点击恢复默认后曜石黑应回到选中态");
    assert.equal(res.obsidianSelectedHasCheck, true, "选中曜石黑圆点内部应带居中白色对勾");
    assert.ok(
      res.obsidianSelectedShadow.includes("rgb(241, 245, 255)"),
      `深色模式下选中曜石黑圆点外环应使用高对比 #F1F5FF，实际: ${res.obsidianSelectedShadow}`
    );
    assert.equal(res.customTriggerAfterReset, "false", "恢复默认后自定义按钮选中态应清除");

    assert.ok(res.sectionText.includes("选择界面主题色"));
    assert.deepEqual(res.swatchLabels, [
      "黑色",
      "蓝色",
      "青色",
      "紫色",
      "绿色",
      "橙色",
    ]);
  });

  test("4. 严守零 backdrop-filter 性能红线且切换主题色单帧瞬切零非合成器重绘风暴", async () => {
    const res = await cdp.evalAsync(`
      (async () => {
        const { applyThemeMode, isThemeSwitchingTransient } = window.__PC005_API__;
        applyThemeMode("light");
        await new Promise((r) => setTimeout(r, 150));

        const emeraldBtn = document.querySelector('[data-testid="theme-swatch-emerald"]');
        emeraldBtn?.click();
        const transientOnClick = isThemeSwitchingTransient();
        const nonCompositor = document
          .getAnimations({ subtree: true })
          .map((a) => a.transitionProperty || "")
          .filter((p) => Boolean(p && p !== "transform" && p !== "opacity"));

        await new Promise((r) => setTimeout(r, 150));
        const transientReleased = !isThemeSwitchingTransient();

        // 扫描全树是否存在任何非 none 的 backdropFilter
        const blurredNodes = [];
        for (const el of document.querySelectorAll("*")) {
          const cs = getComputedStyle(el);
          const bf = cs.backdropFilter || cs.webkitBackdropFilter || "none";
          if (bf && bf !== "none") {
            blurredNodes.push({ tag: el.tagName, cls: el.className, bf });
          }
        }
        return { transientOnClick, nonCompositor, transientReleased, blurredNodes };
      })()
    `);

    assert.equal(res.transientOnClick, true, "切换主题色应瞬态激活 data-theme-switching 冻结重绘");
    assert.deepEqual(res.nonCompositor, [], "切换主题色不得引发非合成器重绘过渡风暴");
    assert.equal(res.transientReleased, true, "瞬态冻结应在双帧后自动释放");
    assert.deepEqual(res.blurredNodes, [], "PureCloud 全树严禁出现任何 backdrop-filter");
    assert.deepEqual(cdp.pageErrors, [], `运行期间不应产生未捕获页面异常: ${cdp.pageErrors.join("; ")}`);
  });

  test("5. View 和 Read 只建立关联，重开后可见，移出不动原文件", async () => {
    const result = await cdp.evalAsync(`
      (async () => {
        window.__PC005_API__.closeSettingsModal();
        const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
        async function click(find) {
          for (let i=0; i<100; i++) {
            const button=[...document.querySelectorAll("button")].find(el=>el.offsetWidth && find(el));
            if (button) { button.click(); await wait(95); return; }
            await wait(40);
          }
          throw new Error("Missing action " + find + " in " + document.body.innerText.slice(0,320));
        }
        const label = name => el => el.getAttribute("aria-label") === name || el.textContent.trim()===name;
        await wait(380);
        const api=window.__TAURI_INTERNALS__;
        const original=api.invoke;
        const log=[];
        const keys=["View","Read"];
        const names=["电影01.mp4","小说.txt"];
        api.invoke=async (cmd,payload) => {
          log.push(cmd);
          if(cmd==="fs_list_dir")return {path:"/",items:names.map((name,i)=>({
            name,full_path:"/quark/"+name,size:2048,modified:"2026",created:"",sign:"",thumb:"",
            category:i===0?"video":"document",drive_kind:"quark",is_dir:false,stream_url:""
          }))};
          if(cmd==="library_copy")return null;
          return original.call(api,cmd,payload);
        };
        try {
          const seen=[];
          for (const [i,key] of keys.entries()){
            await click(label(key));
            await click(label("加入 "+key));
            await click(label(names[i]));
            await click(label("完成"));
            seen.push(document.body.innerText.includes(names[i]));
          }
          await click(label("View"));
          await click(label("管理 "+names[0]));
          await click(label("移出 View"));
          return {seen,removed:!document.body.innerText.includes(names[0]),reads:log.filter(c=>c==="fs_list_dir").length,
            writes:log.filter(c=>/upload|fs_remove|fs_write|fs_rename|move_item/.test(c))};
        } finally {api.invoke=original;}
      })()
    `);
    assert.deepEqual(result.seen, [true,true]);
    assert.equal(result.removed,true);
    assert.ok(result.reads>=2);
    assert.deepEqual(result.writes,[]);
    assert.deepEqual(cdp.pageErrors,[]);
  });

  test("6. TS 入库区分源码，小说翻章后重开续读", async () => {
    const result = await cdp.evalAsync(`
      (async () => {
        const api=window.__TAURI_INTERNALS__;
        const original=api.invoke;
        const checked=[], opened=[];
        const names=["讲座.TS","main.ts","短篇.txt"];
        const text="第一章 入夜\\n山里下雨。\\n第二章 天明\\n打开窗户。";
        api.invoke=async (cmd,args) => {
          if(cmd==="fs_list_dir")return {path:"/",items:names.map((name,i)=>({
            name,full_path:"/quark/"+name,size:2048,modified:"2026",created:"",sign:"",thumb:"",
            category:i===2?"document":"code",drive_kind:"quark",is_dir:false,stream_url:""
          }))};
          if(cmd==="fs_preview_content"){
            checked.push(args.fullPath);
            return args.fullPath.endsWith(".TS")?{kind:"video"}:{kind:"text",text:"const x = 1"};
          }
          if(cmd==="fs_get_gateway_stream_url"){
            opened.push(args.fullPath);
            return "data:text/plain;charset=utf-8,"+encodeURIComponent(text);
          }
          if(cmd==="library_copy")return null;
          return original.call(api,cmd,args);
        };
        const wait=ms=>new Promise(r=>setTimeout(r,ms));
        async function until(test){
          for(let i=0;i<100;i++){
            const node=test();
            if(node)return node;
            await wait(50);
          }
          throw new Error("未找到预期控件 "+document.body.innerText.slice(0,230));
        }
        async function click(name){
          const button=await until(()=>[...document.querySelectorAll("button")].find(b=>
            b.offsetWidth && !b.disabled && (b.getAttribute("aria-label")===name || b.textContent.trim()===name ||
            b.querySelector("[title]")?.title===name)));
          button.click();
          await wait(110);
        }
        try{
          await click("View"); await click("加入 View"); await click("全部加入"); await click("完成");
          const videos=names.slice(0,2).map(name=>document.body.innerText.includes(name));
          await click("Read"); await click("加入 Read"); await click(names[2]); await click("完成");
          await click(names[2]);
          const prose=()=>document.querySelector(".pc-prose article")?.innerText;
          await until(()=>prose()?.includes("山里下雨"));
          await click("下一页");
          await until(()=>prose()?.includes("打开窗户"));
          await click("返回");
          await click(names[2]);
          const resumed=await until(()=>prose()?.includes("打开窗户"));
          await click("返回");
          return {videos,checked,opened,resumed};
        } finally {api.invoke=original;}
      })()
    `);
    assert.deepEqual(result.videos,[true,false]);
    assert.deepEqual(result.checked,["/quark/讲座.TS","/quark/main.ts"]);
    assert.deepEqual(result.opened,["/quark/短篇.txt","/quark/短篇.txt"]);
    assert.equal(result.resumed,true);
    assert.deepEqual(cdp.pageErrors,[]);
  });
});
