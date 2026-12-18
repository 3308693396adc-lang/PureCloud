import { invoke } from "@tauri-apps/api/core";
import { buildPdfDocumentParams, getPdfJsAsync } from "./pdfLoader";
import { updateItemCover, type RecentActivityItem } from "./recentActivity";

const attemptedPaths = new Set<string>();
const attemptedVideoFallbackPaths = new Set<string>();
const queue: RecentActivityItem[] = [];
let running = false;

function isPdfItem(item: RecentActivityItem): boolean {
  return item.name.toLowerCase().endsWith(".pdf");
}

function needsBackgroundCover(item: RecentActivityItem): boolean {
  if (item.coverDataUrl || item.lastFrameDataUrl) return false;
  // 若已有当前会话有效的缩略图 URL（非空且不是过期占位），无需重复拉取
  if (item.thumb && item.thumb.trim().length > 0) return false;
  if (attemptedPaths.has(item.full_path)) return false;
  return isPdfItem(item) || (item.category === "image" && item.size > 0 && item.size <= 12 * 1024 * 1024);
}

/** 将缺少封面的最近文件（如 PDF 首页、无缩略图图片）排入低优先级单并发后台生成队列，零主线程卡顿 */
export function enqueueMissingCovers(items: RecentActivityItem[]): void {
  let added = false;
  for (const it of items.slice(0, 12)) {
    if (!needsBackgroundCover(it)) continue;
    attemptedPaths.add(it.full_path);
    queue.push(it);
    added = true;
  }
  if (added && !running) {
    scheduleNextRun();
  }
}

/**
 * 为远端缩略图加载失败或无缩略图的视频排入客户端首帧抓取兜底（兼容无 FFmpeg 环境与 Android 端）。
 * 单并发低优先级，仅在卡片显式失败或无封面时触发一次，并持久化到 coverDataUrl。
 */
export function enqueueVideoCoverFallback(item: RecentActivityItem): void {
  if (!item || item.category !== "video") return;
  if (item.lastFrameDataUrl || item.coverDataUrl) return;
  if (attemptedVideoFallbackPaths.has(item.full_path)) return;
  attemptedVideoFallbackPaths.add(item.full_path);
  queue.push(item);
  if (!running) {
    scheduleNextRun();
  }
}

function scheduleNextRun(): void {
  if (running || queue.length === 0) return;
  running = true;
  const run = () => {
    void processNextCover();
  };
  if (typeof globalThis !== "undefined" && "requestIdleCallback" in globalThis) {
    (
      globalThis as unknown as {
        requestIdleCallback: (cb: () => void, opts?: { timeout: number }) => number;
      }
    ).requestIdleCallback(run, { timeout: 2500 });
  } else {
    globalThis.setTimeout(run, 600);
  }
}

async function processNextCover(): Promise<void> {
  const item = queue.shift();
  if (!item) {
    running = false;
    return;
  }

  try {
    if (isPdfItem(item)) {
      const dataUrl = await renderPdfFirstPageCover(item.full_path);
      if (dataUrl) {
        updateItemCover(item.full_path, dataUrl);
      }
    } else if (item.category === "image") {
      const dataUrl = await renderImageThumbCover(item.full_path);
      if (dataUrl) {
        updateItemCover(item.full_path, dataUrl);
      }
    } else if (item.category === "video") {
      const dataUrl = await renderVideoFrameCover(item.full_path);
      if (dataUrl) {
        updateItemCover(item.full_path, dataUrl);
      }
    }
  } catch {
    // 单个封面生成失败静默跳过，保持 FileTypeGlyph 优雅回退
  } finally {
    running = false;
    if (queue.length > 0) {
      window.setTimeout(scheduleNextRun, 250);
    }
  }
}

async function renderPdfFirstPageCover(fullPath: string): Promise<string | null> {
  const gwUrl = await invoke<string>("fs_get_gateway_stream_url", { fullPath });
  if (!gwUrl) return null;

  const pdfjs = await getPdfJsAsync();
  // 严格开启 Range 按需拉取，哪怕 118MB 大 PDF 也仅拉取索引与第 1 页字节，毫秒级完成
  const task = pdfjs.getDocument(
    buildPdfDocumentParams({
      url: gwUrl,
      rangeChunkSize: 128 * 1024,
      disableAutoFetch: true,
      disableStream: false,
    })
  );

  const doc = await Promise.race([
    task.promise,
    new Promise<never>((_, reject) =>
      window.setTimeout(() => reject(new Error("pdf cover timeout")), 12_000)
    ),
  ]);

  try {
    const page = await doc.getPage(1);
    const unscaled = page.getViewport({ scale: 1 });
    if (unscaled.width <= 0 || unscaled.height <= 0) return null;
    const targetW = 192;
    const scale = targetW / unscaled.width;
    const viewport = page.getViewport({ scale });

    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(viewport.width));
    canvas.height = Math.max(1, Math.round(viewport.height));
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    ctx.fillStyle = "#FFFFFF";
    ctx.fillRect(0, 0, canvas.width, canvas.height);

    await page.render({ canvasContext: ctx, viewport }).promise;
    const dataUrl = canvas.toDataURL("image/jpeg", 0.78);
    return dataUrl.startsWith("data:image/") ? dataUrl : null;
  } finally {
    void doc.destroy();
  }
}

