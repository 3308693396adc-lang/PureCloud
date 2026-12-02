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
