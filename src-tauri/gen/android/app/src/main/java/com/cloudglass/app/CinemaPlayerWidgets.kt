package com.cloudglass.app

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorMatrix
import android.graphics.ColorMatrixColorFilter
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RadialGradient
import android.graphics.RectF
import android.graphics.Shader
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.util.TypedValue
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.animation.DecelerateInterpolator
import kotlin.math.max
import kotlin.math.min

/**
 * Pure Cloud 影院级高定自绘控件与矢量图标库（零粗糙默认系统 SeekBar / 零 Unicode 占位图标）
 */

/**
 * 1. 高定纤细流光视频进度条（120Hz 物理弹性展开）：
 * - 默认状态：3dp 纤细圆角暗透轨道 + 柔白缓冲条 + 纯白/微金质感已播条 + 10dp 带微光圆润白点；
 * - 按住拖拽：120Hz 平滑展开至 5.5dp 轨道与 15dp 发光圆点，超大垂直触摸热区（36dp）极其跟手。
 */
class CinemaSeekBar(context: Context, private val accent: Int = Color.WHITE) : View(context) {

  interface OnSeekListener {
    fun onSeekStart()
    fun onSeekChanged(progress: Float, fromUser: Boolean)
    fun onSeekStop(progress: Float)
  }

  private val density = context.resources.displayMetrics.density
  private fun dpF(v: Float) = v * density

  private var progress: Float = 0f // 0..1
  private var buffered: Float = 0f // 0..1
  private var isDragging: Boolean = false
  private var expandFactor: Float = 0f // 0=idle, 1=dragging
  private var expandAnim: ValueAnimator? = null
  var listener: OnSeekListener? = null

  private val trackPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = Color.parseColor("#3DFFFFFF")
  }
  private val bufferPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = Color.parseColor("#66FFFFFF")
  }
  private val activePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
  }
  private val thumbGlowPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = Color.parseColor("#4DFFFFFF")
  }
  private val thumbPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = Color.WHITE
  }
  private val trackRect = RectF()
  private var lastGradW = -1f

  fun setProgressRatio(p: Float) {
    if (isDragging) return
    val clamped = p.coerceIn(0f, 1f)
    if (kotlin.math.abs(clamped - progress) > 0.0002f) {
      progress = clamped
      invalidate()
    }
  }

  fun setBufferedRatio(b: Float) {
    val clamped = b.coerceIn(0f, 1f)
    if (kotlin.math.abs(clamped - buffered) > 0.001f) {
      buffered = clamped
      invalidate()
    }
  }

  fun isUserDragging(): Boolean = isDragging

  private fun animateExpand(toExpanded: Boolean) {
    expandAnim?.cancel()
    val target = if (toExpanded) 1f else 0f
    expandAnim = ValueAnimator.ofFloat(expandFactor, target).apply {
      duration = if (toExpanded) 130L else 180L
      interpolator = DecelerateInterpolator()
      addUpdateListener {
        expandFactor = it.animatedValue as Float
        invalidate()
      }
      start()
    }
  }

  override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
    val minH = dpF(34f).toInt()
    val w = resolveSize(dpF(200f).toInt(), widthMeasureSpec)
    val h = resolveSize(minH, heightMeasureSpec)
    setMeasuredDimension(w, h)
  }

  override fun onDraw(canvas: Canvas) {
    super.onDraw(canvas)
    val padX = dpF(9f)
    val left = padX
    val right = (width - padX).coerceAtLeast(left + 1f)
    val span = right - left
    val cy = height * 0.5f

    val trackH = dpF(2.8f + 2.6f * expandFactor)
    val halfH = trackH * 0.5f
    val radius = halfH

    if (lastGradW != span) {
      lastGradW = span
      activePaint.shader = LinearGradient(
        left, 0f, right, 0f,
        intArrayOf(accent, Color.WHITE),
        null,
        Shader.TileMode.CLAMP
      )
    }

    // 1. 底轨
    trackRect.set(left, cy - halfH, right, cy + halfH)
    canvas.drawRoundRect(trackRect, radius, radius, trackPaint)

    // 2. 缓冲轨
    if (buffered > 0.001f) {
      val bx = left + span * buffered
      trackRect.set(left, cy - halfH, bx, cy + halfH)
      canvas.drawRoundRect(trackRect, radius, radius, bufferPaint)
    }

    // 3. 已播进度轨
    val px = left + span * progress
    if (progress > 0.0005f) {
      trackRect.set(left, cy - halfH, max(left + trackH, px), cy + halfH)
      canvas.drawRoundRect(trackRect, radius, radius, activePaint)
    }

    // 4. 滑块外微光 + 纯白圆点
    val thumbR = dpF(4.8f + 2.6f * expandFactor)
    val glowR = thumbR + dpF(2.6f + 2.4f * expandFactor)
    canvas.drawCircle(px, cy, glowR, thumbGlowPaint)
    canvas.drawCircle(px, cy, thumbR, thumbPaint)
  }

  override fun onTouchEvent(event: MotionEvent): Boolean {
    if (!isEnabled && !isDragging) return false
    val padX = dpF(9f)
    val span = max(1f, width - padX * 2f)
    val ratio = ((event.x - padX) / span).coerceIn(0f, 1f)

    when (event.actionMasked) {
      MotionEvent.ACTION_DOWN -> {
        parent?.requestDisallowInterceptTouchEvent(true)
        isDragging = true
        progress = ratio
        animateExpand(true)
        performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
        listener?.onSeekStart()
        listener?.onSeekChanged(progress, true)
        invalidate()
        return true
      }
      MotionEvent.ACTION_MOVE -> {
        if (isDragging) {
          progress = ratio
          listener?.onSeekChanged(progress, true)
          invalidate()
        }
        return true
      }
      MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
        if (isDragging) {
          isDragging = false
          progress = ratio
          animateExpand(false)
          listener?.onSeekStop(progress)
          invalidate()
        }
        parent?.requestDisallowInterceptTouchEvent(false)
        return true
      }
    }
    return super.onTouchEvent(event)
  }
}

