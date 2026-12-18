import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ChevronLeft,
  ChevronRight,
  ExternalLink,
  FileWarning,
  LayoutGrid,
  Maximize2,
  Minimize2,
  PanelLeft,
  Presentation,
  RefreshCw,
  Rows3,
  StickyNote,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import type { FsEntry } from "../../types/cloud";
import {
  fetchCloudFileBytes,
  sniffUnexpectedTextError,
} from "../../utils/cloudBinary";
import { openExternalBrowser } from "../../utils/external";
import {
  parsePresentationBytes,
  type ParsedPresentation,
  type PptParagraph,
  type PptSlide,
} from "../../utils/pptCodec";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";

interface PptPreviewViewerProps {
  entry: FsEntry;
  isFullscreen?: boolean;
  onToggleFullscreen?: () => void;
  onClose?: () => void;
  onToast: (msg: string) => void;
}

type ViewMode = "scroll" | "slide";

function renderParagraphs(
  paragraphs: PptParagraph[],
  fontScale: number
) {
  return paragraphs.map((p, pIdx) => (
    <p
      key={pIdx}
      style={{
        textAlign: p.align ?? "left",
        paddingLeft: p.level ? `${Math.round(p.level * 14 * fontScale)}px` : undefined,
        lineHeight: 1.32,
        marginBottom: pIdx < paragraphs.length - 1 ? `${Math.max(2, Math.round(4 * fontScale))}px` : 0,
      }}
      className="break-words whitespace-pre-wrap"
    >
      {p.bullet && (
        <span
          style={{
            marginRight: `${Math.max(3, Math.round(5 * fontScale))}px`,
            fontSize: `${Math.max(8, (p.runs[0]?.fontSizePt ?? 14) * fontScale)}px`,
            color: p.runs[0]?.color || "#1E293B",
          }}
        >
          {p.bullet}
        </span>
      )}
      {p.runs.map((run, rIdx) => {
        if (run.text === "\n") return <br key={rIdx} />;
        const pxSize = Math.max(8, (run.fontSizePt ?? 14) * fontScale);
        return (
          <span
            key={rIdx}
            style={{
              fontSize: `${pxSize.toFixed(1)}px`,
              fontWeight: run.bold ? 700 : 400,
              fontStyle: run.italic ? "italic" : "normal",
              textDecoration:
                run.underline && run.strike
                  ? "underline line-through"
                  : run.underline
                  ? "underline"
                  : run.strike
                  ? "line-through"
                  : "none",
              color: run.color || "#1E293B",
              fontFamily: run.fontFamily || undefined,
            }}
          >
            {run.text}
          </span>
        );
      })}
    </p>
  ));
}

