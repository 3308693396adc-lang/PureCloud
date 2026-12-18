import { refreshTogether } from "../../library/sync";
import { useCustomCover } from "../../library/covers";
import { hideHistory, useLibrary } from "../../library/store";
import { history } from "../../library/model";
import { LibraryMark } from "../../library/LibraryMark";
import { memo, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { motion } from "framer-motion";
import {
  ChevronDown,
  ChevronUp,
  Clock,
  FolderOpen,
  Play,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";
import {
  formatBytes,
  SPRING_POPOVER,
  type FsEntry,
  type MountedDriveSummary,
} from "../../types/cloud";
import { splitParentAndName } from "../../utils/cloudBinary";
import {
  enqueueMissingCovers,
  enqueueVideoCoverFallback,
} from "../../utils/coverGenerator";
import { triggerHaptic } from "../../utils/haptics";
import {
  clearRecentItems,
  isInternalSyncSystemFile,
  isOpenedOrWatchedVideo,
  removeRecentItem,
  toFsEntry,
  useRecentActivity,
  type RecentActivityItem,
  type RecentActivitySource,
} from "../../utils/recentActivity";
import { EntryThumbnail } from "../ui/EntryThumbnail";
import { DriveBrandIcon } from "../ui/FileTypeIcon";

interface HomeWorkspaceProps {
  drives: MountedDriveSummary[];
  onOpenEntry: (entry: FsEntry) => void;
  onNavigateDir: (dirPath: string) => void;
  onPrefetchVideo?: (fullPath: string) => void;
  onToast?: (msg: string) => void;
}

const SOURCE_LABELS: Record<RecentActivitySource, string> = {
  opened: "最近打开",
  saved: "转存保存",
  uploaded: "已上传",
  converted: "格式转换",
  synced: "云端更新",
};

function formatDurationClock(sec?: number): string {
  if (!sec || !Number.isFinite(sec) || sec <= 0) return "00:00";
  const total = Math.floor(sec);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function formatRelativeTime(ts: number): string {
  if (!ts || !Number.isFinite(ts)) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 60) return "刚刚";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)} 分钟前`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)} 小时前`;
  const days = Math.floor(diffSec / 86400);
  if (days === 1) return "昨天";
  if (days < 15) return `${days} 天前`;
  const d = new Date(ts);
  return `${d.getMonth() + 1}-${d.getDate()}`;
}

function computeProgressPct(item: RecentActivityItem): number {
  if (!item.playbackTime || !item.duration || item.duration <= 0) return 0;
  return Math.max(0, Math.min(100, (item.playbackTime / item.duration) * 100));
}

const VideoPosterImage = memo(function VideoPosterImage({
  item,
  src,
}: {
  item: RecentActivityItem;
  src: string;
}) {
  const [okSrc, setOkSrc] = useState("");
  const [badSrc, setBadSrc] = useState("");
  const [recoveredSrc, setRecoveredSrc] = useState("");
  const [recoveryAttempted, setRecoveryAttempted] = useState(false);

  const custom = useCustomCover(item);
  const effectiveSrc = custom.url || src || recoveredSrc;

  useEffect(() => {
    setBadSrc("");
    setRecoveredSrc("");
    setRecoveryAttempted(false);
  }, [item.full_path, src]);

  // 无初始封面时立即向本地网关请求自愈封面 URL（命中磁盘缓存 / OpenList 刷新 / FFmpeg 首帧）
  useEffect(() => {
    if (effectiveSrc || recoveryAttempted) return;
    let alive = true;
    setRecoveryAttempted(true);
    invoke<string>("fs_get_video_cover_url", {
      fullPath: item.full_path,
      driveKind: item.drive_kind,
    })
      .then((gwCoverUrl) => {
        if (!alive) return;
        if (gwCoverUrl) {
          setRecoveredSrc(gwCoverUrl);
        } else {
          enqueueVideoCoverFallback(item);
        }
      })
      .catch(() => {
        if (alive) enqueueVideoCoverFallback(item);
      });
    return () => {
      alive = false;
    };
  }, [effectiveSrc, recoveryAttempted, item]);

  const handleLoadFailure = (failedUrl: string) => {
    setBadSrc(failedUrl);
    if (!recoveryAttempted) {
      setRecoveryAttempted(true);
      invoke<string>("fs_get_video_cover_url", {
        fullPath: item.full_path,
        driveKind: item.drive_kind,
      })
        .then((gwCoverUrl) => {
          if (gwCoverUrl && gwCoverUrl !== failedUrl) {
            setRecoveredSrc(gwCoverUrl);
            setBadSrc("");
          } else {
            enqueueVideoCoverFallback(item);
          }
        })
        .catch(() => {
          enqueueVideoCoverFallback(item);
        });
    } else {
      enqueueVideoCoverFallback(item);
    }
  };

  if (!effectiveSrc || badSrc === effectiveSrc) return null;
  const loaded = okSrc === effectiveSrc;

  return (
    <img
      src={effectiveSrc}
      alt=""
      loading="lazy"
      decoding="async"
      onLoad={(e) => {
        if (
          e.currentTarget.naturalWidth > 0 &&
          e.currentTarget.naturalHeight > 0
        ) {
          setOkSrc(effectiveSrc);
        } else {
          handleLoadFailure(effectiveSrc);
        }
      }}
      onError={() => handleLoadFailure(effectiveSrc)}
      className={`absolute inset-0 h-full w-full object-cover transition-opacity duration-150 ${
        loaded ? "opacity-100" : "opacity-0"
      }`}
    />
  );
});

