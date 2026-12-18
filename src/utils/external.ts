import { invoke } from "@tauri-apps/api/core";
import { readAndroidClipboardText } from "./androidBridge";

/**
 * 跨平台唤起系统外部浏览器：
 * - Android：调用 MainActivity 注入的原生 Intent(ACTION_VIEW) 桥接（同时自动续期前台服务防挂起锁）
 * - Windows：调用 Rust rundll32 url.dll,FileProtocolHandler
 * - 兜底：尝试 window.open
 */
export async function openExternalBrowser(url: string): Promise<boolean> {
  const trimmed = url.trim();
  if (!trimmed.startsWith("https://") && !trimmed.startsWith("http://")) {
    return false;
  }

  if (typeof window !== "undefined" && window.CloudGlassAndroid?.openExternalUrl) {
    try {
      if (window.CloudGlassAndroid.openExternalUrl(trimmed)) {
        return true;
      }
    } catch {
      // 继续后续兜底通道
    }
  }

  try {
    await invoke("open_browser_url", { url: trimmed });
    return true;
  } catch {
    try {
      const win = window.open(trimmed, "_blank", "noopener,noreferrer");
      if (win) return true;
    } catch {
      // ignore
    }
    return false;
  }
}

/**
 * 跨平台安全写入系统剪贴板（兼容 Android WebView 原生 ClipboardManager 与标准 Web API）
 */
export async function copyTextSafe(text: string): Promise<boolean> {
  if (typeof window !== "undefined" && window.CloudGlassAndroid?.copyToClipboard) {
    try {
      if (window.CloudGlassAndroid.copyToClipboard(text)) {
        return true;
      }
    } catch {
      // fallback
    }
  }

  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fallback to textarea execCommand
  }

  try {
    const el = document.createElement("textarea");
    el.value = text;
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(el);
    return ok;
  } catch {
    return false;
  }
}

/**
 * 跨平台安全读取系统剪贴板文本：
 * - Android：优先通过 MainActivity 注入的原生 ClipboardManager 桥接读取（绕过 WebView 默认拒绝 clipboard-read）
 * - 桌面 / 浏览器：回退至标准 navigator.clipboard.readText()
 */
export async function readTextSafe(): Promise<{ ok: boolean; text: string }> {
  const androidRes = readAndroidClipboardText();
  if (androidRes.available && androidRes.text !== null) {
    return { ok: true, text: androidRes.text };
  }

  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.readText) {
      const text = await navigator.clipboard.readText();
      return { ok: true, text: text ?? "" };
    }
  } catch {
    // 浏览器或 WebView 拒绝读取
  }

  return { ok: false, text: "" };
}
