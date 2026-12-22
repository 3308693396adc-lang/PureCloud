package com.cloudglass.app

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ObjectAnimator
import android.app.Activity
import android.app.Dialog
import android.content.Context
import android.content.pm.ActivityInfo
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Outline
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.text.TextUtils
import android.util.Base64
import android.util.Log
import android.util.TypedValue
import android.view.GestureDetector
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.view.WindowManager
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.annotation.OptIn
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.extractor.DefaultExtractorsFactory
import androidx.media3.ui.AspectRatioFrameLayout
import androidx.media3.ui.PlayerView
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * CloudGlass 影院级 Android 原生全能播放器（Media3 ExoPlayer + FFmpeg 全音频 + OpenGL ES 实时画质增强/8 大滤镜 + 7 大真实声学 DSP）：
 * - 120Hz 高刷解锁与丝滑立方贝塞尔 GPU 属性动效，彻底告别粗糙系统控件与模糊转场；
 * - 自研 OpenGL ES 2.0 硬件零拷贝画布：AMD FidelityFX CAS 对比度自适应超清锐化 + 动态 HDR 去雾 + 8 大实时电影滤镜 + 按住对比原画；
 * - 自研 Media3 浮点 DSP 音效管线：完整同步 7 大影院音效 + 100%~200% 防破音响度增益，硬解/软解全音轨生效；
 * - 右侧高定「画质 | 音效 | 滤镜」三合一连续滚动锚点联动抽屉（点击 Tab 平滑滚动定位、滑动自动高亮切换）；
 * - 完整手势体验：单击显隐、双击中部播停、双击左右边缘 ±10s、长按 2.0x 快进、左右滑 Seek、左上下亮度、右上下音量、屏幕防误触锁。
 */