/**
 * 2. 抽屉内高定暗金精调滑块（用于 清晰锐化强度 / 响度增益 100%~200% / 滤镜强度）
 */
class CinemaMiniSlider(context: Context, accent: Int, track: Int) : View(context) {
  private val density = context.resources.displayMetrics.density
  private fun dpF(v: Float) = v * density

  private var ratio: Float = 0.5f
  private var dragging: Boolean = false
  var onChanged: ((Float, Boolean) -> Unit)? = null

  private val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    color = track
  }
  private val fgPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    color = accent
  }
  private val thumbPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    color = Color.WHITE
  }
  private val thumbRingPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    color = androidx.core.graphics.ColorUtils.setAlphaComponent(accent, 85)
  }
  private val rect = RectF()

  fun setRatio(r: Float) {
    if (dragging) return
    ratio = r.coerceIn(0f, 1f)
    invalidate()
  }

  override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
    val w = resolveSize(dpF(180f).toInt(), widthMeasureSpec)
    val h = resolveSize(dpF(30f).toInt(), heightMeasureSpec)
    setMeasuredDimension(w, h)
  }

  override fun onDraw(canvas: Canvas) {
    super.onDraw(canvas)
    val pad = dpF(8f)
    val left = pad
    val right = max(left + 1f, width - pad)
    val span = right - left
    val cy = height * 0.5f
    val hh = dpF(if (dragging) 2.2f else 1.7f)

    rect.set(left, cy - hh, right, cy + hh)
    canvas.drawRoundRect(rect, hh, hh, bgPaint)

    val px = left + span * ratio
    rect.set(left, cy - hh, max(left + hh * 2f, px), cy + hh)
    canvas.drawRoundRect(rect, hh, hh, fgPaint)

    val tr = dpF(if (dragging) 6.5f else 5.2f)
    canvas.drawCircle(px, cy, tr + dpF(2.5f), thumbRingPaint)
    canvas.drawCircle(px, cy, tr, thumbPaint)
  }

  override fun onTouchEvent(event: MotionEvent): Boolean {
    val pad = dpF(8f)
    val span = max(1f, width - pad * 2f)
    val r = ((event.x - pad) / span).coerceIn(0f, 1f)
    when (event.actionMasked) {
      MotionEvent.ACTION_DOWN -> {
        parent?.requestDisallowInterceptTouchEvent(true)
        dragging = true
        ratio = r
        onChanged?.invoke(ratio, false)
        invalidate()
        return true
      }
      MotionEvent.ACTION_MOVE -> {
        ratio = r
        onChanged?.invoke(ratio, false)
        invalidate()
        return true
      }
      MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
        dragging = false
        ratio = r
        onChanged?.invoke(ratio, true)
        invalidate()
        parent?.requestDisallowInterceptTouchEvent(false)
        return true
      }
    }
    return super.onTouchEvent(event)
  }
}

/**
 * 3. 全矢量抗锯齿高定图标 View（彻底取代粗糙 Unicode 字符）
 */
enum class CinemaIcon {
  BACK, PLAY, PAUSE, PREV, NEXT, LOCK, UNLOCK,
  ROTATE, FIT, EXTERNAL, CLOSE, COMPARE, AUDIO_TRACK,
  SUN, VOLUME, FAST_FORWARD, FAST_REWIND,
  SFX_VOCAL, SFX_SURROUND, SFX_BASS, SFX_EAR, SFX_TEXTURE, SFX_LIVE, SFX_STANDARD
}

