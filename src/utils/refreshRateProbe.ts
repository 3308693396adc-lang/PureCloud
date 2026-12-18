import { useEffect, useState } from "react";
import { reassertAndroidMaxRefreshRate } from "./androidBridge";

/** 常见物理屏幕原生标准刷新率档位（Hz） */
export const COMMON_DISPLAY_HZ: readonly number[] = [
  60, 75, 90, 100, 120, 144, 165, 180, 185, 200, 240, 260, 280, 300, 360, 480,
] as const;

export interface DisplayModeCandidate {
  modeId: number;
  physicalWidth: number;
  physicalHeight: number;
  refreshRate: number;
}

/**
 * 与 Android `MainActivity.selectPeakDisplayMode` 1:1 对应的峰值高刷档位选择算法：
 * 优先在最高物理分辨率下选取最高刷新率（120Hz / 144Hz / 165Hz / 185Hz / 240Hz+，不封顶）；
 * 仅当特定设备最高分辨率锁死低刷且当前活动分辨率提供更高刷新率时保留当前高刷分辨率。
 */
export function selectPeakAndroidDisplayMode<T extends DisplayModeCandidate>(
  supported: readonly T[],
  activeMode: T
): T | null {
  if (!supported || supported.length === 0) return null;

  let maxPixels = 0;
  for (let i = 0; i < supported.length; i += 1) {
    const area = supported[i].physicalWidth * supported[i].physicalHeight;
    if (area > maxPixels) maxPixels = area;
  }

  const highestResModes = supported.filter(
    (m) => m.physicalWidth * m.physicalHeight === maxPixels
  );
  const activeResModes = supported.filter(
    (m) =>
      m.physicalWidth === activeMode.physicalWidth &&
      m.physicalHeight === activeMode.physicalHeight
  );

  const highestResPeakHz = highestResModes.reduce(
    (acc, m) => (m.refreshRate > acc ? m.refreshRate : acc),
    0
  );
  const activeResPeakHz = activeResModes.reduce(
    (acc, m) => (m.refreshRate > acc ? m.refreshRate : acc),
    0
  );

  const candidates =
    activeResModes.length > 0 && activeResPeakHz > highestResPeakHz + 0.5
      ? activeResModes
      : highestResModes.length > 0
        ? highestResModes
        : supported;

  const peakHz = candidates.reduce(
    (acc, m) => (m.refreshRate > acc ? m.refreshRate : acc),
    0
  );
  if (peakHz <= 0) return null;

  const nearPeak = candidates.filter(
    (m) => Math.abs(m.refreshRate - peakHz) <= 0.05
  );
  nearPeak.sort((a, b) => {
    const aActive = a.modeId === activeMode.modeId ? 1 : 0;
    const bActive = b.modeId === activeMode.modeId ? 1 : 0;
    if (bActive !== aActive) return bActive - aActive;
    return b.refreshRate - a.refreshRate;
  });
  return nearPeak[0] ?? candidates[0] ?? null;
}

/**
 * 基于真实 `requestAnimationFrame` 帧间隔序列计算去极值平滑刷新率（Hz）。
 * - 自动剔除 `< 1.5ms` 或 `> 120ms` 的切后台/GC 异常帧；
 * - 去除两端极值抖动后求均值，并在稳定收敛时微幅吸附标准物理刷新率档位（严格区分 120 / 144 / 165 / 180 / 185 / 240Hz）。
 */
export function estimateSmoothedRefreshRate(
  frameDeltasMs: readonly number[]
): number | null {
  const valid: number[] = [];
  for (let i = 0; i < frameDeltasMs.length; i += 1) {
    const dt = frameDeltasMs[i];
    if (Number.isFinite(dt) && dt >= 1.5 && dt <= 120) {
      valid.push(dt);
    }
  }
  if (valid.length < 8) return null;

  valid.sort((a, b) => a - b);
  const trim = valid.length >= 14 ? 2 : 1;
  const start = trim;
  const end = valid.length - trim;
  let sum = 0;
  let count = 0;
  for (let i = start; i < end; i += 1) {
    sum += valid[i];
    count += 1;
  }
  if (count === 0 || sum <= 0) return null;

  const meanDt = sum / count;
  const spreadRatio = (valid[end - 1] - valid[start]) / meanDt;
  const rawHz = 1000 / meanDt;

  // 仅当帧间隔收敛稳定时吸附最近标准档位，动态可变刷新率过渡期保留真实整数值
  if (spreadRatio <= 0.22) {
    let bestTier: number | null = null;
    let bestDiff = Infinity;
    for (let i = 0; i < COMMON_DISPLAY_HZ.length; i += 1) {
      const tier = COMMON_DISPLAY_HZ[i];
      const tol = Math.min(tier * 0.022, 2.2);
      const diff = Math.abs(rawHz - tier);
      if (diff <= tol && diff < bestDiff) {
        bestDiff = diff;
        bestTier = tier;
      }
    }
    if (bestTier !== null) {
      return bestTier;
    }
  }

  return Math.max(1, Math.round(rawHz));
}

