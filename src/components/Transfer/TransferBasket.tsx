import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion } from "framer-motion";
import {
  Activity,
  AlertCircle,
  ArrowRight,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  File,
  Folder,
  HardDrive,
  MoveRight,
  Pause,
  Play,
  RotateCcw,
  ShieldAlert,
  ShoppingBasket,
  Sparkles,
  Square,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import {
  DistortionWave,
  defaultStyle,
  duration as waveDuration,
  type DistortionWaveHandle,
  type PaletteName,
  type WaveStyleInput,
} from "../../lib/distortion-waves";
import {
  QueueWaitingLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";
import {
  DRIVE_META,
  formatBytes,
  formatSpeed,
  isCoreDriveBrand,
  isSameDrive,
  normalizeCloudPath,
  SPRING_POPOVER,
  SPRING_SHEET_ELASTIC,
  type CloudCopyJobSnapshot,
  type CloudDriveKind,
  type CloudStagingItem,
  type ConflictPolicy,
  type FsEntry,
  type LocalStagingItem,
  type StagingItem,
  type StagingItemOutcome,
  type StagingProgressEvent,
  type TransferOperation,
  type TransferQueueSnapshot,
  type TransferTaskItem,
  type WebStreamStartResult,
} from "../../types/cloud";
import { normalizeDirKey } from "../../utils/dirCache";
import { recordSavedFiles } from "../../utils/recentActivity";
import {
  appendTransferHistory,
  clearTransferHistory,
  loadTransferHistory,
  type TransferHistoryEntry,
  type TransferHistoryState,
} from "../../utils/transferHistory";
import { useThemeMode } from "../../utils/theme";
import {
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
} from "../Layout/DesktopWindowControls";
import { DriveBrandIcon } from "../ui/FileTypeIcon";
import { CgCollapse } from "../ui/Primitives";

interface TransferBasketProps {
  stagingItems: StagingItem[];
  currentPath: string;
  /** 页面已加载的当前目标目录顶层名称列表（保留接口兼容） */
  currentDirEntryNames?: string[];
  /** 已缓存的 OpenList 挂载点根路径列表，供同盘最长前缀判定使用 */
  mountedPaths?: string[];
  defaultConflictPolicy?: ConflictPolicy;
  expanded: boolean;
  /** 外部拖拽本地文件或云端文件靠近时触发轻量流光期待运动（Anticipation） */
  dragAnticipating?: boolean;
  isAndroid?: boolean;
  onToggleExpand: (next?: boolean) => void;
  onAddCloudEntry?: (entry: FsEntry) => void;
  onAddLocalFiles?: (files: File[]) => void;
  onRemoveStagingItem: (id: string) => void;
  onClearStaging: () => void;
  onToast: (msg: string) => void;
  /** 当跨盘传输任务对账完成或本地上传到达完成态时通知父级失效缓存并刷新当前目录 */
  onTaskCompleted: (srcParentDir: string, dstDir: string) => void;
}

interface LocalUploadJob {
  jobId: string;
  stagingItemId: string;
  item: LocalStagingItem;
  dstDir: string;
  conflictPolicy: ConflictPolicy;
  state: "queued" | "running" | "completed" | "skipped" | "failed";
  progressPct: number;
  transferredBytes: number;
  totalBytes: number;
  speedBps: number;
  message: string | null;
  error: string | null;
}

const CONFLICT_OPTIONS: { key: ConflictPolicy; label: string }[] = [
  { key: "skip", label: "跳过" },
  { key: "rename", label: "自动重命名" },
  { key: "overwrite", label: "覆盖" },
];

/**
 * 纯白清透光学悬浮舱（Light Mode）专用 DistortionWave 微棱镜流体参数：
 * - 高明度柔和色散与轻盈折射，杜绝白底发灰或脏边；
 * - 严格限定在展开卡片圆角容器内部，播放完毕立即调用 release() 释放 WebGL 上下文并移除 Canvas，
 *   收起态与静态状态完全零 Canvas 留存，杜绝 Android 合成器残影。
 */
const LIGHT_WAVE_STYLE: WaveStyleInput = {
  anticipation: 0.28,
  travel: 1.52,
  pull: 12,
  inhale: 30,
  gatherGlow: 0.24,
  gatherDots: 0.72,
  amplitude: 18,
  lensWidth: 108,
  aberration: 0.38,
  swell: 10,
  blur: 6,
  blurAhead: 42,
  blurBehind: 104,
  lead: 76,
  tail: 162,
  strength: 0.44,
  rimWidth: 9,
  rimUnevenness: 0.72,
  rimStrength: 0.56,
  rimSoftness: 196,
  rimPulse: 0.46,
  hairlineWidth: 1.2,
  hairlineOpacity: 0.72,
  hairlineWhite: 0.48,
  hairlineLinger: 0.38,
  hairlineFade: 1.65,
  particleCount: 44,
  particleSize: 1.6,
  particleReach: 106,
  particleFlight: 20,
  particleGap: 14,
  particleLife: 1.7,
  particleSpread: 0.82,
};

const ANTICIPATION_LAUNCH_RATIO = (() => {
  const base = defaultStyle("vertical", "light");
  const merged = { ...base, ...LIGHT_WAVE_STYLE, palette: base.palette };
  return merged.anticipation / waveDuration(merged);
})();

const SINGLE_REQUEST_TIMEOUT_MS = 15000;

function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
  label: string
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = window.setTimeout(() => {
      reject(
        new Error(
          `${label}超过 ${Math.round(timeoutMs / 1000)}s 未响应，已自动中止以防界面卡死`
        )
      );
    }, timeoutMs);
    promise.then(
      (val) => {
        window.clearTimeout(timer);
        resolve(val);
      },
      (err) => {
        window.clearTimeout(timer);
        reject(err);
      }
    );
  });
}

function isCloudJobRunning(state: string): boolean {
  return state === "scanning" || state === "running" || state === "verifying";
}

function isCloudJobActive(state: string): boolean {
  return (
    state === "scanning" ||
    state === "queued" ||
    state === "running" ||
    state === "verifying"
  );
}

function isCloudJobTerminal(state: string): boolean {
  return (
    state === "completed" ||
    state === "skipped" ||
    state === "failed" ||
    state === "cancelled"
  );
}

function sortCloudJobsDesc(list: CloudCopyJobSnapshot[]): CloudCopyJobSnapshot[] {
  return [...list].sort((a, b) => b.createdAt - a.createdAt);
}

function upsertCloudJob(
  list: CloudCopyJobSnapshot[],
  incoming: CloudCopyJobSnapshot
): CloudCopyJobSnapshot[] {
  const idx = list.findIndex((item) => item.jobId === incoming.jobId);
  if (idx < 0) {
    return sortCloudJobsDesc([incoming, ...list]);
  }
  const next = list.slice();
  next[idx] = incoming;
  return next;
}

function driveBadgeLabel(kind: CloudDriveKind): string {
  if (isCoreDriveBrand(kind)) {
    return DRIVE_META[kind].shortLabel;
  }
  if (kind === "local") return "Local 本机";
  if (kind === "computer") return "Computer";
  return "云端";
}

/** 纯白清透悬浮舱内的亮色网盘来源胶囊徽章 */
function DrivePillBadge({
  kind,
  isLocal = false,
}: {
  kind?: CloudDriveKind;
  isLocal?: boolean;
}) {
  if (isLocal) {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-emerald-200 bg-emerald-50 px-2 py-0.5 text-[10px] font-semibold text-emerald-700">
        <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
        外部本地
      </span>
    );
  }
  if (kind === "local") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-emerald-200 bg-emerald-50 px-2 py-0.5 text-[10px] font-semibold text-emerald-700">
        <DriveBrandIcon kind="local" size={13} />
        Local
      </span>
    );
  }
  if (kind === "computer") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-sky-200 bg-sky-50 px-2 py-0.5 text-[10px] font-semibold text-sky-700">
        <DriveBrandIcon kind="computer" size={13} />
        Computer
      </span>
    );
  }
  if (kind === "aliyun") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-[10px] font-semibold text-blue-700">
        <DriveBrandIcon kind="aliyun" size={13} />
        阿里云盘
      </span>
    );
  }
  if (kind === "quark") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-violet-200 bg-violet-50 px-2 py-0.5 text-[10px] font-semibold text-violet-700">
        <DriveBrandIcon kind="quark" size={13} />
        夸克网盘
      </span>
    );
  }
  if (kind === "gdrive") {
    return (
      <span className="cg-pill-white inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold">
        <DriveBrandIcon kind="gdrive" size={13} />
        Google
      </span>
    );
  }
  if (kind === "baidu") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-sky-200 bg-sky-50 px-2 py-0.5 text-[10px] font-semibold text-sky-700">
        <DriveBrandIcon kind="baidu" size={13} />
        百度网盘
      </span>
    );
  }
  if (kind === "pan123") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-[10px] font-semibold text-blue-700">
        <DriveBrandIcon kind="pan123" size={13} />
        123云盘
      </span>
    );
  }
  return (
    <span className="cg-pill-white inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium">
      {kind ? driveBadgeLabel(kind) : "云端"}
    </span>
  );
}

function taskSourceLabel(task: TransferTaskItem): string {
  if (task.src_path.startsWith("local://")) return "本地设备";
  if (
    task.src_path.startsWith("http://") ||
    task.src_path.startsWith("https://")
  ) {
    return "在线媒体";
  }
  return driveBadgeLabel(task.src_drive);
}

function videoIngestStageLabel(task: TransferTaskItem): string {
  if (task.state !== "transferring" && task.state !== "verifying") return "";
  switch (task.video_ingest_stage) {
    case "downloading":
      return "正在下载视频";
    case "processing":
      return "正在合成媒体";
    case "uploading":
      return task.state === "verifying" ? "等待网盘确认" : "正在上传网盘";
    case "downloading_subtitles":
      return "正在获取字幕";
    case "saving_subtitles":
      return "正在保存字幕";
    default:
      return "";
  }
}

function encodeUint8ToBase64(bytes: Uint8Array): string {
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(binary);
}

/**
 * Android / Web `File` 分块 `ReadableStream` 流式上传通道（恒定 2MB 缓冲，严禁全量读入内存）
 */
