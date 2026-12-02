import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  BookOpen,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  ExternalLink,
  Eye,
  EyeOff,
  FileWarning,
  LayoutGrid,
  ListTree,
  Lock,
  Maximize2,
  Minimize2,
  PanelLeft,
  Printer,
  RefreshCw,
  RotateCw,
  Search,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import type { PDFDocumentProxy } from "pdfjs-dist";
import type { FsEntry } from "../../types/cloud";
import {
  fetchCloudFileBytes,
  hasPdfSignature,
  sniffUnexpectedTextError,
} from "../../utils/cloudBinary";
import { captureCanvasAsSmallCover } from "../../utils/coverGenerator";
import { openExternalBrowser } from "../../utils/external";
import { buildPdfDocumentParams, getPdfJsAsync } from "../../utils/pdfLoader";
import { updateItemCover } from "../../utils/recentActivity";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";

type PdfJsModule = typeof import("pdfjs-dist");

interface PdfPreviewViewerProps {
  entry: FsEntry;
  isFullscreen?: boolean;
  onToggleFullscreen?: () => void;
  onToast: (msg: string) => void;
}

interface PdfOutlineItem {
  id: string;
  title: string;
  pageNumber: number | null;
  level: number;
}

interface SearchMatch {
  pageNumber: number;
  indexInPage: number;
}

type FitMode = "width" | "page" | "manual";
type SidebarTab = "thumbs" | "outline";

/** 30MB 以下优先一次读取校验魔数后本地内存渲染，零 Range/CORS 抖动、翻页 0ms */
const DIRECT_MEMORY_THRESHOLD_BYTES = 30 * 1024 * 1024;

function escapeRegExp(input: string): string {
  return input.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function applySearchHighlightToTextLayer(
  layer: HTMLElement,
  query: string,
  focusedMatchInPage: number | null
): void {
  const spans = layer.querySelectorAll<HTMLElement>("span, br");
  if (!query.trim()) {
    // 清理旧高亮
    const marks = layer.querySelectorAll("mark.cg-pdf-match");
    marks.forEach((mark) => {
      const parent = mark.parentNode;
      if (parent) {
        parent.replaceChild(document.createTextNode(mark.textContent || ""), mark);
        parent.normalize();
      }
    });
    return;
  }

  // 先还原已有的 mark
  layer.querySelectorAll("mark.cg-pdf-match").forEach((mark) => {
    const parent = mark.parentNode;
    if (parent) {
      parent.replaceChild(document.createTextNode(mark.textContent || ""), mark);
      parent.normalize();
    }
  });

  const re = new RegExp(escapeRegExp(query.trim()), "gi");
  let pageMatchCounter = 0;

  spans.forEach((span) => {
    if (span.tagName !== "SPAN") return;
    const raw = span.textContent || "";
    if (!raw) return;
    re.lastIndex = 0;
    if (!re.test(raw)) return;
    re.lastIndex = 0;

    const frag = document.createDocumentFragment();
    let lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = re.exec(raw)) !== null) {
      if (m.index > lastIndex) {
        frag.appendChild(document.createTextNode(raw.slice(lastIndex, m.index)));
      }
      const mark = document.createElement("mark");
      const isFocused =
        focusedMatchInPage !== null && pageMatchCounter === focusedMatchInPage;
      mark.className = isFocused
        ? "cg-pdf-match cg-pdf-match-active"
        : "cg-pdf-match";
      mark.textContent = m[0];
      frag.appendChild(mark);
      pageMatchCounter += 1;
      lastIndex = m.index + m[0].length;
      if (m[0].length === 0) break;
    }
    if (lastIndex < raw.length) {
      frag.appendChild(document.createTextNode(raw.slice(lastIndex)));
    }
    span.textContent = "";
    span.appendChild(frag);
  });
}

interface PdfThumbnailItemProps {
  pdfDoc: PDFDocumentProxy;
  pageNumber: number;
  rotation: number;
  active: boolean;
  onJump: (page: number) => void;
}

const PdfThumbnailItem = memo(function PdfThumbnailItem({
  pdfDoc,
  pageNumber,
  rotation,
  active,
  onJump,
}: PdfThumbnailItemProps) {
  const hostRef = useRef<HTMLButtonElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [visible, setVisible] = useState(pageNumber <= 8);
  const renderedSigRef = useRef("");

  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        for (const item of entries) {
          if (item.isIntersecting) {
            setVisible(true);
          }
        }
      },
      { rootMargin: "240px 0px" }
    );
    io.observe(el);
    return () => io.disconnect();
  }, []);

  useEffect(() => {
    if (!visible) return;
    const sig = `${pageNumber}-${rotation}`;
    if (renderedSigRef.current === sig) return;
    let cancelled = false;
    let task: { cancel?: () => void; promise: Promise<unknown> } | null = null;

    (async () => {
      try {
        const page = await pdfDoc.getPage(pageNumber);
        if (cancelled) return;
        const baseVp = page.getViewport({ scale: 1, rotation });
        const thumbCssWidth = 128;
        const scale = thumbCssWidth / Math.max(1, baseVp.width);
        const dpr = Math.min(window.devicePixelRatio || 1, 1.75);
        const vp = page.getViewport({ scale: scale * dpr, rotation });
        const canvas = canvasRef.current;
        if (!canvas || cancelled) return;
        canvas.width = Math.max(1, Math.floor(vp.width));
        canvas.height = Math.max(1, Math.floor(vp.height));
        canvas.style.width = `${Math.max(1, Math.floor(vp.width / dpr))}px`;
        canvas.style.height = `${Math.max(1, Math.floor(vp.height / dpr))}px`;
        const ctx = canvas.getContext("2d", { alpha: false });
        if (!ctx) return;
        ctx.fillStyle = "#FFFFFF";
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        task = page.render({ canvasContext: ctx, viewport: vp });
        await task.promise;
        if (!cancelled) {
          renderedSigRef.current = sig;
        }
      } catch {
        // 缩略图取消重绘静默跳过
      }
    })();

    return () => {
      cancelled = true;
      try {
        task?.cancel?.();
      } catch {
        // ignore
      }
    };
  }, [visible, pdfDoc, pageNumber, rotation]);

  return (
    <button
      ref={hostRef}
      type="button"
      onClick={() => onJump(pageNumber)}
      className={`cg-tap group flex w-full flex-col items-center gap-1.5 rounded-xl p-2 transition-colors ${
        active
          ? "bg-white shadow-sm ring-2 ring-[var(--cg-ink)]"
          : "hover:bg-white/75"
      }`}
    >
      <div className="flex min-h-[140px] w-[128px] items-center justify-center overflow-hidden rounded-lg bg-white shadow-2xs ring-1 ring-black/[0.08]">
        <canvas ref={canvasRef} className="block" />
      </div>
      <span
        className={`cg-num font-mono text-[11px] font-semibold ${
          active ? "cg-text" : "cg-text-muted"
        }`}
      >
        第 {pageNumber} 页
      </span>
    </button>
  );
});