class CinemaVectorIconView(
  context: Context,
  iconType: CinemaIcon,
  color: Int = Color.WHITE
) : View(context) {

  private var icon: CinemaIcon = iconType
  private var iconColor: Int = color
  private val density = context.resources.displayMetrics.density

  private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.STROKE
    strokeCap = Paint.Cap.ROUND
    strokeJoin = Paint.Join.ROUND
    this.color = color
  }

  private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    this.color = color
  }

  private val path = Path()
  private val rectF = RectF()

  fun setIcon(next: CinemaIcon) {
    if (icon != next) {
      icon = next
      invalidate()
    }
  }

  fun setIconColor(nextColor: Int) {
    if (iconColor != nextColor) {
      iconColor = nextColor
      strokePaint.color = nextColor
      fillPaint.color = nextColor
      invalidate()
    }
  }

  override fun onDraw(canvas: Canvas) {
    super.onDraw(canvas)
    val w = width.toFloat()
    val h = height.toFloat()
    val size = min(w, h)
    if (size <= 2f) return
    val cx = w * 0.5f
    val cy = h * 0.5f
    val u = size / 24f // 统一 24x24 矢量网格坐标系

    strokePaint.color = iconColor
    fillPaint.color = iconColor
    strokePaint.strokeWidth = max(1.35f * density, 1.85f * u)

    canvas.save()
    canvas.translate(cx - 12f * u, cy - 12f * u)
    path.reset()

    when (icon) {
      CinemaIcon.BACK -> {
        path.moveTo(15f * u, 5.5f * u)
        path.lineTo(8.5f * u, 12f * u)
        path.lineTo(15f * u, 18.5f * u)
        canvas.drawPath(path, strokePaint)
      }
      CinemaIcon.CLOSE -> {
        path.moveTo(6.5f * u, 6.5f * u)
        path.lineTo(17.5f * u, 17.5f * u)
        path.moveTo(17.5f * u, 6.5f * u)
        path.lineTo(6.5f * u, 17.5f * u)
        canvas.drawPath(path, strokePaint)
      }
      CinemaIcon.PLAY -> {
        path.moveTo(8f * u, 5.4f * u)
        path.lineTo(19f * u, 12f * u)
        path.lineTo(8f * u, 18.6f * u)
        path.close()
        canvas.drawPath(path, fillPaint)
      }
      CinemaIcon.PAUSE -> {
        rectF.set(6.8f * u, 5.4f * u, 10.4f * u, 18.6f * u)
        canvas.drawRoundRect(rectF, 1.2f * u, 1.2f * u, fillPaint)
        rectF.set(13.6f * u, 5.4f * u, 17.2f * u, 18.6f * u)
        canvas.drawRoundRect(rectF, 1.2f * u, 1.2f * u, fillPaint)
      }
      CinemaIcon.PREV -> {
        rectF.set(5.5f * u, 6.2f * u, 7.7f * u, 17.8f * u)
        canvas.drawRoundRect(rectF, 1f * u, 1f * u, fillPaint)
        path.moveTo(18f * u, 6.4f * u)
        path.lineTo(9.4f * u, 12f * u)
        path.lineTo(18f * u, 17.6f * u)
        path.close()
        canvas.drawPath(path, fillPaint)
      }
      CinemaIcon.NEXT -> {
        path.moveTo(6f * u, 6.4f * u)
        path.lineTo(14.6f * u, 12f * u)
        path.lineTo(6f * u, 17.6f * u)
        path.close()
        canvas.drawPath(path, fillPaint)
        rectF.set(16.3f * u, 6.2f * u, 18.5f * u, 17.8f * u)
        canvas.drawRoundRect(rectF, 1f * u, 1f * u, fillPaint)
      }
      CinemaIcon.LOCK -> {
        rectF.set(6f * u, 11f * u, 18f * u, 19.5f * u)
        canvas.drawRoundRect(rectF, 2.2f * u, 2.2f * u, strokePaint)
        rectF.set(8.5f * u, 5f * u, 15.5f * u, 12.5f * u)
        canvas.drawArc(rectF, 180f, 180f, false, strokePaint)
        canvas.drawLine(8.5f * u, 8.8f * u, 8.5f * u, 11f * u, strokePaint)
        canvas.drawLine(15.5f * u, 8.8f * u, 15.5f * u, 11f * u, strokePaint)
        canvas.drawCircle(12f * u, 15.2f * u, 1.3f * u, fillPaint)
      }
      CinemaIcon.UNLOCK -> {
        rectF.set(6f * u, 11f * u, 18f * u, 19.5f * u)
        canvas.drawRoundRect(rectF, 2.2f * u, 2.2f * u, strokePaint)
        rectF.set(8.5f * u, 5f * u, 15.5f * u, 12.5f * u)
        canvas.drawArc(rectF, 180f, 130f, false, strokePaint)
        canvas.drawLine(8.5f * u, 8.8f * u, 8.5f * u, 11f * u, strokePaint)
        canvas.drawCircle(12f * u, 15.2f * u, 1.3f * u, fillPaint)
      }
      CinemaIcon.ROTATE -> {
        // 全屏/横竖屏四角展开图标
        path.moveTo(4.5f * u, 9f * u); path.lineTo(4.5f * u, 5f * u); path.lineTo(8.5f * u, 5f * u)
        path.moveTo(15.5f * u, 5f * u); path.lineTo(19.5f * u, 5f * u); path.lineTo(19.5f * u, 9f * u)
        path.moveTo(4.5f * u, 15f * u); path.lineTo(4.5f * u, 19f * u); path.lineTo(8.5f * u, 19f * u)
        path.moveTo(15.5f * u, 19f * u); path.lineTo(19.5f * u, 19f * u); path.lineTo(19.5f * u, 15f * u)
        canvas.drawPath(path, strokePaint)
      }
      CinemaIcon.FIT -> {
        rectF.set(4f * u, 6.2f * u, 20f * u, 17.8f * u)
        canvas.drawRoundRect(rectF, 2f * u, 2f * u, strokePaint)
        rectF.set(7.5f * u, 9.2f * u, 16.5f * u, 14.8f * u)
        canvas.drawRoundRect(rectF, 1f * u, 1f * u, strokePaint)
      }
      CinemaIcon.EXTERNAL -> {
        path.moveTo(14f * u, 5f * u); path.lineTo(19f * u, 5f * u); path.lineTo(19f * u, 10f * u)
        path.moveTo(11f * u, 13f * u); path.lineTo(19f * u, 5f * u)
        path.moveTo(18f * u, 13.5f * u); path.lineTo(18f * u, 18f * u)
        path.quadTo(18f * u, 19f * u, 17f * u, 19f * u)
        path.lineTo(6f * u, 19f * u)
        path.quadTo(5f * u, 19f * u, 5f * u, 18f * u)
        path.lineTo(5f * u, 7f * u)
        path.quadTo(5f * u, 6f * u, 6f * u, 6f * u)
        path.lineTo(10.5f * u, 6f * u)
        canvas.drawPath(path, strokePaint)
      }
      CinemaIcon.COMPARE -> {
        rectF.set(4.5f * u, 5.5f * u, 19.5f * u, 18.5f * u)
        canvas.drawRoundRect(rectF, 2.2f * u, 2.2f * u, strokePaint)
        canvas.drawLine(12f * u, 3.8f * u, 12f * u, 20.2f * u, strokePaint)
        rectF.set(6.5f * u, 7.5f * u, 10.6f * u, 16.5f * u)
        canvas.drawRoundRect(rectF, 1f * u, 1f * u, fillPaint)
      }
      CinemaIcon.AUDIO_TRACK -> {
        canvas.drawLine(5f * u, 10f * u, 5f * u, 14f * u, strokePaint)
        canvas.drawLine(9f * u, 7f * u, 9f * u, 17f * u, strokePaint)
        canvas.drawLine(13f * u, 5f * u, 13f * u, 19f * u, strokePaint)
        canvas.drawLine(17f * u, 8f * u, 17f * u, 16f * u, strokePaint)
        canvas.drawLine(20.5f * u, 10.5f * u, 20.5f * u, 13.5f * u, strokePaint)
      }
      CinemaIcon.SUN -> {
        canvas.drawCircle(12f * u, 12f * u, 4.2f * u, strokePaint)
        for (i in 0 until 8) {
          val rad = Math.toRadians(i * 45.0)
          val x1 = 12f * u + kotlin.math.cos(rad).toFloat() * 6.8f * u
          val y1 = 12f * u + kotlin.math.sin(rad).toFloat() * 6.8f * u
          val x2 = 12f * u + kotlin.math.cos(rad).toFloat() * 9.0f * u
          val y2 = 12f * u + kotlin.math.sin(rad).toFloat() * 9.0f * u
          canvas.drawLine(x1, y1, x2, y2, strokePaint)
        }
      }
      CinemaIcon.VOLUME -> {
        path.moveTo(4.5f * u, 9.5f * u)
        path.lineTo(8.5f * u, 9.5f * u)
        path.lineTo(13f * u, 5.8f * u)
        path.lineTo(13f * u, 18.2f * u)
        path.lineTo(8.5f * u, 14.5f * u)
        path.lineTo(4.5f * u, 14.5f * u)
        path.close()
        canvas.drawPath(path, fillPaint)
        rectF.set(13.5f * u, 8.2f * u, 17.8f * u, 15.8f * u)
        canvas.drawArc(rectF, -48f, 96f, false, strokePaint)
        rectF.set(15.2f * u, 5.5f * u, 20.8f * u, 18.5f * u)
        canvas.drawArc(rectF, -50f, 100f, false, strokePaint)
      }
      CinemaIcon.FAST_FORWARD -> {
        path.moveTo(4.5f * u, 6.8f * u); path.lineTo(12f * u, 12f * u); path.lineTo(4.5f * u, 17.2f * u); path.close()
        path.moveTo(12.2f * u, 6.8f * u); path.lineTo(19.7f * u, 12f * u); path.lineTo(12.2f * u, 17.2f * u); path.close()
        canvas.drawPath(path, fillPaint)
      }
      CinemaIcon.FAST_REWIND -> {
        path.moveTo(19.5f * u, 6.8f * u); path.lineTo(12f * u, 12f * u); path.lineTo(19.5f * u, 17.2f * u); path.close()
        path.moveTo(11.8f * u, 6.8f * u); path.lineTo(4.3f * u, 12f * u); path.lineTo(11.8f * u, 17.2f * u); path.close()
        canvas.drawPath(path, fillPaint)
      }
      // 7 大夸克音效专属矢量图标
      CinemaIcon.SFX_VOCAL -> {
        canvas.drawCircle(9.5f * u, 8.2f * u, 3.0f * u, strokePaint)
        path.moveTo(4.5f * u, 18.5f * u)
        path.quadTo(4.5f * u, 13.8f * u, 9.5f * u, 13.8f * u)
        path.quadTo(14.5f * u, 13.8f * u, 14.5f * u, 18.5f * u)
        canvas.drawPath(path, strokePaint)
        rectF.set(14.5f * u, 6.5f * u, 18.2f * u, 11.5f * u)
        canvas.drawArc(rectF, -45f, 90f, false, strokePaint)
        rectF.set(15.5f * u, 4.5f * u, 20.8f * u, 13.5f * u)
        canvas.drawArc(rectF, -48f, 96f, false, strokePaint)
      }
      CinemaIcon.SFX_SURROUND -> {
        canvas.drawCircle(9.2f * u, 12f * u, 5.2f * u, strokePaint)
        canvas.drawCircle(14.8f * u, 12f * u, 5.2f * u, strokePaint)
        canvas.drawCircle(9.2f * u, 12f * u, 1.8f * u, strokePaint)
        canvas.drawCircle(14.8f * u, 12f * u, 1.8f * u, strokePaint)
      }
      CinemaIcon.SFX_BASS -> {
        rectF.set(6.2f * u, 4.2f * u, 17.8f * u, 19.8f * u)
        canvas.drawRoundRect(rectF, 2.2f * u, 2.2f * u, strokePaint)
        canvas.drawCircle(12f * u, 8.2f * u, 1.3f * u, fillPaint)
        canvas.drawCircle(12f * u, 14.5f * u, 3.2f * u, strokePaint)
        canvas.drawCircle(12f * u, 14.5f * u, 1.0f * u, fillPaint)
      }
      CinemaIcon.SFX_EAR -> {
        rectF.set(6.8f * u, 4.5f * u, 17.2f * u, 15f * u)
        canvas.drawArc(rectF, 180f, 220f, false, strokePaint)
        path.moveTo(15.8f * u, 13.2f * u)
        path.quadTo(12.2f * u, 15.2f * u, 12.2f * u, 18.0f * u)
        path.quadTo(12.2f * u, 20.0f * u, 9.6f * u, 19.6f * u)
        path.quadTo(7.5f * u, 19.2f * u, 7.6f * u, 17.2f * u)
        canvas.drawPath(path, strokePaint)
        rectF.set(9.5f * u, 7.8f * u, 14.5f * u, 12.8f * u)
        canvas.drawArc(rectF, 190f, 170f, false, strokePaint)
      }
      CinemaIcon.SFX_TEXTURE -> {
        val cols = floatArrayOf(6f, 9f, 12f, 15f, 18f)
        val heights = floatArrayOf(5f, 9f, 13f, 8f, 6f)
        for (i in cols.indices) {
          val x = cols[i] * u
          val hBar = heights[i] * u
          canvas.drawLine(x, 18.5f * u, x, 18.5f * u - hBar, strokePaint)
        }
      }
      CinemaIcon.SFX_LIVE -> {
        canvas.drawCircle(14.5f * u, 8.5f * u, 3.4f * u, strokePaint)
        path.moveTo(12.2f * u, 11f * u)
        path.lineTo(6.8f * u, 17.8f * u)
        path.lineTo(8.5f * u, 19.2f * u)
        path.lineTo(14.0f * u, 12.4f * u)
        canvas.drawPath(path, strokePaint)
        canvas.drawLine(5f * u, 19.2f * u, 7.5f * u, 17.2f * u, strokePaint)
      }
      CinemaIcon.SFX_STANDARD -> {
        canvas.drawLine(5.5f * u, 10.5f * u, 5.5f * u, 13.5f * u, strokePaint)
        canvas.drawLine(8.8f * u, 7.5f * u, 8.8f * u, 16.5f * u, strokePaint)
        canvas.drawLine(12f * u, 5.0f * u, 12f * u, 19.0f * u, strokePaint)
        canvas.drawLine(15.2f * u, 7.5f * u, 15.2f * u, 16.5f * u, strokePaint)
        canvas.drawLine(18.5f * u, 10.5f * u, 18.5f * u, 13.5f * u, strokePaint)
      }
    }
    canvas.restore()
  }
}

