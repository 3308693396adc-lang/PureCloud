package com.cloudglass.app

import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.audio.AudioProcessor
import androidx.media3.common.audio.BaseAudioProcessor
import androidx.media3.common.util.UnstableApi
import java.nio.ByteBuffer
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.sin
import kotlin.math.sqrt
import kotlin.math.tanh

/**
 * CloudGlass 影院级多段声学 DSP 音频处理器（Media3 AudioProcessor）：
 * - 100% 全机型硬解/软解通吃（AAC / AC-3 / E-AC-3 / DTS / FLAC / Opus / PCM 均实时过镜，零系统 AudioEffect 权限依赖）；
 * - 与 Windows 端 Web Audio API 的 7 大影院音效（清晰人声 / 立体环绕 / 超重低音 / 轻柔护耳 / 超强质感 / 沉浸现场 / 标准音效）
 *   及 100%~200% 防破音响度增益 100% 数学同源；
 * - 5 段 RBJ Biquad 参量均衡 + 交叉声道 Haas 空间声场延迟网络 + 动态包络压缩器 + Soft-Knee 防破音限幅器；
 * - 零热路径堆分配，切音效 0ms 无感丝滑过渡，无爆音无停顿。
 */
@OptIn(UnstableApi::class)
class CinemaAudioDspProcessor : BaseAudioProcessor() {

  data class SoundPreset(
    val id: String,
    val label: String,
    val desc: String,
    val tag: String,
    val hpFreq: Double,
    val bassGainDb: Double,
    val vocalGainDb: Double,
    val presenceGainDb: Double,
    val airGainDb: Double,
    val ambientWet: Float,
    val ambientDelaySec: Float,
    val compThresholdDb: Float,
    val compRatio: Float,
    val makeupGain: Float
  )

  companion object {
    private const val MAX_CHANNELS = 8
    private const val MAX_DELAY_SAMPLES = 16384 // 足够覆盖 192kHz 下 85ms 延迟

    val PRESETS: List<SoundPreset> = listOf(
      SoundPreset(
        id = "clear_vocal",
        label = "清晰人声",
        desc = "突出人物台词对白，抑制环境低频浑浊",
        tag = "人声",
        hpFreq = 95.0,
        bassGainDb = -2.5,
        vocalGainDb = 5.8,
        presenceGainDb = 3.2,
        airGainDb = 1.5,
        ambientWet = 0f,
        ambientDelaySec = 0.018f,
        compThresholdDb = -20f,
        compRatio = 3.2f,
        makeupGain = 1.18f
      ),
      SoundPreset(
        id = "stereo_surround",
        label = "立体环绕",
        desc = "双声道空间声场拓宽，营造影院环绕包围感",
        tag = "3D",
        hpFreq = 35.0,
        bassGainDb = 3.0,
        vocalGainDb = 1.2,
        presenceGainDb = 2.5,
        airGainDb = 3.8,
        ambientWet = 0.34f,
        ambientDelaySec = 0.022f,
        compThresholdDb = -18f,
        compRatio = 2.5f,
        makeupGain = 1.12f
      ),
      SoundPreset(
        id = "super_bass",
        label = "超重低音",
        desc = "深潜低频动态激励 + 智能峰值防破音保护",
        tag = "低音",
        hpFreq = 28.0,
        bassGainDb = 8.0,
        vocalGainDb = 0.5,
        presenceGainDb = 1.5,
        airGainDb = 2.0,
        ambientWet = 0.10f,
        ambientDelaySec = 0.016f,
        compThresholdDb = -16f,
        compRatio = 4.0f,
        makeupGain = 1.10f
      ),
      SoundPreset(
        id = "gentle_ear",
        label = "轻柔护耳",
        desc = "平滑夜间突发巨响，柔化刺耳高频齿音",
        tag = "夜间",
        hpFreq = 65.0,
        bassGainDb = -1.0,
        vocalGainDb = 2.2,
        presenceGainDb = -3.5,
        airGainDb = -4.5,
        ambientWet = 0f,
        ambientDelaySec = 0.015f,
        compThresholdDb = -26f,
        compRatio = 6.0f,
        makeupGain = 1.22f
      ),
      SoundPreset(
        id = "ultra_texture",
        label = "超强质感",
        desc = "Hi-Fi 黄金微笑曲线，提升配乐层次与通透泛音",
        tag = "Hi-Fi",
        hpFreq = 32.0,
        bassGainDb = 4.5,
        vocalGainDb = 1.0,
        presenceGainDb = 3.6,
        airGainDb = 5.5,
        ambientWet = 0.14f,
        ambientDelaySec = 0.014f,
        compThresholdDb = -18f,
        compRatio = 2.8f,
        makeupGain = 1.14f
      ),
      SoundPreset(
        id = "immersive_live",
        label = "沉浸现场",
        desc = "剧场声学反射纵深模拟，身临演出现场",
        tag = "剧场",
        hpFreq = 38.0,
        bassGainDb = 3.8,
        vocalGainDb = 0.8,
        presenceGainDb = 2.2,
        airGainDb = 3.0,
        ambientWet = 0.46f,
        ambientDelaySec = 0.036f,
        compThresholdDb = -19f,
        compRatio = 3.0f,
        makeupGain = 1.15f
      ),
      SoundPreset(
        id = "standard",
        label = "标准音效",
        desc = "原始无损音轨直通，零染色还原母片原声",
        tag = "",
        hpFreq = 20.0,
        bassGainDb = 0.0,
        vocalGainDb = 0.0,
        presenceGainDb = 0.0,
        airGainDb = 0.0,
        ambientWet = 0f,
        ambientDelaySec = 0.018f,
        compThresholdDb = -6f,
        compRatio = 1.0f,
        makeupGain = 1.0f
      )
    )

    fun findPreset(id: String?): SoundPreset {
      val key = id?.trim()?.lowercase() ?: "standard"
      return PRESETS.firstOrNull { it.id == key } ?: PRESETS.last()
    }
  }