@OptIn(UnstableApi::class)
class NativeVideoPlayerOverlay(
  private val activity: Activity,
  private val isDark: () -> Boolean,
  private val accent: () -> Int,
  private val onDispatchEvent: (JSONObject) -> Unit,
  private val onOpenExternalFallback: (String, String) -> Unit
) {

  private var viewMode = false
  private var playerMode = "cloud"
  private var sizeLabel = ""
  private var deband = 0
  private var autoNext = true
  private var skipIntroSec = 0
  private var episodeItems: List<EpisodeItem> = emptyList()
  private val preferenceName get() = if (viewMode) "${PREFS_NAME}_view" else PREFS_NAME

  private data class EpisodeItem(
    val fullPath: String,
    val title: String,
    val episodeLabel: String,
    val active: Boolean
  )
  private fun blend(from: Int, to: Int, ratio: Float) =
    androidx.core.graphics.ColorUtils.blendARGB(from, to, ratio)
  private val ink get() = if (isDark()) Color.WHITE else Color.rgb(30, 32, 40)
  private val panel get() = blend(if (isDark()) Color.rgb(21, 23, 30) else Color.rgb(245, 246, 250), accent(), 0.055f)
  private val cardFill get() = if (isDark()) blend(panel, ink, 0.07f) else Color.WHITE
  private val muted get() = blend(ink, panel, 0.33f)
  private val hairline get() = blend(panel, ink, 0.12f)
  private val selectedFill get() = blend(cardFill, accent(), if (isDark()) 0.22f else 0.12f)
  private val selectedInk get() = blend(accent(), ink, if (isDark()) 0.52f else 0.43f)
  private val overlayAccent get() = blend(accent(), Color.WHITE, 0.73f)

  data class SourceItem(
    val id: String,
    val label: String,
    val subLabel: String,
    val badge: String,
    val url: String,
    val isHls: Boolean,
    val isFeatured: Boolean,
    val hdrEnhance: Boolean,
    val containerExt: String,
    val isRawSource: Boolean,
    val width: Int,
    val height: Int
  )

  private data class AudioTrackEntry(
    val groupIndex: Int,
    val trackIndex: Int,
    val label: String,
    val selected: Boolean
  )

  private data class FilterMeta(
    val id: String,
    val label: String,
    val desc: String,
    val tag: String
  )

  companion object {
    private const val PREFS_NAME = "cloudglass_cinema_player_prefs"
    private val EASE_OUT = PathInterpolator(0.22f, 1f, 0.36f, 1f)

    private val FILTER_LIST = listOf(
      FilterMeta("original", "原片", "还原片源原始白平衡与色彩层次", ""),
      FilterMeta("vivid", "浓彩", "鲜活饱和增强，画面明艳通透不溢色", "鲜活"),
      FilterMeta("warm_sun", "暖阳", "金色日光暖调润色，肤色温暖明媚", "暖调"),
      FilterMeta("bright", "明亮", "提亮暗部细节，老剧暗场清澈通透", "提亮"),
      FilterMeta("retro", "复古", "经典胶片暖黄与柔和暗部质感", "胶片"),
      FilterMeta("cool", "清冷", "冷冽青蓝影调，高级干净空气感", "冷调"),
      FilterMeta("forest", "森系", "日系胶片清透绿意，清新自然", "清新"),
      FilterMeta("cinema", "影院", "青橙电影级调色，深邃暗部与暖金高光", "HDR")
    )

    private val SPEED_OPTIONS = listOf(0.5f, 0.75f, 1.0f, 1.25f, 1.5f, 2.0f, 3.0f)
    private val FIT_LABELS = listOf("适应", "铺满", "拉伸")
    private val FIT_KEYS = listOf("contain", "cover", "fill")
    private val FIT_RESIZE_MODES = listOf(
      AspectRatioFrameLayout.RESIZE_MODE_FIT,
      AspectRatioFrameLayout.RESIZE_MODE_ZOOM,
      AspectRatioFrameLayout.RESIZE_MODE_FILL
    )
  }

  private val mainHandler = Handler(Looper.getMainLooper())
  private val audioDspProcessor = CinemaAudioDspProcessor()

  private var dialog: Dialog? = null
  private var exoPlayer: ExoPlayer? = null
  private var glVideoView: CinemaVideoSurfaceView? = null
  private var fallbackPlayerView: PlayerView? = null
  private var usingFallbackSurface: Boolean = false
  private var videoHostFrame: FrameLayout? = null

  // 媒体与队列状态
  private var hasPlayed = false
  private var fullPath: String = ""
  private var title: String = ""
  private var driveKind: String = ""
  private var hasPrev: Boolean = false
  private var hasNext: Boolean = false
  private var sources: List<SourceItem> = emptyList()
  private var activeSourceIndex: Int = 0
  private val failedSourceIndices = HashSet<Int>()
  private var decodedVideoWidth: Int = 0
  private var decodedVideoHeight: Int = 0

  // 跨端同步偏好状态（画质增强 + 7 大音效 + 8 大滤镜 + 倍速 + 画面比例）
  private var enhanceEnabled: Boolean = true
  private var enhanceStrength: Int = 55
  private var soundEffectId: String = "standard"
  private var volumeBoost: Float = 1.0f
  private var filterId: String = "original"
  private var filterIntensity: Int = 80
  private var playbackSpeed: Float = 1.0f
  private var fitModeIndex: Int = 0

  // 播放与交互状态
  private var controlsVisible: Boolean = true
  private var isLocked: Boolean = false
  private var isLandscape: Boolean = false
  private var userToggledOrientation: Boolean = false
  private var isLongPressBoosting: Boolean = false
  private var userSeeking: Boolean = false
  private var lastReportedSec: Double = 0.0
  private var lastKnownDurationSec: Double = 0.0
  private var pendingSeekMs: Long = 0L
  private var closedDispatched: Boolean = false
  private var lastProgressSyncSec: Long = -1L

  // 抽屉状态
  private var drawerMode: Int = 0 // 0=closed, 1=avf(画质/音效/滤镜), 2=speed
  private var activeAvfTab: Int = 0 // 0=画质, 1=音效, 2=滤镜
  private var isProgrammaticScroll: Boolean = false

  // 主界面 UI 引用
  private var rootLayout: FrameLayout? = null
  private var controlsOverlay: FrameLayout? = null
  private var topBar: LinearLayout? = null
  private var bottomBar: LinearLayout? = null
  private var lockBtnBox: FrameLayout? = null
  private var lockIconView: CinemaVectorIconView? = null
  private var viewBadgeText: TextView? = null
  private var titleText: TextView? = null
  private var subtitleText: TextView? = null
  private var captionText: TextView? = null
  private var captionButton: TextView? = null
  private var subtitleMode = "off"
  private val captionsEnabled get() = subtitleMode != "off"
  private val captionLabels = linkedMapOf("off" to "关闭字幕", "en" to "英文", "zh" to "中文", "both" to "中英双语")
  private var captionPositionMs = -1L
  private var triedLegacySeekFallback = false
  private var playPauseIcon: CinemaVectorIconView? = null
  private var prevBtnWrap: FrameLayout? = null
  private var nextBtnWrap: FrameLayout? = null
  private var trackTopBtn: FrameLayout? = null
  private var episodesActionBtn: TextView? = null
  private var qualityActionBtn: TextView? = null
  private var audioActionBtn: TextView? = null
  private var filterActionBtn: TextView? = null
  private var speedActionBtn: TextView? = null
  private var drawerSimpleTitle: TextView? = null
  private var fitTopBtn: FrameLayout? = null
  private var currentTimeText: TextView? = null
  private var durationTimeText: TextView? = null
  private var seekBar: CinemaSeekBar? = null
  private var loadingSpinner: LinearLayout? = null
  private var loadingLabel: TextView? = null
  private var boostBadge: LinearLayout? = null
  private var hudContainer: LinearLayout? = null
  private var hudIconView: CinemaVectorIconView? = null
  private var hudMainText: TextView? = null
  private var hudSubText: TextView? = null
  private var hudBarTrack: FrameLayout? = null
  private var hudBarFill: View? = null
  private var centerFeedbackBox: FrameLayout? = null
  private var centerFeedbackIcon: CinemaVectorIconView? = null
  private var errorPanel: LinearLayout? = null
  private var errorDetailText: TextView? = null

  // 右侧抽屉 UI 引用
  private var drawerScrim: View? = null
  private var drawerContainer: LinearLayout? = null
  private var avfTabHeader: LinearLayout? = null
  private var speedHeader: LinearLayout? = null
  private var tabButtons = arrayOfNulls<TextView>(3)
  private var tabIndicator: View? = null
  private var drawerScrollView: ScrollView? = null
  private var drawerContentHost: LinearLayout? = null
  private var sectionQuality: LinearLayout? = null
  private var sectionAudio: LinearLayout? = null
  private var sectionFilter: LinearLayout? = null
  private var compareOriginalBtn: TextView? = null

  private val hideControlsRunnable = Runnable {
    if (drawerMode != 0) return@Runnable
    if (exoPlayer?.isPlaying == true) {
      setControlsVisible(false, animated = true)
    }
  }

  private val hideHudRunnable = Runnable {
    val hud = hudContainer ?: return@Runnable
    hud.animate().cancel()
    hud.animate()
      .alpha(0f)
      .setDuration(180L)
      .setInterpolator(EASE_OUT)
      .withEndAction { hud.visibility = View.GONE }
      .start()
  }

  private val hideLockOnlyRunnable = Runnable {
    if (isLocked && !controlsVisible) {
      lockBtnBox?.animate()?.alpha(0f)?.setDuration(180L)?.withEndAction {
        if (isLocked && !controlsVisible) lockBtnBox?.visibility = View.GONE
      }?.start()
    }
  }

  private val progressTickRunnable = object : Runnable {
    override fun run() {
      val p = exoPlayer ?: return
      val posMs = p.currentPosition.coerceAtLeast(0L)
      val actualDurMs = p.duration.coerceAtLeast(0L)
      val durMs = actualDurMs.takeIf { it > 0L } ?: (lastKnownDurationSec * 1000).toLong()
      val bufMs = p.bufferedPosition.coerceAtLeast(0L)

      if (actualDurMs > 0L) lastKnownDurationSec = actualDurMs / 1000.0
      if (posMs > 0L) lastReportedSec = posMs / 1000.0

      val canSeek = p.isCurrentMediaItemSeekable && durMs > 0L
      seekBar?.isEnabled = canSeek
      if (!userSeeking) {
        currentTimeText?.text = formatClock(posMs / 1000.0)
        durationTimeText?.text = if (durMs > 0L) formatClock(durMs / 1000.0) else "--:--"
        if (durMs > 0L) {
          seekBar?.setProgressRatio((posMs.toDouble() / durMs.toDouble()).toFloat())
          seekBar?.setBufferedRatio((bufMs.toDouble() / durMs.toDouble()).toFloat())
        } else {
          seekBar?.setProgressRatio(0f)
          seekBar?.setBufferedRatio(0f)
        }
      }

      if (!canSeek && posMs >= 1500L) {
        maybeSwitchToSeekableSource(p, posMs)
      }
      val secNow = posMs / 1000L
      if (captionsEnabled && captionPositionMs != posMs) {
        dispatchSubtitlePosition(posMs)
      }
      if (p.isPlaying && posMs > 500L &&
          (lastProgressSyncSec < 0 || kotlin.math.abs(secNow - lastProgressSyncSec) >= 5L)) {
        lastProgressSyncSec = secNow
        emitEvent("progress", null)
      }

      mainHandler.postDelayed(this, 250L)
    }
  }

  fun openOrUpdate(payloadJson: String): Boolean {
    return try {
      val obj = JSONObject(payloadJson)
      val nextPath = obj.optString("fullPath", "").trim()
      val nextTitle = obj.optString("title", "视频播放").trim()
      val nextDrive = obj.optString("driveKind", "")
      val nextHasPrev = obj.optBoolean("hasPrev", false)
      val nextHasNext = obj.optBoolean("hasNext", false)
      val resumeSec = obj.optDouble("resumeSec", 0.0)
      val defaultSourceId = obj.optString("defaultSourceId", "")
      val arr = obj.optJSONArray("sources") ?: JSONArray()

      // 载入本地持久化偏好，并用前端透传的 prefs 覆盖同步（保持 Windows/WebView 与 Android 100% 同步）
      val rawMode = obj.optString("playerMode", "").trim().lowercase()
      viewMode = when (rawMode) {
        "view" -> true
        "cloud" -> false
        else -> obj.optBoolean("viewMode", false)
      }
      playerMode = if (viewMode) "view" else "cloud"
      val parsedEpisodes = ArrayList<EpisodeItem>()
      obj.optJSONArray("episodes")?.let { epArr ->
        for (i in 0 until epArr.length()) {
          val ep = epArr.optJSONObject(i) ?: continue
          val epPath = ep.optString("fullPath", "").trim()
          if (epPath.isEmpty()) continue
          parsedEpisodes.add(
            EpisodeItem(
              fullPath = epPath,
              title = ep.optString("title", "第 ${i + 1} 集").trim(),
              episodeLabel = ep.optString("episodeLabel", "第 ${i + 1} 集").trim(),
              active = ep.optBoolean("active", epPath == nextPath)
            )
          )
        }
      }
      episodeItems = if (viewMode) parsedEpisodes else emptyList()
      loadLocalPrefs()
      obj.optJSONObject("prefs")?.let { applyPrefsJson(it, persist = true) }

      val parsedSources = ArrayList<SourceItem>(arr.length())
      for (i in 0 until arr.length()) {
        val s = arr.optJSONObject(i) ?: continue
        val url = s.optString("url", "").trim()
        if (url.isEmpty()) continue
        parsedSources.add(
          SourceItem(
            id = s.optString("id", "src_$i"),
            label = s.optString("label", "清晰度"),
            subLabel = s.optString("sub_label", ""),
            badge = s.optString("badge", ""),
            url = url,
            isHls = s.optBoolean("is_hls", false),
            isFeatured = s.optBoolean("is_featured", false),
            hdrEnhance = s.optBoolean("hdr_enhance", false),
            containerExt = s.optString("container_ext", "").lowercase(),
            isRawSource = s.optBoolean("is_raw_source", false),
            width = s.optInt("width", 0),
            height = s.optInt("height", 0)
          )
        )
      }
      if (parsedSources.isEmpty()) return false

      if (dialog?.isShowing == true && fullPath.isNotEmpty() && fullPath != nextPath) {
        emitEvent("progress", null)
      }

      hasPlayed = false
      fullPath = nextPath
      subtitleMode = "off"
      captionPositionMs = -1L
      triedLegacySeekFallback = false
      refreshCaptionButton()
      captionText?.visibility = View.GONE
      title = nextTitle
      sizeLabel = obj.optString("sizeLabel", "")
      driveKind = nextDrive
      hasPrev = nextHasPrev
      hasNext = nextHasNext
      sources = parsedSources
      failedSourceIndices.clear()
      closedDispatched = false
      userToggledOrientation = false
      isLocked = false
      decodedVideoWidth = 0
      decodedVideoHeight = 0
      lastProgressSyncSec = -1L
      lastReportedSec = if (resumeSec > 1.0) resumeSec else 0.0
      lastKnownDurationSec = positiveDuration(obj)
      val autoSkipApplied = viewMode && resumeSec <= 2.0 && skipIntroSec > 0
      pendingSeekMs = when {
        resumeSec > 2.0 -> (resumeSec * 1000.0).toLong()
        autoSkipApplied -> skipIntroSec * 1000L
        else -> 0L
      }

      // 优先选择原画母片直通，其次按云端旗舰或 defaultSourceId
      val preferredIdx = parsedSources.indexOfFirst { it.isRawSource }.takeIf { it >= 0 }
        ?: parsedSources.indexOfFirst { it.isFeatured }.takeIf { it >= 0 }
        ?: parsedSources.indexOfFirst { it.id == defaultSourceId }.takeIf { it >= 0 }
        ?: 0
      activeSourceIndex = preferredIdx

      ensureDialogAndPlayer()
      applyAllActiveMediaEffects()
      refreshHeaderAndBottomMeta()
      loadSourceAt(activeSourceIndex, pendingSeekMs)
      if (resumeSec > 2.0) {
        showSimpleHud("已为您续播至 ${formatClock(resumeSec)}")
      } else if (autoSkipApplied) {
        showSimpleHud("View 已自动跳过片头 ${skipIntroSec}s")
      }
      true
    } catch (e: Throwable) {
      Log.e("CloudGlassPlayer", "启动影院级原生播放器失败: ${e.message}", e)
      false
    }
  }

  /**
   * 后台异步补全多清晰度列表（两阶段 0ms 秒开架构）：
   * 绝不打断正在播放的视频流，仅将完整清晰度列表无缝合并到画质抽屉与自动降级链中。
   */
  fun mergeExtraSources(payloadJson: String) {
    runCatching {
      if (dialog?.isShowing != true) return
      val obj = JSONObject(payloadJson)
      val targetPath = obj.optString("fullPath", "").trim()
      if (targetPath.isEmpty() || targetPath != fullPath) return
      val duration = positiveDuration(obj)
      if (duration > 0 && exoPlayer?.duration?.coerceAtLeast(0L) == 0L) {
        lastKnownDurationSec = duration
        if (!userSeeking) {
          durationTimeText?.text = formatClock(duration)
        }
      }
      val arr = obj.optJSONArray("sources") ?: return
      val parsed = ArrayList<SourceItem>(arr.length())
      for (i in 0 until arr.length()) {
        val s = arr.optJSONObject(i) ?: continue
        val url = s.optString("url", "").trim()
        if (url.isEmpty()) continue
        parsed.add(
          SourceItem(
            id = s.optString("id", "src_$i"),
            label = s.optString("label", "清晰度"),
            subLabel = s.optString("sub_label", ""),
            badge = s.optString("badge", ""),
            url = url,
            isHls = s.optBoolean("is_hls", false),
            isFeatured = s.optBoolean("is_featured", false),
            hdrEnhance = s.optBoolean("hdr_enhance", false),
            containerExt = s.optString("container_ext", "").lowercase(),
            isRawSource = s.optBoolean("is_raw_source", false),
            width = s.optInt("width", 0),
            height = s.optInt("height", 0)
          )
        )
      }
      if (parsed.isEmpty()) return

      val curActive = sources.getOrNull(activeSourceIndex)
      val merged = ArrayList<SourceItem>(parsed.size + 1)
      merged.addAll(parsed)
      var nextActiveIdx = if (curActive != null) {
        merged.indexOfFirst { it.url == curActive.url || it.id == curActive.id }
      } else {
        -1
      }
      if (nextActiveIdx < 0 && curActive != null) {
        merged.add(curActive)
        nextActiveIdx = merged.lastIndex
      }
      sources = merged
      activeSourceIndex = nextActiveIdx.coerceAtLeast(0)
      refreshHeaderAndBottomMeta()
      exoPlayer?.let { p ->
        val noDurationOrUnseekable = !p.isCurrentMediaItemSeekable || p.duration <= 0L
        if (noDurationOrUnseekable && p.playbackState == Player.STATE_READY) {
          maybeSwitchToSeekableSource(p, p.currentPosition.coerceAtLeast(0L))
        }
      }
      if (drawerMode == 1) {
        val ctx = dialog?.context
        val host = drawerContentHost
        if (ctx != null && host != null) {
          val prevY = drawerScrollView?.scrollY ?: 0
          rebuildAvfSections(ctx, host)
          drawerScrollView?.post { drawerScrollView?.scrollTo(0, prevY) }
        }
      }
    }
  }

  fun updateSubtitles(payloadJson: String) {
    if (!captionsEnabled || dialog?.isShowing != true) return
    val payload = runCatching { JSONObject(payloadJson) }.getOrNull() ?: return
    if (payload.optString("fullPath") != fullPath) return
    val lines = listOf("translated", "original", "status")
      .map { payload.optString(it) }
      .filter { it.isNotBlank() }
      .joinToString("\n")
    captionText?.apply {
      text = lines
      visibility = if (lines.isEmpty()) View.GONE else View.VISIBLE
    }
  }

  private fun dispatchSubtitlePosition(positionMs: Long, enabled: Boolean? = null) {
    captionPositionMs = positionMs
    onDispatchEvent(JSONObject().apply {
      put("type", "subtitles")
      put("fullPath", fullPath)
      put("currentTime", positionMs / 1000.0)
      enabled?.let { put("subtitlesEnabled", it); put("subtitleMode", subtitleMode) }
    })
  }

  private fun refreshCaptionButton() {
    captionButton?.apply {
      isSelected = captionsEnabled
      setTextColor(if (isSelected) Color.parseColor("#FFDA85") else Color.WHITE)
      text = when (subtitleMode) {
        "off" -> "字幕"
        "both" -> "中英"
        else -> captionLabels[subtitleMode]
      }
      contentDescription = "字幕语言，当前" + captionLabels[subtitleMode]
    }
  }

  fun closeFromJs() {
    dismissWithSnapshot(notifyJs = false)
  }

  fun isShowing(): Boolean = dialog?.isShowing == true

  private fun loadLocalPrefs() {
    runCatching {
      val sp = activity.getSharedPreferences(preferenceName, Context.MODE_PRIVATE)
      deband = if (viewMode) sp.getInt("deband", 0).coerceIn(0, 100) else 0
      autoNext = if (viewMode) sp.getBoolean("autoNext", true) else false
      skipIntroSec = if (viewMode) sp.getInt("skipIntroSec", 0).coerceIn(0, 300) else 0
      enhanceEnabled = sp.getBoolean("enhanceEnabled", true)
      enhanceStrength = sp.getInt("enhanceStrength", 55).coerceIn(0, 100)
      soundEffectId = sp.getString("soundEffect", "standard") ?: "standard"
      volumeBoost = sp.getFloat("volumeBoost", 1.0f).coerceIn(1.0f, 2.0f)
      filterId = sp.getString("filterId", "original") ?: "original"
      filterIntensity = sp.getInt("filterIntensity", 80).coerceIn(0, 100)
      playbackSpeed = sp.getFloat("playbackRate", 1.0f).coerceIn(0.5f, 3.0f)
      val fitStr = sp.getString("fitMode", "contain") ?: "contain"
      fitModeIndex = FIT_KEYS.indexOf(fitStr).takeIf { it >= 0 } ?: 0
    }
  }

  private fun saveLocalPrefs() {
    runCatching {
      activity.getSharedPreferences(preferenceName, Context.MODE_PRIVATE).edit()
        .putInt("deband", deband)
        .putBoolean("autoNext", autoNext)
        .putInt("skipIntroSec", skipIntroSec)
        .putBoolean("enhanceEnabled", enhanceEnabled)
        .putInt("enhanceStrength", enhanceStrength)
        .putString("soundEffect", soundEffectId)
        .putFloat("volumeBoost", volumeBoost)
        .putString("filterId", filterId)
        .putInt("filterIntensity", filterIntensity)
        .putFloat("playbackRate", playbackSpeed)
        .putString("fitMode", FIT_KEYS[fitModeIndex])
        .apply()
    }
  }

  private fun applyPrefsJson(p: JSONObject, persist: Boolean) {
    if (viewMode && p.has("deband")) deband = p.optInt("deband", deband).coerceIn(0, 100)
    if (viewMode && p.has("autoNext")) autoNext = p.optBoolean("autoNext", autoNext)
    if (viewMode && p.has("skipIntroSec")) skipIntroSec = p.optInt("skipIntroSec", skipIntroSec).coerceIn(0, 300)
    if (p.has("enhanceEnabled")) enhanceEnabled = p.optBoolean("enhanceEnabled", enhanceEnabled)
    if (p.has("enhanceStrength")) enhanceStrength = p.optInt("enhanceStrength", enhanceStrength).coerceIn(0, 100)
    if (p.has("soundEffect")) {
      val s = p.optString("soundEffect", "standard")
      if (CinemaAudioDspProcessor.PRESETS.any { it.id == s }) soundEffectId = s
    }
    if (p.has("volumeBoost")) volumeBoost = p.optDouble("volumeBoost", volumeBoost.toDouble()).toFloat().coerceIn(1.0f, 2.0f)
    if (p.has("filterId")) {
      val f = p.optString("filterId", "original")
      if (FILTER_LIST.any { it.id == f }) filterId = f
    }
    if (p.has("filterIntensity")) filterIntensity = p.optInt("filterIntensity", filterIntensity).coerceIn(0, 100)
    if (p.has("playbackRate")) playbackSpeed = p.optDouble("playbackRate", playbackSpeed.toDouble()).toFloat().coerceIn(0.5f, 3.0f)
    if (p.has("fitMode")) {
      val idx = FIT_KEYS.indexOf(p.optString("fitMode", "contain"))
      if (idx >= 0) fitModeIndex = idx
    }
    if (persist) saveLocalPrefs()
  }

  private fun buildPrefsJson(): JSONObject {
    return JSONObject().apply {
      put("playerMode", playerMode)
      put("deband", deband)
      if (viewMode) {
        put("autoNext", autoNext)
        put("skipIntroSec", skipIntroSec)
      }
      put("enhanceEnabled", enhanceEnabled)
      put("enhanceStrength", enhanceStrength)
      put("soundEffect", soundEffectId)
      put("volumeBoost", (volumeBoost * 20f).roundToInt() / 20.0)
      put("filterId", filterId)
      put("filterIntensity", filterIntensity)
      put("playbackRate", playbackSpeed.toDouble())
      put("fitMode", FIT_KEYS[fitModeIndex])
    }
  }

  private fun persistAndSyncPrefsToWeb() {
    saveLocalPrefs()
    val payload = JSONObject().apply {
      put("type", "prefs")
      put("fullPath", fullPath)
      put("prefs", buildPrefsJson())
    }
    onDispatchEvent(payload)
  }

  private fun applyAllActiveMediaEffects() {
    audioDspProcessor.setEffectAndBoost(soundEffectId, volumeBoost)
    glVideoView?.setVisualEffect(enhanceEnabled, enhanceStrength, filterId, filterIntensity)
    glVideoView?.setDeband(deband)
    glVideoView?.setFitMode(fitModeIndex)
    fallbackPlayerView?.resizeMode = FIT_RESIZE_MODES[fitModeIndex]
    exoPlayer?.playbackParameters = PlaybackParameters(if (isLongPressBoosting) 2.0f else playbackSpeed)
  }

  private fun ensureDialogAndPlayer() {
    if (dialog?.isShowing == true && exoPlayer != null) {
      return
    }
    releasePlayerOnly()
    usingFallbackSurface = false

    val dlg = Dialog(activity, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
    dlg.setCancelable(true)
    dlg.setOnKeyListener { _, keyCode, event ->
      if (keyCode == KeyEvent.KEYCODE_BACK && event.action == KeyEvent.ACTION_UP) {
        if (drawerMode != 0) {
          closeDrawer()
          true
        } else {
          dismissWithSnapshot(notifyJs = true)
          true
        }
      } else {
        false
      }
    }
    dlg.setOnDismissListener {
      cleanupAfterDismiss(notifyJs = !closedDispatched)
    }

    val root = buildUiTree(dlg.context)
    rootLayout = root
    dlg.setContentView(root)

    dlg.window?.let { win ->
      win.setWindowAnimations(0)
      win.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
      win.setBackgroundDrawableResource(android.R.color.black)
      win.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
      win.addFlags(WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED)
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
        win.attributes = win.attributes.apply {
          layoutInDisplayCutoutMode =
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
      }
      applyHighRefreshRateToWindow(win)
      applyImmersiveSystemBars(win)
    }

    // 防止全局代理拦截本地 127.0.0.1 流媒体回环网关
    runCatching {
      val curNonProxy = System.getProperty("http.nonProxyHosts").orEmpty()
      val required = listOf("localhost", "127.0.0.1", "[::1]")
      if (required.any { !curNonProxy.contains(it) }) {
        val merged = (curNonProxy.split("|").filter { it.isNotBlank() } + required).distinct().joinToString("|")
        System.setProperty("http.nonProxyHosts", merged)
      }
    }

    val httpFactory = DefaultHttpDataSource.Factory()
      .setAllowCrossProtocolRedirects(true)
      .setConnectTimeoutMs(10_000)
      .setReadTimeoutMs(25_000)
      .setUserAgent("CloudGlass-Android/Media3")

    // 挂载自研 7 大声学 DSP 音频处理器 + Jellyfin FFmpeg 全音频软解扩展
    val renderersFactory = object : DefaultRenderersFactory(activity) {
      override fun buildAudioSink(
        context: Context,
        enableFloatOutput: Boolean,
        enableAudioTrackPlaybackParams: Boolean
      ): AudioSink {
        return DefaultAudioSink.Builder(context)
          .setEnableFloatOutput(enableFloatOutput)
          .setEnableAudioTrackPlaybackParams(enableAudioTrackPlaybackParams)
          .setAudioProcessors(arrayOf(audioDspProcessor))
          .build()
      }
    }.setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
      .setEnableDecoderFallback(true)

    // 极速秒开缓冲策略：250ms 立即吐出首帧（配合后端 4 并发滑窗流化器），同时保留 15s 回退缓冲支持往回拖拽 0ms 瞬播
    val loadControl = DefaultLoadControl.Builder()
      .setBufferDurationsMs(15_000, 50_000, 250, 600)
      .setBackBuffer(15_000, true)
      .build()

    val extractorsFactory = DefaultExtractorsFactory()
      .setConstantBitrateSeekingEnabled(true)
      .setConstantBitrateSeekingAlwaysEnabled(true)
      .setTsExtractorTimestampSearchBytes(1024 * 1024)

    val player = ExoPlayer.Builder(activity, renderersFactory)
      .setMediaSourceFactory(DefaultMediaSourceFactory(httpFactory, extractorsFactory))
      .setLoadControl(loadControl)
      .setSeekBackIncrementMs(10_000L)
      .setSeekForwardIncrementMs(10_000L)
      .build()

    player.addListener(object : Player.Listener {
      override fun onPlaybackStateChanged(playbackState: Int) {
        when (playbackState) {
          Player.STATE_BUFFERING -> showLoading(true, currentBufferingLabel())
          Player.STATE_READY -> {
            showLoading(false, "")
            errorPanel?.visibility = View.GONE
            if (player.duration != C.TIME_UNSET && player.duration > 0L) {
              lastKnownDurationSec = player.duration / 1000.0
            }
            updateTrackButtonVisibility()
            updatePlayPauseVisual()
            scheduleAutoHide()
          }
          Player.STATE_ENDED -> {
            showLoading(false, "")
            setControlsVisible(true, animated = true)
            updatePlayPauseVisual()
            emitEvent(if (viewMode && autoNext && hasNext && hasPlayed) "next" else "progress", null)
          }
          Player.STATE_IDLE -> updatePlayPauseVisual()
        }
      }

      override fun onIsPlayingChanged(isPlaying: Boolean) {
        if (isPlaying) hasPlayed = true
        updatePlayPauseVisual()
        if (isPlaying) {
          scheduleAutoHide()
        } else {
          mainHandler.removeCallbacks(hideControlsRunnable)
          if (!isLocked) setControlsVisible(true, animated = true)
        }
      }

      override fun onVideoSizeChanged(videoSize: VideoSize) {
        if (videoSize.width > 0 && videoSize.height > 0) {
          decodedVideoWidth = videoSize.width
          decodedVideoHeight = videoSize.height
          glVideoView?.setVideoFormat(
            videoSize.width,
            videoSize.height,
            videoSize.pixelWidthHeightRatio
          )
          refreshHeaderAndBottomMeta()
          if (!userToggledOrientation && videoSize.width > videoSize.height * 1.15f && !isLandscape) {
            setOrientationLandscape(true, byUser = false)
          }
        }
      }

      override fun onTracksChanged(tracks: androidx.media3.common.Tracks) {
        updateTrackButtonVisibility()
      }

      override fun onPlayerError(error: PlaybackException) {
        val httpCode = extractHttpResponseCode(error)
        Log.w(
          "CloudGlassPlayer",
          "ExoPlayer 播放异常 (srcIndex=$activeSourceIndex, http=$httpCode): ${error.errorCodeName} ${error.message}"
        )
        failedSourceIndices.add(activeSourceIndex)
        val nextIdx = findNextFallbackSourceIndex()
        if (nextIdx >= 0) {
          val resumeMs = player.currentPosition.coerceAtLeast(pendingSeekMs)
          activeSourceIndex = nextIdx
          refreshHeaderAndBottomMeta()
          showSimpleHud("已自动切换至「${sources[nextIdx].label}」")
          loadSourceAt(nextIdx, resumeMs)
        } else {
          showLoading(false, "")
          errorDetailText?.text = buildFriendlyErrorDetail(error, httpCode)
          errorPanel?.visibility = View.VISIBLE
          setControlsVisible(true, animated = true)
        }
      }
    })

    exoPlayer = player
    glVideoView?.getActiveDecoderSurface()?.let { surf ->
      if (surf.isValid) player.setVideoSurface(surf)
    }
    if (usingFallbackSurface) {
      fallbackPlayerView?.player = player
    }

    dialog = dlg
    dlg.show()

    // 极简柔和淡入呈现，彻底杜绝旧版系统窗口缩放模糊
    root.alpha = 0f
    root.animate().alpha(1f).setDuration(170L).setInterpolator(EASE_OUT).start()

    mainHandler.removeCallbacks(progressTickRunnable)
    mainHandler.post(progressTickRunnable)
  }

  private fun applyHighRefreshRateToWindow(win: android.view.Window) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return
    runCatching {
      val currentDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        activity.display
      } else {
        @Suppress("DEPRECATION")
        activity.windowManager.defaultDisplay
      } ?: return
      val supported = currentDisplay.supportedModes
      if (supported.isNullOrEmpty()) return
      val activeMode = currentDisplay.mode
      val sameRes = supported.filter {
        it.physicalWidth == activeMode.physicalWidth && it.physicalHeight == activeMode.physicalHeight
      }.ifEmpty { supported.toList() }
      val best = sameRes.filter { it.refreshRate in 119f..121f }.minByOrNull { abs(it.refreshRate - 120f) }
        ?: sameRes.filter { it.refreshRate >= 89.5f }.maxByOrNull { it.refreshRate }
        ?: sameRes.maxByOrNull { it.refreshRate }
        ?: return
      win.attributes = win.attributes.apply {
        preferredDisplayModeId = best.modeId
        preferredRefreshRate = best.refreshRate
      }
      if (Build.VERSION.SDK_INT >= 35) {
        runCatching {
          win.decorView.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
        }
      }
    }
  }

  private fun activateFallbackSurfaceView() {
    if (usingFallbackSurface) return
    usingFallbackSurface = true
    val host = videoHostFrame ?: return
    val ctx = host.context
    glVideoView?.visibility = View.GONE
    val pv = PlayerView(ctx).apply {
      useController = false
      keepScreenOn = true
      setShutterBackgroundColor(Color.BLACK)
      resizeMode = FIT_RESIZE_MODES[fitModeIndex]
      layoutParams = FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }
    fallbackPlayerView = pv
    host.addView(pv)
    pv.player = exoPlayer
  }

  private fun positiveDuration(payload: JSONObject): Double =
    payload.optDouble("durationSec", 0.0).takeIf { it.isFinite() && it > 0.0 } ?: 0.0

  private fun seekableDurationMs(): Long {
    val player = exoPlayer ?: return 0L
    if (!player.isCurrentMediaItemSeekable) return 0L
    return player.duration.takeIf { it > 0L } ?: (lastKnownDurationSec * 1000).toLong()
  }

  private fun maybeSwitchToSeekableSource(player: ExoPlayer, positionMs: Long) {
    if (triedLegacySeekFallback || player.playbackState != Player.STATE_READY || player.isCurrentMediaItemLive) return
    val current = sources.getOrNull(activeSourceIndex) ?: return
    val isOriginal = current.isRawSource || current.id == "openlist_raw" || current.id == "svip_raw"
    if (!isOriginal || current.isHls) return
    if (current.containerExt != "mp4" && current.containerExt != "ts") return
    val fallback = sources.indexOfFirst { it.isHls && it.url != current.url }.takeIf { it >= 0 }
      ?: sources.indexOfFirst { it.id.startsWith("quark_") && !it.isRawSource && it.url != current.url }
    if (fallback < 0) return
    triedLegacySeekFallback = true
    activeSourceIndex = fallback
    loadSourceAt(fallback, positionMs, player.playWhenReady)
    showSimpleHud("原画无法拖动，已切换到网盘播放源")
  }

  private fun loadSourceAt(index: Int, startPosMs: Long, playWhenReady: Boolean = true) {
    val player = exoPlayer ?: return
    val src = sources.getOrNull(index) ?: return
    errorPanel?.visibility = View.GONE
    showLoading(true, "正在缓冲 ${src.label}${if (src.subLabel.isNotEmpty()) " · ${src.subLabel}" else ""}")

    val itemBuilder = MediaItem.Builder().setUri(Uri.parse(src.url))
    if (src.isHls || src.containerExt == "m3u8" || src.url.lowercase().contains(".m3u8")) {
      itemBuilder.setMimeType(MimeTypes.APPLICATION_M3U8)
    }

    player.setMediaItem(itemBuilder.build())
    if (startPosMs > 1000L) {
      player.seekTo(startPosMs)
    }
    player.playbackParameters = PlaybackParameters(playbackSpeed)
    player.prepare()
    player.playWhenReady = playWhenReady
    refreshHeaderAndBottomMeta()
  }

  // ==================== UI 树构建（影院级视觉架构） ====================

  private fun buildUiTree(ctx: Context): FrameLayout {
    val root = FrameLayout(ctx).apply {
      setBackgroundColor(Color.BLACK)
      layoutParams = ViewGroup.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }

    // 1. 视频渲染容器（默认 OpenGL ES 实时画质增强 + 8 大滤镜硬件零拷贝画布）
    val host = FrameLayout(ctx).apply {
      setBackgroundColor(Color.BLACK)
      layoutParams = FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }
    val glView = CinemaVideoSurfaceView(
      context = ctx,
      onDecoderSurfaceReady = { surface ->
        if (!usingFallbackSurface) {
          exoPlayer?.setVideoSurface(surface)
        }
      },
      onDecoderSurfaceDestroyed = {
        if (!usingFallbackSurface) {
          exoPlayer?.clearVideoSurface()
        }
      },
      onFallbackRequired = {
        activateFallbackSurfaceView()
      }
    ).apply {
      layoutParams = FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }
    glVideoView = glView
    host.addView(glView)
    videoHostFrame = host
    root.addView(host)

    // 2. 全屏手势捕获层
    val gestureLayer = View(ctx).apply {
      layoutParams = FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }
    attachPlayerGestures(gestureLayer)
    root.addView(gestureLayer)

    val captions = TextView(ctx).apply {
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
      setBackgroundColor(Color.parseColor("#C9000000"))
      setPadding(dp(8f), dp(4f), dp(8f), dp(4f))
      gravity = Gravity.CENTER
      visibility = View.GONE
    }
    captionText = captions
    root.addView(captions, FrameLayout.LayoutParams(
      ViewGroup.LayoutParams.WRAP_CONTENT,
      ViewGroup.LayoutParams.WRAP_CONTENT,
      Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL
    ).apply {
      marginStart = dp(16f)
      marginEnd = dp(16f)
      bottomMargin = dp(if (controlsVisible) 112f else 8f)
    })

    // 3. 顶底控制栏覆盖层
    val overlay = FrameLayout(ctx).apply {
      layoutParams = FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    }
    controlsOverlay = overlay

    val top = buildTopBar(ctx)
    topBar = top
    overlay.addView(
      top,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.TOP
      )
    )

    val bottom = buildBottomBar(ctx)
    bottomBar = bottom
    bottom.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> updateCaptionBottomMargin() }
    overlay.addView(
      bottom,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.BOTTOM
      )
    )
    root.addView(overlay)

    // 4. 左侧防误触锁屏按钮（独立于 controlsOverlay，锁屏状态下仍可单独闪现解锁）
    val lockWrap = FrameLayout(ctx).apply {
      background = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(Color.parseColor("#730E0F12"))
        setStroke(1, Color.parseColor("#2BFFFFFF"))
      }
      setOnClickListener {
        performHaptic(this)
        isLocked = !isLocked
        lockIconView?.setIcon(if (isLocked) CinemaIcon.LOCK else CinemaIcon.UNLOCK)
        lockIconView?.setIconColor(if (isLocked) overlayAccent else Color.WHITE)
        if (isLocked) {
          closeDrawer()
          setControlsVisible(false, animated = true)
          showSimpleHud("屏幕已锁定 · 轻触左侧小锁解锁")
          scheduleHideLockOnly()
        } else {
          mainHandler.removeCallbacks(hideLockOnlyRunnable)
          setControlsVisible(true, animated = true)
          showSimpleHud("已解锁触控")
          scheduleAutoHide()
        }
      }
      applyTapSpring(this)
    }
    val lIcon = CinemaVectorIconView(ctx, CinemaIcon.UNLOCK, Color.WHITE)
    lockIconView = lIcon
    lockWrap.addView(lIcon, FrameLayout.LayoutParams(dp(19f), dp(19f), Gravity.CENTER))
    lockBtnBox = lockWrap
    root.addView(
      lockWrap,
      FrameLayout.LayoutParams(dp(40f), dp(40f), Gravity.START or Gravity.CENTER_VERTICAL).apply {
        marginStart = dp(18f)
      }
    )

    // 安全区 Insets 适配（全面屏挖孔 / 手势栏）
    ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
      val cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
      top.setPadding(
        dp(16f) + cutout.left,
        dp(12f) + cutout.top,
        dp(16f) + cutout.right,
        dp(28f)
      )
      bottom.setPadding(
        dp(18f) + cutout.left,
        dp(26f),
        dp(18f) + cutout.right,
        dp(12f) + cutout.bottom
      )
      (lockWrap.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
        lp.marginStart = dp(18f) + cutout.left
        lockWrap.layoutParams = lp
      }
      drawerContainer?.setPadding(
        dp(18f),
        dp(14f) + cutout.top,
        dp(16f) + cutout.right,
        dp(14f) + cutout.bottom
      )
      insets
    }

    // 5. 长按 2.0x 倍速快进顶部精致流光胶囊
    val boost = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      setPadding(dp(14f), dp(7f), dp(16f), dp(7f))
      background = makeDarkRoundedDrawable(
        Color.parseColor("#D6121317"),
        Color.parseColor("#4DFFFFFF"),
        dp(20f).toFloat(),
        dp(1f).coerceAtLeast(1)
      )
      visibility = View.GONE
    }
    boost.addView(
      CinemaVectorIconView(ctx, CinemaIcon.FAST_FORWARD, overlayAccent),
      LinearLayout.LayoutParams(dp(15f), dp(15f)).apply { marginEnd = dp(6f) }
    )
    boost.addView(
      TextView(ctx).apply {
        text = "2.0x 倍速快进中"
        setTextColor(Color.WHITE)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
      }
    )
    boostBadge = boost
    root.addView(
      boost,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.WRAP_CONTENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.TOP or Gravity.CENTER_HORIZONTAL
      ).apply { topMargin = dp(24f) }
    )

    // 6. 中央精致手势 HUD（亮度 / 音量 / 进度预览 / 提示胶囊）
    val hud = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      gravity = Gravity.CENTER_HORIZONTAL
      setPadding(dp(18f), dp(12f), dp(18f), dp(12f))
      background = makeDarkRoundedDrawable(
        Color.parseColor("#D9121317"),
        Color.parseColor("#29FFFFFF"),
        dp(16f).toFloat(),
        1
      )
      visibility = View.GONE
    }
    val hudRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
    }
    val hIcon = CinemaVectorIconView(ctx, CinemaIcon.VOLUME, Color.WHITE).apply {
      visibility = View.GONE
    }
    hudIconView = hIcon
    hudRow.addView(hIcon, LinearLayout.LayoutParams(dp(18f), dp(18f)).apply { marginEnd = dp(8f) })

    val hMain = TextView(ctx).apply {
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
      typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
      gravity = Gravity.CENTER
    }
    hudMainText = hMain
    hudRow.addView(hMain)
    hud.addView(hudRow)

    val hSub = TextView(ctx).apply {
      setTextColor(overlayAccent)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
      typeface = Typeface.MONOSPACE
      visibility = View.GONE
      setPadding(0, dp(3f), 0, 0)
    }
    hudSubText = hSub
    hud.addView(hSub)

    val barTrack = FrameLayout(ctx).apply {
      background = makeDarkRoundedDrawable(Color.parseColor("#33FFFFFF"), Color.TRANSPARENT, dp(3f).toFloat(), 0)
      visibility = View.GONE
      layoutParams = LinearLayout.LayoutParams(dp(116f), dp(4f)).apply { topMargin = dp(8f) }
    }
    val barFill = View(ctx).apply {
      background = makeDarkRoundedDrawable(overlayAccent, Color.TRANSPARENT, dp(3f).toFloat(), 0)
      layoutParams = FrameLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT)
    }
    hudBarFill = barFill
    barTrack.addView(barFill)
    hudBarTrack = barTrack
    hud.addView(barTrack)

    hudContainer = hud
    root.addView(
      hud,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.WRAP_CONTENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.CENTER
      )
    )

    // 7. 中央双击播停/快进快退瞬态反馈圆徽
    val cFeedback = FrameLayout(ctx).apply {
      background = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(Color.parseColor("#9E101114"))
        setStroke(1, Color.parseColor("#2BFFFFFF"))
      }
      visibility = View.GONE
    }
    val cIcon = CinemaVectorIconView(ctx, CinemaIcon.PLAY, Color.WHITE)
    centerFeedbackIcon = cIcon
    cFeedback.addView(cIcon, FrameLayout.LayoutParams(dp(26f), dp(26f), Gravity.CENTER))
    centerFeedbackBox = cFeedback
    root.addView(
      cFeedback,
      FrameLayout.LayoutParams(dp(60f), dp(60f), Gravity.CENTER)
    )

    // 8. 缓冲加载胶囊（精细纯白 ProgressBar）
    val spinnerBox = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      setPadding(dp(16f), dp(9f), dp(18f), dp(9f))
      background = makeDarkRoundedDrawable(
        Color.parseColor("#CC111216"),
        Color.parseColor("#24FFFFFF"),
        dp(22f).toFloat(),
        1
      )
      visibility = View.GONE
    }
    val pb = ProgressBar(ctx).apply {
      isIndeterminate = true
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.LOLLIPOP) {
        indeterminateTintList = android.content.res.ColorStateList.valueOf(overlayAccent)
      }
      layoutParams = LinearLayout.LayoutParams(dp(18f), dp(18f)).apply { marginEnd = dp(10f) }
    }
    val lbl = TextView(ctx).apply {
      text = "正在缓冲高清流..."
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
    }
    loadingLabel = lbl
    spinnerBox.addView(pb)
    spinnerBox.addView(lbl)
    loadingSpinner = spinnerBox
    root.addView(
      spinnerBox,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.WRAP_CONTENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.CENTER
      )
    )

    // 9. 错误重试与外部兜底卡片
    val errBox = buildErrorPanel(ctx)
    errorPanel = errBox
    root.addView(
      errBox,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.WRAP_CONTENT,
        ViewGroup.LayoutParams.WRAP_CONTENT,
        Gravity.CENTER
      )
    )

    // 10. 右侧高定三合一连续滚动抽屉（「画质 | 音效 | 滤镜」 + 「倍速」）
    val scrim = View(ctx).apply {
      setBackgroundColor(Color.parseColor("#54000000"))
      visibility = View.GONE
      alpha = 0f
      setOnClickListener { closeDrawer() }
    }
    drawerScrim = scrim
    root.addView(
      scrim,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT
      )
    )

    val drawer = buildRightDrawer(ctx)
    drawerContainer = drawer
    val drawerWidth = min(dp(380f), activity.resources.displayMetrics.widthPixels - dp(20f))
    root.addView(
      drawer,
      FrameLayout.LayoutParams(
        drawerWidth,
        ViewGroup.LayoutParams.MATCH_PARENT,
        Gravity.END
      ).apply { setMargins(dp(8f), dp(8f), dp(8f), dp(8f)) }
    )

    return root
  }

  private fun buildTopBar(ctx: Context): LinearLayout {
    val bar = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      background = GradientDrawable(
        GradientDrawable.Orientation.TOP_BOTTOM,
        intArrayOf(Color.parseColor("#BA000000"), Color.parseColor("#4D000000"), Color.TRANSPARENT)
      )
      setPadding(dp(16f), dp(12f), dp(16f), dp(28f))
    }

    val backWrap = makeIconButton(ctx, CinemaIcon.BACK, 38f, 22f, Color.WHITE) {
      dismissWithSnapshot(notifyJs = true)
    }
    bar.addView(backWrap, LinearLayout.LayoutParams(dp(38f), dp(38f)).apply { marginEnd = dp(6f) })

    val titleCol = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }
    val titleRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
    }
    val vBadge = TextView(ctx).apply {
      text = "View"
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
      typeface = Typeface.DEFAULT_BOLD
      setPadding(dp(7f), dp(2f), dp(7f), dp(2f))
      background = makeDarkRoundedDrawable(
        blend(accent(), Color.BLACK, 0.25f),
        Color.parseColor("#66FFFFFF"),
        dp(99f).toFloat(),
        1
      )
      visibility = View.GONE
    }
    viewBadgeText = vBadge
    titleRow.addView(
      vBadge,
      LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
        marginEnd = dp(6f)
      }
    )
    val tvTitle = TextView(ctx).apply {
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
      typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
      maxLines = 1
      ellipsize = TextUtils.TruncateAt.END
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }
    titleText = tvTitle
    titleRow.addView(tvTitle)

    val tvSub = TextView(ctx).apply {
      setTextColor(Color.parseColor("#A6FFFFFF"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
      maxLines = 1
      ellipsize = TextUtils.TruncateAt.END
      setPadding(0, dp(1.5f), 0, 0)
    }
    subtitleText = tvSub
    titleCol.addView(titleRow)
    titleCol.addView(tvSub)
    bar.addView(titleCol)

    val captions = makeBottomTextAction(ctx, "字幕") {
      captionButton?.let { anchor ->
        val modes = captionLabels.keys.toList()
        android.widget.PopupMenu(ctx, anchor).apply {
          modes.forEachIndexed { index, mode ->
            menu.add(0, index, index, captionLabels.getValue(mode)).isChecked = mode == subtitleMode
          }
          menu.setGroupCheckable(0, true, true)
          setOnMenuItemClickListener { item ->
            subtitleMode = modes[item.itemId]
            refreshCaptionButton()
            if (!captionsEnabled) captionText?.visibility = View.GONE
            dispatchSubtitlePosition(exoPlayer?.currentPosition?.coerceAtLeast(0L) ?: 0L, captionsEnabled)
            true
          }
          show()
        }
      }
      scheduleAutoHide()
    }
    captionButton = captions
    refreshCaptionButton()
    bar.addView(captions)

    // 右上角极简高定功能图标：音轨(多轨出现) · 画面比例 · 外部播放
    val trkBtn = makeIconButton(ctx, CinemaIcon.AUDIO_TRACK, 34f, 19f, Color.WHITE) {
      openAvfDrawerAtTab(1)
    }.apply { visibility = View.GONE }
    trackTopBtn = trkBtn
    bar.addView(trkBtn, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(6f) })

    val fBtn = makeIconButton(ctx, CinemaIcon.FIT, 34f, 19f, Color.WHITE) {
      fitModeIndex = (fitModeIndex + 1) % FIT_RESIZE_MODES.size
      applyAllActiveMediaEffects()
      persistAndSyncPrefsToWeb()
      showSimpleHud("画面比例：${FIT_LABELS[fitModeIndex]}")
      scheduleAutoHide()
    }
    fitTopBtn = fBtn
    bar.addView(fBtn, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(6f) })

    val extBtn = makeIconButton(ctx, CinemaIcon.EXTERNAL, 34f, 18f, Color.WHITE) {
      val target = sources.getOrNull(activeSourceIndex)?.url ?: sources.firstOrNull()?.url ?: ""
      if (target.isNotEmpty()) {
        exoPlayer?.pause()
        onOpenExternalFallback(target, title)
      }
    }
    bar.addView(extBtn, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(6f) })

    return bar
  }

  private fun buildBottomBar(ctx: Context): LinearLayout {
    val bar = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      background = GradientDrawable(
        GradientDrawable.Orientation.BOTTOM_TOP,
        intArrayOf(Color.parseColor("#D4000000"), Color.parseColor("#5C000000"), Color.TRANSPARENT)
      )
      setPadding(dp(18f), dp(26f), dp(18f), dp(12f))
    }

    // 第一行：精致时间 + 自绘高定纤细流光进度条
    val progressRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
    }
    val tvCur = TextView(ctx).apply {
      text = "00:00"
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
      typeface = Typeface.MONOSPACE
      minWidth = dp(42f)
    }
    currentTimeText = tvCur

    val sb = CinemaSeekBar(ctx, overlayAccent).apply {
      layoutParams = LinearLayout.LayoutParams(0, dp(34f), 1f).apply {
        marginStart = dp(6f)
        marginEnd = dp(6f)
      }
      listener = object : CinemaSeekBar.OnSeekListener {
        override fun onSeekStart() {
          userSeeking = true
          mainHandler.removeCallbacks(hideControlsRunnable)
        }
        override fun onSeekChanged(progress: Float, fromUser: Boolean) {
          if (!fromUser) return
          val durMs = seekableDurationMs()
          if (durMs > 0L) {
            val targetSec = (durMs * progress) / 1000.0
            currentTimeText?.text = formatClock(targetSec)
            showSeekHud(targetSec, durMs / 1000.0, null)
          }
        }
        override fun onSeekStop(progress: Float) {
          userSeeking = false
          val durMs = seekableDurationMs()
          if (durMs > 0L) {
            val targetMs = (durMs * progress).toLong()
            exoPlayer?.seekTo(targetMs)
            lastReportedSec = targetMs / 1000.0
          }
          hideHudSoon(420L)
          scheduleAutoHide()
        }
      }
    }
    seekBar = sb

    val tvDur = TextView(ctx).apply {
      text = "--:--"
      setTextColor(Color.parseColor("#B8FFFFFF"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
      typeface = Typeface.MONOSPACE
      gravity = Gravity.END
      minWidth = dp(42f)
    }
    durationTimeText = tvDur

    progressRow.addView(tvCur)
    progressRow.addView(sb)
    progressRow.addView(tvDur)
    bar.addView(progressRow)

    // 第二行：极简影院工具行（左播控 + 右 画质 / 音效 / 滤镜 / 倍速 / 旋转）
    val actionRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      layoutParams = LinearLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        dp(38f)
      ).apply { topMargin = dp(2f) }
    }

    val pIcon = CinemaVectorIconView(ctx, CinemaIcon.PAUSE, Color.WHITE)
    playPauseIcon = pIcon
    val playBtnWrap = FrameLayout(ctx).apply {
      background = makeDarkRoundedDrawable(Color.parseColor("#42FFFFFF"), Color.parseColor("#4DFFFFFF"), dp(19f).toFloat(), 1)
      addView(pIcon, FrameLayout.LayoutParams(dp(22f), dp(22f), Gravity.CENTER))
      setOnClickListener {
        performHaptic(this)
        togglePlayPause()
      }
      applyTapSpring(this)
    }
    actionRow.addView(playBtnWrap, LinearLayout.LayoutParams(dp(38f), dp(38f)))

    val prevW = makeIconButton(ctx, CinemaIcon.PREV, 34f, 18f, Color.WHITE) {
      if (hasPrev) emitEvent("prev", null)
    }
    prevBtnWrap = prevW
    actionRow.addView(prevW, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(2f) })

    val nextW = makeIconButton(ctx, CinemaIcon.NEXT, 34f, 18f, Color.WHITE) {
      if (hasNext) emitEvent("next", null)
    }
    nextBtnWrap = nextW
    actionRow.addView(nextW, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(2f) })

    val actions = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL or Gravity.END
    }
    val scrollActions = android.widget.HorizontalScrollView(ctx).apply {
      isHorizontalScrollBarEnabled = false
      isFillViewport = true
      addView(actions, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT))
    }
    actionRow.addView(scrollActions, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f))

    // Keep action labels stable when the active track or effect changes.
    val btnEpisodes = makeBottomTextAction(ctx, "选集") { openEpisodesDrawer() }.apply {
      visibility = View.GONE
    }
    episodesActionBtn = btnEpisodes
    actions.addView(btnEpisodes)

    val btnQuality = makeBottomTextAction(ctx, "画质") { openAvfDrawerAtTab(0) }
    qualityActionBtn = btnQuality
    actions.addView(btnQuality)

    val btnAudio = makeBottomTextAction(ctx, "音效") { openAvfDrawerAtTab(1) }
    audioActionBtn = btnAudio
    actions.addView(btnAudio)

    val btnFilter = makeBottomTextAction(ctx, "滤镜") { openAvfDrawerAtTab(2) }
    filterActionBtn = btnFilter
    actions.addView(btnFilter)

    val btnSpeed = makeBottomTextAction(ctx, "倍速") { openSpeedDrawer() }
    speedActionBtn = btnSpeed
    actions.addView(btnSpeed)

    val rotBtn = makeIconButton(ctx, CinemaIcon.ROTATE, 34f, 18f, Color.WHITE) {
      setOrientationLandscape(!isLandscape, byUser = true)
      scheduleAutoHide()
    }
    actionRow.addView(rotBtn, LinearLayout.LayoutParams(dp(34f), dp(34f)).apply { marginStart = dp(4f) })

    bar.addView(actionRow)
    return bar
  }

  private fun buildErrorPanel(ctx: Context): LinearLayout {
    val box = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      gravity = Gravity.CENTER_HORIZONTAL
      setPadding(dp(24f), dp(20f), dp(24f), dp(20f))
      background = makeDarkRoundedDrawable(
        Color.parseColor("#F016171B"),
        Color.parseColor("#2BFFFFFF"),
        dp(20f).toFloat(),
        1
      )
      visibility = View.GONE
    }
    val heading = TextView(ctx).apply {
      text = "视频流暂时无法连接"
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
      typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
    }
    val detail = TextView(ctx).apply {
      setTextColor(Color.parseColor("#B3FFFFFF"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
      gravity = Gravity.CENTER
      setPadding(0, dp(6f), 0, dp(16f))
    }
    errorDetailText = detail

    val btnRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER
    }
    val retry = TextView(ctx).apply {
      text = "重试连接"
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
      typeface = Typeface.DEFAULT_BOLD
      gravity = Gravity.CENTER
      setPadding(dp(16f), dp(8f), dp(16f), dp(8f))
      background = makeDarkRoundedDrawable(Color.parseColor("#2EFFFFFF"), Color.parseColor("#33FFFFFF"), dp(18f).toFloat(), 1)
      setOnClickListener {
        failedSourceIndices.clear()
        errorPanel?.visibility = View.GONE
        loadSourceAt(activeSourceIndex, (lastReportedSec * 1000.0).toLong())
      }
      applyTapSpring(this)
    }
    val ext = TextView(ctx).apply {
      text = "外部播放器"
      setTextColor(Color.parseColor("#111216"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
      typeface = Typeface.DEFAULT_BOLD
      gravity = Gravity.CENTER
      setPadding(dp(16f), dp(8f), dp(16f), dp(8f))
      background = makeDarkRoundedDrawable(overlayAccent, Color.TRANSPARENT, dp(18f).toFloat(), 0)
      setOnClickListener {
        val target = sources.getOrNull(activeSourceIndex)?.url ?: ""
        if (target.isNotEmpty()) onOpenExternalFallback(target, title)
      }
      applyTapSpring(this)
    }
    btnRow.addView(retry, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginEnd = dp(10f) })
    btnRow.addView(ext)

    box.addView(heading)
    box.addView(detail)
    box.addView(btnRow)
    return box
  }

  // ==================== 右侧高定三合一抽屉（画质 | 音效 | 滤镜 锚点联动） ====================

  private fun buildRightDrawer(ctx: Context): LinearLayout {
    val container = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      background = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        setColor(panel)
        cornerRadius = dp(24f).toFloat()
        setStroke(1, hairline)
      }
      setPadding(dp(18f), dp(14f), dp(16f), dp(14f))
      visibility = View.GONE
      isClickable = true
      isFocusable = true
    }

    // 1. 三合一顶部标签头（画质 | 音效 | 滤镜 + 按住对比原画 + 关闭）
    val tabHeaderWrap = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
    }
    val tabTopRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
    }

    val tabNames = arrayOf("画质", "音效", "滤镜")
    val tabsRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }
    tabNames.forEachIndexed { idx, label ->
      val tv = TextView(ctx).apply {
        text = label
        setTextColor(if (idx == 0) ink else muted)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 15.5f)
        typeface = if (idx == 0) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
        setPadding(0, dp(7f), dp(14f), dp(7f))
        setOnClickListener {
          performHaptic(this)
          scrollToAvfSection(idx, smooth = true)
        }
      }
      tabButtons[idx] = tv
      tabsRow.addView(tv)
    }
    tabTopRow.addView(tabsRow)

    // 按住预览未处理画面
    val cmpBtn = TextView(ctx).apply {
      text = "对比"
      setTextColor(ink)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
      setPadding(dp(9f), dp(4f), dp(9f), dp(4f))
      background = makeDarkRoundedDrawable(cardFill, hairline, dp(12f).toFloat(), 1)
      setOnTouchListener { v, ev ->
        when (ev.actionMasked) {
          MotionEvent.ACTION_DOWN -> {
            performHaptic(v)
            glVideoView?.setCompareOriginal(true)
            v.alpha = 0.7f
            showPersistentTextHud("原画对比中 · 松手恢复画质增强与滤镜")
            true
          }
          MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
            glVideoView?.setCompareOriginal(false)
            v.alpha = 1f
            hideHudSoon(220L)
            true
          }
          else -> false
        }
      }
    }
    compareOriginalBtn = cmpBtn
    tabTopRow.addView(cmpBtn, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
      marginEnd = dp(8f)
    })

    val closeBtn = makeIconButton(ctx, CinemaIcon.CLOSE, 28f, 15f, muted) {
      closeDrawer()
    }
    tabTopRow.addView(closeBtn, LinearLayout.LayoutParams(dp(28f), dp(28f)))
    tabHeaderWrap.addView(tabTopRow)

    // 选中标签指示条
    val indicatorTrack = FrameLayout(ctx).apply {
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(3f))
    }
    val ind = View(ctx).apply {
      background = makeDarkRoundedDrawable(selectedInk, Color.TRANSPARENT, dp(2f).toFloat(), 0)
      layoutParams = FrameLayout.LayoutParams(dp(18f), dp(2.5f))
    }
    tabIndicator = ind
    indicatorTrack.addView(ind)
    tabHeaderWrap.addView(indicatorTrack)

    avfTabHeader = tabHeaderWrap
    container.addView(tabHeaderWrap)

    // 2. 倍速专用简洁头（切换到倍速模式时显示）
    val spdHdr = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      visibility = View.GONE
      setPadding(0, dp(2f), 0, dp(10f))
    }
    val simpleTitle = TextView(ctx).apply {
      text = "播放倍速"
      setTextColor(ink)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 15.5f)
      typeface = Typeface.DEFAULT_BOLD
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }
    drawerSimpleTitle = simpleTitle
    spdHdr.addView(simpleTitle)
    spdHdr.addView(
      makeIconButton(ctx, CinemaIcon.CLOSE, 28f, 15f, muted) { closeDrawer() },
      LinearLayout.LayoutParams(dp(28f), dp(28f))
    )
    speedHeader = spdHdr
    container.addView(spdHdr)

    // 3. 连续滚动主体（带顶部锚点联动）
    val scroll = ScrollView(ctx).apply {
      isVerticalScrollBarEnabled = false
      overScrollMode = View.OVER_SCROLL_NEVER
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f).apply {
        topMargin = dp(10f)
      }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
        setOnScrollChangeListener { _, _, scrollY, _, _ ->
          if (drawerMode == 1 && !isProgrammaticScroll) {
            syncActiveTabFromScrollY(scrollY)
          }
        }
      }
    }
    val host = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, 0, 0, dp(28f))
    }
    drawerContentHost = host
    scroll.addView(host)
    drawerScrollView = scroll
    container.addView(scroll)

    return container
  }

  private fun openAvfDrawerAtTab(tabIdx: Int) {
    val host = drawerContentHost ?: return
    val ctx = host.context
    avfTabHeader?.visibility = View.VISIBLE
    speedHeader?.visibility = View.GONE
    compareOriginalBtn?.visibility = if (!usingFallbackSurface) View.VISIBLE else View.GONE

    rebuildAvfSections(ctx, host)
    drawerMode = 1
    showDrawerAnimated()

    // 布局测量完后定位到指定 Tab 分区
    host.post {
      scrollToAvfSection(tabIdx, smooth = false)
      updateTabVisualState(tabIdx, animateIndicator = false)
    }
  }

  private fun rebuildAvfSections(ctx: Context, host: LinearLayout) {
    host.removeAllViews()

    val qSec = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    sectionQuality = qSec
    qSec.addView(buildSectionTitleRow(ctx, if (viewMode) "View 观影调校" else "网盘画质", if (usingFallbackSurface) "基础渲染" else "长按对比查看原片"))
    if (!usingFallbackSurface) {
      val modes = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL }
      if (viewMode) {
        val viewPresets = listOf(
          Triple("原片", 0, 0),
          Triple("动漫", 40, 45),
          Triple("电影", 35, 15),
          Triple("清晰", 65, 20)
        )
        for ((label, strength, targetDeband) in viewPresets) {
          val wantFilter = if (label == "电影") "cinema" else "original"
          val selected = if (strength == 0) {
            !enhanceEnabled && deband == 0 && filterId == "original"
          } else {
            enhanceEnabled && enhanceStrength == strength && deband == targetDeband && filterId == wantFilter
          }
          val option = TextView(ctx).apply {
            text = label
            gravity = Gravity.CENTER
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
            setTextColor(if (selected) cardFill else ink)
            background = makeDarkRoundedDrawable(if (selected) selectedInk else cardFill, hairline, dp(18f).toFloat(), 1)
            setOnClickListener {
              enhanceEnabled = strength > 0
              enhanceStrength = strength
              deband = targetDeband
              filterId = wantFilter
              applyAllActiveMediaEffects()
              refreshHeaderAndBottomMeta()
              persistAndSyncPrefsToWeb()
              rebuildAvfSections(ctx, host)
            }
          }
          modes.addView(option, LinearLayout.LayoutParams(0, dp(36f), 1f).apply { marginEnd = dp(4f) })
        }
      } else {
        for ((label, strength) in listOf("原片" to 0, "自然" to 32, "清晰" to 60, "细节" to 82)) {
          val selected = if (strength == 0) !enhanceEnabled && deband == 0 && filterId == "original" else enhanceEnabled && enhanceStrength == strength
          val option = TextView(ctx).apply {
            text = label
            gravity = Gravity.CENTER
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
            setTextColor(if (selected) cardFill else ink)
            background = makeDarkRoundedDrawable(if (selected) selectedInk else cardFill, hairline, dp(18f).toFloat(), 1)
            setOnClickListener {
              enhanceEnabled = strength > 0
              enhanceStrength = strength
              if (strength == 0) {
                deband = 0
                filterId = "original"
              }
              applyAllActiveMediaEffects()
              refreshHeaderAndBottomMeta()
              persistAndSyncPrefsToWeb()
              rebuildAvfSections(ctx, host)
            }
          }
          modes.addView(option, LinearLayout.LayoutParams(0, dp(36f), 1f).apply { marginEnd = dp(4f) })
        }
      }
      qSec.addView(modes, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { bottomMargin = dp(10f) })
    }


    if (enhanceEnabled && !usingFallbackSurface) {
      qSec.addView(buildSliderRowCard(
        ctx = ctx,
        label = "锐化强度",
        valueText = "${enhanceStrength}%",
        initialRatio = enhanceStrength / 100f
      ) { ratio, finished ->
        enhanceStrength = (ratio * 100f).roundToInt().coerceIn(0, 100)
        glVideoView?.setVisualEffect(enhanceEnabled, enhanceStrength, filterId, filterIntensity)
        if (finished) {
          persistAndSyncPrefsToWeb()
          rebuildAvfSections(ctx, host)
        }
        "${enhanceStrength}%"
      })
    }

    if (viewMode && !usingFallbackSurface) {
      qSec.addView(buildSliderRowCard(ctx, "去色带", "$deband%", deband / 100f) { ratio, finished ->
        deband = (ratio * 100).roundToInt().coerceIn(0, 100)
        glVideoView?.setDeband(deband)
        if (finished) {
          persistAndSyncPrefsToWeb()
          refreshHeaderAndBottomMeta()
        }
        "$deband%"
      })
    }
    if (viewMode) {
      // View 专属连播与片头跳过控制
      val viewPlayRow = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(dp(12f), dp(10f), dp(12f), dp(10f))
        background = makeDarkRoundedDrawable(cardFill, hairline, dp(16f).toFloat(), 1)
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply {
          topMargin = dp(8f)
          bottomMargin = dp(8f)
        }
      }
      viewPlayRow.addView(
        TextView(ctx).apply {
          text = "播完自动下一集"
          setTextColor(ink)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
          layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
      )
      viewPlayRow.addView(
        TextView(ctx).apply {
          text = if (autoNext) "已开启" else "已关闭"
          setTextColor(if (autoNext) cardFill else muted)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
          setPadding(dp(10f), dp(4f), dp(10f), dp(4f))
          background = makeDarkRoundedDrawable(if (autoNext) selectedInk else panel, hairline, dp(99f).toFloat(), 1)
          setOnClickListener {
            autoNext = !autoNext
            persistAndSyncPrefsToWeb()
            showSimpleHud(if (autoNext) "已开启自动连播下一集" else "已关闭自动连播")
            rebuildAvfSections(ctx, host)
          }
        }
      )
      qSec.addView(viewPlayRow)

      val introRow = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(10f) }
      }
      for ((label, sec) in listOf("片头关" to 0, "30s" to 30, "60s" to 60, "90s" to 90, "120s" to 120)) {
        val active = skipIntroSec == sec
        val chip = TextView(ctx).apply {
          text = label
          gravity = Gravity.CENTER
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
          setTextColor(if (active) cardFill else ink)
          background = makeDarkRoundedDrawable(if (active) selectedInk else cardFill, hairline, dp(14f).toFloat(), 1)
          setOnClickListener {
            skipIntroSec = sec
            persistAndSyncPrefsToWeb()
            showSimpleHud(if (sec > 0) "View 片头跳过已设为 ${sec}s" else "已关闭片头跳过")
            rebuildAvfSections(ctx, host)
          }
        }
        introRow.addView(chip, LinearLayout.LayoutParams(0, dp(32f), 1f).apply { marginEnd = dp(4f) })
      }
      qSec.addView(introRow)
    }
    val visibleIndices = collectDisplaySourceIndices()
    qSec.addView(buildQualityGrid(ctx, visibleIndices))
    host.addView(qSec)

    // 音效、响度和多音轨
    val aSec = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, dp(22f), 0, 0)
    }
    sectionAudio = aSec

    val curPreset = CinemaAudioDspProcessor.findPreset(soundEffectId)
    aSec.addView(buildSectionTitleRow(ctx, "音效", curPreset.desc))
    aSec.addView(buildSoundEffectGrid(ctx))

    // 音量响度增强滑块（100% ~ 200%）
    aSec.addView(
      buildSliderRowCard(
        ctx = ctx,
        label = "响度增益 (防破音)",
        valueText = "${(volumeBoost * 100f).roundToInt()}%",
        initialRatio = (volumeBoost - 1.0f).coerceIn(0f, 1f)
      ) { ratio, finished ->
        val next = (1.0f + ratio).coerceIn(1.0f, 2.0f)
        volumeBoost = (next * 20f).roundToInt() / 20f
        audioDspProcessor.setEffectAndBoost(soundEffectId, volumeBoost)
        refreshHeaderAndBottomMeta()
        if (finished) persistAndSyncPrefsToWeb()
        "${(volumeBoost * 100f).roundToInt()}%"
      }.apply {
        (layoutParams as? LinearLayout.LayoutParams)?.topMargin = dp(8f)
      }
    )

    // 多语言音轨（如果流包含 >1 条音轨）
    val tracks = collectAudioTracks()
    if (tracks.size > 1) {
      aSec.addView(buildAudioTracksBlock(ctx, tracks))
    }
    host.addView(aSec)

    // ===== 分区 3：滤镜（复刻夸克图 5：2 列 8 大阿尔卑斯风景缩略图卡片 + 滤镜强度调节） =====
    val fSec = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, dp(22f), 0, 0)
    }
    sectionFilter = fSec

    val curFilter = FILTER_LIST.firstOrNull { it.id == filterId } ?: FILTER_LIST.first()
    fSec.addView(buildSectionTitleRow(ctx, "滤镜", curFilter.desc))
    fSec.addView(buildFilterPreviewGrid(ctx))

    if (filterId != "original" && !usingFallbackSurface) {
      fSec.addView(
        buildSliderRowCard(
          ctx = ctx,
          label = "滤镜强度",
          valueText = "${filterIntensity}%",
          initialRatio = filterIntensity / 100f
        ) { ratio, finished ->
          filterIntensity = (ratio * 100f).roundToInt().coerceIn(0, 100)
          glVideoView?.setVisualEffect(enhanceEnabled, enhanceStrength, filterId, filterIntensity)
          if (finished) persistAndSyncPrefsToWeb()
          "${filterIntensity}%"
        }.apply {
          (layoutParams as? LinearLayout.LayoutParams)?.topMargin = dp(8f)
        }
      )
    }

    host.addView(fSec)
  }

  private fun collectDisplaySourceIndices(): List<Int> {
    if (sources.size <= 1) return sources.indices.toList()
    val hasRaw = sources.any { it.isRawSource }
    val out = ArrayList<Int>()
    sources.forEachIndexed { idx, s ->
      // 已有 svip_raw 时隐藏纯内部兜底 openlist_raw，保持清晰度宫格整洁
      if (hasRaw && s.id == "openlist_raw" && !s.isRawSource && idx != activeSourceIndex) {
        return@forEachIndexed
      }
      out.add(idx)
    }
    return if (out.isNotEmpty()) out else sources.indices.toList()
  }

  private fun buildQualityGrid(ctx: Context, indices: List<Int>): LinearLayout {
    val grid = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    val cols = 3
    var i = 0
    while (i < indices.size) {
      val row = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(8f) }
      }
      for (c in 0 until cols) {
        val lp = LinearLayout.LayoutParams(0, dp(64f), 1f).apply {
          if (c < cols - 1) marginEnd = dp(8f)
        }
        val pos = i + c
        if (pos < indices.size) {
          val srcIdx = indices[pos]
          val src = sources[srcIdx]
          val active = srcIdx == activeSourceIndex
          val card = FrameLayout(ctx).apply {
            background = CornerSelectCardDrawable(
              fillColor = if (active) selectedFill else cardFill,
              strokeColor = if (active) selectedInk else hairline,
              strokeWidthPx = dp(if (active) 1.15f else 0.7f).toFloat().coerceAtLeast(1f),
              cornerRadiusPx = dp(16f).toFloat(),
              showCheckBadge = active,
              badgeColor = selectedInk,
              checkColor = cardFill
            )
            setOnClickListener {
              performHaptic(this)
              if (srcIdx != activeSourceIndex) {
                val posMs = exoPlayer?.currentPosition?.coerceAtLeast(0L) ?: 0L
                activeSourceIndex = srcIdx
                failedSourceIndices.remove(srcIdx)
                showSimpleHud("正在切换至「${src.label}」")
                loadSourceAt(srcIdx, posMs)
                drawerContentHost?.let { h ->
                  val prevY = drawerScrollView?.scrollY ?: 0
                  rebuildAvfSections(ctx, h)
                  drawerScrollView?.post { drawerScrollView?.scrollTo(0, prevY) }
                }
              }
            }
            applyTapSpring(this)
          }

          // 左上角精致微金小角标（原画 / SVIP / VIP）
          val badgeLabel = when {
            src.isRawSource -> "原画"
            src.badge.isNotEmpty() -> src.badge
            else -> ""
          }
          if (badgeLabel.isNotEmpty()) {
            val tag = TextView(ctx).apply {
              text = badgeLabel
              setTextColor(selectedInk)
              setTextSize(TypedValue.COMPLEX_UNIT_SP, 8.5f)
              typeface = Typeface.DEFAULT_BOLD
              setPadding(dp(5f), dp(1f), dp(5f), dp(1.5f))
              background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadii = floatArrayOf(
                  dp(10f).toFloat(), dp(10f).toFloat(),
                  0f, 0f,
                  dp(6f).toFloat(), dp(6f).toFloat(),
                  0f, 0f
                )
                setColor(selectedFill)
              }
            }
            card.addView(
              tag,
              FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
              )
            )
          }

          val textCol = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(4f), dp(8f), dp(4f), dp(4f))
          }
          val mainTv = TextView(ctx).apply {
            text = if (src.isRawSource) "原画母片" else src.label
            setTextColor(if (active) selectedInk else ink)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            gravity = Gravity.CENTER
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
          }
          val compactSub = formatCompactQualitySub(src)
          val subTv = TextView(ctx).apply {
            text = compactSub
            setTextColor(if (active) selectedInk else muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            gravity = Gravity.CENTER
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            setPadding(0, dp(2f), 0, 0)
          }
          textCol.addView(mainTv)
          if (compactSub.isNotEmpty()) textCol.addView(subTv)
          card.addView(textCol, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
          row.addView(card, lp)
        } else {
          row.addView(View(ctx), lp)
        }
      }
      grid.addView(row)
      i += cols
    }
    return grid
  }

  private fun formatCompactQualitySub(src: SourceItem): String {
    if (src.isRawSource) {
      val ext = src.containerExt.uppercase().takeIf { it.isNotEmpty() } ?: "RAW"
      return if (sizeLabel.isNotEmpty()) "$sizeLabel · $ext" else "$ext 无损"
    }
    if (src.width > 0 && src.height > 0) {
      val shortEdge = min(src.width, src.height)
      return when {
        shortEdge >= 2160 -> "4K"
        shortEdge >= 1440 -> "2K"
        shortEdge >= 1000 -> "1080P"
        shortEdge >= 720 -> "${src.width}×${src.height}"
        else -> "${src.width}×${src.height}"
      }
    }
    return src.subLabel
  }

  private fun buildSoundEffectGrid(ctx: Context): LinearLayout {
    val grid = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    val presets = CinemaAudioDspProcessor.PRESETS
    val cols = 3
    var i = 0
    while (i < presets.size) {
      val row = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(8f) }
      }
      for (c in 0 until cols) {
        val lp = LinearLayout.LayoutParams(0, dp(72f), 1f).apply {
          if (c < cols - 1) marginEnd = dp(8f)
        }
        val pos = i + c
        if (pos < presets.size) {
          val p = presets[pos]
          val active = p.id == soundEffectId
          val card = FrameLayout(ctx).apply {
            background = CornerSelectCardDrawable(
              fillColor = if (active) selectedFill else cardFill,
              strokeColor = if (active) selectedInk else hairline,
              strokeWidthPx = dp(if (active) 1.15f else 0.7f).toFloat().coerceAtLeast(1f),
              cornerRadiusPx = dp(16f).toFloat(),
              showCheckBadge = active,
              badgeColor = selectedInk,
              checkColor = cardFill
            )
            setOnClickListener {
              performHaptic(this)
              soundEffectId = p.id
              audioDspProcessor.setEffectAndBoost(soundEffectId, volumeBoost)
              refreshHeaderAndBottomMeta()
              persistAndSyncPrefsToWeb()
              drawerContentHost?.let { h ->
                val prevY = drawerScrollView?.scrollY ?: 0
                rebuildAvfSections(ctx, h)
                drawerScrollView?.post { drawerScrollView?.scrollTo(0, prevY) }
              }
              showSimpleHud(if (p.id == "standard") "音效：标准原声直通" else "已开启「${p.label}」音效")
            }
            applyTapSpring(this)
          }

          val col = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(4f), dp(10f), dp(4f), dp(6f))
          }
          col.addView(
            CinemaVectorIconView(ctx, mapSoundEffectIcon(p.id), if (active) ink else muted),
            LinearLayout.LayoutParams(dp(22f), dp(22f))
          )
          col.addView(
            TextView(ctx).apply {
              text = p.label
              setTextColor(if (active) selectedInk else muted)
              setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
              typeface = if (active) Typeface.create("sans-serif-medium", Typeface.NORMAL) else Typeface.DEFAULT
              gravity = Gravity.CENTER
              setPadding(0, dp(5f), 0, 0)
            }
          )
          card.addView(col, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
          row.addView(card, lp)
        } else {
          row.addView(View(ctx), lp)
        }
      }
      grid.addView(row)
      i += cols
    }
    return grid
  }

  private fun buildFilterPreviewGrid(ctx: Context): LinearLayout {
    val grid = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    val cols = 2
    var i = 0
    while (i < FILTER_LIST.size) {
      val row = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(9f) }
      }
      for (c in 0 until cols) {
        val lp = LinearLayout.LayoutParams(0, dp(82f), 1f).apply {
          if (c < cols - 1) marginEnd = dp(9f)
        }
        val pos = i + c
        if (pos < FILTER_LIST.size) {
          val f = FILTER_LIST[pos]
          val active = f.id == filterId
          val card = FrameLayout(ctx).apply {
            outlineProvider = object : ViewOutlineProvider() {
              override fun getOutline(view: View, outline: Outline) {
                outline.setRoundRect(0, 0, view.width, view.height, dp(10f).toFloat())
              }
            }
            clipToOutline = true
            setOnClickListener {
              performHaptic(this)
              if (usingFallbackSurface) {
                showSimpleHud("当前设备已回退基础渲染模式")
                return@setOnClickListener
              }
              filterId = f.id
              applyAllActiveMediaEffects()
              refreshHeaderAndBottomMeta()
              persistAndSyncPrefsToWeb()
              drawerContentHost?.let { h ->
                val prevY = drawerScrollView?.scrollY ?: 0
                rebuildAvfSections(ctx, h)
                drawerScrollView?.post { drawerScrollView?.scrollTo(0, prevY) }
              }
              showSimpleHud(if (f.id == "original") "滤镜：原片色彩" else "已应用「${f.label}」影院滤镜")
            }
            applyTapSpring(this)
          }

          // 1. 高清阿尔卑斯木屋滤镜预览图
          val iv = ImageView(ctx).apply {
            scaleType = ImageView.ScaleType.CENTER_CROP
            setImageBitmap(FilterThumbGenerator.getPreviewForFilter(f.id))
            layoutParams = FrameLayout.LayoutParams(
              ViewGroup.LayoutParams.MATCH_PARENT,
              ViewGroup.LayoutParams.MATCH_PARENT
            )
          }
          card.addView(iv)

          // 2. 底部柔暗渐变，确保纯白滤镜名称清晰锐利
          val grad = View(ctx).apply {
            background = GradientDrawable(
              GradientDrawable.Orientation.BOTTOM_TOP,
              intArrayOf(Color.parseColor("#BF000000"), Color.parseColor("#26000000"), Color.TRANSPARENT)
            )
            layoutParams = FrameLayout.LayoutParams(
              ViewGroup.LayoutParams.MATCH_PARENT,
              dp(44f),
              Gravity.BOTTOM
            )
          }
          card.addView(grad)

          // 3. 左上角微金标签
          val nameTv = TextView(ctx).apply {
            text = f.label
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            typeface = if (active) Typeface.DEFAULT_BOLD else Typeface.create("sans-serif-medium", Typeface.NORMAL)
            gravity = Gravity.CENTER
            setPadding(0, 0, 0, dp(6f))
          }
          card.addView(nameTv, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))

          // 5. 顶层选中细亮边 + 右下角精致勾角标
          val borderOverlay = View(ctx).apply {
            background = CornerSelectCardDrawable(
              fillColor = Color.TRANSPARENT,
              strokeColor = if (active) selectedInk else cardFill,
              strokeWidthPx = dp(if (active) 1.5f else 0.7f).toFloat().coerceAtLeast(1f),
              cornerRadiusPx = dp(16f).toFloat(),
              showCheckBadge = active,
              badgeColor = selectedInk,
              checkColor = cardFill
            )
            layoutParams = FrameLayout.LayoutParams(
              ViewGroup.LayoutParams.MATCH_PARENT,
              ViewGroup.LayoutParams.MATCH_PARENT
            )
          }
          card.addView(borderOverlay)

          row.addView(card, lp)
        } else {
          row.addView(View(ctx), lp)
        }
      }
      grid.addView(row)
      i += cols
    }
    return grid
  }

  private fun buildSliderRowCard(
    ctx: Context,
    label: String,
    valueText: String,
    initialRatio: Float,
    onRatioChange: (Float, Boolean) -> String
  ): LinearLayout {
    val box = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(dp(12f), dp(9f), dp(12f), dp(6f))
      background = makeDarkRoundedDrawable(
        cardFill,
        hairline,
        dp(10f).toFloat(),
        1
      )
      layoutParams = LinearLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.WRAP_CONTENT
      ).apply { bottomMargin = dp(10f) }
    }
    val topRow = LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
    }
    val lblTv = TextView(ctx).apply {
      text = label
      setTextColor(muted)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
      layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }
    val valTv = TextView(ctx).apply {
      text = valueText
      setTextColor(selectedInk)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
      typeface = Typeface.MONOSPACE
    }
    topRow.addView(lblTv)
    topRow.addView(valTv)
    box.addView(topRow)

    val slider = CinemaMiniSlider(ctx, selectedInk, hairline).apply {
      setRatio(initialRatio)
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(28f)).apply {
        topMargin = dp(2f)
      }
      onChanged = { r, done ->
        valTv.text = onRatioChange(r, done)
      }
    }
    box.addView(slider)
    return box
  }

  private fun buildAudioTracksBlock(ctx: Context, tracks: List<AudioTrackEntry>): LinearLayout {
    val wrap = LinearLayout(ctx).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(0, dp(10f), 0, 0)
    }
    wrap.addView(buildSectionTitleRow(ctx, "多语言音轨", ""))
    val player = exoPlayer ?: return wrap
    tracks.forEach { trk ->
      val item = FrameLayout(ctx).apply {
        setPadding(dp(12f), dp(10f), dp(12f), dp(10f))
        background = CornerSelectCardDrawable(
          fillColor = if (trk.selected) selectedFill else cardFill,
          strokeColor = if (trk.selected) muted else hairline,
          strokeWidthPx = dp(1f).toFloat(),
          cornerRadiusPx = dp(16f).toFloat(),
          showCheckBadge = trk.selected,
          badgeColor = selectedInk,
          checkColor = cardFill
        )
        setOnClickListener {
          performHaptic(this)
          val mediaTrackGroup = player.currentTracks.groups.getOrNull(trk.groupIndex)?.mediaTrackGroup
          if (mediaTrackGroup != null) {
            player.trackSelectionParameters = player.trackSelectionParameters
              .buildUpon()
              .setOverrideForType(TrackSelectionOverride(mediaTrackGroup, trk.trackIndex))
              .build()
            showSimpleHud("已切换音轨：${trk.label}")
            drawerContentHost?.let { h ->
              val prevY = drawerScrollView?.scrollY ?: 0
              rebuildAvfSections(ctx, h)
              drawerScrollView?.post { drawerScrollView?.scrollTo(0, prevY) }
            }
          }
        }
        applyTapSpring(this)
      }
      item.addView(
        TextView(ctx).apply {
          text = trk.label
          setTextColor(if (trk.selected) ink else muted)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
        }
      )
      wrap.addView(
        item,
        LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
          bottomMargin = dp(6f)
        }
      )
    }
    return wrap
  }

  private fun buildSectionTitleRow(ctx: Context, heading: String, sub: String): LinearLayout {
    return LinearLayout(ctx).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      layoutParams = LinearLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.WRAP_CONTENT
      ).apply { bottomMargin = dp(10f) }
      addView(
        TextView(ctx).apply {
          text = heading
          setTextColor(ink)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
          typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        }
      )
      if (sub.isNotEmpty()) {
        addView(
          TextView(ctx).apply {
            text = sub
            setTextColor(muted)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.END
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
              marginStart = dp(10f)
            }
          }
        )
      }
    }
  }

  private fun scrollToAvfSection(tabIdx: Int, smooth: Boolean) {
    val sv = drawerScrollView ?: return
    val targetView: View? = when (tabIdx) {
      0 -> sectionQuality
      1 -> sectionAudio
      else -> sectionFilter
    }
    val targetY = (targetView?.top ?: 0).coerceAtLeast(0)
    updateTabVisualState(tabIdx, animateIndicator = smooth)
    if (!smooth) {
      sv.scrollTo(0, targetY)
      return
    }
    isProgrammaticScroll = true
    ObjectAnimator.ofInt(sv, "scrollY", sv.scrollY, targetY).apply {
      duration = 250L
      interpolator = EASE_OUT
      addListener(object : AnimatorListenerAdapter() {
        override fun onAnimationEnd(animation: Animator) {
          isProgrammaticScroll = false
        }
        override fun onAnimationCancel(animation: Animator) {
          isProgrammaticScroll = false
        }
      })
      start()
    }
  }

  private fun syncActiveTabFromScrollY(scrollY: Int) {
    val audioTop = sectionAudio?.top ?: Int.MAX_VALUE
    val filterTop = sectionFilter?.top ?: Int.MAX_VALUE
    val threshold = dp(48f)
    val nextTab = when {
      scrollY + threshold >= filterTop -> 2
      scrollY + threshold >= audioTop -> 1
      else -> 0
    }
    if (nextTab != activeAvfTab) {
      updateTabVisualState(nextTab, animateIndicator = true)
    }
  }

  private fun updateTabVisualState(tabIdx: Int, animateIndicator: Boolean) {
    activeAvfTab = tabIdx.coerceIn(0, 2)
    tabButtons.forEachIndexed { idx, tv ->
      tv?.setTextColor(if (idx == activeAvfTab) ink else muted)
      tv?.typeface = if (idx == activeAvfTab) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
    }
    val targetTv = tabButtons[activeAvfTab] ?: return
    val ind = tabIndicator ?: return
    targetTv.post {
      val contentW = targetTv.width - targetTv.paddingRight
      val targetX = targetTv.left + (contentW - ind.width).coerceAtLeast(0) * 0.5f
      ind.animate().cancel()
      if (animateIndicator) {
        ind.animate().translationX(targetX).setDuration(190L).setInterpolator(EASE_OUT).start()
      } else {
        ind.translationX = targetX
      }
    }
  }

  private fun openSpeedDrawer() {
    val host = drawerContentHost ?: return
    val ctx = host.context
    avfTabHeader?.visibility = View.GONE
    speedHeader?.visibility = View.VISIBLE
    drawerSimpleTitle?.text = "播放倍速"
    host.removeAllViews()

    val grid = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    val cols = 2
    var i = 0
    while (i < SPEED_OPTIONS.size) {
      val row = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        layoutParams = LinearLayout.LayoutParams(
          ViewGroup.LayoutParams.MATCH_PARENT,
          ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(9f) }
      }
      for (c in 0 until cols) {
        val lp = LinearLayout.LayoutParams(0, dp(52f), 1f).apply {
          if (c < cols - 1) marginEnd = dp(9f)
        }
        val pos = i + c
        if (pos < SPEED_OPTIONS.size) {
          val sp = SPEED_OPTIONS[pos]
          val active = abs(sp - playbackSpeed) < 0.01f
          val card = FrameLayout(ctx).apply {
            background = CornerSelectCardDrawable(
              fillColor = if (active) selectedFill else cardFill,
              strokeColor = if (active) selectedInk else hairline,
              strokeWidthPx = dp(if (active) 1.15f else 0.7f).toFloat().coerceAtLeast(1f),
              cornerRadiusPx = dp(16f).toFloat(),
              showCheckBadge = active,
              badgeColor = selectedInk,
              checkColor = cardFill
            )
            setOnClickListener {
              performHaptic(this)
              playbackSpeed = sp
              exoPlayer?.playbackParameters = PlaybackParameters(sp)
              refreshHeaderAndBottomMeta()
              persistAndSyncPrefsToWeb()
              showSimpleHud("播放倍速：${sp}x")
              closeDrawer()
            }
            applyTapSpring(this)
          }
          card.addView(
            TextView(ctx).apply {
              text = if (abs(sp - 1.0f) < 0.01f) "1.0x 正常" else "${sp}x"
              setTextColor(if (active) selectedInk else ink)
              setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
              typeface = if (active) Typeface.DEFAULT_BOLD else Typeface.MONOSPACE
              gravity = Gravity.CENTER
            },
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
          )
          row.addView(card, lp)
        } else {
          row.addView(View(ctx), lp)
        }
      }
      grid.addView(row)
      i += cols
    }
    host.addView(grid)
    drawerMode = 2
    showDrawerAnimated()
  }

  private fun showDrawerAnimated() {
    mainHandler.removeCallbacks(hideControlsRunnable)
    val scrim = drawerScrim ?: return
    val drawer = drawerContainer ?: return
    scrim.animate().cancel()
    drawer.animate().cancel()

    // 根据当前横竖屏实际容器宽度动态适配右侧抽屉宽度，确保旋转后比例始终黄金协调
    val rootW = rootLayout?.width?.takeIf { it > 0 } ?: activity.resources.displayMetrics.widthPixels
    val desiredW = min(dp(366f), (rootW * 0.86f).toInt().coerceAtLeast(dp(300f)))
    (drawer.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
      if (lp.width != desiredW) {
        lp.width = desiredW
        drawer.layoutParams = lp
      }
    }

    scrim.visibility = View.VISIBLE
    scrim.animate().alpha(1f).setDuration(220L).setInterpolator(EASE_OUT).start()

    val startX = desiredW.toFloat()
    if (drawer.visibility != View.VISIBLE) {
      drawer.translationX = startX
      drawer.alpha = 0.85f
      drawer.visibility = View.VISIBLE
    }
    drawer.animate()
      .translationX(0f)
      .alpha(1f)
      .setDuration(250L)
      .setInterpolator(EASE_OUT)
      .start()
  }

  private fun closeDrawer() {
    if (drawerMode == 0) return
    drawerMode = 0
    glVideoView?.setCompareOriginal(false)
    val scrim = drawerScrim
    val drawer = drawerContainer
    scrim?.animate()?.cancel()
    drawer?.animate()?.cancel()

    scrim?.animate()?.alpha(0f)?.setDuration(190L)?.setInterpolator(EASE_OUT)?.withEndAction {
      if (drawerMode == 0) scrim.visibility = View.GONE
    }?.start()

    val endX = drawer?.width?.takeIf { it > 0 }?.toFloat() ?: dp(360f).toFloat()
    drawer?.animate()?.translationX(endX)?.alpha(0.6f)?.setDuration(210L)?.setInterpolator(EASE_OUT)?.withEndAction {
      if (drawerMode == 0) drawer.visibility = View.GONE
    }?.start()
    scheduleAutoHide()
  }

  // ==================== 完整影院手势系统 ====================

  private fun attachPlayerGestures(view: View) {
    var gestureMode = 0 // 0=none, 1=seek, 2=brightness, 3=volume
    var downX = 0f
    var downY = 0f
    var startPosMs = 0L
    var targetSeekMs = 0L
    var startBrightness = 0.5f
    var startVolume = 0

    val audioManager = activity.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
    val maxVolume = audioManager?.getStreamMaxVolume(AudioManager.STREAM_MUSIC)?.coerceAtLeast(1) ?: 15

    val detector = GestureDetector(
      activity,
      object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean = true

        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
          if (drawerMode != 0) {
            closeDrawer()
            return true
          }
          if (isLocked) {
            // 锁屏模式下单击仅唤醒左侧小锁，防止误触退出或拖进度
            lockBtnBox?.let { lb ->
              lb.animate().cancel()
              lb.visibility = View.VISIBLE
              lb.animate().alpha(1f).setDuration(150L).start()
            }
            scheduleHideLockOnly()
            return true
          }
          setControlsVisible(!controlsVisible, animated = true)
          if (controlsVisible) scheduleAutoHide()
          return true
        }

        override fun onDoubleTap(e: MotionEvent): Boolean {
          if (isLocked || drawerMode != 0) return true
          val widthF = max(1, view.width).toFloat()
          val ratioX = e.x / widthF
          val p = exoPlayer ?: return true
          when {
            ratioX < 0.28f -> {
              val nextMs = (p.currentPosition - 10_000L).coerceAtLeast(0L)
              p.seekTo(nextMs)
              performHaptic(view)
              flashCenterIcon(CinemaIcon.FAST_REWIND)
              showSimpleHud("快退 10 秒 · ${formatClock(nextMs / 1000.0)}")
            }
            ratioX > 0.72f -> {
              val dur = p.duration.takeIf { it != C.TIME_UNSET && it > 0L } ?: Long.MAX_VALUE
              val nextMs = (p.currentPosition + 10_000L).coerceAtMost(dur)
              p.seekTo(nextMs)
              performHaptic(view)
              flashCenterIcon(CinemaIcon.FAST_FORWARD)
              showSimpleHud("快进 10 秒 · ${formatClock(nextMs / 1000.0)}")
            }
            else -> {
              performHaptic(view)
              togglePlayPause(showCenterAnim = true)
            }
          }
          return true
        }

        override fun onLongPress(e: MotionEvent) {
          if (isLocked || drawerMode != 0) return
          val p = exoPlayer ?: return
          if (p.isPlaying && gestureMode == 0) {
            isLongPressBoosting = true
            p.playbackParameters = PlaybackParameters(2.0f)
            performHaptic(view, heavy = true)
            boostBadge?.let { b ->
              b.animate().cancel()
              b.alpha = 0f
              b.scaleX = 0.92f
              b.scaleY = 0.92f
              b.visibility = View.VISIBLE
              b.animate().alpha(1f).scaleX(1f).scaleY(1f).setDuration(150L).setInterpolator(EASE_OUT).start()
            }
          }
        }
      }
    )

    view.setOnTouchListener { v, event ->
      detector.onTouchEvent(event)
      if (isLocked || drawerMode != 0) return@setOnTouchListener true

      when (event.actionMasked) {
        MotionEvent.ACTION_DOWN -> {
          gestureMode = 0
          downX = event.x
          downY = event.y
          startPosMs = exoPlayer?.currentPosition?.coerceAtLeast(0L) ?: 0L
          targetSeekMs = startPosMs
          val lp = dialog?.window?.attributes
          startBrightness = (lp?.screenBrightness ?: -1f).let { if (it < 0f) 0.5f else it }
          startVolume = audioManager?.getStreamVolume(AudioManager.STREAM_MUSIC) ?: 0
        }
        MotionEvent.ACTION_MOVE -> {
          if (!isLongPressBoosting) {
            val dx = event.x - downX
            val dy = event.y - downY
            val slop = dp(18f).toFloat()
            if (gestureMode == 0 && (abs(dx) > slop || abs(dy) > slop)) {
              gestureMode = if (abs(dx) > abs(dy)) {
                1
              } else if (downX < v.width * 0.5f) {
                2
              } else {
                3
              }
            }
            when (gestureMode) {
              1 -> {
                val durMs = seekableDurationMs()
                if (durMs > 0L) {
                  val spanMs = min(durMs, 180_000L)
                  val deltaMs = ((dx / max(1, v.width)) * spanMs).toLong()
                  targetSeekMs = (startPosMs + deltaMs).coerceIn(0L, durMs)
                  showSeekHud(targetSeekMs / 1000.0, durMs / 1000.0, deltaMs / 1000L)
                }
              }
              2 -> {
                val delta = -dy / max(1, v.height) * 1.35f
                val nextB = (startBrightness + delta).coerceIn(0.02f, 1.0f)
                dialog?.window?.let { win ->
                  val attrs = win.attributes
                  attrs.screenBrightness = nextB
                  win.attributes = attrs
                }
                showMeterHud(CinemaIcon.SUN, "亮度 ${(nextB * 100).roundToInt()}%", nextB)
              }
              3 -> {
                val deltaVol = (-dy / max(1, v.height) * maxVolume * 1.25f).roundToInt()
                val nextVol = (startVolume + deltaVol).coerceIn(0, maxVolume)
                audioManager?.setStreamVolume(AudioManager.STREAM_MUSIC, nextVol, 0)
                val ratio = nextVol.toFloat() / maxVolume.toFloat()
                showMeterHud(CinemaIcon.VOLUME, "音量 ${(ratio * 100).roundToInt()}%", ratio)
              }
            }
          }
        }
        MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
          if (isLongPressBoosting) {
            isLongPressBoosting = false
            exoPlayer?.playbackParameters = PlaybackParameters(playbackSpeed)
            boostBadge?.let { b ->
              b.animate().cancel()
              b.animate().alpha(0f).setDuration(140L).withEndAction { b.visibility = View.GONE }.start()
            }
          }
          if (gestureMode == 1 && seekableDurationMs() > 0L && event.actionMasked == MotionEvent.ACTION_UP) {
            exoPlayer?.seekTo(targetSeekMs)
            lastReportedSec = targetSeekMs / 1000.0
          }
          if (gestureMode != 0) {
            hideHudSoon(520L)
          }
          gestureMode = 0
        }
      }
      true
    }
  }

  // ==================== 动效、HUD 与状态同步辅助方法 ====================

  private fun updateCaptionBottomMargin() {
    val caption = captionText ?: return
    val params = caption.layoutParams as? FrameLayout.LayoutParams ?: return
    val barHeight = bottomBar?.height?.takeIf { it > 0 } ?: dp(104f)
    val margin = dp(8f) + if (controlsVisible) barHeight else 0
    if (params.bottomMargin != margin) {
      params.bottomMargin = margin
      caption.layoutParams = params
    }
  }

  private fun setControlsVisible(visible: Boolean, animated: Boolean) {
    if (isLocked && visible) return
    controlsVisible = visible
    updateCaptionBottomMargin()
    val top = topBar
    val bot = bottomBar
    val lock = lockBtnBox

    top?.animate()?.cancel()
    bot?.animate()?.cancel()
    lock?.animate()?.cancel()

    if (!animated) {
      val v = if (visible) View.VISIBLE else View.GONE
      top?.visibility = v; top?.alpha = if (visible) 1f else 0f; top?.translationY = 0f
      bot?.visibility = v; bot?.alpha = if (visible) 1f else 0f; bot?.translationY = 0f
      lock?.visibility = if (visible || isLocked) View.VISIBLE else View.GONE
      lock?.alpha = if (visible) 1f else 0f
      return
    }

    if (visible) {
      top?.let {
        if (it.visibility != View.VISIBLE) {
          it.alpha = 0f
          it.translationY = -dp(16f).toFloat()
          it.visibility = View.VISIBLE
        }
        it.animate().alpha(1f).translationY(0f).setDuration(210L).setInterpolator(EASE_OUT).start()
      }
      bot?.let {
        if (it.visibility != View.VISIBLE) {
          it.alpha = 0f
          it.translationY = dp(18f).toFloat()
          it.visibility = View.VISIBLE
        }
        it.animate().alpha(1f).translationY(0f).setDuration(210L).setInterpolator(EASE_OUT).start()
      }
      lock?.let {
        it.visibility = View.VISIBLE
        it.animate().alpha(1f).setDuration(190L).setInterpolator(EASE_OUT).start()
      }
    } else {
      top?.animate()?.alpha(0f)?.translationY(-dp(12f).toFloat())?.setDuration(180L)?.setInterpolator(EASE_OUT)?.withEndAction {
        if (!controlsVisible) top.visibility = View.GONE
      }?.start()
      bot?.animate()?.alpha(0f)?.translationY(dp(14f).toFloat())?.setDuration(180L)?.setInterpolator(EASE_OUT)?.withEndAction {
        if (!controlsVisible) bot.visibility = View.GONE
      }?.start()
      if (!isLocked) {
        lock?.animate()?.alpha(0f)?.setDuration(160L)?.withEndAction {
          if (!controlsVisible && !isLocked) lock.visibility = View.GONE
        }?.start()
      }
    }
  }

  private fun flashCenterIcon(icon: CinemaIcon) {
    val box = centerFeedbackBox ?: return
    centerFeedbackIcon?.setIcon(icon)
    box.animate().cancel()
    box.alpha = 0f
    box.scaleX = 0.78f
    box.scaleY = 0.78f
    box.visibility = View.VISIBLE
    box.animate()
      .alpha(1f).scaleX(1.04f).scaleY(1.04f)
      .setDuration(140L)
      .setInterpolator(EASE_OUT)
      .withEndAction {
        box.animate()
          .alpha(0f).scaleX(1.18f).scaleY(1.18f)
          .setStartDelay(220L)
          .setDuration(220L)
          .setInterpolator(EASE_OUT)
          .withEndAction { box.visibility = View.GONE }
          .start()
      }
      .start()
  }

  private fun showMeterHud(icon: CinemaIcon, label: String, ratio: Float) {
    mainHandler.removeCallbacks(hideHudRunnable)
    val hud = hudContainer ?: return
    hud.animate().cancel()
    hudIconView?.setIcon(icon)
    hudIconView?.visibility = View.VISIBLE
    hudMainText?.text = label
    hudSubText?.visibility = View.GONE
    hudBarTrack?.visibility = View.VISIBLE
    hudBarFill?.let { fill ->
      val totalW = dp(116f)
      fill.layoutParams = (fill.layoutParams as FrameLayout.LayoutParams).apply {
        width = (totalW * ratio.coerceIn(0f, 1f)).toInt()
      }
    }
    hud.alpha = 1f
    hud.visibility = View.VISIBLE
  }

  private fun showSeekHud(targetSec: Double, totalSec: Double, deltaSec: Long?) {
    mainHandler.removeCallbacks(hideHudRunnable)
    val hud = hudContainer ?: return
    hud.animate().cancel()
    hudIconView?.visibility = View.GONE
    hudMainText?.text = "${formatClock(targetSec)}  /  ${formatClock(totalSec)}"
    if (deltaSec != null) {
      val sign = if (deltaSec >= 0L) "+" else ""
      hudSubText?.text = "${sign}${deltaSec}s"
      hudSubText?.visibility = View.VISIBLE
    } else {
      hudSubText?.visibility = View.GONE
    }
    hudBarTrack?.visibility = View.VISIBLE
    hudBarFill?.let { fill ->
      val ratio = if (totalSec > 0.0) (targetSec / totalSec).toFloat().coerceIn(0f, 1f) else 0f
      fill.layoutParams = (fill.layoutParams as FrameLayout.LayoutParams).apply {
        width = (dp(116f) * ratio).toInt()
      }
    }
    hud.alpha = 1f
    hud.visibility = View.VISIBLE
  }

  private fun showPersistentTextHud(text: String) {
    mainHandler.removeCallbacks(hideHudRunnable)
    val hud = hudContainer ?: return
    hud.animate().cancel()
    hudIconView?.visibility = View.GONE
    hudSubText?.visibility = View.GONE
    hudBarTrack?.visibility = View.GONE
    hudMainText?.text = text
    hud.alpha = 1f
    hud.visibility = View.VISIBLE
  }

  private fun showSimpleHud(text: String?) {
    if (text.isNullOrBlank()) return
    showPersistentTextHud(text)
    hideHudSoon(1350L)
  }

  private fun hideHudSoon(delayMs: Long) {
    mainHandler.removeCallbacks(hideHudRunnable)
    mainHandler.postDelayed(hideHudRunnable, delayMs)
  }

  private fun scheduleHideLockOnly() {
    mainHandler.removeCallbacks(hideLockOnlyRunnable)
    mainHandler.postDelayed(hideLockOnlyRunnable, 2200L)
  }

  private fun togglePlayPause(showCenterAnim: Boolean = false) {
    val p = exoPlayer ?: return
    if (p.isPlaying) {
      p.pause()
      if (showCenterAnim) flashCenterIcon(CinemaIcon.PAUSE)
    } else {
      if (p.playbackState == Player.STATE_ENDED) p.seekTo(0L)
      p.play()
      if (showCenterAnim) flashCenterIcon(CinemaIcon.PLAY)
    }
    updatePlayPauseVisual()
    scheduleAutoHide()
  }

  private fun updatePlayPauseVisual() {
    val playing = exoPlayer?.isPlaying == true
    playPauseIcon?.setIcon(if (playing) CinemaIcon.PAUSE else CinemaIcon.PLAY)
  }

  private fun refreshHeaderAndBottomMeta() {
    val cur = sources.getOrNull(activeSourceIndex)
    titleText?.text = title

    val driveTag = when (driveKind.lowercase()) {
      "aliyun" -> "阿里云盘"
      "quark" -> "夸克网盘"
      "gdrive" -> "Google Drive"
      "local" -> "手机本地"
      "computer" -> "我的电脑"
      else -> "云盘"
    }
    val realRes = if (decodedVideoWidth > 0 && decodedVideoHeight > 0) {
      "${decodedVideoWidth}×${decodedVideoHeight}"
    } else {
      cur?.subLabel?.takeIf { it.isNotEmpty() }
    }
    viewBadgeText?.visibility = if (viewMode) View.VISIBLE else View.GONE
    val activeEpIdx = episodeItems.indexOfFirst { it.active || it.fullPath == fullPath }
    val episodeProgress = if (viewMode && episodeItems.size > 1 && activeEpIdx >= 0) {
      "第 ${activeEpIdx + 1}/${episodeItems.size} 集"
    } else {
      null
    }
    subtitleText?.text = listOfNotNull(
      if (viewMode) episodeProgress ?: "View 影院" else driveTag,
      cur?.let { if (it.isRawSource) "原画" else it.label },
      realRes
    ).distinct().joinToString(" · ")

    episodesActionBtn?.visibility = if (viewMode && episodeItems.size > 1) View.VISIBLE else View.GONE
    episodesActionBtn?.setTextColor(overlayAccent)
    qualityActionBtn?.text = if (viewMode) "调校" else "画质"
    qualityActionBtn?.setTextColor(if ((enhanceEnabled || deband > 0) && !usingFallbackSurface) overlayAccent else Color.WHITE)
    audioActionBtn?.text = "音效"
    audioActionBtn?.setTextColor(if (soundEffectId != "standard" || volumeBoost > 1.02f) overlayAccent else Color.WHITE)
    filterActionBtn?.text = "滤镜"
    filterActionBtn?.setTextColor(if (filterId != "original" && !usingFallbackSurface) overlayAccent else Color.WHITE)
    val spdActive = kotlin.math.abs(playbackSpeed - 1.0f) > 0.01f
    speedActionBtn?.text = if (spdActive) "${playbackSpeed}x" else "倍速"
    speedActionBtn?.setTextColor(if (spdActive) overlayAccent else Color.WHITE)

    prevBtnWrap?.visibility = if (hasPrev) View.VISIBLE else View.GONE
    nextBtnWrap?.visibility = if (hasNext) View.VISIBLE else View.GONE
  }

  private fun setOrientationLandscape(landscape: Boolean, byUser: Boolean) {
    if (byUser) userToggledOrientation = true
    isLandscape = landscape
    runCatching {
      activity.requestedOrientation = if (landscape) {
        ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
      } else {
        ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
      }
    }
  }

  private fun scheduleAutoHide() {
    mainHandler.removeCallbacks(hideControlsRunnable)
    mainHandler.postDelayed(hideControlsRunnable, 3600L)
  }

  private fun showLoading(show: Boolean, msg: String) {
    loadingSpinner?.visibility = if (show) View.VISIBLE else View.GONE
    if (msg.isNotEmpty()) loadingLabel?.text = msg
  }

  private fun currentBufferingLabel(): String {
    val cur = sources.getOrNull(activeSourceIndex)
    return if (cur != null) "正在缓冲 ${cur.label}..." else "正在缓冲高清流..."
  }

  private fun collectAudioTracks(): List<AudioTrackEntry> {
    val player = exoPlayer ?: return emptyList()
    val groups = player.currentTracks.groups
    val out = ArrayList<AudioTrackEntry>()
    var idxNum = 0
    for (gIdx in 0 until groups.size) {
      val group = groups[gIdx]
      if (group.type != C.TRACK_TYPE_AUDIO) continue
      for (tIdx in 0 until group.length) {
        if (!group.isTrackSupported(tIdx)) continue
        idxNum++
        val fmt = group.getTrackFormat(tIdx)
        val lang = fmt.language?.takeIf { it.isNotBlank() && it != "und" } ?: ""
        val label = fmt.label?.takeIf { it.isNotBlank() }
          ?: if (lang.isNotEmpty()) "音轨 $idxNum ($lang)" else "音轨 $idxNum"
        val ch = if (fmt.channelCount > 0) " · ${fmt.channelCount}ch" else ""
        out.add(AudioTrackEntry(gIdx, tIdx, "$label$ch", group.isTrackSelected(tIdx)))
      }
    }
    return out
  }

  private fun updateTrackButtonVisibility() {
    val tracks = collectAudioTracks()
    trackTopBtn?.visibility = if (tracks.size > 1) View.VISIBLE else View.GONE
  }

  private fun findNextFallbackSourceIndex(): Int {
    val currentUrl = sources.getOrNull(activeSourceIndex)?.url ?: ""
    val remaining = sources.indices.filter { idx ->
      !failedSourceIndices.contains(idx) && sources[idx].url != currentUrl
    }
    if (remaining.isEmpty()) return -1
    return remaining.firstOrNull { sources[it].isHls || sources[it].containerExt == "mp4" }
      ?: remaining.first()
  }

  private fun extractHttpResponseCode(error: PlaybackException): Int? {
    var cur: Throwable? = error.cause
    var depth = 0
    while (cur != null && depth < 8) {
      if (cur is HttpDataSource.InvalidResponseCodeException) return cur.responseCode
      cur = cur.cause
      depth++
    }
    return null
  }

  private fun buildFriendlyErrorDetail(error: PlaybackException, httpCode: Int?): String {
    return when (httpCode) {
      401, 403 -> "云盘授权凭证失效或直链过期 (HTTP $httpCode)，请返回刷新网盘登录态后重试"
      404 -> "云端未找到该文件路径 (HTTP 404)，请刷新目录后重试"
      500, 502, 503, 504 -> "云盘流媒体通道暂时异常 (HTTP $httpCode)，请检查网络后点击重试"
      else -> if (httpCode != null) {
        "视频流返回异常状态 (HTTP $httpCode · ${error.errorCodeName})，请重试或切换清晰度"
      } else {
        "流加载或解码失败 (${error.errorCodeName})，请检查网络连接或重试"
      }
    }
  }

  private fun dismissWithSnapshot(notifyJs: Boolean) {
    if (closedDispatched && dialog?.isShowing != true) return
    val p = exoPlayer
    if (p != null) {
      val pos = p.currentPosition.coerceAtLeast(0L)
      val dur = p.duration.takeIf { it != C.TIME_UNSET && it > 0L } ?: 0L
      if (pos > 0L) lastReportedSec = pos / 1000.0
      if (dur > 0L) lastKnownDurationSec = dur / 1000.0
      p.pause()
    }

    // 优先使用 GLTextureView 零延迟抓带滤镜高清帧；降级模式使用 PixelCopy
    val directFrame = if (!usingFallbackSurface) glVideoView?.captureCurrentFrameDataUrl() else null
    if (directFrame != null) {
      finishDismiss(notifyJs, directFrame)
    } else {
      captureFallbackSurfaceFrameAsync { frameDataUrl ->
        finishDismiss(notifyJs, frameDataUrl)
      }
    }
  }

  private fun finishDismiss(notifyJs: Boolean, frameDataUrl: String?) {
    if (notifyJs && !closedDispatched) {
      closedDispatched = true
      emitEvent("closed", frameDataUrl)
    } else if (!notifyJs) {
      closedDispatched = true
    }
    runCatching { dialog?.dismiss() }
    cleanupAfterDismiss(notifyJs = false)
  }

  private fun captureFallbackSurfaceFrameAsync(callback: (String?) -> Unit) {
    val sv = fallbackPlayerView?.videoSurfaceView as? SurfaceView
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || sv == null || !sv.holder.surface.isValid || sv.width <= 0 || sv.height <= 0) {
      callback(null)
      return
    }
    var done = false
    val finishOnce: (String?) -> Unit = { res ->
      if (!done) {
        done = true
        callback(res)
      }
    }
    mainHandler.postDelayed({ finishOnce(null) }, 220L)
    try {
      val targetW = min(480, max(160, sv.width))
      val targetH = max(90, (targetW * sv.height) / max(1, sv.width))
      val bmp = Bitmap.createBitmap(targetW, targetH, Bitmap.Config.ARGB_8888)
      PixelCopy.request(
        sv,
        bmp,
        { result ->
          if (result == PixelCopy.SUCCESS) {
            try {
              val px = bmp.getPixel(targetW / 2, targetH / 2)
              if (Color.red(px) + Color.green(px) + Color.blue(px) >= 12) {
                val baos = ByteArrayOutputStream()
                bmp.compress(Bitmap.CompressFormat.JPEG, 78, baos)
                val b64 = Base64.encodeToString(baos.toByteArray(), Base64.NO_WRAP)
                bmp.recycle()
                finishOnce("data:image/jpeg;base64,$b64")
                return@request
              }
            } catch (_: Throwable) {
            }
          }
          runCatching { bmp.recycle() }
          finishOnce(null)
        },
        mainHandler
      )
    } catch (_: Throwable) {
      finishOnce(null)
    }
  }

  private fun cleanupAfterDismiss(notifyJs: Boolean) {
    mainHandler.removeCallbacksAndMessages(null)
    if (notifyJs && !closedDispatched) {
      closedDispatched = true
      emitEvent("closed", null)
    }
    releasePlayerOnly()
    glVideoView?.releaseEngine()
    glVideoView = null
    fallbackPlayerView = null
    videoHostFrame = null
    dialog = null
    rootLayout = null
    captionText = null
    captionButton = null
    subtitleMode = "off"
    isLandscape = false
    drawerMode = 0
    runCatching {
      activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
      val controller = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
      controller.show(WindowInsetsCompat.Type.systemBars())
      controller.isAppearanceLightStatusBars = !isDark()
      controller.isAppearanceLightNavigationBars = !isDark()
    }
  }

  private fun releasePlayerOnly() {
    runCatching {
      fallbackPlayerView?.player = null
      exoPlayer?.clearVideoSurface()
      exoPlayer?.stop()
      exoPlayer?.release()
    }
    exoPlayer = null
  }

  private fun openEpisodesDrawer() {
    if (!viewMode || episodeItems.size <= 1) return
    val host = drawerContentHost ?: return
    val ctx = host.context
    avfTabHeader?.visibility = View.GONE
    speedHeader?.visibility = View.VISIBLE
    drawerSimpleTitle?.text = "View 选集 (${episodeItems.size})"
    host.removeAllViews()

    val list = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL }
    episodeItems.forEachIndexed { idx, ep ->
      val active = ep.active || ep.fullPath == fullPath
      val row = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(dp(12f), dp(10f), dp(12f), dp(10f))
        background = makeDarkRoundedDrawable(
          if (active) selectedFill else cardFill,
          if (active) selectedInk else hairline,
          dp(14f).toFloat(),
          1
        )
        setOnClickListener {
          performHaptic(this)
          closeDrawer()
          if (ep.fullPath != fullPath) {
            emitEvent("progress", null)
            onDispatchEvent(JSONObject().apply {
              put("type", "selectEpisode")
              put("fullPath", fullPath)
              put("targetPath", ep.fullPath)
              put("index", idx)
            })
          }
        }
        applyTapSpring(this)
      }
      row.addView(
        TextView(ctx).apply {
          text = ep.episodeLabel.ifEmpty { "第 ${idx + 1} 集" }
          setTextColor(if (active) selectedInk else muted)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
          typeface = Typeface.DEFAULT_BOLD
          minWidth = dp(52f)
        }
      )
      row.addView(
        TextView(ctx).apply {
          text = ep.title
          setTextColor(if (active) selectedInk else ink)
          setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
          maxLines = 1
          ellipsize = TextUtils.TruncateAt.END
          layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
            marginStart = dp(8f)
          }
        }
      )
      list.addView(
        row,
        LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
          bottomMargin = dp(8f)
        }
      )
    }
    host.addView(list)
    drawerMode = 3
    showDrawerAnimated()
  }

  private fun emitEvent(type: String, frameDataUrl: String?) {
    val payload = JSONObject().apply {
      put("type", type)
      put("fullPath", fullPath)
      put("played", hasPlayed)
      put("currentTime", lastReportedSec)
      put("duration", lastKnownDurationSec)
      put("prefs", buildPrefsJson())
      if (!frameDataUrl.isNullOrEmpty()) {
        put("frameDataUrl", frameDataUrl)
      }
    }
    onDispatchEvent(payload)
  }

  private fun applyImmersiveSystemBars(win: android.view.Window) {
    WindowCompat.setDecorFitsSystemWindows(win, false)
    val controller = WindowCompat.getInsetsController(win, win.decorView)
    controller.systemBarsBehavior =
      WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    controller.hide(WindowInsetsCompat.Type.systemBars())
  }

  private fun mapSoundEffectIcon(id: String): CinemaIcon = when (id) {
    "clear_vocal" -> CinemaIcon.SFX_VOCAL
    "stereo_surround" -> CinemaIcon.SFX_SURROUND
    "super_bass" -> CinemaIcon.SFX_BASS
    "gentle_ear" -> CinemaIcon.SFX_EAR
    "ultra_texture" -> CinemaIcon.SFX_TEXTURE
    "immersive_live" -> CinemaIcon.SFX_LIVE
    else -> CinemaIcon.SFX_STANDARD
  }

  private fun makeIconButton(
    ctx: Context,
    icon: CinemaIcon,
    boxDp: Float,
    iconDp: Float,
    color: Int,
    onClick: () -> Unit
  ): FrameLayout {
    val wrap = FrameLayout(ctx).apply {
      addView(
        CinemaVectorIconView(ctx, icon, color),
        FrameLayout.LayoutParams(dp(iconDp), dp(iconDp), Gravity.CENTER)
      )
      setOnClickListener {
        performHaptic(this)
        onClick()
      }
      applyTapSpring(this)
    }
    wrap.minimumWidth = dp(boxDp)
    wrap.minimumHeight = dp(boxDp)
    return wrap
  }

  private fun makeBottomTextAction(ctx: Context, label: String, onClick: () -> Unit): TextView {
    return TextView(ctx).apply {
      text = label
      setTextColor(Color.WHITE)
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
      typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
      gravity = Gravity.CENTER
      setSingleLine()
      setPadding(dp(8f), dp(7f), dp(8f), dp(7f))
      background = makeDarkRoundedDrawable(Color.parseColor("#A622242B"), Color.parseColor("#38FFFFFF"), dp(18f).toFloat(), 1)
      layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
        marginStart = dp(3f)
      }
      setOnClickListener {
        performHaptic(this)
        onClick()
      }
      applyTapSpring(this)
    }
  }

  private fun performHaptic(view: View, heavy: Boolean = false) {
    runCatching {
      view.performHapticFeedback(
        if (heavy) HapticFeedbackConstants.LONG_PRESS else HapticFeedbackConstants.CLOCK_TICK,
        HapticFeedbackConstants.FLAG_IGNORE_VIEW_SETTING
      )
    }
  }

  private fun dp(value: Float): Int {
    return TypedValue.applyDimension(
      TypedValue.COMPLEX_UNIT_DIP,
      value,
      activity.resources.displayMetrics
    ).toInt()
  }

  private fun formatClock(sec: Double): String {
    if (!sec.isFinite() || sec < 0.0) return "00:00"
    val total = sec.toLong()
    val h = total / 3600L
    val m = (total % 3600L) / 60L
    val s = total % 60L
    return if (h > 0L) String.format("%d:%02d:%02d", h, m, s) else String.format("%02d:%02d", m, s)
  }
}
