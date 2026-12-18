/**
 * PC-BUG-008 回归测试：Android 离线 WebView YouTube JS 挑战解算沙盒（yt-dlp-ejs + solver.js）
 * 与 Kotlin 回环服务安全契约校验。
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const assetsDir = path.join(
  repoRoot,
  "src-tauri",
  "gen",
  "android",
  "app",
  "src",
  "main",
  "assets",
  "yt_ejs"
);
const kotlinDir = path.join(
  repoRoot,
  "src-tauri",
  "gen",
  "android",
  "app",
  "src",
  "main",
  "java",
  "com",
  "cloudglass",
  "app"
);

// 1. 校验 APK 离线资源完整就位
const requiredAssets = ["lib.min.js", "core.min.js", "solver.js", "index.html", "LICENSE"];
for (const name of requiredAssets) {
  const full = path.join(assetsDir, name);
  assert.ok(fs.existsSync(full), `Missing Android yt_ejs asset: ${full}`);
  assert.ok(fs.statSync(full).size > 0, `Empty Android yt_ejs asset: ${full}`);
}

const libCode = fs.readFileSync(path.join(assetsDir, "lib.min.js"), "utf8");
const coreCode = fs.readFileSync(path.join(assetsDir, "core.min.js"), "utf8");
const solverCode = fs.readFileSync(path.join(assetsDir, "solver.js"), "utf8");
const indexHtml = fs.readFileSync(path.join(assetsDir, "index.html"), "utf8");
assert.ok(indexHtml.includes("<!-- CG_YT_LIB_SCRIPT -->"));
assert.ok(indexHtml.includes("<!-- CG_YT_SOLVER_SCRIPT -->"));
assert.doesNotMatch(indexHtml, /<script[^>]+\bsrc\s*=/i);

// 2. 在严格模拟 Android WebView（含不可覆写 window.location、且刻意删除 structuredClone 模拟旧内核）中执行真实 solver.js
let attemptedNavigation = false;
const webviewEnv = {
  URL,
  URLSearchParams,
  console,
  setTimeout,
  clearTimeout,
  document: {},
  navigator: { userAgent: "AndroidWebView-Test" },
  XMLHttpRequest: function MockXhr() {},
};
webviewEnv.window = webviewEnv;
webviewEnv.self = webviewEnv;
webviewEnv.globalThis = webviewEnv;
Object.defineProperty(webviewEnv, "location", {
  get() {
    return { href: "https://cg-yt-solver.invalid/index.html" };
  },
  set(v) {
    attemptedNavigation = true;
    throw new Error(`FORBIDDEN_WEBVIEW_NAVIGATION:${v}`);
  },
  configurable: false,
});

const ctx = vm.createContext(webviewEnv);
vm.runInContext(libCode, ctx);
vm.runInContext(solverCode, ctx);

assert.equal(typeof ctx.__cgCreateYoutubeSolver, "function", "solver.js 应暴露 __cgCreateYoutubeSolver");
const solver = ctx.__cgCreateYoutubeSolver(ctx.lib, coreCode);
assert.equal(typeof ctx.structuredClone, "function", "旧版 WebView 缺失 structuredClone 时应自动 polyfill");

// 3. 验证未命中缓存且未传 player_js 时返回 need_player_js: true（触发 Rust 自动携带 player_js 重试）
const missRes = solver.solve({
  player_id: "player_pc_bug_008_test",
  n: ["abc123"],
});
assert.equal(missRes.ok, false);
assert.equal(missRes.need_player_js, true);

// 4. 构造符合 YouTube 播放器 IIFE 结构与 yt-dlp-ejs `alr`/`yes` 特征的最小模拟 player.js，
//    实测 n 与 sig 双挑战解算、防跳转与缓存命中
const syntheticYoutubePlayerJs = `
var _yt_player = {};
(function(g) {
  "use strict";
  function UrlHolder(rawUrl, keyName, keyVal) {
    this._map = Object.create(null);
    if (keyName && keyVal !== undefined) {
      this._map[keyName] = keyVal;
    }
  }
  UrlHolder.prototype.set = function(k, v) { this._map[k] = v; };
  UrlHolder.prototype.get = function(k) { return this._map[k]; };
  UrlHolder.prototype.clone = function() { return this; };
  UrlHolder.prototype.finalizeChallenge = function() {
    if (this._map["n"]) {
      this._map["n"] = "N_SOLVED_" + this._map["n"].split("").reverse().join("");
    }
    if (this._map["s"]) {
      this._map["s"] = "SIG_SOLVED_" + this._map["s"].toUpperCase();
    }
  };
  var makeUrl = function(rawUrl, k, v) {
    var u = new UrlHolder(rawUrl, k, v);
    u.set("alr", "yes");
    return u;
  };
  g.makeUrl = makeUrl;
})(_yt_player);
`;

const firstSolve = solver.solve({
  player_id: "player_pc_bug_008_test",
  player_js: syntheticYoutubePlayerJs,
  n: ["helloN"],
  sig: ["abcSig"],
});

assert.equal(attemptedNavigation, false, "解算过程严禁修改真实 window.location 触发页面跳转");
assert.equal(firstSolve.ok, true, `首次解算应成功: ${JSON.stringify(firstSolve)}`);
assert.equal(firstSolve.cached, false);
assert.equal(firstSolve.n.helloN, "N_SOLVED_Nolleh");
assert.equal(firstSolve.sig.abcSig, "SIG_SOLVED_ABCSIG");
assert.equal(solver.cacheSize(), 1, "首次解算后应缓存 preprocessed_player");

// 5. 同一 player_id 二次调用不传 player_js，验证缓存命中且输出一致
const secondSolve = solver.solve({
  player_id: "player_pc_bug_008_test",
  n: ["xyz9"],
  sig: ["defSig"],
});
assert.equal(attemptedNavigation, false);
assert.equal(secondSolve.ok, true, `缓存命中解算应成功: ${JSON.stringify(secondSolve)}`);
assert.equal(secondSolve.cached, true);
assert.equal(secondSolve.n.xyz9, "N_SOLVED_9zyx");
assert.equal(secondSolve.sig.defSig, "SIG_SOLVED_DEFSIG");

// 6. 校验 Android Kotlin 回环解算服务与 ProGuard 保留规则契约
const ktSolver = fs.readFileSync(path.join(kotlinDir, "YoutubeChallengeSolverServer.kt"), "utf8");
assert.ok(ktSolver.includes('InetAddress.getByName("127.0.0.1")'), "必须严格绑定 127.0.0.1 回环");
assert.ok(ktSolver.includes("MessageDigest.isEqual"), "Token 必须恒定时间校验");
assert.ok(ktSolver.includes("android_yt_solver_bridge.json"), "必须原子写入桥接发现文件");
assert.ok(ktSolver.includes("override fun shouldOverrideUrlLoading"), "必须拦截一切跳转");
assert.ok(ktSolver.includes("blockNetworkLoads = true"), "离线 WebView 禁止网络加载");
assert.ok(ktSolver.includes("override fun onRenderProcessGone"), "必须处理 WebView 渲染进程回收");

const mainKt = fs.readFileSync(path.join(kotlinDir, "MainActivity.kt"), "utf8");
assert.ok(mainKt.includes("YoutubeChallengeSolverServer.ensureStarted"), "MainActivity 必须预启动解算桥接服务");
assert.ok(mainKt.includes("cg-yt-solver.invalid"), "ProxyController 必须放行虚拟离线域名");

const svcKt = fs.readFileSync(path.join(kotlinDir, "OpenListForegroundService.kt"), "utf8");
assert.ok(svcKt.includes("YoutubeChallengeSolverServer.ensureStarted"), "前台守护服务必须兜底启动解算桥接服务");

const proguard = fs.readFileSync(
  path.join(repoRoot, "src-tauri", "gen", "android", "app", "proguard-rules.pro"),
  "utf8"
);
assert.ok(proguard.includes("com.cloudglass.app.YoutubeChallengeSolverServer"), "R8/ProGuard 必须保留解算桥类");

console.log("[PC-BUG-008] Android YouTube offline JS solver sandbox & wiring tests passed.");
