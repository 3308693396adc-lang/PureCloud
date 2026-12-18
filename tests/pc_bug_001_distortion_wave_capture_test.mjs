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
  throw new Error("未检测到 Microsoft Edge 或 Google Chrome，无法执行 PC-BUG-001 浏览器级回归测试");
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
    name: "pc-bug-001-regression-harness",
    configureServer(server) {
      server.middlewares.use("/__pc_bug_001__.html", async (_req, res) => {
        const rawHtml = `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>PC-BUG-001 Regression Test</title>
</head>
<body class="cg-canvas-bg">
  <div id="root"></div>
  <div id="lab" style="position:fixed;left:24px;top:24px;z-index:10;"></div>
  <script>
    const listeners = new Map();
    let cbId = 1;
    const callbacks = new Map();
    const fakeJob = {
      jobId: "job-reg-1",
      stagingItemId: "stg-reg-1",
      provider: "aliyun",
      srcDir: "/aliyun",
      dstDir: "/quark",
      name: "心理学教程合集",
      fullPath: "/aliyun/心理学教程合集",
      size: 0,
      isDir: true,
      operation: "move",
      conflictPolicy: "rename",
      state: "running",
      progress: 0,
      filesTotal: 2,
      filesDone: 0,
      filesFailed: 0,
      verifiedFiles: 0,
      speedBps: 0,
      statusText: "正在目标盘创建目录结构 (共0个子目录)...",
      error: null,
      mismatchDetails: [],
      circuitBroken: false,
      sourceDeleted: false,
      sameDriveFastMove: false,
      renameTo: null,
      createdAt: Date.now()
    };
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
        if (cmd === "plugin:event|listen") {
          const ev = payload.event;
          if (!listeners.has(ev)) listeners.set(ev, new Set());
          listeners.get(ev).add(payload.handler);
          return payload.handler;
        }
        if (cmd === "plugin:event|unlisten") return null;
        if (cmd === "staging_list_cloud_copy_jobs") return [];
        if (cmd === "get_transfer_queue") {
          return { concurrency_limit: 6, active_count: 0, total_speed_bps: 0, tasks: [] };
        }
        if (cmd === "staging_start_cloud_copy_jobs") {
          setTimeout(() => {
            const set = listeners.get("cloud-copy-job-updated");
            if (set) {
              for (const hid of set) {
                const fn = callbacks.get(hid);
                if (fn) fn({ event: "cloud-copy-job-updated", payload: fakeJob });
              }
            }
          }, 15);
          return [fakeJob];
        }
        return null;
      }
    };
  </script>
  <script type="module" src="/@pc-bug-001-entry.js"></script>
</body>
</html>`;
        const html = await server.transformIndexHtml("/__pc_bug_001__.html", rawHtml);
        res.setHeader("Content-Type", "text/html; charset=utf-8");
        res.end(html);
      });
    },
    resolveId(id) {
      if (id === "/@pc-bug-001-entry.js") return "\0pc-bug-001-entry.js";
      return null;
    },
    load(id) {
      if (id !== "\0pc-bug-001-entry.js") return null;
      return `
import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import "/src/styles/index.css";
import { TransferBasket } from "/src/components/Transfer/TransferBasket";
import { snapshot, backgroundOf } from "/src/lib/distortion-waves/capture";
import { WaveController } from "/src/lib/distortion-waves/controller";

// Intercept SVG data URLs passed to Image.src during snapshot() so tests can assert exact serialized markup
const capturedSvgs = [];
const srcDesc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, "src");
if (srcDesc && srcDesc.set) {
  Object.defineProperty(HTMLImageElement.prototype, "src", {
    configurable: true,
    get: srcDesc.get,
    set(val) {
      if (typeof val === "string" && val.startsWith("data:image/svg+xml;charset=utf-8,")) {
        const raw = val.slice("data:image/svg+xml;charset=utf-8,".length);
        try {
          capturedSvgs.push(decodeURIComponent(raw));
        } catch {
          capturedSvgs.push(raw);
        }
      }
      return srcDesc.set.call(this, val);
    },
  });
}

function Harness() {
  const [items, setItems] = useState([
    {
      kind: "vfs",
      id: "stg-reg-1",
      provider: "aliyun",
      srcDir: "/aliyun",
      name: "心理学教程合集",
      fullPath: "/aliyun/心理学教程合集",
      size: 120 * 1024 * 1024,
      isDir: true
    }
  ]);
  const [expanded, setExpanded] = useState(true);
  return React.createElement(
    "div",
    {
      className: "cg-canvas-bg relative h-screen w-screen overflow-hidden",
      style: { "--cg-sidebar-offset": "0px" }
    },
    React.createElement(TransferBasket, {
      stagingItems: items,
      currentPath: "/quark",
      mountedPaths: ["/aliyun", "/quark"],
      expanded,
      onToggleExpand: (v) => setExpanded(v ?? !expanded),
      onRemoveStagingItem: (id) => setItems((prev) => prev.filter((x) => x.id !== id)),
      onClearStaging: () => setItems([]),
      onToast: () => {},
      onTaskCompleted: () => {},
    })
  );
}

function analyzeCanvasDarkPixels(canvas) {
  const ctx = canvas.getContext("2d");
  const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
  let dark = 0;
  const total = canvas.width * canvas.height;
  for (let i = 0; i < data.length; i += 4) {
    if (data[i] < 40 && data[i + 1] < 40 && data[i + 2] < 40) dark++;
  }
  return { dark, total, darkRatioPct: (dark / Math.max(total, 1)) * 100 };
}

function findDanglingStyleWithoutWidth(svgMarkup) {
  const styleAttrRe = /style="([^"]*)"/g;
  const violations = [];
  const pairs = [
    ["border-top-style", "border-top-width"],
    ["border-right-style", "border-right-width"],
    ["border-bottom-style", "border-bottom-width"],
    ["border-left-style", "border-left-width"],
    ["outline-style", "outline-width"],
    ["column-rule-style", "column-rule-width"],
  ];
  let m;
  while ((m = styleAttrRe.exec(svgMarkup))) {
    const decl = m[1];
    for (const [sProp, wProp] of pairs) {
      const sm = decl.match(new RegExp("(?:^|;)\\\\s*" + sProp + "\\\\s*:\\\\s*([^;]+)"));
      if (!sm) continue;
      const sv = sm[1].trim().toLowerCase();
      if (sv === "none" || sv === "hidden") continue;
      const wm = decl.match(new RegExp("(?:^|;)\\\\s*" + wProp + "\\\\s*:\\\\s*([^;]+)"));
      if (!wm) {
        violations.push(sProp + ":" + sv + " (missing " + wProp + ")");
      }
    }
  }
  // Also inspect pseudo-element rules in <style>...</style>
  const ruleRe = /\\.dw\\d+::(?:before|after)\\{([^}]*)\\}/g;
  while ((m = ruleRe.exec(svgMarkup))) {
    const decl = m[1];
    for (const [sProp, wProp] of pairs) {
      const sm = decl.match(new RegExp("(?:^|;)\\\\s*" + sProp + "\\\\s*:\\\\s*([^;]+)"));
      if (!sm) continue;
      const sv = sm[1].trim().toLowerCase();
      if (sv === "none" || sv === "hidden") continue;
      const wm = decl.match(new RegExp("(?:^|;)\\\\s*" + wProp + "\\\\s*:\\\\s*([^;]+)"));
      if (!wm) {
        violations.push("pseudo " + sProp + ":" + sv + " (missing " + wProp + ")");
      }
    }
  }
  return violations;
}

window.__pcBug001 = {
  async runTransferPanelSnapshotTest() {
    const root = document.querySelector("[data-distortion-wave]");
    if (!root) throw new Error("Missing [data-distortion-wave]");
    const rect = root.getBoundingClientRect();
    const cs = getComputedStyle(root);
    const bl = parseFloat(cs.borderLeftWidth) || 0;
    const bt = parseFloat(cs.borderTopWidth) || 0;
    const br = parseFloat(cs.borderRightWidth) || 0;
    const bb = parseFloat(cs.borderBottomWidth) || 0;
    const w = Math.max(rect.width - bl - br, 1);
    const h = Math.max(rect.height - bt - bb, 1);
    const scale = window.devicePixelRatio || 1;
    const canvasEl = root.querySelector("canvas[data-dw-skip]");
    const contentLayer = root.querySelector('[data-dw-layer="content"]');
    const beforeLen = capturedSvgs.length;
    const shot = await snapshot(root, {
      width: w,
      height: h,
      scale,
      background: backgroundOf(root),
      skip(el) {
        return el === canvasEl || el.hasAttribute("data-dw-skip") || el.hasAttribute("data-dw-live");
      },
      force: (el) =>
        el === root
          ? {
              "border-radius": "0",
              position: "absolute",
              left: (-bl) + "px",
              top: (-bt) + "px",
              right: "auto",
              bottom: "auto",
              margin: "0",
              transform: "none",
              translate: "none",
              rotate: "none",
              scale: "none",
              opacity: "1",
              visibility: "visible",
              width: rect.width + "px",
              height: rect.height + "px",
              "box-sizing": "border-box",
              "min-width": "0",
              "min-height": "0",
              "max-width": "none",
              "max-height": "none",
            }
          : el === contentLayer
          ? { opacity: "1", visibility: "visible" }
          : undefined,
    });
    const svg = capturedSvgs[capturedSvgs.length - 1] || "";
    const stats = analyzeCanvasDarkPixels(shot.canvas);
    const dangling = findDanglingStyleWithoutWidth(svg);
    return {
      capturedNewSvg: capturedSvgs.length > beforeLen,
      width: shot.canvas.width,
      height: shot.canvas.height,
      svgLength: svg.length,
      darkRatioPct: Number(stats.darkRatioPct.toFixed(3)),
      danglingCount: dangling.length,
      danglingSample: dangling.slice(0, 8),
      dataUrl: shot.canvas.toDataURL("image/png"),
      clip: { x: rect.left, y: rect.top, width: rect.width, height: rect.height },
    };
  },

  async runPseudoAndZeroWidthBorderTest() {
    const lab = document.getElementById("lab");
    const styleEl = document.createElement("style");
    styleEl.textContent = \`
      .pc001-box { width: 220px; height: 90px; background: #ffffff; position: relative; border: 0 solid #09090b; outline: 0 solid #09090b; column-count: 2; column-rule: 0 solid #09090b; }
      .pc001-box::before { content: ""; position: absolute; left: 12px; top: 12px; width: 40px; height: 24px; background: #ffffff; border: 0 solid #09090b; outline: 0 solid #09090b; }
      .pc001-box::after { content: ""; position: absolute; right: 12px; bottom: 12px; width: 40px; height: 24px; background: #ffffff; border: 0 solid #09090b; }
    \`;
    document.head.appendChild(styleEl);
    const host = document.createElement("div");
    host.className = "pc001-box";
    host.innerHTML = '<div style="width:100%;height:100%;background:#ffffff;border:0 solid #09090b;outline:0 solid #09090b;"></div>';
    lab.appendChild(host);
    try {
      const shot = await snapshot(host, {
        width: 220,
        height: 90,
        scale: window.devicePixelRatio || 1,
        background: "#ffffff",
      });
      const svg = capturedSvgs[capturedSvgs.length - 1] || "";
      const stats = analyzeCanvasDarkPixels(shot.canvas);
      const dangling = findDanglingStyleWithoutWidth(svg);
      return {
        darkPixels: stats.dark,
        darkRatioPct: Number(stats.darkRatioPct.toFixed(4)),
        danglingCount: dangling.length,
        danglingSample: dangling.slice(0, 8),
      };
    } finally {
      host.remove();
      styleEl.remove();
    }
  },

  async runScrollbarPreservationTest() {
    const lab = document.getElementById("lab");
    const host = document.createElement("div");
    host.style.cssText = "width:280px;height:120px;background:#ffffff;overflow-y:auto;padding:8px;";
    for (let i = 0; i < 10; i++) {
      const row = document.createElement("div");
      row.style.cssText = "height:28px;margin-bottom:6px;background:#f8fafc;border-radius:8px;";
      row.textContent = "Item " + i;
      host.appendChild(row);
    }
    lab.appendChild(host);
    try {
      const shot = await snapshot(host, {
        width: 280,
        height: 120,
        scale: window.devicePixelRatio || 1,
        background: "#ffffff",
      });
      const svg = capturedSvgs[capturedSvgs.length - 1] || "";
      return {
        hasCustomScrollbarCss: svg.includes("::-webkit-scrollbar"),
        danglingCount: findDanglingStyleWithoutWidth(svg).length,
      };
    } finally {
      host.remove();
    }
  },

  async runResizeInvalidationTest() {
    const lab = document.getElementById("lab");
    const root = document.createElement("div");
    root.style.cssText = "display:grid;width:360px;height:140px;background:#ffffff;overflow:hidden;border-radius:16px;";
    const content = document.createElement("div");
    content.style.cssText = "grid-area:1/1;background:#ffffff;padding:12px;";
    content.textContent = "Before resize";
    root.appendChild(content);
    lab.appendChild(root);

    let captureCount = 0;
    let releaseSecondCapture = null;
    const makeSolidCanvas = (w, h, scale) => {
      const c = document.createElement("canvas");
      c.width = Math.max(1, Math.round(w * scale));
      c.height = Math.max(1, Math.round(h * scale));
      const ctx = c.getContext("2d");
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(0, 0, c.width, c.height);
      return c;
    };

    const ctrl = new WaveController(root, content, null);
    try {
      ctrl.update({
        theme: "light",
        type: "vertical",
        capture: (req) => {
          captureCount++;
          if (captureCount === 1) {
            return makeSolidCanvas(req.width, req.height, req.scale);
          }
          return new Promise((resolve) => {
            releaseSecondCapture = () => resolve(makeSolidCanvas(req.width, req.height, req.scale));
          });
        },
        prewarm: false,
        reducedMotion: "never",
      });
      await ctrl.prepare();
      const beforeResizeReady = ctrl.debug.content.ready;
      const beforeHeight = ctrl.debug.geometry?.h;

      ctrl.play();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      // Simulate TransferBasket switching tab / receiving a job card mid-wave (height doubles)
      root.style.height = "280px";
      content.textContent = "After resize with tall job card";
      // Wait 2 rAFs so ResizeObserver fires and draw() executes measure() at new height while 2nd capture is still pending
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const whileNewCapturePending = {
        height: ctrl.debug.geometry?.h,
        ready: ctrl.debug.content.ready,
        gain: ctrl.debug.gain,
        captureCount,
      };

      // Release the 2nd capture and verify ready recovers cleanly at new size
      if (releaseSecondCapture) releaseSecondCapture();
      let landedAtNewSize = false;
      for (let i = 0; i < 40; i++) {
        if (ctrl.debug.content.ready && Math.abs((ctrl.debug.geometry?.h || 0) - 280) < 2) {
          landedAtNewSize = true;
          break;
        }
        await new Promise((r) => setTimeout(r, 25));
      }

      return {
        beforeResizeReady,
        beforeHeight,
        whileNewCapturePending,
        landedAtNewSize,
        finalHeight: ctrl.debug.geometry?.h,
      };
    } finally {
      if (releaseSecondCapture) releaseSecondCapture();
      ctrl.destroy();
      root.remove();
    }
  },

  async clickMoveAndCheckWaveLifecycle() {
    const waveRoot = document.querySelector("[data-distortion-wave]");
    let sawCanvasMount = Boolean(waveRoot?.querySelector("canvas[data-dw-skip]"));
    const mo = new MutationObserver(() => {
      if (waveRoot?.querySelector("canvas[data-dw-skip]")) sawCanvasMount = true;
    });
    if (waveRoot) mo.observe(waveRoot, { childList: true, subtree: true });

    try {
      const btns = Array.from(document.querySelectorAll("button"));
      const moveBtn = btns.find((b) => b.textContent && b.textContent.includes("安全移动至当前目录"));
      if (!moveBtn) throw new Error("未找到安全移动至当前目录按钮");
      moveBtn.click();

      // Poll deterministically for both tab switch and WebGL canvas mount (handles headless rAF latency)
      let hasQueueTabActive = false;
      for (let i = 0; i < 60; i++) {
        if (waveRoot?.querySelector("canvas[data-dw-skip]")) sawCanvasMount = true;
        if (
          Array.from(document.querySelectorAll("button")).find(
            (b) => b.textContent && b.textContent.includes("传输队列 (1)")
          )
        ) {
          hasQueueTabActive = true;
        }
        if (hasQueueTabActive && sawCanvasMount) break;
        await new Promise((r) => setTimeout(r, 40));
      }

      // Wait for wave to finish and trigger onFinish -> release()
      let canvasReleased = false;
      for (let i = 0; i < 80; i++) {
        if (!waveRoot?.querySelector("canvas[data-dw-skip]")) {
          canvasReleased = true;
          break;
        }
        await new Promise((r) => setTimeout(r, 100));
      }
      return {
        hasQueueTabActive,
        hasCanvasDuringWave: sawCanvasMount,
        canvasReleased,
      };
    } finally {
      mo.disconnect();
    }
  },
};

createRoot(document.getElementById("root")).render(React.createElement(Harness));
`;
    },
  };
}