async function uploadWebFileViaReadableStream(
  item: LocalStagingItem,
  dstDir: string,
  conflictPolicy: ConflictPolicy
): Promise<StagingItemOutcome> {
  const file = item.file;
  if (!file) {
    return {
      id: item.id,
      state: "failed",
      dstFullPath: null,
      transferredBytes: 0,
      usedRustFallback: false,
      error: "未找到待上传的本地 File 流句柄",
    };
  }

  const startRes = await withTimeout(
    invoke<WebStreamStartResult>("staging_web_stream_start", {
      itemId: item.id,
      fileName: item.name,
      fileSize: file.size,
      dstDir,
      conflictPolicy,
    }),
    SINGLE_REQUEST_TIMEOUT_MS,
    "初始化本地流式上传"
  );

  if (startRes.skipped || !startRes.sessionId) {
    return {
      id: item.id,
      state: "skipped",
      dstFullPath: null,
      transferredBytes: 0,
      usedRustFallback: false,
      error: null,
    };
  }

  const sessionId = startRes.sessionId;
  const CHUNK_LIMIT = 2 * 1024 * 1024;

  try {
    const readable: ReadableStream<Uint8Array> = file.stream();
    const reader = readable.getReader();
    const pending = new Uint8Array(CHUNK_LIMIT);
    let pendingLen = 0;

    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value || value.byteLength === 0) continue;

      let offset = 0;
      while (offset < value.byteLength) {
        const space = CHUNK_LIMIT - pendingLen;
        const take = Math.min(space, value.byteLength - offset);
        pending.set(value.subarray(offset, offset + take), pendingLen);
        pendingLen += take;
        offset += take;

        if (pendingLen >= CHUNK_LIMIT) {
          const b64 = encodeUint8ToBase64(pending.subarray(0, pendingLen));
          await invoke("staging_web_stream_chunk", {
            sessionId,
            chunkBase64: b64,
          });
          pendingLen = 0;
        }
      }
    }

    if (pendingLen > 0) {
      const b64 = encodeUint8ToBase64(pending.subarray(0, pendingLen));
      await invoke("staging_web_stream_chunk", {
        sessionId,
        chunkBase64: b64,
      });
    }

    return await invoke<StagingItemOutcome>("staging_web_stream_finish", {
      sessionId,
    });
  } catch (err) {
    await invoke("staging_web_stream_abort", { sessionId }).catch(() => {});
    return {
      id: item.id,
      state: "failed",
      dstFullPath: null,
      transferredBytes: 0,
      usedRustFallback: false,
      error: String(err),
    };
  }
}

