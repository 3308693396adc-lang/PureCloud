package com.cloudglass.app

import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.util.Log
import android.webkit.ConsoleMessage
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Locale
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicLong

/**
 * PureCloud Android 本地离线 YouTube 播放器 JS 挑战（n / sig）解算桥接服务（PC-BUG-008）。
 *
 * 架构与安全约束：
 * - 严格仅绑定本地回环 `127.0.0.1:0`（随机临时端口），通过 256-bit 随机 `X-PureCloud-Bridge-Token` 鉴权；
 * - 端口与 Token 原子写入应用私有目录 `filesDir/openlist/android_yt_solver_bridge.json` 供 Rust 内核直连；
 * - 离屏 WebView 按需创建。启动脚本从 APK 内置资源直接载入，WebView 禁止网络请求与页面跳转；
 * - 全程运行于应用进程内，脱离前端弹窗生命周期，后台传输队列表达刷新直链时同样可用。
 */
object YoutubeChallengeSolverServer {
  private const val TAG = "CloudGlassYtSolver"
  private const val BRIDGE_FILE_NAME = "android_yt_solver_bridge.json"
  private const val ENGINE_VERSION = "android-webview-ejs-0.9.1"
  private const val INIT_TIMEOUT_SECONDS = 15L
  private const val SOLVE_TIMEOUT_SECONDS = 25L
  private const val MAX_HEADER_BYTES = 32 * 1024
  private const val MAX_BODY_BYTES = 16 * 1024 * 1024

  private val startLock = Any()
  private val solveLock = Any()
  private val mainHandler = Handler(Looper.getMainLooper())
  private val reqSeq = AtomicLong(0L)

  @Volatile
  private var appContext: Context? = null

  @Volatile
  private var serverSocket: ServerSocket? = null

  @Volatile
  private var bridgeToken: String = ""

  @Volatile
  private var activePort: Int = 0

  @Volatile
  private var solverSession: WebViewSession? = null

  private var cachedBootstrap: BootstrapAssets? = null

  private val workerPool = Executors.newFixedThreadPool(2) { r ->
    Thread(r, "cg-yt-solver-worker").apply { isDaemon = true }
  }