describe("PC-BUG-001: TransferBasket DistortionWave 快照渲染与尺寸突变回归测试", () => {
  let server;
  let browser;
  let cdp;
  let userDataDir;

  before(async () => {
    const vitePort = await findFreePort();
    const cdpPort = await findFreePort();
    server = await createServer({
      root: REPO_DIR,
      configFile: false,
      plugins: [react(), tailwindcss(), buildHarnessPlugin()],
      server: {
        port: vitePort,
        strictPort: true,
        host: "127.0.0.1",
        watch: null,
      },
      logLevel: "error",
    });
    await server.listen();

    const browserExe = findBrowserExecutable();
    userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "purecloud-pc-bug-001-"));
    browser = spawn(
      browserExe,
      [
        "--headless=new",
        "--disable-gpu-sandbox",
        "--enable-webgl",
        "--use-gl=angle",
        "--use-angle=swiftshader",
        "--enable-unsafe-swiftshader",
        "--ignore-gpu-blocklist",
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${userDataDir}`,
        "--window-size=1024,672",
        "about:blank",
      ],
      { stdio: "ignore" }
    );

    let wsUrl = null;
    for (let i = 0; i < 60; i++) {
      try {
        const res = await fetch(`http://127.0.0.1:${cdpPort}/json/list`);
        const list = await res.json();
        const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
        if (page) {
          wsUrl = page.webSocketDebuggerUrl;
          break;
        }
      } catch {
        // retry until CDP starts
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.ok(wsUrl, "Edge/Chrome CDP 调试端口未能就绪");

    cdp = await createCdpClient(wsUrl);
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1024,
      height: 672,
      deviceScaleFactor: 1.5,
      mobile: false,
    });
    await cdp.send("Page.navigate", { url: `http://127.0.0.1:${vitePort}/__pc_bug_001__.html` });

    let ready = false;
    for (let i = 0; i < 80; i++) {
      ready = await cdp.evalAsync(
        `Boolean(window.__pcBug001 && document.querySelector("[data-distortion-wave]"))`
      );
      if (ready) break;
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.equal(ready, true, "测试页面未能在超时前挂载 TransferBasket");
    await new Promise((r) => setTimeout(r, 300));
  });

  after(async () => {
    try {
      await cdp?.send("Browser.close");
    } catch {}
    try {
      cdp?.close();
    } catch {}
    if (browser && browser.exitCode === null) {
      try {
        browser.kill();
      } catch {}
      await Promise.race([
        new Promise((resolve) => browser.once("exit", resolve)),
        new Promise((resolve) => setTimeout(resolve, 1500)),
      ]);
    }
    try {
      await server?.close();
    } catch {}
    if (userDataDir) {
      try {
        fs.rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 120 });
      } catch {
        // Windows Edge helper process may briefly hold lock on temp profile dir
      }
    }
  });

  test("1. 点击传输后波浪平滑启动并完整释放 WebGL Canvas，无运行时异常", async () => {
    const lifecycle = await cdp.evalAsync(`window.__pcBug001.clickMoveAndCheckWaveLifecycle()`);
    assert.equal(lifecycle.hasQueueTabActive, true, "点击移动后应立即切换至传输队列页签");
    assert.equal(lifecycle.hasCanvasDuringWave, true, "波浪播放期间应挂载 DistortionWave Canvas");
    assert.equal(lifecycle.canvasReleased, true, "波浪结束后应立即释放 WebGL Canvas 防残影");
    assert.equal(cdp.pageErrors.length, 0, `页面存在未捕获异常: ${cdp.pageErrors.join("; ")}`);
  });

  test("2. Tailwind v4 border:0 solid 下 TransferBasket 快照严禁出现 3px 黑框或悬空 border-style", async () => {
    const snap = await cdp.evalAsync(`window.__pcBug001.runTransferPanelSnapshotTest()`);
    assert.equal(snap.capturedNewSvg, true, "snapshot() 应实际产出 SVG 快照");
    assert.equal(
      snap.danglingCount,
      0,
      `快照存在未配对 width 的悬空 *-style 声明（会回退为 3px 粗黑框）: ${snap.danglingSample.join(", ")}`
    );
    assert.ok(
      snap.darkRatioPct < 3.5,
      `中转栏快照暗像素占比异常偏高 (${snap.darkRatioPct}% >= 3.5%)，疑似渲染出大面积粗黑框`
    );
  });

  test("3. 含 ::before / ::after 伪元素及 outline/column-rule 0px solid 时快照同样零黑框", async () => {
    const res = await cdp.evalAsync(`window.__pcBug001.runPseudoAndZeroWidthBorderTest()`);
    assert.equal(
      res.danglingCount,
      0,
      `伪元素或 outline/column-rule 存在悬空 *-style 声明: ${res.danglingSample.join(", ")}`
    );
    assert.equal(
      res.darkPixels,
      0,
      `纯白测试卡片快照不应出现任何黑色像素 (实测 darkPixels=${res.darkPixels}, ratio=${res.darkRatioPct}%)`
    );
  });

  test("4. 真实滚动容器快照保留自定义 ::-webkit-scrollbar 细滚动条样式", async () => {
    const res = await cdp.evalAsync(`window.__pcBug001.runScrollbarPreservationTest()`);
    assert.equal(
      res.hasCustomScrollbarCss,
      true,
      "SVG 快照 <style> 应保留页面自定义 ::-webkit-scrollbar 细滚动条样式以对齐布局宽度"
    );
    assert.equal(res.danglingCount, 0, "滚动容器快照不应存在悬空 *-style 声明");
  });

  test("5. WaveController 播放中容器高度突变时立即失效旧尺寸纹理，禁止拉伸旧快照", async () => {
    const res = await cdp.evalAsync(`window.__pcBug001.runResizeInvalidationTest()`);
    assert.equal(res.beforeResizeReady, true, "resize 前预热快照应就绪");
    assert.ok(Math.abs(res.beforeHeight - 140) < 2, `resize 前高度应为 140px，实测 ${res.beforeHeight}`);
    assert.ok(
      Math.abs(res.whileNewCapturePending.height - 280) < 2,
      `resize 后应已更新几何高度为 280px，实测 ${res.whileNewCapturePending.height}`
    );
    assert.equal(
      res.whileNewCapturePending.ready,
      false,
      "尺寸突变后在新尺寸快照完成前，旧尺寸 slot.ready 必须立即置 false 防止拉伸旧纹理"
    );
    assert.equal(
      res.whileNewCapturePending.gain,
      0,
      `尺寸突变后等待新快照期间镜头增益应回落为 0（仅显示纯色光晕），实测 gain=${res.whileNewCapturePending.gain}`
    );
    assert.equal(res.landedAtNewSize, true, "新尺寸快照到达后应自动恢复 ready");
    assert.ok(Math.abs(res.finalHeight - 280) < 2, `最终几何高度应为 280px，实测 ${res.finalHeight}`);
  });
});