export interface RefreshSamplerScheduler {
  requestAnimationFrame: (cb: (ts: number) => void) => number;
  cancelAnimationFrame: (id: number) => void;
  isHidden?: () => boolean;
}

let activeRefreshSamplers = 0;

/** 供回归测试核验当前活跃的刷新率采样 rAF 循环数（离开设置页必须为 0） */
export function getActiveRefreshSamplerCount(): number {
  return activeRefreshSamplers;
}

const RING_CAPACITY = 28;
const EMIT_INTERVAL_MS = 360;

/**
 * 启动受生命周期严格保护的实时刷新率采样器；返回 `stop()` 立即调用 `cancelAnimationFrame` 清零开销。
 */
export function startRefreshRateSampler(
  onUpdate: (hz: number) => void,
  scheduler?: RefreshSamplerScheduler
): () => void {
  if (!scheduler && typeof window === "undefined") {
    return () => {};
  }

  const reqRaf =
    scheduler?.requestAnimationFrame ??
    ((cb: (ts: number) => void) => window.requestAnimationFrame(cb));
  const cancelRaf =
    scheduler?.cancelAnimationFrame ??
    ((id: number) => window.cancelAnimationFrame(id));
  const checkHidden =
    scheduler?.isHidden ??
    (() =>
      typeof document !== "undefined" && document.visibilityState === "hidden");

  const ring = new Float64Array(RING_CAPACITY);
  let writeIdx = 0;
  let filled = 0;
  let lastFrameTs = -1;
  let lastEmitTs = -1;
  let lastEmittedHz = -1;
  let rafId = 0;
  let running = false;
  let disposed = false;

  const resetBuffer = () => {
    writeIdx = 0;
    filled = 0;
    lastFrameTs = -1;
  };

  const pauseLoop = () => {
    if (!running) return;
    running = false;
    activeRefreshSamplers = Math.max(0, activeRefreshSamplers - 1);
    if (rafId !== 0) {
      cancelRaf(rafId);
      rafId = 0;
    }
  };

  const tick = (ts: number) => {
    if (disposed || !running) return;
    if (checkHidden()) {
      pauseLoop();
      return;
    }

    if (lastFrameTs >= 0) {
      const dt = ts - lastFrameTs;
      if (dt > 120) {
        // 经历长卡顿或窗口刚切回前台：重置旧样本重新快速收敛
        resetBuffer();
      } else if (dt >= 1.5) {
        ring[writeIdx] = dt;
        writeIdx = (writeIdx + 1) % RING_CAPACITY;
        if (filled < RING_CAPACITY) filled += 1;

        const readyForFirstEmit = lastEmittedHz < 0 && filled >= 10;
        const dueForPeriodicEmit =
          filled >= 10 && (lastEmitTs < 0 || ts - lastEmitTs >= EMIT_INTERVAL_MS);

        if (readyForFirstEmit || dueForPeriodicEmit) {
          const sampleSlice: number[] = [];
          for (let i = 0; i < filled; i += 1) {
            sampleSlice.push(ring[i]);
          }
          const nextHz = estimateSmoothedRefreshRate(sampleSlice);
          if (nextHz !== null) {
            lastEmitTs = ts;
            if (nextHz !== lastEmittedHz) {
              lastEmittedHz = nextHz;
              onUpdate(nextHz);
            }
          }
        }
      }
    }

    lastFrameTs = ts;
    rafId = reqRaf(tick);
  };

  const resumeLoop = () => {
    if (disposed || running || checkHidden()) return;
    resetBuffer();
    running = true;
    activeRefreshSamplers += 1;
    rafId = reqRaf(tick);
  };

  const onVisibilityChange = () => {
    if (disposed) return;
    if (checkHidden()) {
      pauseLoop();
    } else {
      resumeLoop();
    }
  };

  if (!scheduler && typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibilityChange);
  }

  resumeLoop();

  return () => {
    if (disposed) return;
    disposed = true;
    pauseLoop();
    if (!scheduler && typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", onVisibilityChange);
    }
  };
}

/**
 * 仅在 `enabled === true`（例如设置页外观区块挂载可见）时采样实时刷新率，卸载或隐藏立即销毁 `rAF`。
 */
export function useLiveRefreshRate(enabled: boolean): number | null {
  const [hz, setHz] = useState<number | null>(null);

  useEffect(() => {
    if (!enabled) {
      setHz(null);
      return;
    }
    reassertAndroidMaxRefreshRate();
    const stop = startRefreshRateSampler((nextHz) => {
      setHz(nextHz);
    });
    return () => {
      stop();
    };
  }, [enabled]);

  return enabled ? hz : null;
}