  private class BiquadBank {
    var b0 = 1.0
    var b1 = 0.0
    var b2 = 0.0
    var a1 = 0.0
    var a2 = 0.0

    val z1 = DoubleArray(MAX_CHANNELS)
    val z2 = DoubleArray(MAX_CHANNELS)

    fun resetState() {
      z1.fill(0.0)
      z2.fill(0.0)
    }

    fun setIdentity() {
      b0 = 1.0; b1 = 0.0; b2 = 0.0; a1 = 0.0; a2 = 0.0
    }

    fun setHighPass(fs: Double, freq: Double, q: Double = 0.7071) {
      val fc = freq.coerceIn(15.0, fs * 0.42)
      val w0 = 2.0 * PI * fc / fs
      val cosW = cos(w0)
      val alpha = sin(w0) / (2.0 * q)
      val invA0 = 1.0 / (1.0 + alpha)
      b0 = ((1.0 + cosW) * 0.5) * invA0
      b1 = -(1.0 + cosW) * invA0
      b2 = ((1.0 + cosW) * 0.5) * invA0
      a1 = (-2.0 * cosW) * invA0
      a2 = (1.0 - alpha) * invA0
    }

    fun setLowPass(fs: Double, freq: Double, q: Double = 0.7071) {
      val fc = freq.coerceIn(100.0, fs * 0.44)
      val w0 = 2.0 * PI * fc / fs
      val cosW = cos(w0)
      val alpha = sin(w0) / (2.0 * q)
      val invA0 = 1.0 / (1.0 + alpha)
      b0 = ((1.0 - cosW) * 0.5) * invA0
      b1 = (1.0 - cosW) * invA0
      b2 = ((1.0 - cosW) * 0.5) * invA0
      a1 = (-2.0 * cosW) * invA0
      a2 = (1.0 - alpha) * invA0
    }