  /**
   * PC-BUG-009：Tauri v2 Android 的 `app_local_data_dir()` 返回 `context.dataDir`
   * （`/data/user/0/com.cloudglass.app`），故 Rust `paths.data_dir` 为 `<dataDir>/openlist`；
   * 而 Kotlin 守护服务长期使用 `<filesDir>/openlist`。同步写入两处目录彻底消除桥接发现盲区。
   */
  fun resolveSharedOpenListDirs(context: Context, primaryDataDir: File): List<File> {
    val out = LinkedHashMap<String, File>()
    fun addDir(dir: File?) {
      if (dir == null) return
      val key = runCatching { dir.canonicalPath }.getOrElse { dir.absolutePath }
      if (!out.containsKey(key)) {
        out[key] = dir
      }
    }
    addDir(primaryDataDir)
    addDir(File(context.filesDir, "openlist"))
    val appDataRoot = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
      context.dataDir
    } else {
      context.applicationInfo?.dataDir?.let { File(it) }
    }
    if (appDataRoot != null) {
      addDir(File(appDataRoot, "openlist"))
    }
    return out.values.toList()
  }

  fun ensureStarted(context: Context, dataDir: File) {
    synchronized(startLock) {
      appContext = context.applicationContext
      val sharedDirs = resolveSharedOpenListDirs(context.applicationContext, dataDir)
      val existing = serverSocket
      if (existing != null && !existing.isClosed && activePort > 0 && bridgeToken.isNotEmpty()) {
        for (dir in sharedDirs) {
          writeBridgeFileAtomic(dir, activePort, bridgeToken)
        }
        return
      }

      try {
        val tokenBytes = ByteArray(32)
        SecureRandom().nextBytes(tokenBytes)
        val token = tokenBytes.joinToString("") { "%02x".format(it) }

        val srv = ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"))
        val port = srv.localPort
        serverSocket = srv
        bridgeToken = token
        activePort = port

        for (dir in sharedDirs) {
          writeBridgeFileAtomic(dir, port, token)
        }

        Thread({
          acceptLoop(srv)
        }, "cg-yt-solver-http").apply {
          isDaemon = true
          start()
        }
        Log.i(TAG, "YouTube JS 解算桥接服务已启动: 127.0.0.1:$port (dirs=${sharedDirs.size})")
      } catch (e: Throwable) {
        Log.e(TAG, "启动 YouTube JS 解算桥接服务失败: ${e.message}", e)
      }
    }
  }

  private fun writeBridgeFileAtomic(dataDir: File, port: Int, token: String) {
    try {
      if (!dataDir.exists()) dataDir.mkdirs()
      val payload = JSONObject().apply {
        put("port", port)
        put("token", token)
        put("engine", ENGINE_VERSION)
      }.toString()
      val target = File(dataDir, BRIDGE_FILE_NAME)
      val tmp = File(dataDir, "$BRIDGE_FILE_NAME.tmp")
      tmp.writeText(payload, StandardCharsets.UTF_8)
      if (!tmp.renameTo(target)) {
        target.writeText(payload, StandardCharsets.UTF_8)
        runCatching { tmp.delete() }
      }
    } catch (e: Throwable) {
      Log.w(TAG, "写入 $BRIDGE_FILE_NAME 异常: ${e.message}")
    }
  }

  private fun acceptLoop(srv: ServerSocket) {
    while (!srv.isClosed) {
      try {
        val sock = srv.accept()
        workerPool.execute { handleClient(sock) }
      } catch (e: Throwable) {
        if (!srv.isClosed) {
          Log.w(TAG, "Accept 循环异常: ${e.message}")
        }
      }
    }
  }

  private fun handleClient(sock: Socket) {
    try {
      sock.soTimeout = 30_000
      val input = sock.getInputStream()
      val output = sock.getOutputStream()

      val parsed = readHttpRequest(input)
      if (parsed == null) {
        writeJsonResponse(output, 400, """{"ok":false,"error":"Malformed HTTP request"}""")
        return
      }

      val providedToken = parsed.headers["x-purecloud-bridge-token"] ?: ""
      val expectedBytes = bridgeToken.toByteArray(StandardCharsets.UTF_8)
      val providedBytes = providedToken.toByteArray(StandardCharsets.UTF_8)
      if (expectedBytes.isEmpty() || !MessageDigest.isEqual(expectedBytes, providedBytes)) {
        writeJsonResponse(output, 403, """{"ok":false,"error":"Unauthorized bridge token"}""")
        return
      }

      val pathOnly = parsed.path.substringBefore('?')
      when {
        parsed.method == "GET" && pathOnly == "/health" -> {
          val okJson = JSONObject().apply {
            put("ok", true)
            put("engine", ENGINE_VERSION)
            put("webview_ready", solverSession?.isReady() == true)
          }.toString()
          writeJsonResponse(output, 200, okJson)
        }
        parsed.method == "POST" && pathOnly == "/solve" -> {
          val resultJson = solveSerialized(parsed.body)
          writeJsonResponse(output, 200, resultJson)
        }
        else -> {
          writeJsonResponse(output, 404, """{"ok":false,"error":"Not found"}""")
        }
      }
    } catch (e: Throwable) {
      Log.w(TAG, "处理解算请求异常: ${e.message}")
      runCatching {
        val errJson = JSONObject().apply {
          put("ok", false)
          put("error", e.message ?: "Solver internal error")
        }.toString()
        writeJsonResponse(sock.getOutputStream(), 500, errJson)
      }
    } finally {
      runCatching { sock.close() }
    }
  }

  private data class ParsedHttpRequest(
    val method: String,
    val path: String,
    val headers: Map<String, String>,
    val body: String,
  )

  private fun readHttpRequest(input: InputStream): ParsedHttpRequest? {
    val headerBuf = ByteArrayOutputStream(1024)
    val tmp = ByteArray(4096)
    var headerEnd = -1
    while (headerEnd < 0) {
      val n = input.read(tmp)
      if (n <= 0) return null
      headerBuf.write(tmp, 0, n)
      val arr = headerBuf.toByteArray()
      headerEnd = findHeaderDelimiter(arr)
      if (headerEnd < 0 && arr.size > MAX_HEADER_BYTES) {
        return null
      }
    }

    val allSoFar = headerBuf.toByteArray()
    val headerStr = String(allSoFar, 0, headerEnd, StandardCharsets.ISO_8859_1)
    val lines = headerStr.split("\r\n")
    if (lines.isEmpty()) return null
    val reqParts = lines[0].split(" ")
    if (reqParts.size < 2) return null
    val method = reqParts[0].trim().uppercase(Locale.US)
    val path = reqParts[1].trim()

    val headers = HashMap<String, String>()
    for (i in 1 until lines.size) {
      val idx = lines[i].indexOf(':')
      if (idx > 0) {
        val k = lines[i].substring(0, idx).trim().lowercase(Locale.US)
        val v = lines[i].substring(idx + 1).trim()
        headers[k] = v
      }
    }

    val contentLength = headers["content-length"]?.toIntOrNull()?.coerceAtLeast(0) ?: 0
    if (contentLength > MAX_BODY_BYTES) {
      return null
    }

    val bodyStart = headerEnd + 4
    val bodyBuf = ByteArrayOutputStream(contentLength.coerceAtLeast(64))
    val initialBodyLen = (allSoFar.size - bodyStart).coerceAtLeast(0)
    if (initialBodyLen > 0) {
      val toCopy = initialBodyLen.coerceAtMost(contentLength)
      bodyBuf.write(allSoFar, bodyStart, toCopy)
    }

    while (bodyBuf.size() < contentLength) {
      val remain = contentLength - bodyBuf.size()
      val n = input.read(tmp, 0, remain.coerceAtMost(tmp.size))
      if (n <= 0) break
      bodyBuf.write(tmp, 0, n)
    }

    val body = String(bodyBuf.toByteArray(), StandardCharsets.UTF_8)
    return ParsedHttpRequest(method, path, headers, body)
  }

  private fun findHeaderDelimiter(bytes: ByteArray): Int {
    if (bytes.size < 4) return -1
    for (i in 0..bytes.size - 4) {
      if (bytes[i] == 13.toByte() &&
        bytes[i + 1] == 10.toByte() &&
        bytes[i + 2] == 13.toByte() &&
        bytes[i + 3] == 10.toByte()
      ) {
        return i
      }
    }
    return -1
  }

  private fun writeJsonResponse(output: java.io.OutputStream, status: Int, jsonBody: String) {
    val reason = when (status) {
      200 -> "OK"
      400 -> "Bad Request"
      403 -> "Forbidden"
      404 -> "Not Found"
      else -> "Internal Server Error"
    }
    val bodyBytes = jsonBody.toByteArray(StandardCharsets.UTF_8)
    val head = buildString {
      append("HTTP/1.1 ").append(status).append(' ').append(reason).append("\r\n")
      append("Content-Type: application/json; charset=utf-8\r\n")
      append("Content-Length: ").append(bodyBytes.size).append("\r\n")
      append("Connection: close\r\n")
      append("\r\n")
    }
    output.write(head.toByteArray(StandardCharsets.ISO_8859_1))
    output.write(bodyBytes)
    output.flush()
  }

  private data class BootstrapAssets(val pageUrl: String, val coreScript: String)

  private class PendingSolve(val id: String, val input: String) {
    val result = CompletableFuture<String>()
  }

  private class WebViewSession(val assets: BootstrapAssets) {
    val startup = CountDownLatch(1)
    @Volatile var view: WebView? = null
    @Volatile var pending: PendingSolve? = null
    @Volatile var startupError: String? = null
      private set

    @Synchronized
    fun finishStartup(error: String?) {
      if (startup.count == 0L) return
      startupError = error
      startup.countDown()
    }

    fun isReady(): Boolean = startup.count == 0L && startupError == null && view != null
  }

  private fun errorResponse(code: String, message: String): String = JSONObject()
    .put("ok", false)
    .put("error_code", code)
    .put("error", message)
    .toString()

  private fun solveSerialized(requestJson: String): String = synchronized(solveLock) {
    val session = try {
      ensureWebViewReadyLocked()
    } catch (e: Exception) {
      return@synchronized errorResponse("solver_initialization", e.message ?: "离线 WebView 启动失败")
    }
    val wv = session.view
      ?: return@synchronized errorResponse("solver_initialization", "离线 WebView 尚未就绪")
    val request = PendingSolve(reqSeq.incrementAndGet().toString(), requestJson)
    session.pending = request

    try {
      val posted = mainHandler.post {
        try {
          check(session.view === wv) { "离线 WebView 已退出" }
          wv.evaluateJavascript("window.__cgSolveRequest(\"${request.id}\");", null)
        } catch (e: Exception) {
          request.result.complete(errorResponse("solver_execution", e.message ?: "执行离线脚本失败"))
        }
      }
      if (!posted) {
        return@synchronized errorResponse("solver_execution", "无法调度离线 WebView")
      }
      request.result.get(SOLVE_TIMEOUT_SECONDS, TimeUnit.SECONDS)
    } catch (_: TimeoutException) {
      teardownWebViewLocked(session)
      errorResponse("solver_execution", "离线 WebView 解算超时")
    } finally {
      session.pending = null
    }
  }

  private fun loadBootstrap(ctx: Context): BootstrapAssets {
    cachedBootstrap?.let { return it }

    fun asset(name: String): String =
      ctx.assets.open("yt_ejs/$name").bufferedReader(StandardCharsets.UTF_8).use { it.readText() }

    fun inlineScript(name: String): String {
      val source = asset(name)
      check(!source.contains("</script", ignoreCase = true)) { "离线脚本格式不兼容：$name" }
      return "<script>\n$source\n</script>"
    }

    val template = asset("index.html")
    val libMarker = "<!-- CG_YT_LIB_SCRIPT -->"
    val solverMarker = "<!-- CG_YT_SOLVER_SCRIPT -->"
    check(template.contains(libMarker) && template.contains(solverMarker)) { "离线启动页缺少脚本位置" }
    val html = template.replace(libMarker, inlineScript("lib.min.js"))
      .replace(solverMarker, inlineScript("solver.js"))
    val encoded = Base64.encodeToString(html.toByteArray(StandardCharsets.UTF_8), Base64.NO_WRAP)
    return BootstrapAssets("data:text/html;charset=utf-8;base64,$encoded", asset("core.min.js"))
      .also { cachedBootstrap = it }
  }

  private fun ensureWebViewReadyLocked(): WebViewSession {
    solverSession?.let { existing ->
      if (existing.isReady()) return existing
      teardownWebViewLocked(existing)
    }
    val ctx = checkNotNull(appContext) { "Android 上下文未初始化" }
    val session = WebViewSession(loadBootstrap(ctx))
    solverSession = session

    val posted = mainHandler.post {
      if (solverSession !== session) return@post
      try {
        val wv = WebView(ctx)
        session.view = wv
        wv.settings.apply {
          javaScriptEnabled = true
          domStorageEnabled = false
          allowFileAccess = false
          allowContentAccess = false
          blockNetworkLoads = true
          cacheMode = WebSettings.LOAD_NO_CACHE
        }
        wv.addJavascriptInterface(SolverJsBridge(session), "PureCloudYtSolver")
        wv.webChromeClient = object : WebChromeClient() {
          override fun onConsoleMessage(consoleMessage: ConsoleMessage?): Boolean {
            if (consoleMessage?.messageLevel() == ConsoleMessage.MessageLevel.ERROR) {
              Log.w(TAG, "离线 WebView JS 执行错误（行 ${consoleMessage.lineNumber()}）")
            }
            return true
          }
        }
        wv.webViewClient = object : WebViewClient() {
          override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean = true

          override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
            if (request?.isForMainFrame == true && request.url.toString() == session.assets.pageUrl) {
              return null
            }
            return WebResourceResponse(
              "text/plain", "utf-8", 403, "Forbidden",
              mapOf("Cache-Control" to "no-store"), ByteArrayInputStream(ByteArray(0)),
            )
          }

          override fun onReceivedError(view: WebView?, request: WebResourceRequest?, error: WebResourceError?) {
            if (request?.isForMainFrame == true) {
              session.finishStartup("离线 WebView 页面加载失败：${error?.description ?: "未知错误"}")
            }
          }

          override fun onPageFinished(view: WebView?, url: String?) {
            if (url == "about:blank" || view == null || view !== session.view
              || solverSession !== session || session.startup.count == 0L) {
              return
            }
            runCatching {
              view.evaluateJavascript(
                """
                (function() {
                  if (!document.getElementById("cg-yt-offline-solver")) return null;
                  return {
                    ready: window.__cgSolverReady === true && typeof window.__cgSolveRequest === "function",
                    error: window.__cgSolverInitError || ""
                  };
                })();
                """.trimIndent()
              ) { raw ->
                if (solverSession !== session) return@evaluateJavascript
                val status = raw?.let { runCatching { JSONObject(it) }.getOrNull() }
                val failure = status?.optString("error")?.takeIf { it.isNotBlank() }?.take(240)
                session.finishStartup(
                  if (status?.optBoolean("ready") == true) null
                  else failure ?: "APK 内置脚本未完成初始化"
                )
              }
            }.onFailure { session.finishStartup("无法读取离线 WebView 启动状态") }
          }

          override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
            val error = "离线 WebView 渲染进程已退出"
            Log.w(TAG, error)
            session.finishStartup(error)
            if (session.view === view) session.view = null
            session.pending?.result?.complete(errorResponse("solver_execution", error))
            runCatching { view?.destroy() }
            return true
          }
        }

        // 直接载入 APK 页面，避免 WebView 将启动文档当成 HTTP(S) 请求。
        wv.loadUrl(session.assets.pageUrl)
      } catch (e: Exception) {
        session.finishStartup("创建离线 WebView 失败：${e.message ?: "未知错误"}")
      }
    }

    val started = posted && session.startup.await(INIT_TIMEOUT_SECONDS, TimeUnit.SECONDS)
    if (!started || !session.isReady()) {
      teardownWebViewLocked(session)
      error(if (!started) "初始化离线 WebView JS 沙盒超时" else session.startupError ?: "离线 WebView 未就绪")
    }
    return session
  }

  private fun teardownWebViewLocked(session: WebViewSession) {
    if (solverSession === session) solverSession = null
    mainHandler.post {
      val old = session.view ?: return@post
      session.view = null
      runCatching {
        old.stopLoading()
        old.removeJavascriptInterface("PureCloudYtSolver")
        old.destroy()
      }
    }
  }

  private class SolverJsBridge(private val session: WebViewSession) {
    @JavascriptInterface
    fun getCoreScript(): String = session.assets.coreScript

    @JavascriptInterface
    fun takeRequest(reqId: String): String =
      session.pending?.takeIf { it.id == reqId }?.input ?: "{}"

    @JavascriptInterface
    fun deliverResult(reqId: String, resultJson: String) {
      session.pending?.takeIf { it.id == reqId }?.result?.complete(resultJson)
    }
  }
}