/**
 * 4. 夸克风格卡片选中角标绘制器（右下角精致微圆角三角斜切 + 清晰白/金勾）
 */
class CornerSelectCardDrawable(
  private val fillColor: Int,
  private val strokeColor: Int,
  private val strokeWidthPx: Float,
  private val cornerRadiusPx: Float,
  private val showCheckBadge: Boolean,
  private val badgeColor: Int,
  private val checkColor: Int
) : Drawable() {

  private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = fillColor
  }
  private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.STROKE
    color = strokeColor
    strokeWidth = strokeWidthPx
  }
  private val badgePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.FILL
    color = badgeColor
  }
  private val checkPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
    style = Paint.Style.STROKE
    strokeCap = Paint.Cap.ROUND
    strokeJoin = Paint.Join.ROUND
    color = checkColor
    strokeWidth = max(2.2f, strokeWidthPx * 1.45f)
  }
  private val rect = RectF()
  private val clipPath = Path()
  private val badgePath = Path()
  private val checkPath = Path()

  override fun draw(canvas: Canvas) {
    val b = bounds
    if (b.width() <= 0 || b.height() <= 0) return
    val inset = strokeWidthPx * 0.5f
    rect.set(b.left + inset, b.top + inset, b.right - inset, b.bottom - inset)

    canvas.drawRoundRect(rect, cornerRadiusPx, cornerRadiusPx, fillPaint)

    if (showCheckBadge) {
      canvas.save()
      clipPath.reset()
      clipPath.addRoundRect(rect, cornerRadiusPx, cornerRadiusPx, Path.Direction.CW)
      canvas.clipPath(clipPath)

      val bw = min(b.width() * 0.28f, cornerRadiusPx * 2.15f)
      val bh = bw * 0.85f
      badgePath.reset()
      badgePath.moveTo(b.right.toFloat(), b.bottom - bh)
      badgePath.lineTo(b.right.toFloat(), b.bottom.toFloat())
      badgePath.lineTo(b.right - bw, b.bottom.toFloat())
      badgePath.close()
      canvas.drawPath(badgePath, badgePaint)

      // 小勾
      val cx = b.right - bw * 0.36f
      val cy = b.bottom - bh * 0.34f
      val s = bw * 0.16f
      checkPath.reset()
      checkPath.moveTo(cx - s * 1.1f, cy - s * 0.05f)
      checkPath.lineTo(cx - s * 0.25f, cy + s * 0.85f)
      checkPath.lineTo(cx + s * 1.25f, cy - s * 0.85f)
      canvas.drawPath(checkPath, checkPaint)
      canvas.restore()
    }

    if (strokeWidthPx > 0f) {
      canvas.drawRoundRect(rect, cornerRadiusPx, cornerRadiusPx, strokePaint)
    }
  }

  override fun setAlpha(alpha: Int) {
    fillPaint.alpha = alpha
    strokePaint.alpha = alpha
  }

  override fun setColorFilter(colorFilter: android.graphics.ColorFilter?) {
    fillPaint.colorFilter = colorFilter
  }

  @Deprecated("Deprecated in Java")
  override fun getOpacity(): Int = android.graphics.PixelFormat.TRANSLUCENT
}