const SlideCanvas = memo(function SlideCanvas({
  slide,
  slideWidthPt,
  slideHeightPt,
  renderWidthPx,
  showPageBadge = true,
}: {
  slide: PptSlide;
  slideWidthPt: number;
  slideHeightPt: number;
  renderWidthPx: number;
  showPageBadge?: boolean;
}) {
  const aspect = slideHeightPt / Math.max(1, slideWidthPt);
  const renderHeightPx = Math.max(120, Math.round(renderWidthPx * aspect));
  // 1pt = 1.333px；根据当前渲染宽度相对原始 pt 宽度的比例精准缩放字号
  const fontScale = (renderWidthPx / Math.max(1, slideWidthPt)) * 1.18;

  return (
    <div
      style={{
        width: `${renderWidthPx}px`,
        height: `${renderHeightPx}px`,
        backgroundColor: slide.backgroundColor || "#FFFFFF",
        backgroundImage: slide.backgroundImageUrl
          ? `url(${slide.backgroundImageUrl})`
          : undefined,
        backgroundSize: "cover",
        backgroundPosition: "center",
      }}
      className="relative shrink-0 overflow-hidden rounded-xl shadow-[0_10px_30px_-10px_rgba(15,23,42,0.22)] ring-1 ring-black/[0.08] select-text"
    >
      {slide.elements.map((el) => {
        const baseStyle: React.CSSProperties = {
          left: `${el.xPct}%`,
          top: `${el.yPct}%`,
          width: `${el.wPct}%`,
          height: `${el.hPct}%`,
          transform: el.rotationDeg
            ? `rotate(${el.rotationDeg.toFixed(1)}deg)`
            : undefined,
        };

        if (el.kind === "image" && el.imageUrl) {
          return (
            <div
              key={el.id}
              style={baseStyle}
              className="pointer-events-none absolute overflow-hidden"
            >
              <img
                src={el.imageUrl}
                alt=""
                draggable={false}
                className="h-full w-full object-contain"
              />
            </div>
          );
        }

        if (el.kind === "table" && el.table) {
          return (
            <div
              key={el.id}
              style={baseStyle}
              className="absolute overflow-auto"
            >
              <table className="h-full w-full border-collapse table-fixed">
                <colgroup>
                  {el.table.colWidthsPct.map((w, ci) => (
                    <col key={ci} style={{ width: `${w}%` }} />
                  ))}
                </colgroup>
                <tbody>
                  {el.table.rows.map((row, ri) => (
                    <tr key={ri}>
                      {row.map((cell, ci) => {
                        if (cell.hidden) return null;
                        return (
                          <td
                            key={ci}
                            colSpan={cell.colSpan}
                            rowSpan={cell.rowSpan}
                            style={{
                              backgroundColor: cell.bgColor,
                              padding: `${Math.max(2, Math.round(4 * fontScale))}px`,
                            }}
                            className="border border-slate-300/80 align-top"
                          >
                            {renderParagraphs(cell.paragraphs, fontScale)}
                          </td>
                        );
                      })}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          );
        }

        return (
          <div
            key={el.id}
            style={{
              ...baseStyle,
              backgroundColor: el.fillColor,
              border: el.borderColor
                ? `${el.borderWidthPx ?? 1}px solid ${el.borderColor}`
                : undefined,
              borderRadius: el.borderRadiusPx ? `${el.borderRadiusPx}px` : undefined,
              justifyContent:
                el.verticalAlign === "middle"
                  ? "center"
                  : el.verticalAlign === "bottom"
                  ? "flex-end"
                  : "flex-start",
              padding: `${Math.max(2, Math.round(4 * fontScale))}px ${Math.max(3, Math.round(6 * fontScale))}px`,
            }}
            className="absolute flex flex-col overflow-hidden"
          >
            {el.paragraphs && renderParagraphs(el.paragraphs, fontScale)}
          </div>
        );
      })}

      {showPageBadge && (
        <span className="cg-num pointer-events-none absolute right-2.5 bottom-2 rounded-full bg-black/[0.06] px-2 py-0.5 font-mono text-[10px] font-medium text-black/55">
          {slide.index}
        </span>
      )}
    </div>
  );
});

export default function PptPreviewViewer({
  entry,
  isFullscreen = false,
  onToggleFullscreen,
  onClose,
  onToast,
}: PptPreviewViewerProps) {
  const [presentation, setPresentation] = useState<ParsedPresentation | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [currentIndex, setCurrentIndex] = useState(0);
  const [viewMode, setViewMode] = useState<ViewMode>(() =>
    typeof window !== "undefined" && window.innerWidth < 768 ? "scroll" : "slide"
  );
  const [scale, setScale] = useState(1);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [showNotes, setShowNotes] = useState(false);
  const [chromeVisible, setChromeVisible] = useState(true);
  const [containerSize, setContainerSize] = useState<{ w: number; h: number }>({
    w: 760,
    h: 480,
  });

  const scrollRef = useRef<HTMLDivElement | null>(null);
  const pinchStateRef = useRef<{
    active: boolean;
    startDist: number;
    startScale: number;
  }>({ active: false, startDist: 0, startScale: 1 });
  const lastTapRef = useRef<{ time: number; x: number; y: number }>({
    time: 0,
    x: 0,
    y: 0,
  });
  const dragPanRef = useRef<{
    active: boolean;
    startX: number;
    startY: number;
    scrollLeft: number;
    scrollTop: number;
  }>({ active: false, startX: 0, startY: 0, scrollLeft: 0, scrollTop: 0 });

  useEffect(() => {
    setChromeVisible(true);
  }, [isFullscreen]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const sync = () => {
      if (el.clientWidth > 120 && el.clientHeight > 120) {
        setContainerSize({ w: el.clientWidth, h: el.clientHeight });
      }
    };
    sync();
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => ro.disconnect();
  }, [loading, sidebarOpen, isFullscreen, viewMode]);

  useEffect(() => {
    let cancelled = false;
    let activeRevoke: (() => void) | null = null;

    const loadPpt = async () => {
      setLoading(true);
      setErrorMsg(null);
      setPresentation(null);
      setCurrentIndex(0);
      setScale(1);

      try {
        const bytes = await fetchCloudFileBytes(entry.full_path, 120);
        if (cancelled) return;
        const unexpected = sniffUnexpectedTextError(bytes);
        if (unexpected) {
          throw new Error(unexpected);
        }
        const parsed = await parsePresentationBytes(bytes, entry.name);
        if (cancelled) {
          parsed.revokeObjectUrls();
          return;
        }
        activeRevoke = parsed.revokeObjectUrls;
        setPresentation(parsed);
        setLoading(false);
      } catch (err) {
        if (!cancelled) {
          setErrorMsg(String(err));
          setLoading(false);
          onToast("PPT 在线预览加载失败，可重试或下载原文件");
        }
      }
    };

    void loadPpt();

    return () => {
      cancelled = true;
      activeRevoke?.();
    };
  }, [entry.full_path, entry.name, reloadNonce, onToast]);

  const totalSlides = presentation?.slides.length ?? 0;

  const jumpToSlide = useCallback(
    (idx: number) => {
      if (!presentation || totalSlides === 0) return;
      const clamped = Math.max(0, Math.min(totalSlides - 1, idx));
      setCurrentIndex(clamped);
      if (viewMode === "scroll") {
        const host = scrollRef.current;
        const target = host?.querySelector(
          `[data-ppt-slide="${clamped}"]`
        ) as HTMLElement | null;
        target?.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    },
    [presentation, totalSlides, viewMode]
  );

  // 键盘翻页与缩放
  useEffect(() => {
    if (!presentation) return;
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable)
      ) {
        return;
      }
      if (e.key === "ArrowLeft" || e.key === "PageUp") {
        e.preventDefault();
        jumpToSlide(currentIndex - 1);
      } else if (e.key === "ArrowRight" || e.key === "PageDown" || e.key === " ") {
        if (viewMode === "slide") {
          e.preventDefault();
          jumpToSlide(currentIndex + 1);
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [presentation, currentIndex, jumpToSlide, viewMode]);

  // 双指捏合缩放 + 双击放大/还原 + Ctrl 滚轮缩放
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;

    const getTouchDist = (t1: Touch, t2: Touch) =>
      Math.hypot(t1.clientX - t2.clientX, t1.clientY - t2.clientY);

    const onTouchStart = (e: TouchEvent) => {
      if (e.touches.length === 2) {
        pinchStateRef.current = {
          active: true,
          startDist: Math.max(10, getTouchDist(e.touches[0], e.touches[1])),
          startScale: scale,
        };
      } else if (e.touches.length === 1) {
        const now = Date.now();
        const touch = e.touches[0];
        const dt = now - lastTapRef.current.time;
        const dist = Math.hypot(
          touch.clientX - lastTapRef.current.x,
          touch.clientY - lastTapRef.current.y
        );
        if (dt > 0 && dt < 280 && dist < 28) {
          lastTapRef.current = { time: 0, x: 0, y: 0 };
          setScale((s) => (s > 1.15 ? 1 : 1.85));
        } else {
          lastTapRef.current = { time: now, x: touch.clientX, y: touch.clientY };
        }
      }
    };

    const onTouchMove = (e: TouchEvent) => {
      if (e.touches.length === 2 && pinchStateRef.current.active) {
        e.preventDefault();
        const curDist = getTouchDist(e.touches[0], e.touches[1]);
        const ratio = curDist / pinchStateRef.current.startDist;
        const next = Math.max(
          0.6,
          Math.min(3.0, +(pinchStateRef.current.startScale * ratio).toFixed(2))
        );
        setScale(next);
      }
    };

    const onTouchEnd = (e: TouchEvent) => {
      if (e.touches.length < 2) {
        pinchStateRef.current.active = false;
      }
    };

    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      const delta = e.deltaY < 0 ? 0.15 : -0.15;
      setScale((s) => Math.max(0.6, Math.min(3.0, +(s + delta).toFixed(2))));
    };

    el.addEventListener("touchstart", onTouchStart, { passive: true });
    el.addEventListener("touchmove", onTouchMove, { passive: false });
    el.addEventListener("touchend", onTouchEnd, { passive: true });
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      el.removeEventListener("touchstart", onTouchStart);
      el.removeEventListener("touchmove", onTouchMove);
      el.removeEventListener("touchend", onTouchEnd);
      el.removeEventListener("wheel", onWheel);
    };
  }, [scale]);

  const baseRenderWidth = useMemo(() => {
    const padX = isFullscreen ? 20 : 32;
    const padY = isFullscreen ? 24 : 44;
    const availW = Math.max(260, containerSize.w - padX);
    const availH = Math.max(200, containerSize.h - padY);
    const sw = presentation?.slideWidthPt ?? 960;
    const sh = presentation?.slideHeightPt ?? 540;
    const aspect = sh / Math.max(1, sw);

    if (viewMode === "slide") {
      const fitByH = Math.floor(availH / Math.max(0.25, aspect));
      return Math.max(260, Math.min(availW, fitByH, 1280));
    }
    return Math.max(260, Math.min(availW, 1080));
  }, [containerSize, presentation, viewMode, isFullscreen]);

  const effectiveWidth = Math.round(baseRenderWidth * scale);
  const currentSlide = presentation?.slides[currentIndex] ?? null;

  const handleMouseDownPan = (e: React.MouseEvent<HTMLDivElement>) => {
    if (scale <= 1.02 || e.button !== 0) return;
    const el = scrollRef.current;
    if (!el) return;
    dragPanRef.current = {
      active: true,
      startX: e.clientX,
      startY: e.clientY,
      scrollLeft: el.scrollLeft,
      scrollTop: el.scrollTop,
    };
  };

  const handleMouseMovePan = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!dragPanRef.current.active) return;
    const el = scrollRef.current;
    if (!el) return;
    el.scrollLeft = dragPanRef.current.scrollLeft - (e.clientX - dragPanRef.current.startX);
    el.scrollTop = dragPanRef.current.scrollTop - (e.clientY - dragPanRef.current.startY);
  };

  const handleMouseUpPan = () => {
    dragPanRef.current.active = false;
  };

  return (
    <div
      className={`liquid-glass-elevated relative flex h-full w-full flex-col overflow-hidden ${
        isFullscreen ? "rounded-none" : "rounded-[26px]"
      }`}
    >
      {/* 顶栏控制岛：全屏时支持单击画布收起/唤出 */}
      {(!isFullscreen || chromeVisible) && (
        <div
          className={`cg-divider cg-panel-header flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2 text-xs sm:px-4 ${
            isFullscreen ? "absolute inset-x-0 top-0 z-30 shadow-md" : ""
          }`}
        >
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={!presentation}
              onClick={() => setSidebarOpen((v) => !v)}
              className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2.5 text-xs font-medium disabled:opacity-40 ${
                sidebarOpen ? "cg-ink-badge" : "cg-btn-secondary"
              }`}
              title="幻灯片目录"
            >
              <PanelLeft className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">目录</span>
            </button>

            <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
              <button
                type="button"
                disabled={!presentation || currentIndex <= 0}
                onClick={() => jumpToSlide(currentIndex - 1)}
                className="cg-tap cg-slot-thumb flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
                title="上一页"
              >
                <ChevronLeft className="h-3.5 w-3.5" />
              </button>
              <span className="cg-num cg-text min-w-[56px] px-1.5 text-center font-mono text-[11px] font-semibold">
                {totalSlides > 0 ? `${currentIndex + 1} / ${totalSlides}` : "—"}
              </span>
              <button
                type="button"
                disabled={!presentation || currentIndex >= totalSlides - 1}
                onClick={() => jumpToSlide(currentIndex + 1)}
                className="cg-tap cg-slot-thumb flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
                title="下一页"
              >
                <ChevronRight className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          <div className="flex items-center gap-1.5">
            <button
              type="button"
              disabled={!presentation}
              onClick={() =>
                setViewMode((m) => (m === "slide" ? "scroll" : "slide"))
              }
              className="cg-btn-secondary flex h-7 items-center gap-1 rounded-xl px-2.5 text-[11px] font-medium disabled:opacity-40"
              title="切换「单页放映 / 连续竖滑」模式"
            >
              {viewMode === "slide" ? (
                <>
                  <Rows3 className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">竖滑</span>
                </>
              ) : (
                <>
                  <Presentation className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">单页</span>
                </>
              )}
            </button>

            <div className="liquid-pill-track flex items-center gap-0.5 rounded-xl p-0.5">
              <button
                type="button"
                disabled={!presentation}
                onClick={() => setScale((s) => Math.max(0.6, +(s - 0.2).toFixed(2)))}
                className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
                title="缩小"
              >
                <ZoomOut className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                disabled={!presentation}
                onClick={() => setScale(1)}
                className="cg-tap cg-num cg-text cg-slot-thumb h-7 min-w-[46px] rounded-lg px-2 font-mono text-[11px] font-semibold disabled:opacity-40"
                title="还原 100%"
              >
                {Math.round(scale * 100)}%
              </button>
              <button
                type="button"
                disabled={!presentation}
                onClick={() => setScale((s) => Math.min(3.0, +(s + 0.2).toFixed(2)))}
                className="cg-tap cg-text-muted hover:cg-text flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-40"
                title="放大"
              >
                <ZoomIn className="h-3.5 w-3.5" />
              </button>
            </div>

            {currentSlide?.notes && (
              <button
                type="button"
                onClick={() => setShowNotes((v) => !v)}
                className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2 text-[11px] font-medium ${
                  showNotes ? "cg-ink-badge" : "cg-btn-secondary"
                }`}
                title="演讲者备注"
              >
                <StickyNote className="h-3.5 w-3.5" />
              </button>
            )}

            {onToggleFullscreen && (
              <button
                type="button"
                onClick={onToggleFullscreen}
                className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl"
                title={isFullscreen ? "退出沉浸全屏" : "沉浸全屏放映"}
              >
                {isFullscreen ? (
                  <Minimize2 className="h-3.5 w-3.5" />
                ) : (
                  <Maximize2 className="h-3.5 w-3.5" />
                )}
              </button>
            )}

            {isFullscreen && onClose && (
              <button
                type="button"
                onClick={onClose}
                className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl"
                title="关闭预览"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        </div>
      )}

      {/* 兼容提示条 */}
      {!isFullscreen && presentation && presentation.warnings.length > 0 && (
        <div className="cg-divider flex shrink-0 items-center justify-between gap-2 border-b bg-amber-50/70 px-3 py-1.5 text-[11px] text-amber-800 dark:bg-amber-950/35 dark:text-amber-200">
          <span className="truncate">{presentation.warnings[0]}</span>
        </div>
      )}

      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        {sidebarOpen && presentation && (
          <aside className="cg-divider cg-panel-sidebar z-20 flex w-[184px] shrink-0 flex-col border-r sm:w-[216px]">
            <div className="cg-divider flex items-center gap-1.5 border-b px-3 py-2 text-[11px] font-semibold">
              <LayoutGrid className="h-3.5 w-3.5" />
              <span>幻灯片 ({totalSlides})</span>
            </div>
            <div className="flex-1 space-y-1.5 overflow-auto p-2">
              {presentation.slides.map((s, idx) => (
                <button
                  key={s.index}
                  type="button"
                  onClick={() => jumpToSlide(idx)}
                  className={`cg-tap flex w-full items-center gap-2 rounded-xl px-2.5 py-2 text-left text-xs transition-colors ${
                    currentIndex === idx
                      ? "cg-card font-semibold ring-2 ring-[var(--cg-accent)]"
                      : "hover:bg-white/60 dark:hover:bg-white/[0.08]"
                  }`}
                >
                  <span className="cg-num cg-slot-thumb flex h-5 w-5 shrink-0 items-center justify-center rounded-md font-mono text-[10px] font-semibold">
                    {s.index}
                  </span>
                  <span className="truncate">{s.title}</span>
                </button>
              ))}
            </div>
          </aside>
        )}

        {/* 幻灯片画布区 */}
        <div
          ref={scrollRef}
          onMouseDown={handleMouseDownPan}
          onMouseMove={handleMouseMovePan}
          onMouseUp={handleMouseUpPan}
          onMouseLeave={handleMouseUpPan}
          onClick={(e) => {
            if (isFullscreen && e.target === scrollRef.current) {
              setChromeVisible((v) => !v);
            }
          }}
          style={{ touchAction: "pan-x pan-y" }}
          className={`cg-surface-subtle flex-1 overflow-auto ${
            scale > 1.02 ? "cursor-grab active:cursor-grabbing" : ""
          } ${isFullscreen ? "p-2 sm:p-4" : "p-3 sm:p-5"}`}
        >
          {loading ? (
            <div className="cg-text-muted flex h-full flex-col items-center justify-center gap-3 text-xs">
              <DirectoryReadLoader variant="waveform" size={26} className="cg-text" />
              <span>正在解析演示文稿与幻灯片排版...</span>
            </div>
          ) : errorMsg ? (
            <div className="cg-card mx-auto mt-12 max-w-lg rounded-3xl p-6 text-center">
              <div className="cg-icon-lens mx-auto flex h-12 w-12 items-center justify-center rounded-2xl">
                <FileWarning className="cg-text h-5 w-5" />
              </div>
              <div className="cg-text mt-3.5 text-sm font-bold">
                无法在线预览该演示文稿
              </div>
              <p className="cg-well cg-text-muted mt-2 max-h-28 overflow-auto rounded-xl p-3 text-left font-mono text-[11px] leading-relaxed break-all select-text">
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
                  onClick={() => void openExternalBrowser(entry.stream_url)}
                  className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  <span>下载原文件</span>
                </button>
              </div>
            </div>
          ) : presentation && viewMode === "slide" && currentSlide ? (
            <div
              style={{
                minWidth: `${Math.max(effectiveWidth + 16, containerSize.w - 16)}px`,
                minHeight: "100%",
              }}
              className="flex flex-col items-center justify-center gap-3"
              onClick={() => {
                if (isFullscreen) setChromeVisible((v) => !v);
              }}
            >
              <SlideCanvas
                slide={currentSlide}
                slideWidthPt={presentation.slideWidthPt}
                slideHeightPt={presentation.slideHeightPt}
                renderWidthPx={effectiveWidth}
              />
              {showNotes && currentSlide.notes && (
                <div
                  style={{ width: `${Math.min(effectiveWidth, 860)}px` }}
                  className="cg-card rounded-2xl p-3 text-xs leading-relaxed"
                >
                  <div className="cg-text-muted mb-1 text-[10px] font-semibold">
                    第 {currentSlide.index} 页 · 演讲者备注
                  </div>
                  <p className="cg-text whitespace-pre-wrap">{currentSlide.notes}</p>
                </div>
              )}
            </div>
          ) : (
            presentation && (
              <div
                style={{
                  minWidth: `${Math.max(effectiveWidth + 16, containerSize.w - 16)}px`,
                }}
                className="flex flex-col items-center gap-4 pb-8"
                onClick={() => {
                  if (isFullscreen) setChromeVisible((v) => !v);
                }}
              >
                {presentation.slides.map((slide, idx) => (
                  <div
                    key={slide.index}
                    data-ppt-slide={idx}
                    onMouseEnter={() => setCurrentIndex(idx)}
                    className="flex flex-col items-center gap-2"
                  >
                    <SlideCanvas
                      slide={slide}
                      slideWidthPt={presentation.slideWidthPt}
                      slideHeightPt={presentation.slideHeightPt}
                      renderWidthPx={effectiveWidth}
                    />
                    {showNotes && slide.notes && (
                      <div
                        style={{ width: `${effectiveWidth}px` }}
                        className="cg-card rounded-xl px-3 py-2 text-[11px] leading-relaxed"
                      >
                        <span className="cg-text-muted mr-1.5 font-semibold">备注：</span>
                        <span className="cg-text">{slide.notes}</span>
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )
          )}
        </div>
      </div>

      {/* 全屏底部悬浮翻页胶囊 */}
      {isFullscreen && presentation && !chromeVisible && (
        <div className="pointer-events-none absolute inset-x-0 bottom-3 z-20 flex justify-center">
          <div className="cg-card pointer-events-auto flex items-center gap-2 rounded-full px-3 py-1 text-[11px] font-medium shadow-md">
            <span className="cg-num font-mono">
              {currentIndex + 1} / {totalSlides}
            </span>
            <span className="cg-text-muted">· 轻点唤出控制栏</span>
          </div>
        </div>
      )}
    </div>
  );
}