interface SinglePdfPageProps {
  pdfjs: PdfJsModule;
  pdfDoc: PDFDocumentProxy;
  pageNumber: number;
  scale: number;
  fitMode: FitMode;
  rotation: number;
  containerWidth: number;
  containerHeight: number;
  searchQuery: string;
  focusedMatchInPage: number | null;
  onVisible: (pageNumber: number) => void;
  onFirstPageRendered?: (canvas: HTMLCanvasElement) => void;
}

const SinglePdfPage = memo(function SinglePdfPage({
  pdfjs,
  pdfDoc,
  pageNumber,
  scale,
  fitMode,
  rotation,
  containerWidth,
  containerHeight,
  searchQuery,
  focusedMatchInPage,
  onVisible,
  onFirstPageRendered,
}: SinglePdfPageProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const textLayerRef = useRef<HTMLDivElement | null>(null);
  const [inBuffer, setInBuffer] = useState(pageNumber <= 3);
  const [baseSize, setBaseSize] = useState<{ w: number; h: number }>({
    w: 595,
    h: 842,
  });
  const [renderedSig, setRenderedSig] = useState("");

  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    // 双观察器：缓冲区观察器控制渲染/显存回收，视口中心观察器精准上报当前页码
    const bufferIo = new IntersectionObserver(
      (entries) => {
        for (const item of entries) {
          setInBuffer(item.isIntersecting);
        }
      },
      { rootMargin: "1300px 0px" }
    );
    const activeIo = new IntersectionObserver(
      (entries) => {
        for (const item of entries) {
          if (item.isIntersecting && item.intersectionRatio >= 0.32) {
            onVisible(pageNumber);
          }
        }
      },
      { threshold: [0.32, 0.55] }
    );
    bufferIo.observe(el);
    activeIo.observe(el);
    return () => {
      bufferIo.disconnect();
      activeIo.disconnect();
    };
  }, [pageNumber, onVisible]);

  // 根据适应页宽 / 适应整页 / 手动缩放计算精准 CSS 尺寸
  const isRotatedQuarter = rotation % 180 !== 0;
  const effW = isRotatedQuarter ? baseSize.h : baseSize.w;
  const effH = isRotatedQuarter ? baseSize.w : baseSize.h;
  const ratio = effH / Math.max(1, effW);

  const availW = Math.max(260, containerWidth - 36);
  const availH = Math.max(320, containerHeight - 40);

  let targetCssWidth: number;
  if (fitMode === "page") {
    const byHeight = Math.floor(availH / Math.max(0.25, ratio));
    targetCssWidth = Math.max(240, Math.min(availW, byHeight));
  } else if (fitMode === "width") {
    targetCssWidth = Math.max(260, Math.min(1360, Math.floor(availW)));
  } else {
    targetCssWidth = Math.max(240, Math.min(2400, Math.floor(availW * scale)));
  }
  const targetCssHeight = Math.max(180, Math.round(targetCssWidth * ratio));

  // 离屏页面自动回收 Canvas 显存，防止长文档 OOM
  useEffect(() => {
    if (inBuffer) return;
    const canvas = canvasRef.current;
    if (canvas && (canvas.width > 0 || canvas.height > 0)) {
      canvas.width = 0;
      canvas.height = 0;
    }
    const textLayer = textLayerRef.current;
    if (textLayer && textLayer.childNodes.length > 0) {
      textLayer.innerHTML = "";
    }
    setRenderedSig("");
  }, [inBuffer]);

  useEffect(() => {
    if (!inBuffer) return;
    const sig = `${pageNumber}-${targetCssWidth}-${rotation}`;
    if (renderedSig === sig) return;

    let cancelled = false;
    let renderTask: { cancel?: () => void; promise: Promise<unknown> } | null = null;
    let textTask: { cancel?: () => void; promise: Promise<unknown> } | null = null;

    (async () => {
      try {
        const page = await pdfDoc.getPage(pageNumber);
        if (cancelled) return;

        const natural = page.getViewport({ scale: 1, rotation: 0 });
        if (natural.width > 0 && natural.height > 0) {
          setBaseSize((prev) =>
            Math.abs(prev.w - natural.width) > 1 || Math.abs(prev.h - natural.height) > 1
              ? { w: natural.width, h: natural.height }
              : prev
          );
        }

        const unscaledRotated = page.getViewport({ scale: 1, rotation });
        const cssScale = targetCssWidth / Math.max(1, unscaledRotated.width);
        const cssViewport = page.getViewport({ scale: cssScale, rotation });
        const dpr = Math.min(window.devicePixelRatio || 1.5, 2.5);
        const canvasViewport = page.getViewport({
          scale: cssScale * dpr,
          rotation,
        });

        const canvas = canvasRef.current;
        if (!canvas || cancelled) return;
        const cssW = Math.max(1, Math.floor(cssViewport.width));
        const cssH = Math.max(1, Math.floor(cssViewport.height));

        canvas.width = Math.max(1, Math.floor(canvasViewport.width));
        canvas.height = Math.max(1, Math.floor(canvasViewport.height));
        canvas.style.width = `${cssW}px`;
        canvas.style.height = `${cssH}px`;

        const ctx = canvas.getContext("2d", { alpha: false });
        if (!ctx) return;
        ctx.fillStyle = "#FFFFFF";
        ctx.fillRect(0, 0, canvas.width, canvas.height);

        renderTask = page.render({
          canvasContext: ctx,
          viewport: canvasViewport,
        });
        await renderTask.promise;
        if (cancelled) return;

        setRenderedSig(sig);
        if (pageNumber === 1 && onFirstPageRendered) {
          onFirstPageRendered(canvas);
        }

        // 渲染可选中复制的透明文本层 (TextLayer)
        const textLayer = textLayerRef.current;
        if (textLayer && !cancelled) {
          try {
            const textContent = await page.getTextContent();
            if (cancelled || !textLayerRef.current) return;
            textLayer.innerHTML = "";
            textLayer.style.width = `${cssW}px`;
            textLayer.style.height = `${cssH}px`;
            textLayer.style.setProperty("--scale-factor", String(cssViewport.scale));
            textTask = pdfjs.renderTextLayer({
              textContentSource: textContent,
              container: textLayer,
              viewport: cssViewport,
              textDivs: [],
            });
            await textTask.promise;
            if (!cancelled && searchQuery.trim()) {
              applySearchHighlightToTextLayer(
                textLayer,
                searchQuery,
                focusedMatchInPage
              );
            }
          } catch {
            // 扫描纯图 PDF 或取消渲染时忽略文本层异常
          }
        }
      } catch {
        // 页面缩放或快速滚动取消重绘时静默跳过
      }
    })();

    return () => {
      cancelled = true;
      try {
        renderTask?.cancel?.();
      } catch {
        // ignore
      }
      try {
        textTask?.cancel?.();
      } catch {
        // ignore
      }
    };
  }, [
    inBuffer,
    pageNumber,
    pdfDoc,
    pdfjs,
    renderedSig,
    rotation,
    targetCssWidth,
    onFirstPageRendered,
    searchQuery,
    focusedMatchInPage,
  ]);

  // 当搜索关键词变化时，立即更新已渲染文本层的高亮，无需重绘 Canvas
  useEffect(() => {
    const textLayer = textLayerRef.current;
    if (!textLayer || !renderedSig) return;
    applySearchHighlightToTextLayer(textLayer, searchQuery, focusedMatchInPage);
  }, [searchQuery, focusedMatchInPage, renderedSig]);

  return (
    <div
      ref={hostRef}
      data-pdf-page={pageNumber}
      style={{
        width: targetCssWidth,
        minHeight: targetCssHeight,
      }}
      className="relative mx-auto flex items-center justify-center overflow-hidden rounded-xl bg-white shadow-[0_6px_24px_-8px_rgba(36,62,124,0.16)] ring-1 ring-black/[0.08]"
    >
      <canvas ref={canvasRef} className="block" />
      <div
        ref={textLayerRef}
        className="cg-pdf-text-layer absolute inset-0 overflow-hidden"
      />
      <span className="cg-num pointer-events-none absolute right-2.5 bottom-2 rounded-full bg-black/[0.045] px-2 py-0.5 font-mono text-[10px] font-medium text-black/45">
        {pageNumber}
      </span>
    </div>
  );
});

