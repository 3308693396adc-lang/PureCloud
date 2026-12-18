import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";

const asset = (name) => fs.readFileSync(new URL(
  "../src-tauri/gen/android/app/src/main/assets/yt_ejs/" + name,
  import.meta.url,
), "utf8");

function startOfflineSolver(getCoreScript) {
  const markup = asset("index.html");
  assert.doesNotMatch(markup, /<script[^>]+\bsrc\s*=/i);
  assert.match(markup, /connect-src 'none'/);
  const page = markup
    .replace("<!-- CG_YT_LIB_SCRIPT -->", () => "<script>" + asset("lib.min.js") + "</script>")
    .replace("<!-- CG_YT_SOLVER_SCRIPT -->", () => "<script>" + asset("solver.js") + "</script>");
  const replies = [];
  const context = vm.createContext({
    PureCloudYtSolver: {
      getCoreScript,
      takeRequest: () => JSON.stringify({ player_id: "local-fixture", n: ["fixture"], sig: [] }),
      deliverResult: (requestId, raw) => replies.push({ requestId, result: JSON.parse(raw) }),
    },
    fetch: () => assert.fail("the offline bootstrap may not make a network request"),
  });
  const scripts = [...page.matchAll(/<script>([\s\S]*?)<\/script>/g)];
  assert.equal(scripts.length, 2);
  for (const [, source] of scripts) {
    vm.runInContext(source, context);
  }
  return { context, replies };
}

test("Android 内置脚本离线启动并处理本地桥请求", () => {
  const { context, replies } = startOfflineSolver(() => asset("core.min.js"));
  assert.equal(context.__cgSolverReady, true);
  assert.equal(typeof context.__cgSolveRequest, "function");
  context.__cgSolveRequest("cold");
  context.__cgSolveRequest("warm");
  assert.deepEqual(replies.map(({ requestId }) => requestId), ["cold", "warm"]);
  assert.ok(replies.every(({ result }) => result.ok === false && result.need_player_js === true));
});

test("内置脚本启动失败时提供可读取的诊断", () => {
  const { context, replies } = startOfflineSolver(() => {
    throw new Error("local test bootstrap failed");
  });
  assert.equal(context.__cgSolverReady, false);
  assert.equal(context.__cgSolverInitError, "local test bootstrap failed");
  context.__cgSolveRequest("failed");
  assert.equal(replies[0].requestId, "failed");
  assert.equal(replies[0].result.ok, false);
  assert.match(replies[0].result.error, /local test bootstrap failed/);
});