    fun setLowShelf(fs: Double, freq: Double, gainDb: Double) {
      if (abs(gainDb) < 0.05) {
        setIdentity()
        return
      }
      val fc = freq.coerceIn(25.0, fs * 0.40)
      val a = 10.0.pow(gainDb / 40.0)
      val w0 = 2.0 * PI * fc / fs
      val cosW = cos(w0)
      val sinW = sin(w0)
      val sqrtA2 = 2.0 * sqrt(a) * (sinW * 0.70710678)
      val a0 = (a + 1.0) + (a - 1.0) * cosW + sqrtA2
      val invA0 = 1.0 / a0
      b0 = (a * ((a + 1.0) - (a - 1.0) * cosW + sqrtA2)) * invA0
      b1 = (2.0 * a * ((a - 1.0) - (a + 1.0) * cosW)) * invA0
      b2 = (a * ((a + 1.0) - (a - 1.0) * cosW - sqrtA2)) * invA0
      a1 = (-2.0 * ((a - 1.0) + (a + 1.0) * cosW)) * invA0
      a2 = ((a + 1.0) + (a - 1.0) * cosW - sqrtA2) * invA0
    }

    fun setHighShelf(fs: Double, freq: Double, gainDb: Double) {
      if (abs(gainDb) < 0.05) {
        setIdentity()
        return
      }
      val fc = freq.coerceIn(1000.0, fs * 0.44)
      val a = 10.0.pow(gainDb / 40.0)
      val w0 = 2.0 * PI * fc / fs
      val cosW = cos(w0)
      val sinW = sin(w0)
      val sqrtA2 = 2.0 * sqrt(a) * (sinW * 0.70710678)
      val a0 = (a + 1.0) - (a - 1.0) * cosW + sqrtA2
      val invA0 = 1.0 / a0
      b0 = (a * ((a + 1.0) + (a - 1.0) * cosW + sqrtA2)) * invA0
      b1 = (-2.0 * a * ((a - 1.0) + (a + 1.0) * cosW)) * invA0
      b2 = (a * ((a + 1.0) + (a - 1.0) * cosW - sqrtA2)) * invA0
      a1 = (2.0 * ((a - 1.0) - (a + 1.0) * cosW)) * invA0
      a2 = ((a + 1.0) - (a - 1.0) * cosW - sqrtA2) * invA0
    }

    fun setPeaking(fs: Double, freq: Double, q: Double, gainDb: Double) {
      if (abs(gainDb) < 0.05) {
        setIdentity()
        return
      }
      val fc = freq.coerceIn(60.0, fs * 0.44)
      val a = 10.0.pow(gainDb / 40.0)
      val w0 = 2.0 * PI * fc / fs
      val cosW = cos(w0)
      val alpha = sin(w0) / (2.0 * q)
      val invA0 = 1.0 / (1.0 + alpha / a)
      b0 = (1.0 + alpha * a) * invA0
      b1 = (-2.0 * cosW) * invA0
      b2 = (1.0 - alpha * a) * invA0
      a1 = (-2.0 * cosW) * invA0
      a2 = (1.0 - alpha / a) * invA0
    }

    fun process(sample: Double, ch: Int): Double {
      val out = b0 * sample + z1[ch]
      z1[ch] = b1 * sample - a1 * out + z2[ch]
      z2[ch] = b2 * sample - a2 * out
      return out
    }
  }

  @Volatile private var targetPreset: SoundPreset = findPreset("standard")
  @Volatile private var targetVolumeBoost: Float = 1.0f
  @Volatile private var configDirty: Boolean = true

  private var appliedSampleRate: Int = 48000
  private var appliedChannels: Int = 2
  private var appliedPreset: SoundPreset = targetPreset
  private var smoothedGain: Float = 1.0f
  private var smoothedWet: Float = 0f

  private val hpFilter = BiquadBank()
  private val bassFilter = BiquadBank()
  private val vocalFilter = BiquadBank()
  private val presenceFilter = BiquadBank()
  private val airFilter = BiquadBank()
  private val ambientLpFilter = BiquadBank()

  private val delayBufL = FloatArray(MAX_DELAY_SAMPLES)
  private val delayBufR = FloatArray(MAX_DELAY_SAMPLES)
  private var delayWritePos = 0
  private var delaySamplesL = 864
  private var delaySamplesR = 1192