/**
 * 5. 离线高清阿尔卑斯山谷红顶木屋风景滤镜预览生成器（零网络请求、100% 与 GLSL 8 大滤镜风格同步）
 */
object FilterThumbGenerator {
  private var baseBitmap: Bitmap? = null
  private val filteredCache = HashMap<String, Bitmap>()

  private fun getBaseLandscape(): Bitmap {
    baseBitmap?.takeIf { !it.isRecycled }?.let { return it }

    val w = 320
    val h = 176
    val bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
    val c = Canvas(bmp)
    val p = Paint(Paint.ANTI_ALIAS_FLAG)

    // 1. 晴空渐变
    p.shader = LinearGradient(
      0f, 0f, 0f, h * 0.72f,
      intArrayOf(Color.parseColor("#3E8CE0"), Color.parseColor("#8BC5F5"), Color.parseColor("#E6F2FE")),
      floatArrayOf(0f, 0.56f, 1f),
      Shader.TileMode.CLAMP
    )
    c.drawRect(0f, 0f, w.toFloat(), h.toFloat(), p)

    // 2. 日光柔晕
    p.shader = RadialGradient(
      248f, 34f, 68f,
      intArrayOf(Color.parseColor("#F5FFF6D6"), Color.parseColor("#00FDE08B")),
      null,
      Shader.TileMode.CLAMP
    )
    c.drawCircle(248f, 34f, 68f, p)

    // 3. 远景阿尔卑斯雪峰
    val farMt = Path().apply {
      moveTo(0f, 94f); lineTo(42f, 52f); lineTo(88f, 77f); lineTo(142f, 34f)
      lineTo(196f, 66f); lineTo(248f, 24f); lineTo(296f, 56f); lineTo(320f, 42f)
      lineTo(320f, 124f); lineTo(0f, 124f); close()
    }
    p.shader = LinearGradient(
      0f, 24f, 0f, 124f,
      intArrayOf(Color.parseColor("#F7F3EA"), Color.parseColor("#C7B596"), Color.parseColor("#7A8A9D")),
      floatArrayOf(0f, 0.42f, 1f),
      Shader.TileMode.CLAMP
    )
    c.drawPath(farMt, p)

    // 山顶积雪高光
    p.shader = null
    p.color = Color.parseColor("#E2FFFDF7")
    val snow = Path().apply {
      moveTo(126f, 47f); lineTo(142f, 34f); lineTo(158f, 48f); lineTo(146f, 46f); lineTo(139f, 53f); close()
      moveTo(230f, 38f); lineTo(248f, 24f); lineTo(266f, 39f); lineTo(253f, 37f); lineTo(244f, 44f); close()
    }
    c.drawPath(snow, p)

    // 4. 中景暖石山脊
    val midMt = Path().apply {
      moveTo(0f, 104f); lineTo(56f, 65f); lineTo(108f, 88f); lineTo(174f, 56f)
      lineTo(228f, 82f); lineTo(286f, 50f); lineTo(320f, 72f); lineTo(320f, 134f); lineTo(0f, 134f); close()
    }
    p.shader = LinearGradient(
      0f, 50f, 0f, 134f,
      intArrayOf(Color.parseColor("#D4DEC59D"), Color.parseColor("#D48F7D6A"), Color.parseColor("#D4536373")),
      floatArrayOf(0f, 0.48f, 1f),
      Shader.TileMode.CLAMP
    )
    c.drawPath(midMt, p)

    // 5. 后山青翠草坡
    val hillBack = Path().apply {
      moveTo(0f, 108f)
      quadTo(86f, 76f, 180f, 102f)
      quadTo(254f, 118f, 320f, 94f)
      lineTo(320f, 176f); lineTo(0f, 176f); close()
    }
    p.shader = LinearGradient(
      0f, 82f, 320f, 176f,
      intArrayOf(Color.parseColor("#86BA3B"), Color.parseColor("#4D8725"), Color.parseColor("#285819")),
      floatArrayOf(0f, 0.55f, 1f),
      Shader.TileMode.CLAMP
    )
    c.drawPath(hillBack, p)

    // 6. 前景草坡
    val hillFront = Path().apply {
      moveTo(0f, 126f)
      quadTo(114f, 96f, 228f, 126f)
      quadTo(276f, 138f, 320f, 114f)
      lineTo(320f, 176f); lineTo(0f, 176f); close()
    }
    p.shader = LinearGradient(
      0f, 102f, 320f, 176f,
      intArrayOf(Color.parseColor("#609B29"), Color.parseColor("#2E641A"), Color.parseColor("#163711")),
      floatArrayOf(0f, 0.5f, 1f),
      Shader.TileMode.CLAMP
    )
    c.drawPath(hillFront, p)

    // 7. 树木簇
    p.shader = null
    p.color = Color.parseColor("#295218"); c.drawCircle(78f, 108f, 10f, p)
    p.color = Color.parseColor("#3B6E1F"); c.drawCircle(90f, 105f, 12f, p)
    p.color = Color.parseColor("#234715"); c.drawCircle(104f, 110f, 9f, p)
    p.color = Color.parseColor("#2F621B"); c.drawCircle(238f, 108f, 12f, p)
    p.color = Color.parseColor("#467E24"); c.drawCircle(254f, 105f, 14f, p)
    p.color = Color.parseColor("#214615"); c.drawCircle(272f, 110f, 11f, p)

    // 8. 标志性红顶山谷木屋
    val hx = 132f
    val hy = 90f
    p.color = Color.parseColor("#7D4A2A")
    c.drawRoundRect(RectF(hx + 8f, hy + 13f, hx + 46f, hy + 33f), 1.5f, 1.5f, p)
    p.color = Color.parseColor("#5A331C")
    c.drawRect(hx + 30f, hy + 13f, hx + 46f, hy + 33f, p)

    val roof = Path().apply {
      moveTo(hx + 3f, hy + 15f); lineTo(hx + 22f, hy + 1f); lineTo(hx + 48f, hy + 15f); close()
    }
    p.color = Color.parseColor("#B83927")
    c.drawPath(roof, p)

    p.color = Color.parseColor("#FFE6A8")
    c.drawRoundRect(RectF(hx + 13f, hy + 18f, hx + 19f, hy + 24f), 0.8f, 0.8f, p)
    c.drawRoundRect(RectF(hx + 22f, hy + 18f, hx + 27f, hy + 24f), 0.8f, 0.8f, p)
    p.color = Color.parseColor("#3D2213")
    c.drawRoundRect(RectF(hx + 35f, hy + 19f, hx + 41f, hy + 33f), 0.8f, 0.8f, p)

    baseBitmap = bmp
    return bmp
  }