async function renderImageThumbCover(fullPath: string): Promise<string | null> {
  const gwUrl = await invoke<string>("fs_get_gateway_stream_url", { fullPath });
  if (!gwUrl) return null;

  return new Promise((resolve) => {
    const img = new Image();
    img.crossOrigin = "anonymous";
    const timer = window.setTimeout(() => resolve(null), 9_000);
    img.onload = () => {
      window.clearTimeout(timer);
      try {
        if (img.naturalWidth <= 0 || img.naturalHeight <= 0) {
          resolve(null);
          return;
        }
        const maxSide = 200;
        const ratio = Math.min(1, maxSide / Math.max(img.naturalWidth, img.naturalHeight));
        const w = Math.max(1, Math.round(img.naturalWidth * ratio));
        const h = Math.max(1, Math.round(img.naturalHeight * ratio));
        const canvas = document.createElement("canvas");
        canvas.width = w;
        canvas.height = h;
        const ctx = canvas.getContext("2d");
        if (!ctx) {
          resolve(null);
          return;
        }
        ctx.drawImage(img, 0, 0, w, h);
        const dataUrl = canvas.toDataURL("image/jpeg", 0.78);
        resolve(dataUrl.startsWith("data:image/") ? dataUrl : null);
      } catch {
        resolve(null);
      }
    };
    img.onerror = () => {
      window.clearTimeout(timer);
      resolve(null);
    };
    img.src = gwUrl;
  });
}

async function renderVideoFrameCover(fullPath: string): Promise<string | null> {
  if (typeof document === "undefined") return null;
  const gwUrl = await invoke<string>("fs_get_gateway_stream_url", { fullPath }).catch(
    () => ""
  );
  if (!gwUrl) return null;

  return new Promise((resolve) => {
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.crossOrigin = "anonymous";
    video.preload = "auto";

    let settled = false;
    let triedSeek = false;
    const cleanup = (result: string | null) => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timer);
      video.onloadeddata = null;
      video.onseeked = null;
      video.onerror = null;
      try {
        video.pause();
        video.removeAttribute("src");
        video.load();
      } catch {
        // ignore cleanup error
      }
      resolve(result);
    };

    const timer = window.setTimeout(() => cleanup(null), 10_000);

    const drawFrame = (): string | null => {
      if (video.videoWidth <= 0 || video.videoHeight <= 0) return null;
      const targetW = Math.min(384, Math.max(160, video.videoWidth));
      const targetH = Math.max(90, Math.round((targetW * video.videoHeight) / video.videoWidth));
      const canvas = document.createElement("canvas");
      canvas.width = targetW;
      canvas.height = targetH;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) return null;
      ctx.drawImage(video, 0, 0, targetW, targetH);
      const pts: [number, number][] = [
        [Math.floor(targetW * 0.5), Math.floor(targetH * 0.5)],
        [Math.floor(targetW * 0.25), Math.floor(targetH * 0.3)],
        [Math.floor(targetW * 0.75), Math.floor(targetH * 0.7)],
      ];
      let maxLuma = 0;
      for (const [px, py] of pts) {
        const d = ctx.getImageData(px, py, 1, 1).data;
        const luma = d[0] + d[1] + d[2];
        if (luma > maxLuma) maxLuma = luma;
      }
      if (maxLuma < 12) return null;
      const url = canvas.toDataURL("image/jpeg", 0.78);
      return url.startsWith("data:image/") ? url : null;
    };

    const attemptCapture = () => {
      try {
        const bright = drawFrame();
        if (bright) {
          cleanup(bright);
          return;
        }
        if (!triedSeek && Number.isFinite(video.duration) && video.duration > 1.5) {
          triedSeek = true;
          video.currentTime = Math.min(3, Math.max(0.8, video.duration * 0.1));
          return;
        }
        cleanup(null);
      } catch {
        cleanup(null);
      }
    };

    video.onloadeddata = attemptCapture;
    video.onseeked = () => {
      try {
        cleanup(drawFrame());
      } catch {
        cleanup(null);
      }
    };
    video.onerror = () => cleanup(null);
    video.src = gwUrl;
  });
}

/** 将已渲染好的 PDF 第 1 页 Canvas 零流量缩放导出轻量化封面 JPEG */
export function captureCanvasAsSmallCover(sourceCanvas: HTMLCanvasElement): string | null {
  try {
    if (!sourceCanvas || sourceCanvas.width <= 0 || sourceCanvas.height <= 0) return null;
    const targetW = 192;
    const ratio = targetW / sourceCanvas.width;
    const targetH = Math.max(1, Math.round(sourceCanvas.height * ratio));
    const off = document.createElement("canvas");
    off.width = targetW;
    off.height = targetH;
    const ctx = off.getContext("2d");
    if (!ctx) return null;
    ctx.fillStyle = "#FFFFFF";
    ctx.fillRect(0, 0, targetW, targetH);
    ctx.drawImage(sourceCanvas, 0, 0, targetW, targetH);
    const dataUrl = off.toDataURL("image/jpeg", 0.78);
    return dataUrl.startsWith("data:image/") ? dataUrl : null;
  } catch {
    return null;
  }
}
