package com.cloudglass.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.util.Base64
import android.util.Log
import android.view.Surface
import android.view.TextureView
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.FloatBuffer
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/**
 * CloudGlass 影院级 OpenGL ES 2.0 硬件视频渲染画布：
 * - 零拷贝直通 MediaCodec -> SurfaceTexture -> GL_TEXTURE_EXTERNAL_OES -> GPU Fragment Shader -> Screen；
 * - 内置 AMD FidelityFX CAS 对比度自适应超清锐化 + 去灰雾动态微 HDR 色调映射（消除压制片发糊发灰，绝不振铃）；
 * - 内置 8 大影院实时滤镜（原片 / 浓彩 / 暖阳 / 明亮 / 复古 / 清冷 / 森系 / 影院）+ 强度实时调节 + 按住对比原画；
 * - 切换任何画质增强 / 滤镜参数均为 0ms 瞬时平滑更新 GLSL Uniform，暂停画面亦可实时重绘预览，零黑屏、零重缓冲；
 * - 精准支持 FIT / ZOOM / FILL 画面比例适配与高可靠带滤镜当前帧截屏。
 */
class CinemaVideoSurfaceView(
  context: Context,
  private val onDecoderSurfaceReady: (Surface) -> Unit,
  private val onDecoderSurfaceDestroyed: () -> Unit,
  private val onFallbackRequired: () -> Unit
) : TextureView(context), TextureView.SurfaceTextureListener {

  companion object {
    private const val TAG = "CinemaGLVideo"

    const val FIT_CONTAIN = 0
    const val FIT_COVER = 1
    const val FIT_FILL = 2

    const val FILTER_ORIGINAL = 0
    const val FILTER_VIVID = 1
    const val FILTER_WARM_SUN = 2
    const val FILTER_BRIGHT = 3
    const val FILTER_RETRO = 4
    const val FILTER_COOL = 5
    const val FILTER_FOREST = 6
    const val FILTER_CINEMA = 7

    fun filterIdToIndex(filterId: String?): Int = when (filterId?.trim()?.lowercase()) {
      "vivid" -> FILTER_VIVID
      "warm_sun" -> FILTER_WARM_SUN
      "bright" -> FILTER_BRIGHT
      "retro" -> FILTER_RETRO
      "cool" -> FILTER_COOL
      "forest" -> FILTER_FOREST
      "cinema" -> FILTER_CINEMA
      else -> FILTER_ORIGINAL
    }

    private const val VERTEX_SHADER = """
      attribute vec4 aPosition;
      attribute vec4 aTexCoord;
      uniform mat4 uTexMatrix;
      uniform vec2 uScale;
      varying vec2 vTexCoord;
      void main() {
        gl_Position = vec4(aPosition.x * uScale.x, aPosition.y * uScale.y, 0.0, 1.0);
        vTexCoord = (uTexMatrix * aTexCoord).xy;
      }
    """

    private const val FRAGMENT_SHADER = """
      #extension GL_OES_EGL_image_external : require
      precision mediump float;
      varying vec2 vTexCoord;
      uniform samplerExternalOES sTexture;
      uniform vec2 uTexelStepX;
      uniform vec2 uTexelStepY;
      uniform vec2 uUvMin;
      uniform vec2 uUvMax;
      uniform float uEnhanceStrength;
      uniform float uDeband;
      uniform int uFilterId;
      uniform float uFilterIntensity;
      uniform float uCompareOriginal;

      vec3 applyFilterColor(vec3 c, int fid) {
        if (fid == 1) {
          // 浓彩：鲜活饱满不溢色
          vec3 m = vec3(
            1.24 * c.r - 0.15 * c.g - 0.07 * c.b,
            -0.06 * c.r + 1.22 * c.g - 0.14 * c.b,
            -0.08 * c.r - 0.14 * c.g + 1.24 * c.b
          );
          m = (m - 0.5) * 1.08 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.98));
        } else if (fid == 2) {
          // 暖阳：温暖金色日光
          vec3 m = vec3(
            1.13 * c.r + 0.04 * c.g - 0.03 * c.b + 0.02,
            0.01 * c.r + 1.04 * c.g - 0.02 * c.b + 0.01,
            -0.04 * c.r - 0.03 * c.g + 0.89 * c.b - 0.015
          );
          m = (m - 0.5) * 1.05 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.96));
        } else if (fid == 3) {
          // 明亮：暗部提亮清透
          vec3 m = vec3(
            1.08 * c.r + 0.045,
            1.09 * c.g + 0.045,
            1.11 * c.b + 0.05
          );
          m = (m - 0.5) * 1.03 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.84));
        } else if (fid == 4) {
          // 复古：经典胶片暖黄与柔和暗部
          vec3 m = vec3(
            0.98 * c.r + 0.16 * c.g + 0.04 * c.b + 0.025,
            0.08 * c.r + 0.94 * c.g + 0.06 * c.b + 0.018,
            0.02 * c.r + 0.10 * c.g + 0.76 * c.b + 0.022
          );
          m = (m - 0.5) * 0.96 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.95));
        } else if (fid == 5) {
          // 清冷：冷冽青蓝影调
          vec3 m = vec3(
            0.90 * c.r - 0.02 * c.g + 0.04 * c.b - 0.01,
            -0.01 * c.r + 1.02 * c.g + 0.04 * c.b + 0.005,
            0.02 * c.r + 0.06 * c.g + 1.14 * c.b + 0.025
          );
          m = (m - 0.5) * 1.06 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.99));
        } else if (fid == 6) {
          // 森系：清新日系绿意
          vec3 m = vec3(
            0.94 * c.r + 0.04 * c.g - 0.02 * c.b + 0.005,
            -0.02 * c.r + 1.11 * c.g + 0.03 * c.b + 0.018,
            -0.02 * c.r + 0.05 * c.g + 0.97 * c.b + 0.01
          );
          m = (m - 0.5) * 1.02 + 0.5;
          return pow(clamp(m, 0.0, 1.0), vec3(0.94));
        } else if (fid == 7) {
          // 影院：好莱坞青橙分离着色 + 深邃对比
          vec3 m = vec3(
            1.16 * c.r - 0.04 * c.g - 0.06 * c.b + 0.012,
            -0.03 * c.r + 1.04 * c.g + 0.01 * c.b,
            -0.06 * c.r + 0.06 * c.g + 1.12 * c.b - 0.012
          );
          float luma = dot(m, vec3(0.2126, 0.7152, 0.0722));
          vec3 shadowTint = vec3(-0.02, 0.006, 0.024) * (1.0 - smoothstep(0.05, 0.52, luma));
          vec3 highTint = vec3(0.022, 0.008, -0.014) * smoothstep(0.45, 0.95, luma);
          m = (m - 0.5) * 1.14 + 0.5 + shadowTint + highTint;
          return pow(clamp(m, 0.0, 1.0), vec3(1.02));
        }
        return c;
      }

      void main() {
        vec2 uv = clamp(vTexCoord, uUvMin, uUvMax);
        vec4 baseSample = texture2D(sTexture, uv);
        vec3 col = baseSample.rgb;

        if (uCompareOriginal > 0.5) {
          gl_FragColor = vec4(col, 1.0);
          return;
        }

        const vec3 lumaW = vec3(0.2126, 0.7152, 0.0722);

        // Average only low-contrast gradients. Keep edges and subtitle strokes intact.
        if (uDeband > 0.0) {
          vec2 dx = uTexelStepX * 3.0;
          vec2 dy = uTexelStepY * 3.0;
          vec3 a = texture2D(sTexture, clamp(uv + dx, uUvMin, uUvMax)).rgb;
          vec3 b = texture2D(sTexture, clamp(uv - dx, uUvMin, uUvMax)).rgb;
          vec3 c = texture2D(sTexture, clamp(uv + dy, uUvMin, uUvMax)).rgb;
          vec3 d = texture2D(sTexture, clamp(uv - dy, uUvMin, uUvMax)).rgb;
          vec3 delta = max(max(abs(a-col), abs(b-col)), max(abs(c-col), abs(d-col)));
          float diff = max(delta.r, max(delta.g, delta.b));
          col = mix(col, (a+b+c+d)*0.25, uDeband * (1.0 - smoothstep(0.008, 0.042, diff)));
        }

        // 阶段 1：AMD FidelityFX CAS 对比度自适应超清锐化（去糊、保边缘无振铃、不放大暗部噪点）
        if (uEnhanceStrength > 0.005) {
          vec3 n = texture2D(sTexture, clamp(vTexCoord - uTexelStepY, uUvMin, uUvMax)).rgb;
          vec3 s = texture2D(sTexture, clamp(vTexCoord + uTexelStepY, uUvMin, uUvMax)).rgb;
          vec3 w = texture2D(sTexture, clamp(vTexCoord - uTexelStepX, uUvMin, uUvMax)).rgb;
          vec3 e = texture2D(sTexture, clamp(vTexCoord + uTexelStepX, uUvMin, uUvMax)).rgb;

          float lc = dot(col, lumaW);
          float ln = dot(n, lumaW);
          float ls = dot(s, lumaW);
          float lw = dot(w, lumaW);
          float le = dot(e, lumaW);

          float mnL = min(lc, min(min(ln, ls), min(lw, le)));
          float mxL = max(lc, max(max(ln, ls), max(lw, le)));
          float contrastSpan = mxL - mnL;

          float amp = clamp(min(mnL, 1.0 - mxL) / max(mxL, 0.0001), 0.0, 1.0);
          amp = sqrt(amp);
          float peak = mix(-0.04, -0.185, uEnhanceStrength);
          float wCas = amp * peak;
          vec3 sharpened = clamp((col + (n + s + w + e) * wCas) / (1.0 + 4.0 * wCas), 0.0, 1.0);
          col = mix(col, sharpened, smoothstep(0.015, 0.095, contrastSpan));

          // 阶段 2：去灰雾黑位压实 + 微 HDR 柔和 S-Curve + 肤色保护自然鲜活度 (Vibrance)
          float eAmt = uEnhanceStrength;
          vec3 dehazed = clamp((col - vec3(0.014 * eAmt)) / (1.0 - 0.022 * eAmt), 0.0, 1.0);
          vec3 sCurve = dehazed * dehazed * (3.0 - 2.0 * dehazed);
          col = mix(dehazed, sCurve, 0.16 * eAmt);

          float maxC = max(col.r, max(col.g, col.b));
          float minC = min(col.r, min(col.g, col.b));
          float sat = maxC - minC;
          float vibBoost = (1.0 - clamp(sat * 1.35, 0.0, 1.0)) * (0.20 * eAmt);
          float lAfter = dot(col, lumaW);
          col = clamp(mix(vec3(lAfter), col, 1.0 + vibBoost), 0.0, 1.0);
          col = pow(col, vec3(1.0 - 0.035 * eAmt));
        }

        // 阶段 3：8 大影院滤镜实时调色 + 强度混合
        if (uFilterId > 0 && uFilterIntensity > 0.005) {
          vec3 filtered = applyFilterColor(col, uFilterId);
          col = mix(col, filtered, uFilterIntensity);
        }

        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
      }
    """

    private val QUAD_VERTICES = floatArrayOf(
      -1f, -1f,
      1f, -1f,
      -1f, 1f,
      1f, 1f
    )

    private val QUAD_TEX_COORDS = floatArrayOf(
      0f, 0f,
      1f, 0f,
      0f, 1f,
      1f, 1f
    )
  }

  private val mainHandler = Handler(Looper.getMainLooper())
  private var glThread: HandlerThread? = null
  private var glHandler: Handler? = null

  private var eglDisplay: EGLDisplay = EGL14.EGL_NO_DISPLAY
  private var eglContext: EGLContext = EGL14.EGL_NO_CONTEXT
  private var eglSurface: EGLSurface = EGL14.EGL_NO_SURFACE
  private var glProgram: Int = 0
  private var externalTexId: Int = 0

  private var decoderSurfaceTexture: SurfaceTexture? = null
  private var decoderSurface: Surface? = null

  private var aPosLoc = -1
  private var aTexLoc = -1
  private var uTexMatrixLoc = -1
  private var uScaleLoc = -1
  private var uTexelStepXLoc = -1
  private var uTexelStepYLoc = -1
  private var uUvMinLoc = -1
  private var uUvMaxLoc = -1
  private var uDebandLoc = -1
  @Volatile private var deband = 0f
  private var uEnhanceStrengthLoc = -1
  private var uFilterIdLoc = -1
  private var uFilterIntensityLoc = -1
  private var uCompareOriginalLoc = -1

  private val vertexBuffer: FloatBuffer = ByteBuffer.allocateDirect(QUAD_VERTICES.size * 4)
    .order(ByteOrder.nativeOrder())
    .asFloatBuffer()
    .apply { put(QUAD_VERTICES); position(0) }

  private val texCoordBuffer: FloatBuffer = ByteBuffer.allocateDirect(QUAD_TEX_COORDS.size * 4)
    .order(ByteOrder.nativeOrder())
    .asFloatBuffer()
    .apply { put(QUAD_TEX_COORDS); position(0) }

  private val stMatrix = FloatArray(16).apply {
    this[0] = 1f; this[5] = 1f; this[10] = 1f; this[15] = 1f
  }

  @Volatile private var viewW: Int = 1
  @Volatile private var viewH: Int = 1
  @Volatile private var videoW: Int = 0
  @Volatile private var videoH: Int = 0
  @Volatile private var videoPar: Float = 1f
  @Volatile private var fitMode: Int = FIT_CONTAIN
  @Volatile private var hasReceivedFrame: Boolean = false
  @Volatile private var released: Boolean = false

  @Volatile private var enhanceEnabled: Boolean = true
  @Volatile private var enhanceStrength: Float = 0.55f
  @Volatile private var filterIndex: Int = FILTER_ORIGINAL
  @Volatile private var filterIntensity: Float = 0.80f
  @Volatile private var compareOriginal: Boolean = false

  init {
    isOpaque = true
    surfaceTextureListener = this
  }

  fun setVideoFormat(width: Int, height: Int, pixelWidthHeightRatio: Float = 1f) {
    if (width <= 0 || height <= 0) return
    videoW = width
    videoH = height
    videoPar = if (pixelWidthHeightRatio.isFinite() && pixelWidthHeightRatio > 0.1f) {
      pixelWidthHeightRatio
    } else {
      1f
    }
    requestRedraw()
  }

  fun setFitMode(mode: Int) {
    fitMode = mode
    requestRedraw()
  }

  fun setDeband(percent: Int) {
    deband = percent.coerceIn(0, 100) / 100f
    requestRedraw()
  }

  fun setVisualEffect(
    enhanceOn: Boolean,
    enhancePct: Int,
    filterId: String,
    filterPct: Int
  ) {
    enhanceEnabled = enhanceOn
    enhanceStrength = (enhancePct.coerceIn(0, 100)) / 100f
    filterIndex = filterIdToIndex(filterId)
    filterIntensity = (filterPct.coerceIn(0, 100)) / 100f
    requestRedraw()
  }

  fun setCompareOriginal(comparing: Boolean) {
    if (compareOriginal != comparing) {
      compareOriginal = comparing
      requestRedraw()
    }
  }

  fun getActiveDecoderSurface(): Surface? = decoderSurface

  fun requestRedraw() {
    glHandler?.post { renderFrame(updateTex = false) }
  }

  /**
   * 直接抓取当前已叠加画质增强与滤镜的视频高清缩略图（全版本 100% 稳定，零 PixelCopy 依赖）
   */
  fun captureCurrentFrameDataUrl(): String? {
    if (!isAvailable || width <= 0 || height <= 0 || !hasReceivedFrame) return null
    return try {
      val targetW = min(480, max(160, width))
      val targetH = max(90, (targetW * height) / max(1, width))
      val bmp = getBitmap(targetW, targetH) ?: return null
      try {
        val pxCenter = bmp.getPixel(targetW / 2, targetH / 2)
        val pxQ1 = bmp.getPixel(targetW / 4, targetH / 4)
        val pxQ3 = bmp.getPixel((targetW * 3) / 4, (targetH * 3) / 4)
        val maxLuma = max(
          ColorSum(pxCenter),
          max(ColorSum(pxQ1), ColorSum(pxQ3))
        )
        if (maxLuma < 12) return null
        val baos = ByteArrayOutputStream()
        bmp.compress(Bitmap.CompressFormat.JPEG, 78, baos)
        val b64 = Base64.encodeToString(baos.toByteArray(), Base64.NO_WRAP)
        "data:image/jpeg;base64,$b64"
      } finally {
        bmp.recycle()
      }
    } catch (_: Throwable) {
      null
    }
  }

  private fun ColorSum(pixel: Int): Int {
    return ((pixel shr 16) and 0xFF) + ((pixel shr 8) and 0xFF) + (pixel and 0xFF)
  }

  fun releaseEngine() {
    released = true
    val h = glHandler
    val t = glThread
    glHandler = null
    glThread = null
    if (h != null && t != null) {
      h.post {
        teardownGlOnThread()
        t.quitSafely()
      }
    } else {
      teardownGlOnThread()
    }
  }

  override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
    if (released) return
    viewW = max(1, width)
    viewH = max(1, height)

    val thread = HandlerThread("CloudGlassGLVideo", Process.THREAD_PRIORITY_DISPLAY).also {
      it.start()
    }
    val handler = Handler(thread.looper)
    glThread = thread
    glHandler = handler

    handler.post {
      val ok = initGlOnThread(surface)
      if (!ok) {
        teardownGlOnThread()
        mainHandler.post { onFallbackRequired() }
        return@post
      }
      val outSurf = decoderSurface
      if (outSurf != null && !released) {
        mainHandler.post {
          if (!released) onDecoderSurfaceReady(outSurf)
        }
      }
      renderClearBlack()
    }
  }

  override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
    viewW = max(1, width)
    viewH = max(1, height)
    glHandler?.post {
      if (eglDisplay != EGL14.EGL_NO_DISPLAY && eglSurface != EGL14.EGL_NO_SURFACE) {
        GLES20.glViewport(0, 0, viewW, viewH)
        renderFrame(updateTex = false)
      }
    }
  }

  override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
    onDecoderSurfaceDestroyed()
    releaseEngine()
    return true
  }

  override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {
    // TextureView frame presented
  }

  private fun initGlOnThread(windowSurfaceTex: SurfaceTexture): Boolean {
    try {
      eglDisplay = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
      if (eglDisplay == EGL14.EGL_NO_DISPLAY) return false
      val version = IntArray(2)
      if (!EGL14.eglInitialize(eglDisplay, version, 0, version, 1)) return false

      val attribList = intArrayOf(
        EGL14.EGL_RED_SIZE, 8,
        EGL14.EGL_GREEN_SIZE, 8,
        EGL14.EGL_BLUE_SIZE, 8,
        EGL14.EGL_ALPHA_SIZE, 8,
        EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
        EGL14.EGL_NONE
      )
      val configs = arrayOfNulls<EGLConfig>(1)
      val numConfigs = IntArray(1)
      if (!EGL14.eglChooseConfig(eglDisplay, attribList, 0, configs, 0, 1, numConfigs, 0) || numConfigs[0] <= 0) {
        return false
      }
      val config = configs[0] ?: return false

      val ctxAttribs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE)
      eglContext = EGL14.eglCreateContext(eglDisplay, config, EGL14.EGL_NO_CONTEXT, ctxAttribs, 0)
      if (eglContext == EGL14.EGL_NO_CONTEXT) return false

      val surfAttribs = intArrayOf(EGL14.EGL_NONE)
      eglSurface = EGL14.eglCreateWindowSurface(eglDisplay, config, windowSurfaceTex, surfAttribs, 0)
      if (eglSurface == EGL14.EGL_NO_SURFACE) return false

      if (!EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)) return false

      glProgram = buildProgram(VERTEX_SHADER, FRAGMENT_SHADER)
      if (glProgram == 0) return false

      aPosLoc = GLES20.glGetAttribLocation(glProgram, "aPosition")
      aTexLoc = GLES20.glGetAttribLocation(glProgram, "aTexCoord")
      uTexMatrixLoc = GLES20.glGetUniformLocation(glProgram, "uTexMatrix")
      uScaleLoc = GLES20.glGetUniformLocation(glProgram, "uScale")
      uTexelStepXLoc = GLES20.glGetUniformLocation(glProgram, "uTexelStepX")
      uTexelStepYLoc = GLES20.glGetUniformLocation(glProgram, "uTexelStepY")
      uUvMinLoc = GLES20.glGetUniformLocation(glProgram, "uUvMin")
      uUvMaxLoc = GLES20.glGetUniformLocation(glProgram, "uUvMax")
      uDebandLoc = GLES20.glGetUniformLocation(glProgram, "uDeband")
      uEnhanceStrengthLoc = GLES20.glGetUniformLocation(glProgram, "uEnhanceStrength")
      uFilterIdLoc = GLES20.glGetUniformLocation(glProgram, "uFilterId")
      uFilterIntensityLoc = GLES20.glGetUniformLocation(glProgram, "uFilterIntensity")
      uCompareOriginalLoc = GLES20.glGetUniformLocation(glProgram, "uCompareOriginal")

      val texIds = IntArray(1)
      GLES20.glGenTextures(1, texIds, 0)
      externalTexId = texIds[0]
      GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, externalTexId)
      GLES20.glTexParameteri(
        GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
        GLES20.GL_TEXTURE_MIN_FILTER,
        GLES20.GL_LINEAR
      )
      GLES20.glTexParameteri(
        GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
        GLES20.GL_TEXTURE_MAG_FILTER,
        GLES20.GL_LINEAR
      )
      GLES20.glTexParameteri(
        GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
        GLES20.GL_TEXTURE_WRAP_S,
        GLES20.GL_CLAMP_TO_EDGE
      )
      GLES20.glTexParameteri(
        GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
        GLES20.GL_TEXTURE_WRAP_T,
        GLES20.GL_CLAMP_TO_EDGE
      )

      val st = SurfaceTexture(externalTexId)
      st.setOnFrameAvailableListener(
        {
          if (!released) {
            renderFrame(updateTex = true)
          }
        },
        glHandler
      )
      decoderSurfaceTexture = st
      decoderSurface = Surface(st)
      GLES20.glViewport(0, 0, viewW, viewH)
      return true
    } catch (e: Throwable) {
      Log.w(TAG, "EGL/OpenGL 初始化失败，降级普通画布: ${e.message}")
      return false
    }
  }

  private fun renderClearBlack() {
    if (eglDisplay == EGL14.EGL_NO_DISPLAY || eglSurface == EGL14.EGL_NO_SURFACE) return
    GLES20.glViewport(0, 0, viewW, viewH)
    GLES20.glClearColor(0f, 0f, 0f, 1f)
    GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
    EGL14.eglSwapBuffers(eglDisplay, eglSurface)
  }

  private fun renderFrame(updateTex: Boolean) {
    if (released || eglDisplay == EGL14.EGL_NO_DISPLAY || eglSurface == EGL14.EGL_NO_SURFACE || glProgram == 0) {
      return
    }
    val st = decoderSurfaceTexture ?: return
    if (updateTex) {
      try {
        st.updateTexImage()
        st.getTransformMatrix(stMatrix)
        hasReceivedFrame = true
      } catch (_: Throwable) {
        return
      }
    }
    if (!hasReceivedFrame) {
      renderClearBlack()
      return
    }

    GLES20.glViewport(0, 0, viewW, viewH)
    GLES20.glClearColor(0f, 0f, 0f, 1f)
    GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)

    GLES20.glUseProgram(glProgram)

    // 计算精确宽高比缩放矩阵 (FIT / COVER / FILL)
    var sx = 1f
    var sy = 1f
    if (videoW > 0 && videoH > 0 && viewW > 0 && viewH > 0 && fitMode != FIT_FILL) {
      val videoAspect = (videoW.toFloat() * videoPar) / videoH.toFloat()
      val viewAspect = viewW.toFloat() / viewH.toFloat()
      if (fitMode == FIT_CONTAIN) {
        if (videoAspect > viewAspect) {
          sy = viewAspect / videoAspect
        } else {
          sx = videoAspect / viewAspect
        }
      } else if (fitMode == FIT_COVER) {
        if (videoAspect > viewAspect) {
          sx = videoAspect / viewAspect
        } else {
          sy = viewAspect / videoAspect
        }
      }
    }

    // 推算变换后有效 UV 边界与单像素精确步长（完全自适应硬解步幅裁剪与旋转矩阵，杜绝绿边）
    val u0 = stMatrix[12]
    val v0 = stMatrix[13]
    val u1 = stMatrix[0] + stMatrix[12]
    val v1 = stMatrix[1] + stMatrix[13]
    val u2 = stMatrix[4] + stMatrix[12]
    val v2 = stMatrix[5] + stMatrix[13]
    val u3 = stMatrix[0] + stMatrix[4] + stMatrix[12]
    val v3 = stMatrix[1] + stMatrix[5] + stMatrix[13]

    val minU = min(min(u0, u1), min(u2, u3))
    val maxU = max(max(u0, u1), max(u2, u3))
    val minV = min(min(v0, v1), min(v2, v3))
    val maxV = max(max(v0, v1), max(v2, v3))

    val effW = max(1, if (videoW > 0) videoW else viewW).toFloat()
    val effH = max(1, if (videoH > 0) videoH else viewH).toFloat()
    val stepXx = stMatrix[0] / effW
    val stepXy = stMatrix[1] / effW
    val stepYx = stMatrix[4] / effH
    val stepYy = stMatrix[5] / effH
    // 略微向内收缩半像素，避免采样到硬件编码对齐填充边
    val padU = max(abs(stepXx), abs(stepYx)) * 0.55f
    val padV = max(abs(stepXy), abs(stepYy)) * 0.55f
    val safeMinU = min(maxU, minU + padU)
    val safeMaxU = max(minU, maxU - padU)
    val safeMinV = min(maxV, minV + padV)
    val safeMaxV = max(minV, maxV - padV)

    GLES20.glActiveTexture(GLES20.GL_TEXTURE0)
    GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, externalTexId)

    GLES20.glUniformMatrix4fv(uTexMatrixLoc, 1, false, stMatrix, 0)
    GLES20.glUniform2f(uScaleLoc, sx, sy)
    GLES20.glUniform2f(uTexelStepXLoc, stepXx, stepXy)
    GLES20.glUniform2f(uTexelStepYLoc, stepYx, stepYy)
    GLES20.glUniform2f(uUvMinLoc, safeMinU, safeMinV)
    GLES20.glUniform2f(uUvMaxLoc, safeMaxU, safeMaxV)
    GLES20.glUniform1f(uDebandLoc, deband)
    GLES20.glUniform1f(uEnhanceStrengthLoc, if (enhanceEnabled) enhanceStrength else 0f)
    GLES20.glUniform1i(uFilterIdLoc, filterIndex)
    GLES20.glUniform1f(uFilterIntensityLoc, filterIntensity)
    GLES20.glUniform1f(uCompareOriginalLoc, if (compareOriginal) 1f else 0f)

    vertexBuffer.position(0)
    GLES20.glEnableVertexAttribArray(aPosLoc)
    GLES20.glVertexAttribPointer(aPosLoc, 2, GLES20.GL_FLOAT, false, 0, vertexBuffer)

    texCoordBuffer.position(0)
    GLES20.glEnableVertexAttribArray(aTexLoc)
    GLES20.glVertexAttribPointer(aTexLoc, 2, GLES20.GL_FLOAT, false, 0, texCoordBuffer)

    GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)

    GLES20.glDisableVertexAttribArray(aPosLoc)
    GLES20.glDisableVertexAttribArray(aTexLoc)

    EGL14.eglSwapBuffers(eglDisplay, eglSurface)
  }

  private fun teardownGlOnThread() {
    runCatching {
      decoderSurfaceTexture?.setOnFrameAvailableListener(null)
    }
    runCatching { decoderSurface?.release() }
    runCatching { decoderSurfaceTexture?.release() }
    decoderSurface = null
    decoderSurfaceTexture = null

    if (externalTexId != 0) {
      runCatching { GLES20.glDeleteTextures(1, intArrayOf(externalTexId), 0) }
      externalTexId = 0
    }
    if (glProgram != 0) {
      runCatching { GLES20.glDeleteProgram(glProgram) }
      glProgram = 0
    }
    if (eglDisplay != EGL14.EGL_NO_DISPLAY) {
      runCatching {
        EGL14.eglMakeCurrent(
          eglDisplay,
          EGL14.EGL_NO_SURFACE,
          EGL14.EGL_NO_SURFACE,
          EGL14.EGL_NO_CONTEXT
        )
        if (eglSurface != EGL14.EGL_NO_SURFACE) {
          EGL14.eglDestroySurface(eglDisplay, eglSurface)
        }
        if (eglContext != EGL14.EGL_NO_CONTEXT) {
          EGL14.eglDestroyContext(eglDisplay, eglContext)
        }
        EGL14.eglTerminate(eglDisplay)
      }
    }
    eglSurface = EGL14.EGL_NO_SURFACE
    eglContext = EGL14.EGL_NO_CONTEXT
    eglDisplay = EGL14.EGL_NO_DISPLAY
    hasReceivedFrame = false
  }

  private fun buildProgram(vertexSrc: String, fragmentSrc: String): Int {
    val vs = compileShader(GLES20.GL_VERTEX_SHADER, vertexSrc)
    if (vs == 0) return 0
    val fs = compileShader(GLES20.GL_FRAGMENT_SHADER, fragmentSrc)
    if (fs == 0) {
      GLES20.glDeleteShader(vs)
      return 0
    }
    val program = GLES20.glCreateProgram()
    GLES20.glAttachShader(program, vs)
    GLES20.glAttachShader(program, fs)
    GLES20.glLinkProgram(program)
    val linkStatus = IntArray(1)
    GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, linkStatus, 0)
    GLES20.glDeleteShader(vs)
    GLES20.glDeleteShader(fs)
    if (linkStatus[0] != GLES20.GL_TRUE) {
      Log.e(TAG, "GL Program link failed: ${GLES20.glGetProgramInfoLog(program)}")
      GLES20.glDeleteProgram(program)
      return 0
    }
    return program
  }

  private fun compileShader(type: Int, src: String): Int {
    val shader = GLES20.glCreateShader(type)
    GLES20.glShaderSource(shader, src)
    GLES20.glCompileShader(shader)
    val status = IntArray(1)
    GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, status, 0)
    if (status[0] != GLES20.GL_TRUE) {
      Log.e(TAG, "GL Shader compile failed: ${GLES20.glGetShaderInfoLog(shader)}")
      GLES20.glDeleteShader(shader)
      return 0
    }
    return shader
  }
}
