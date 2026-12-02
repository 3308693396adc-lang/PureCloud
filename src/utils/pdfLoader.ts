type PdfJsModule = typeof import("pdfjs-dist");

let pdfJsPromise: Promise<PdfJsModule> | null = null;
let resolvedBlobWorkerUrl: string | null = null;

/**
 * 构建带离线 CJK 字体/CMap 路径的标准 PDF.js 文档参数，确保中文/日文/韩文 CID 字体与标准字体 100% 离线清晰渲染。
 */
export function buildPdfDocumentParams<T extends Record<string, unknown>>(
  extra: T
): T & {
  cMapUrl: string;
  cMapPacked: boolean;
  standardFontDataUrl: string;
  useSystemFonts: boolean;
  isEvalSupported: boolean;
} {
  const baseHref =
    typeof window !== "undefined" ? window.location.href : "http://localhost/";
  return {
    cMapUrl: new URL("/pdfjs/cmaps/", baseHref).href,
    cMapPacked: true,
    standardFontDataUrl: new URL("/pdfjs/standard_fonts/", baseHref).href,
    useSystemFonts: true,
    isEvalSupported: false,
    ...extra,
  };
}

/**
 * 探测 Web Worker 是否可在当前 WebView（Windows WebView2 / Android WebView / 浏览器）正常拉起。
 * 优先把 worker 脚本转为同源 Blob URL，彻底消除 Tauri custom protocol 与 importScripts 跨域/MIME 报错。
 */
async function resolveReliableWorkerSrc(rawWorkerUrl: string): Promise<string> {
  if (resolvedBlobWorkerUrl) return resolvedBlobWorkerUrl;

  const absoluteUrl =
    typeof window !== "undefined"
      ? new URL(rawWorkerUrl, window.location.href).href
      : rawWorkerUrl;

  // 1. 优先将 worker 脚本文本构建为同源 Blob URL（绕过 Tauri 协议下 Worker importScripts 限制）
  try {
    const resp = await fetch(absoluteUrl);
    if (resp.ok) {
      const code = await resp.text();
      if (code.length > 1000) {
        const blob = new Blob([code], { type: "text/javascript" });
        const blobUrl = URL.createObjectURL(blob);
        const canBoot = await probeWorkerBoot(blobUrl);
        if (canBoot) {
          resolvedBlobWorkerUrl = blobUrl;
          return blobUrl;
        }
        URL.revokeObjectURL(blobUrl);
      }
    }
  } catch {
    // 继续尝试直接 URL Worker
  }

  // 2. 尝试直接使用完整绝对路径
  if (await probeWorkerBoot(absoluteUrl)) {
    return absoluteUrl;
  }

  // 3. 极端受限 WebView 兜底：复用同一份 worker 脚本通过 <script> 注入到 globalThis.pdfjsWorker，走 PDF.js 内置主线程安全引擎（避免重复打包第二份 1MB worker）
  try {
    const g = globalThis as unknown as {
      pdfjsWorker?: { WorkerMessageHandler?: unknown };
    };
    if (!g.pdfjsWorker?.WorkerMessageHandler && typeof document !== "undefined") {
      await new Promise<void>((resolve, reject) => {
        const script = document.createElement("script");
        script.src = absoluteUrl;
        script.async = true;
        script.onload = () => resolve();
        script.onerror = () => reject(new Error("pdf.worker fallback script load failed"));
        document.head.appendChild(script);
      });
    }
  } catch {
    // 保留 absoluteUrl 供 PDF.js 自有 fallback 处理
  }

  return absoluteUrl;
}

function probeWorkerBoot(url: string): Promise<boolean> {
  return new Promise((resolve) => {
    if (typeof Worker === "undefined") {
      resolve(false);
      return;
    }
    let settled = false;
    let worker: Worker | null = null;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timer);
      try {
        worker?.terminate();
      } catch {
        // ignore
      }
      resolve(ok);
    };
    const timer = window.setTimeout(() => finish(true), 220);
    try {
      worker = new Worker(url);
      worker.onerror = () => finish(false);
    } catch {
      finish(false);
    }
  });
}

/** 按需动态加载 pdfjs-dist 与高可靠 Worker（零首屏负担，三层防失效保障） */
export async function getPdfJsAsync(): Promise<PdfJsModule> {
  if (!pdfJsPromise) {
    pdfJsPromise = (async () => {
      const [pdfjsLib, workerMod] = await Promise.all([
        import("pdfjs-dist"),
        import("pdfjs-dist/build/pdf.worker.min.js?url"),
      ]);
      const workerSrc = await resolveReliableWorkerSrc(workerMod.default);
      pdfjsLib.GlobalWorkerOptions.workerSrc = workerSrc;
      return pdfjsLib;
    })().catch((err) => {
      // 加载失败时清除缓存以便下次重试
      pdfJsPromise = null;
      throw err;
    });
  }
  return pdfJsPromise;
}