  // 动态压缩包络状态
  private var envLevel = 0.0
  private var envAttackCoeff = 0.01
  private var envReleaseCoeff = 0.0002
  private val frameScratch = DoubleArray(MAX_CHANNELS)

  fun setEffectAndBoost(presetId: String, volumeBoost: Float) {
    targetPreset = findPreset(presetId)
    targetVolumeBoost = volumeBoost.coerceIn(1.0f, 2.0f)
    configDirty = true
  }

  override fun isActive(): Boolean {
    return outputAudioFormat != AudioProcessor.AudioFormat.NOT_SET
  }

  override fun onConfigure(inputAudioFormat: AudioProcessor.AudioFormat): AudioProcessor.AudioFormat {
    val enc = inputAudioFormat.encoding
    if (enc != C.ENCODING_PCM_16BIT && enc != C.ENCODING_PCM_FLOAT) {
      return AudioProcessor.AudioFormat.NOT_SET
    }
    if (inputAudioFormat.channelCount <= 0 || inputAudioFormat.channelCount > MAX_CHANNELS) {
      return AudioProcessor.AudioFormat.NOT_SET
    }
    appliedSampleRate = max(8000, inputAudioFormat.sampleRate)
    appliedChannels = inputAudioFormat.channelCount
    configDirty = true
    return inputAudioFormat
  }

  private fun recomputeCoefficientsIfDirty() {
    if (!configDirty) return
    configDirty = false
    val p = targetPreset
    appliedPreset = p
    val fs = appliedSampleRate.toDouble()

    if (p.id == "standard") {
      hpFilter.setIdentity()
      bassFilter.setIdentity()
      vocalFilter.setIdentity()
      presenceFilter.setIdentity()
      airFilter.setIdentity()
    } else {
      hpFilter.setHighPass(fs, p.hpFreq)
      bassFilter.setLowShelf(fs, 85.0, p.bassGainDb)
      vocalFilter.setPeaking(fs, 2300.0, 1.1, p.vocalGainDb)
      presenceFilter.setPeaking(fs, 4800.0, 1.2, p.presenceGainDb)
      airFilter.setHighShelf(fs, 9500.0, p.airGainDb)
    }
    ambientLpFilter.setLowPass(fs, 5200.0)

    delaySamplesL = (p.ambientDelaySec * appliedSampleRate).toInt().coerceIn(64, MAX_DELAY_SAMPLES - 2)
    delaySamplesR = (p.ambientDelaySec * 1.38f * appliedSampleRate).toInt().coerceIn(88, MAX_DELAY_SAMPLES - 2)

    envAttackCoeff = 1.0 - exp(-1.0 / (0.004 * fs))
    envReleaseCoeff = 1.0 - exp(-1.0 / (0.180 * fs))
  }