export const TransferBasket = memo(function TransferBasket({
  stagingItems,
  currentPath,
  mountedPaths,
  defaultConflictPolicy = "rename",
  expanded,
  dragAnticipating = false,
  isAndroid = false,
  onToggleExpand,
  onAddCloudEntry,
  onAddLocalFiles,
  onRemoveStagingItem,
  onClearStaging,
  onToast,
  onTaskCompleted,
}: TransferBasketProps) {
  const themeMode = useThemeMode();
  const isAndroidRuntime = useMemo(() => {
    if (isAndroid) return true;
    if (typeof navigator !== "undefined") {
      return /Android/i.test(navigator.userAgent);
    }
    return false;
  }, [isAndroid]);

  const [tab, setTab] = useState<"basket" | "queue">("basket");
  const [historyOpen, setHistoryOpen] = useState(false);
  const [transferHistory, setTransferHistory] = useState<TransferHistoryEntry[]>(
    () => loadTransferHistory()
  );
  const recordedHistoryKeysRef = useRef<Set<string>>(new Set());
  const pushTransferHistory = useCallback((entry: TransferHistoryEntry) => {
    const dedupKey = `${entry.id}:${entry.state}`;
    if (recordedHistoryKeysRef.current.has(dedupKey)) return;
    recordedHistoryKeysRef.current.add(dedupKey);
    setTransferHistory(appendTransferHistory(entry));
  }, []);
  const [conflictPolicy, setConflictPolicy] =
    useState<ConflictPolicy>(defaultConflictPolicy);
  const [submittingOp, setSubmittingOp] = useState<TransferOperation | null>(
    null
  );
  const [dropZoneHover, setDropZoneHover] = useState(false);

  // Rust 后台显式目录树拷贝/安全移动协程任务列表（事件实时推送）
  const [cloudJobs, setCloudJobs] = useState<CloudCopyJobSnapshot[]>([]);
  const [busyJobIds, setBusyJobIds] = useState<Record<string, boolean>>({});
  const [expandedDetailIds, setExpandedDetailIds] = useState<
    Record<string, boolean>
  >({});

  // 非阻塞本地上传任务列表
  const [localJobs, setLocalJobs] = useState<LocalUploadJob[]>([]);

  // 分享转存与流式入盘后台队列
  const [queue, setQueue] = useState<TransferQueueSnapshot>({
    concurrency_limit: 2,
    active_count: 0,
    total_speed_bps: 0,
    tasks: [],
  });

  // DistortionWave 亮色微棱镜流体句柄（仅在展开态容器内裁剪渲染，播完/收起立即 release 释放 Canvas）
  const waveRef = useRef<DistortionWaveHandle | null>(null);
  const copyBtnRef = useRef<HTMLButtonElement | null>(null);
  const moveBtnRef = useRef<HTMLButtonElement | null>(null);
  const pillSourceRef = useRef<HTMLDivElement | null>(null);
  const [wavePalette, setWavePalette] = useState<PaletteName>("colorful");
  const [anticipationScrub, setAnticipationScrub] = useState<number | null>(
    null
  );
  const pendingWaveTimerRef = useRef<number | null>(null);

  const completedIdsRef = useRef<Set<string>>(new Set());
  const seenIdsRef = useRef<Set<string>>(new Set());
  const notifiedCloudTerminalRef = useRef<Map<string, string>>(new Map());
  const stagingCountRef = useRef<number>(stagingItems.length);
  stagingCountRef.current = stagingItems.length;
  const expandedRef = useRef<boolean>(expanded);
  expandedRef.current = expanded;
  const onTaskCompletedRef = useRef(onTaskCompleted);
  onTaskCompletedRef.current = onTaskCompleted;
  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;

  useEffect(() => {
    setConflictPolicy(defaultConflictPolicy);
  }, [defaultConflictPolicy]);

  // 触发亮色轻盈微棱镜波浪（仅在展开卡片存在时播放，播完立即释放 WebGL Canvas）
  const triggerOpticWave = useCallback(
    (palette: PaletteName, sourceEl?: HTMLElement | null, delayMs = 0) => {
      if (pendingWaveTimerRef.current !== null) {
        window.clearTimeout(pendingWaveTimerRef.current);
        pendingWaveTimerRef.current = null;
      }
      // 同步快照点击源相对坐标：避免紧接着切换 tab("queue") 卸载原按钮后 rAF 帧内丢失起波位置
      let fallbackRect: { x: number; y: number; w: number; h: number } | null =
        null;
      const waveEl = waveRef.current?.element;
      if (sourceEl && waveEl && sourceEl.isConnected) {
        const sr = sourceEl.getBoundingClientRect();
        const wr = waveEl.getBoundingClientRect();
        if (sr.width > 0 && sr.height > 0 && wr.width > 0 && wr.height > 0) {
          const cs = getComputedStyle(waveEl);
          const bl = parseFloat(cs.borderLeftWidth) || 0;
          const bt = parseFloat(cs.borderTopWidth) || 0;
          fallbackRect = {
            x: sr.left - wr.left - bl,
            y: sr.top - wr.top - bt,
            w: sr.width,
            h: sr.height,
          };
        }
      }
      setWavePalette(palette);
      const fire = () => {
        pendingWaveTimerRef.current = null;
        if (!expandedRef.current) return;
        const currentWaveEl = waveRef.current?.element;
        let resolvedSource:
          | HTMLElement
          | { x: number; y: number; w: number; h: number }
          | null = null;
        if (sourceEl && sourceEl.isConnected) {
          resolvedSource = sourceEl;
        } else if (fallbackRect && currentWaveEl) {
          const maxH = Math.max(1, currentWaveEl.clientHeight);
          const clampedY = Math.min(
            Math.max(0, fallbackRect.y),
            Math.max(0, maxH - Math.min(fallbackRect.h, maxH))
          );
          resolvedSource = { ...fallbackRect, y: clampedY };
        } else {
          resolvedSource = moveBtnRef.current ?? pillSourceRef.current;
        }
        waveRef.current?.play({
          source: resolvedSource,
        });
      };
      if (delayMs > 0) {
        pendingWaveTimerRef.current = window.setTimeout(fire, delayMs);
      } else {
        window.requestAnimationFrame(fire);
      }
    },
    []
  );

  // 展开/收起切换或卸载时立即释放 WebGL 上下文，彻底杜绝 Canvas 残影
  useEffect(() => {
    if (!expanded) {
      setAnticipationScrub(null);
      waveRef.current?.release();
    }
    return () => {
      if (pendingWaveTimerRef.current !== null) {
        window.clearTimeout(pendingWaveTimerRef.current);
        pendingWaveTimerRef.current = null;
      }
      waveRef.current?.release();
    };
  }, [expanded]);

  // 拖入文件悬停（Anticipation）：展开态平滑 scrub 驱动轻盈流光，离开或收起立即释放
  const isAnticipating = dragAnticipating || dropZoneHover;
  useEffect(() => {
    if (!isAnticipating || !expanded) {
      setAnticipationScrub(null);
      waveRef.current?.release();
      return;
    }
    setWavePalette("ocean");
    let rafId = 0;
    const t0 = performance.now();
    const maxHold = Math.max(0.04, ANTICIPATION_LAUNCH_RATIO * 0.82);
    const step = (now: number) => {
      const elapsedSec = (now - t0) / 1000;
      const ramp = Math.min(1, elapsedSec / 0.24);
      const eased = 1 - Math.pow(1 - ramp, 3);
      const breath = 0.92 + 0.08 * Math.sin(elapsedSec * 4.2);
      setAnticipationScrub(maxHold * eased * breath);
      rafId = requestAnimationFrame(step);
    };
    rafId = requestAnimationFrame(step);
    return () => cancelAnimationFrame(rafId);
  }, [isAnticipating, expanded]);

  // 订阅 Rust cloud_copy_guard 跨盘后台协程任务列表与实时进度事件
  useEffect(() => {
    let active = true;

    invoke<CloudCopyJobSnapshot[]>("staging_list_cloud_copy_jobs")
      .then((list) => {
        if (!active) return;
        for (const job of list) {
          if (isCloudJobTerminal(job.state)) {
            notifiedCloudTerminalRef.current.set(job.jobId, job.state);
          }
        }
        setCloudJobs(sortCloudJobsDesc(list));
      })
      .catch(() => {});

    const unlistenPromise = listen<CloudCopyJobSnapshot>(
      "cloud-copy-job-updated",
      (ev) => {
        if (!active) return;
        const snap = ev.payload;

        setCloudJobs((prev) => upsertCloudJob(prev, snap));

        // 非终态（含点击重试重新进入 scanning/queued/running）：清除旧终态去重标记
        if (!isCloudJobTerminal(snap.state)) {
          notifiedCloudTerminalRef.current.delete(snap.jobId);
          return;
        }

        const lastNotified = notifiedCloudTerminalRef.current.get(snap.jobId);
        if (lastNotified === snap.state) return;
        notifiedCloudTerminalRef.current.set(snap.jobId, snap.state);

        if (
          snap.state === "completed" ||
          snap.state === "skipped" ||
          snap.state === "failed" ||
          snap.state === "cancelled"
        ) {
          pushTransferHistory({
            id: `cloud:${snap.jobId}`,
            name: snap.renameTo?.trim() || snap.name,
            isDir: snap.isDir,
            operation: snap.operation === "move" ? "move" : "copy",
            srcLabel: snap.srcDir,
            dstDir: snap.dstDir,
            sizeBytes: snap.size || 0,
            state: snap.state,
            detail: snap.error || snap.statusText || undefined,
            finishedAt: Date.now(),
          });
        }

        if (snap.state === "completed") {
          onTaskCompletedRef.current(snap.srcDir, snap.dstDir);
          if (!snap.isDir) {
            const finalName = snap.renameTo?.trim() || snap.name;
            const dstFull = snap.dstDir === "/" ? `/${finalName}` : `${snap.dstDir}/${finalName}`;
            recordSavedFiles(
              [{ full_path: dstFull, name: finalName, size: snap.size }],
              "saved"
            );
          }
          triggerOpticWave("colorful", pillSourceRef.current);
          if (snap.sameDriveFastMove) {
            onToastRef.current(
              `已同盘秒移「${snap.name}」至 ${snap.dstDir}（${snap.statusText}）`
            );
          } else {
            const verifySuffix =
              snap.isDir && snap.verifiedFiles > 0
                ? `（已逐文件对账 ${snap.verifiedFiles} 个文件）`
                : "";
            onToastRef.current(
              snap.operation === "move" && snap.sourceDeleted
                ? `已安全移动「${snap.name}」至 ${snap.dstDir}${verifySuffix}`
                : `已复制「${snap.name}」至 ${snap.dstDir}${verifySuffix}`
            );
          }
        } else if (snap.state === "skipped") {
          if (snap.sameDriveFastMove) {
            onToastRef.current(`「${snap.name}」${snap.statusText}`);
          }
        } else if (snap.state === "failed") {
          if (snap.circuitBroken) {
            onToastRef.current(
              `安全拦截：「${snap.name}」${
                snap.error ||
                "目标文件夹为空，传输未真正落盘，已保留源盘原文件！"
              }`
            );
          } else if (snap.sameDriveFastMove) {
            onToastRef.current(
              `「${snap.name}」同盘移动未执行：${snap.error || snap.statusText}`
            );
          } else {
            onToastRef.current(
              `「${snap.name}」未校验通过（源盘文件已安全保留）：${
                snap.error || snap.statusText
              }`
            );
          }
        }
      }
    );

    return () => {
      active = false;
      void unlistenPromise.then((fn) => fn());
    };
  }, [triggerOpticWave, pushTransferHistory]);

  // 订阅本地流式上传进度事件（仅更新对应 LocalUploadJob）
  useEffect(() => {
    let active = true;
    const unlistenPromise = listen<StagingProgressEvent>(
      "staging-item-progress",
      (ev) => {
        if (!active) return;
        const p = ev.payload;
        setLocalJobs((prev) => {
          const idx = prev.findIndex((j) => j.stagingItemId === p.itemId);
          if (idx < 0) return prev;
          const cur = prev[idx];
          const nextState: LocalUploadJob["state"] =
            p.state === "completed"
              ? "completed"
              : p.state === "skipped"
              ? "skipped"
              : p.state === "failed"
              ? "failed"
              : p.state === "queued"
              ? "queued"
              : "running";
          const nextPct = Math.round(p.progressPct);
          if (
            cur.state === nextState &&
            Math.round(cur.progressPct) === nextPct &&
            cur.speedBps === p.speedBps &&
            cur.error === p.error
          ) {
            return prev;
          }
          const copy = prev.slice();
          copy[idx] = {
            ...cur,
            state: nextState,
            progressPct: nextPct,
            transferredBytes: p.transferredBytes,
            totalBytes: p.totalBytes || cur.totalBytes,
            speedBps: p.speedBps,
            message: p.message,
            error: p.error,
          };
          return copy;
        });
      }
    );
    return () => {
      active = false;
      void unlistenPromise.then((fn) => fn());
    };
  }, []);

  // 订阅 Rust TransferEngine 后台入盘队列事件
  useEffect(() => {
    let active = true;
    invoke<TransferQueueSnapshot>("get_transfer_queue")
      .then((snap) => {
        if (!active) return;
        for (const t of snap.tasks) {
          seenIdsRef.current.add(t.id);
          if (t.state === "completed") completedIdsRef.current.add(t.id);
        }
        setQueue(snap);
      })
      .catch(() => {});

    const unlistenPromise = listen<TransferQueueSnapshot>(
      "transfer-queue-updated",
      (ev) => {
        if (!active) return;
        const snap = ev.payload;
        let hasBrandNewTask = false;
        let anyNewlyCompleted = false;

        for (const t of snap.tasks) {
          if (!seenIdsRef.current.has(t.id)) {
            seenIdsRef.current.add(t.id);
            hasBrandNewTask = true;
          }
          if (
            t.state === "completed" ||
            t.state === "skipped" ||
            t.state === "failed" ||
            t.state === "cancelled"
          ) {
            const isWebMedia =
              t.src_path.startsWith("http://") ||
              t.src_path.startsWith("https://");
            const isLocalSrc = t.src_path.startsWith("local://");
            pushTransferHistory({
              id: `queue:${t.id}`,
              name: t.name,
              isDir: t.is_dir,
              operation: isWebMedia
                ? "ingest"
                : isLocalSrc
                  ? "upload"
                  : t.operation === "move"
                    ? "move"
                    : "copy",
              srcLabel: taskSourceLabel(t),
              dstDir: t.dst_dir,
              sizeBytes: t.total_bytes || t.transferred_bytes || 0,
              state: t.state as TransferHistoryState,
              detail: t.error || undefined,
              finishedAt: Date.now(),
            });
          }
          if (t.state === "completed" && !completedIdsRef.current.has(t.id)) {
            completedIdsRef.current.add(t.id);
            anyNewlyCompleted = true;
            const isExternalSource =
              t.src_path.startsWith("local://") ||
              t.src_path.startsWith("http://") ||
              t.src_path.startsWith("https://");
            const srcSlash = t.src_path.lastIndexOf("/");
            const srcParent = isExternalSource
              ? ""
              : srcSlash > 0
              ? t.src_path.slice(0, srcSlash)
              : "/";
            onTaskCompletedRef.current(srcParent, t.dst_dir);
            const isWebMediaTask =
              t.src_path.startsWith("http://") ||
              t.src_path.startsWith("https://");
            if (t.dst_full_path && (!t.is_dir || isWebMediaTask)) {
              recordSavedFiles(
                [
                  {
                    full_path: t.dst_full_path,
                    name: t.name,
                    size: t.total_bytes,
                  },
                ],
                isExternalSource ? "uploaded" : "saved"
              );
            }
          }
        }
        setQueue(snap);
        if (hasBrandNewTask && stagingCountRef.current === 0) {
          setTab("queue");
        }
        if (anyNewlyCompleted) {
          triggerOpticWave("colorful", pillSourceRef.current);
        }
      }
    );

    return () => {
      active = false;
      void unlistenPromise.then((fn) => fn());
    };
  }, [triggerOpticWave, pushTransferHistory]);

  // 后台异步提交云端跨盘任务到 Rust cloud_copy_guard 协程（严格非阻塞）
  const startCloudJobsAsync = useCallback(
    async (
      cloudItems: CloudStagingItem[],
      dstDir: string,
      op: TransferOperation,
      policy: ConflictPolicy
    ) => {
      try {
        const allSameDriveMove =
          op === "move" &&
          cloudItems.length > 0 &&
          cloudItems.every((item) =>
            isSameDrive(item.srcDir, dstDir, mountedPaths)
          );
        const snapshots = await withTimeout(
          invoke<CloudCopyJobSnapshot[]>("staging_start_cloud_copy_jobs", {
            dstDir,
            items: cloudItems.map((item) => ({
              id: item.id,
              provider: item.provider,
              srcDir: item.srcDir,
              name: item.name,
              fullPath: item.fullPath,
              size: item.size,
              isDir: item.isDir,
            })),
            operation: op,
            conflictPolicy: policy,
          }),
          SINGLE_REQUEST_TIMEOUT_MS,
          allSameDriveMove ? "执行同盘秒移" : "启动跨盘安全传输协程"
        );

        if (snapshots.length > 0) {
          setCloudJobs((prev) => {
            let next = prev;
            for (const snap of snapshots) {
              // 仅在尚无实时事件推送到达时补入初始快照，避免旧快照覆盖更新态
              if (!next.some((existing) => existing.jobId === snap.jobId)) {
                next = upsertCloudJob(next, snap);
              }
            }
            return next;
          });

          const queuedStagingIds = new Set(
            snapshots.map((s) => s.stagingItemId)
          );
          for (const item of cloudItems) {
            if (queuedStagingIds.has(item.id)) {
              onRemoveStagingItem(item.id);
            }
          }
        }
      } catch (err) {
        onToastRef.current(`启动跨盘任务失败：${String(err)}`);
      }
    },
    [mountedPaths, onRemoveStagingItem]
  );

  // 后台异步执行本地文件流式上传（严禁阻塞 UI）
  const runLocalUploadsAsync = useCallback(
    async (
      jobs: LocalUploadJob[],
      dstDir: string,
      policy: ConflictPolicy
    ) => {
      const concurrency = Math.max(
        1,
        Math.min(queue.concurrency_limit || 4, 16)
      );
      let cursor = 0;
      let okCount = 0;

      const workers = Array.from(
        { length: Math.min(concurrency, jobs.length) },
        async () => {
          while (cursor < jobs.length) {
            const job = jobs[cursor++];
            setLocalJobs((prev) =>
              prev.map((j) =>
                j.jobId === job.jobId ? { ...j, state: "running" } : j
              )
            );
            try {
              let outcome: StagingItemOutcome;
              if (job.item.localPath) {
                outcome = await invoke<StagingItemOutcome>(
                  "staging_upload_local_item",
                  {
                    itemId: job.item.id,
                    localPath: job.item.localPath,
                    dstDir,
                    conflictPolicy: policy,
                  }
                );
              } else {
                outcome = await uploadWebFileViaReadableStream(
                  job.item,
                  dstDir,
                  policy
                );
              }

              if (
                outcome.state === "completed" ||
                outcome.state === "skipped"
              ) {
                okCount += 1;
                onRemoveStagingItem(job.item.id);
                onTaskCompletedRef.current("", dstDir);
                if (!job.item.isDir) {
                  const dstFull =
                    outcome.dstFullPath ||
                    (dstDir === "/" ? `/${job.item.name}` : `${dstDir}/${job.item.name}`);
                  recordSavedFiles(
                    [
                      {
                        full_path: dstFull,
                        name: job.item.name,
                        size: job.item.size,
                      },
                    ],
                    "uploaded"
                  );
                }
                pushTransferHistory({
                  id: `local:${job.jobId}`,
                  name: job.item.name,
                  isDir: job.item.isDir,
                  operation: "upload",
                  srcLabel: "本地文件",
                  dstDir,
                  sizeBytes: job.item.size || 0,
                  state: outcome.state === "skipped" ? "skipped" : "completed",
                  finishedAt: Date.now(),
                });
                setLocalJobs((prev) =>
                  prev.map((j) =>
                    j.jobId === job.jobId
                      ? {
                          ...j,
                          state:
                            outcome.state === "skipped"
                              ? "skipped"
                              : "completed",
                          progressPct: 100,
                          speedBps: 0,
                          error: null,
                        }
                      : j
                  )
                );
              } else {
                pushTransferHistory({
                  id: `local:${job.jobId}`,
                  name: job.item.name,
                  isDir: job.item.isDir,
                  operation: "upload",
                  srcLabel: "本地文件",
                  dstDir,
                  sizeBytes: job.item.size || 0,
                  state: "failed",
                  detail: outcome.error || "本地流式上传失败",
                  finishedAt: Date.now(),
                });
                setLocalJobs((prev) =>
                  prev.map((j) =>
                    j.jobId === job.jobId
                      ? {
                          ...j,
                          state: "failed",
                          speedBps: 0,
                          error: outcome.error || "本地流式上传失败",
                        }
                      : j
                  )
                );
              }
            } catch (err) {
              pushTransferHistory({
                id: `local:${job.jobId}`,
                name: job.item.name,
                isDir: job.item.isDir,
                operation: "upload",
                srcLabel: "本地文件",
                dstDir,
                sizeBytes: job.item.size || 0,
                state: "failed",
                detail: String(err),
                finishedAt: Date.now(),
              });
              setLocalJobs((prev) =>
                prev.map((j) =>
                  j.jobId === job.jobId
                    ? {
                        ...j,
                        state: "failed",
                        speedBps: 0,
                        error: String(err),
                      }
                    : j
                )
              );
            }
          }
        }
      );

      await Promise.all(workers);
      if (okCount > 0) {
        triggerOpticWave("colorful", pillSourceRef.current);
        onToastRef.current(`已成功上传 ${okCount} 个本地项目至 ${dstDir}`);
      }
    },
    [onRemoveStagingItem, queue.concurrency_limit, triggerOpticWave, pushTransferHistory]
  );

  /**
   * 16ms 非阻塞主入口：
   * 点击“复制到此目录 / 安全移动到此目录”后，同一帧内立即切到“后台任务”视图并触发轻盈光学波浪，
   * 云端任务直接委派 Rust `cloud_copy_guard` 后台协程执行显式目录树同步与删源前 1:1 对账！
   */
  const handleDispatchStaging = useCallback(
    (
      itemsToProcess: StagingItem[],
      op: TransferOperation,
      triggerBtn?: HTMLElement | null
    ) => {
      const dstDir = normalizeDirKey(currentPath);
      if (dstDir === "/") {
        onToast(
          "请先进入具体的目标目录（如阿里云盘 / 夸克网盘 / Google Drive / 百度网盘 / 123云盘 / Local / Computer）"
        );
        return;
      }
      if (itemsToProcess.length === 0 || submittingOp !== null) return;

      const cloudList: CloudStagingItem[] = [];
      const localList: LocalStagingItem[] = [];
      let blockedSameDir = 0;
      const blockedSelfSubdirNames: string[] = [];

      for (const item of itemsToProcess) {
        if (item.kind === "vfs") {
          const cleanSrcDir = normalizeDirKey(item.srcDir);
          if (!cleanSrcDir || cleanSrcDir === "/") {
            onToast(`「${item.name}」源目录缺少有效网盘前缀，已跳过`);
            continue;
          }
          if (cleanSrcDir === dstDir) {
            blockedSameDir += 1;
            continue;
          }
          const cleanFullPath = normalizeCloudPath(
            item.fullPath || `${cleanSrcDir}/${item.name}`
          );
          if (
            item.isDir &&
            (dstDir === cleanFullPath ||
              dstDir.startsWith(`${cleanFullPath}/`))
          ) {
            blockedSelfSubdirNames.push(item.name);
            continue;
          }
          cloudList.push({
            ...item,
            srcDir: cleanSrcDir,
            fullPath: cleanFullPath,
          });
        } else {
          localList.push(item);
        }
      }

      if (blockedSelfSubdirNames.length > 0) {
        onToast(
          `不能将文件夹移动到自身子目录中（${blockedSelfSubdirNames.join("、")}）`
        );
      }

      if (cloudList.length === 0 && localList.length === 0) {
        if (blockedSameDir > 0 && blockedSelfSubdirNames.length === 0) {
          onToast("文件已在该目录中");
        }
        return;
      }

      if (blockedSameDir > 0) {
        onToast(`有 ${blockedSameDir} 个文件已在该目录中，已自动跳过`);
      }

      const now = Date.now();
      const newLocalJobs: LocalUploadJob[] = localList.map((item, idx) => ({
        jobId: `lj_${now}_${idx}_${Math.random().toString(36).slice(2, 7)}`,
        stagingItemId: item.id,
        item,
        dstDir,
        conflictPolicy,
        state: "queued",
        progressPct: 0,
        transferredBytes: 0,
        totalBytes: item.size,
        speedBps: 0,
        message: "排队等待流式上传",
        error: null,
      }));

      setSubmittingOp(op);
      if (newLocalJobs.length > 0) {
        setLocalJobs((prev) => [...newLocalJobs, ...prev]);
      }

      triggerOpticWave(op === "move" ? "ocean" : "colorful", triggerBtn);
      setTab("queue");

      window.setTimeout(() => {
        const tasks: Promise<void>[] = [];
        if (cloudList.length > 0) {
          tasks.push(
            startCloudJobsAsync(cloudList, dstDir, op, conflictPolicy)
          );
        }
        if (newLocalJobs.length > 0) {
          tasks.push(
            runLocalUploadsAsync(newLocalJobs, dstDir, conflictPolicy)
          );
        }
        void Promise.allSettled(tasks).finally(() => {
          setSubmittingOp(null);
        });
      }, 0);
    },
    [
      conflictPolicy,
      currentPath,
      onToast,
      runLocalUploadsAsync,
      startCloudJobsAsync,
      submittingOp,
      triggerOpticWave,
    ]
  );

  // 失败/已取消的云端跨盘任务：差量跳过已落盘且 size 一致子文件，仅重试未完成项
  const handleRetryCloudJob = useCallback(
    async (job: CloudCopyJobSnapshot) => {
      if (busyJobIds[job.jobId]) return;
      setBusyJobIds((prev) => ({ ...prev, [job.jobId]: true }));
      notifiedCloudTerminalRef.current.delete(job.jobId);
      try {
        const updated = await withTimeout(
          invoke<CloudCopyJobSnapshot>("staging_retry_cloud_copy_job", {
            jobId: job.jobId,
          }),
          SINGLE_REQUEST_TIMEOUT_MS,
          `重试「${job.name}」`
        );
        setCloudJobs((prev) => upsertCloudJob(prev, updated));
        triggerOpticWave("ocean", pillSourceRef.current);
      } catch (err) {
        onToastRef.current(`重试「${job.name}」失败：${String(err)}`);
      } finally {
        setBusyJobIds((prev) => {
          const next = { ...prev };
          delete next[job.jobId];
          return next;
        });
      }
    },
    [busyJobIds, triggerOpticWave]
  );

  // 取消正在扫描/复制/对账的云端跨盘任务（源盘绝对安全保留）
  const handleCancelCloudJob = useCallback(
    async (job: CloudCopyJobSnapshot) => {
      if (busyJobIds[job.jobId]) return;
      setBusyJobIds((prev) => ({ ...prev, [job.jobId]: true }));
      try {
        const updated = await withTimeout(
          invoke<CloudCopyJobSnapshot | null>("staging_cancel_cloud_copy_job", {
            jobId: job.jobId,
          }),
          SINGLE_REQUEST_TIMEOUT_MS,
          `取消「${job.name}」`
        );
        if (updated) {
          setCloudJobs((prev) => upsertCloudJob(prev, updated));
        }
      } catch (err) {
        onToastRef.current(`取消「${job.name}」失败：${String(err)}`);
      } finally {
        setBusyJobIds((prev) => {
          const next = { ...prev };
          delete next[job.jobId];
          return next;
        });
      }
    },
    [busyJobIds]
  );

  // 移除单条已结束的云端跨盘任务记录
  const handleDismissCloudJob = useCallback(async (jobId: string) => {
    try {
      await invoke("staging_dismiss_cloud_copy_job", { jobId });
      notifiedCloudTerminalRef.current.delete(jobId);
      setCloudJobs((prev) => prev.filter((x) => x.jobId !== jobId));
    } catch (err) {
      onToastRef.current(`移除记录失败：${String(err)}`);
    }
  }, []);

  // 失败的本地上传任务一键重试
  const handleRetryLocalJob = useCallback(
    (job: LocalUploadJob) => {
      setLocalJobs((prev) =>
        prev.map((j) =>
          j.jobId === job.jobId
            ? { ...j, state: "queued", progressPct: 0, error: null }
            : j
        )
      );
      window.setTimeout(() => {
        void runLocalUploadsAsync([job], job.dstDir, job.conflictPolicy);
      }, 0);
    },
    [runLocalUploadsAsync]
  );

  // 拖拽接收
  const handleDragOverZone = (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (!dropZoneHover) setDropZoneHover(true);
  };

  const handleDragLeaveZone = (e: React.DragEvent) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    setDropZoneHover(false);
  };

  const handleDropOnZone = (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    setDropZoneHover(false);

    const cloudRaw =
      e.dataTransfer.getData("application/x-purecloud-entry") ||
      e.dataTransfer.getData("application/x-cloudglass-entry");
    if (cloudRaw && onAddCloudEntry) {
      try {
        const entry = JSON.parse(cloudRaw) as FsEntry;
        onAddCloudEntry(entry);
        onToggleExpand(true);
        triggerOpticWave("ocean", pillSourceRef.current, 60);
        return;
      } catch {
        // ignore invalid payload
      }
    }

    if (
      e.dataTransfer.files &&
      e.dataTransfer.files.length > 0 &&
      onAddLocalFiles
    ) {
      onAddLocalFiles(Array.from(e.dataTransfer.files));
      onToggleExpand(true);
      triggerOpticWave("ocean", pillSourceRef.current, 60);
    }
  };

  // Rust TransferEngine 队列控制
  const handlePauseTask = async (taskId: string) => {
    const snap = await invoke<TransferQueueSnapshot>("pause_transfer_task", {
      taskId,
    });
    setQueue(snap);
  };

  const handleResumeTask = async (taskId: string) => {
    const snap = await invoke<TransferQueueSnapshot>("resume_transfer_task", {
      taskId,
    });
    setQueue(snap);
  };

  const handleCancelTask = async (taskId: string) => {
    const snap = await invoke<TransferQueueSnapshot>("cancel_transfer_task", {
      taskId,
    });
    setQueue(snap);
  };

  const handleRetryTask = async (taskId: string) => {
    const snap = await invoke<TransferQueueSnapshot>("retry_transfer_task", {
      taskId,
    });
    setQueue(snap);
  };

  const handleClearFinished = async () => {
    setCloudJobs((prev) =>
      prev.filter(
        (j) =>
          j.state !== "completed" &&
          j.state !== "skipped" &&
          j.state !== "cancelled"
      )
    );
    setLocalJobs((prev) =>
      prev.filter((j) => j.state !== "completed" && j.state !== "skipped")
    );
    try {
      await invoke<number>("staging_clear_finished_cloud_copy_jobs");
    } catch {
      // ignore
    }
    try {
      const snap = await invoke<TransferQueueSnapshot>(
        "clear_finished_transfers"
      );
      setQueue(snap);
    } catch {
      // ignore
    }
  };

  const handleChangeConcurrency = async (limit: number) => {
    try {
      const snap = await invoke<TransferQueueSnapshot>(
        "set_transfer_concurrency",
        {
          limit,
        }
      );
      setQueue(snap);
    } catch (err) {
      onToast(String(err));
    }
  };

  // 汇总统计
  const cloudRunningCount = useMemo(
    () => cloudJobs.filter((j) => isCloudJobRunning(j.state)).length,
    [cloudJobs]
  );
  const cloudQueuedCount = useMemo(
    () => cloudJobs.filter((j) => j.state === "queued").length,
    [cloudJobs]
  );
  const localRunningCount = useMemo(
    () => localJobs.filter((j) => j.state === "running").length,
    [localJobs]
  );
  const localQueuedCount = useMemo(
    () => localJobs.filter((j) => j.state === "queued").length,
    [localJobs]
  );
  const localSpeedBps = useMemo(
    () =>
      localJobs.reduce(
        (sum, j) => (j.state === "running" ? sum + (j.speedBps || 0) : sum),
        0
      ),
    [localJobs]
  );
  const cloudSpeedBps = useMemo(
    () =>
      cloudJobs.reduce(
        (sum, j) => (isCloudJobRunning(j.state) ? sum + (j.speedBps || 0) : sum),
        0
      ),
    [cloudJobs]
  );

  const totalQueueCount =
    cloudJobs.length + localJobs.length + queue.tasks.length;
  const activeCount = queue.active_count + cloudRunningCount + localRunningCount;
  const queuedCount =
    cloudQueuedCount +
    localQueuedCount +
    queue.tasks.filter((t) => t.state === "queued").length;
  const combinedSpeedBps = queue.total_speed_bps + localSpeedBps + cloudSpeedBps;
  const finishedCount =
    cloudJobs.filter(
      (j) =>
        j.state === "completed" ||
        j.state === "skipped" ||
        j.state === "cancelled"
    ).length +
    localJobs.filter((j) => j.state === "completed" || j.state === "skipped")
      .length +
    queue.tasks.filter(
      (t) =>
        t.state === "completed" ||
        t.state === "skipped" ||
        t.state === "cancelled"
    ).length;

  const hasCircuitBreakAlert = useMemo(
    () => cloudJobs.some((j) => j.state === "failed" && j.circuitBroken),
    [cloudJobs]
  );

  const hasBasket = stagingItems.length > 0;
  const hasTasks = totalQueueCount > 0;

  if (!hasBasket && !hasTasks && !expanded && !isAnticipating) {
    return null;
  }

  const canDropHere = normalizeDirKey(currentPath) !== "/";
  const basketTotalBytes = stagingItems.reduce(
    (acc, it) => acc + (it.size || 0),
    0
  );
  const hasLocalOnly =
    stagingItems.length > 0 && stagingItems.every((it) => it.kind === "external");
  const isTransferringAnything = activeCount > 0 || submittingOp !== null;
  const conflictIdx = Math.max(
    0,
    CONFLICT_OPTIONS.findIndex((o) => o.key === conflictPolicy)
  );

  return (
    <div
      data-staging-bar=""
      onDragOver={handleDragOverZone}
      onDragLeave={handleDragLeaveZone}
      onDrop={handleDropOnZone}
      className={`pointer-events-none fixed inset-x-0 flex justify-center px-3.5 pb-[var(--cg-safe-bottom,env(safe-area-inset-bottom,0px))] lg:left-[var(--cg-sidebar-offset,252px)] ${
        expanded ? "bottom-3 z-40 lg:bottom-5" : "bottom-3 z-30 lg:bottom-5"
      }`}
    >
      <AnimatePresence mode="wait" initial={false}>
      {!expanded ? (
        /* ==================== 收起态：Dynamic Optical Capsule（光学灵动胶囊 · 零 WebGL 留存） ==================== */
        <motion.div
          key="basket-capsule"
          initial={{ opacity: 0, y: 18, scale: 0.9 }}
          animate={{ opacity: 1, y: 0, scale: isAnticipating ? 1.035 : 1 }}
          exit={{ opacity: 0, y: 10, scale: 0.92 }}
          transition={SPRING_POPOVER}
          onClick={() => {
            if (!hasBasket && hasTasks) setTab("queue");
            onToggleExpand(true);
          }}
          className="cg-light-dock cg-gpu-layer pointer-events-auto relative origin-bottom cursor-pointer overflow-hidden rounded-full"
        >
          {(isTransferringAnything || isAnticipating) && (
            <div
              aria-hidden="true"
              className="cg-light-chromatic-line pointer-events-none absolute inset-x-5 top-0 z-20 h-[2px]"
            />
          )}

          <div className="cg-tap cg-text flex items-center justify-between gap-3 py-2 pr-2.5 pl-2.5">
            <div className="flex min-w-0 items-center gap-2.5">
              <div
                ref={pillSourceRef}
                className="cg-ink-badge relative flex h-8.5 min-w-8.5 shrink-0 items-center justify-center rounded-full px-2"
              >
                {isTransferringAnything ? (
                  <StreamFlowLoader
                    variant="dotStream"
                    size={24}
                    speed={2.5}
                    color="currentColor"
                  />
                ) : queuedCount > 0 ? (
                  <QueueWaitingLoader size={20} speed={1.4} color="currentColor" />
                ) : hasCircuitBreakAlert ? (
                  <ShieldAlert className="h-4 w-4 text-rose-500" />
                ) : isAnticipating ? (
                  <Upload className="h-4 w-4" />
                ) : (
                  <ShoppingBasket className="h-4 w-4" />
                )}
                {hasBasket &&
                  !isTransferringAnything &&
                  queuedCount === 0 &&
                  !hasCircuitBreakAlert && (
                    <span className="cg-num ml-1 text-[11px] font-bold">
                      {stagingItems.length}
                    </span>
                  )}
              </div>

              <div className="flex min-w-0 items-center gap-2 pr-1 text-xs">
                <span className="cg-text truncate font-semibold tracking-tight">
                  {isAnticipating
                    ? "松开添加到中转栏"
                    : hasCircuitBreakAlert
                    ? "传输已暂停 · 源文件完好"
                    : isTransferringAnything
                    ? `传输中 · ${Math.max(1, activeCount)} 项`
                    : queuedCount > 0
                    ? `等待中 · ${queuedCount} 项`
                    : hasBasket
                    ? "中转栏就绪"
                    : `传输任务 · ${totalQueueCount} 项`}
                </span>
                {combinedSpeedBps > 0 && (
                  <span className="cg-ink-tint-strong cg-num cg-text shrink-0 rounded-full px-2.5 py-0.5 font-mono text-[11px] font-semibold">
                    {formatSpeed(combinedSpeedBps)}
                  </span>
                )}
                {hasBasket &&
                  canDropHere &&
                  !isAnticipating &&
                  !isTransferringAnything && (
                    <span className="cg-text-muted hidden max-w-[180px] truncate font-mono text-[11px] sm:inline">
                      → {currentPath}
                    </span>
                  )}
              </div>
            </div>

            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onToggleExpand(true);
              }}
              className="cg-tap cg-light-well cg-text flex h-8 w-8 shrink-0 items-center justify-center rounded-full hover:bg-slate-900/[0.06]"
              title="展开中转栏"
            >
              <ChevronUp className="h-4 w-4" />
            </button>
          </div>
        </motion.div>
      ) : (
        /* ==================== 展开态：中转与传输面板 ==================== */
        <motion.div
          key="basket-panel"
          initial={{ opacity: 0, y: 22 }}
          animate={{ opacity: 1, y: 0 }}
          exit={{ opacity: 0, y: 16 }}
          transition={SPRING_SHEET_ELASTIC}
          className="cg-light-dock cg-gpu-layer cg-text pointer-events-auto relative w-full max-w-2xl origin-bottom overflow-hidden rounded-[26px]"
        >
          {(isTransferringAnything || isAnticipating) && (
            <div
              aria-hidden="true"
              className="cg-light-chromatic-line pointer-events-none absolute inset-x-8 top-0 z-20 h-[2px]"
            />
          )}

          <DistortionWave
            key="light-panel-wave"
            ref={waveRef}
            theme={themeMode}
            type="vertical"
            palette={wavePalette}
            waveStyle={LIGHT_WAVE_STYLE}
            scrub={anticipationScrub}
            cornerRadius={26}
            capture={!isAndroidRuntime}
            prewarm={false}
            resolution={isAndroidRuntime ? 1 : undefined}
            reducedMotion="never"
            onFinish={() => waveRef.current?.release()}
            style={{
              width: "100%",
              borderRadius: 26,
              overflow: "hidden",
            }}
          >
            <div className="cg-panel-body w-full">
              {/* 顶部仪表控制栏 */}
              <div
                onMouseDown={startDesktopWindowDragIfBlank}
                onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
                className="cg-divider cg-panel-header flex items-center justify-between gap-3 border-b px-4 py-3 sm:px-5"
              >
                <div className="flex min-w-0 items-center gap-2.5">
                  <div
                    ref={pillSourceRef}
                    className="cg-ink-badge relative flex h-8.5 min-w-8.5 shrink-0 items-center justify-center rounded-xl px-2"
                  >
                    {isTransferringAnything ? (
                      <StreamFlowLoader
                        variant="dotStream"
                        size={24}
                        speed={2.5}
                        color="currentColor"
                      />
                    ) : queuedCount > 0 ? (
                      <QueueWaitingLoader size={20} speed={1.4} color="currentColor" />
                    ) : (
                      <ShoppingBasket className="h-4 w-4" />
                    )}
                    {hasBasket && !isTransferringAnything && queuedCount === 0 && (
                      <span className="cg-num ml-1 text-[10.5px] font-bold">
                        {stagingItems.length}
                      </span>
                    )}
                  </div>

                  {/* 双页签 CNC 滑块 */}
                  <div className="liquid-pill-track relative grid grid-cols-2 rounded-xl p-0.5">
                    <div
                      style={{
                        width: "calc((100% - 4px) / 2)",
                        transform: `translate3d(${
                          tab === "basket" ? 0 : 100
                        }%, 0, 0)`,
                        transition:
                          "transform 180ms cubic-bezier(0.22, 1, 0.36, 1)",
                      }}
                      className="cg-light-thumb pointer-events-none absolute top-0.5 bottom-0.5 left-0.5 rounded-[9px]"
                    />
                    <button
                      type="button"
                      onClick={() => setTab("basket")}
                      className={`cg-tap relative z-10 rounded-[9px] px-3.5 py-1.5 text-xs whitespace-nowrap ${
                        tab === "basket"
                          ? "cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      暂存清单 ({stagingItems.length})
                    </button>
                    <button
                      type="button"
                      onClick={() => setTab("queue")}
                      className={`cg-tap relative z-10 flex items-center justify-center gap-1.5 rounded-[9px] px-3.5 py-1.5 text-xs whitespace-nowrap ${
                        tab === "queue"
                          ? "cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      <span>传输队列 ({totalQueueCount})</span>
                      {(activeCount > 0 || queuedCount > 0) && (
                        <span
                          style={{ backgroundColor: "var(--cg-ink)" }}
                          className="h-1.5 w-1.5 animate-pulse rounded-full"
                        />
                      )}
                    </button>
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  {combinedSpeedBps > 0 && (
                    <div className="cg-ink-tint cg-num cg-text hidden items-center gap-1.5 rounded-xl px-2.5 py-1 font-mono text-[11px] font-semibold sm:flex">
                      <Activity className="h-3.5 w-3.5" />
                      <span>{formatSpeed(combinedSpeedBps)}</span>
                    </div>
                  )}
                  <button
                    type="button"
                    data-testid="transfer-history-toggle"
                    aria-label="中转历史记录"
                    aria-expanded={historyOpen}
                    title="中转历史记录"
                    onClick={() => {
                      setTransferHistory(loadTransferHistory());
                      setHistoryOpen((v) => !v);
                    }}
                    className={`cg-tap flex h-8 w-8 items-center justify-center rounded-xl transition-colors ${
                      historyOpen
                        ? "cg-ink-tint cg-accent-text"
                        : "cg-btn-ghost cg-text-subtle opacity-75 hover:opacity-100"
                    }`}
                  >
                    <Clock className="h-3.5 w-3.5" />
                  </button>
                  <button
                    type="button"
                    onClick={() => onToggleExpand(false)}
                    className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-xl"
                    title="收起"
                  >
                    <ChevronDown className="h-4 w-4" />
                  </button>
                </div>
              </div>

              {/* 隐蔽折叠的中转历史记录抽屉（按需点右上角时钟小图标展开，默认完全隐藏不抢视觉） */}
              <CgCollapse open={historyOpen}>
                <div
                  data-testid="transfer-history-panel"
                  className="cg-divider border-b px-4 py-3 sm:px-5"
                >
                  <div className="mb-2 flex items-center justify-between gap-2">
                    <span className="cg-text-muted flex items-center gap-1.5 text-[11.5px] font-semibold">
                      <Clock className="h-3.5 w-3.5" />
                      <span>中转历史记录 ({transferHistory.length})</span>
                    </span>
                    {transferHistory.length > 0 && (
                      <button
                        type="button"
                        data-testid="transfer-history-clear"
                        onClick={() => setTransferHistory(clearTransferHistory())}
                        className="cg-tap cg-text-subtle hover:cg-text inline-flex items-center gap-1 rounded-lg px-2 py-0.5 text-[11px]"
                      >
                        <Trash2 className="h-3 w-3" />
                        <span>清空</span>
                      </button>
                    )}
                  </div>
                  {transferHistory.length === 0 ? (
                    <div className="cg-well cg-text-subtle rounded-xl py-4 text-center text-[11px]">
                      暂无历史中转记录
                    </div>
                  ) : (
                    <div className="cg-well max-h-48 divide-y divide-[var(--cg-border)] overflow-y-auto rounded-xl">
                      {transferHistory.map((rec) => {
                        const opLabel =
                          rec.operation === "move"
                            ? "移动"
                            : rec.operation === "upload"
                              ? "上传"
                              : rec.operation === "ingest"
                                ? "转存"
                                : "复制";
                        const stateLabel =
                          rec.state === "completed"
                            ? "已完成"
                            : rec.state === "skipped"
                              ? "已跳过"
                              : rec.state === "cancelled"
                                ? "已取消"
                                : "失败";
                        const stateTone =
                          rec.state === "completed"
                            ? "text-emerald-600 dark:text-emerald-400"
                            : rec.state === "failed"
                              ? "text-rose-600 dark:text-rose-400"
                              : "cg-text-muted";
                        const timeText = new Date(rec.finishedAt).toLocaleString([], {
                          month: "2-digit",
                          day: "2-digit",
                          hour: "2-digit",
                          minute: "2-digit",
                        });
                        return (
                          <div
                            key={`${rec.id}-${rec.finishedAt}`}
                            data-testid="transfer-history-row"
                            className="flex items-center justify-between gap-2.5 px-3 py-2 text-[11px]"
                          >
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span className="cg-pill-white shrink-0 rounded-md px-1.5 py-0.5 text-[9.5px] font-semibold">
                                  {opLabel}
                                </span>
                                <span className="cg-text truncate font-medium">
                                  {rec.name}
                                </span>
                              </div>
                              <div className="cg-text-subtle mt-0.5 truncate font-mono text-[10px]">
                                {rec.srcLabel} → {rec.dstDir}
                                {rec.sizeBytes > 0 ? ` · ${formatBytes(rec.sizeBytes)}` : ""}
                              </div>
                            </div>
                            <div className="shrink-0 text-right">
                              <div className={`text-[10.5px] font-semibold ${stateTone}`}>
                                {stateLabel}
                              </div>
                              <div className="cg-text-subtle cg-num text-[9.5px]">
                                {timeText}
                              </div>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              </CgCollapse>

              {/* 面板内容区 */}
              <div className="px-4 pt-3.5 pb-4.5 sm:px-5">
                {tab === "basket" ? (
                  <div className="space-y-3">
                    {stagingItems.length === 0 ? (
                      <div className="cg-card rounded-2xl py-7 text-center text-xs">
                        <div className="cg-icon-lens mx-auto mb-2.5 flex h-10 w-10 items-center justify-center rounded-2xl">
                          <Sparkles className="cg-text h-4.5 w-4.5" />
                        </div>
                        <div className="cg-text font-semibold">
                          {isAnticipating
                            ? "松开添加到中转栏"
                            : "选择或拖入文件到此处"}
                        </div>
                        <div className="cg-text-muted mt-1 text-[11px]">
                          移动文件会在校验完成后再清理源文件
                        </div>
                      </div>
                    ) : (
                      <>
                        {/* 摘要条 */}
                        <div className="cg-text-muted flex items-center justify-between px-0.5 text-[11.5px]">
                          <span>
                            已选择{" "}
                            <strong className="cg-num cg-text font-semibold">
                              {stagingItems.length}
                            </strong>{" "}
                            项
                            {basketTotalBytes > 0 &&
                              ` · ${formatBytes(basketTotalBytes)}`}
                          </span>
                          <button
                            type="button"
                            disabled={submittingOp !== null}
                            onClick={onClearStaging}
                            className="cg-tap cg-text-muted hover:cg-text flex items-center gap-1 font-medium disabled:opacity-40"
                          >
                            <Trash2 className="h-3 w-3" />
                            <span>清空</span>
                          </button>
                        </div>

                        {/* 暂存条目列表 */}
                        <div className="max-h-44 space-y-1.5 overflow-y-auto pr-0.5">
                          {stagingItems.map((item) => (
                            <div
                              key={item.id}
                              className="cg-card-white flex items-center justify-between gap-2 rounded-2xl px-3.5 py-2 text-xs"
                            >
                              <div className="flex min-w-0 items-center gap-2">
                                {item.isDir ? (
                                  <Folder className="h-4 w-4 shrink-0 text-blue-500" />
                                ) : item.kind === "external" ? (
                                  <HardDrive className="h-4 w-4 shrink-0 text-emerald-600" />
                                ) : (
                                  <File className="cg-text-muted h-4 w-4 shrink-0" />
                                )}
                                <DrivePillBadge
                                  kind={
                                    item.kind === "vfs"
                                      ? item.provider
                                      : undefined
                                  }
                                  isLocal={item.kind === "external"}
                                />
                                <span
                                  className="cg-text truncate font-medium"
                                  title={
                                    item.kind === "vfs"
                                      ? item.fullPath
                                      : item.localPath || item.name
                                  }
                                >
                                  {item.name}
                                </span>
                              </div>

                              <div className="flex shrink-0 items-center gap-2">
                                {!item.isDir && item.size > 0 && (
                                  <span className="cg-num cg-text-muted font-mono text-[11px]">
                                    {formatBytes(item.size)}
                                  </span>
                                )}
                                <button
                                  type="button"
                                  onClick={() => onRemoveStagingItem(item.id)}
                                  className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-full"
                                  title="移出"
                                >
                                  <X className="h-3.5 w-3.5" />
                                </button>
                              </div>
                            </div>
                          ))}
                        </div>

                        {/* 目标路径 + 冲突策略 CNC 分段条 */}
                        <div className="cg-card flex flex-wrap items-center justify-between gap-2 rounded-2xl px-3.5 py-2.5 text-xs">
                          <div className="flex min-w-0 items-center gap-1.5">
                            <span className="cg-text-muted shrink-0 text-[11px]">
                              目标位置
                            </span>
                            <span
                              className={`truncate font-mono text-xs ${
                                canDropHere
                                  ? "cg-text font-semibold"
                                  : "cg-text-muted"
                              }`}
                            >
                              {canDropHere
                                ? currentPath
                                : "请先打开目标文件夹"}
                            </span>
                          </div>

                          <div className="liquid-pill-track relative grid grid-cols-3 rounded-xl p-0.5">
                            <div
                              style={{
                                width: "calc((100% - 4px) / 3)",
                                transform: `translate3d(${
                                  conflictIdx * 100
                                }%, 0, 0)`,
                                transition:
                                  "transform 170ms cubic-bezier(0.22, 1, 0.36, 1)",
                                backgroundColor: "var(--cg-ink)",
                              }}
                              className="pointer-events-none absolute top-0.5 bottom-0.5 left-0.5 rounded-[8px]"
                            />
                            {CONFLICT_OPTIONS.map((opt) => (
                              <button
                                key={opt.key}
                                type="button"
                                onClick={() => setConflictPolicy(opt.key)}
                                className={`cg-tap relative z-10 rounded-[8px] px-2.5 py-1 text-[11px] whitespace-nowrap ${
                                  conflictPolicy === opt.key
                                    ? "font-semibold text-white"
                                    : "cg-text-muted"
                                }`}
                              >
                                {opt.label}
                              </button>
                            ))}
                          </div>
                        </div>

                        {/* 双操作主行动钮 */}
                        <div
                          className={`grid gap-2.5 pt-0.5 ${
                            hasLocalOnly ? "grid-cols-1" : "grid-cols-2"
                          }`}
                        >
                          {!hasLocalOnly && (
                            <button
                              ref={copyBtnRef}
                              type="button"
                              disabled={!canDropHere || submittingOp !== null}
                              onClick={() =>
                                handleDispatchStaging(
                                  stagingItems,
                                  "copy",
                                  copyBtnRef.current
                                )
                              }
                              className="cg-btn-secondary flex items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-semibold disabled:opacity-40"
                            >
                              {submittingOp === "copy" ? (
                                <StreamFlowLoader
                                  variant="dotStream"
                                  size={24}
                                  speed={2.5}
                                  color="var(--cg-ink)"
                                />
                              ) : (
                                <Copy className="cg-text h-3.5 w-3.5" />
                              )}
                              <span>复制到当前目录</span>
                            </button>
                          )}

                          <button
                            ref={moveBtnRef}
                            type="button"
                            disabled={!canDropHere || submittingOp !== null}
                            onClick={() =>
                              handleDispatchStaging(
                                stagingItems,
                                hasLocalOnly ? "copy" : "move",
                                moveBtnRef.current
                              )
                            }
                            className="cg-btn-primary flex items-center justify-center gap-2 rounded-2xl py-2.5 text-xs font-semibold disabled:opacity-40"
                          >
                            {submittingOp !== null ? (
                              <StreamFlowLoader
                                variant="dotStream"
                                size={24}
                                speed={2.5}
                                color="#FFFFFF"
                              />
                            ) : hasLocalOnly ? (
                              <CheckCircle2 className="h-4 w-4 text-white" />
                            ) : (
                              <MoveRight className="h-4 w-4 text-white" />
                            )}
                            <span>
                              {hasLocalOnly
                                ? "流式上传至当前目录"
                                : "安全移动至当前目录"}
                            </span>
                          </button>
                        </div>
                      </>
                    )}
                  </div>
                ) : (
                  /* ==================== 后台任务队列页签 ==================== */
                  <div className="space-y-2.5">
                    <div className="cg-text-muted flex flex-wrap items-center justify-between gap-2 text-[11px]">
                      <div className="flex items-center gap-2">
                        <span>并发通道</span>
                        <div className="liquid-pill-track flex items-center gap-0.5 rounded-full p-0.5">
                          {[2, 4, 6, 8, 12, 16].map((n) => (
                            <button
                              key={n}
                              type="button"
                              onClick={() => handleChangeConcurrency(n)}
                              className={`cg-tap rounded-full px-2.5 py-0.5 font-mono text-[10.5px] ${
                                queue.concurrency_limit === n
                                  ? "cg-light-thumb cg-text font-semibold"
                                  : "cg-text-muted"
                              }`}
                            >
                              {n}
                            </button>
                          ))}
                        </div>
                      </div>
                      {finishedCount > 0 && (
                        <button
                          type="button"
                          onClick={handleClearFinished}
                          className="cg-tap cg-text font-semibold hover:opacity-75"
                        >
                          清理已完成 ({finishedCount})
                        </button>
                      )}
                    </div>

                    {totalQueueCount === 0 ? (
                      <div className="cg-card cg-text-muted rounded-2xl py-7 text-center text-xs">
                        当前暂无后台跨盘或流式入盘任务
                      </div>
                    ) : (
                      <div className="max-h-60 space-y-2 overflow-y-auto pr-0.5">
                        {/* 1. Rust cloud_copy_guard 跨盘安全拷贝/移动任务 */}
                        {cloudJobs.map((job) => {
                          const isMoving = isCloudJobRunning(job.state);
                          const isQueued = job.state === "queued";
                          const isActive = isCloudJobActive(job.state);
                          const isBusy = Boolean(busyJobIds[job.jobId]);
                          const pct = Math.max(
                            0,
                            Math.min(100, Math.round(job.progress))
                          );
                          const hasDetails =
                            Array.isArray(job.mismatchDetails) &&
                            job.mismatchDetails.length > 0;
                          const isExpandedDetails = Boolean(
                            expandedDetailIds[job.jobId]
                          );
                          const visibleDetails = isExpandedDetails
                            ? job.mismatchDetails
                            : job.mismatchDetails.slice(0, 3);

                          return (
                            <div
                              key={job.jobId}
                              className="cg-card-white space-y-2 rounded-2xl px-3.5 py-3 text-xs"
                            >
                              <div className="flex items-center justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-2">
                                  {isMoving ? (
                                    <StreamFlowLoader
                                      variant="dotStream"
                                      size={26}
                                      speed={2.5}
                                      color="var(--cg-ink)"
                                    />
                                  ) : isQueued ? (
                                    <QueueWaitingLoader
                                      size={22}
                                      speed={1.4}
                                      color="var(--cg-ink)"
                                    />
                                  ) : job.state === "completed" ? (
                                    <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-600" />
                                  ) : job.state === "failed" ? (
                                    job.circuitBroken ? (
                                      <ShieldAlert className="h-4 w-4 shrink-0 text-rose-600" />
                                    ) : (
                                      <AlertCircle className="h-4 w-4 shrink-0 text-rose-600" />
                                    )
                                  ) : job.isDir ? (
                                    <Folder className="h-4 w-4 shrink-0 text-blue-500" />
                                  ) : (
                                    <File className="cg-text-muted h-4 w-4 shrink-0" />
                                  )}

                                  <DrivePillBadge kind={job.provider} />
                                  <span
                                    className="cg-text truncate font-semibold"
                                    title={job.fullPath}
                                  >
                                    {job.name}
                                  </span>
                                </div>

                                <div className="flex shrink-0 items-center gap-1.5">
                                  <span
                                    className={`rounded-full px-2 py-0.5 text-[10px] font-semibold ${
                                      job.state === "completed"
                                        ? "bg-emerald-50 text-emerald-700 ring-1 ring-emerald-500/20"
                                        : job.state === "failed"
                                        ? "bg-rose-50 text-rose-700 ring-1 ring-rose-500/20"
                                        : job.state === "cancelled"
                                        ? "bg-amber-50 text-amber-700 ring-1 ring-amber-500/20"
                                        : job.state === "skipped"
                                        ? "cg-ink-tint-subtle cg-text-muted"
                                        : job.state === "verifying"
                                        ? "bg-indigo-50 text-indigo-700 ring-1 ring-indigo-500/20"
                                        : "cg-ink-tint cg-text"
                                    }`}
                                  >
                                    {job.state === "completed"
                                      ? job.sameDriveFastMove
                                        ? "同盘秒移"
                                        : job.operation === "move" &&
                                          job.sourceDeleted
                                        ? "已安全移动"
                                        : "已完成"
                                      : job.state === "failed"
                                      ? job.circuitBroken
                                        ? "熔断拦截 · 源安全"
                                        : job.sameDriveFastMove
                                        ? "同盘移动失败"
                                        : "校验拦截 · 源安全"
                                      : job.state === "cancelled"
                                      ? "已取消 · 源安全"
                                      : job.state === "skipped"
                                      ? "已跳过"
                                      : job.state === "scanning"
                                      ? "扫描目录树"
                                      : job.state === "verifying"
                                      ? "双端对账中"
                                      : isQueued
                                      ? "排队中"
                                      : `${pct}%`}
                                  </span>

                                  {isActive && (
                                    <button
                                      type="button"
                                      disabled={isBusy}
                                      onClick={() => handleCancelCloudJob(job)}
                                      className="cg-btn-secondary inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium disabled:opacity-40"
                                      title="安全取消（源盘文件完好保留）"
                                    >
                                      <Square className="h-2.5 w-2.5 fill-current" />
                                      <span>取消</span>
                                    </button>
                                  )}

                                  {(job.state === "failed" ||
                                    job.state === "cancelled") && (
                                    <button
                                      type="button"
                                      disabled={isBusy}
                                      onClick={() => handleRetryCloudJob(job)}
                                      className="cg-btn-primary inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold disabled:opacity-40"
                                    >
                                      <RotateCcw className="h-3 w-3" />
                                      <span>重试未完成项</span>
                                    </button>
                                  )}

                                  {isCloudJobTerminal(job.state) && (
                                    <button
                                      type="button"
                                      onClick={() =>
                                        handleDismissCloudJob(job.jobId)
                                      }
                                      className="cg-btn-ghost rounded-full p-1"
                                      title="移除记录"
                                    >
                                      <X className="h-3.5 w-3.5" />
                                    </button>
                                  )}
                                </div>
                              </div>

                              {job.isDir && job.filesTotal > 0 && (
                                <div className="flex items-center justify-between text-[11px]">
                                  <span className="cg-text font-medium">
                                    已完成 {job.filesDone} / 共 {job.filesTotal}{" "}
                                    个文件
                                    {job.filesFailed > 0 && (
                                      <span className="ml-1.5 font-semibold text-rose-600">
                                        （{job.filesFailed} 个未通过）
                                      </span>
                                    )}
                                  </span>
                                  <span className="cg-num cg-text-muted font-mono text-[10.5px]">
                                    {pct}%
                                  </span>
                                </div>
                              )}

                              {(isActive || job.state === "completed") && (
                                <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-900/[0.07]">
                                  <div
                                    style={{
                                      transform: `scaleX(${Math.max(
                                        isQueued ? 0.05 : 0.04,
                                        pct / 100
                                      )})`,
                                      transformOrigin: "left center",
                                      transition: "transform 180ms linear",
                                      backgroundColor:
                                        job.state === "completed"
                                          ? "#10B981"
                                          : "var(--cg-ink)",
                                    }}
                                    className="h-full w-full rounded-full"
                                  />
                                </div>
                              )}

                              <div className="cg-text-muted flex flex-wrap items-center justify-between gap-1 text-[11px]">
                                <span className="flex min-w-0 items-center gap-1 font-mono">
                                  <span className="truncate">{job.srcDir}</span>
                                  <ArrowRight className="h-3 w-3 shrink-0" />
                                  <span className="cg-text truncate font-medium">
                                    {job.dstDir}
                                  </span>
                                </span>
                                <span className="cg-text-subtle truncate text-[10.5px]">
                                  {job.statusText}
                                </span>
                              </div>

                              {(job.error || hasDetails) && (
                                <div
                                  className={`space-y-1.5 rounded-xl border px-3 py-2 text-[11px] leading-relaxed ${
                                    job.circuitBroken
                                      ? "border-rose-300 bg-rose-50 text-rose-800"
                                      : "border-rose-200 bg-rose-50/80 text-rose-700"
                                  }`}
                                >
                                  {job.circuitBroken && (
                                    <div className="flex items-center gap-1.5 font-semibold text-rose-700">
                                      <ShieldAlert className="h-3.5 w-3.5 shrink-0" />
                                      <span>
                                        空目录安全熔断 · 已保留源盘原文件
                                      </span>
                                    </div>
                                  )}
                                  {job.error && (
                                    <div className="break-all">{job.error}</div>
                                  )}
                                  {hasDetails && (
                                    <div className="space-y-1 border-t border-rose-200/80 pt-1.5 font-mono text-[10px] text-rose-700">
                                      {visibleDetails.map((detail, dIdx) => (
                                        <div
                                          key={`${job.jobId}_d_${dIdx}`}
                                          className="break-all"
                                        >
                                          • {detail}
                                        </div>
                                      ))}
                                      {job.mismatchDetails.length > 3 && (
                                        <button
                                          type="button"
                                          onClick={() =>
                                            setExpandedDetailIds((prev) => ({
                                              ...prev,
                                              [job.jobId]: !isExpandedDetails,
                                            }))
                                          }
                                          className="cg-tap font-sans text-[10px] font-semibold text-rose-800 underline underline-offset-2"
                                        >
                                          {isExpandedDetails
                                            ? "收起异常明细"
                                            : `展开其余 ${
                                                job.mismatchDetails.length - 3
                                              } 条异常明细`}
                                        </button>
                                      )}
                                    </div>
                                  )}
                                </div>
                              )}
                            </div>
                          );
                        })}

                        {/* 2. 本地流式上传任务 */}
                        {localJobs.map((job) => {
                          const isRunning = job.state === "running";
                          const isQueued = job.state === "queued";
                          return (
                            <div
                              key={job.jobId}
                              className="cg-card-white space-y-2 rounded-2xl px-3.5 py-3 text-xs"
                            >
                              <div className="flex items-center justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-2">
                                  {isRunning ? (
                                    <StreamFlowLoader
                                      variant="dotStream"
                                      size={26}
                                      speed={2.5}
                                      color="var(--cg-ink)"
                                    />
                                  ) : isQueued ? (
                                    <QueueWaitingLoader
                                      size={22}
                                      speed={1.4}
                                      color="var(--cg-ink)"
                                    />
                                  ) : job.state === "completed" ? (
                                    <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-600" />
                                  ) : (
                                    <AlertCircle className="h-4 w-4 shrink-0 text-rose-600" />
                                  )}
                                  <DrivePillBadge isLocal />
                                  <span className="cg-text truncate font-semibold">
                                    {job.item.name}
                                  </span>
                                </div>

                                <div className="flex shrink-0 items-center gap-1.5">
                                  {job.speedBps > 0 && isRunning && (
                                    <span className="cg-num cg-text font-mono text-[10.5px] font-semibold">
                                      {formatSpeed(job.speedBps)}
                                    </span>
                                  )}
                                  <span className="cg-ink-tint cg-text rounded-full px-2 py-0.5 font-mono text-[10px] font-semibold">
                                    {job.state === "completed"
                                      ? "已上传"
                                      : job.state === "failed"
                                      ? "失败"
                                      : job.state === "skipped"
                                      ? "已跳过"
                                      : isQueued
                                      ? "排队中"
                                      : `${job.progressPct}%`}
                                  </span>
                                  {job.state === "failed" && (
                                    <button
                                      type="button"
                                      onClick={() => handleRetryLocalJob(job)}
                                      className="cg-btn-primary inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold"
                                    >
                                      <RotateCcw className="h-3 w-3" />
                                      <span>重试</span>
                                    </button>
                                  )}
                                </div>
                              </div>

                              <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-900/[0.07]">
                                <div
                                  style={{
                                    transform: `scaleX(${Math.max(
                                      0.03,
                                      job.progressPct / 100
                                    )})`,
                                    transformOrigin: "left center",
                                    transition: "transform 140ms linear",
                                  }}
                                  className="h-full w-full rounded-full bg-emerald-500"
                                />
                              </div>

                              {job.error && (
                                <div className="rounded-xl border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-700 break-all">
                                  {job.error}
                                </div>
                              )}
                            </div>
                          );
                        })}

                        {/* 3. Rust TransferEngine 后台入盘队列任务 */}
                        {queue.tasks.map((t) => {
                          const pct =
                            t.total_bytes > 0
                              ? Math.min(
                                  100,
                                  Math.round(
                                    (t.transferred_bytes / t.total_bytes) * 100
                                  )
                                )
                              : t.state === "completed"
                              ? 100
                              : 0;
                          const isMoving =
                            t.state === "transferring" ||
                            t.state === "verifying";
                          const ingestStageLabel = videoIngestStageLabel(t);
                          const savingCaptions = t.video_ingest_stage === "downloading_subtitles" ||
                            t.video_ingest_stage === "saving_subtitles";
                          const showPhaseOnly = Boolean(ingestStageLabel) && (
                            t.state === "verifying" || t.video_ingest_stage === "processing" || savingCaptions
                          );

                          return (
                            <div
                              key={t.id}
                              className="cg-card-white space-y-2 rounded-2xl px-3.5 py-3 text-xs"
                            >
                              <div className="flex items-center justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-2">
                                  {isMoving ? (
                                    <StreamFlowLoader
                                      variant="dotStream"
                                      size={26}
                                      speed={2.5}
                                      color="var(--cg-ink)"
                                    />
                                  ) : t.state === "queued" ? (
                                    <QueueWaitingLoader
                                      size={22}
                                      speed={1.4}
                                      color="var(--cg-ink)"
                                    />
                                  ) : t.is_dir ? (
                                    <Folder className="h-4 w-4 shrink-0 text-blue-500" />
                                  ) : (
                                    <File className="cg-text-muted h-4 w-4 shrink-0" />
                                  )}
                                  <span className="cg-text truncate font-semibold">
                                    {t.name}
                                  </span>
                                </div>

                                <div className="flex shrink-0 items-center gap-1">
                                  {(t.state === "transferring" ||
                                    (t.state === "verifying" && savingCaptions) ||
                                    t.state === "queued") && (
                                    <button
                                      type="button"
                                      title="暂停"
                                      onClick={() => handlePauseTask(t.id)}
                                      className="cg-btn-secondary rounded-full p-1"
                                    >
                                      <Pause className="h-3.5 w-3.5" />
                                    </button>
                                  )}
                                  {t.state === "paused" && (
                                    <button
                                      type="button"
                                      title="恢复"
                                      onClick={() => handleResumeTask(t.id)}
                                      className="cg-btn-primary rounded-full p-1"
                                    >
                                      <Play className="h-3.5 w-3.5" />
                                    </button>
                                  )}
                                  {t.state === "failed" && (
                                    <button
                                      type="button"
                                      title="重试"
                                      onClick={() => handleRetryTask(t.id)}
                                      className="cg-btn-primary rounded-full p-1"
                                    >
                                      <RotateCcw className="h-3.5 w-3.5" />
                                    </button>
                                  )}
                                  {(t.state === "queued" ||
                                    t.state === "transferring" ||
                                    (t.state === "verifying" && savingCaptions) ||
                                    t.state === "paused") && (
                                    <button
                                      type="button"
                                      title="取消"
                                      onClick={() => handleCancelTask(t.id)}
                                      className="cg-btn-ghost rounded-full p-1"
                                    >
                                      <X className="h-3.5 w-3.5" />
                                    </button>
                                  )}
                                </div>
                              </div>

                              {!showPhaseOnly && (
                                <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-900/[0.07]">
                                  <div
                                    style={{
                                      transform: `scaleX(${pct / 100})`,
                                      transformOrigin: "left center",
                                      transition: "transform 140ms linear",
                                      backgroundColor: "var(--cg-ink)",
                                    }}
                                    className="h-full w-full rounded-full"
                                  />
                                </div>
                              )}

                              <div className="cg-text-muted flex flex-wrap items-center justify-between gap-1 text-[11px]">
                                <span className="flex items-center gap-1 truncate font-mono">
                                  <span>{taskSourceLabel(t)}</span>
                                  <ArrowRight className="h-3 w-3 shrink-0" />
                                  <span className="cg-text truncate font-medium">
                                    {t.dst_dir}
                                  </span>
                                </span>
                                {showPhaseOnly ? (
                                  <span role="status">
                                    {savingCaptions && "视频已入盘 · "}{ingestStageLabel}
                                  </span>
                                ) : (
                                  <span className="cg-num font-mono">
                                    {ingestStageLabel && `${ingestStageLabel} · `}
                                    {formatBytes(t.transferred_bytes)}
                                    {t.total_bytes > 0 && ` / ${formatBytes(t.total_bytes)} (${pct}%)`}
                                    {t.speed_bps > 0 && ` · ${formatSpeed(t.speed_bps)}`}
                                  </span>
                                )}
                              </div>

                              {t.state === "completed" && t.video_ingest_stage && (
                                <div className="cg-text-muted text-[11px]" role="status">
                                  {t.video_subtitle_notice ? `视频已入盘 · ${t.video_subtitle_notice}` :
                                    t.sub_files_done > 1 ? "视频和字幕已入盘" : "媒体已入盘"}
                                </div>
                              )}

                              {t.error && (
                                <div className="rounded-xl border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-700 break-all">
                                  {t.error}
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                )}
              </div>
            </div>
          </DistortionWave>
        </motion.div>
      )}
      </AnimatePresence>
    </div>
  );
});