export default function PdfPreviewViewer({
  entry,
  isFullscreen = false,
  onToggleFullscreen,
  onToast,
}: PdfPreviewViewerProps) {
  const [pdfjsMod, setPdfjsMod] = useState<PdfJsModule | null>(null);
  const [pdfDoc, setPdfDoc] = useState<PDFDocumentProxy | null>(null);
  const [totalPages, setTotalPages] = useState(0);
  const [currentPage, setCurrentPage] = useState(1);
  const [pageInput, setPageInput] = useState("1");
  const [scale, setScale] = useState(1);
  const [fitMode, setFitMode] = useState<FitMode>("width");
  const [rotation, setRotation] = useState(0);
  const [loading, setLoading] = useState(true);
  const [loadingTip, setLoadingTip] = useState("正在高速加载 PDF 文档...");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  // 加密 PDF 密码解锁
  const [passwordNeeded, setPasswordNeeded] = useState(false);
  const [passwordWrong, setPasswordWrong] = useState(false);
  const [passwordInput, setPasswordInput] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [submittedPassword, setSubmittedPassword] = useState<string | undefined>(
    undefined
  );

  // 侧边缩略图 / 目录大纲
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [sidebarTab, setSidebarTab] = useState<SidebarTab>("thumbs");
  const [outlineItems, setOutlineItems] = useState<PdfOutlineItem[]>([]);
  const [outlineLoaded, setOutlineLoaded] = useState(false);

  // 页内搜索
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchIndexing, setSearchIndexing] = useState(false);
  const [searchMatches, setSearchMatches] = useState<SearchMatch[]>([]);
  const [activeMatchIdx, setActiveMatchIdx] = useState(0);
  const pageTextsRef = useRef<string[] | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  // 尺寸与缓存字节（用于高速打印）
  const [containerSize, setContainerSize] = useState({ w: 820, h: 640 });
  const rawBytesRef = useRef<Uint8Array | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const capturedCoverPathRef = useRef("");

  useEffect(() => {
    setPageInput(String(currentPage));
  }, [currentPage]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const updateSize = () => {
      if (el.clientWidth > 120 && el.clientHeight > 120) {
        setContainerSize({ w: el.clientWidth, h: el.clientHeight });
      }
    };
    updateSize();
    const ro = new ResizeObserver(updateSize);
    ro.observe(el);
    return () => ro.disconnect();
  }, [loading, sidebarOpen, isFullscreen]);

  // 重置文件切换状态
  useEffect(() => {
    setSubmittedPassword(undefined);
    setPasswordInput("");
    setPasswordNeeded(false);
    setPasswordWrong(false);
    setSearchOpen(false);
    setSearchQuery("");
    setSearchMatches([]);
    setActiveMatchIdx(0);
    setOutlineItems([]);
    setOutlineLoaded(false);
    setRotation(0);
    setFitMode("width");
    setScale(1);
    pageTextsRef.current = null;
    rawBytesRef.current = null;
  }, [entry.full_path]);

  // 主加载管线（三层高可靠加载 + 魔数校验 + 加密解锁）
  useEffect(() => {
    let cancelled = false;
    let activeDoc: PDFDocumentProxy | null = null;
    const diagnostics: string[] = [];

    const openWithBytes = async (
      pdfjs: PdfJsModule,
      bytes: Uint8Array
    ): Promise<PDFDocumentProxy> => {
      const unexpected = sniffUnexpectedTextError(bytes);
      if (unexpected) {
        throw new Error(unexpected);
      }
      if (!hasPdfSignature(bytes)) {
        throw new Error(
          "文件头部缺少有效的 %PDF- 标识，可能文件已损坏或并非标准 PDF 文档"
        );
      }
      rawBytesRef.current = bytes;
      // slice() 避免 PDF.js Worker transfer 后清空原 rawBytesRef 缓冲
      const task = pdfjs.getDocument(
        buildPdfDocumentParams({
          data: bytes.slice(),
          password: submittedPassword,
        })
      );
      return task.promise;
    };

    const loadPdf = async () => {
      setLoading(true);
      setLoadingTip("正在初始化高清 PDF 引擎...");
      setErrorMsg(null);
      setPdfDoc(null);
      setCurrentPage(1);
      setTotalPages(0);
      setPasswordNeeded(false);
      setPasswordWrong(false);

      let pdfjs: PdfJsModule;
      try {
        pdfjs = await getPdfJsAsync();
      } catch (err) {
        if (!cancelled) {
          setErrorMsg(`PDF 渲染引擎初始化失败：${String(err)}`);
          setLoading(false);
        }
        return;
      }
      if (cancelled) return;
      setPdfjsMod(pdfjs);

      const handleDocError = (stage: string, err: unknown): boolean => {
        const e = err as { name?: string; code?: number; message?: string };
        if (e?.name === "PasswordException") {
          if (!cancelled) {
            setPasswordNeeded(true);
            setPasswordWrong(e.code === 2);
            setLoading(false);
          }
          return true;
        }
        diagnostics.push(`${stage}：${e?.message || String(err)}`);
        return false;
      };

      const preferDirectBytes =
        entry.size > 0 && entry.size <= DIRECT_MEMORY_THRESHOLD_BYTES;

      if (preferDirectBytes) {
        // 策略 A：中小体积 PDF（<= 30MB）优先一次拉取完整字节并校验魔数后内存渲染，最稳最快
        try {
          setLoadingTip("正在高速拉取 PDF 文档数据...");
          const bytes = await fetchCloudFileBytes(entry.full_path, 35);
          if (cancelled) return;
          setLoadingTip("正在解析文档结构与中文排版字体...");
          const doc = await openWithBytes(pdfjs, bytes);
          if (cancelled) {
            void doc.destroy();
            return;
          }
          activeDoc = doc;
          setPdfDoc(doc);
          setTotalPages(doc.numPages);
          setLoading(false);
          return;
        } catch (err) {
          if (handleDocError("直读通道", err)) return;
        }
      }

      // 策略 B：通过本地 127.0.0.1 HTTP Range 206 流分片加载（超大 PDF 秒开）
      try {
        setLoadingTip("正在通过流式分片通道解析大体积 PDF...");
        const gwUrl = await invoke<string>("fs_get_gateway_stream_url", {
          fullPath: entry.full_path,
        });
        const task = pdfjs.getDocument(
          buildPdfDocumentParams({
            url: gwUrl,
            rangeChunkSize: 256 * 1024,
            disableAutoFetch: false,
            disableStream: false,
            password: submittedPassword,
          })
        );
        const doc = await task.promise;
        if (cancelled) {
          void doc.destroy();
          return;
        }
        activeDoc = doc;
        setPdfDoc(doc);
        setTotalPages(doc.numPages);
        setLoading(false);
        return;
      } catch (err) {
        if (handleDocError("流式分片通道", err)) return;
      }

      // 策略 C：全量二进制兜底通道（支持最高 150MB）
      if (!preferDirectBytes) {
        try {
          setLoadingTip("正在通过高速二进制兜底通道加载 PDF...");
          const bytes = await fetchCloudFileBytes(entry.full_path, 150);
          if (cancelled) return;
          setLoadingTip("正在解析 PDF 页面...");
          const doc = await openWithBytes(pdfjs, bytes);
          if (cancelled) {
            void doc.destroy();
            return;
          }
          activeDoc = doc;
          setPdfDoc(doc);
          setTotalPages(doc.numPages);
          setLoading(false);
          return;
        } catch (err) {
          if (handleDocError("二进制兜底通道", err)) return;
        }
      }

      if (!cancelled) {
        const msg =
          diagnostics.length > 0
            ? diagnostics.join(" | ")
            : "未知原因导致 PDF 解析失败";
        setErrorMsg(msg);
        onToast("PDF 预览加载失败，可点击重试或外部打开");
        setLoading(false);
      }
    };

    void loadPdf();

    return () => {
      cancelled = true;
      if (activeDoc) {
        void activeDoc.destroy();
      }
    };
  }, [entry.full_path, entry.size, submittedPassword, reloadNonce, onToast]);

  // 异步解析 PDF 目录大纲 (Outline)
  useEffect(() => {
    if (!pdfDoc) return;
    let cancelled = false;
    (async () => {
      try {
        const rawOutline = await pdfDoc.getOutline();
        if (cancelled || !rawOutline || rawOutline.length === 0) {
          if (!cancelled) {
            setOutlineItems([]);
            setOutlineLoaded(true);
          }
          return;
        }
        const flattened: PdfOutlineItem[] = [];
        let seq = 0;

        const walk = async (
          nodes: typeof rawOutline,
          level: number
        ): Promise<void> => {
          for (const node of nodes) {
            if (cancelled || flattened.length >= 400) return;
            let pageNumber: number | null = null;
            try {
              let dest: unknown = node.dest;
              if (typeof dest === "string") {
                dest = await pdfDoc.getDestination(dest);
              }
              if (Array.isArray(dest) && dest[0]) {
                const ref = dest[0];
                if (typeof ref === "number") {
                  pageNumber = ref + 1;
                } else {
                  const idx = await pdfDoc.getPageIndex(ref);
                  pageNumber = idx + 1;
                }
              }
            } catch {
              pageNumber = null;
            }
            flattened.push({
              id: `ol-${seq++}`,
              title: node.title?.trim() || "未命名章节",
              pageNumber,
              level,
            });
            if (node.items && node.items.length > 0) {
              await walk(node.items, Math.min(level + 1, 4));
            }
          }
        };

        await walk(rawOutline, 0);
        if (!cancelled) {
          setOutlineItems(flattened);
          setOutlineLoaded(true);
        }
      } catch {
        if (!cancelled) {
          setOutlineItems([]);
          setOutlineLoaded(true);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [pdfDoc]);

  const jumpToPage = useCallback(
    (target: number) => {
      const clamped = Math.max(1, Math.min(totalPages || 1, target));
      setCurrentPage(clamped);
      const container = scrollRef.current;
      if (!container) return;
      const pageEl = container.querySelector(
        `[data-pdf-page="${clamped}"]`
      ) as HTMLElement | null;
      if (pageEl) {
        pageEl.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    },
    [totalPages]
  );

  // 搜索索引提取与匹配
  useEffect(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q || !pdfDoc) {
      setSearchMatches([]);
      setActiveMatchIdx(0);
      return;
    }

    let cancelled = false;
    const runSearch = async () => {
      let texts = pageTextsRef.current;
      if (!texts) {
        setSearchIndexing(true);
        const extracted: string[] = [];
        for (let p = 1; p <= pdfDoc.numPages; p++) {
          if (cancelled) return;
          try {
            const page = await pdfDoc.getPage(p);
            const tc = await page.getTextContent();
            const joined = tc.items
              .map((it) => ("str" in it ? it.str : ""))
              .join("");
            extracted.push(joined);
          } catch {
            extracted.push("");
          }
        }
        if (cancelled) return;
        pageTextsRef.current = extracted;
        texts = extracted;
        setSearchIndexing(false);
      }

      const matches: SearchMatch[] = [];
      for (let i = 0; i < texts.length; i++) {
        const lower = texts[i].toLowerCase();
        let pos = 0;
        let idxInPage = 0;
        while ((pos = lower.indexOf(q, pos)) !== -1) {
          matches.push({ pageNumber: i + 1, indexInPage: idxInPage++ });
          pos += q.length;
        }
      }
      if (!cancelled) {
        setSearchMatches(matches);
        setActiveMatchIdx(0);
        if (matches.length > 0) {
          jumpToPage(matches[0].pageNumber);
        }
      }
    };

    const timer = window.setTimeout(() => void runSearch(), 180);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [searchQuery, pdfDoc, jumpToPage]);

  const stepSearchMatch = useCallback(
    (delta: number) => {
      if (searchMatches.length === 0) return;
      const next =
        (activeMatchIdx + delta + searchMatches.length) % searchMatches.length;
      setActiveMatchIdx(next);
      jumpToPage(searchMatches[next].pageNumber);
    },
    [activeMatchIdx, searchMatches, jumpToPage]
  );

  // 键盘快捷键：Ctrl+F 打开搜索，Ctrl+ +/- 缩放
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        e.stopPropagation();
        setSearchOpen(true);
        window.setTimeout(() => searchInputRef.current?.focus(), 30);
      } else if (e.key === "Escape" && searchOpen) {
        e.stopPropagation();
        setSearchOpen(false);
        setSearchQuery("");
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [searchOpen]);

  // Ctrl + 滚轮缩放
  const handleWheelZoom = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    const delta = e.deltaY < 0 ? 0.12 : -0.12;
    setFitMode("manual");
    setScale((s) => Math.max(0.5, Math.min(3, +(s + delta).toFixed(2))));
  }, []);

  const handleFirstPageRendered = useCallback(
    (canvas: HTMLCanvasElement) => {
      if (capturedCoverPathRef.current === entry.full_path) return;
      const cover = captureCanvasAsSmallCover(canvas);
      if (cover) {
        capturedCoverPathRef.current = entry.full_path;
        updateItemCover(entry.full_path, cover);
      }
    },
    [entry.full_path]
  );

  const handlePageInputSubmit = (e: FormEvent) => {
    e.preventDefault();
    const num = parseInt(pageInput, 10);
    if (Number.isFinite(num) && num >= 1) {
      jumpToPage(num);
    } else {
      setPageInput(String(currentPage));
    }
  };

  const handlePasswordSubmit = (e: FormEvent) => {
    e.preventDefault();
    if (!passwordInput.trim()) return;
    setSubmittedPassword(passwordInput);
    setReloadNonce((n) => n + 1);
  };

  const handlePrintPdf = async () => {
    try {
      let bytes = rawBytesRef.current;
      if (!bytes) {
        onToast("正在准备打印数据...");
        bytes = await fetchCloudFileBytes(entry.full_path, 120);
        rawBytesRef.current = bytes;
      }
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      const blob = new Blob([copy], { type: "application/pdf" });
      const blobUrl = URL.createObjectURL(blob);
      const iframe = document.createElement("iframe");
      iframe.style.position = "fixed";
      iframe.style.right = "0";
      iframe.style.bottom = "0";
      iframe.style.width = "0";
      iframe.style.height = "0";
      iframe.style.border = "0";
      iframe.src = blobUrl;
      iframe.onload = () => {
        try {
          iframe.contentWindow?.focus();
          iframe.contentWindow?.print();
        } catch {
          onToast("当前环境不支持直接打印，请使用下载或外部打开");
        }
        window.setTimeout(() => {
          iframe.remove();
          URL.revokeObjectURL(blobUrl);
        }, 60_000);
      };
      document.body.appendChild(iframe);
    } catch (err) {
      onToast(`打印准备失败：${String(err)}`);
    }
  };

  const activeMatch = searchMatches[activeMatchIdx] ?? null;

  const zoomPercentLabel = useMemo(() => {
    if (fitMode === "width") return "适宽";
    if (fitMode === "page") return "整页";
    return `${Math.round(scale * 100)}%`;
  }, [fitMode, scale]);

  const pageList = useMemo(
    () => Array.from({ length: totalPages }, (_, idx) => idx + 1),
    [totalPages]
  );

  return (
    <div
      className={`liquid-glass-elevated flex h-full w-full flex-col overflow-hidden ${
        isFullscreen ? "rounded-none" : "rounded-[26px]"
      }`}
    >
      {/* 顶部高清 PDF 控制岛 */}
      <div className="cg-divider flex shrink-0 flex-wrap items-center justify-between gap-2 border-b bg-[#FAFBFD] px-3 py-2 text-xs sm:px-4">
        {/* 左侧：侧栏开关 + 页码直达 */}
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={!pdfDoc}
            onClick={() => setSidebarOpen((o) => !o)}
            className={`cg-tap flex h-7 items-center gap-1.5 rounded-xl px-2.5 text-xs font-medium transition-colors disabled:opacity-40 ${
              sidebarOpen
                ? "cg-ink-badge"
                : "cg-btn-secondary"
            }`}
            title="缩略图与目录大纲"
          >
            <PanelLeft className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">大纲</span>
          </button>

          <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
            <button
              type="button"
              disabled={currentPage <= 1 || !pdfDoc}
              onClick={() => jumpToPage(currentPage - 1)}
              className="cg-tap cg-text flex h-7 w-7 items-center justify-center rounded-lg bg-white shadow-2xs disabled:opacity-40"
              title="上一页"
            >
              <ChevronLeft className="h-3.5 w-3.5" />
            </button>
            <form
              onSubmit={handlePageInputSubmit}
              className="flex items-center gap-1 px-1.5"
            >
              <input
                type="text"
                inputMode="numeric"
                value={totalPages > 0 ? pageInput : ""}
                disabled={!pdfDoc}
                onChange={(e) =>
                  setPageInput(e.target.value.replace(/[^\d]/g, ""))
                }
                onBlur={() => {
                  const num = parseInt(pageInput, 10);
                  if (Number.isFinite(num) && num >= 1 && num !== currentPage) {
                    jumpToPage(num);
                  } else {
                    setPageInput(String(currentPage));
                  }
                }}
                aria-label="当前页码"
                className="cg-num cg-text w-9 rounded-md bg-white/90 py-0.5 text-center font-mono text-xs font-semibold ring-1 ring-black/[0.08] outline-none focus:ring-[var(--cg-ink)]"
              />
              <span className="cg-num cg-text-muted font-mono text-[11px] font-medium">
                / {totalPages > 0 ? totalPages : "—"}
              </span>
            </form>
            <button
              type="button"
              disabled={currentPage >= totalPages || !pdfDoc}
              onClick={() => jumpToPage(currentPage + 1)}
              className="cg-tap cg-text flex h-7 w-7 items-center justify-center rounded-lg bg-white shadow-2xs disabled:opacity-40"
              title="下一页"
            >
              <ChevronRight className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* 右侧：搜索、缩放模式、旋转、打印、全屏 */}
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={!pdfDoc}
            onClick={() => {
              setSearchOpen((prev) => {
                const next = !prev;
                if (next) {
                  window.setTimeout(() => searchInputRef.current?.focus(), 30);
                } else {
                  setSearchQuery("");
                }
                return next;
              });
            }}
            className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-medium disabled:opacity-40 ${
              searchOpen ? "cg-ink-badge" : "cg-btn-secondary"
            }`}
            title="页内全文搜索 (Ctrl+F)"
          >
            <Search className="h-3.5 w-3.5" />
            <span className="hidden md:inline">搜索</span>
          </button>

          <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
            <button
              type="button"
              disabled={!pdfDoc}
              onClick={() => {
                setFitMode("manual");
                setScale((s) => Math.max(0.5, +(s - 0.15).toFixed(2)));
              }}
              className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
              title="缩小页面"
            >
              <ZoomOut className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              disabled={!pdfDoc}
              onClick={() => {
                if (fitMode === "width") {
                  setFitMode("page");
                } else {
                  setFitMode("width");
                  setScale(1);
                }
              }}
              className="cg-tap cg-num cg-text flex h-7 min-w-[54px] items-center justify-center gap-1 rounded-lg bg-white px-2 font-mono text-[11px] font-semibold shadow-2xs disabled:opacity-40"
              title="点击在「适应页宽 / 适应整页」间切换"
            >
              <BookOpen className="h-3 w-3 shrink-0" />
              <span>{zoomPercentLabel}</span>
            </button>
            <button
              type="button"
              disabled={!pdfDoc}
              onClick={() => {
                setFitMode("manual");
                setScale((s) => Math.min(3, +(s + 0.15).toFixed(2)));
              }}
              className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
              title="放大页面"
            >
              <ZoomIn className="h-3.5 w-3.5" />
            </button>
          </div>

          <button
            type="button"
            disabled={!pdfDoc}
            onClick={() => setRotation((r) => (r + 90) % 360)}
            className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl disabled:opacity-40"
            title="顺时针旋转 90°"
          >
            <RotateCw className="h-3.5 w-3.5" />
          </button>

          <button
            type="button"
            disabled={!pdfDoc}
            onClick={() => void handlePrintPdf()}
            className="cg-btn-secondary hidden h-7 w-7 items-center justify-center rounded-xl disabled:opacity-40 sm:flex"
            title="打印 PDF"
          >
            <Printer className="h-3.5 w-3.5" />
          </button>

          {onToggleFullscreen && (
            <button
              type="button"
              onClick={onToggleFullscreen}
              className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl"
              title={isFullscreen ? "退出沉浸全屏" : "沉浸全屏阅读"}
            >
              {isFullscreen ? (
                <Minimize2 className="h-3.5 w-3.5" />
              ) : (
                <Maximize2 className="h-3.5 w-3.5" />
              )}
            </button>
          )}
        </div>
      </div>

      {/* 页内搜索浮条 */}
      {searchOpen && pdfDoc && (
        <div className="cg-divider flex shrink-0 items-center justify-between gap-2 border-b bg-white px-3 py-2 text-xs sm:px-4">
          <div className="flex flex-1 items-center gap-2">
            <Search className="cg-text-muted h-3.5 w-3.5 shrink-0" />
            <input
              ref={searchInputRef}
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  stepSearchMatch(e.shiftKey ? -1 : 1);
                }
              }}
              placeholder="输入关键词检索 PDF 全文（Enter 下一处 / Shift+Enter 上一处）..."
              className="cg-text w-full bg-transparent text-xs outline-none placeholder:text-black/35"
            />
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <span className="cg-num cg-text-muted font-mono text-[11px]">
              {searchIndexing
                ? "索引中..."
                : searchQuery.trim()
                ? searchMatches.length > 0
                  ? `${activeMatchIdx + 1} / ${searchMatches.length}`
                  : "0 处匹配"
                : ""}
            </span>
            <button
              type="button"
              disabled={searchMatches.length === 0}
              onClick={() => stepSearchMatch(-1)}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg disabled:opacity-35"
              title="上一处匹配"
            >
              <ChevronUp className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              disabled={searchMatches.length === 0}
              onClick={() => stepSearchMatch(1)}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg disabled:opacity-35"
              title="下一处匹配"
            >
              <ChevronDown className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                setSearchOpen(false);
                setSearchQuery("");
              }}
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg"
              title="关闭搜索"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      )}

      {/* 主阅读区：可选导航侧栏 + 连续高清画布 */}
      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        {sidebarOpen && pdfDoc && (
          <aside className="cg-divider z-20 flex w-[184px] shrink-0 flex-col border-r bg-[#F6F8FC] sm:w-[216px]">
            <div className="cg-divider flex shrink-0 items-center gap-1 border-b p-2">
              <button
                type="button"
                onClick={() => setSidebarTab("thumbs")}
                className={`cg-tap flex flex-1 items-center justify-center gap-1 rounded-lg py-1.5 text-[11px] font-semibold ${
                  sidebarTab === "thumbs"
                    ? "bg-white cg-text shadow-2xs"
                    : "cg-text-muted hover:cg-text"
                }`}
              >
                <LayoutGrid className="h-3.5 w-3.5" />
                <span>缩略图</span>
              </button>
              <button
                type="button"
                onClick={() => setSidebarTab("outline")}
                className={`cg-tap flex flex-1 items-center justify-center gap-1 rounded-lg py-1.5 text-[11px] font-semibold ${
                  sidebarTab === "outline"
                    ? "bg-white cg-text shadow-2xs"
                    : "cg-text-muted hover:cg-text"
                }`}
              >
                <ListTree className="h-3.5 w-3.5" />
                <span>目录</span>
              </button>
            </div>

            <div className="flex-1 overflow-auto p-2">
              {sidebarTab === "thumbs" ? (
                <div className="space-y-2">
                  {pageList.map((pageNum) => (
                    <PdfThumbnailItem
                      key={pageNum}
                      pdfDoc={pdfDoc}
                      pageNumber={pageNum}
                      rotation={rotation}
                      active={currentPage === pageNum}
                      onJump={jumpToPage}
                    />
                  ))}
                </div>
              ) : !outlineLoaded ? (
                <div className="cg-text-muted py-10 text-center text-[11px]">
                  正在读取文档目录...
                </div>
              ) : outlineItems.length === 0 ? (
                <div className="cg-text-muted px-3 py-10 text-center text-[11px] leading-relaxed">
                  当前 PDF 未嵌入书签目录，可使用「缩略图」快速定位页面
                </div>
              ) : (
                <div className="space-y-0.5">
                  {outlineItems.map((item) => (
                    <button
                      key={item.id}
                      type="button"
                      disabled={item.pageNumber === null}
                      onClick={() => {
                        if (item.pageNumber !== null) {
                          jumpToPage(item.pageNumber);
                        }
                      }}
                      style={{ paddingLeft: `${8 + item.level * 12}px` }}
                      className={`cg-tap flex w-full items-center justify-between gap-2 rounded-lg py-1.5 pr-2 text-left text-xs transition-colors disabled:opacity-45 ${
                        item.pageNumber === currentPage
                          ? "bg-white cg-text font-semibold shadow-2xs"
                          : "cg-text-strong hover:bg-white/70"
                      }`}
                    >
                      <span className="truncate">{item.title}</span>
                      {item.pageNumber !== null && (
                        <span className="cg-num cg-text-subtle shrink-0 font-mono text-[10px]">
                          {item.pageNumber}
                        </span>
                      )}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </aside>
        )}

        {/* PDF 连续高清画布区 */}
        <div
          ref={scrollRef}
          onWheel={handleWheelZoom}
          className="flex-1 space-y-4 overflow-auto bg-[#EEF2F8] p-3 sm:p-5"
        >
          {loading ? (
            <div className="cg-text-muted flex h-full flex-col items-center justify-center gap-3 text-xs">
              <DirectoryReadLoader
                variant="waveform"
                size={26}
                className="cg-text"
              />
              <span>{loadingTip}</span>
            </div>
          ) : passwordNeeded ? (
            <div className="mx-auto mt-14 max-w-sm rounded-3xl bg-white p-6 text-center shadow-sm ring-1 ring-black/[0.06]">
              <div className="cg-icon-lens mx-auto flex h-12 w-12 items-center justify-center rounded-2xl">
                <Lock className="cg-text h-5 w-5" />
              </div>
              <div className="cg-text mt-3.5 text-sm font-bold">
                该 PDF 文档已加密
              </div>
              <p className="cg-text-muted mt-1 text-xs">
                {passwordWrong
                  ? "密码不正确，请核对后重新输入"
                  : "请输入文档打开密码以解锁阅读"}
              </p>
              <form onSubmit={handlePasswordSubmit} className="mt-4 space-y-3">
                <div className="relative">
                  <input
                    type={showPassword ? "text" : "password"}
                    value={passwordInput}
                    onChange={(e) => setPasswordInput(e.target.value)}
                    placeholder="输入 PDF 密码..."
                    autoFocus
                    className="cg-well w-full rounded-xl py-2 pr-9 pl-3 text-xs"
                  />
                  <button
                    type="button"
                    onClick={() => setShowPassword((s) => !s)}
                    className="cg-text-muted hover:cg-text absolute top-1/2 right-2.5 -translate-y-1/2"
                    title={showPassword ? "隐藏密码" : "显示密码"}
                  >
                    {showPassword ? (
                      <EyeOff className="h-3.5 w-3.5" />
                    ) : (
                      <Eye className="h-3.5 w-3.5" />
                    )}
                  </button>
                </div>
                <button
                  type="submit"
                  className="cg-btn-primary w-full rounded-xl py-2 text-xs font-semibold"
                >
                  解锁并预览
                </button>
              </form>
            </div>
          ) : errorMsg ? (
            <div className="mx-auto mt-14 max-w-lg rounded-3xl bg-white p-6 text-center shadow-sm ring-1 ring-black/[0.06]">
              <div className="cg-icon-lens mx-auto flex h-12 w-12 items-center justify-center rounded-2xl">
                <FileWarning className="cg-text h-5 w-5" />
              </div>
              <div className="cg-text mt-3.5 text-sm font-bold">
                无法预览该 PDF 文档
              </div>
              <p className="cg-text-muted mt-2 max-h-28 overflow-auto rounded-xl bg-[#F5F7FB] p-3 text-left font-mono text-[11px] leading-relaxed break-all select-text">
                {errorMsg}
              </p>
              <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
                <button
                  type="button"
                  onClick={() => setReloadNonce((n) => n + 1)}
                  className="cg-btn-primary inline-flex items-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  <span>重新加载</span>
                </button>
                <button
                  type="button"
                  onClick={async () => {
                    const gwUrl = await invoke<string>(
                      "fs_get_gateway_stream_url",
                      { fullPath: entry.full_path }
                    ).catch(() => entry.stream_url);
                    const ok = await openExternalBrowser(gwUrl || entry.stream_url);
                    if (!ok) onToast("打开外部浏览器失败，请使用右上角下载");
                  }}
                  className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span>外部浏览器打开</span>
                </button>
              </div>
            </div>
          ) : (
            pdfDoc &&
            pdfjsMod &&
            pageList.map((pageNum) => (
              <SinglePdfPage
                key={pageNum}
                pdfjs={pdfjsMod}
                pdfDoc={pdfDoc}
                pageNumber={pageNum}
                scale={scale}
                fitMode={fitMode}
                rotation={rotation}
                containerWidth={containerSize.w}
                containerHeight={containerSize.h}
                searchQuery={searchQuery}
                focusedMatchInPage={
                  activeMatch && activeMatch.pageNumber === pageNum
                    ? activeMatch.indexInPage
                    : null
                }
                onVisible={setCurrentPage}
                onFirstPageRendered={
                  pageNum === 1 ? handleFirstPageRendered : undefined
                }
              />
            ))
          )}
        </div>
      </div>
    </div>
  );
}