export const HomeWorkspace = memo(function HomeWorkspace({
  drives,
  onOpenEntry,
  onNavigateDir,
  onPrefetchVideo,
  onToast,
}: HomeWorkspaceProps) {
  const recentItems = useRecentActivity();
  const [manualRefreshing, setManualRefreshing] = useState(false);
  const [fileFilter, setFileFilter] = useState<"all" | "docs" | "saved">("all");
  // 最近视频三态视图：compact(默认紧凑高度、支持框内滑动显示更多，不撑爆整屏) / expanded(拉高视窗) / collapsed(收起成摘要条)
  const [recentVideosMode, setRecentVideosMode] = useState<
    "compact" | "expanded" | "collapsed"
  >("compact");
  // 最近文件三态视图：compact(默认收起为紧凑高度、支持内部往下滑) / expanded(展开更高滑动区) / collapsed(折叠成极简摘要条)
  const [recentListMode, setRecentListMode] = useState<
    "compact" | "expanded" | "collapsed"
  >("compact");

  const library = useLibrary();
  const recentVideos = useMemo(() => {
    const posters = new Map(recentItems.map(it => [it.full_path, it]));
    return history([...library.values()]).map(({ ref, position }): RecentActivityItem => {
      const poster = posters.get(ref.full_path);
      return {
        ...ref, is_dir: false, source: "opened", updatedAt: position.at,
        playbackTime: position.value, duration: position.total,
        thumb: poster?.thumb ?? "", stream_url: "",
        lastFrameDataUrl: poster?.lastFrameDataUrl, coverDataUrl: poster?.coverDataUrl,
      };
    });
  }, [library, recentItems]);

  const recentFiles = useMemo(() => {
    return recentItems.filter((it) => {
      if (isInternalSyncSystemFile(it.full_path, it.name)) {
        return false;
      }
      if (fileFilter === "docs") {
        return it.category === "document" || it.category === "code";
      }
      if (fileFilter === "saved") {
        return (
          it.source === "saved" ||
          it.source === "uploaded" ||
          it.source === "converted"
        );
      }
      // 首页默认「全部」视图中同样不展示未打开观看的批量转存/同步视频
      if (it.category === "video" && !isOpenedOrWatchedVideo(it)) {
        return false;
      }
      return true;
    });
  }, [recentItems, fileFilter]);

  const coverSeedFiles = useMemo(() => recentFiles.slice(0, 12), [recentFiles]);

  // 为缺少官方缩略图的 PDF / 图片在后台单并发低流量生成持久封面
  useEffect(() => {
    if (coverSeedFiles.length > 0) {
      enqueueMissingCovers(coverSeedFiles);
    }
  }, [coverSeedFiles]);

  // 静默预热前 3 个最近视频的直链/连接池（零流量元数据预热），确保首页点开即秒播
  const topRecentVideoPathsKey = useMemo(
    () =>
      recentVideos
        .slice(0, 3)
        .map((v) => v.full_path)
        .join("|"),
    [recentVideos]
  );

  useEffect(() => {
    if (!onPrefetchVideo || !topRecentVideoPathsKey) return;
    const paths = topRecentVideoPathsKey.split("|").filter(Boolean);
    const timer = window.setTimeout(() => {
      for (const p of paths) {
        onPrefetchVideo(p);
      }
    }, 350);
    return () => window.clearTimeout(timer);
  }, [onPrefetchVideo, topRecentVideoPathsKey]);

  const visibleDrives = useMemo(
    () => drives.filter((d) => !d.disabled && d.show_on_home !== false),
    [drives]
  );

  const handleManualSync = async () => {
    if (manualRefreshing) return;
    triggerHaptic("light");
    setManualRefreshing(true);
    try {
      const res = await refreshTogether();
      if (onToast && res.summaryText) {
        onToast(res.summaryText);
      }
    } finally {
      setManualRefreshing(false);
    }
  };

  return (
    <div className="space-y-5 pb-4">
      {/* ==================== 1. 最近视频（同步三盘最近观看/更新 & 夸克官方软件播放进度） ==================== */}
      <section>
        <div className="mb-2.5 flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <h2 className="cg-text text-[15px] font-bold tracking-tight">
              最近视频
            </h2>
            {recentVideos.length > 0 && (
              <span className="cg-num cg-ink-tint cg-text rounded-full px-2 py-0.5 text-[10.5px] font-semibold">
                {recentVideos.length}
              </span>
            )}
          </div>

          <div className="flex items-center gap-1">
            <button
              type="button"
              disabled={manualRefreshing}
              onClick={() => {
                void handleManualSync();
              }}
              title="刷新最近记录"
              className="cg-btn-ghost inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium disabled:opacity-50"
            >
              <RefreshCw className="h-3 w-3" />
              <span>刷新</span>
            </button>

            {recentVideos.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  setRecentVideosMode((cur) =>
                    cur === "collapsed" ? "compact" : "collapsed"
                  );
                }}
                className="cg-btn-ghost inline-flex items-center gap-0.5 rounded-lg px-2 py-1 text-[11px] font-medium"
              >
                {recentVideosMode === "collapsed" ? (
                  <>
                    <ChevronDown className="h-3.5 w-3.5" />
                    <span>展开</span>
                  </>
                ) : (
                  <>
                    <ChevronUp className="h-3.5 w-3.5" />
                    <span>收起</span>
                  </>
                )}
              </button>
            )}

            {recentVideos.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  hideHistory();
                }}
                className="cg-btn-ghost rounded-lg px-2 py-1 text-[11px] font-medium"
              >
                清空
              </button>
            )}
          </div>
        </div>

        {recentVideos.length === 0 ? (
          <div className="cg-card flex items-center justify-between gap-3 rounded-2xl px-4 py-3 text-xs">
            <div className="flex min-w-0 items-center gap-2.5">
              <span className="cg-icon-tray flex h-8 w-8 shrink-0 items-center justify-center rounded-xl">
                <Play className="ml-0.5 h-3.5 w-3.5" />
              </span>
              <div className="cg-text-muted truncate text-[12.5px] font-medium">
                暂无观看记录
              </div>
            </div>
            {visibleDrives[0] && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  onNavigateDir(visibleDrives[0].mount_path);
                }}
                className="cg-btn-secondary shrink-0 rounded-xl px-3 py-1.5 text-[11px] font-semibold"
              >
                去网盘
              </button>
            )}
          </div>
        ) : recentVideosMode === "collapsed" ? (
          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              setRecentVideosMode("compact");
            }}
            className="cg-card cg-tap flex w-full items-center justify-between rounded-2xl px-4 py-3 text-left"
          >
            <div className="flex min-w-0 items-center gap-2.5">
              <Play className="cg-text-muted h-4 w-4 shrink-0" />
              <span className="cg-text truncate text-xs font-semibold">
                已收起 {recentVideos.length} 部视频
              </span>
            </div>
            <span className="cg-text-muted inline-flex shrink-0 items-center gap-1 text-[11px] font-medium">
              <span>展开</span>
              <ChevronDown className="h-3.5 w-3.5" />
            </span>
          </button>
        ) : (
          <div className="liquid-surface overflow-hidden rounded-[22px] lg:rounded-[24px]">
            {/* 移动端紧凑 2 列并排可滑、桌面端外凸内平 4 列视频卡 */}
            <div
              className={`overscroll-contain p-2.5 sm:p-3.5 ${
                recentVideos.length > 4
                  ? recentVideosMode === "expanded"
                    ? "sm:max-h-[500px] sm:overflow-y-auto lg:max-h-[540px]"
                    : "sm:max-h-[246px] sm:overflow-y-auto lg:max-h-[262px]"
                  : ""
              }`}
              style={{ WebkitOverflowScrolling: "touch" }}
            >
              <div className="no-scrollbar flex snap-x snap-mandatory gap-2.5 overflow-x-auto pb-0.5 sm:grid sm:grid-cols-2 sm:gap-3 sm:overflow-visible sm:pb-0 lg:grid-cols-3 xl:grid-cols-4">
                {recentVideos.map((vid) => {
                  const posterSrc =
                    vid.lastFrameDataUrl || vid.coverDataUrl || vid.thumb || "";
                  const pct = computeProgressPct(vid);
                  const { parentDir } = splitParentAndName(vid.full_path);
                  const hasProgress = Boolean(vid.playbackTime && vid.playbackTime > 2);

                  return (
                    <motion.div
                      key={vid.full_path}
                      whileTap={{ scale: 0.97 }}
                      transition={SPRING_POPOVER}
                      onPointerEnter={() => onPrefetchVideo?.(vid.full_path)}
                      onTouchStart={() => onPrefetchVideo?.(vid.full_path)}
                      onClick={() => {
                        triggerHaptic("light");
                        const inView = Boolean(library.get(vid.full_path)?.member.value);
                        onOpenEntry({
                          ...toFsEntry(vid),
                          libraryOpen: inView,
                        });
                      }}
                      className="cg-video-flat-card group relative w-[calc(50%-5px)] shrink-0 snap-start cursor-pointer overflow-hidden rounded-[16px] p-1.5 sm:w-auto sm:p-2"
                    >
                      {/* 16:9 封面 / 最后退出帧画布 */}
                      <div className="relative aspect-video w-full overflow-hidden rounded-[12px] bg-slate-900">
                        <div className="absolute inset-0 flex items-center justify-center bg-gradient-to-br from-slate-800 to-zinc-900">
                          <Play className="h-6 w-6 text-white/45" />
                        </div>
                        <VideoPosterImage item={vid} src={posterSrc} />

                        {/* 左上角网盘官方小图标 */}
                        <span className="cg-pill-white absolute top-2 left-2 flex h-6 w-6 items-center justify-center rounded-lg">
                          <DriveBrandIcon kind={vid.drive_kind} size={14} />
                          <span className="absolute left-7"><LibraryMark path={vid.full_path} /></span>
                        </span>

                        {/* 右上角快捷操作：进目录 / 移出 */}
                        <div className="absolute top-2 right-2 flex items-center gap-1 opacity-100 sm:opacity-0 sm:transition-opacity sm:group-hover:opacity-100">
                          <button
                            type="button"
                            title="打开所在目录"
                            onClick={(e) => {
                              e.stopPropagation();
                              triggerHaptic("light");
                              onNavigateDir(parentDir);
                            }}
                            className="cg-tap flex h-6 w-6 items-center justify-center rounded-lg bg-black/55 text-white hover:bg-black/75"
                          >
                            <FolderOpen className="h-3 w-3" />
                          </button>
                          <button
                            type="button"
                            title="移出记录"
                            onClick={(e) => {
                              e.stopPropagation();
                              triggerHaptic("light");
                              hideHistory(vid.full_path);
                            }}
                            className="cg-tap flex h-6 w-6 items-center justify-center rounded-lg bg-black/55 text-white hover:bg-black/75"
                          >
                            <X className="h-3 w-3" />
                          </button>
                        </div>

                        {/* 右下角播放进度 / 来源徽标 */}
                        <span className="cg-num absolute right-2 bottom-2 rounded-md bg-black/68 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-white">
                          {hasProgress
                            ? vid.duration && vid.duration > 0
                              ? `${formatDurationClock(vid.playbackTime)} / ${formatDurationClock(vid.duration)}`
                              : `已看 ${formatDurationClock(vid.playbackTime)}`
                            : vid.source === "opened"
                              ? "最近观看"
                              : SOURCE_LABELS[vid.source]}
                        </span>

                        {/* 底部播放进度条 */}
                        {pct > 0 && (
                          <div className="absolute inset-x-0 bottom-0 h-[3px] bg-white/25">
                            <div
                              style={{ width: `${pct}%`, backgroundColor: "#FFFFFF" }}
                              className="h-full rounded-r-full"
                            />
                          </div>
                        )}
                      </div>

                      {/* 标题与元信息 */}
                      <div className="mt-2 px-1 pb-0.5">
                        <div
                          title={vid.name}
                          className="cg-text truncate text-[12.5px] font-semibold leading-snug"
                        >
                          {vid.name}
                        </div>
                        <div className="cg-num cg-text-muted mt-0.5 flex items-center justify-between text-[10.5px]">
                          <span>{formatBytes(vid.size)}</span>
                          <span>{formatRelativeTime(vid.updatedAt)}</span>
                        </div>
                      </div>
                    </motion.div>
                  );
                })}
              </div>
            </div>

            {recentVideos.length > 4 && (
              <div className="cg-divider hidden items-center justify-between border-t px-4 py-2 text-[11px] sm:flex">
                <span className="cg-text-muted">
                  共 {recentVideos.length} 部
                </span>
                <button
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    setRecentVideosMode((cur) =>
                      cur === "expanded" ? "compact" : "expanded"
                    );
                  }}
                  className="cg-btn-ghost inline-flex items-center gap-1 rounded-xl px-2.5 py-0.5 font-semibold"
                >
                  {recentVideosMode === "expanded" ? (
                    <>
                      <ChevronUp className="h-3.5 w-3.5" />
                      <span>收起</span>
                    </>
                  ) : (
                    <>
                      <ChevronDown className="h-3.5 w-3.5" />
                      <span>展开更多</span>
                    </>
                  )}
                </button>
              </div>
            )}
          </div>
        )}
      </section>

      {/* ==================== 2. 最近文件 ==================== */}
      <section>
        <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <h2 className="cg-text text-[15px] font-bold tracking-tight">
              最近文件
            </h2>
            {recentFiles.length > 0 && (
              <span className="cg-num cg-ink-tint cg-text rounded-full px-2 py-0.5 text-[10.5px] font-semibold">
                {recentFiles.length}
              </span>
            )}
            <div className="liquid-pill-track flex items-center rounded-full p-0.5 text-[11px]">
              {(
                [
                  ["all", "全部"],
                  ["docs", "文档"],
                  ["saved", "已保存"],
                ] as const
              ).map(([k, label]) => (
                <button
                  key={k}
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    setFileFilter(k);
                    if (recentListMode === "collapsed") {
                      setRecentListMode("compact");
                    }
                  }}
                  className={`cg-tap rounded-full px-3 py-1 ${
                    fileFilter === k
                      ? "cg-slot-thumb font-semibold"
                      : "cg-text-muted font-medium"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-1">
            {recentFiles.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  setRecentListMode((cur) =>
                    cur === "collapsed" ? "compact" : "collapsed"
                  );
                }}
                className="cg-btn-ghost inline-flex items-center gap-0.5 rounded-lg px-2 py-1 text-[11px] font-medium"
              >
                {recentListMode === "collapsed" ? (
                  <>
                    <ChevronDown className="h-3.5 w-3.5" />
                    <span>展开</span>
                  </>
                ) : (
                  <>
                    <ChevronUp className="h-3.5 w-3.5" />
                    <span>收起</span>
                  </>
                )}
              </button>
            )}

            {recentItems.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  void clearRecentItems("all");
                }}
                className="cg-btn-ghost inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium"
              >
                <Trash2 className="h-3 w-3" />
                <span>清空</span>
              </button>
            )}
          </div>
        </div>

        {recentFiles.length === 0 ? (
          <div className="cg-card flex flex-col items-center justify-center rounded-[22px] px-5 py-7 text-center">
            <Clock className="cg-text-subtle h-6 w-6" />
            <div className="cg-text mt-2 text-[12.5px] font-semibold">
              暂无最近文件
            </div>
            <p className="cg-text-muted mt-1 text-[11px]">
              打开或保存的文件会显示在这里
            </p>
          </div>
        ) : recentListMode === "collapsed" ? (
          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              setRecentListMode("compact");
            }}
            className="cg-card cg-tap flex w-full items-center justify-between rounded-2xl px-4 py-3 text-left"
          >
            <div className="flex min-w-0 items-center gap-2.5">
              <Clock className="cg-text-muted h-4 w-4 shrink-0" />
              <span className="cg-text truncate text-xs font-semibold">
                已收起 {recentFiles.length} 个文件
              </span>
            </div>
            <span className="cg-text-muted inline-flex shrink-0 items-center gap-1 text-[11px] font-medium">
              <span>展开</span>
              <ChevronDown className="h-3.5 w-3.5" />
            </span>
          </button>
        ) : (
          <div className="liquid-surface overflow-hidden rounded-[22px] lg:rounded-[24px]">
            {/* 固定最大可视高度 + 容器内丝滑纵向滑动 */}
            <div
              className={`overscroll-y-contain overflow-y-auto ${
                recentFiles.length > 4
                  ? recentListMode === "expanded"
                    ? "max-h-[480px] sm:max-h-[560px]"
                    : "max-h-[264px] sm:max-h-[324px]"
                  : ""
              }`}
              style={{ WebkitOverflowScrolling: "touch" }}
            >
              {recentFiles.map((item, idx) => {
                const entry = toFsEntry(item);
                const { parentDir } = splitParentAndName(item.full_path);
                const progressPct =
                  item.category === "video" ? computeProgressPct(item) : 0;
                const resolvedPoster =
                  item.lastFrameDataUrl || item.coverDataUrl || null;

                return (
                  <div
                    key={item.full_path}
                    onPointerEnter={() => {
                      if (item.category === "video") {
                        onPrefetchVideo?.(item.full_path);
                      }
                    }}
                    onTouchStart={() => {
                      if (item.category === "video") {
                        onPrefetchVideo?.(item.full_path);
                      }
                    }}
                    onClick={() => {
                      triggerHaptic("light");
                      onOpenEntry(entry);
                    }}
                    className={`cg-file-row group flex min-h-[64px] cursor-pointer items-center gap-3 px-3.5 py-2 sm:px-5 ${
                      idx > 0 ? "cg-divider border-t" : ""
                    }`}
                  >
                    <EntryThumbnail
                      entry={entry}
                      mode="row"
                      sizeClassName="h-11 w-11"
                      overridePoster={resolvedPoster}
                      playbackProgressPct={progressPct}
                    />

                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="cg-text truncate text-[13.5px] font-medium leading-snug">
                          {item.name}
                        </span>
                        <LibraryMark path={item.full_path} />
                        <span className="cg-status-badge hidden shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold sm:inline-block">
                          {SOURCE_LABELS[item.source]}
                        </span>
                      </div>
                      <div className="cg-num cg-text-muted mt-0.5 flex items-center gap-1.5 truncate text-[11px]">
                        <DriveBrandIcon kind={item.drive_kind} size={12} />
                        <span>{formatBytes(item.size)}</span>
                        <span>·</span>
                        <span>{formatRelativeTime(item.updatedAt)}</span>
                        <span className="sm:hidden">· {SOURCE_LABELS[item.source]}</span>
                        <span className="hidden truncate font-mono opacity-75 sm:inline">
                          · {parentDir}
                        </span>
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        title="打开所在目录"
                        onClick={(e) => {
                          e.stopPropagation();
                          triggerHaptic("light");
                          onNavigateDir(parentDir);
                        }}
                        className="cg-btn-ghost flex h-8 w-8 items-center justify-center rounded-xl"
                      >
                        <FolderOpen className="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        title="从最近列表移出"
                        onClick={(e) => {
                          e.stopPropagation();
                          triggerHaptic("light");
                          void removeRecentItem(item.full_path);
                        }}
                        className="cg-btn-ghost hidden h-8 w-8 items-center justify-center rounded-xl sm:flex sm:opacity-0 sm:group-hover:opacity-100"
                      >
                        <X className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>

            {recentFiles.length > 4 && (
              <div className="cg-divider flex items-center justify-between border-t px-4 py-2 text-[11px]">
                <span className="cg-text-muted">
                  共 {recentFiles.length} 项
                </span>
                <button
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    setRecentListMode((cur) =>
                      cur === "expanded" ? "compact" : "expanded"
                    );
                  }}
                  className="cg-btn-ghost inline-flex items-center gap-1 rounded-xl px-2.5 py-0.5 font-semibold"
                >
                  {recentListMode === "expanded" ? (
                    <>
                      <ChevronUp className="h-3.5 w-3.5" />
                      <span>收起</span>
                    </>
                  ) : (
                    <>
                      <ChevronDown className="h-3.5 w-3.5" />
                      <span>展开更多</span>
                    </>
                  )}
                </button>
              </div>
            )}
          </div>
        )}
      </section>
    </div>
  );
});
