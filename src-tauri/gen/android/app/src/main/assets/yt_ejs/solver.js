/*
 * PureCloud Android 离线 YouTube 播放器 JS 挑战（n / sig）安全沙盒封装
 *
 * 设计要点：
 * 1. 基于公有领域（Unlicense）的 yt-dlp-ejs (lib.min.js + core.min.js)，纯 ECMAScript 零外部网络访问；
 * 2. 通过拦截传入 core.min.js 的 Function 构造器，为 player 代码注入隔离的 (globalThis, window, self,
 *    location, document, navigator, XMLHttpRequest) 作用域，确保绝对不会触碰真实 WebView window.location
 *    导致页面跳转或状态破坏；
 * 3. 按 player_id 缓存预处理后的播放器代码（最多保留 4 个版本），同版本二次解算从 ~550ms 降至 ~5ms；
 * 4. 同时兼容 Android WebView (`window.PureCloudYtSolver`) 与 Node.js 自动化测试导入。
 */
(function (root) {
  "use strict";

  function ensureStructuredClone() {
    if (typeof root.structuredClone === "function") {
      return;
    }
    root.structuredClone = function polyfillStructuredClone(value) {
      if (value === null || typeof value !== "object") {
        return value;
      }
      return JSON.parse(JSON.stringify(value));
    };
  }

  function createYoutubeChallengeSolver(libObj, coreCode) {
    ensureStructuredClone();
    if (!libObj) {
      throw new Error("yt-dlp-ejs lib.min.js is not loaded");
    }
    if (typeof coreCode !== "string" || coreCode.length < 100) {
      throw new Error("yt-dlp-ejs core.min.js is missing or empty");
    }

    var modules = libObj.lib ? libObj.lib : libObj;
    if (!modules || !modules.meriyah || !modules.astring) {
      throw new Error("yt-dlp-ejs lib does not expose meriyah/astring");
    }

    var safeRequire = function (modName) {
      if (Object.prototype.hasOwnProperty.call(modules, modName)) {
        return modules[modName];
      }
      throw new Error("Unsupported dynamic require: " + modName);
    };

    // 隔离 player 预处理产物中的 `globalThis.location = ...` / `globalThis.window.location = ...`，
    // 防止在真实 Android WebView 中修改真实 window.location 触发页面导航或 SecurityError。
    var SandboxedFunction = function () {
      var args = Array.prototype.slice.call(arguments);
      if (args.length === 2 && args[0] === "_result" && typeof args[1] === "string") {
        var playerCode = args[1];
        var compiled = new Function(
          "_result",
          "globalThis",
          "window",
          "self",
          "location",
          "document",
          "navigator",
          "XMLHttpRequest",
          playerCode
        );
        return function runSandboxedPlayer(resultHolder) {
          var fakeLoc =
            typeof URL === "function"
              ? new URL("https://www.youtube.com/watch?v=yt-dlp-wins")
              : {
                  hash: "",
                  host: "www.youtube.com",
                  hostname: "www.youtube.com",
                  href: "https://www.youtube.com/watch?v=yt-dlp-wins",
                  origin: "https://www.youtube.com",
                  password: "",
                  pathname: "/watch",
                  port: "",
                  protocol: "https:",
                  search: "?v=yt-dlp-wins",
                  username: "",
                };
          var fakeDoc = Object.create(null);
          var fakeNav = Object.create(null);
          var fakeXhr = { prototype: {} };

          // PC-BUG-009：使用 Proxy 代理而非 Object.create(window)，彻底解决 Chromium/Android WebView (Blink)
          // 在伪接收者上调用 Window WebIDL 方法/访问器（atob/btoa/setTimeout/crypto 等）触发
          // `TypeError: Illegal invocation` 的致命缺陷，同时 100% 隔离 window.location 防止任何跳转。
          var shadow = Object.create(null);
          shadow.location = fakeLoc;
          shadow.document = fakeDoc;
          shadow.navigator = fakeNav;
          shadow.XMLHttpRequest = fakeXhr;

          var boundFnCache = typeof Map === "function" ? new Map() : null;
          var forceBindNames = {
            atob: true,
            btoa: true,
            setTimeout: true,
            clearTimeout: true,
            setInterval: true,
            clearInterval: true,
            queueMicrotask: true,
            structuredClone: true,
            fetch: true,
            postMessage: true,
            matchMedia: true,
            requestAnimationFrame: true,
            cancelAnimationFrame: true,
          };

          var fakeGlobal;
          if (typeof Proxy === "function") {
            fakeGlobal = new Proxy(shadow, {
              get: function (target, prop) {
                if (prop === "window" || prop === "self" || prop === "globalThis") {
                  return fakeGlobal;
                }
                if (Object.prototype.hasOwnProperty.call(target, prop)) {
                  return target[prop];
                }
                var val;
                try {
                  val = Reflect.get(root, prop, root);
                } catch (_e) {
                  val = root[prop];
                }
                if (typeof val === "function") {
                  var shouldBind =
                    (typeof prop === "string" && forceBindNames[prop]) ||
                    (val.prototype === undefined &&
                      prop !== "eval" &&
                      prop !== "parseInt" &&
                      prop !== "parseFloat" &&
                      prop !== "isNaN" &&
                      prop !== "isFinite" &&
                      prop !== "decodeURI" &&
                      prop !== "decodeURIComponent" &&
                      prop !== "encodeURI" &&
                      prop !== "encodeURIComponent");
                  if (shouldBind) {
                    if (boundFnCache && boundFnCache.has(val)) {
                      return boundFnCache.get(val);
                    }
                    var bound = val.bind(root);
                    if (boundFnCache) {
                      boundFnCache.set(val, bound);
                    }
                    return bound;
                  }
                }
                return val;
              },
              set: function (target, prop, value) {
                target[prop] = value;
                return true;
              },
              has: function (target, prop) {
                if (
                  prop === "window" ||
                  prop === "self" ||
                  prop === "globalThis" ||
                  Object.prototype.hasOwnProperty.call(target, prop)
                ) {
                  return true;
                }
                return prop in root;
              },
              deleteProperty: function (target, prop) {
                if (Object.prototype.hasOwnProperty.call(target, prop)) {
                  delete target[prop];
                }
                return true;
              },
            });
          } else {
            fakeGlobal = Object.create(root);
            Object.defineProperty(fakeGlobal, "location", {
              value: fakeLoc,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "window", {
              value: fakeGlobal,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "self", {
              value: fakeGlobal,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "globalThis", {
              value: fakeGlobal,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "document", {
              value: fakeDoc,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "navigator", {
              value: fakeNav,
              writable: true,
              configurable: true,
            });
            Object.defineProperty(fakeGlobal, "XMLHttpRequest", {
              value: fakeXhr,
              writable: true,
              configurable: true,
            });
          }

          return compiled.call(
            fakeGlobal,
            resultHolder,
            fakeGlobal,
            fakeGlobal,
            fakeGlobal,
            fakeLoc,
            fakeDoc,
            fakeNav,
            fakeXhr
          );
        };
      }
      return Function.apply(this, args);
    };

    var coreFactory = new Function("require", "Function", coreCode + "\n;return jsc;");
    var jscModule = coreFactory(safeRequire, SandboxedFunction);
    var solveFn = jscModule && typeof jscModule.default === "function" ? jscModule.default : null;
    if (!solveFn) {
      throw new Error("yt-dlp-ejs core.min.js did not export default solver");
    }

    var MAX_CACHE = 4;
    var preprocessedCache = new Map();

    function rememberPreprocessed(playerId, code) {
      if (!playerId || typeof code !== "string" || !code) return;
      if (preprocessedCache.has(playerId)) {
        preprocessedCache.delete(playerId);
      }
      preprocessedCache.set(playerId, code);
      while (preprocessedCache.size > MAX_CACHE) {
        var oldestKey = preprocessedCache.keys().next().value;
        preprocessedCache.delete(oldestKey);
      }
    }

    function normalizeChallengeList(list) {
      if (!Array.isArray(list)) return [];
      var seen = Object.create(null);
      var out = [];
      for (var i = 0; i < list.length; i++) {
        var item = typeof list[i] === "string" ? list[i] : "";
        if (item && !seen[item]) {
          seen[item] = true;
          out.push(item);
        }
      }
      return out;
    }

    function solve(req) {
      if (!req || typeof req !== "object") {
        return { ok: false, error: "Invalid solver request payload" };
      }
      var playerId = typeof req.player_id === "string" ? req.player_id.trim() : "";
      var playerJs = typeof req.player_js === "string" ? req.player_js : "";
      var nList = normalizeChallengeList(req.n);
      var sigList = normalizeChallengeList(req.sig);

      if (nList.length === 0 && sigList.length === 0) {
        return { ok: true, n: {}, sig: {}, cached: false };
      }

      var cachedPreprocessed = playerId ? preprocessedCache.get(playerId) : null;
      if (!cachedPreprocessed && !playerJs) {
        return {
          ok: false,
          need_player_js: true,
          error: "Preprocessed player not cached; resend with player_js",
        };
      }

      var requests = [];
      if (nList.length > 0) {
        requests.push({ type: "n", challenges: nList });
      }
      if (sigList.length > 0) {
        requests.push({ type: "sig", challenges: sigList });
      }

      var inputPayload = cachedPreprocessed
        ? {
            type: "preprocessed",
            preprocessed_player: cachedPreprocessed,
            requests: requests,
          }
        : {
            type: "player",
            player: playerJs,
            requests: requests,
            output_preprocessed: Boolean(playerId),
          };

      var rawOut = solveFn(inputPayload);
      if (!rawOut || rawOut.type !== "result" || !Array.isArray(rawOut.responses)) {
        return {
          ok: false,
          error: "Unexpected EJS output: " + JSON.stringify(rawOut || null),
        };
      }

      if (!cachedPreprocessed && playerId && typeof rawOut.preprocessed_player === "string") {
        rememberPreprocessed(playerId, rawOut.preprocessed_player);
      }

      var nResult = {};
      var sigResult = {};
      var errors = [];
      var idx = 0;

      if (nList.length > 0) {
        var nr = rawOut.responses[idx++];
        if (nr && nr.type === "result" && nr.data) {
          nResult = nr.data;
        } else {
          errors.push("n: " + (nr && nr.error ? nr.error : "missing result"));
        }
      }
      if (sigList.length > 0) {
        var sr = rawOut.responses[idx++];
        if (sr && sr.type === "result" && sr.data) {
          sigResult = sr.data;
        } else {
          errors.push("sig: " + (sr && sr.error ? sr.error : "missing result"));
        }
      }

      if (errors.length > 0) {
        return {
          ok: false,
          error: errors.join("; "),
          n: nResult,
          sig: sigResult,
          cached: Boolean(cachedPreprocessed),
        };
      }

      return {
        ok: true,
        n: nResult,
        sig: sigResult,
        cached: Boolean(cachedPreprocessed),
      };
    }

    return {
      solve: solve,
      cacheSize: function () {
        return preprocessedCache.size;
      },
      clearCache: function () {
        preprocessedCache.clear();
      },
    };
  }

  root.__cgCreateYoutubeSolver = createYoutubeChallengeSolver;

  // Node.js / CommonJS 测试导出支持
  if (typeof module === "object" && module && module.exports) {
    module.exports = { createYoutubeChallengeSolver: createYoutubeChallengeSolver };
  }

  // Android 离屏 WebView 自动初始化挂载
  if (root.PureCloudYtSolver) {
    var activeSolver = null;
    var initError = null;
    try {
      var coreText = root.PureCloudYtSolver.getCoreScript();
      activeSolver = createYoutubeChallengeSolver(root.lib, coreText);
      root.__cgSolverReady = true;
    } catch (e) {
      initError = e && e.message ? String(e.message) : String(e);
      root.__cgSolverReady = false;
      root.__cgSolverInitError = initError;
    }

    root.__cgSolveRequest = function (reqId) {
      var idStr = String(reqId);
      try {
        if (!activeSolver) {
          throw new Error(initError || "YouTube JS solver not initialized");
        }
        var raw = root.PureCloudYtSolver.takeRequest(idStr);
        var parsed = JSON.parse(raw);
        var res = activeSolver.solve(parsed);
        root.PureCloudYtSolver.deliverResult(idStr, JSON.stringify(res));
      } catch (err) {
        var msg = err && err.stack ? String(err.stack) : String(err);
        root.PureCloudYtSolver.deliverResult(
          idStr,
          JSON.stringify({ ok: false, error: msg })
        );
      }
    };
  }
})(typeof globalThis !== "undefined" ? globalThis : window);
