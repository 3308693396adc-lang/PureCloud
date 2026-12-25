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
import android.hardware.display.DisplayManager
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Looper
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import android.provider.Settings
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Display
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
import android.widget.FrameLayout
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
import androidx.webkit.WebSettingsCompat
import androidx.webkit.WebViewFeature
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

class MainActivity : TauriActivity() {

  companion object {
    private const val PREFS_THEME_BOOT = "cg_theme_boot"
    private const val DEFAULT_LIGHT_TOP = "#EBECEE"
    private const val DEFAULT_LIGHT_BOTTOM = "#E3E5E9"
    private const val DEFAULT_DARK_TOP = "#121214"
    private const val DEFAULT_DARK_BOTTOM = "#0B0B0D"
  }

  private var mainWebView: WebView? = null
  private var bootVeilView: View? = null
  private var bootVeilDismissed: Boolean = false
  private var bootTopColor: Int = Color.parseColor(DEFAULT_LIGHT_TOP)
  private var bootBottomColor: Int = Color.parseColor(DEFAULT_LIGHT_BOTTOM)
  private var nativeVideoPlayer: NativeVideoPlayerOverlay? = null
  @Volatile
  private var immersiveVideoMode: Boolean = false
  @Volatile
  private var darkThemeActive: Boolean = false
  private var playerAccent = Color.DKGRAY
  @Volatile
  private var lastDispatchedImeKey: String = ""
  @Volatile
  private var lastSafeTopCss: Int = 0
  @Volatile
  private var lastSafeRightCss: Int = 0
  @Volatile
  private var lastSafeBottomCss: Int = 0
  @Volatile
  private var lastSafeLeftCss: Int = 0
  @Volatile
  private var lastDispatchedSafeAreaKey: String = ""
  private var displayListenerRegistered: Boolean = false

