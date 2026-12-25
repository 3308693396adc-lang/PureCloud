import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion, useIsPresent } from "framer-motion";
import {
  AlertCircle,
  ArrowLeft,
  Check,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  ClipboardPaste,
  Clock,
  Download,
  FileAudio,
  FileText,
  Film,
  Folder,
  FolderOpen,
  FolderPlus,
  Image as ImageIcon,
  Link2,
  RefreshCw,
  Square,
  Wrench,
  X,
} from "lucide-react";
import {
  DRIVE_META,
  formatBytes,
  isCoreDriveBrand,
  SPRING_SHEET_ELASTIC,
  type BaiduAuthStatus,
  type CloudDriveKind,
  type ConflictPolicy,
  type FsEntry,
  type FsListResponse,
  type MountedDriveSummary,
} from "../../types/cloud";
import type { UserPreferences } from "../../types/engine";
import { readTextSafe } from "../../utils/external";
import type {
  ClassifiedIngestInput,
  IngestLinkKind,
  MediaToolchainStatus,
  ShareFileNode,
  ShareResolveResponse,
  ShareSaveSubmitResult,
  VideoAuthStatus,
  VideoIngestSpec,
  VideoIngestSubmitResult,
  VideoInspectResult,
  VideoQualityOption,
} from "../../types/ingest";
import {
  clearIngestHistory,
  loadIngestHistory,
  upsertIngestHistory,
  type IngestHistoryItem,
} from "../../utils/ingestHistory";
import {
  loadIngestTargetMemory,
  pickInitialIngestTarget,
  pickResolvedIngestTarget,
  rememberIngestTarget,
} from "../../utils/ingestTargetMemory";
import {
  recordSavedFiles,
  registerPendingVideoCover,
} from "../../utils/recentActivity";
import {
  DirectoryReadLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";
import {
  DesktopWindowControls,
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
  useRegisterModalWindowOverlay,
} from "../Layout/DesktopWindowControls";
import { CgCollapse, CgSelect } from "../ui/Primitives";
import {
  IngestAuthControls,
  inferSiteKeyFromInput,
  type ActiveAuthPanel,
  type AuthSiteKey,
} from "./IngestAuthControls";

interface LinkIngestModalProps {
  open: boolean;
  currentPath: string;
  drives: MountedDriveSummary[];
  defaultMediaRoot?: string;
  preferences?: UserPreferences;
  onClose: () => void;
  onDirectoryMutated: (dirPath: string) => void;
  onOpenTransferBasket: () => void;
  onToast: (msg: string) => void;
}

interface ShareCrumb {
  id: string;
  label: string;
}

const SPEC_TABS: { key: VideoIngestSpec; label: string }[] = [
  { key: "hd_video_mp4", label: "MP4 视频" },
  { key: "audio_m4a", label: "M4A 音频" },
  { key: "audio_mp3", label: "MP3 音频" },
];

function formatDuration(secs: number | null): string {
  if (!secs || secs <= 0 || !Number.isFinite(secs)) return "";
  const total = Math.round(secs);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }
  return `${m}:${String(s).padStart(2, "0")}`;
}

function getKindShortLabel(kind: IngestLinkKind): string {
  switch (kind) {
    case "quark_share":
      return "夸克分享";
    case "aliyun_share":
      return "阿里云盘";
    case "gdrive_share":
      return "Google Drive";
    case "baidu_share":
      return "百度网盘";
    case "video_url":
      return "视频链接";
  }
}

function formatQualityShortLabel(q: VideoQualityOption): string {
  const id = q.id.toLowerCase();
  if (id === "best") return "最高画质";
  if (id === "2160") return "4K";
  if (id === "1440") return "2K";
  if (/^\d+$/.test(id)) return `${id}P`;
  return q.label;
}

function formatQualityOptionLabel(q: VideoQualityOption): string {
  const base = formatQualityShortLabel(q);
  return q.estimated_bytes ? `${base} · 约 ${formatBytes(q.estimated_bytes)}` : base;
}

function isMultiMediaOption(q: VideoQualityOption): boolean {
  return (
    q.id.startsWith("image_") ||
    q.id.startsWith("slide_video_") ||
    q.media_kind === "image" ||
    q.media_kind === "video"
  );
}

function isImageMediaOption(q: VideoQualityOption): boolean {
  return q.media_kind === "image" || q.id.startsWith("image_");
}

function normalizeCloudDirPath(raw: string): string {
  const trimmed = raw.trim().replace(/\\/g, "/");
  if (!trimmed || trimmed === "/") return "/";
  const parts = trimmed.split("/").filter(Boolean);
  return parts.length === 0 ? "/" : `/${parts.join("/")}`;
}

function extractDriveRootPath(path: string): string {
  const norm = normalizeCloudDirPath(path);
  if (norm === "/") return "/quark";
  const firstSeg = norm.split("/").filter(Boolean)[0];
  return firstSeg ? `/${firstSeg}` : "/quark";
}