  fun getPreviewForFilter(filterId: String): Bitmap {
    filteredCache[filterId]?.takeIf { !it.isRecycled }?.let { return it }
    val base = getBaseLandscape()
    val out = Bitmap.createBitmap(base.width, base.height, Bitmap.Config.ARGB_8888)
    val canvas = Canvas(out)
    val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    val matrixArr = when (filterId) {
      "vivid" -> floatArrayOf(
        1.30f, -0.17f, -0.08f, 0f, -8f,
        -0.07f, 1.28f, -0.16f, 0f, -8f,
        -0.09f, -0.16f, 1.30f, 0f, -8f,
        0f, 0f, 0f, 1f, 0f
      )
      "warm_sun" -> floatArrayOf(
        1.16f, 0.05f, -0.03f, 0f, 8f,
        0.01f, 1.06f, -0.02f, 0f, 4f,
        -0.05f, -0.03f, 0.86f, 0f, -6f,
        0f, 0f, 0f, 1f, 0f
      )
      "bright" -> floatArrayOf(
        1.12f, 0f, 0f, 0f, 20f,
        0f, 1.13f, 0f, 0f, 20f,
        0f, 0f, 1.15f, 0f, 22f,
        0f, 0f, 0f, 1f, 0f
      )
      "retro" -> floatArrayOf(
        0.96f, 0.19f, 0.05f, 0f, 12f,
        0.09f, 0.92f, 0.07f, 0f, 8f,
        0.03f, 0.12f, 0.72f, 0f, 8f,
        0f, 0f, 0f, 1f, 0f
      )
      "cool" -> floatArrayOf(
        0.86f, -0.02f, 0.05f, 0f, -6f,
        -0.01f, 1.03f, 0.05f, 0f, 2f,
        0.03f, 0.08f, 1.18f, 0f, 12f,
        0f, 0f, 0f, 1f, 0f
      )
      "forest" -> floatArrayOf(
        0.92f, 0.05f, -0.02f, 0f, 2f,
        -0.02f, 1.15f, 0.04f, 0f, 8f,
        -0.02f, 0.06f, 0.96f, 0f, 4f,
        0f, 0f, 0f, 1f, 0f
      )
      "cinema" -> floatArrayOf(
        1.22f, -0.05f, -0.08f, 0f, -6f,
        -0.04f, 1.08f, 0.01f, 0f, -6f,
        -0.07f, 0.08f, 1.18f, 0f, -10f,
        0f, 0f, 0f, 1f, 0f
      )
      else -> null
    }
    if (matrixArr != null) {
      paint.colorFilter = ColorMatrixColorFilter(ColorMatrix(matrixArr))
    }
    canvas.drawBitmap(base, 0f, 0f, paint)
    filteredCache[filterId] = out
    return out
  }
}

fun makeDarkRoundedDrawable(
  fill: Int,
  stroke: Int,
  radiusPx: Float,
  strokeWidthPx: Int = 1
): GradientDrawable {
  return GradientDrawable().apply {
    shape = GradientDrawable.RECTANGLE
    cornerRadius = radiusPx
    setColor(fill)
    if (strokeWidthPx > 0 && stroke != Color.TRANSPARENT) {
      setStroke(strokeWidthPx, stroke)
    }
  }
}

fun applyTapSpring(view: View) {
  view.setOnTouchListener { v, ev ->
    when (ev.actionMasked) {
      MotionEvent.ACTION_DOWN -> {
        v.animate().cancel()
        v.animate().scaleX(0.94f).scaleY(0.94f).setDuration(70L).setInterpolator(DecelerateInterpolator()).start()
      }
      MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
        v.animate().cancel()
        v.animate().scaleX(1f).scaleY(1f).setDuration(150L).setInterpolator(DecelerateInterpolator()).start()
      }
    }
    false
  }
}