  private fun applyTransparentSystemBarsAndCutout() {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      window.isStatusBarContrastEnforced = false
      window.isNavigationBarContrastEnforced = false
    }
    @Suppress("DEPRECATION")
    run {
      window.statusBarColor = Color.TRANSPARENT
      window.navigationBarColor = Color.TRANSPARENT
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      val lp = window.attributes
      lp.layoutInDisplayCutoutMode =
        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
      window.attributes = lp
    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
      val lp = window.attributes
      lp.layoutInDisplayCutoutMode =
        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
      window.attributes = lp
    }
  }

  private fun parseBootColor(raw: String?, fallbackHex: String): Int {
    val clean = raw?.trim().orEmpty()
    return runCatching {
      if (clean.matches(Regex("#[0-9a-fA-F]{6}"))) Color.parseColor(clean)
      else Color.parseColor(fallbackHex)
    }.getOrElse { Color.parseColor(fallbackHex) }
  }

  private fun loadBootThemeFromPrefs() {
    val sp = getSharedPreferences(PREFS_THEME_BOOT, Context.MODE_PRIVATE)
    val savedMode = sp.getString("mode", null)
    val nightMask = resources.configuration.uiMode and android.content.res.Configuration.UI_MODE_NIGHT_MASK
    val isDark = when (savedMode) {
      "dark" -> true
      "light" -> false
      else -> nightMask == android.content.res.Configuration.UI_MODE_NIGHT_YES
    }
    darkThemeActive = isDark
    bootTopColor = parseBootColor(
      sp.getString("top", null),
      if (isDark) DEFAULT_DARK_TOP else DEFAULT_LIGHT_TOP
    )
    bootBottomColor = parseBootColor(
      sp.getString("bottom", null),
      if (isDark) DEFAULT_DARK_BOTTOM else DEFAULT_LIGHT_BOTTOM
    )
    playerAccent = parseBootColor(sp.getString("accent", null), "#09090B")
  }

  private fun saveBootThemeToPrefs(mode: String, top: String, bottom: String, accent: String) {
    runCatching {
      getSharedPreferences(PREFS_THEME_BOOT, Context.MODE_PRIVATE).edit()
        .putString("mode", mode)
        .putString("top", top)
        .putString("bottom", bottom)
        .putString("accent", accent)
        .apply()
    }
  }

  private fun buildBootBackdropDrawable(): GradientDrawable =
    GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM, intArrayOf(bootTopColor, bootBottomColor))

  private fun installBootVeil() {
    if (bootVeilDismissed || bootVeilView != null) return
    val contentRoot = findViewById<ViewGroup>(android.R.id.content) ?: return
    val veil = View(this).apply {
      background = buildBootBackdropDrawable()
      isClickable = false
      isFocusable = false
      elevation = 9999f
    }
    contentRoot.addView(
      veil,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    )
    bootVeilView = veil
    // 兜底释放：避免任何极端异常导致遮罩滞留（最多等待 460ms）
    veil.postDelayed({ dismissBootVeil(immediate = false) }, 460L)
  }

  private fun dismissBootVeil(immediate: Boolean) {
    if (bootVeilDismissed) return
    bootVeilDismissed = true
    val veil = bootVeilView ?: return
    bootVeilView = null
    if (immediate) {
      (veil.parent as? ViewGroup)?.removeView(veil)
      return
    }
    veil.animate()
      .alpha(0f)
      .setDuration(110L)
      .withEndAction {
        (veil.parent as? ViewGroup)?.removeView(veil)
      }
      .start()
  }

  private val highRefreshDisplayListener = object : DisplayManager.DisplayListener {
    override fun onDisplayAdded(displayId: Int) {
      unlockMaxRefreshRate()
    }

    override fun onDisplayRemoved(displayId: Int) {}

    override fun onDisplayChanged(displayId: Int) {
      unlockMaxRefreshRate()
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    check(!OpenListForegroundService.wp00aRequested(intent)) {
      "SANDBOX_VIOLATION: WP-00A requires an isolated Windows environment"
    }
    // 1. 预先读取持久化主题底幕色，冷启动第一帧即与当前浅/深模式精确对齐，彻底消除闪黑/闪白
    loadBootThemeFromPrefs()
    val barStyle = if (darkThemeActive) {
      SystemBarStyle.dark(Color.TRANSPARENT)
    } else {
      SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
    }
    enableEdgeToEdge(
      statusBarStyle = barStyle,
      navigationBarStyle = barStyle
    )

    // 2. 在 super.onCreate 触发 Rust/Tauri setup 之前，预先写入 libopenlist.so 路径并启动后台守护服务
    prestageOpenListPathsAndStartDaemon()

    super.onCreate(savedInstanceState)

    // 3. 显式开启窗口级 GPU 硬件加速并在同分辨率内平滑解锁最高刷新率（禁止跨分辨率强切造成黑闪）
    window.addFlags(WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED)
    applyTransparentSystemBarsAndCutout()
    unlockMaxRefreshRate()

    window.setBackgroundDrawable(buildBootBackdropDrawable())
    window.decorView.setBackgroundColor(bootTopColor)
    WindowCompat.getInsetsController(window, window.decorView).apply {
      isAppearanceLightStatusBars = !darkThemeActive
      isAppearanceLightNavigationBars = !darkThemeActive
    }

    // 4. 真正全屏 Edge-to-Edge：WebView 完整铺满状态栏与底部手势栏后方（消除顶部/底部色差断层），
    //    并通过 CSS 变量 --cg-safe-{top,right,bottom,left} 向前端注入精确安全区；软键盘弹起时仅抬起底部。
    val contentRoot = findViewById<View>(android.R.id.content)
    contentRoot?.background = buildBootBackdropDrawable()
    if (contentRoot != null) {
      ViewCompat.setOnApplyWindowInsetsListener(contentRoot) { v, windowInsets ->
        val bars = windowInsets.getInsets(
          WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
        )
        val ime = windowInsets.getInsets(WindowInsetsCompat.Type.ime())
        val imeVisible = windowInsets.isVisible(WindowInsetsCompat.Type.ime())
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        val imeBottomPx = if (imeVisible) ime.bottom else 0
        val safeTopCss = if (immersiveVideoMode) 0 else kotlin.math.ceil(bars.top / density).toInt().coerceAtLeast(0)
        val safeRightCss = if (immersiveVideoMode) 0 else kotlin.math.ceil(bars.right / density).toInt().coerceAtLeast(0)
        val safeLeftCss = if (immersiveVideoMode) 0 else kotlin.math.ceil(bars.left / density).toInt().coerceAtLeast(0)
        val safeBottomCss = if (immersiveVideoMode || imeBottomPx > 0) 0 else kotlin.math.ceil(bars.bottom / density).toInt().coerceAtLeast(0)

        v.setPadding(0, 0, 0, imeBottomPx)
        lastSafeTopCss = safeTopCss
        lastSafeRightCss = safeRightCss
        lastSafeBottomCss = safeBottomCss
        lastSafeLeftCss = safeLeftCss
        dispatchSafeAreaInsetsToWeb(safeTopCss, safeRightCss, safeBottomCss, safeLeftCss, force = false)

        val imeExtraPx = maxOf(0, ime.bottom - bars.bottom)
        dispatchImeInsetToWeb(imeVisible && imeExtraPx > 0, imeExtraPx)
        WindowInsetsCompat.CONSUMED
      }
      ViewCompat.requestApplyInsets(contentRoot)
    }
    installBootVeil()

    // 延迟请求可选通知权限，避免阻塞首屏 WebView 挂载
    window.decorView.postDelayed({
      requestOptionalRuntimePermissions()
    }, 800L)
  }

  override fun onNewIntent(intent: Intent) {
    if (OpenListForegroundService.wp00aRequested(intent)) return
    super.onNewIntent(intent)
    setIntent(intent)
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

  override fun onPause() {
    unregisterHighRefreshDisplayListener()
    super.onPause()
  }

  override fun onResume() {
    super.onResume()
    registerHighRefreshDisplayListener()
    syncInstantVpnMarker()
    ensureWebViewLoopbackBypass()
    unlockMaxRefreshRate()
    dispatchStoragePermissionToWeb(isAllFilesAccessGranted())
    if (!immersiveVideoMode) {
      applyTransparentSystemBarsAndCutout()
      WindowCompat.getInsetsController(window, window.decorView).apply {
        isAppearanceLightStatusBars = !darkThemeActive
        isAppearanceLightNavigationBars = !darkThemeActive
      }
      findViewById<View>(android.R.id.content)?.let { ViewCompat.requestApplyInsets(it) }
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
    webView.setBackgroundColor(bootTopColor)
    ensureWebViewLoopbackBypass()
    // 允许安全访问本地 127.0.0.1 流媒体与 PDF Range 网关，并免除视频倍速/切换流手势限制
    webView.settings.apply {
      mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
      mediaPlaybackRequiresUserGesture = false
      allowContentAccess = true
      if (WebViewFeature.isFeatureSupported(WebViewFeature.ALGORITHMIC_DARKENING)) {
        runCatching { WebSettingsCompat.setAlgorithmicDarkeningAllowed(this, false) }
      }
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
    installBootVeil()
    unlockMaxRefreshRate()
    findViewById<View>(android.R.id.content)?.let { ViewCompat.requestApplyInsets(it) }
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
          .addBypassRule("cg-yt-solver.invalid")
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
      Log.w("PureCloudMain", "同步 WebView 回环直连规则提示: ${e.message}")
    }
  }

  private fun registerHighRefreshDisplayListener() {
    if (displayListenerRegistered) return
    try {
      val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
      dm.registerDisplayListener(highRefreshDisplayListener, null)
      displayListenerRegistered = true
    } catch (e: Throwable) {
      Log.w("PureCloudMain", "注册 DisplayListener 提示: ${e.message}")
    }
  }

  private fun unregisterHighRefreshDisplayListener() {
    if (!displayListenerRegistered) return
    try {
      val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
      dm?.unregisterDisplayListener(highRefreshDisplayListener)
    } catch (_: Throwable) {
    } finally {
      displayListenerRegistered = false
    }
  }

  /**
   * 仅在当前激活分辨率 (`activeMode`) 内挑选最高刷新率（120Hz / 144Hz / 165Hz / 185Hz+）。
   * 严禁跨物理分辨率强切 Display.Mode，彻底避免部分设备在启动或切回前台时触发 SurfaceFlinger 黑闪。
   */
  private fun selectPeakDisplayMode(
    supported: Array<Display.Mode>,
    activeMode: Display.Mode
  ): Display.Mode? {
    if (supported.isEmpty()) return null
    val activeResModes = supported.filter {
      it.physicalWidth == activeMode.physicalWidth &&
        it.physicalHeight == activeMode.physicalHeight
    }
    if (activeResModes.isEmpty()) return activeMode

    val peakHz = activeResModes.maxOfOrNull { it.refreshRate } ?: return activeMode
    if (activeMode.refreshRate >= peakHz - 0.5f) {
      return activeMode
    }
    return activeResModes
      .filter { kotlin.math.abs(it.refreshRate - peakHz) <= 0.05f }
      .maxWithOrNull(
        compareBy<Display.Mode> { if (it.modeId == activeMode.modeId) 1 else 0 }
          .thenBy { it.refreshRate }
      )
      ?: activeResModes.maxByOrNull { it.refreshRate }
      ?: activeMode
  }

  /**
   * 主动解锁原生最高屏幕刷新率（120Hz / 144Hz / 165Hz / 185Hz+，能多高就多高），
   * 仅当当前分辨率存在更高刷新率档位时才切换 preferredDisplayModeId，避免无意义的模式热切导致黑闪。
   */
  private fun unlockMaxRefreshRate(): Float {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return 60f
    try {
      val currentDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        display
      } else {
        @Suppress("DEPRECATION")
        windowManager.defaultDisplay
      } ?: return 60f

      val supported = currentDisplay.supportedModes
      if (supported.isNullOrEmpty()) return currentDisplay.refreshRate

      val activeMode = currentDisplay.mode
      val bestMode = selectPeakDisplayMode(supported, activeMode) ?: return activeMode.refreshRate

      val attrs = window.attributes
      var changed = false
      if (bestMode.modeId != activeMode.modeId && attrs.preferredDisplayModeId != bestMode.modeId) {
        attrs.preferredDisplayModeId = bestMode.modeId
        changed = true
      }
      if (kotlin.math.abs(attrs.preferredRefreshRate - bestMode.refreshRate) > 0.5f) {
        attrs.preferredRefreshRate = bestMode.refreshRate
        changed = true
      }
      if (changed) {
        window.attributes = attrs
        Log.i(
          "PureCloudMain",
          "已申请同分辨率峰值高刷模式: modeId=${bestMode.modeId}, ${bestMode.physicalWidth}x${bestMode.physicalHeight}@${bestMode.refreshRate}Hz"
        )
      }
      // Android 14+ (API 34+): 直接将具体峰值刷新率（如 144f / 165f / 185f）作为 View 帧率提示传入，突破 120Hz 类别上限
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
        runCatching {
          val targetHz = if (bestMode.refreshRate > 60f) {
            bestMode.refreshRate
          } else if (Build.VERSION.SDK_INT >= 35) {
            View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
          } else {
            bestMode.refreshRate
          }
          window.decorView.requestedFrameRate = targetHz
          mainWebView?.requestedFrameRate = targetHz
        }
      }
      return bestMode.refreshRate
    } catch (e: Throwable) {
      Log.w("PureCloudMain", "切换高刷新率显示模式提示: ${e.message}")
      return 60f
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
            Log.e("PureCloudMain", "startActivity ACTION_VIEW 失败: ${inner.message}")
          }
        }
        true
      } catch (e: Throwable) {
        Log.e("PureCloudMain", "解析或构建外部浏览器 Intent 失败: ${e.message}")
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
        Log.w("PureCloudMain", "写入系统剪贴板失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun readFromClipboard(): String? {
      fun readNow(): String? {
        return try {
          val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return null
          if (!cm.hasPrimaryClip()) return ""
          val clip = cm.primaryClip ?: return ""
          if (clip.itemCount <= 0) return ""
          val item = clip.getItemAt(0) ?: return ""
          val coerced = item.coerceToText(this@MainActivity)
          coerced?.toString() ?: ""
        } catch (e: Throwable) {
          Log.w("PureCloudMain", "读取系统剪贴板失败: ${e.message}")
          null
        }
      }

      if (Looper.myLooper() == Looper.getMainLooper()) {
        return readNow()
      }
      val resultRef = AtomicReference<String?>(null)
      val latch = CountDownLatch(1)
      try {
        runOnUiThread {
          try {
            resultRef.set(readNow())
          } finally {
            latch.countDown()
          }
        }
        if (!latch.await(1500L, TimeUnit.MILLISECONDS)) {
          Log.w("PureCloudMain", "读取系统剪贴板等待主线程超时")
          return null
        }
        return resultRef.get()
      } catch (e: Throwable) {
        Log.w("PureCloudMain", "跨线程读取系统剪贴板失败: ${e.message}")
        return null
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
        Log.e("PureCloudMain", "弹出内置视频站点登录窗失败: ${e.message}")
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
            Log.w("PureCloudMain", "唤起外部视频播放器失败: ${inner.message}")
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
            isDark = { darkThemeActive },
            accent = { playerAccent },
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
        Log.e("PureCloudMain", "启动内置原生视频播放器异常: ${e.message}", e)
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
        Log.w("PureCloudMain", "异步更新原生播放器清晰度列表失败: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun updateNativeSubtitles(payloadJson: String): Boolean {
      if (payloadJson.isBlank()) return false
      return try {
        runOnUiThread {
          if (isFinishing || isDestroyed) return@runOnUiThread
          nativeVideoPlayer?.updateSubtitles(payloadJson)
        }
        true
      } catch (e: Throwable) {
        Log.w("PureCloudMain", "推送原生播放器字幕失败: ${e.message}")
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
            lastSafeTopCss = 0
            lastSafeRightCss = 0
            lastSafeBottomCss = 0
            lastSafeLeftCss = 0
            dispatchSafeAreaInsetsToWeb(0, 0, 0, 0, force = true)
            requestedOrientation = if (landscape) {
              ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
              ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
          } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            applyTransparentSystemBarsAndCutout()
            controller.show(WindowInsetsCompat.Type.systemBars())
            controller.isAppearanceLightStatusBars = !darkThemeActive
            controller.isAppearanceLightNavigationBars = !darkThemeActive
            contentRoot?.let { ViewCompat.requestApplyInsets(it) }
          }
        }
        true
      } catch (e: Throwable) {
        Log.w("PureCloudMain", "切换视频沉浸全屏异常: ${e.message}")
        false
      }
    }

    @JavascriptInterface
    fun syncThemePalette(mode: String, top: String, bottom: String, accent: String): Boolean {
      if (mode != "dark" && mode != "light") return false
      val hex = Regex("#[0-9a-fA-F]{6}")
      if (!listOf(top, bottom, accent).all { it.matches(hex) }) return false
      saveBootThemeToPrefs(mode, top, bottom, accent)
      runOnUiThread {
        if (isFinishing || isDestroyed) return@runOnUiThread
        darkThemeActive = mode == "dark"
        playerAccent = Color.parseColor(accent)
        val start = Color.parseColor(top)
        val end = Color.parseColor(bottom)
        bootTopColor = start
        bootBottomColor = end
        val bg = GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM, intArrayOf(start, end))
        window.setBackgroundDrawable(bg)
        window.decorView.setBackgroundColor(start)
        findViewById<View>(android.R.id.content)?.background =
          GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM, intArrayOf(start, end))
        bootVeilView?.background =
          GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM, intArrayOf(start, end))
        mainWebView?.setBackgroundColor(start)
        if (!immersiveVideoMode) {
          applyTransparentSystemBarsAndCutout()
          WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !darkThemeActive
            isAppearanceLightNavigationBars = !darkThemeActive
          }
        }
      }
      return true
    }

    @JavascriptInterface
    fun getSafeAreaInsetsJson(): String {
      return JSONObject().apply {
        put("top", lastSafeTopCss)
        put("right", lastSafeRightCss)
        put("bottom", lastSafeBottomCss)
        put("left", lastSafeLeftCss)
      }.toString()
    }

    @JavascriptInterface
    fun notifyFirstPaintReady(): Boolean {
      runOnUiThread {
        if (isFinishing || isDestroyed) return@runOnUiThread
        dispatchSafeAreaInsetsToWeb(
          lastSafeTopCss,
          lastSafeRightCss,
          lastSafeBottomCss,
          lastSafeLeftCss,
          force = true
        )
        val wv = mainWebView
        if (wv != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
          runCatching {
            wv.postVisualStateCallback(1L, object : WebView.VisualStateCallback() {
              override fun onComplete(requestId: Long) {
                dismissBootVeil(immediate = false)
              }
            })
          }.onFailure {
            dismissBootVeil(immediate = false)
          }
        } else {
          dismissBootVeil(immediate = false)
        }
      }
      return true
    }

    @JavascriptInterface
    fun reassertMaxRefreshRate(): Float {
      return try {
        runOnUiThread {
          if (!isFinishing && !isDestroyed) {
            unlockMaxRefreshRate()
          }
        }
        val d = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
          display
        } else {
          @Suppress("DEPRECATION")
          windowManager.defaultDisplay
        }
        d?.mode?.refreshRate ?: 60f
      } catch (_: Throwable) {
        60f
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
      Log.w("PureCloudMain", "拉起存储权限设置页失败: ${e.message}")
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

  private fun dispatchSafeAreaInsetsToWeb(
    top: Int,
    right: Int,
    bottom: Int,
    left: Int,
    force: Boolean
  ) {
    val key = "$top:$right:$bottom:$left"
    if (!force && key == lastDispatchedSafeAreaKey) return
    lastDispatchedSafeAreaKey = key
    val js = """
      (function(){
        try {
          var root = document.documentElement;
          if (!root) return;
          root.setAttribute('data-cg-edge-to-edge', '1');
          root.style.setProperty('--cg-safe-top', '${top}px');
          root.style.setProperty('--cg-safe-right', '${right}px');
          root.style.setProperty('--cg-safe-bottom', '${bottom}px');
          root.style.setProperty('--cg-safe-left', '${left}px');
        } catch (_) {}
      })();
    """.trimIndent()
    runOnUiThread {
      mainWebView?.evaluateJavascript(js, null)
    }
  }

  private fun dispatchImeInsetToWeb(visible: Boolean, imeInsetPx: Int) {
    val density = resources.displayMetrics.density.coerceAtLeast(1f)
    val cssPx = if (visible) (imeInsetPx / density).toInt().coerceAtLeast(0) else 0
    val key = "${if (visible) 1 else 0}:$cssPx"
    if (key == lastDispatchedImeKey) return
    lastDispatchedImeKey = key
    val openFlag = if (visible) "1" else "0"
    val js = """
      (function(){
        try {
          var root = document.documentElement;
          if (root) {
            root.setAttribute('data-cg-ime-open', '$openFlag');
            root.style.setProperty('--cg-ime-inset', '${cssPx}px');
          }
          if ($visible) {
            setTimeout(function(){
              try {
                var el = document.activeElement;
                if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.isContentEditable)) {
                  el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
                }
              } catch (_) {}
            }, 60);
          }
        } catch (_) {}
      })();
    """.trimIndent()
    runOnUiThread {
      mainWebView?.evaluateJavascript(js, null)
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
      val ime = windowInsets.getInsets(WindowInsetsCompat.Type.ime())
      v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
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
      @Suppress("DEPRECATION")
      win.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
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
            probes.add("https://youtube.com" to ".youtube.com")
            probes.add("https://m.youtube.com" to ".youtube.com")
            probes.add("https://accounts.google.com" to ".google.com")
            probes.add("https://www.google.com" to ".google.com")
          }
          "douyin" -> {
            probes.add("https://www.douyin.com" to ".douyin.com")
            probes.add("https://m.douyin.com" to ".douyin.com")
            probes.add("https://www.iesdouyin.com" to ".iesdouyin.com")
          }
          "xiaohongshu" -> {
            probes.add("https://www.xiaohongshu.com" to ".xiaohongshu.com")
            probes.add("https://edith.xiaohongshu.com" to ".xiaohongshu.com")
          }
          "x" -> {
            probes.add("https://x.com" to ".x.com")
            probes.add("https://twitter.com" to ".twitter.com")
          }
          "telegram" -> {
            probes.add("https://web.telegram.org" to ".telegram.org")
            probes.add("https://telegram.org" to ".telegram.org")
            probes.add("https://t.me" to ".t.me")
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
        Log.w("PureCloudMain", "提取内置登录 Cookie 异常: ${e.message}")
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
    unregisterHighRefreshDisplayListener()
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

  private fun syncInstantVpnMarker() {
    for (dir in YoutubeChallengeSolverServer.resolveSharedOpenListDirs(applicationContext, File(filesDir, "openlist"))) {
      AndroidVpnState.refresh(this, dir)
    }
  }

  private fun prestageOpenListPathsAndStartDaemon() {
    if (OpenListForegroundService.wp00aRequested(intent)) return
    syncInstantVpnMarker()
    try {
      val dataDir = File(filesDir, "openlist")
      val tempDir = File(dataDir, "temp")
      if (!dataDir.exists()) dataDir.mkdirs()
      if (!tempDir.exists()) tempDir.mkdirs()

      // PC-BUG-008/009：预启动本地回环 YouTube 离线 JS 挑战解算桥接服务，并双写桥接与二进制标记至
      // filesDir/openlist 与 dataDir/openlist（对齐 Tauri PathPlugin.getDataDir）
      YoutubeChallengeSolverServer.ensureStarted(applicationContext, dataDir)

      val binFile = File(applicationInfo.nativeLibraryDir, "libopenlist.so")
      if (binFile.exists()) {
        for (dir in YoutubeChallengeSolverServer.resolveSharedOpenListDirs(applicationContext, dataDir)) {
          if (!dir.exists()) dir.mkdirs()
          File(dir, "native_bin_path.txt").writeText(binFile.absolutePath)
        }
      }
    } catch (e: Throwable) {
      Log.w("PureCloudMain", "预写入 native_bin_path 异常: ${e.message}")
    }

    startOpenListForegroundDaemon()
  }

  private fun boostOAuthBackgroundKeepAlive() {
    if (OpenListForegroundService.wp00aRequested(intent)) return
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
      Log.w("PureCloudMain", "刷新 OAuth 后台保活状态异常: ${e.message}")
    }
  }

  private fun startOpenListForegroundDaemon() {
    if (OpenListForegroundService.wp00aRequested(intent)) return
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
      Log.e("PureCloudMain", "启动 OpenListForegroundService 失败，将由 Rust 内核直接托管: ${e.message}")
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