function resolveDriveDisplayName(drive: MountedDriveSummary): string {
  if (drive.remark?.trim()) {
    return drive.remark.trim();
  }
  if (isCoreDriveBrand(drive.kind)) {
    return DRIVE_META[drive.kind].shortLabel;
  }
  return drive.mount_path.replace(/^\//, "") || drive.driver;
}

function isLocalOrDeviceDrive(kind: CloudDriveKind, mountPath: string): boolean {
  const lower = mountPath.toLowerCase();
  return (
    kind === "local" ||
    kind === "computer" ||
    lower === "/local" ||
    lower.startsWith("/local/") ||
    lower === "/computer" ||
    lower.startsWith("/computer/") ||
    lower.startsWith("/pc_")
  );
}

export const LinkIngestModal = memo(function LinkIngestModal(
  props: LinkIngestModalProps
) {
  useRegisterModalWindowOverlay(props.open);
  return (
    <AnimatePresence>
      {props.open && <LinkIngestModalBody {...props} />}
    </AnimatePresence>
  );
});

function LinkIngestModalBody({
  currentPath,
  drives,
  defaultMediaRoot,
  preferences,
  onClose,
  onDirectoryMutated,
  onOpenTransferBasket,
  onToast,
}: LinkIngestModalProps) {
  const open = useIsPresent();
  const [rawInput, setRawInput] = useState("");
  const [passcode, setPasscode] = useState("");
  const [classified, setClassified] = useState<ClassifiedIngestInput | null>(null);
  const [resolving, setResolving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  // 网盘分享状态（跨目录保留已勾选的指定文件/文件夹，支持进入大文件夹精准挑选单个小文件）
  const [shareData, setShareData] = useState<ShareResolveResponse | null>(null);
  const [shareCrumbs, setShareCrumbs] = useState<ShareCrumb[]>([]);
  const [selectedNodesMap, setSelectedNodesMap] = useState<Map<string, ShareFileNode>>(
    () => new Map()
  );
  const [submittingSave, setSubmittingSave] = useState(false);

  // 视频与多模态解析状态
  const [videoInfo, setVideoInfo] = useState<VideoInspectResult | null>(null);
  const [thumbFailed, setThumbFailed] = useState(false);
  const [selectedMediaIds, setSelectedMediaIds] = useState<Set<string>>(() => new Set());
  const [failedMediaThumbs, setFailedMediaThumbs] = useState<Set<string>>(() => new Set());
  const [toolchain, setToolchain] = useState<MediaToolchainStatus | null>(null);
  const [installingTools, setInstallingTools] = useState(false);
  const [manualToolSectionOpen, setManualToolSectionOpen] = useState(false);
  const [manualYtdlpPath, setManualYtdlpPath] = useState("");
  const [manualFfmpegPath, setManualFfmpegPath] = useState("");
  const [videoSpec, setVideoSpec] = useState<VideoIngestSpec>("hd_video_mp4");
  const [saveSubtitles, setSaveSubtitles] = useState(true);
  const [qualityId, setQualityId] = useState<string>("best");
  const [submittingVideo, setSubmittingVideo] = useState(false);

  // 倒三角折叠收纳：账号授权、同名策略、最近解析记录（默认收起）
  const [moreOpen, setMoreOpen] = useState(false);
  const [activeAuthPanel, setActiveAuthPanel] = useState<ActiveAuthPanel>("none");
  const [authSiteHint, setAuthSiteHint] = useState<AuthSiteKey>("youtube");
  const [videoAuth, setVideoAuth] = useState<VideoAuthStatus | null>(null);
  const [baiduAuth, setBaiduAuth] = useState<BaiduAuthStatus | null>(null);
  const [history, setHistory] = useState<IngestHistoryItem[]>([]);
  const latestRawInputRef = useRef(rawInput);
  latestRawInputRef.current = rawInput;

  // 保存路径与按需展开的目录选择器（默认收起，不把所有盘铺在明面上）
  const [targetDir, setTargetDir] = useState<string>("/quark");
  const [conflictPolicy, setConflictPolicy] = useState<ConflictPolicy>("rename");
  const [folderPickerOpen, setFolderPickerOpen] = useState<boolean>(false);
  const [pickerDir, setPickerDir] = useState<string>("/quark");
  const [pickerSubFolders, setPickerSubFolders] = useState<FsEntry[]>([]);
  const [pickerLoading, setPickerLoading] = useState<boolean>(false);
  const [pickerError, setPickerError] = useState<string | null>(null);
  const [creatingSubFolder, setCreatingSubFolder] = useState<boolean>(false);
  const [newFolderName, setNewFolderName] = useState<string>("");
  const [creatingBusy, setCreatingBusy] = useState<boolean>(false);
  const folderCacheRef = useRef<Map<string, FsEntry[]>>(new Map());
  const pickerReqSeqRef = useRef<number>(0);
  const initializedForOpenRef = useRef<boolean>(false);
  const userTouchedTargetRef = useRef<boolean>(false);

  // 已挂载可用根位置（保留全部已配置挂载盘，含临时待机/离线保护中的盘，避免偶发待机误清上次保存路径；写入时后端自动唤醒）
  const activeDriveRoots = useMemo(() => {
    const list = drives
      .filter((d) => Boolean(d.mount_path))
      .map((d) => ({
        kind: d.kind,
        label: resolveDriveDisplayName(d),
        mountPath: normalizeCloudDirPath(d.mount_path),
        isLocal: isLocalOrDeviceDrive(d.kind, d.mount_path),
      }));
    if (list.length > 0) return list;
    return [
      { kind: "quark" as CloudDriveKind, label: "夸克网盘", mountPath: "/quark", isLocal: false },
      { kind: "aliyun" as CloudDriveKind, label: "阿里云盘", mountPath: "/aliyun", isLocal: false },
    ];
  }, [drives]);

  // 真实已配置挂载根目录（保留全部已挂载盘，仅当网盘真正被卸载移除不再存在于 drives 中时才安全回退）
  const mountedRootPaths = useMemo(
    () =>
      drives
        .filter((d) => Boolean(d.mount_path))
        .map((d) => normalizeCloudDirPath(d.mount_path)),
    [drives]
  );

  const commitUserTargetDir = useCallback(
    (rawDir: string, kindHint?: IngestLinkKind) => {
      const clean = normalizeCloudDirPath(rawDir);
      if (clean === "/") return;
      userTouchedTargetRef.current = true;
      setTargetDir(clean);
      rememberIngestTarget(kindHint ?? classified?.kind ?? "video_url", clean);
    },
    [classified?.kind]
  );

  const cloudDriveRoots = useMemo(
    () => activeDriveRoots.filter((d) => !d.isLocal),
    [activeDriveRoots, commitUserTargetDir]
  );
  const localDriveRoots = useMemo(
    () => activeDriveRoots.filter((d) => d.isLocal),
    [activeDriveRoots, commitUserTargetDir]
  );

  const loadPickerFolder = useCallback(
    async (
      rawDirPath: string,
      opts?: {
        syncTarget?: boolean;
        forceRefresh?: boolean;
        allowFallbackToRoot?: boolean;
      }
    ) => {
      let clean = normalizeCloudDirPath(rawDirPath);
      if (clean === "/") {
        clean = activeDriveRoots[0]?.mountPath || "/quark";
      }
      if (opts?.syncTarget) {
        commitUserTargetDir(clean);
      }
      setPickerError(null);

      const reqId = ++pickerReqSeqRef.current;
      const cached = !opts?.forceRefresh ? folderCacheRef.current.get(clean) : undefined;
      if (cached) {
        setPickerDir(clean);
        setPickerSubFolders(cached);
      } else {
        setPickerLoading(true);
      }

      try {
        const resp = await invoke<FsListResponse>("fs_list_dir", {
          path: clean,
          refresh: Boolean(opts?.forceRefresh),
        });
        if (reqId !== pickerReqSeqRef.current) return;
        const dirs = (resp.items || [])
          .filter((item) => item.is_dir)
          .sort((a, b) => a.name.localeCompare(b.name, "zh-CN"));
        folderCacheRef.current.set(clean, dirs);
        setPickerDir(clean);
        setPickerSubFolders(dirs);
      } catch (err) {
        if (reqId !== pickerReqSeqRef.current) return;
        const root = extractDriveRootPath(clean);
        if (opts?.allowFallbackToRoot && root !== clean) {
          try {
            const rootResp = await invoke<FsListResponse>("fs_list_dir", {
              path: root,
              refresh: false,
            });
            if (reqId !== pickerReqSeqRef.current) return;
            const rootDirs = (rootResp.items || [])
              .filter((item) => item.is_dir)
              .sort((a, b) => a.name.localeCompare(b.name, "zh-CN"));
            folderCacheRef.current.set(root, rootDirs);
            setPickerDir(root);
            setPickerSubFolders(rootDirs);
            return;
          } catch (rootErr) {
            if (reqId !== pickerReqSeqRef.current) return;
            setPickerDir(root);
            setPickerSubFolders([]);
            setPickerError(String(rootErr));
            return;
          }
        }
        setPickerDir(clean);
        if (!cached) {
          setPickerSubFolders([]);
        }
        setPickerError(String(err));
      } finally {
        if (reqId === pickerReqSeqRef.current) {
          setPickerLoading(false);
        }
      }
    },
    [activeDriveRoots, commitUserTargetDir]
  );

  const pickerBreadcrumbs = useMemo(() => {
    const clean = normalizeCloudDirPath(pickerDir);
    if (clean === "/") return [];
    const segs = clean.split("/").filter(Boolean);
    const crumbs: { label: string; path: string }[] = [];
    let acc = "";
    segs.forEach((seg, idx) => {
      acc += `/${seg}`;
      if (idx === 0) {
        const matched = activeDriveRoots.find((d) => d.mountPath === acc);
        crumbs.push({
          label: matched ? matched.label : acc,
          path: acc,
        });
      } else {
        crumbs.push({
          label: seg,
          path: acc,
        });
      }
    });
    return crumbs;
  }, [pickerDir, activeDriveRoots]);

  const selectedDriveRootValue = useMemo(() => {
    const normLower = normalizeCloudDirPath(pickerDir || targetDir).toLowerCase();
    const sortedRoots = [...activeDriveRoots].sort(
      (a, b) => b.mountPath.length - a.mountPath.length
    );
    const matched = sortedRoots.find((d) => {
      const rootLower = d.mountPath.toLowerCase();
      return normLower === rootLower || normLower.startsWith(`${rootLower}/`);
    });
    return matched?.mountPath ?? activeDriveRoots[0]?.mountPath ?? "/quark";
  }, [pickerDir, targetDir, activeDriveRoots]);

  const handleStepUpPicker = useCallback(() => {
    if (pickerBreadcrumbs.length <= 1) return;
    const parentCrumb = pickerBreadcrumbs[pickerBreadcrumbs.length - 2];
    if (parentCrumb) {
      void loadPickerFolder(parentCrumb.path, { syncTarget: true });
    }
  }, [pickerBreadcrumbs, loadPickerFolder]);

  const createSubFolderAtCurrentParent = useCallback(
    async (rawInputName: string): Promise<string | null> => {
      const rawName = rawInputName.trim().replace(/[\\/]/g, "／");
      if (!rawName) {
        onToast("请输入文件夹名称");
        return null;
      }
      // 优先以当前目录选择器所在目录为父目录，若目录选择器尚未打开/未加载完则回退至当前 targetDir，杜绝误建到旧盘或根目录
      const rawParent = folderPickerOpen ? pickerDir || targetDir : targetDir;
      let baseDir = normalizeCloudDirPath(rawParent);
      if (baseDir === "/") {
        baseDir = activeDriveRoots[0]?.mountPath || "/quark";
      }
      const fullNewPath = baseDir === "/" ? `/${rawName}` : `${baseDir}/${rawName}`;
      setCreatingBusy(true);
      try {
        await invoke("fs_create_dir", { fullPath: fullNewPath });
        folderCacheRef.current.delete(baseDir);
        folderCacheRef.current.set(fullNewPath, []);
        setNewFolderName("");
        setCreatingSubFolder(false);
        commitUserTargetDir(fullNewPath);
        setPickerDir(fullNewPath);
        setPickerSubFolders([]);
        setPickerError(null);
        onDirectoryMutated(baseDir);
        onToast(`已新建：${fullNewPath}`);
        return fullNewPath;
      } catch (err) {
        onToast(`新建文件夹失败：${String(err)}`);
        return null;
      } finally {
        setCreatingBusy(false);
      }
    },
    [
      folderPickerOpen,
      pickerDir,
      targetDir,
      activeDriveRoots,
      commitUserTargetDir,
      onDirectoryMutated,
      onToast,
    ]
  );

  const handleCreatePickerSubFolder = useCallback(async () => {
    await createSubFolderAtCurrentParent(newFolderName);
  }, [createSubFolderAtCurrentParent, newFolderName]);

  /**
   * 提交保存前的安全保护：
   * 若用户已在「新建文件夹」输入框填好名称但忘记先点右侧「创建」就直接点了底部「保存」，
   * 自动先创建该文件夹并把保存目录切换至新文件夹；若创建失败则中止提交，绝不偷偷保存到根目录。
   */
  const resolveFinalTargetBeforeSubmit = useCallback(async (): Promise<string | null> => {
    if (creatingSubFolder && newFolderName.trim()) {
      const created = await createSubFolderAtCurrentParent(newFolderName);
      if (!created) {
        return null;
      }
      return created;
    }
    const cleanTarget = normalizeCloudDirPath(targetDir);
    if (!cleanTarget || cleanTarget === "/") {
      onToast("请先选择保存目录");
      return null;
    }
    rememberIngestTarget(classified?.kind ?? "video_url", cleanTarget);
    return cleanTarget;
  }, [
    creatingSubFolder,
    newFolderName,
    createSubFolderAtCurrentParent,
    targetDir,
    classified?.kind,
    onToast,
  ]);

  const hasResolvedContent = Boolean(shareData || videoInfo);

  useEffect(() => {
    if (!open || !hasResolvedContent || !folderPickerOpen) return;
    const cleanTarget = normalizeCloudDirPath(targetDir);
    if (cleanTarget !== "/") {
      setPickerDir(cleanTarget);
    }
    void loadPickerFolder(targetDir, {
      syncTarget: false,
      allowFallbackToRoot: true,
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, hasResolvedContent, folderPickerOpen]);

  useEffect(() => {
    if (!open) {
      initializedForOpenRef.current = false;
      userTouchedTargetRef.current = false;
      folderCacheRef.current.clear();
      setFolderPickerOpen(false);
      setCreatingSubFolder(false);
      setNewFolderName("");
      setMoreOpen(false);
      setActiveAuthPanel("none");
      return;
    }

    // 仅在弹窗从关到开那一刻初始化一次，杜绝后台 drives 刷新覆盖用户刚选好或新建的目标目录
    if (initializedForOpenRef.current) return;
    initializedForOpenRef.current = true;

    setConflictPolicy(preferences?.default_conflict_policy ?? "rename");
    setQualityId(preferences?.default_video_quality || "1080");
    setHistory(loadIngestHistory());

    // 默认回到「上次导入的目录」（如 /gdrive166），其次才是当前浏览目录 / 默认视频目录 / 默认媒体根
    const initialTarget = pickInitialIngestTarget({
      memory: loadIngestTargetMemory(),
      mountRoots: mountedRootPaths,
      currentPath: currentPath !== "/" ? currentPath : undefined,
      preferredVideoDir: preferences?.default_video_dir,
      defaultMediaRoot,
    });
    if (initialTarget) {
      setTargetDir(initialTarget);
      setPickerDir(initialTarget);
    }

    let cancelled = false;
    const timer = window.setTimeout(() => {
      if (cancelled) return;
      invoke<MediaToolchainStatus>("video_get_toolchain_status")
        .then((res) => {
          if (!cancelled) setToolchain(res);
        })
        .catch(() => {});
      invoke<VideoAuthStatus>("video_get_auth_status")
        .then((res) => {
          if (!cancelled) setVideoAuth(res);
        })
        .catch(() => {});
      invoke<BaiduAuthStatus>("baidu_get_auth_status")
        .then((res) => {
          if (!cancelled) setBaiduAuth(res);
        })
        .catch(() => {});
    }, 180);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [
    open,
    currentPath,
    defaultMediaRoot,
    mountedRootPaths,
    preferences?.default_conflict_policy,
    preferences?.default_video_quality,
    preferences?.default_video_dir,
  ]);

  const handleResolveInput = useCallback(
    async (overrideInput?: string, overridePasscode?: string) => {
      const text = (overrideInput ?? rawInput).trim();
      if (!text) {
        onToast("请先粘贴链接");
        return;
      }

      const inferredSite = inferSiteKeyFromInput(text);
      if (inferredSite) {
        setAuthSiteHint(inferredSite);
      }

      setResolving(true);
      setErrorMsg(null);
      setVideoInfo(null);
      setThumbFailed(false);
      setShareData(null);
      setShareCrumbs([]);
      setFolderPickerOpen(false);

      try {
        const explicitCode = (overridePasscode ?? passcode).trim();
        const cls = await invoke<ClassifiedIngestInput>("ingest_classify_input", {
          rawInput: text,
          passcode: explicitCode || null,
        });
        setClassified(cls);
        if (cls.passcode && !explicitCode) {
          setPasscode(cls.passcode);
        }

        if (cls.kind === "video_url") {
          const tc = await invoke<MediaToolchainStatus>("video_get_toolchain_status");
          setToolchain(tc);

          const info = await invoke<VideoInspectResult>("video_inspect_url", {
            url: cls.clean_url,
          });
          setVideoInfo(info);
          setThumbFailed(false);
          setToolchain(info.toolchain);
          setHistory(
            upsertIngestHistory({
              url: cls.clean_url,
              title: info.title || cls.clean_url,
              kind: cls.kind,
            })
          );

          const multiItems = info.qualities.filter(isMultiMediaOption);
          if (multiItems.length > 0) {
            setSelectedMediaIds(new Set(multiItems.map((item) => item.id)));
            setFailedMediaThumbs(new Set());
            setQualityId("all_images");
          } else if (info.qualities.length > 0) {
            setSelectedMediaIds(new Set());
            const desiredQual = preferences?.default_video_quality || "1080";
            const matchedPref = info.qualities.find((q) => q.id === desiredQual);
            const has1080 = info.qualities.find((q) => q.id === "1080");
            setQualityId(
              matchedPref
                ? matchedPref.id
                : has1080
                  ? "1080"
                  : info.qualities[0].id
            );
          }

        } else {
          const res = await invoke<ShareResolveResponse>("share_resolve_dir", {
            rawInput: text,
            passcode: (explicitCode || cls.passcode) || null,
            parentId: null,
            sessionToken: null,
          });
          setShareData(res);
          setShareCrumbs([{ id: res.current_parent_id, label: res.title || "分享内容" }]);
          // 仅当根目录恰为 1 个普通文件时默认预选；含文件夹或多文件时不盲目全选整个大文件夹，方便直接点入挑选指定小文件
          const initialMap = new Map<string, ShareFileNode>();
          if (res.items.length === 1 && !res.items[0].is_dir) {
            initialMap.set(res.items[0].id, res.items[0]);
          }
          setSelectedNodesMap(initialMap);
          setHistory(
            upsertIngestHistory({
              url: cls.clean_url || text,
              title: res.title || getKindShortLabel(cls.kind),
              kind: cls.kind,
            })
          );

          const memory = loadIngestTargetMemory();
          const hasMemory = Boolean(memory.last || memory.byKind[cls.kind]);
          if (!userTouchedTargetRef.current && (hasMemory || currentPath === "/")) {
            const nativeKind =
              cls.kind === "quark_share"
                ? "quark"
                : cls.kind === "aliyun_share"
                  ? "aliyun"
                  : cls.kind === "gdrive_share"
                    ? "gdrive"
                    : null;
            const nativeDrive = nativeKind
              ? drives.find((d) => d.kind === nativeKind && (!d.disabled || d.kind === "gdrive"))
              : undefined;
            const shareTarget = pickResolvedIngestTarget({
              kind: cls.kind,
              memory,
              mountRoots: mountedRootPaths,
              nativeRootForShare: nativeDrive
                ? normalizeCloudDirPath(nativeDrive.mount_path)
                : undefined,
            });
            if (shareTarget) {
              setTargetDir(shareTarget);
              setPickerDir(shareTarget);
            }
          }
        }
      } catch (err) {
        const msg = String(err);
        setErrorMsg(msg);
        if (msg.includes("百度") || text.toLowerCase().includes("pan.baidu.com")) {
          setMoreOpen(true);
          setActiveAuthPanel("baidu");
        } else if (
          !msg.startsWith("本机 YouTube 解析引擎") &&
          (msg.includes("登录") ||
            msg.includes("账号") ||
            msg.includes("Cookie") ||
            msg.includes("cookies") ||
            msg.includes("Sign in") ||
            msg.includes("YouTube") ||
            msg.includes("抖音"))
        ) {
          setMoreOpen(true);
          setActiveAuthPanel("video");
        }
      } finally {
        setResolving(false);
      }
    },
    [
      rawInput,
      passcode,
      currentPath,
      drives,
      mountedRootPaths,
      onToast,
      preferences?.default_video_quality,
    ]
  );

  const handlePasteAndResolve = async () => {
    const res = await readTextSafe();
    if (!res.ok) {
      onToast("无法读取剪贴板，请手动粘贴");
      return;
    }
    if (res.text.trim()) {
      setRawInput(res.text);
      await handleResolveInput(res.text);
    } else {
      onToast("剪贴板为空");
    }
  };

  const handleEnterShareFolder = async (folder: ShareFileNode) => {
    if (!shareData || !folder.is_dir) return;
    setResolving(true);
    setErrorMsg(null);
    const nextParentId =
      shareData.kind === "baidu_share" && folder.extra_token
        ? folder.extra_token
        : folder.id;
    try {
      const res = await invoke<ShareResolveResponse>("share_resolve_dir", {
        rawInput,
        passcode: passcode.trim() || null,
        parentId: nextParentId,
        sessionToken: shareData.session_token || null,
      });
      setShareData(res);
      setShareCrumbs((prev) => [...prev, { id: nextParentId, label: folder.name }]);
      // 进入大文件夹后自动取消该父文件夹本身的整包勾选，避免用户挑单个小文件时误存整个大文件夹
      setSelectedNodesMap((prev) => {
        if (!prev.has(folder.id)) return prev;
        const next = new Map(prev);
        next.delete(folder.id);
        return next;
      });
    } catch (err) {
      onToast(String(err));
    } finally {
      setResolving(false);
    }
  };

  const handleNavigateShareCrumb = async (idx: number) => {
    if (!shareData || idx < 0 || idx >= shareCrumbs.length - 1) return;
    const targetCrumb = shareCrumbs[idx];
    setResolving(true);
    setErrorMsg(null);
    try {
      const res = await invoke<ShareResolveResponse>("share_resolve_dir", {
        rawInput,
        passcode: passcode.trim() || null,
        parentId: idx === 0 ? null : targetCrumb.id,
        sessionToken: shareData.session_token || null,
      });
      setShareData(res);
      setShareCrumbs((prev) => prev.slice(0, idx + 1));
    } catch (err) {
      onToast(String(err));
    } finally {
      setResolving(false);
    }
  };

  const toggleSelectNode = (node: ShareFileNode) => {
    setSelectedNodesMap((prev) => {
      const next = new Map(prev);
      if (next.has(node.id)) {
        next.delete(node.id);
      } else {
        next.set(node.id, node);
      }
      return next;
    });
  };

  const allCurrentDirSelected = Boolean(
    shareData &&
      shareData.items.length > 0 &&
      shareData.items.every((item) => selectedNodesMap.has(item.id))
  );

  const toggleSelectAll = () => {
    if (!shareData) return;
    setSelectedNodesMap((prev) => {
      const next = new Map(prev);
      if (allCurrentDirSelected) {
        for (const item of shareData.items) {
          next.delete(item.id);
        }
      } else {
        for (const item of shareData.items) {
          next.set(item.id, item);
        }
      }
      return next;
    });
  };

  const handleSubmitShareSave = async () => {
    if (!shareData) return;
    const chosen = Array.from(selectedNodesMap.values());
    if (chosen.length === 0) {
      onToast("请至少勾选一个要保存的文件或文件夹");
      return;
    }
    const cleanTarget = await resolveFinalTargetBeforeSubmit();
    if (!cleanTarget) return;

    setSubmittingSave(true);
    try {
      const res = await invoke<ShareSaveSubmitResult>("share_save_items", {
        kind: shareData.kind,
        shareId: shareData.share_id,
        passcode: passcode.trim(),
        sessionToken: shareData.session_token,
        selectedNodes: chosen,
        targetDir: cleanTarget,
        conflictPolicy,
      });

      setHistory(
        upsertIngestHistory({
          url: classified?.clean_url || rawInput.trim(),
          title: shareData.title || getKindShortLabel(shareData.kind),
          kind: shareData.kind,
          targetDir: cleanTarget,
        })
      );
      rememberIngestTarget(shareData.kind, cleanTarget);

      onToast(res.message);
      const savedLeaves = chosen
        .filter((node) => !node.is_dir)
        .map((node) => ({
          full_path: cleanTarget === "/" ? `/${node.name}` : `${cleanTarget}/${node.name}`,
          name: node.name,
          size: node.size,
        }));
      if (savedLeaves.length > 0) {
        recordSavedFiles(savedLeaves, "saved");
      }
      if (res.mode === "native_instant") {
        onDirectoryMutated(cleanTarget);
        onClose();
      } else {
        onOpenTransferBasket();
        onClose();
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setSubmittingSave(false);
    }
  };

  const handleInstallToolchain = async () => {
    setInstallingTools(true);
    setErrorMsg(null);
    try {
      const status = await invoke<MediaToolchainStatus>("video_install_toolchain", {
        installFfmpeg: true,
      });
      setToolchain(status);
      onToast("下载组件已安装");
      if (rawInput.trim()) {
        await handleResolveInput(rawInput);
      }
    } catch (err) {
      setErrorMsg(String(err));
      onToast(String(err));
    } finally {
      setInstallingTools(false);
    }
  };

  const handleManualImportBinary = async (toolName: "yt-dlp" | "ffmpeg", localPath: string) => {
    if (!localPath.trim()) {
      onToast(`请输入 ${toolName}.exe 路径`);
      return;
    }
    try {
      const status = await invoke<MediaToolchainStatus>("video_import_local_binary", {
        toolName,
        sourceFilePath: localPath.trim(),
      });
      setToolchain(status);
      onToast(`已导入 ${toolName}.exe`);
    } catch (err) {
      onToast(String(err));
    }
  };

  const mediaItems = useMemo(
    () => (videoInfo?.qualities ?? []).filter(isMultiMediaOption),
    [videoInfo]
  );
  const photoMediaItems = useMemo(
    () => mediaItems.filter(isImageMediaOption),
    [mediaItems]
  );
  const videoMediaItems = useMemo(
    () => mediaItems.filter((item) => !isImageMediaOption(item)),
    [mediaItems]
  );
  const isGallery = mediaItems.length > 0;
  const hasMixedMedia = photoMediaItems.length > 0 && videoMediaItems.length > 0;
  const selectedMediaItems = useMemo(
    () => mediaItems.filter((item) => selectedMediaIds.has(item.id)),
    [mediaItems, selectedMediaIds]
  );
  const allMediaSelected =
    mediaItems.length > 0 && selectedMediaItems.length === mediaItems.length;
  const selectedPhotoCount = useMemo(
    () => selectedMediaItems.filter(isImageMediaOption).length,
    [selectedMediaItems]
  );
  const selectedVideoCount = selectedMediaItems.length - selectedPhotoCount;

  const toggleSelectMediaItem = (id: string) => {
    setSelectedMediaIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  };

  const toggleSelectAllMedia = () => {
    if (allMediaSelected) {
      setSelectedMediaIds(new Set());
    } else {
      setSelectedMediaIds(new Set(mediaItems.map((item) => item.id)));
    }
  };

  const selectOnlyPhotos = () => {
    setSelectedMediaIds(new Set(photoMediaItems.map((item) => item.id)));
  };

  const selectOnlyVideos = () => {
    setSelectedMediaIds(new Set(videoMediaItems.map((item) => item.id)));
  };

  const canSaveSubtitles = !isGallery && videoSpec === "hd_video_mp4" && videoInfo?.is_direct_media === false;

  const handleSubmitVideoIngest = async () => {
    if (!videoInfo && !classified) return;
    if (isGallery && selectedMediaItems.length === 0) {
      onToast("请至少勾选一个要保存的照片或视频");
      return;
    }
    const url = videoInfo?.url ?? classified?.clean_url ?? rawInput.trim();
    const cleanTarget = await resolveFinalTargetBeforeSubmit();
    if (!cleanTarget) return;

    let enqueued = 0;
    let enqueuedPhotos = 0;
    let enqueuedVideos = 0;
    setSubmittingVideo(true);
    try {
      if (isGallery) {
        for (const item of selectedMediaItems) {
          if (!isImageMediaOption(item) && (item.thumbnail || videoInfo?.thumbnail)) {
            registerPendingVideoCover(
              videoInfo?.safe_base_name || videoInfo?.title || "",
              item.thumbnail || videoInfo?.thumbnail || ""
            );
            break;
          }
        }
      } else if (videoInfo?.thumbnail) {
        registerPendingVideoCover(
          videoInfo.safe_base_name || videoInfo.title,
          videoInfo.thumbnail
        );
      }
      const jobs: { id: string; spec: VideoIngestSpec; isPhoto: boolean }[] = isGallery
        ? selectedMediaItems.map((item) => {
            const isPhoto = isImageMediaOption(item);
            return {
              id: item.id,
              spec: isPhoto ? "image" : "hd_video_mp4",
              isPhoto,
            };
          })
        : [{ id: qualityId, spec: videoSpec, isPhoto: false }];

      for (const job of jobs) {
        await invoke<VideoIngestSubmitResult>("video_submit_ingest", {
          input: {
            url,
            title_hint: videoInfo?.title ?? null,
            target_dir: cleanTarget,
            spec: job.spec,
            quality_id: job.id,
            conflict_policy: conflictPolicy,
            save_subtitles: canSaveSubtitles && saveSubtitles,
          },
        });
        enqueued += 1;
        if (job.isPhoto) enqueuedPhotos += 1;
        else enqueuedVideos += 1;
      }
      setHistory(
        upsertIngestHistory({
          url,
          title: videoInfo?.title || url,
          kind: "video_url",
          targetDir: cleanTarget,
        })
      );
      rememberIngestTarget("video_url", cleanTarget);
      if (isGallery) {
        if (enqueuedPhotos > 0 && enqueuedVideos > 0) {
          onToast(`已将 ${enqueuedPhotos} 张照片和 ${enqueuedVideos} 个视频加入保存队列`);
        } else if (enqueuedPhotos > 0) {
          onToast(`已将 ${enqueuedPhotos} 张图片加入保存队列`);
        } else {
          onToast(`已将 ${enqueuedVideos} 个视频加入保存队列`);
        }
      } else {
        onToast("已加入保存队列");
      }
      onOpenTransferBasket();
      onClose();
    } catch (err) {
      if (isGallery && enqueued > 0) {
        const remainingIds = selectedMediaItems.slice(enqueued).map((item) => item.id);
        setSelectedMediaIds(new Set(remainingIds));
        onToast(`前 ${enqueued} 项已入队，第 ${enqueued + 1} 项提交失败，剩余项保留勾选。\n${String(err)}`);
      } else {
        onToast(String(err));
      }
    } finally {
      setSubmittingVideo(false);
    }
  };

  const specIdx = Math.max(
    0,
    SPEC_TABS.findIndex((s) => s.key === videoSpec)
  );
  const showDesktopToolchainGuide =
    classified?.kind === "video_url" &&
    toolchain?.platform === "windows" &&
    !toolchain.ytdlp_ready &&
    !videoInfo;

  const selectedQualityLabel = useMemo(() => {
    if (!videoInfo) return "";
    const found = videoInfo.qualities.find((q) => q.id === qualityId);
    return found ? formatQualityShortLabel(found) : "";
  }, [videoInfo, qualityId]);

  const selectedShareCount = selectedNodesMap.size;
  const selectedShareBytes = useMemo(() => {
    let total = 0;
    for (const node of selectedNodesMap.values()) {
      if (!node.is_dir && node.size > 0) total += node.size;
    }
    return total;
  }, [selectedNodesMap]);

  const footerSummary = useMemo(() => {
    if (shareData) {
      if (selectedShareCount === 0) return "点击文件夹可展开挑选指定文件";
      return selectedShareBytes > 0
        ? `已选 ${selectedShareCount} 项 · ${formatBytes(selectedShareBytes)}`
        : `已选 ${selectedShareCount} 项`;
    }
    if (videoInfo) {
      if (isGallery) {
        if (selectedMediaItems.length === 0) return "请至少选择 1 项要保存的内容";
        if (hasMixedMedia) {
          if (selectedPhotoCount > 0 && selectedVideoCount > 0) {
            return `已选 ${selectedMediaItems.length} 项（${selectedPhotoCount} 照片 · ${selectedVideoCount} 视频）`;
          }
          return selectedPhotoCount > 0
            ? `已选 ${selectedPhotoCount} 张照片`
            : `已选 ${selectedVideoCount} 个视频`;
        }
        if (photoMediaItems.length > 0) {
          return allMediaSelected
            ? `全部图片 · ${photoMediaItems.length} 张`
            : `已选 ${selectedPhotoCount} / ${photoMediaItems.length} 张图片`;
        }
        return `已选 ${selectedVideoCount} 个视频`;
      }
      if (videoSpec === "hd_video_mp4") {
        return selectedQualityLabel ? `MP4 · ${selectedQualityLabel}` : "MP4 视频";
      }
      return videoSpec === "audio_m4a" ? "M4A 音频" : "MP3 音频";
    }
    return "";
  }, [
    shareData,
    selectedShareCount,
    selectedShareBytes,
    videoInfo,
    videoSpec,
    selectedQualityLabel,
    isGallery,
    hasMixedMedia,
    allMediaSelected,
    selectedMediaItems.length,
    selectedPhotoCount,
    selectedVideoCount,
    photoMediaItems.length,
  ]);

  return (
    <div
      role="dialog"
      aria-label="链接解析"
      className="cg-safe-modal-frame pointer-events-none fixed inset-0 z-50 flex items-end justify-center sm:items-center"
    >
      <motion.div
        initial={{ opacity: 0 }}
        animate={{ opacity: 1, pointerEvents: "auto" }}
        exit={{ opacity: 0, pointerEvents: "none" }}
        transition={{ duration: 0.18 }}
        onClick={onClose}
        className="cg-overlay fixed inset-0"
      />

      <DesktopWindowControls floating />

      <motion.div
        initial={{ opacity: 0, scale: 0.94, y: 38 }}
        animate={{ opacity: 1, scale: 1, y: 0, pointerEvents: "auto" }}
        exit={{ opacity: 0, scale: 0.95, y: 24, pointerEvents: "none" }}
        transition={SPRING_SHEET_ELASTIC}
        className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex max-h-[94%] w-full max-w-[640px] flex-col overflow-hidden rounded-t-[28px] sm:max-h-[90vh] sm:rounded-[26px]"
      >
        <div
          aria-hidden="true"
          className="liquid-refract-rim absolute inset-x-10 top-0 z-20 h-[1px]"
        />

        {/* 简洁标题栏 */}
        <div
          onMouseDown={startDesktopWindowDragIfBlank}
          onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
          className="cg-divider cg-panel-header shrink-0 border-b px-5 pt-3.5 pb-3.5 sm:px-6 sm:pt-4"
        >
          <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-400/30 sm:hidden" />
          <div className="flex items-center justify-between gap-3">
            <div className="flex items-center gap-3">
              <div className="cg-icon-lens flex h-9 w-9 shrink-0 items-center justify-center rounded-2xl">
                <Link2 className="cg-text h-4 w-4" />
              </div>
              <div>
                <h2 className="cg-text text-[15px] font-bold tracking-tight">
                  链接解析
                </h2>
                <p className="cg-text-muted text-[11px]">
                  支持图片、视频和网盘分享链接
                </p>
              </div>
            </div>
            <button
              type="button"
              onClick={onClose}
              className="cg-btn-secondary flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
              title="关闭"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* 主体滚动区 */}
        <div
          className={`cg-panel-body flex-1 space-y-3.5 overflow-y-auto p-4 text-xs sm:p-5 ${
            hasResolvedContent ? "" : "pb-[calc(1rem+var(--cg-safe-bottom,0px))] sm:pb-5"
          }`}
        >
          {/* 1. 输入框 */}
          <section className="cg-card space-y-2.5 rounded-2xl p-3.5">
            <textarea
              rows={2}
              value={rawInput}
              onChange={(e) => setRawInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void handleResolveInput();
                }
              }}
              placeholder="粘贴图片、视频或网盘分享链接..."
              className="cg-well w-full resize-none rounded-2xl px-3.5 py-2.5 text-xs leading-relaxed"
            />

            {/* 提取码 · 链接类型 · 粘贴 · 解析 收纳为同一行，窄屏也不换行 */}
            <div data-testid="ingest-input-actions-row" className="flex items-center gap-1.5">
              <input
                value={passcode}
                onChange={(e) => setPasscode(e.target.value)}
                placeholder="提取码（选填）"
                className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 text-xs"
              />
              {classified && (
                <span className="cg-ink-tint-strong cg-text shrink-0 rounded-full px-2 py-1 text-[10.5px] font-medium whitespace-nowrap">
                  {hasMixedMedia
                    ? "多模态链接"
                    : isGallery && photoMediaItems.length > 0
                      ? "图片链接"
                      : getKindShortLabel(classified.kind)}
                </span>
              )}
              <button
                type="button"
                onClick={handlePasteAndResolve}
                className="cg-btn-secondary inline-flex shrink-0 items-center gap-1 rounded-xl px-2.5 py-1.5 text-xs font-medium whitespace-nowrap"
              >
                <ClipboardPaste className="h-3.5 w-3.5" />
                <span>粘贴</span>
              </button>
              <button
                type="button"
                disabled={resolving || !rawInput.trim()}
                onClick={() => handleResolveInput()}
                className="cg-btn-primary inline-flex shrink-0 items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold whitespace-nowrap disabled:opacity-45"
              >
                {resolving && (
                  <DirectoryReadLoader variant="ring" size={13} color="#FFFFFF" />
                )}
                <span>{resolving ? "解析中" : "解析"}</span>
              </button>
            </div>
          </section>

          {/* 错误提示 */}
          {errorMsg && (
            <div className="cg-card flex items-start gap-2.5 rounded-2xl p-3.5">
              <AlertCircle className="cg-text mt-0.5 h-4 w-4 shrink-0" />
              <div className="min-w-0 flex-1 space-y-0.5">
                <div className="cg-text font-semibold">解析失败</div>
                <p className="cg-text-muted leading-relaxed break-words">{errorMsg}</p>
              </div>
            </div>
          )}

          {/* Windows 缺失下载组件引导（按需出现） */}
          {showDesktopToolchainGuide && (
            <section className="cg-card space-y-2.5 rounded-2xl p-3.5">
              <div className="flex items-start gap-2.5">
                <div className="cg-icon-lens flex h-8 w-8 shrink-0 items-center justify-center rounded-xl">
                  <Wrench className="cg-text h-4 w-4" />
                </div>
                <div className="min-w-0 flex-1">
                  <div className="cg-text text-xs font-semibold">需要安装视频下载组件</div>
                  <p className="cg-text-muted mt-0.5 text-[11px]">
                    缺少 yt-dlp 或 FFmpeg，点击下方一键安装即可。
                  </p>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={installingTools}
                  onClick={handleInstallToolchain}
                  className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                >
                  {installingTools ? (
                    <DirectoryReadLoader variant="ring" size={13} color="#FFFFFF" />
                  ) : (
                    <Download className="h-3.5 w-3.5" />
                  )}
                  <span>{installingTools ? "安装中..." : "一键安装"}</span>
                </button>

                <button
                  type="button"
                  onClick={() => setManualToolSectionOpen((v) => !v)}
                  className="cg-btn-secondary rounded-xl px-3 py-1.5 text-[11px] font-medium"
                >
                  手动导入
                </button>
              </div>

              {manualToolSectionOpen && (
                <div className="cg-well space-y-2 rounded-xl p-2.5">
                  <div className="flex gap-2">
                    <input
                      value={manualYtdlpPath}
                      onChange={(e) => setManualYtdlpPath(e.target.value)}
                      placeholder="yt-dlp.exe 路径"
                      className="cg-card min-w-0 flex-1 rounded-lg px-2.5 py-1.5 text-[11px]"
                    />
                    <button
                      type="button"
                      onClick={() => handleManualImportBinary("yt-dlp", manualYtdlpPath)}
                      className="cg-btn-secondary shrink-0 rounded-lg px-3 py-1.5 text-[11px] font-medium"
                    >
                      导入
                    </button>
                  </div>
                  <div className="flex gap-2">
                    <input
                      value={manualFfmpegPath}
                      onChange={(e) => setManualFfmpegPath(e.target.value)}
                      placeholder="ffmpeg.exe 路径"
                      className="cg-card min-w-0 flex-1 rounded-lg px-2.5 py-1.5 text-[11px]"
                    />
                    <button
                      type="button"
                      onClick={() => handleManualImportBinary("ffmpeg", manualFfmpegPath)}
                      className="cg-btn-secondary shrink-0 rounded-lg px-3 py-1.5 text-[11px] font-medium"
                    >
                      导入
                    </button>
                  </div>
                </div>
              )}
            </section>
          )}

          {/* 2A. 网盘分享文件选择 */}
          {shareData && (
            <section className="cg-card space-y-2.5 rounded-2xl p-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-1 overflow-x-auto whitespace-nowrap">
                  {shareCrumbs.length > 1 && (
                    <button
                      type="button"
                      onClick={() => handleNavigateShareCrumb(shareCrumbs.length - 2)}
                      className="cg-btn-secondary mr-1 flex h-6 w-6 shrink-0 items-center justify-center rounded-full"
                      title="返回上级"
                    >
                      <ArrowLeft className="h-3 w-3" />
                    </button>
                  )}
                  {shareCrumbs.map((crumb, idx) => {
                    const isLast = idx === shareCrumbs.length - 1;
                    return (
                      <div key={`${crumb.id}-${idx}`} className="flex items-center gap-1">
                        {idx > 0 && (
                          <ChevronRight className="cg-text-subtle h-3 w-3 shrink-0" />
                        )}
                        <button
                          type="button"
                          disabled={isLast}
                          onClick={() => handleNavigateShareCrumb(idx)}
                          className={`cg-tap max-w-[160px] truncate rounded px-1 py-0.5 ${
                            isLast ? "cg-text font-semibold" : "cg-text-muted"
                          }`}
                        >
                          {crumb.label}
                        </button>
                      </div>
                    );
                  })}
                </div>

                <button
                  type="button"
                  onClick={toggleSelectAll}
                  className="cg-btn-secondary inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium"
                >
                  {allCurrentDirSelected ? (
                    <CheckSquare className="h-3.5 w-3.5" />
                  ) : (
                    <Square className="h-3.5 w-3.5" />
                  )}
                  <span>
                    {allCurrentDirSelected
                      ? "取消全选"
                      : `全选当前页 (${shareData.items.length})`}
                  </span>
                </button>
              </div>

              {selectedShareCount > 0 && (
                <div
                  data-testid="share-selection-summary"
                  className="cg-icon-tray flex items-center justify-between gap-2 rounded-xl px-3 py-1.5 text-[11px]"
                >
                  <span className="cg-accent-text font-semibold">
                    已跨目录挑选 {selectedShareCount} 项
                    {selectedShareBytes > 0 ? `（共 ${formatBytes(selectedShareBytes)}）` : ""}
                  </span>
                  <button
                    type="button"
                    onClick={() => setSelectedNodesMap(new Map())}
                    className="cg-text-muted hover:cg-text font-medium"
                  >
                    清空已选
                  </button>
                </div>
              )}

              <div className="cg-well max-h-56 divide-y divide-[var(--cg-border-subtle)] overflow-y-auto rounded-xl">
                {shareData.items.length === 0 ? (
                  <div className="cg-text-muted py-8 text-center">文件夹为空</div>
                ) : (
                  shareData.items.map((node) => {
                    const checked = selectedNodesMap.has(node.id);
                    return (
                      <div
                        key={node.id}
                        data-testid={`share-node-${node.id}`}
                        className="flex items-center justify-between gap-2 px-3 py-2 hover:bg-[var(--cg-hover-fill)]"
                      >
                        <button
                          type="button"
                          aria-label={checked ? `取消勾选 ${node.name}` : `勾选 ${node.name}`}
                          data-testid={`share-check-${node.id}`}
                          onClick={() => toggleSelectNode(node)}
                          className="cg-tap flex h-6 w-6 shrink-0 items-center justify-center rounded-md"
                        >
                          <span
                            className={`flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                              checked
                                ? "border-[var(--cg-accent)] bg-[var(--cg-accent)] text-[var(--cg-on-accent)]"
                                : "cg-divider cg-well"
                            }`}
                          >
                            {checked && <Check className="h-3 w-3 stroke-[2.8]" />}
                          </span>
                        </button>

                        <button
                          type="button"
                          data-testid={node.is_dir ? `share-enter-${node.id}` : `share-row-${node.id}`}
                          onClick={() =>
                            node.is_dir ? void handleEnterShareFolder(node) : toggleSelectNode(node)
                          }
                          title={node.is_dir ? "点击进入文件夹选择内部文件" : node.name}
                          className="cg-tap flex min-w-0 flex-1 items-center gap-2 text-left"
                        >
                          {node.is_dir ? (
                            <Folder className="cg-accent-text h-4 w-4 shrink-0" />
                          ) : (
                            <FileText className="cg-text-muted h-4 w-4 shrink-0" />
                          )}
                          <span className="cg-text truncate font-medium">{node.name}</span>
                        </button>

                        <div className="flex shrink-0 items-center gap-2">
                          {!node.is_dir && node.size > 0 && (
                            <span className="cg-text-muted font-mono text-[11px]">
                              {formatBytes(node.size)}
                            </span>
                          )}
                          {node.is_dir && (
                            <button
                              type="button"
                              onClick={() => void handleEnterShareFolder(node)}
                              className="cg-btn-secondary inline-flex items-center gap-0.5 rounded-full px-2 py-0.5 text-[10px] font-medium"
                            >
                              <span>进入</span>
                              <ChevronRight className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })
                )}
              </div>
            </section>
          )}

          {/* 2B. 视频保存格式与清晰度 */}
          {videoInfo && (
            <section className="cg-card space-y-3 rounded-2xl p-3.5">
              <div className="flex items-start gap-3">
                {videoInfo.thumbnail && !thumbFailed ? (
                  <img
                    src={videoInfo.thumbnail}
                    alt=""
                    referrerPolicy="no-referrer"
                    onError={() => setThumbFailed(true)}
                    className="cg-divider h-14 w-24 shrink-0 rounded-xl border object-cover"
                  />
                ) : (
                  <div className="cg-icon-lens flex h-14 w-24 shrink-0 items-center justify-center rounded-xl">
                    <Film className="cg-text h-5 w-5" />
                  </div>
                )}
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="cg-text line-clamp-2 text-[13px] font-semibold leading-snug">
                    {videoInfo.title}
                  </div>
                  <div className="cg-text-muted flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px]">
                    <span>{videoInfo.extractor}</span>
                    {videoInfo.uploader && <span>· {videoInfo.uploader}</span>}
                    {videoInfo.duration_secs ? (
                      <span>· {formatDuration(videoInfo.duration_secs)}</span>
                    ) : null}
                  </div>
                </div>
              </div>

              {isGallery ? (
                <div className="space-y-2" data-testid="ingest-gallery">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="cg-text-muted text-[11px] font-medium">
                      {hasMixedMedia
                        ? `多模态内容 · 共 ${mediaItems.length} 项（${photoMediaItems.length} 照片 · ${videoMediaItems.length} 视频）`
                        : photoMediaItems.length > 0
                          ? `保存图片 · 共 ${photoMediaItems.length} 张`
                          : `视频合集 · 共 ${videoMediaItems.length} 个`}
                    </div>
                    <div className="flex flex-wrap items-center gap-1">
                      {hasMixedMedia && (
                        <>
                          <button
                            type="button"
                            disabled={submittingVideo}
                            data-testid="ingest-select-only-photos"
                            onClick={selectOnlyPhotos}
                            className={`cg-btn-secondary rounded-full px-2 py-0.5 text-[10.5px] font-medium ${
                              selectedPhotoCount === photoMediaItems.length && selectedVideoCount === 0
                                ? "cg-accent-text"
                                : ""
                            }`}
                          >
                            仅照片
                          </button>
                          <button
                            type="button"
                            disabled={submittingVideo}
                            data-testid="ingest-select-only-videos"
                            onClick={selectOnlyVideos}
                            className={`cg-btn-secondary rounded-full px-2 py-0.5 text-[10.5px] font-medium ${
                              selectedVideoCount === videoMediaItems.length && selectedPhotoCount === 0
                                ? "cg-accent-text"
                                : ""
                            }`}
                          >
                            仅视频
                          </button>
                        </>
                      )}
                      <button
                        type="button"
                        disabled={submittingVideo}
                        data-testid="ingest-select-all-media"
                        onClick={toggleSelectAllMedia}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10.5px] font-medium"
                      >
                        {allMediaSelected ? (
                          <CheckSquare className="h-3 w-3" />
                        ) : (
                          <Square className="h-3 w-3" />
                        )}
                        <span>{allMediaSelected ? "取消全选" : "全选"}</span>
                      </button>
                    </div>
                  </div>

                  <div
                    data-testid="ingest-media-list"
                    className="cg-well max-h-56 divide-y divide-[var(--cg-border-subtle)] overflow-y-auto rounded-xl"
                  >
                    {mediaItems.map((item) => {
                      const checked = selectedMediaIds.has(item.id);
                      const isPhoto = isImageMediaOption(item);
                      const showThumb = Boolean(item.thumbnail) && !failedMediaThumbs.has(item.id);
                      const durText = !isPhoto && item.duration_secs ? formatDuration(item.duration_secs) : "";
                      const sizeText = item.estimated_bytes ? formatBytes(item.estimated_bytes) : "";
                      return (
                        <button
                          key={item.id}
                          type="button"
                          role="checkbox"
                          aria-checked={checked}
                          disabled={submittingVideo}
                          data-testid={`ingest-media-item-${item.id}`}
                          data-media-kind={isPhoto ? "image" : "video"}
                          onClick={() => toggleSelectMediaItem(item.id)}
                          className={`cg-tap flex w-full items-center justify-between gap-2.5 px-3 py-2 text-left hover:bg-[var(--cg-hover-fill)] ${
                            checked ? "bg-[var(--cg-hover-fill)]" : ""
                          }`}
                        >
                          <span className="flex min-w-0 flex-1 items-center gap-2.5">
                            <span
                              className={`flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                                checked
                                  ? "border-[var(--cg-accent)] bg-[var(--cg-accent)] text-[var(--cg-on-accent)]"
                                  : "cg-divider cg-card"
                              }`}
                            >
                              {checked && <Check className="h-3 w-3 stroke-[2.8]" />}
                            </span>
                            {showThumb ? (
                              <img
                                src={item.thumbnail ?? ""}
                                alt=""
                                referrerPolicy="no-referrer"
                                onError={() =>
                                  setFailedMediaThumbs((prev) => new Set(prev).add(item.id))
                                }
                                className="cg-divider h-9 w-9 shrink-0 rounded-lg border object-cover"
                              />
                            ) : (
                              <span className="cg-icon-lens flex h-9 w-9 shrink-0 items-center justify-center rounded-lg">
                                {isPhoto ? (
                                  <ImageIcon className="cg-text h-4 w-4" />
                                ) : (
                                  <Film className="cg-accent-text h-4 w-4" />
                                )}
                              </span>
                            )}
                            <span className="min-w-0 flex-1">
                              <span className="cg-text block truncate text-xs font-medium">
                                {item.label}
                              </span>
                              {(durText || sizeText) && (
                                <span className="cg-text-muted block truncate text-[10.5px]">
                                  {[durText, sizeText].filter(Boolean).join(" · ")}
                                </span>
                              )}
                            </span>
                          </span>
                          <span
                            className={`shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium ${
                              isPhoto
                                ? "cg-card cg-text-muted"
                                : "cg-ink-tint-strong cg-accent-text"
                            }`}
                          >
                            {isPhoto ? "照片" : "视频"}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              ) : (
                <>
              <div className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="cg-text-muted text-[11px] font-medium">保存格式</span>
                  {canSaveSubtitles && (
                    <label className="cg-text-muted inline-flex min-h-7 cursor-pointer items-center gap-1.5 text-[11px]"
                      title="来源提供可下载字幕时，保存到目标目录的「字幕」文件夹">
                      <input
                        type="checkbox"
                        checked={saveSubtitles}
                        onChange={(event) => setSaveSubtitles(event.target.checked)}
                        data-testid="ingest-save-subtitles"
                        className="size-3.5 accent-[var(--cg-ink)]"
                      />
                      同时保存字幕
                    </label>
                  )}
                </div>
                <div className="liquid-pill-track relative grid grid-cols-3 rounded-xl p-1">
                  <div
                    style={{
                      width: "calc((100% - 8px) / 3)",
                      transform: `translate3d(${specIdx * 100}%, 0, 0)`,
                      transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
                    }}
                    className="liquid-glass pointer-events-none absolute top-1 bottom-1 left-1 rounded-lg"
                  />
                  {SPEC_TABS.map((item) => {
                    const active = videoSpec === item.key;
                    return (
                      <button
                        key={item.key}
                        type="button"
                        onClick={() => setVideoSpec(item.key)}
                        className={`cg-tap relative z-10 flex items-center justify-center gap-1 rounded-lg py-1.5 text-xs ${
                          active ? "cg-text font-semibold" : "cg-text-muted"
                        }`}
                      >
                        {item.key === "hd_video_mp4" ? (
                          <Film className="h-3.5 w-3.5" />
                        ) : (
                          <FileAudio className="h-3.5 w-3.5" />
                        )}
                        <span>{item.label}</span>
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* 清晰度：收纳为单行下拉菜单，不再平铺多行按钮 */}
              {videoSpec === "hd_video_mp4" && videoInfo.qualities.length > 1 && (
                <div className="flex items-center gap-2.5">
                  <div className="cg-text-muted shrink-0 text-[11px] font-medium">清晰度</div>
                  <CgSelect
                    aria-label="清晰度"
                    data-testid="ingest-quality-select"
                    value={qualityId}
                    onChange={(e) => setQualityId(e.target.value)}
                    wrapperClassName="min-w-0 flex-1"
                    className="py-1.5 text-xs"
                  >
                    {videoInfo.qualities.map((q) => (
                      <option key={q.id} value={q.id}>
                        {formatQualityOptionLabel(q)}
                      </option>
                    ))}
                  </CgSelect>
                </div>
              )}
                </>
              )}
            </section>
          )}

          {/* 3. 保存位置（默认极简单行，点击「选择目录」按需展开，不把所有盘平铺） */}
          {hasResolvedContent && (
            <section
              data-testid="ingest-save-dir-section"
              className="cg-card space-y-2.5 rounded-2xl p-3.5"
            >
              <div className="flex items-center gap-2">
                <span className="cg-text flex shrink-0 items-center gap-1.5 font-semibold">
                  <FolderOpen className="h-3.5 w-3.5" />
                  <span>保存位置</span>
                </span>
                <input
                  data-testid="ingest-target-dir-input"
                  value={targetDir}
                  onChange={(e) => {
                    const nextVal = e.target.value;
                    userTouchedTargetRef.current = true;
                    setTargetDir(nextVal);
                    const clean = normalizeCloudDirPath(nextVal);
                    if (nextVal.trim().startsWith("/") && clean !== "/") {
                      rememberIngestTarget(classified?.kind ?? "video_url", clean);
                    }
                  }}
                  onBlur={() => {
                    const clean = normalizeCloudDirPath(targetDir);
                    if (clean !== "/") {
                      rememberIngestTarget(classified?.kind ?? "video_url", clean);
                    }
                  }}
                  placeholder="输入或选择保存路径"
                  className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-xs"
                />
                <button
                  type="button"
                  data-testid="ingest-pick-dir-btn"
                  onClick={() => setFolderPickerOpen((v) => !v)}
                  className="cg-btn-secondary inline-flex shrink-0 items-center gap-1 rounded-xl px-3 py-1.5 text-[11px] font-medium"
                >
                  <span>{folderPickerOpen ? "收起" : "选择目录"}</span>
                  <ChevronDown
                    className={`h-3.5 w-3.5 transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                      folderPickerOpen ? "rotate-180" : ""
                    }`}
                  />
                </button>
              </div>

              <CgCollapse open={folderPickerOpen}>
                <div
                  data-testid="ingest-folder-picker"
                  className="cg-well space-y-2 rounded-2xl p-2.5"
                >
                  {/* 顶部：简洁分组下拉选盘 + 新建 / 刷新 */}
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <CgSelect
                      aria-label="选择存储位置"
                      data-testid="ingest-drive-select"
                      value={selectedDriveRootValue}
                      onChange={(e) => {
                        const nextRoot = e.target.value;
                        if (nextRoot) {
                          void loadPickerFolder(nextRoot, { syncTarget: true });
                        }
                      }}
                      wrapperClassName="min-w-[160px] flex-1 sm:max-w-[230px]"
                      className="py-1.5 text-[11px]"
                    >
                      {cloudDriveRoots.length > 0 && (
                        <optgroup label="网盘">
                          {cloudDriveRoots.map((drv) => (
                            <option key={drv.mountPath} value={drv.mountPath}>
                              {drv.label}
                            </option>
                          ))}
                        </optgroup>
                      )}
                      {localDriveRoots.length > 0 && (
                        <optgroup label="本地磁盘">
                          {localDriveRoots.map((drv) => (
                            <option key={drv.mountPath} value={drv.mountPath}>
                              {drv.label}
                            </option>
                          ))}
                        </optgroup>
                      )}
                    </CgSelect>

                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        onClick={() => setCreatingSubFolder((v) => !v)}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                      >
                        <FolderPlus className="h-3 w-3" />
                        <span>新建</span>
                      </button>
                      <button
                        type="button"
                        disabled={pickerLoading}
                        onClick={() =>
                          void loadPickerFolder(pickerDir, {
                            syncTarget: false,
                            forceRefresh: true,
                          })
                        }
                        className="cg-btn-secondary inline-flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-45"
                        title="刷新目录"
                      >
                        <RefreshCw
                          className={`h-3 w-3 ${pickerLoading ? "animate-spin" : ""}`}
                        />
                      </button>
                    </div>
                  </div>

                  {/* 面包屑导航 */}
                  {pickerBreadcrumbs.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1 px-0.5 text-[11px]">
                      {pickerBreadcrumbs.length > 1 && (
                        <button
                          type="button"
                          onClick={handleStepUpPicker}
                          className="cg-btn-secondary mr-1 inline-flex shrink-0 items-center gap-0.5 rounded-full px-2 py-0.5 text-[10px] font-medium"
                        >
                          <ArrowLeft className="h-3 w-3" />
                          <span>上一级</span>
                        </button>
                      )}
                      {pickerBreadcrumbs.map((crumb, idx) => {
                        const isLast = idx === pickerBreadcrumbs.length - 1;
                        return (
                          <span key={crumb.path} className="inline-flex items-center gap-1">
                            {idx > 0 && <ChevronRight className="cg-text-muted h-3 w-3" />}
                            <button
                              type="button"
                              onClick={() =>
                                void loadPickerFolder(crumb.path, { syncTarget: true })
                              }
                              className={`cg-tap max-w-[150px] truncate rounded px-1 py-0.5 ${
                                isLast ? "cg-text font-semibold" : "cg-text-muted"
                              }`}
                            >
                              {crumb.label}
                            </button>
                          </span>
                        );
                      })}
                    </div>
                  )}

                  {/* 内联新建文件夹 */}
                  <CgCollapse open={creatingSubFolder}>
                    <div className="flex items-center gap-1.5">
                      <input
                        data-testid="ingest-new-folder-input"
                        value={newFolderName}
                        onChange={(e) => setNewFolderName(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void handleCreatePickerSubFolder();
                          } else if (e.key === "Escape") {
                            setCreatingSubFolder(false);
                          }
                        }}
                        placeholder="新文件夹名称"
                        className="cg-card flex-1 rounded-xl px-2.5 py-1.5 text-xs focus:outline-none"
                        autoFocus
                      />
                      <button
                        type="button"
                        data-testid="ingest-create-folder-confirm"
                        disabled={creatingBusy || !newFolderName.trim()}
                        onClick={() => void handleCreatePickerSubFolder()}
                        className="cg-btn-primary inline-flex items-center gap-1 rounded-xl px-3 py-1.5 text-[11px] font-semibold disabled:opacity-45"
                      >
                        {creatingBusy ? (
                          <DirectoryReadLoader variant="ring" size={12} color="#FFFFFF" />
                        ) : (
                          <Check className="h-3 w-3" />
                        )}
                        <span>创建</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          setCreatingSubFolder(false);
                          setNewFolderName("");
                        }}
                        className="cg-btn-secondary rounded-xl px-2.5 py-1.5 text-[11px]"
                      >
                        取消
                      </button>
                    </div>
                  </CgCollapse>

                  {/* 子文件夹列表 */}
                  <div className="cg-divider cg-card max-h-40 divide-y overflow-y-auto rounded-xl">
                    {pickerLoading && pickerSubFolders.length === 0 ? (
                      <div className="cg-text-muted flex items-center justify-center gap-2 py-5 text-xs">
                        <DirectoryReadLoader variant="waveform" size={18} />
                        <span>加载中...</span>
                      </div>
                    ) : pickerError ? (
                      <div className="cg-text-muted flex items-center justify-between gap-2 px-3 py-3 text-[11px]">
                        <span className="truncate">{pickerError}</span>
                        <button
                          type="button"
                          onClick={() =>
                            void loadPickerFolder(pickerDir, {
                              syncTarget: false,
                              forceRefresh: true,
                            })
                          }
                          className="cg-btn-secondary shrink-0 rounded-full px-2.5 py-0.5 text-[10px]"
                        >
                          重试
                        </button>
                      </div>
                    ) : pickerSubFolders.length === 0 ? (
                      <div className="cg-text-muted py-4 text-center text-[11px]">
                        暂无子文件夹
                      </div>
                    ) : (
                      pickerSubFolders.map((sub) => {
                        const subClean = normalizeCloudDirPath(sub.full_path);
                        const isTargetExact = normalizeCloudDirPath(targetDir) === subClean;
                        return (
                          <button
                            key={sub.full_path}
                            type="button"
                            onClick={() =>
                              void loadPickerFolder(subClean, { syncTarget: true })
                            }
                            className={`cg-tap flex w-full items-center justify-between gap-2 px-3 py-2 text-left text-xs ${
                              isTargetExact
                                ? "cg-ink-tint font-semibold"
                                : "hover:bg-black/[0.02] dark:hover:bg-white/[0.05]"
                            }`}
                          >
                            <span className="flex min-w-0 items-center gap-2">
                              <Folder className="cg-text h-3.5 w-3.5 shrink-0" />
                              <span className="cg-text truncate">{sub.name}</span>
                            </span>
                            <ChevronRight className="cg-text-muted h-3.5 w-3.5 shrink-0" />
                          </button>
                        );
                      })
                    )}
                  </div>
                </div>
              </CgCollapse>
            </section>
          )}

          {/* 4. 倒三角收纳区（默认收起：授权状态、同名策略、最近解析记录） */}
          <section className="pt-0.5">
            <button
              type="button"
              data-testid="ingest-more-toggle"
              aria-expanded={moreOpen}
              onClick={() => setMoreOpen((v) => !v)}
              className="cg-text-muted hover:cg-text flex w-full items-center justify-between rounded-xl px-1.5 py-1.5 text-[11.5px] font-medium transition-colors"
            >
              <span>授权与记录</span>
              <ChevronDown
                className={`h-3.5 w-3.5 transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                  moreOpen ? "rotate-180" : ""
                }`}
              />
            </button>

            <CgCollapse open={moreOpen}>
              <div
                data-testid="ingest-more-panel"
                className="cg-card mt-2 space-y-3 rounded-2xl p-3.5"
              >
                {/* 账号授权 */}
                <IngestAuthControls
                  active={open}
                  compact
                  activePanel={activeAuthPanel}
                  onActivePanelChange={setActiveAuthPanel}
                  siteHint={authSiteHint}
                  onSiteHintChange={setAuthSiteHint}
                  videoAuth={videoAuth}
                  baiduAuth={baiduAuth}
                  onVideoAuthChange={setVideoAuth}
                  onBaiduAuthChange={setBaiduAuth}
                  onAuthCompleted={(kind) => {
                    const current = latestRawInputRef.current.trim();
                    if (!current) return;
                    if (kind === "baidu" && !current.toLowerCase().includes("baidu.com")) {
                      return;
                    }
                    void handleResolveInput(current);
                  }}
                  onToast={onToast}
                />

                {/* 同名文件处理 */}
                <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
                  <span className="cg-text text-xs font-medium">同名文件处理</span>
                  <CgSelect
                    aria-label="同名文件处理"
                    data-testid="ingest-conflict-select"
                    value={conflictPolicy}
                    onChange={(e) => setConflictPolicy(e.target.value as ConflictPolicy)}
                    wrapperClassName="w-40"
                    className="py-1.5 text-[11px]"
                  >
                    <option value="rename">自动重命名</option>
                    <option value="overwrite">覆盖原文件</option>
                    <option value="skip">跳过</option>
                  </CgSelect>
                </div>

                {/* 最近记录 */}
                <div className="cg-divider space-y-1.5 border-t pt-2.5">
                  <div className="flex items-center justify-between px-0.5">
                    <span className="cg-text-muted inline-flex items-center gap-1 text-[11px] font-medium">
                      <Clock className="h-3 w-3" />
                      <span>最近记录</span>
                    </span>
                    {history.length > 0 && (
                      <button
                        type="button"
                        data-testid="ingest-clear-history"
                        onClick={() => setHistory(clearIngestHistory())}
                        className="cg-text-muted hover:cg-text text-[11px]"
                      >
                        清空
                      </button>
                    )}
                  </div>

                  {history.length === 0 ? (
                    <div className="cg-text-subtle px-1 py-1 text-[11px]">暂无记录</div>
                  ) : (
                    <div className="cg-well max-h-36 divide-y divide-[var(--cg-border)] overflow-y-auto rounded-xl">
                      {history.map((item) => (
                        <button
                          key={item.url}
                          type="button"
                          onClick={() => {
                            setRawInput(item.url);
                            if (item.targetDir) {
                              commitUserTargetDir(item.targetDir, item.kind);
                            }
                            setMoreOpen(false);
                          }}
                          className="cg-tap flex w-full items-center justify-between gap-2 px-3 py-2 text-left hover:bg-black/[0.02] dark:hover:bg-white/[0.04]"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="cg-text truncate text-[11.5px] font-medium">
                              {item.title}
                            </div>
                            <div className="cg-text-subtle truncate font-mono text-[10px]">
                              {item.targetDir ? `${item.targetDir} · ${item.url}` : item.url}
                            </div>
                          </div>
                          <span className="cg-text-muted shrink-0 text-[10px]">填入</span>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            </CgCollapse>
          </section>
        </div>

        {/* 底部操作栏 */}
        {hasResolvedContent && (
          <div className="cg-divider cg-panel-header cg-safe-sheet-bottom flex shrink-0 items-center justify-between gap-3 border-t px-5 pt-3 sm:px-6">
            <span className="cg-text-muted truncate text-[11px]">{footerSummary}</span>
            <div className="flex shrink-0 items-center gap-2">
              <button
                type="button"
                onClick={onClose}
                className="cg-btn-secondary rounded-xl px-4 py-1.5 text-xs font-semibold"
              >
                取消
              </button>
              {shareData ? (
                <button
                  type="button"
                  disabled={submittingSave || selectedShareCount === 0}
                  onClick={handleSubmitShareSave}
                  className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-5 py-1.5 text-xs font-semibold disabled:opacity-45"
                >
                  {submittingSave && (
                    <StreamFlowLoader variant="infinity" size={16} color="#FFFFFF" />
                  )}
                  <span>{submittingSave ? "保存中..." : `保存 (${selectedShareCount})`}</span>
                </button>
              ) : (
                <button
                  type="button"
                  disabled={submittingVideo || (isGallery && selectedMediaItems.length === 0)}
                  onClick={handleSubmitVideoIngest}
                  className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-5 py-1.5 text-xs font-semibold disabled:opacity-45"
                >
                  {submittingVideo && (
                    <StreamFlowLoader variant="dotStream" size={18} color="#FFFFFF" />
                  )}
                  <span>
                    {submittingVideo
                      ? "保存中..."
                      : isGallery
                        ? `保存 (${selectedMediaItems.length})`
                        : "保存"}
                  </span>
                </button>
              )}
            </div>
          </div>
        )}
      </motion.div>
    </div>
  );
}
