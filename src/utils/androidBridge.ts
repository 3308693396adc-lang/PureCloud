/**
 * Android WebView `@JavascriptInterface` (`window.CloudGlassAndroid`) 统一安全调用层。
 *
 * 重要底层约束（Chromium Android WebView / GinJavaBridge）：
 * - 注入到 `window.CloudGlassAndroid` 上的所有 Java 方法在 V8 侧都会严格校验 receiver (`this`)。
 * - 严禁将桥接方法提取到局部变量后再无 receiver 调用（如 `const fn = bridge?.foo; fn()`），
 *   在 ES Module 严格模式下 `this === undefined` 会直接抛出 `Illegal invocation` /
 *   `Java bridge method can't be invoked on a non-injected object` 导致 React 渲染树首帧白屏。
 * - 所有桥接调用必须以 `bridge.method(...)` 形式直接绑定 receiver，并统一包裹 `try / catch`。
 */

export function isAndroidBridgeAvailable(): boolean {
  if (typeof window === "undefined") return false;
  return Boolean(window.CloudGlassAndroid);
}

export function checkAndroidStoragePermission(): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge) return false;
  try {
    if (typeof bridge.check_local_storage_permission === "function") {
      return Boolean(bridge.check_local_storage_permission());
    }
    if (typeof bridge.checkLocalStoragePermission === "function") {
      return Boolean(bridge.checkLocalStoragePermission());
    }
  } catch (err) {
    console.warn("[CloudGlassAndroid] check storage permission failed:", err);
  }
  return false;
}

export function requestAndroidStoragePermission(): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge) return false;
  try {
    if (typeof bridge.request_local_storage_permission === "function") {
      return Boolean(bridge.request_local_storage_permission());
    }
    if (typeof bridge.requestLocalStoragePermission === "function") {
      return Boolean(bridge.requestLocalStoragePermission());
    }
  } catch (err) {
    console.warn("[CloudGlassAndroid] request storage permission failed:", err);
  }
  return false;
}

export function isAndroidNativeVideoPlayerAvailable(): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  return Boolean(bridge && typeof bridge.openNativeVideoPlayer === "function");
}

export function openAndroidNativeVideoPlayer(payloadJson: string): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.openNativeVideoPlayer !== "function") {
    return false;
  }
  try {
    return Boolean(bridge.openNativeVideoPlayer(payloadJson));
  } catch (err) {
    console.warn("[CloudGlassAndroid] openNativeVideoPlayer failed:", err);
    return false;
  }
}

export function updateAndroidNativeVideoSources(payloadJson: string): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.updateNativeVideoSources !== "function") {
    return false;
  }
  try {
    return Boolean(bridge.updateNativeVideoSources(payloadJson));
  } catch (err) {
    console.warn("[CloudGlassAndroid] updateNativeVideoSources failed:", err);
    return false;
  }
}

export function updateAndroidNativeSubtitles(payloadJson: string): boolean {
  const bridge = typeof window !== "undefined" ? window.CloudGlassAndroid : undefined;
  if (typeof bridge?.updateNativeSubtitles !== "function") return false;
  try {
    return Boolean(bridge.updateNativeSubtitles(payloadJson));
  } catch (err) {
    console.warn("[CloudGlassAndroid] updateNativeSubtitles failed:", err);
    return false;
  }
}

export function closeAndroidNativeVideoPlayer(): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.closeNativeVideoPlayer !== "function") {
    return false;
  }
  try {
    return Boolean(bridge.closeNativeVideoPlayer());
  } catch (err) {
    console.warn("[CloudGlassAndroid] closeNativeVideoPlayer failed:", err);
    return false;
  }
}

export function syncAndroidThemeMode(mode: "light" | "dark", top: string, bottom: string, accent: string, modeChanged = true): void {
  if (typeof window === "undefined") return;
  const bridge = window.CloudGlassAndroid;
  if (!bridge) return;
  try {
    if (typeof bridge.syncThemePalette === "function") {
      bridge.syncThemePalette(mode, top, bottom, accent);
    } else if (modeChanged) {
      bridge.syncThemeMode?.(mode);
    }
  } catch {
    // 忽略旧版原生桥未实现该方法的降级情形
  }
}

export function notifyAndroidFirstPaintReady(): void {
  if (typeof window === "undefined") return;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.notifyFirstPaintReady !== "function") return;
  try {
    bridge.notifyFirstPaintReady();
  } catch {
    // 忽略旧版原生桥降级
  }
}

export function syncAndroidSafeAreaInsetsFromBridge(): boolean {
  if (typeof window === "undefined" || typeof document === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.getSafeAreaInsetsJson !== "function") return false;
  try {
    const raw = bridge.getSafeAreaInsetsJson();
    if (typeof raw !== "string" || !raw) return false;
    const parsed = JSON.parse(raw) as Partial<Record<"top" | "right" | "bottom" | "left", unknown>>;
    if (!parsed || typeof parsed !== "object") return false;
    const root = document.documentElement;
    root.setAttribute("data-cg-edge-to-edge", "1");
    for (const side of ["top", "right", "bottom", "left"] as const) {
      const val = parsed[side];
      if (typeof val === "number" && Number.isFinite(val) && val >= 0) {
        root.style.setProperty(`--cg-safe-${side}`, `${Math.round(val)}px`);
      }
    }
    return true;
  } catch {
    return false;
  }
}

export function reassertAndroidMaxRefreshRate(): number | null {
  if (typeof window === "undefined") return null;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.reassertMaxRefreshRate !== "function") return null;
  try {
    const hz = Number(bridge.reassertMaxRefreshRate());
    return Number.isFinite(hz) && hz > 0 ? hz : null;
  } catch {
    return null;
  }
}

export function readAndroidClipboardText(): { available: boolean; text: string | null } {
  if (typeof window === "undefined") return { available: false, text: null };
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.readFromClipboard !== "function") {
    return { available: false, text: null };
  }
  try {
    const raw = bridge.readFromClipboard();
    if (typeof raw === "string") {
      return { available: true, text: raw };
    }
    return { available: true, text: null };
  } catch (err) {
    console.warn("[CloudGlassAndroid] readFromClipboard failed:", err);
    return { available: true, text: null };
  }
}

export function setAndroidImmersiveFullscreen(enabled: boolean, landscape = false): boolean {
  if (typeof window === "undefined") return false;
  const bridge = window.CloudGlassAndroid;
  if (!bridge || typeof bridge.setImmersiveFullscreen !== "function") {
    return false;
  }
  try {
    return Boolean(bridge.setImmersiveFullscreen(enabled, landscape));
  } catch (err) {
    console.warn("[CloudGlassAndroid] setImmersiveFullscreen failed:", err);
    return false;
  }
}
