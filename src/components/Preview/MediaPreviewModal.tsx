import { isSubtitle, transcript } from "../../library/read/text";
import { addFiles, useLibrary } from "../../library/store";
import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { AnimatePresence, motion } from "framer-motion";
import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  Copy,
  Download,
  FileSpreadsheet,
  FileText,
  Music,
  RotateCw,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import {
  formatBytes,
  SPRING_LIQUID,
  SPRING_SHEET_ELASTIC,
  type FsEntry,
  type MountedDriveSummary,
} from "../../types/cloud";
import { isArchiveFile, isPdfFile, isPptFile, isWordFile } from "../../utils/cloudBinary";
import { isAndroidBridgeAvailable, setAndroidImmersiveFullscreen } from "../../utils/androidBridge";
import { copyTextSafe, openExternalBrowser } from "../../utils/external";
import { triggerHaptic } from "../../utils/haptics";
import { recordFileOpened } from "../../utils/recentActivity";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";

const PdfPreviewViewer = lazy(() => import("./PdfPreviewViewer"));
const WordDocumentViewer = lazy(() => import("./WordDocumentViewer"));
const PptPreviewViewer = lazy(() => import("./PptPreviewViewer"));
const ArchivePreviewViewer = lazy(() => import("./ArchivePreviewViewer"));
const VideoPlayerView = lazy(() => import("./VideoPlayerView"));

type InlinePreview = { kind: "video" } | { kind: "text"; text: string };

interface MediaPreviewModalProps {
  entry: FsEntry | null;
  siblings: FsEntry[];
  drives?: MountedDriveSummary[];
  currentPath?: string;
  onSelectEntry: (next: FsEntry) => void;
  onClose: () => void;
  onOpenTransferBasket?: () => void;
  onFileSaved?: (
    savedPath: string,
    parentDir: string,
    newSize: number,
    isNewCopy: boolean
  ) => void;
  onToast: (msg: string) => void;
}

