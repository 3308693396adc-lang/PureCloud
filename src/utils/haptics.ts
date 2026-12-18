export type HapticStyle = "light" | "medium" | "heavy" | "success" | "warning";

let lastHapticAt = 0;

/**
 * 触发跨平台线性马达清脆微触感：
 * - Android 端通过原生 Bridge 调用 `VibrationEffect.createPredefined` / 波形驱动线性马达；
 * - 带有 22ms 防抖节流，避免快速滑动或连续触发震动过载；
 * - 桌面端无侵入静默返回。
 */
export function triggerHaptic(style: HapticStyle = "light"): void {
  if (typeof window === "undefined") return;
  const now = performance.now();
  if (now - lastHapticAt < 22) return;
  lastHapticAt = now;

  try {
    if (window.CloudGlassAndroid?.haptic) {
      window.CloudGlassAndroid.haptic(style);
      return;
    }
    if (typeof navigator !== "undefined" && typeof navigator.vibrate === "function") {
      const ms = style === "heavy" ? 16 : style === "medium" ? 10 : style === "success" ? [8, 36, 12] : 6;
      navigator.vibrate(ms);
    }
  } catch {
    // 忽略无震动硬件环境的异常
  }
}
