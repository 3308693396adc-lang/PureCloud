package com.cloudglass.app

import android.Manifest
import android.app.Dialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.provider.Settings
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

class MainActivity : TauriActivity() {

  private var mainWebView: WebView? = null
  private var nativeVideoPlayer: NativeVideoPlayerOverlay? = null
  @Volatile
  private var immersiveVideoMode: Boolean = false

  override fun onCreate(savedInstanceState: Bundle?) {
    // 1. 柔冷冰雾蓝白基底 + 深色状态栏与手势导航条图标 (Dark Icons)
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
    )

    // 2. 在 super.onCreate 触发 Rust/Tauri setup 之前，预先写入 libopenlist.so 路径并启动后台守护服务
    prestageOpenListPathsAndStartDaemon()

    super.onCreate(savedInstanceState)

    // 3. 显式开启窗口级 GPU 硬件加速并解锁最高屏幕刷新率 (120Hz / 144Hz High Refresh Rate)
    window.addFlags(WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED)
    unlockMaxRefreshRate()

    val mistBgColor = Color.parseColor("#EDF2FC")
    window.decorView.setBackgroundColor(mistBgColor)
    WindowCompat.getInsetsController(window, window.decorView).apply {
      isAppearanceLightStatusBars = true
      isAppearanceLightNavigationBars = true
    }