export function MediaPreviewModal({
  entry,
  siblings,
  drives,
  currentPath,
  onSelectEntry,
  onClose,
  onOpenTransferBasket,
  onFileSaved,
  onToast,
}: MediaPreviewModalProps) {
  const [zoom, setZoom] = useState(1);
  const [rotation, setRotation] = useState(0);
  const [inlinePreview, setInlinePreview] = useState<{
    entry: FsEntry;
    content: InlinePreview;
  } | null>(null);
  const [liveMediaUrl, setLiveMediaUrl] = useState<string>("");
  const [docFullscreen, setDocFullscreen] = useState(false);
  const [docDirty, setDocDirty] = useState(false);
  const [docEditing, setDocEditing] = useState(false);
  const [pendingLeaveAction, setPendingLeaveAction] = useState<
    (() => void) | null
  >(null);

  const previewableSiblings = siblings.filter((s) => !s.is_dir);
  const currentIdx = entry
    ? previewableSiblings.findIndex((s) => s.full_path === entry.full_path)
    : -1;
  const hasPrev = currentIdx > 0;
  const hasNext = currentIdx >= 0 && currentIdx < previewableSiblings.length - 1;

  const isPdf = Boolean(entry && isPdfFile(entry.name));
  const isWord = Boolean(entry && isWordFile(entry.name));
  const isPpt = Boolean(entry && isPptFile(entry.name));
  const isArchive = Boolean(
    entry && (entry.category === "archive" || isArchiveFile(entry.name))
  );
  const isRichDoc = isPdf || isWord || isPpt || isArchive;
  const content = inlinePreview?.entry === entry ? inlinePreview?.content : undefined;
  const isVideo = entry?.category === "video" || content?.kind === "video";
  const playbackEntry = useMemo(() => entry && content?.kind === "video"
    ? { ...entry, category: "video" as const } : entry, [entry, content]);
  const canPreviewInline = Boolean(entry && !isRichDoc && entry.category !== "video" && (
    entry.category === "code" || /\.(srt|vtt|ts)$/i.test(entry.name) ||
    (entry.category === "document" && /\.(txt|md|markdown|csv|log|ini|conf|json)$/i.test(entry.name))
  ));

  // 同步跨端真正沉浸全屏状态（Android 隐藏系统状态栏/导航栏不锁横屏；桌面调用原生全屏并自动还原）
  useEffect(() => {
    const active = Boolean(entry && isRichDoc && docFullscreen);
    if (isAndroidBridgeAvailable()) {
      setAndroidImmersiveFullscreen(active, false);
    } else if (typeof window !== "undefined") {
      try {
        void getCurrentWindow().setFullscreen(active).catch(() => {
          if (active) {
            void document.documentElement.requestFullscreen?.().catch(() => {});
          } else if (document.fullscreenElement) {
            void document.exitFullscreen?.().catch(() => {});
          }
        });
      } catch {
        // ignore non-tauri environment
      }
    }
    return () => {
      if (!active) return;
      if (isAndroidBridgeAvailable()) {
        setAndroidImmersiveFullscreen(false, false);
      } else if (typeof window !== "undefined") {
        try {
          void getCurrentWindow().setFullscreen(false).catch(() => {});
        } catch {
          // ignore
        }
        if (document.fullscreenElement) {
          void document.exitFullscreen?.().catch(() => {});
        }
      }
    };
  }, [entry, isRichDoc, docFullscreen]);

  const requestGuardedAction = useCallback(
    (action: () => void) => {
      if (docDirty) {
        setPendingLeaveAction(() => action);
        return;
      }
      action();
    },
    [docDirty]
  );

  const requestClose = useCallback(() => {
    requestGuardedAction(() => {
      setDocFullscreen(false);
      setDocDirty(false);
      setDocEditing(false);
      onClose();
    });
  }, [requestGuardedAction, onClose]);

  const requestSelectEntry = useCallback(
    (next: FsEntry) => {
      requestGuardedAction(() => {
        setDocDirty(false);
        setDocEditing(false);
        onSelectEntry(next);
      });
    },
    [requestGuardedAction, onSelectEntry]
  );

  useEffect(() => {
    setZoom(1);
    setRotation(0);
    setInlinePreview(null);
    setLiveMediaUrl(entry?.stream_url || "");
    setDocDirty(false);
    setDocEditing(false);
    setPendingLeaveAction(null);
    if (!entry) {
      setDocFullscreen(false);
      return;
    }
    if (entry.category !== "video" && !/\.ts$/i.test(entry.name)) recordFileOpened(entry, "opened");

    let cancelled = false;
    if (!isRichDoc && (entry.category === "image" || entry.category === "audio")) {
      invoke<string>("fs_get_gateway_stream_url", { fullPath: entry.full_path })
        .then((gwUrl) => {
          if (!cancelled && gwUrl) setLiveMediaUrl(gwUrl);
        })
        .catch(() => {});
    }

    if (canPreviewInline) {
      invoke<InlinePreview>("fs_preview_content", { fullPath: entry.full_path })
        .then((content) => {
          if (!cancelled) {
            if (content.kind === "text" && /\.ts$/i.test(entry.name)) recordFileOpened(entry, "opened");
            setInlinePreview({ entry, content });
          }
        })
        .catch((err) => {
          if (!cancelled) {
            setInlinePreview({ entry, content: { kind: "text", text: `无法预览文件：${String(err)}` } });
          }
        });
    }
    return () => {
      cancelled = true;
    };
  }, [entry, isRichDoc, canPreviewInline]);

  useEffect(() => {
    if (!entry) return;
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const inEditable = Boolean(
        target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable)
      );

      if (e.key === "Escape") {
        if (pendingLeaveAction) {
          setPendingLeaveAction(null);
          return;
        }
        if (docFullscreen) {
          setDocFullscreen(false);
          return;
        }
        requestClose();
        return;
      }

      if (isVideo || isRichDoc || docEditing || inEditable) return;
      if (e.key === "ArrowLeft" && hasPrev) {
        requestSelectEntry(previewableSiblings[currentIdx - 1]);
      }
      if (e.key === "ArrowRight" && hasNext) {
        requestSelectEntry(previewableSiblings[currentIdx + 1]);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    entry,
    isVideo,
    docEditing,
    docFullscreen,
    pendingLeaveAction,
    hasPrev,
    hasNext,
    currentIdx,
    previewableSiblings,
    requestClose,
    requestSelectEntry,
  ]);

  const handleCopyUrl = async () => {
    if (!entry) return;
    const ok = await copyTextSafe(entry.stream_url);
    onToast(ok ? "流媒体直链已复制至剪贴板" : "复制直链失败");
  };

  const handleDownload = async () => {
    if (!entry) return;
    const ok = await openExternalBrowser(entry.stream_url);
    if (!ok) {
      await copyTextSafe(entry.stream_url);
      onToast("已复制文件直链，请在系统浏览器中打开下载");
    }
  };

  const maxWidthClass = isRichDoc
    ? docFullscreen
      ? "max-w-none"
      : "max-w-6xl"
    : "max-w-5xl";

  return (
    <AnimatePresence>
      {entry && (
        <div
          className={`fixed inset-0 z-50 flex flex-col items-center justify-center ${
            docFullscreen && isRichDoc
              ? "p-0"
              : "px-2 pt-[calc(0.5rem+var(--cg-safe-top,0px))] pb-[calc(0.5rem+var(--cg-safe-bottom,0px))] sm:p-4 md:p-6"
          }`}
        >
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.16 }}
            onClick={requestClose}
            className="cg-overlay fixed inset-0"
          />

          {/* 视频模式拥有自带自动隐藏顶栏；沉浸全屏文档模式隐藏外框顶栏以最大化画布 */}
          {!isVideo && !(docFullscreen && isRichDoc) && (
            <motion.div
              initial={{ opacity: 0, y: -10 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -10 }}
              transition={SPRING_LIQUID}
              className={`liquid-glass-elevated cg-text relative z-20 mb-2.5 flex w-full ${maxWidthClass} items-center justify-between gap-3 overflow-hidden rounded-[22px] px-4 py-2.5 sm:px-5`}
            >
              <div
                aria-hidden="true"
                className="liquid-refract-rim absolute inset-x-8 top-0 h-[1px]"
              />
              <div className="min-w-0">
                <div className="cg-text flex items-center gap-2 truncate text-sm font-bold">
                  <span className="truncate">{entry.name}</span>
                  {docDirty && (
                    <span className="shrink-0 rounded-full bg-amber-100 px-2 py-0.5 text-[10px] font-semibold text-amber-800">
                      未保存
                    </span>
                  )}
                </div>
                <div className="cg-num cg-text-muted truncate font-mono text-[11px]">
                  {formatBytes(entry.size)} · {entry.full_path}
                </div>
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                {entry.category === "image" && (
                  <div className="liquid-pill-track mr-1 flex items-center gap-0.5 rounded-full p-0.5">
                    <button
                      type="button"
                      onClick={() =>
                        setZoom((z) => Math.max(0.4, +(z - 0.25).toFixed(2)))
                      }
                      className="cg-tap cg-text-muted hover:cg-text rounded-full p-1.5"
                      title="缩小"
                    >
                      <ZoomOut className="h-3.5 w-3.5" />
                    </button>
                    <span className="cg-num cg-slot-thumb hidden min-w-11 rounded-full px-2 py-0.5 text-center font-mono text-[11px] font-semibold sm:inline">
                      {Math.round(zoom * 100)}%
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        setZoom((z) => Math.min(4, +(z + 0.25).toFixed(2)))
                      }
                      className="cg-tap cg-text-muted hover:cg-text rounded-full p-1.5"
                      title="放大"
                    >
                      <ZoomIn className="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onClick={() => setRotation((r) => (r + 90) % 360)}
                      className="cg-tap cg-text-muted hover:cg-text rounded-full p-1.5"
                      title="旋转 90°"
                    >
                      <RotateCw className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}

                <button
                  type="button"
                  onClick={handleCopyUrl}
                  className="cg-btn-ghost flex h-8 w-8 items-center justify-center rounded-xl"
                  title="复制流媒体直链"
                >
                  <Copy className="h-4 w-4" />
                </button>
                <button
                  type="button"
                  onClick={handleDownload}
                  className="cg-btn-ghost flex h-8 w-8 items-center justify-center rounded-xl"
                  title="原文件下载"
                >
                  <Download className="h-4 w-4" />
                </button>
                <button
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    requestClose();
                  }}
                  className="cg-btn-secondary ml-0.5 flex h-8 w-8 items-center justify-center rounded-xl"
                  title="关闭 (Esc)"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
            </motion.div>
          )}

          {/* 中央媒体画布 */}
          <motion.div
            initial={{ opacity: 0, scale: 0.94, y: 16 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.95, y: 10 }}
            transition={SPRING_SHEET_ELASTIC}
            className={`cg-gpu-layer relative z-10 flex w-full ${maxWidthClass} min-h-0 flex-1 items-center justify-center overflow-hidden ${
              docFullscreen && isRichDoc ? "rounded-none" : "rounded-[28px]"
            }`}
          >
            {/* 非视频且非 PDF/Word 时展示左右快速切换圆钮，杜绝遮挡文档与编辑区 */}
            {!isVideo && !isRichDoc && hasPrev && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  requestSelectEntry(previewableSiblings[currentIdx - 1]);
                }}
                className="liquid-glass cg-tap cg-text absolute left-3 z-30 rounded-full p-2.5 sm:left-4 sm:p-3"
                title="上一个文件 (←)"
              >
                <ChevronLeft className="h-5 w-5" />
              </button>
            )}

            {!isVideo && !isRichDoc && hasNext && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  requestSelectEntry(previewableSiblings[currentIdx + 1]);
                }}
                className="liquid-glass cg-tap cg-text absolute right-3 z-30 rounded-full p-2.5 sm:right-4 sm:p-3"
                title="下一个文件 (→)"
              >
                <ChevronRight className="h-5 w-5" />
              </button>
            )}

            {/* 1. PDF 高清专业阅读器（按需懒加载） */}
            {isPdf && (
              <Suspense
                fallback={
                  <div className="liquid-glass-elevated flex h-full w-full items-center justify-center gap-2.5 rounded-[26px] text-xs">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={22}
                      className="cg-text"
                    />
                    <span>正在加载高清 PDF 阅读引擎...</span>
                  </div>
                }
              >
                <PdfPreviewViewer
                  entry={entry}
                  isFullscreen={docFullscreen}
                  onToggleFullscreen={() => setDocFullscreen((v) => !v)}
                  onClose={requestClose}
                  onToast={onToast}
                />
              </Suspense>
            )}

            {/* 1b. Word 高保真阅读 & 在线编辑工坊（按需懒加载） */}
            {!isPdf && isWord && (
              <Suspense
                fallback={
                  <div className="liquid-glass-elevated flex h-full w-full items-center justify-center gap-2.5 rounded-[26px] text-xs">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={22}
                      className="cg-text"
                    />
                    <span>正在加载 Word 阅读与编辑工坊...</span>
                  </div>
                }
              >
                <WordDocumentViewer
                  entry={entry}
                  isFullscreen={docFullscreen}
                  onToggleFullscreen={() => setDocFullscreen((v) => !v)}
                  onDirtyChange={setDocDirty}
                  onEditingChange={setDocEditing}
                  onFileSaved={onFileSaved}
                  onToast={onToast}
                />
              </Suspense>
            )}

            {/* 1c. PowerPoint (.pptx / .ppt) 在线演示文稿预览器（按需懒加载） */}
            {!isPdf && !isWord && isPpt && (
              <Suspense
                fallback={
                  <div className="liquid-glass-elevated flex h-full w-full items-center justify-center gap-2.5 rounded-[26px] text-xs">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={22}
                      className="cg-text"
                    />
                    <span>正在加载 PPT 演示文稿预览引擎...</span>
                  </div>
                }
              >
                <PptPreviewViewer
                  entry={entry}
                  isFullscreen={docFullscreen}
                  onToggleFullscreen={() => setDocFullscreen((v) => !v)}
                  onClose={requestClose}
                  onToast={onToast}
                />
              </Suspense>
            )}

            {/* 1d. 网盘压缩包在线解析浏览 & 解压回存工作台（按需懒加载） */}
            {!isPdf && !isWord && !isPpt && isArchive && (
              <Suspense
                fallback={
                  <div className="liquid-glass-elevated flex h-full w-full items-center justify-center gap-2.5 rounded-[26px] text-xs">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={22}
                      className="cg-text"
                    />
                    <span>正在加载压缩包在线解析器...</span>
                  </div>
                }
              >
                <ArchivePreviewViewer
                  entry={entry}
                  drives={drives}
                  currentPath={currentPath}
                  onOpenTransferBasket={onOpenTransferBasket}
                  onClose={requestClose}
                  onToast={onToast}
                />
              </Suspense>
            )}

            {/* 2. 真全屏铺满 · 倍速 · 夸克 SVIP+ 原画视频播放器（按需懒加载） */}
            {!isRichDoc && isVideo && playbackEntry && (
              <Suspense
                fallback={
                  <div className="flex h-[70vh] w-full max-w-5xl items-center justify-center gap-2.5 rounded-[26px] bg-black text-xs text-white">
                    <DirectoryReadLoader variant="waveform" size={22} />
                    <span>正在启动高清视频播放器...</span>
                  </div>
                }
              >
                <VideoPlayerView
                  entry={playbackEntry}
                  hasPrev={hasPrev}
                  hasNext={hasNext}
                  onPrev={() =>
                    hasPrev &&
                    requestSelectEntry(previewableSiblings[currentIdx - 1])
                  }
                  onNext={() =>
                    hasNext &&
                    requestSelectEntry(previewableSiblings[currentIdx + 1])
                  }
                  onClose={requestClose}
                  onToast={onToast}
                />
              </Suspense>
            )}

            {/* 3. 图片灯箱 */}
            {!isRichDoc && entry.category === "image" && (
              <div
                onWheel={(e) => {
                  const delta = e.deltaY < 0 ? 0.15 : -0.15;
                  setZoom((z) =>
                    Math.min(4, Math.max(0.4, +(z + delta).toFixed(2)))
                  );
                }}
                className="flex h-full w-full items-center justify-center overflow-hidden p-4"
              >
                <img
                  src={liveMediaUrl || entry.stream_url}
                  alt={entry.name}
                  decoding="async"
                  style={{
                    transform: `translate3d(0, 0, 0) scale(${zoom}) rotate(${rotation}deg)`,
                    transition: "transform 160ms cubic-bezier(0.22, 1, 0.36, 1)",
                  }}
                  className="max-h-[76vh] max-w-full rounded-2xl object-contain shadow-xl"
                />
              </div>
            )}

            {/* 4. 音频流媒体播放器 */}
            {!isRichDoc && entry.category === "audio" && (
              <div className="liquid-glass-elevated cg-text flex w-full max-w-md flex-col items-center rounded-[32px] p-8 text-center">
                <motion.div
                  animate={{ rotate: 360 }}
                  transition={{ duration: 16, repeat: Infinity, ease: "linear" }}
                  className="liquid-glass flex h-36 w-36 items-center justify-center rounded-full"
                >
                  <Music className="cg-text h-14 w-14" />
                </motion.div>
                <div className="cg-text mt-5 max-w-full truncate text-base font-semibold">
                  {entry.name}
                </div>
                <div className="cg-text-muted mt-1 text-xs">
                  {formatBytes(entry.size)} · 在线无损流式播放
                </div>
                <audio
                  key={liveMediaUrl || entry.stream_url}
                  src={liveMediaUrl || entry.stream_url}
                  controls
                  autoPlay
                  className="mt-6 w-full"
                />
              </div>
            )}

            {/* 5. 文本 / 代码速览 */}
            {!isVideo && canPreviewInline ? (
              <div className="liquid-glass-elevated cg-text mx-auto h-[74vh] w-full max-w-[720px] overflow-auto rounded-[24px] p-6">
                {content?.kind === "text" ? (
                  isSubtitle(entry.name) ? <SubtitlePreview entry={entry} raw={content.text} open={onSelectEntry} /> : (
                  <pre className="cg-text whitespace-pre-wrap break-words font-mono text-xs leading-relaxed">
                    {content.text}
                  </pre>)
                ) : (
                  <div className="cg-text-muted flex h-full items-center justify-center gap-2.5 text-sm">
                    <DirectoryReadLoader
                      variant="waveform"
                      size={22}
                      className="cg-text"
                    />
                    <span>正在加载文件内容...</span>
                  </div>
                )}
              </div>
            ) : (
              !isRichDoc &&
              entry.category !== "image" &&
              !isVideo &&
              entry.category !== "audio" && (
                <div className="liquid-glass-elevated cg-text flex max-w-md flex-col items-center rounded-[28px] p-8 text-center">
                  <div className="cg-icon-lens flex h-16 w-16 items-center justify-center rounded-3xl">
                    {/\.xlsx?$/i.test(entry.name) ? (
                      <FileSpreadsheet className="cg-text h-8 w-8" />
                    ) : (
                      <FileText className="cg-text h-8 w-8" />
                    )}
                  </div>
                  <h3 className="cg-text mt-4 text-base font-semibold">
                    {entry.name}
                  </h3>
                  <p className="cg-text-muted mt-1 text-xs">
                    文件大小：{formatBytes(entry.size)}
                  </p>

                  <div className="mt-5 flex flex-wrap items-center justify-center gap-2.5">
                    <button
                      type="button"
                      onClick={handleDownload}
                      className="cg-btn-primary inline-flex items-center gap-2 rounded-full px-5 py-2.5 text-xs font-semibold"
                    >
                      <Download className="h-4 w-4" />
                      <span>下载原文件</span>
                    </button>
                  </div>
                </div>
              )
            )}
          </motion.div>

          {/* 未保存修改防误关确认浮窗 */}
          {pendingLeaveAction && (
            <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/25 p-4">
              <div className="liquid-glass-elevated w-full max-w-sm rounded-[24px] p-5 text-center">
                <div className="mx-auto flex h-11 w-11 items-center justify-center rounded-2xl bg-amber-50 text-amber-600 ring-1 ring-amber-200/80">
                  <AlertTriangle className="h-5 w-5" />
                </div>
                <h4 className="cg-text mt-3 text-sm font-bold">
                  文档有尚未保存的更改
                </h4>
                <p className="cg-text-muted mt-1 text-xs leading-relaxed">
                  现在离开将放弃未保存的编辑内容。建议先点击「保存回云盘」或「另存副本」。
                </p>
                <div className="mt-4 flex items-center justify-center gap-2">
                  <button
                    type="button"
                    onClick={() => setPendingLeaveAction(null)}
                    className="cg-btn-primary flex-1 rounded-xl py-2 text-xs font-semibold"
                  >
                    继续编辑
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      const fn = pendingLeaveAction;
                      setPendingLeaveAction(null);
                      fn();
                    }}
                    className="cg-btn-secondary flex-1 rounded-xl py-2 text-xs font-semibold text-rose-600"
                  >
                    放弃并离开
                  </button>
                </div>
              </div>
            </div>
          )}
        </div>
      )}
    </AnimatePresence>
  );
}

function SubtitlePreview({entry,raw,open}:{entry:FsEntry;raw:string;open:(entry:FsEntry)=>void}) {
  const member = useLibrary().get(entry.full_path)?.member.value;
  const [error,setError] = useState(false);
  return <>
    <button className="cg-btn-secondary mb-4 rounded-full px-4 py-2 text-sm" onClick={async () => {
        try {
          if (!member) await addFiles([entry]);
          open({...entry,libraryOpen:true});
        } catch { setError(true); }
      }}>
      {member ? "在 Read 中阅读" : error ? "加入失败，重试" : "加入 Read 并阅读"}
    </button>
    <article className="whitespace-pre-wrap break-words text-base leading-8 select-text">{transcript(raw)}</article>
  </>;
}