  override fun queueInput(inputBuffer: ByteBuffer) {
    val remaining = inputBuffer.remaining()
    if (remaining == 0) return

    recomputeCoefficientsIfDirty()
    val p = appliedPreset
    val boost = targetVolumeBoost
    val isBypass = p.id == "standard" && boost <= 1.005f && abs(smoothedGain - 1.0f) < 0.005f && smoothedWet < 0.005f

    val outBuffer = replaceOutputBuffer(remaining)
    if (isBypass) {
      outBuffer.put(inputBuffer)
      outBuffer.flip()
      return
    }

    val chCount = appliedChannels
    val isFloat = inputAudioFormat.encoding == C.ENCODING_PCM_FLOAT
    val bytesPerSample = if (isFloat) 4 else 2
    val frameCount = remaining / (bytesPerSample * chCount)

    val targetGainTotal = p.makeupGain * boost
    val targetWet = p.ambientWet
    val thresholdLin = 10.0.pow(p.compThresholdDb / 20.0)
    val compSlope = if (p.compRatio > 1.01f) 1.0 - (1.0 / p.compRatio.toDouble()) else 0.0
    val useEq = p.id != "standard"

    for (f in 0 until frameCount) {
      // 平滑增益与干湿比，彻底消除切换瞬间咔哒声
      smoothedGain += (targetGainTotal - smoothedGain) * 0.004f
      smoothedWet += (targetWet - smoothedWet) * 0.004f

      var framePeak = 0.0
      for (ch in 0 until chCount) {
        var x = if (isFloat) {
          inputBuffer.getFloat().toDouble()
        } else {
          inputBuffer.getShort().toDouble() / 32768.0
        }
        if (useEq) {
          x = hpFilter.process(x, ch)
          x = bassFilter.process(x, ch)
          x = vocalFilter.process(x, ch)
          x = presenceFilter.process(x, ch)
          x = airFilter.process(x, ch)
        }
        frameScratch[ch] = x
        val ax = abs(x)
        if (ax > framePeak) framePeak = ax
      }

      // 双声道空间早期反射交叉延迟网络（立体环绕 / 沉浸现场 / 超强质感）
      if (chCount >= 2 && smoothedWet > 0.001f) {
        val lpL = ambientLpFilter.process(frameScratch[0], 0).toFloat()
        val lpR = ambientLpFilter.process(frameScratch[1], 1).toFloat()
        val readL = (delayWritePos - delaySamplesL + MAX_DELAY_SAMPLES) % MAX_DELAY_SAMPLES
        val readR = (delayWritePos - delaySamplesR + MAX_DELAY_SAMPLES) % MAX_DELAY_SAMPLES
        val delayedL = delayBufL[readL]
        val delayedR = delayBufR[readR]
        delayBufL[delayWritePos] = lpL
        delayBufR[delayWritePos] = lpR
        delayWritePos = (delayWritePos + 1) % MAX_DELAY_SAMPLES

        frameScratch[0] += delayedR * smoothedWet
        frameScratch[1] += delayedL * smoothedWet
      }

      // 动态压缩包络跟踪（轻柔护耳 / 人声动态均衡 / 强响度防爆）
      val coeff = if (framePeak > envLevel) envAttackCoeff else envReleaseCoeff
      envLevel += coeff * (framePeak - envLevel)
      var compGain = 1.0
      if (compSlope > 0.001 && envLevel > thresholdLin) {
        val overDb = 20.0 * (ln(envLevel / thresholdLin) / ln(10.0))
        val gainRedDb = -overDb * compSlope
        compGain = 10.0.pow(gainRedDb / 20.0)
      }

      val finalMul = compGain * smoothedGain.toDouble()
      for (ch in 0 until chCount) {
        val y = softLimit(frameScratch[ch] * finalMul)
        if (isFloat) {
          outBuffer.putFloat(y.toFloat())
        } else {
          val s = (y * 32767.0).toInt().coerceIn(-32768, 32767).toShort()
          outBuffer.putShort(s)
        }
      }
    }

    // 兜底消费任意非整帧余量字节（正常情况为 0）
    while (inputBuffer.hasRemaining() && outBuffer.hasRemaining()) {
      outBuffer.put(inputBuffer.get())
    }
    outBuffer.flip()
  }

  private fun softLimit(x: Double): Double {
    val ax = abs(x)
    if (ax <= 0.88) return x
    val excess = (ax - 0.88) / 0.12
    val limited = 0.88 + 0.115 * tanh(excess)
    return if (x >= 0.0) limited else -limited
  }

  override fun onFlush(streamMetadata: AudioProcessor.StreamMetadata) {
    hpFilter.resetState()
    bassFilter.resetState()
    vocalFilter.resetState()
    presenceFilter.resetState()
    airFilter.resetState()
    ambientLpFilter.resetState()
    delayBufL.fill(0f)
    delayBufR.fill(0f)
    delayWritePos = 0
    envLevel = 0.0
  }

  override fun onReset() {
    hpFilter.resetState()
    bassFilter.resetState()
    vocalFilter.resetState()
    presenceFilter.resetState()
    airFilter.resetState()
    ambientLpFilter.resetState()
    delayBufL.fill(0f)
    delayBufR.fill(0f)
    delayWritePos = 0
    envLevel = 0.0
    configDirty = true
  }
}