    // 4. 适配 Android 14/15 挖孔屏与手势导航条安全边距，防止顶栏胶囊与底部中转篮被系统栏遮挡
    val contentRoot = findViewById<View>(android.R.id.content)
    contentRoot?.setBackgroundColor(mistBgColor)
    if (contentRoot != null) {
      ViewCompat.setOnApplyWindowInsetsListener(contentRoot) { v, windowInsets ->
        if (immersiveVideoMode) {
          v.setPadding(0, 0, 0, 0)
        } else {
          val bars = windowInsets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
          )
          v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
        }
        WindowInsetsCompat.CONSUMED
      }
    }

    // 延迟请求可选通知权限，避免阻塞首屏 WebView 挂载
    window.decorView.postDelayed({
      requestOptionalRuntimePermissions()
    }, 800L)

    handleBridgeWakeupIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleBridgeWakeupIntent(intent)
  }

  override fun onAttachedToWindow() {
    super.onAttachedToWindow()
    unlockMaxRefreshRate()
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    if (hasFocus) {
      unlockMaxRefreshRate()
    }
  }

  override fun onResume() {
    super.onResume()
    syncInstantVpnMarker()
    ensureWebViewLoopbackBypass()
    unlockMaxRefreshRate()
    dispatchStoragePermissionToWeb(isAllFilesAccessGranted())
    if (!immersiveVideoMode) {
      WindowCompat.getInsetsController(window, window.decorView).apply {
        isAppearanceLightStatusBars = true
        isAppearanceLightNavigationBars = true
      }
    }
  }

  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<out String>,
    grantResults: IntArray
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == 1002) {
      dispatchStoragePermissionToWeb(isAllFilesAccessGranted())
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    mainWebView = webView
    webView.setBackgroundColor(Color.parseColor("#EDF2FC"))
    ensureWebViewLoopbackBypass()
    // 允许安全访问本地 127.0.0.1 流媒体与 PDF Range 网关，并免除视频倍速/切换流手势限制
    webView.settings.apply {
      mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
      mediaPlaybackRequiresUserGesture = false
      allowContentAccess = true
    }
    // 在硬件加速窗口下使用 LAYER_TYPE_NONE 直通 GPU 合成管线，避免整屏离屏 FBO 拷贝与弹窗残影
    webView.setLayerType(View.LAYER_TYPE_NONE, null)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      runCatching {
        webView.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
      }
    }
    webView.overScrollMode = View.OVER_SCROLL_NEVER
    webView.isVerticalScrollBarEnabled = false
    webView.isHorizontalScrollBarEnabled = false
    // 注入原生系统浏览器唤起、真全屏横竖屏、线性马达触感与登录桥接接口
    webView.addJavascriptInterface(CloudGlassNativeBridge(), "CloudGlassAndroid")
    unlockMaxRefreshRate()
  }

  /**
   * 当系统 VPN / 代理软件注入了全局 HTTP Proxy 时，强制 WebView 对本地回环 (127.0.0.1 / localhost)
   * 与国内网盘 CDN 执行直连绕过，彻底杜绝开启梯子时本地流媒体网关被代理拦截导致的视频黑屏。
   */
  private fun ensureWebViewLoopbackBypass() {
    try {
      if (!WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)) return
      val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
      val sysProxy = cm?.defaultProxy
      val host = sysProxy?.host?.trim().orEmpty()
      val port = sysProxy?.port ?: 0
      val executor = ContextCompat.getMainExecutor(this)
      if (host.isNotEmpty() && port > 0) {
        val builder = ProxyConfig.Builder()
          .addProxyRule("$host:$port")
          .addBypassRule("127.0.0.1")
          .addBypassRule("localhost")
          .addBypassRule("tauri.localhost")
          .addBypassRule("*.localhost")
          .addBypassRule("[::1]")
          .addBypassRule("100.64.0.0/10")
          .addBypassRule("192.168.0.0/16")
          .addBypassRule("10.0.0.0/8")
          .addBypassRule("*.quark.cn")
          .addBypassRule("*.uc.cn")
          .addBypassRule("*.aliyundrive.com")
          .addBypassRule("*.alipan.com")
          .addBypassRule("*.aliyundrive.cloud")
          .addBypassRule("*.aliyundrive.net")
          .addBypassRule("*.aliyuncs.com")
        if (WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE_REVERSE_BYPASS)) {
          // 默认正向绕过回环与国内域名即可
        }
        ProxyController.getInstance().setProxyOverride(builder.build(), executor) {}
      } else {
        ProxyController.getInstance().clearProxyOverride(executor) {}
      }
    } catch (e: Throwable) {
      Log.w("CloudGlassMain", "同步 WebView 回环直连规则提示: ${e.message}")
    }
  }

  /**
   * 主动解锁 120Hz / 90Hz+ 高刷显示模式，并保持 WebView GPU 硬件管线高优先合成
   */
  private fun unlockMaxRefreshRate() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return
    try {
      val currentDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        display
      } else {
        @Suppress("DEPRECATION")
        windowManager.defaultDisplay
      } ?: return

      val supported = currentDisplay.supportedModes
      if (supported.isNullOrEmpty()) return

      val activeMode = currentDisplay.mode
      val sameResModes = supported.filter {
        it.physicalWidth == activeMode.physicalWidth &&
          it.physicalHeight == activeMode.physicalHeight
      }
      val candidates = if (sameResModes.isNotEmpty()) sameResModes else supported.toList()

      // 优先选择最接近 120Hz（119f..121f）且匹配当前物理分辨率的模式；
      // 若无 120Hz，则选择 >= 90Hz 的最高高刷模式；最后回退到当前分辨率最高刷新率。
      val mode120Hz = candidates
        .filter { it.refreshRate in 119f..121f }
        .minByOrNull { kotlin.math.abs(it.refreshRate - 120f) }

      val modeHighRefresh = candidates
        .filter { it.refreshRate >= 89.5f }
        .maxByOrNull { it.refreshRate }

      val bestMode = mode120Hz
        ?: modeHighRefresh
        ?: candidates.maxByOrNull { it.refreshRate }
        ?: return

      val attrs = window.attributes
      var changed = false
      if (attrs.preferredDisplayModeId != bestMode.modeId) {
        attrs.preferredDisplayModeId = bestMode.modeId
        changed = true
      }
      if (attrs.preferredRefreshRate != bestMode.refreshRate) {
        attrs.preferredRefreshRate = bestMode.refreshRate
        changed = true
      }
      if (changed) {
        window.attributes = attrs
        Log.i(
          "CloudGlassMain",
          "已申请高刷显示模式: modeId=${bestMode.modeId}, ${bestMode.physicalWidth}x${bestMode.physicalHeight}@${bestMode.refreshRate}Hz"
        )
      }
      if (Build.VERSION.SDK_INT >= 35) {
        runCatching {
          window.decorView.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
          mainWebView?.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
        }
      }
    } catch (e: Throwable) {
      Log.w("CloudGlassMain", "切换高刷新率显示模式提示: ${e.message}")
    }
  }

  inner class CloudGlassNativeBridge {
    @JavascriptInterface
    fun haptic(style: String): Boolean {
      return try {
        runOnUiThread {
          runCatching {
            val vibrator: Vibrator? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
              val vm = getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager
              vm?.defaultVibrator
            } else {
              @Suppress("DEPRECATION")
              getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
            }

            val norm = style.trim().lowercase()
            if (vibrator != null && vibrator.hasVibrator()) {
              if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val effect = when (norm) {
                  "success" -> VibrationEffect.createWaveform(
                    longArrayOf(0L, 10L, 42L, 16L),
                    intArrayOf(0, 95, 0, 155),
                    -1
                  )
                  "warning" -> VibrationEffect.createPredefined(VibrationEffect.EFFECT_DOUBLE_CLICK)
                  "heavy", "longpress" -> VibrationEffect.createPredefined(VibrationEffect.EFFECT_HEAVY_CLICK)
                  "medium", "impact" -> VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK)
                  else -> VibrationEffect.createPredefined(VibrationEffect.EFFECT_TICK)
                }
                vibrator.vibrate(effect)
                return@runCatching
              } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val effect = when (norm) {
                  "success" -> VibrationEffect.createWaveform(
                    longArrayOf(0L, 10L, 42L, 16L),
                    intArrayOf(0, 95, 0, 155),
                    -1
                  )
                  "heavy", "longpress" -> VibrationEffect.createOneShot(18L, 180)
                  "medium", "impact" -> VibrationEffect.createOneShot(12L, 130)
                  else -> VibrationEffect.createOneShot(7L, 85)
                }
                vibrator.vibrate(effect)
                return@runCatching
              }
            }

            val feedbackConst = when (norm) {
              "heavy", "longpress" -> HapticFeedbackConstants.LONG_PRESS
              "medium", "impact", "success", "warning" -> HapticFeedbackConstants.VIRTUAL_KEY
              else -> HapticFeedbackConstants.CLOCK_TICK
            }
            (mainWebView ?: window.decorView).performHapticFeedback(
              feedbackConst,
              HapticFeedbackConstants.FLAG_IGNORE_VIEW_SETTING
            )
          }
        }
        true
      } catch (_: Throwable) {
        false
      }
    }

    @JavascriptInterface
    fun openExternalUrl(url: String): Boolean {
      val trimmed = url.trim()
      if (!trimmed.startsWith("https://") && !trimmed.startsWith("http://")) {
        return false
      }
      // 唤起外部浏览器前，通知前台守护服务开启 5 分钟防挂起保活锁，确保 127.0.0.1 回调端口持续在线
      boostOAuthBackgroundKeepAlive()

      return try {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(trimmed)).apply {
          addCategory(Intent.CATEGORY_BROWSABLE)
          addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        runOnUiThread {
          try {
            startActivity(intent)
          } catch (inner: Throwable) {
            Log.e("CloudGlassMain", "startActivity ACTION_VIEW 失败: ${inner.message}")
          }
        }
        true
      } catch (e: Throwable) {
        Log.e("CloudGlassMain", "解析或构建外部浏览器 Intent 失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun copyToClipboard(text: String): Boolean {
      return try {
        runOnUiThread {
          val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
          cm?.setPrimaryClip(ClipData.newPlainText("PureCloud", text))
        }
        true
      } catch (e: Throwable) {
        Log.w("CloudGlassMain", "写入系统剪贴板失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun openVideoAuthLogin(url: String, siteKey: String, siteTitle: String): Boolean {
      val trimmed = url.trim()
      if (!trimmed.startsWith("https://") && !trimmed.startsWith("http://")) {
        return false
      }
      return try {
        runOnUiThread {
          showNativeVideoAuthDialog(
            trimmed,
            siteKey.trim().lowercase(),
            siteTitle.trim().ifEmpty { "视频站点" }
          )
        }
        true
      } catch (e: Throwable) {
        Log.e("CloudGlassMain", "弹出内置视频站点登录窗失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun openExternalVideoPlayer(url: String, title: String): Boolean {
      val trimmed = url.trim()
      if (!trimmed.startsWith("http://") && !trimmed.startsWith("https://")) {
        return false
      }
      return try {
        runOnUiThread {
          try {
            val intent = Intent(Intent.ACTION_VIEW).apply {
              setDataAndType(Uri.parse(trimmed), "video/*")
              putExtra(Intent.EXTRA_TITLE, title)
              putExtra("title", title)
              addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(Intent.createChooser(intent, "选择外部视频播放器"))
          } catch (inner: Throwable) {
            Log.w("CloudGlassMain", "唤起外部视频播放器失败: ${inner.message}")
          }
        }
        true
      } catch (_: Throwable) {
        false
      }
    }

    @JavascriptInterface
    fun openNativeVideoPlayer(payloadJson: String): Boolean {
      if (payloadJson.isBlank()) return false
      return try {
        runOnUiThread {
          if (isFinishing || isDestroyed) return@runOnUiThread
          val player = nativeVideoPlayer ?: NativeVideoPlayerOverlay(
            activity = this@MainActivity,
            onDispatchEvent = { evt -> dispatchNativeVideoEventToWeb(evt) },
            onOpenExternalFallback = { targetUrl, vidTitle ->
              openExternalVideoPlayer(targetUrl, vidTitle)
            }
          ).also { nativeVideoPlayer = it }
          val ok = player.openOrUpdate(payloadJson)
          if (!ok) {
            dispatchNativeVideoEventToWeb(
              JSONObject().apply {
                put("type", "error")
                put("error", "原生播放器初始化失败")
              }
            )
          }
        }
        true
      } catch (e: Throwable) {
        Log.e("CloudGlassMain", "启动内置原生视频播放器异常: ${e.message}", e)
        false
      }
    }

    @JavascriptInterface
    fun updateNativeVideoSources(payloadJson: String): Boolean {
      if (payloadJson.isBlank()) return false
      return try {
        runOnUiThread {
          if (isFinishing || isDestroyed) return@runOnUiThread
          nativeVideoPlayer?.mergeExtraSources(payloadJson)
        }
        true
      } catch (e: Throwable) {
        Log.w("CloudGlassMain", "异步更新原生播放器清晰度列表失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun closeNativeVideoPlayer(): Boolean {
      return try {
        runOnUiThread {
          nativeVideoPlayer?.closeFromJs()
        }
        true
      } catch (_: Throwable) {
        false
      }
    }

    @JavascriptInterface
    fun setImmersiveFullscreen(enabled: Boolean, landscape: Boolean): Boolean {
      return try {
        runOnUiThread {
          immersiveVideoMode = enabled
          val contentRoot = findViewById<View>(android.R.id.content)
          val controller = WindowCompat.getInsetsController(window, window.decorView)
          if (enabled) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            controller.systemBarsBehavior =
              WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
            contentRoot?.setPadding(0, 0, 0, 0)
            requestedOrientation = if (landscape) {
              ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
              ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
          } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            controller.show(WindowInsetsCompat.Type.systemBars())
            controller.isAppearanceLightStatusBars = true
            controller.isAppearanceLightNavigationBars = true
            contentRoot?.let { ViewCompat.requestApplyInsets(it) }
          }
        }
        true
      } catch (e: Throwable) {
        Log.w("CloudGlassMain", "切换视频沉浸全屏异常: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun check_local_storage_permission(): Boolean = isAllFilesAccessGranted()

    @JavascriptInterface
    fun checkLocalStoragePermission(): Boolean = isAllFilesAccessGranted()

    @JavascriptInterface
    fun request_local_storage_permission(): Boolean = launchManageAllFilesAccessSettings()

    @JavascriptInterface
    fun requestLocalStoragePermission(): Boolean = launchManageAllFilesAccessSettings()
  }

  private fun isAllFilesAccessGranted(): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      runCatching { Environment.isExternalStorageManager() }.getOrDefault(false)
    } else {
      ContextCompat.checkSelfPermission(this, Manifest.permission.READ_EXTERNAL_STORAGE) ==
        PackageManager.PERMISSION_GRANTED &&
        ContextCompat.checkSelfPermission(this, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
        PackageManager.PERMISSION_GRANTED
    }
  }

  private fun launchManageAllFilesAccessSettings(): Boolean {
    return try {
      runOnUiThread {
        if (isFinishing || isDestroyed) return@runOnUiThread
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
          val pkgIntent = Intent(
            Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
            Uri.parse("package:$packageName")
          )
          try {
            startActivity(pkgIntent)
          } catch (_: Throwable) {
            runCatching {
              startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
            }
          }
        } else {
          ActivityCompat.requestPermissions(
            this,
            arrayOf(
              Manifest.permission.READ_EXTERNAL_STORAGE,
              Manifest.permission.WRITE_EXTERNAL_STORAGE
            ),
            1002
          )
        }
      }
      true
    } catch (e: Throwable) {
      Log.w("CloudGlassMain", "拉起存储权限设置页失败: ${e.message}")
      false
    }
  }

  private fun dispatchStoragePermissionToWeb(granted: Boolean) {
    runOnUiThread {
      mainWebView?.evaluateJavascript(
        "window.__onAndroidStoragePermissionChanged && window.__onAndroidStoragePermissionChanged(${if (granted) "true" else "false"});",
        null
      )
    }
  }

  private fun dispatchNativeVideoEventToWeb(payload: JSONObject) {
    val quotedJson = JSONObject.quote(payload.toString())
    runOnUiThread {
      mainWebView?.evaluateJavascript(
        "window.__onAndroidNativeVideoEvent && window.__onAndroidNativeVideoEvent($quotedJson);",
        null
      )
    }
  }

  private fun dp(value: Float): Int {
    return TypedValue.applyDimension(
      TypedValue.COMPLEX_UNIT_DIP,
      value,
      resources.displayMetrics
    ).toInt()
  }

  /**
   * 弹出移动端纯白全屏 WebView 登录面板，完成后通过系统 CookieManager 自动提取含 HttpOnly 在内的全量会话凭证
   */
  private fun showNativeVideoAuthDialog(loginUrl: String, siteKey: String, siteTitle: String) {
    if (isFinishing || isDestroyed) return

    val dialog = Dialog(this, android.R.style.Theme_DeviceDefault_Light_NoActionBar)
    val root = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setBackgroundColor(Color.WHITE)
      layoutParams = ViewGroup.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }

    ViewCompat.setOnApplyWindowInsetsListener(root) { v, windowInsets ->
      val bars = windowInsets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
      )
      v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }

    val header = LinearLayout(this).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      setBackgroundColor(Color.WHITE)
      setPadding(dp(14f), dp(8f), dp(14f), dp(8f))
    }

    val closeBtn = TextView(this).apply {
      text = "✕"
      setTextColor(Color.parseColor("#09090B"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
      gravity = Gravity.CENTER
      background = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(Color.parseColor("#1209090B"))
      }
      layoutParams = LinearLayout.LayoutParams(dp(32f), dp(32f)).apply {
        marginEnd = dp(10f)
      }
      setOnClickListener { dialog.dismiss() }
    }

    val titleView = TextView(this).apply {
      text = "登录 $siteTitle"
      setTextColor(Color.parseColor("#09090B"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 14.5f)
      typeface = Typeface.DEFAULT_BOLD
      maxLines = 1
      ellipsize = TextUtils.TruncateAt.END
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }

    val syncBtn = TextView(this).apply {
      text = "完成登录并同步"
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
      typeface = Typeface.DEFAULT_BOLD
      gravity = Gravity.CENTER
      setPadding(dp(14f), dp(7f), dp(14f), dp(7f))
      background = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = dp(18f).toFloat()
        setColor(Color.parseColor("#09090B"))
      }
      setOnClickListener { dialog.dismiss() }
    }

    header.addView(closeBtn)
    header.addView(titleView)
    header.addView(syncBtn)

    val divider = View(this).apply {
      setBackgroundColor(Color.parseColor("#1809090B"))
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 1)
    }

    val loginWebView = WebView(this).apply {
      setBackgroundColor(Color.WHITE)
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f)
    }

    val cookieMgr = CookieManager.getInstance()
    cookieMgr.setAcceptCookie(true)
    cookieMgr.setAcceptThirdPartyCookies(loginWebView, true)

    loginWebView.settings.apply {
      javaScriptEnabled = true
      domStorageEnabled = true
      databaseEnabled = true
      mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
      // 移除 Android WebView 默认的 "; wv" 标记，确保 Google / YouTube Premium 等标准 OAuth 登录不被拦截
      val baseUa = userAgentString ?: ""
      userAgentString = baseUa.replace("; wv)", ")").replace("Version/4.0 ", "")
    }

    loginWebView.webViewClient = object : WebViewClient() {
      override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
        val scheme = request?.url?.scheme?.lowercase() ?: return false
        return scheme != "http" && scheme != "https"
      }
    }

    root.addView(header, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(50f)))
    root.addView(divider)
    root.addView(loginWebView)

    dialog.setContentView(root)
    dialog.window?.let { win ->
      win.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
      win.setBackgroundDrawableResource(android.R.color.white)
      WindowCompat.getInsetsController(win, win.decorView).apply {
        isAppearanceLightStatusBars = true
        isAppearanceLightNavigationBars = true
      }
    }

    var synced = false
    dialog.setOnDismissListener {
      if (synced) return@setOnDismissListener
      synced = true
      try {
        cookieMgr.flush()
        val probes = mutableListOf<Pair<String, String>>()
        when (siteKey) {
          "youtube" -> {
            probes.add("https://www.youtube.com" to ".youtube.com")
            probes.add("https://m.youtube.com" to ".youtube.com")
            probes.add("https://accounts.google.com" to ".google.com")
            probes.add("https://www.google.com" to ".google.com")
          }
          "douyin" -> {
            probes.add("https://www.douyin.com" to ".douyin.com")
            probes.add("https://m.douyin.com" to ".douyin.com")
            probes.add("https://www.iesdouyin.com" to ".iesdouyin.com")
          }
          "tiktok" -> {
            probes.add("https://www.tiktok.com" to ".tiktok.com")
            probes.add("https://m.tiktok.com" to ".tiktok.com")
          }
          "bilibili" -> {
            probes.add("https://www.bilibili.com" to ".bilibili.com")
            probes.add("https://m.bilibili.com" to ".bilibili.com")
            probes.add("https://passport.bilibili.com" to ".bilibili.com")
          }
          "pornhub" -> {
            probes.add("https://cn.pornhub.com" to ".pornhub.com")
            probes.add("https://www.pornhub.com" to ".pornhub.com")
            probes.add("https://pornhubpremium.com" to ".pornhubpremium.com")
          }
          "baidu" -> {
            probes.add("https://pan.baidu.com" to ".pan.baidu.com")
            probes.add("https://www.baidu.com" to ".baidu.com")
            probes.add("https://passport.baidu.com" to ".baidu.com")
            probes.add("https://wappass.baidu.com" to ".baidu.com")
          }
        }
        val currentLoaded = loginWebView.url
        if (!currentLoaded.isNullOrBlank() && (currentLoaded.startsWith("https://") || currentLoaded.startsWith("http://"))) {
          val host = Uri.parse(currentLoaded).host?.lowercase()?.removePrefix("www.")?.removePrefix("m.") ?: ""
          if (host.isNotEmpty()) {
            probes.add(currentLoaded to ".$host")
          }
        }

        val seen = HashSet<String>()
        val arr = JSONArray()
        for ((probeUrl, cookieDom) in probes) {
          val rawCookieStr = cookieMgr.getCookie(probeUrl) ?: continue
          for (segment in rawCookieStr.split(";")) {
            val trimmedSeg = segment.trim()
            val eqIdx = trimmedSeg.indexOf('=')
            if (eqIdx <= 0) continue
            val cName = trimmedSeg.substring(0, eqIdx).trim()
            val cVal = trimmedSeg.substring(eqIdx + 1).trim()
            if (cName.isEmpty()) continue
            val uniqKey = "$cookieDom|$cName"
            if (!seen.add(uniqKey)) continue
            val obj = JSONObject().apply {
              put("name", cName)
              put("value", cVal)
              put("domain", cookieDom)
              put("path", "/")
              put("secure", true)
            }
            arr.put(obj)
          }
        }

        if (arr.length() > 0) {
          val jsonQuoted = JSONObject.quote(arr.toString())
          val siteQuoted = JSONObject.quote(siteKey)
          if (siteKey == "baidu") {
            mainWebView?.evaluateJavascript(
              "window.__onAndroidBaiduCookiesCaptured && window.__onAndroidBaiduCookiesCaptured($jsonQuoted);",
              null
            )
          } else {
            mainWebView?.evaluateJavascript(
              "window.__onAndroidVideoCookiesCaptured && window.__onAndroidVideoCookiesCaptured($jsonQuoted, $siteQuoted);",
              null
            )
          }
        }
      } catch (e: Throwable) {
        Log.w("CloudGlassMain", "提取内置登录 Cookie 异常: ${e.message}")
      } finally {
        runCatching {
          loginWebView.stopLoading()
          (loginWebView.parent as? ViewGroup)?.removeView(loginWebView)
          loginWebView.destroy()
        }
      }
    }

    dialog.show()
    loginWebView.loadUrl(loginUrl)
  }

  override fun onDestroy() {
    runCatching { nativeVideoPlayer?.closeFromJs() }
    nativeVideoPlayer = null
    if (isFinishing && !isKeepAliveBackgroundEnabled()) {
      stopOpenListForegroundDaemon()
    }
    super.onDestroy()
  }

  private fun isKeepAliveBackgroundEnabled(): Boolean {
    return try {
      val marker = File(File(filesDir, "openlist"), "keep_alive_bg.txt")
      if (!marker.exists()) true else marker.readText().trim() != "0"
    } catch (_: Throwable) {
      true
    }
  }

  /**
   * 响应外部应用（如 Recording）通过 `cloudglass://bridge/start` 拉起本地守护与桥接服务，
   * 确认本地端口就绪后自动切回调用方或退至后台。
   */
  private fun handleBridgeWakeupIntent(incoming: Intent?) {
    val data = incoming?.data ?: return
    if (!data.scheme.equals("cloudglass", ignoreCase = true)) return
    if (!data.host.equals("bridge", ignoreCase = true)) return

    startOpenListForegroundDaemon()
    val callbackRaw = data.getQueryParameter("callback")?.trim()
    val autoReturn = data.getQueryParameter("stay") != "1"
    if (!autoReturn) return

    Thread({
      val deadline = System.currentTimeMillis() + 3200L
      while (System.currentTimeMillis() < deadline) {
        if (isLocalPortAlive(5244)) break
        try {
          Thread.sleep(160L)
        } catch (_: InterruptedException) {
          break
        }
      }
      runOnUiThread {
        try {
          if (!callbackRaw.isNullOrEmpty() &&
            callbackRaw.contains("://") &&
            !callbackRaw.startsWith("javascript:", ignoreCase = true)
          ) {
            val cbIntent = Intent(Intent.ACTION_VIEW, Uri.parse(callbackRaw)).apply {
              addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            startActivity(cbIntent)
          } else {
            moveTaskToBack(true)
          }
        } catch (_: Throwable) {
          runCatching { moveTaskToBack(true) }
        }
      }
    }, "cg-bridge-wakeup-return").apply {
      isDaemon = true
      start()
    }
  }

  private fun isLocalPortAlive(port: Int): Boolean {
    return try {
      java.net.Socket().use { s ->
        s.connect(java.net.InetSocketAddress("127.0.0.1", port), 250)
        true
      }
    } catch (_: Throwable) {
      false
    }
  }

  private fun syncInstantVpnMarker() {
    AndroidVpnState.refresh(this, File(filesDir, "openlist"))
  }

  private fun prestageOpenListPathsAndStartDaemon() {
    syncInstantVpnMarker()
    try {
      val dataDir = File(filesDir, "openlist")
      val tempDir = File(dataDir, "temp")
      if (!dataDir.exists()) dataDir.mkdirs()
      if (!tempDir.exists()) tempDir.mkdirs()

      val binFile = File(applicationInfo.nativeLibraryDir, "libopenlist.so")
      if (binFile.exists()) {
        File(dataDir, "native_bin_path.txt").writeText(binFile.absolutePath)
      }
    } catch (e: Throwable) {
      Log.w("CloudGlassMain", "预写入 native_bin_path 异常: ${e.message}")
    }

    startOpenListForegroundDaemon()
  }

  private fun boostOAuthBackgroundKeepAlive() {
    try {
      val svcIntent = Intent(this, OpenListForegroundService::class.java).apply {
        action = OpenListForegroundService.ACTION_KEEP_ALIVE_OAUTH
      }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        ContextCompat.startForegroundService(this, svcIntent)
      } else {
        startService(svcIntent)
      }
    } catch (e: Throwable) {
      Log.w("CloudGlassMain", "刷新 OAuth 后台保活状态异常: ${e.message}")
    }
  }

  private fun startOpenListForegroundDaemon() {
    try {
      val svcIntent = Intent(this, OpenListForegroundService::class.java).apply {
        action = OpenListForegroundService.ACTION_START
      }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        ContextCompat.startForegroundService(this, svcIntent)
      } else {
        startService(svcIntent)
      }
    } catch (e: Throwable) {
      Log.e("CloudGlassMain", "启动 OpenListForegroundService 失败，将由 Rust 内核直接托管: ${e.message}")
    }
  }

  private fun stopOpenListForegroundDaemon() {
    try {
      val stopIntent = Intent(this, OpenListForegroundService::class.java).apply {
        action = OpenListForegroundService.ACTION_STOP
      }
      stopService(stopIntent)
    } catch (_: Throwable) {
    }
  }

  private fun requestOptionalRuntimePermissions() {
    try {
      if (isFinishing || isDestroyed) return
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
          != PackageManager.PERMISSION_GRANTED
        ) {
          ActivityCompat.requestPermissions(
            this,
            arrayOf(Manifest.permission.POST_NOTIFICATIONS),
            1001
          )
        }
      }
    } catch (_: Throwable) {
    }
  }
}
