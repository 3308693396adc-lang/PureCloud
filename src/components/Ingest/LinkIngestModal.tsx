import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion } from "framer-motion";
import {
  AlertCircle,
  ArrowLeft,
  Check,
  CheckSquare,
  ChevronRight,
  ClipboardPaste,
  CloudDownload,
  Download,
  ExternalLink,
  FileAudio,
  FileText,
  Film,
  Folder,
  FolderOpen,
  FolderPlus,
  KeyRound,
  Link2,
  ListChecks,
  RefreshCw,
  Sparkles,
  Square,
  Subtitles,
  Trash2,
  Upload,
  Wrench,
  X,
  Zap,
} from "lucide-react";
import {
  DRIVE_META,
  formatBytes,
  SPRING_SHEET_ELASTIC,
  type BaiduAuthStatus,
  type CloudDriveKind,
  type ConflictPolicy,
  type FsEntry,
  type FsListResponse,
  type MountedDriveSummary,
} from "../../types/cloud";
import type { UserPreferences } from "../../types/engine";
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
} from "../../types/ingest";
import {
  DirectoryReadLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";
import {
  recordSavedFiles,
  registerPendingVideoCover,
} from "../../utils/recentActivity";
import { DriveBrandIcon } from "../ui/FileTypeIcon";

type AuthSiteKey = "youtube" | "douyin" | "tiktok" | "bilibili" | "pornhub";

const AUTH_SITE_OPTIONS: { key: AuthSiteKey; label: string }[] = [
  { key: "youtube", label: "YouTube Premium" },
  { key: "douyin", label: "抖音 Douyin" },
  { key: "tiktok", label: "TikTok" },
  { key: "bilibili", label: "Bilibili" },
  { key: "pornhub", label: "Pornhub" },
];

function inferSiteKeyFromInput(text: string): AuthSiteKey | null {
  const lower = text.toLowerCase();
  if (lower.includes("douyin.com") || lower.includes("iesdouyin.com") || text.includes("抖音")) {
    return "douyin";
  }
  if (lower.includes("tiktok.com")) return "tiktok";
  if (lower.includes("bilibili.com") || lower.includes("b23.tv")) return "bilibili";
  if (lower.includes("pornhub.com")) return "pornhub";
  if (lower.includes("youtube.com") || lower.includes("youtu.be")) return "youtube";
  return null;
}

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

const SPEC_TABS: { key: VideoIngestSpec; label: string; sub: string }[] = [
  { key: "hd_video_mp4", label: "高清视频 MP4", sub: "音画合并" },
  { key: "audio_m4a", label: "纯音频 M4A", sub: "原生高音质" },
  { key: "audio_mp3", label: "纯音频 MP3", sub: "全平台兼容" },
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

function getShareBrandLabel(kind: IngestLinkKind): string {
  switch (kind) {
    case "quark_share":
      return "夸克网盘分享";
    case "aliyun_share":
      return "阿里云盘分享";
    case "gdrive_share":
      return "Google Drive 分享";
    case "baidu_share":
      return "百度网盘分享";
    case "video_url":
      return "全平台视频 / 音频流";
  }
}

function isSameCloudNativeSave(kind: IngestLinkKind, targetDir: string): boolean {
  const norm = targetDir.trim();
  if (kind === "quark_share") {
    return norm === "/quark" || norm.startsWith("/quark/");
  }
  if (kind === "aliyun_share") {
    return norm === "/aliyun" || norm.startsWith("/aliyun/");
  }
  if (kind === "gdrive_share") {
    return norm === "/gdrive" || norm.startsWith("/gdrive/");
  }
  if (kind === "baidu_share") {
    return false;
  }
  return false;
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
  if (drive.kind === "quark" || drive.kind === "aliyun" || drive.kind === "gdrive") {
    return DRIVE_META[drive.kind].shortLabel;
  }
  return drive.remark?.trim() || drive.mount_path;
}

export const LinkIngestModal = memo(function LinkIngestModal(
  props: LinkIngestModalProps
) {
  return (
    <AnimatePresence>
      {props.open && <LinkIngestModalBody {...props} />}
    </AnimatePresence>
  );
});

function LinkIngestModalBody({
  open,
  currentPath,
  drives,
  defaultMediaRoot,
  preferences,
  onClose,
  onDirectoryMutated,
  onOpenTransferBasket,
  onToast,
}: LinkIngestModalProps) {
  const [rawInput, setRawInput] = useState("");
  const [passcode, setPasscode] = useState("");
  const [classified, setClassified] = useState<ClassifiedIngestInput | null>(null);
  const [resolving, setResolving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  // 网盘分享状态
  const [shareData, setShareData] = useState<ShareResolveResponse | null>(null);
  const [shareCrumbs, setShareCrumbs] = useState<ShareCrumb[]>([]);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [submittingSave, setSubmittingSave] = useState(false);

  // 视频解析、工具链、百度网盘后台授权与站点账号登录授权状态
  const [videoInfo, setVideoInfo] = useState<VideoInspectResult | null>(null);
  const [thumbFailed, setThumbFailed] = useState(false);
  const [toolchain, setToolchain] = useState<MediaToolchainStatus | null>(null);
  const [videoAuth, setVideoAuth] = useState<VideoAuthStatus | null>(null);
  const [baiduAuth, setBaiduAuth] = useState<BaiduAuthStatus | null>(null);
  const [baiduPanelOpen, setBaiduPanelOpen] = useState(false);
  const [baiduLoginWinOpen, setBaiduLoginWinOpen] = useState(false);
  const [baiduCookieDraft, setBaiduCookieDraft] = useState("");
  const [baiduBusy, setBaiduBusy] = useState(false);
  const [authPanelOpen, setAuthPanelOpen] = useState(false);
  const [authSiteHint, setAuthSiteHint] = useState<AuthSiteKey>("youtube");
  const [loginWindowActive, setLoginWindowActive] = useState(false);
  const [openingLoginWin, setOpeningLoginWin] = useState(false);
  const [manualCookieOpen, setManualCookieOpen] = useState(false);
  const [cookieDraft, setCookieDraft] = useState("");
  const [savingAuth, setSavingAuth] = useState(false);
  const cookieFileInputRef = useRef<HTMLInputElement | null>(null);
  const latestRawInputRef = useRef(rawInput);
  latestRawInputRef.current = rawInput;

  const [installingTools, setInstallingTools] = useState(false);
  const [manualToolSectionOpen, setManualToolSectionOpen] = useState(false);
  const [manualYtdlpPath, setManualYtdlpPath] = useState("");
  const [manualFfmpegPath, setManualFfmpegPath] = useState("");
  const [videoSpec, setVideoSpec] = useState<VideoIngestSpec>("hd_video_mp4");
  const [qualityId, setQualityId] = useState<string>("best");
  const [saveCompanionMeta, setSaveCompanionMeta] = useState<boolean>(true);
  const [submittingVideo, setSubmittingVideo] = useState(false);

  // 共用目标路径、冲突策略与可视化网盘目录选择器状态
  const [targetDir, setTargetDir] = useState<string>("/quark");
  const [conflictPolicy, setConflictPolicy] = useState<ConflictPolicy>("rename");
  const [folderPickerOpen, setFolderPickerOpen] = useState<boolean>(true);
  const [pickerDir, setPickerDir] = useState<string>("/quark");
  const [pickerSubFolders, setPickerSubFolders] = useState<FsEntry[]>([]);
  const [pickerLoading, setPickerLoading] = useState<boolean>(false);
  const [pickerError, setPickerError] = useState<string | null>(null);
  const [pickerFallbackHint, setPickerFallbackHint] = useState<string | null>(null);
  const [creatingSubFolder, setCreatingSubFolder] = useState<boolean>(false);
  const [newFolderName, setNewFolderName] = useState<string>("");
  const [creatingBusy, setCreatingBusy] = useState<boolean>(false);
  const folderCacheRef = useRef<Map<string, FsEntry[]>>(new Map());
  const pickerReqSeqRef = useRef<number>(0);

  // 已挂载启用的网盘根列表（供一键切换网盘并浏览其子文件夹）
  const activeDriveRoots = useMemo(() => {
    const list = drives
      .filter((d) => !d.disabled && d.mount_path)
      .map((d) => ({
        kind: d.kind,
        label: resolveDriveDisplayName(d),
        mountPath: normalizeCloudDirPath(d.mount_path),
      }));
    if (list.length > 0) return list;
    return [
      { kind: "quark" as CloudDriveKind, label: "夸克网盘", mountPath: "/quark" },
      { kind: "aliyun" as CloudDriveKind, label: "阿里云盘", mountPath: "/aliyun" },
    ];
  }, [drives]);

  // 快捷目标目录候选
  const quickTargetDirs = useMemo(() => {
    const candidates: { label: string; path: string }[] = [];
    const seen = new Set<string>();
    const pushUnique = (label: string, path: string) => {
      const p = normalizeCloudDirPath(path);
      if (!p || p === "/" || seen.has(p)) return;
      seen.add(p);
      candidates.push({ label, path: p });
    };

    if (currentPath && currentPath !== "/") {
      pushUnique(`当前浏览 (${currentPath})`, currentPath);
    }
    if (preferences?.default_video_dir && preferences.default_video_dir !== "/") {
      pushUnique(
        `默认视频目录 (${preferences.default_video_dir})`,
        preferences.default_video_dir
      );
    }
    if (defaultMediaRoot && defaultMediaRoot !== "/") {
      pushUnique(`默认媒体库 (${defaultMediaRoot})`, defaultMediaRoot);
    }
    return candidates.slice(0, 4);
  }, [currentPath, defaultMediaRoot, preferences?.default_video_dir]);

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
        setTargetDir(clean);
      }
      setPickerError(null);
      setPickerFallbackHint(null);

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
            setPickerFallbackHint(
              `预设目录 ${clean} 尚未建立（开始入盘时会自动创建）；也可直接点击下方任意现有文件夹更改保存位置`
            );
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
    [activeDriveRoots]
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
          label: matched ? `${matched.label} (${acc})` : acc,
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

  const handleStepUpPicker = useCallback(() => {
    if (pickerBreadcrumbs.length <= 1) return;
    const parentCrumb = pickerBreadcrumbs[pickerBreadcrumbs.length - 2];
    if (parentCrumb) {
      void loadPickerFolder(parentCrumb.path, { syncTarget: true });
    }
  }, [pickerBreadcrumbs, loadPickerFolder]);

  const handleCreatePickerSubFolder = useCallback(async () => {
    const rawName = newFolderName.trim().replace(/[\\/]/g, "／");
    if (!rawName) {
      onToast("请输入新文件夹名称");
      return;
    }
    const baseDir = normalizeCloudDirPath(pickerDir);
    const fullNewPath = baseDir === "/" ? `/${rawName}` : `${baseDir}/${rawName}`;
    setCreatingBusy(true);
    try {
      await invoke("fs_create_dir", { fullPath: fullNewPath });
      folderCacheRef.current.delete(baseDir);
      folderCacheRef.current.set(fullNewPath, []);
      setNewFolderName("");
      setCreatingSubFolder(false);
      setTargetDir(fullNewPath);
      setPickerDir(fullNewPath);
      setPickerSubFolders([]);
      setPickerFallbackHint(null);
      setPickerError(null);
      onDirectoryMutated(baseDir);
      onToast(`已新建并选定文件夹：${fullNewPath}`);
    } catch (err) {
      onToast(String(err));
    } finally {
      setCreatingBusy(false);
    }
  }, [newFolderName, pickerDir, onDirectoryMutated, onToast]);

  const hasResolvedContent = Boolean(shareData || videoInfo);

  useEffect(() => {
    if (!open || !hasResolvedContent || !folderPickerOpen) return;
    void loadPickerFolder(targetDir, {
      syncTarget: false,
      allowFallbackToRoot: true,
    });
    // 仅在解析完成展开目标选择器或重新打开弹窗时自动初始化列举一次
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, hasResolvedContent, folderPickerOpen]);

  useEffect(() => {
    if (!open) {
      folderCacheRef.current.clear();
      setCreatingSubFolder(false);
      setNewFolderName("");
      return;
    }
    setConflictPolicy(preferences?.default_conflict_policy ?? "rename");
    setSaveCompanionMeta(preferences?.default_save_companion_meta ?? false);
    setQualityId(preferences?.default_video_quality || "1080");

    if (currentPath && currentPath !== "/") {
      setTargetDir(currentPath);
    } else if (
      preferences?.default_video_dir &&
      preferences.default_video_dir !== "/"
    ) {
      setTargetDir(preferences.default_video_dir);
    } else if (defaultMediaRoot && defaultMediaRoot !== "/") {
      setTargetDir(defaultMediaRoot);
    } else {
      const firstActive = drives.find((d) => !d.disabled)?.mount_path;
      if (firstActive) setTargetDir(firstActive);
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
    drives,
    preferences?.default_conflict_policy,
    preferences?.default_save_companion_meta,
    preferences?.default_video_quality,
    preferences?.default_video_dir,
  ]);

  const handleResolveInput = useCallback(
    async (overrideInput?: string, overridePasscode?: string) => {
      const text = (overrideInput ?? rawInput).trim();
      if (!text) {
        onToast("请先粘贴网盘分享口令或视频网页链接");
        return;
      }

      const inferredSite = inferSiteKeyFromInput(text);
      if (inferredSite) {
        setAuthSiteHint(inferredSite);
      }

      setResolving(true);
      setErrorMsg(null);
      // 解析新链接前立即清空上一条残留的卡片，杜绝新报错与旧视频结果混排
      setVideoInfo(null);
      setThumbFailed(false);
      setShareData(null);
      setShareCrumbs([]);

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
          // 检查桌面工具链
          const tc = await invoke<MediaToolchainStatus>("video_get_toolchain_status");
          setToolchain(tc);

          const info = await invoke<VideoInspectResult>("video_inspect_url", {
            url: cls.clean_url,
          });
          setVideoInfo(info);
          setThumbFailed(false);
          setToolchain(info.toolchain);
          if (info.qualities.length > 0) {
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
          // 视频默认优先指向用户在设置指定的默认视频目录或 RecordingMedia
          if (currentPath === "/") {
            if (
              preferences?.default_video_dir &&
              preferences.default_video_dir !== "/"
            ) {
              setTargetDir(preferences.default_video_dir);
            } else if (defaultMediaRoot) {
              setTargetDir(defaultMediaRoot);
            }
          }
        } else {
          const res = await invoke<ShareResolveResponse>("share_resolve_dir", {
            rawInput: text,
            passcode: (explicitCode || cls.passcode) || null,
            parentId: null,
            sessionToken: null,
          });
          setShareData(res);
          setShareCrumbs([{ id: res.current_parent_id, label: res.title || "分享根目录" }]);
          setSelectedIds(new Set(res.items.map((i) => i.id)));

          // 若用户当前在根目录 "/"，自动优先切换到同品牌已挂载网盘体验毫秒级秒存
          if (currentPath === "/") {
            if (cls.kind === "quark_share" && drives.some((d) => d.kind === "quark" && !d.disabled)) {
              setTargetDir("/quark");
            } else if (
              cls.kind === "aliyun_share" &&
              drives.some((d) => d.kind === "aliyun" && !d.disabled)
            ) {
              setTargetDir("/aliyun");
            } else if (
              cls.kind === "gdrive_share" &&
              drives.some((d) => d.kind === "gdrive" && !d.disabled)
            ) {
              setTargetDir("/gdrive");
            }
          }
        }
      } catch (err) {
        const msg = String(err);
        setErrorMsg(msg);
        if (msg.includes("百度") || text.toLowerCase().includes("pan.baidu.com")) {
          setBaiduPanelOpen(true);
        } else if (
          msg.includes("登录") ||
          msg.includes("账号") ||
          msg.includes("Cookie") ||
          msg.includes("cookies") ||
          msg.includes("Sign in") ||
          msg.includes("YouTube") ||
          msg.includes("抖音")
        ) {
          setAuthPanelOpen(true);
        }
      } finally {
        setResolving(false);
      }
    },
    [
      rawInput,
      passcode,
      currentPath,
      defaultMediaRoot,
      drives,
      onToast,
      preferences?.default_video_quality,
      preferences?.default_video_dir,
    ]
  );

  // 监听内置登录子窗口关闭后自动同步的 Cookie 完成事件（同时覆盖 Windows 子窗口与 Android 原生登录面板）
  useEffect(() => {
    if (!open) return;
    let unlisten: (() => void) | undefined;
    let unlistenBaidu: (() => void) | undefined;
    listen<VideoAuthStatus>("video-auth-synced", (evt) => {
      const updated = evt.payload;
      setVideoAuth(updated);
      setLoginWindowActive(false);
      if (updated.configured) {
        onToast(
          `登录状态已自动绑定（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
        );
        setAuthPanelOpen(false);
        if (latestRawInputRef.current.trim()) {
          void handleResolveInput(latestRawInputRef.current);
        }
      }
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});

    listen<BaiduAuthStatus>("baidu-auth-synced", (evt) => {
      const st = evt.payload;
      setBaiduAuth(st);
      setBaiduLoginWinOpen(false);
      if (st.configured) {
        setBaiduPanelOpen(false);
        onToast(
          `百度网盘权限已绑定${st.nickname ? ` (${st.nickname})` : ""} · 后台保活就绪`
        );
        if (
          latestRawInputRef.current.trim() &&
          latestRawInputRef.current.toLowerCase().includes("baidu.com")
        ) {
          void handleResolveInput(latestRawInputRef.current);
        }
      }
    })
      .then((fn) => {
        unlistenBaidu = fn;
      })
      .catch(() => {});

    window.__onAndroidVideoCookiesCaptured = (cookiesJson: string, siteKey: string) => {
      setLoginWindowActive(false);
      if (!cookiesJson || !cookiesJson.trim()) return;
      void (async () => {
        setSavingAuth(true);
        try {
          const updated = await invoke<VideoAuthStatus>("video_save_auth_cookies", {
            rawContent: cookiesJson,
            siteHint: siteKey || authSiteHint,
            mergeExisting: true,
          });
          setVideoAuth(updated);
          setAuthPanelOpen(false);
          onToast(
            `手机登录凭证已自动同步（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
          );
          if (latestRawInputRef.current.trim()) {
            await handleResolveInput(latestRawInputRef.current);
          }
        } catch (err) {
          onToast(`保存登录凭证失败: ${String(err)}`);
        } finally {
          setSavingAuth(false);
        }
      })();
    };

    return () => {
      if (unlisten) unlisten();
      if (unlistenBaidu) unlistenBaidu();
      delete window.__onAndroidVideoCookiesCaptured;
    };
  }, [open, authSiteHint, handleResolveInput, onToast]);

  const handleOpenBaiduLogin = async () => {
    if (typeof window !== "undefined" && window.CloudGlassAndroid?.openVideoAuthLogin) {
      const ok = window.CloudGlassAndroid.openVideoAuthLogin(
        "https://pan.baidu.com/",
        "baidu",
        "百度网盘"
      );
      if (ok) {
        setBaiduLoginWinOpen(true);
        onToast("已弹出百度网盘登录页：登录后点击右上角「完成登录并同步」即可获得转存权限");
        return;
      }
    }
    setBaiduBusy(true);
    try {
      await invoke<string>("baidu_open_login_window");
      setBaiduLoginWinOpen(true);
      onToast("已弹出百度网盘登录窗口：扫码或账号登录后关闭窗口即自动绑定权限（不在主页占位）");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleSyncBaiduLoginNow = async () => {
    setBaiduBusy(true);
    try {
      const st = await invoke<BaiduAuthStatus>("baidu_sync_login_window", {
        closeWindow: true,
      });
      setBaiduAuth(st);
      setBaiduLoginWinOpen(false);
      setBaiduPanelOpen(false);
      onToast(`已同步百度网盘权限${st.nickname ? ` (${st.nickname})` : ""}`);
      if (rawInput.trim()) {
        await handleResolveInput(rawInput);
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleSaveBaiduCookieManual = async (cookieText: string) => {
    const trimmed = cookieText.trim();
    if (!trimmed) {
      onToast("请粘贴包含 BDUSS 的百度网盘 Cookie");
      return;
    }
    setBaiduBusy(true);
    try {
      const st = await invoke<BaiduAuthStatus>("baidu_save_auth_cookie", {
        rawCookie: trimmed,
      });
      setBaiduAuth(st);
      setBaiduCookieDraft("");
      setBaiduPanelOpen(false);
      onToast(`百度网盘授权成功${st.nickname ? ` (${st.nickname})` : ""}`);
      if (rawInput.trim()) {
        await handleResolveInput(rawInput);
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setBaiduBusy(false);
    }
  };

  const handleOpenBuiltinLoginWindow = async (siteOverride?: AuthSiteKey) => {
    const site = siteOverride ?? authSiteHint;
    if (typeof window !== "undefined" && window.CloudGlassAndroid?.openVideoAuthLogin) {
      const loginUrlMap: Record<AuthSiteKey, string> = {
        youtube: "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fm.youtube.com%2F",
        douyin: "https://www.douyin.com/",
        tiktok: "https://www.tiktok.com/login",
        bilibili: "https://passport.bilibili.com/h5-app/passport/login",
        pornhub: "https://cn.pornhub.com/login",
      };
      const titleLabel = AUTH_SITE_OPTIONS.find((o) => o.key === site)?.label ?? site;
      const launched = window.CloudGlassAndroid.openVideoAuthLogin(
        loginUrlMap[site] || "https://m.youtube.com/",
        site,
        titleLabel
      );
      if (launched) {
        setLoginWindowActive(true);
        onToast("已弹出内置登录页：登录或加载完成后点击右上角「完成登录并同步」即可自动解析");
        return;
      }
    }

    setOpeningLoginWin(true);
    try {
      await invoke<string>("video_open_login_window", { site });
      setLoginWindowActive(true);
      onToast("已弹出内置登录窗口：完成登录或扫码后，直接关闭该窗口即自动绑定并解析");
    } catch (err) {
      onToast(String(err));
    } finally {
      setOpeningLoginWin(false);
    }
  };

  const handleSyncBuiltinLoginNow = async () => {
    setSavingAuth(true);
    try {
      const updated = await invoke<VideoAuthStatus>("video_sync_login_window_cookies", {
        closeWindow: true,
      });
      setVideoAuth(updated);
      setLoginWindowActive(false);
      setAuthPanelOpen(false);
      onToast(
        `已同步登录状态（${updated.authorized_sites.join(" · ") || `${updated.cookie_count} 条凭证`}）`
      );
      if (rawInput.trim()) {
        await handleResolveInput(rawInput);
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setSavingAuth(false);
    }
  };

  const handleSaveAuthRaw = async (content: string) => {
    const trimmed = content.trim();
    if (!trimmed) {
      onToast("请先粘贴已登录站点的 Cookie 或 cookies.txt 内容");
      return;
    }
    setSavingAuth(true);
    try {
      const updated = await invoke<VideoAuthStatus>("video_save_auth_cookies", {
        rawContent: trimmed,
        siteHint: authSiteHint,
        mergeExisting: true,
      });
      setVideoAuth(updated);
      setCookieDraft("");
      setAuthPanelOpen(false);
      onToast(
        `已绑定账号凭证（共 ${updated.cookie_count} 条 · ${
          updated.authorized_sites.join(" / ") || "已就绪"
        }）`
      );
      if (rawInput.trim()) {
        await handleResolveInput(rawInput);
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setSavingAuth(false);
    }
  };

  const handlePasteClipboardCookies = async () => {
    try {
      const clip = await navigator.clipboard.readText();
      if (!clip || !clip.trim()) {
        onToast("剪贴板为空，请先复制浏览器导出的 cookies.txt 或 Cookie 字符串");
        return;
      }
      await handleSaveAuthRaw(clip);
    } catch {
      onToast("无法直接读取剪贴板，请在下方文本框内按 Ctrl+V 粘贴后点击保存");
    }
  };

  const handleCookieFilePicked = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    try {
      const text = await file.text();
      await handleSaveAuthRaw(text);
    } catch (err) {
      onToast(`读取 Cookie 文件失败: ${String(err)}`);
    }
  };

  const handleClearVideoAuth = async () => {
    try {
      const cleared = await invoke<VideoAuthStatus>("video_clear_auth_cookies");
      setVideoAuth(cleared);
      onToast("已清除本地保存的视频站点登录凭证");
    } catch (err) {
      onToast(String(err));
    }
  };

  const handlePasteAndResolve = async () => {
    try {
      const clip = await navigator.clipboard.readText();
      if (clip && clip.trim()) {
        setRawInput(clip);
        await handleResolveInput(clip);
      } else {
        onToast("剪贴板为空，请手动粘贴链接");
      }
    } catch {
      onToast("无法直接读取剪贴板，请在输入框内长按或 Ctrl+V 粘贴");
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
      setSelectedIds(new Set(res.items.map((i) => i.id)));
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
      setSelectedIds(new Set(res.items.map((i) => i.id)));
    } catch (err) {
      onToast(String(err));
    } finally {
      setResolving(false);
    }
  };

  const toggleSelectNode = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  };

  const toggleSelectAll = () => {
    if (!shareData) return;
    if (selectedIds.size === shareData.items.length) {
      setSelectedIds(new Set());
    } else {
      setSelectedIds(new Set(shareData.items.map((i) => i.id)));
    }
  };

  const handleSubmitShareSave = async () => {
    if (!shareData) return;
    const chosen = shareData.items.filter((i) => selectedIds.has(i.id));
    if (chosen.length === 0) {
      onToast("请至少勾选一个需要转存的文件或文件夹");
      return;
    }
    const cleanTarget = targetDir.trim();
    if (!cleanTarget || cleanTarget === "/") {
      onToast("请选择有效的目标网盘路径（例如 /quark 或 /aliyun）");
      return;
    }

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
      onToast("便携版 yt-dlp 与 FFmpeg 已部署至 Release/data/bin");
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
      onToast(`请先输入本地 ${toolName}.exe 的完整文件路径`);
      return;
    }
    try {
      const status = await invoke<MediaToolchainStatus>("video_import_local_binary", {
        toolName,
        sourceFilePath: localPath.trim(),
      });
      setToolchain(status);
      onToast(`已成功导入 ${toolName}.exe 至 data/bin`);
    } catch (err) {
      onToast(String(err));
    }
  };

  const handleSubmitVideoIngest = async () => {
    if (!videoInfo && !classified) return;
    const url = videoInfo?.url ?? classified?.clean_url ?? rawInput.trim();
    const cleanTarget = targetDir.trim();
    if (!cleanTarget || cleanTarget === "/") {
      onToast("请先指定具体的目标网盘目录（如 /quark/RecordingMedia）");
      return;
    }

    setSubmittingVideo(true);
    try {
      if (videoInfo?.thumbnail) {
        registerPendingVideoCover(
          videoInfo.safe_base_name || videoInfo.title,
          videoInfo.thumbnail
        );
      }
      await invoke<VideoIngestSubmitResult>("video_submit_ingest", {
        input: {
          url,
          title_hint: videoInfo?.title ?? null,
          target_dir: cleanTarget,
          spec: videoSpec,
          quality_id: qualityId,
          save_companion_metadata: saveCompanionMeta,
          preferred_subtitle_langs: [],
          conflict_policy: conflictPolicy,
        },
      });
      onToast("已加入流式入盘队列，上传校验完成后自动清理临时缓冲");
      onOpenTransferBasket();
      onClose();
    } catch (err) {
      onToast(String(err));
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

  return (
    <div className="fixed inset-0 z-50 flex items-end justify-center p-0 sm:items-center sm:p-4">
      <motion.div
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        exit={{ opacity: 0 }}
        transition={{ duration: 0.18 }}
        onClick={onClose}
        className="cg-overlay fixed inset-0"
      />

      <motion.div
        initial={{ opacity: 0, scale: 0.94, y: 38 }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        exit={{ opacity: 0, scale: 0.95, y: 24 }}
        transition={SPRING_SHEET_ELASTIC}
        className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex max-h-[90vh] w-full max-w-2xl flex-col overflow-hidden rounded-t-[28px] sm:rounded-[26px]"
      >
        <div
          aria-hidden="true"
          className="liquid-refract-rim absolute inset-x-10 top-0 z-20 h-[1px]"
        />

        {/* 高定微晶标题栏 */}
        <div className="cg-divider shrink-0 border-b bg-[#FAFBFD] px-5 pt-3.5 pb-4 sm:px-6 sm:pt-4">
          <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-900/14 sm:hidden" />
          <div className="flex items-center justify-between gap-3">
            <div className="flex items-center gap-3">
              <div className="cg-icon-lens flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl">
                <Link2 className="cg-text h-4.5 w-4.5" />
              </div>
              <div>
                <h2 className="cg-text text-[15.5px] font-bold tracking-tight">
                  链接智能解析与流式入盘
                </h2>
                <p className="cg-text-muted text-[11px]">
                  全平台免登录解析：抖音 / 快手 / 小红书 / B站 / YouTube / X / 微博 / 网页嗅探 & 四大网盘分享
                </p>
              </div>
            </div>
                <button
                  type="button"
                  onClick={onClose}
                  className="cg-btn-secondary flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
            </div>

            {/* 主体滚动区 */}
            <div className="flex-1 space-y-4 overflow-y-auto bg-white p-4 text-xs sm:p-6">
              <input
                ref={cookieFileInputRef}
                type="file"
                accept=".txt,.json,text/plain,application/json"
                className="hidden"
                onChange={handleCookieFilePicked}
              />

              {/* 1. 链接输入与智能识别舱 */}
              <section className="cg-card space-y-3 rounded-2xl p-4">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="cg-text font-bold">粘贴分享口令或视频网址</span>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => setBaiduPanelOpen((v) => !v)}
                      className={`cg-tap inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px] font-medium ${
                        baiduAuth?.configured
                          ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                          : "cg-btn-secondary"
                      }`}
                      title="仅登录保存后台转存权限，无需把百度网盘放到主页也能解析转存到阿里/夸克/谷歌"
                    >
                      <KeyRound className="h-3 w-3" />
                      <span>
                        {baiduAuth?.configured
                          ? `百度已授权${baiduAuth.nickname ? ` (${baiduAuth.nickname})` : ""}`
                          : "百度转存授权"}
                      </span>
                    </button>

                    <button
                      type="button"
                      onClick={() => setAuthPanelOpen((v) => !v)}
                      className={`cg-tap inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px] font-medium ${
                        videoAuth?.configured
                          ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                          : "cg-btn-secondary"
                      }`}
                      title="配置 YouTube Premium / Bilibili 登录凭证（便携保存于 Release/data/video_cookies.txt）"
                    >
                      <KeyRound className="h-3 w-3" />
                      <span>
                        {videoAuth?.configured
                          ? `账号已绑 (${videoAuth.authorized_sites.join(" · ") || videoAuth.cookie_count})`
                          : "视频账号登录"}
                      </span>
                    </button>

                    <button
                      type="button"
                      onClick={handlePasteAndResolve}
                      className="cg-btn-secondary inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-semibold"
                    >
                      <ClipboardPaste className="h-3 w-3" />
                      <span>粘贴并解析</span>
                    </button>
                  </div>
                </div>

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
                  placeholder="粘贴夸克 / 阿里云盘 / 百度网盘 / Google 分享口令，或 YouTube / 抖音口令 / TikTok / B站 等视频链接..."
                  className="cg-well w-full resize-none rounded-2xl bg-white px-3.5 py-2.5 text-xs leading-relaxed"
                />

                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <input
                      value={passcode}
                      onChange={(e) => setPasscode(e.target.value)}
                      placeholder="提取码（选填，自动识别）"
                      className="cg-well w-42 rounded-xl bg-white px-3 py-1.5 text-xs"
                    />
                    {classified && (
                      <span className="cg-ink-tint-strong cg-text inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-semibold">
                        <Sparkles className="h-3 w-3" />
                        <span>{getShareBrandLabel(classified.kind)}</span>
                      </span>
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={resolving || !rawInput.trim()}
                    onClick={() => handleResolveInput()}
                    className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4.5 py-2 text-xs font-semibold disabled:opacity-45"
                  >
                    {resolving ? (
                      <DirectoryReadLoader variant="ring" size={14} color="#FFFFFF" />
                    ) : (
                      <CloudDownload className="h-3.5 w-3.5" />
                    )}
                    <span>{resolving ? "正在解析..." : "智能解析"}</span>
                  </button>
                </div>
              </section>

              {/* 错误 / VPN 快速拦截 / 合规提示横幅 */}
              {errorMsg && (
                <div className="cg-card flex items-start gap-2.5 rounded-2xl p-3.5">
                  <AlertCircle className="cg-text mt-0.5 h-4 w-4 shrink-0" />
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="cg-text font-semibold">解析提示</div>
                    <p className="cg-text-muted leading-relaxed break-words">{errorMsg}</p>
                  </div>
                </div>
              )}

              {/* 百度网盘轻量后台授权面板（默认不在主页显示，仅提供分享解析与跨盘高速转存权限） */}
              {baiduPanelOpen && (
                <section className="cg-card space-y-3 rounded-2xl p-4">
                  <div className="flex items-start justify-between gap-2">
                    <div className="space-y-0.5">
                      <div className="cg-text text-sm font-semibold">
                        百度网盘分享解析与转存授权（仅后台保活 · 不占主页）
                      </div>
                      <p className="cg-text-muted text-[11px] leading-relaxed">
                        只需登录一次授权提取凭证，平时无需在主页挂载百度网盘，即可随时粘贴{" "}
                        <code className="cg-text font-mono">pan.baidu.com</code>{" "}
                        分享链接并直接转存到您的阿里云盘、夸克网盘或 Google Drive。
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() => setBaiduPanelOpen(false)}
                      className="cg-tap cg-text-muted rounded-full p-1"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>

                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={baiduBusy}
                      onClick={() => void handleOpenBaiduLogin()}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 font-semibold disabled:opacity-50"
                    >
                      {baiduBusy ? (
                        <DirectoryReadLoader variant="ring" size={14} />
                      ) : (
                        <ExternalLink className="h-3.5 w-3.5" />
                      )}
                      <span>一键登录百度网盘给权限</span>
                    </button>

                    {baiduLoginWinOpen && (
                      <button
                        type="button"
                        disabled={baiduBusy}
                        onClick={() => void handleSyncBaiduLoginNow()}
                        className="liquid-glass cg-tap cg-text inline-flex items-center gap-1.5 rounded-xl border border-[var(--cg-ink)] px-3.5 py-2 font-semibold"
                      >
                        <Check className="h-3.5 w-3.5" />
                        <span>我已登录 · 立即同步并解析</span>
                      </button>
                    )}

                    {baiduAuth?.configured && (
                      <button
                        type="button"
                        disabled={baiduBusy}
                        onClick={async () => {
                          try {
                            const cleared = await invoke<BaiduAuthStatus>("baidu_clear_auth");
                            setBaiduAuth(cleared);
                            onToast("已清除百度网盘后台授权状态");
                          } catch (err) {
                            onToast(String(err));
                          }
                        }}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-3 py-2 text-[11px]"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                        <span>清除授权</span>
                      </button>
                    )}
                  </div>

                  <div className="flex gap-2">
                    <input
                      value={baiduCookieDraft}
                      onChange={(e) => setBaiduCookieDraft(e.target.value)}
                      placeholder="也可手动粘贴包含 BDUSS=...; STOKEN=... 的百度 Cookie"
                      className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-[11px]"
                    />
                    {baiduCookieDraft.trim() && (
                      <button
                        type="button"
                        disabled={baiduBusy}
                        onClick={() => void handleSaveBaiduCookieManual(baiduCookieDraft)}
                        className="cg-btn-secondary shrink-0 rounded-xl px-3 py-1.5 font-semibold"
                      >
                        保存
                      </button>
                    )}
                  </div>
                </section>
              )}

              {/* 视频站点账号一键可视化登录与凭证绑定面板（零 AppData 污染） */}
              {authPanelOpen && (
                <section className="cg-card space-y-3 rounded-2xl p-4">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="flex items-start gap-2.5">
                      <div className="cg-icon-lens flex h-8 w-8 shrink-0 items-center justify-center rounded-xl">
                        <KeyRound className="cg-text h-4 w-4" />
                      </div>
                      <div>
                        <div className="cg-text text-sm font-semibold">
                          视频站点一键登录授权（YouTube Premium / 抖音 / TikTok / B站 / Pornhub）
                        </div>
                        <p className="cg-text-muted mt-0.5 text-[11px] leading-relaxed">
                          点击下方弹出内置便携窗口登录或扫码，完成后直接关闭窗口即可全自动提取登录态至{" "}
                          <code className="cg-text font-mono">Release/data/video_cookies.txt</code>。
                        </p>
                      </div>
                    </div>

                    <button
                      type="button"
                      onClick={() => setAuthPanelOpen(false)}
                      className="cg-tap cg-text-muted rounded-full p-1"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </div>

                  {/* 五大主流站点快捷胶囊切换 */}
                  <div className="flex flex-wrap items-center gap-1.5">
                    {AUTH_SITE_OPTIONS.map((item) => {
                      const active = authSiteHint === item.key;
                      return (
                        <button
                          key={item.key}
                          type="button"
                          onClick={() => setAuthSiteHint(item.key)}
                          className={`cg-tap rounded-full border px-3 py-1 text-[11px] ${
                            active
                              ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                              : "cg-divider cg-text-muted bg-white/70"
                          }`}
                        >
                          {item.label}
                        </button>
                      );
                    })}
                  </div>

                  {/* 主推：弹出内置登录窗口 + 立即同步按钮 + 备选剪贴板导入 */}
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={openingLoginWin || savingAuth}
                      onClick={() => void handleOpenBuiltinLoginWindow()}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 font-semibold disabled:opacity-50"
                    >
                      {openingLoginWin ? (
                        <DirectoryReadLoader variant="ring" size={14} />
                      ) : (
                        <ExternalLink className="h-3.5 w-3.5" />
                      )}
                      <span>弹出内置窗口一键登录</span>
                    </button>

                    {loginWindowActive && (
                      <button
                        type="button"
                        disabled={savingAuth}
                        onClick={() => void handleSyncBuiltinLoginNow()}
                        className="liquid-glass cg-tap cg-text inline-flex items-center gap-1.5 rounded-xl border border-[var(--cg-ink)] px-3.5 py-2 font-semibold"
                      >
                        {savingAuth ? (
                          <DirectoryReadLoader variant="ring" size={14} />
                        ) : (
                          <Check className="h-3.5 w-3.5" />
                        )}
                        <span>我已登录 · 立即同步并解析</span>
                      </button>
                    )}

                    <button
                      type="button"
                      disabled={savingAuth}
                      onClick={handlePasteClipboardCookies}
                      className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-3 py-2 font-medium"
                    >
                      <ClipboardPaste className="h-3.5 w-3.5" />
                      <span>剪贴板粘贴 Cookie</span>
                    </button>

                    <button
                      type="button"
                      disabled={savingAuth}
                      onClick={() => cookieFileInputRef.current?.click()}
                      className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-3 py-2 font-medium"
                    >
                      <Upload className="h-3.5 w-3.5" />
                      <span>导入 cookies.txt</span>
                    </button>

                    <button
                      type="button"
                      onClick={() => setManualCookieOpen((v) => !v)}
                      className="cg-btn-secondary rounded-xl px-2.5 py-2 text-[11px] font-medium"
                    >
                      {manualCookieOpen ? "收起手动框" : "手动粘贴文本"}
                    </button>

                    {videoAuth?.configured && (
                      <button
                        type="button"
                        onClick={handleClearVideoAuth}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-2 text-[11px] font-medium"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                        <span>清除凭证</span>
                      </button>
                    )}
                  </div>

                  {/* 可折叠手动粘贴框（兼容 Netscape / JSON / Header 3 种格式） */}
                  {manualCookieOpen && (
                    <div className="space-y-2">
                      <textarea
                        rows={3}
                        value={cookieDraft}
                        onChange={(e) => setCookieDraft(e.target.value)}
                        placeholder="兼容粘贴：① Netscape cookies.txt  ② Cookie-Editor JSON 数组  ③ 浏览器请求头 Cookie: 键值对字符串"
                        className="cg-well w-full resize-none rounded-xl px-3 py-2 font-mono text-[11px] leading-relaxed"
                      />
                      {cookieDraft.trim() && (
                        <div className="flex justify-end">
                          <button
                            type="button"
                            disabled={savingAuth}
                            onClick={() => handleSaveAuthRaw(cookieDraft)}
                            className="cg-btn-primary rounded-xl px-4 py-1.5 font-semibold"
                          >
                            保存凭证并立即重新解析
                          </button>
                        </div>
                      )}
                    </div>
                  )}
                </section>
              )}

              {/* Windows 便携媒体解析工具链引导卡片（仅在未安装 yt-dlp.exe 时按需展示） */}
              {showDesktopToolchainGuide && (
                <section className="cg-card space-y-3 rounded-2xl p-4">
                  <div className="flex items-start gap-2.5">
                    <div className="cg-icon-lens flex h-8 w-8 shrink-0 items-center justify-center rounded-xl">
                      <Wrench className="cg-text h-4 w-4" />
                    </div>
                    <div className="min-w-0 flex-1">
                      <div className="cg-text text-sm font-semibold">
                        配置便携版视频解析引擎（零 AppData 污染）
                      </div>
                      <p className="cg-text-muted mt-0.5 text-[11px] leading-relaxed">
                        解析 YouTube / BBC / B站网页视频与多语字幕需要便携版{" "}
                        <code className="cg-text font-mono">yt-dlp.exe</code> 与{" "}
                        <code className="cg-text font-mono">ffmpeg.exe</code>，所有文件将严格托管在{" "}
                        <code className="cg-text font-mono">{toolchain?.bin_dir}</code>。
                      </p>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={installingTools}
                      onClick={handleInstallToolchain}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 font-semibold disabled:opacity-50"
                    >
                      {installingTools ? (
                        <DirectoryReadLoader variant="ring" size={14} />
                      ) : (
                        <Download className="h-3.5 w-3.5" />
                      )}
                      <span>
                        {installingTools
                          ? "正在下载部署至 Release/data/bin..."
                          : "一键从官方源部署便携工具链"}
                      </span>
                    </button>

                    <button
                      type="button"
                      onClick={() => setManualToolSectionOpen((v) => !v)}
                      className="cg-btn-secondary rounded-xl px-3 py-2 font-medium"
                    >
                      手动导入本地文件
                    </button>
                  </div>

                  {manualToolSectionOpen && (
                    <div className="cg-well space-y-2 rounded-xl p-3">
                      <div className="flex gap-2">
                        <input
                          value={manualYtdlpPath}
                          onChange={(e) => setManualYtdlpPath(e.target.value)}
                          placeholder="本地 yt-dlp.exe 完整路径，如 D:\Tools\yt-dlp.exe"
                          className="cg-card min-w-0 flex-1 rounded-lg px-2.5 py-1.5 text-[11px]"
                        />
                        <button
                          type="button"
                          onClick={() => handleManualImportBinary("yt-dlp", manualYtdlpPath)}
                          className="cg-btn-secondary shrink-0 rounded-lg px-3 py-1.5 text-[11px] font-medium"
                        >
                          导入 yt-dlp
                        </button>
                      </div>
                      <div className="flex gap-2">
                        <input
                          value={manualFfmpegPath}
                          onChange={(e) => setManualFfmpegPath(e.target.value)}
                          placeholder="本地 ffmpeg.exe 完整路径（用于 1080P 合并与 MP3 提取）"
                          className="cg-card min-w-0 flex-1 rounded-lg px-2.5 py-1.5 text-[11px]"
                        />
                        <button
                          type="button"
                          onClick={() => handleManualImportBinary("ffmpeg", manualFfmpegPath)}
                          className="cg-btn-secondary shrink-0 rounded-lg px-3 py-1.5 text-[11px] font-medium"
                        >
                          导入 FFmpeg
                        </button>
                      </div>
                    </div>
                  )}
                </section>
              )}

              {/* ==================== 2A. 网盘分享文件树与一键转存视图 ==================== */}
              {shareData && (
                <section className="cg-card space-y-3 rounded-2xl p-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-1.5 overflow-x-auto whitespace-nowrap">
                      {shareCrumbs.length > 1 && (
                        <button
                          type="button"
                          onClick={() => handleNavigateShareCrumb(shareCrumbs.length - 2)}
                          className="cg-btn-secondary mr-1 flex h-6 w-6 shrink-0 items-center justify-center rounded-full"
                          title="返回上级分享目录"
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
                      {selectedIds.size === shareData.items.length &&
                      shareData.items.length > 0 ? (
                        <CheckSquare className="h-3.5 w-3.5" />
                      ) : (
                        <Square className="h-3.5 w-3.5" />
                      )}
                      <span>
                        {selectedIds.size === shareData.items.length
                          ? "取消全选"
                          : `全选 (${shareData.items.length})`}
                      </span>
                    </button>
                  </div>

                  {/* 分享文件列表 */}
                  <div className="cg-well max-h-56 divide-y divide-[rgba(var(--cg-ink-rgb),0.06)] overflow-y-auto rounded-xl">
                    {shareData.items.length === 0 ? (
                      <div className="cg-text-muted py-10 text-center">该分享文件夹为空</div>
                    ) : (
                      shareData.items.map((node) => {
                        const checked = selectedIds.has(node.id);
                        return (
                          <div
                            key={node.id}
                            className="flex items-center justify-between gap-2 px-3 py-2 hover:bg-white/75"
                          >
                            <button
                              type="button"
                              onClick={() => toggleSelectNode(node.id)}
                              className="cg-tap flex min-w-0 flex-1 items-center gap-2.5 text-left"
                            >
                              <span
                                className={`flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                                  checked
                                    ? "border-[var(--cg-ink)] bg-[var(--cg-ink)] text-white"
                                    : "cg-divider bg-white"
                                }`}
                              >
                                {checked && <Check className="h-3 w-3 stroke-[2.8]" />}
                              </span>
                              {node.is_dir ? (
                                <Folder className="cg-text h-4 w-4 shrink-0" />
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
                                  onClick={() => handleEnterShareFolder(node)}
                                  className="cg-btn-secondary inline-flex items-center gap-0.5 rounded-full px-2 py-0.5 text-[10px] font-medium"
                                >
                                  <span>展开</span>
                                  <ChevronRight className="h-3 w-3" />
                                </button>
                              )}
                            </div>
                          </div>
                        );
                      })
                    )}
                  </div>

                  {/* 同盘秒存 vs 跨盘流式标签 */}
                  <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5 text-[11px]">
                    <span className="cg-text-muted">
                      已选 <strong className="cg-text">{selectedIds.size}</strong> 项
                    </span>
                    {isSameCloudNativeSave(shareData.kind, targetDir) ? (
                      <span className="liquid-glass cg-text inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 font-medium">
                        <Zap className="h-3 w-3" />
                        <span>同盘原生秒存（毫秒级零流量）</span>
                      </span>
                    ) : (
                      <span className="cg-text-muted inline-flex items-center gap-1">
                        <Sparkles className="cg-text h-3 w-3" />
                        <span>跨网盘 4MB 内存环形缓冲零落盘直传 + 字节校验</span>
                      </span>
                    )}
                  </div>
                </section>
              )}

              {/* ==================== 2B. 学习视频解析结果与多产物规格选择 ==================== */}
              {videoInfo && (
                <section className="cg-card space-y-3.5 rounded-2xl p-4">
                  {/* 视频卡片摘要（带缩略图失败自动回退水晶图标防裂图保护） */}
                  <div className="flex items-start gap-3">
                    {videoInfo.thumbnail && !thumbFailed ? (
                      <img
                        src={videoInfo.thumbnail}
                        alt=""
                        referrerPolicy="no-referrer"
                        onError={() => setThumbFailed(true)}
                        className="cg-divider h-16 w-28 shrink-0 rounded-xl border object-cover"
                      />
                    ) : (
                      <div className="cg-icon-lens flex h-16 w-28 shrink-0 items-center justify-center rounded-xl">
                        <Film className="cg-text h-6 w-6" />
                      </div>
                    )}
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="cg-text line-clamp-2 text-sm font-semibold leading-snug">
                        {videoInfo.title}
                      </div>
                      <div className="cg-text-muted flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[11px]">
                        <span>{videoInfo.extractor}</span>
                        {videoInfo.uploader && <span>· {videoInfo.uploader}</span>}
                        {videoInfo.duration_secs ? (
                          <span>· 时长 {formatDuration(videoInfo.duration_secs)}</span>
                        ) : null}
                      </div>
                      <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-[10px]">
                        {videoInfo.chapters.length > 0 && (
                          <span className="cg-well cg-text inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-medium">
                            <ListChecks className="h-3 w-3" />
                            <span>{videoInfo.chapters.length} 个章节</span>
                          </span>
                        )}
                        {videoInfo.subtitles.length > 0 && (
                          <span className="cg-well cg-text inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-medium">
                            <Subtitles className="h-3 w-3" />
                            <span>{videoInfo.subtitles.length} 条可用字幕轨</span>
                          </span>
                        )}
                        <span className="cg-text-muted truncate font-mono">
                          入盘名：{videoInfo.safe_base_name}
                        </span>
                      </div>
                    </div>
                  </div>

                  {/* 三种规格纯 GPU 滑块切换 */}
                  <div className="space-y-1.5">
                    <div className="cg-text font-semibold">选择入盘规格</div>
                    <div className="liquid-pill-track relative grid grid-cols-3 rounded-2xl p-1">
                      <div
                        style={{
                          width: "calc((100% - 8px) / 3)",
                          transform: `translate3d(${specIdx * 100}%, 0, 0)`,
                          transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
                        }}
                        className="liquid-glass pointer-events-none absolute top-1 bottom-1 left-1 rounded-xl"
                      />
                      {SPEC_TABS.map((item) => {
                        const active = videoSpec === item.key;
                        return (
                          <button
                            key={item.key}
                            type="button"
                            onClick={() => setVideoSpec(item.key)}
                            className={`cg-tap relative z-10 flex flex-col items-center justify-center rounded-xl py-1.5 ${
                              active ? "cg-text font-semibold" : "cg-text-muted"
                            }`}
                          >
                            <span className="flex items-center gap-1 text-xs">
                              {item.key === "hd_video_mp4" ? (
                                <Film className="h-3.5 w-3.5" />
                              ) : (
                                <FileAudio className="h-3.5 w-3.5" />
                              )}
                              <span>{item.label}</span>
                            </span>
                            <span className="text-[10px] opacity-70">{item.sub}</span>
                          </button>
                        );
                      })}
                    </div>
                  </div>

                  {/* 画质档位选择（仅视频模式且非直链时展示） */}
                  {videoSpec === "hd_video_mp4" && videoInfo.qualities.length > 1 && (
                    <div className="space-y-1.5">
                      <div className="cg-text font-semibold">视频清晰度</div>
                      <div className="flex flex-wrap gap-1.5">
                        {videoInfo.qualities.map((q) => {
                          const selected = qualityId === q.id;
                          return (
                            <button
                              key={q.id}
                              type="button"
                              onClick={() => setQualityId(q.id)}
                              className={`cg-tap rounded-xl border px-3 py-1.5 text-[11px] ${
                                selected
                                  ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                                  : "cg-divider cg-text-muted bg-white/70"
                              }`}
                            >
                              <span>{q.label}</span>
                              {q.estimated_bytes ? (
                                <span className="ml-1 font-mono opacity-65">
                                  (~{formatBytes(q.estimated_bytes)})
                                </span>
                              ) : null}
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  {/* 学习友好伴随元数据开关（默认勾选） */}
                  {!videoInfo.is_direct_media && (
                    <button
                      type="button"
                      onClick={() => setSaveCompanionMeta((v) => !v)}
                      className="cg-well cg-tap flex w-full items-start gap-2.5 rounded-xl p-3 text-left"
                    >
                      <span
                        className={`mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                          saveCompanionMeta
                            ? "border-[var(--cg-ink)] bg-[var(--cg-ink)] text-white"
                            : "cg-divider bg-white"
                        }`}
                      >
                        {saveCompanionMeta && <Check className="h-3 w-3 stroke-[2.8]" />}
                      </span>
                      <div className="min-w-0 flex-1">
                        <div className="cg-text font-semibold">
                          同步保存伴随学习元数据（推荐开启）
                        </div>
                        <p className="cg-text-muted mt-0.5 text-[11px] leading-relaxed">
                          与音视频同名一并上传官方 / CC 字幕（<code className="font-mono">.vtt/.srt</code>
                          ）及章节时间轴（<code className="font-mono">.chapters.json</code>），供 Recording
                          直接读取实现逐句对照精听。
                        </p>
                      </div>
                    </button>
                  )}
                </section>
              )}

              {/* ==================== 3. 目标网盘目录可视化选择与冲突策略 ==================== */}
              {(shareData || videoInfo) && (
                <section className="cg-card space-y-3 rounded-2xl p-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="cg-text flex items-center gap-1.5 font-semibold">
                      <FolderOpen className="h-3.5 w-3.5" />
                      <span>保存至目标网盘与具体文件夹</span>
                    </span>
                    <div className="flex items-center gap-1.5">
                      <button
                        type="button"
                        onClick={() => setFolderPickerOpen((v) => !v)}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                      >
                        <Folder className="h-3 w-3" />
                        <span>{folderPickerOpen ? "收起文件夹列表" : "浏览选择文件夹"}</span>
                      </button>
                      <select
                        value={conflictPolicy}
                        onChange={(e) => setConflictPolicy(e.target.value as ConflictPolicy)}
                        className="cg-well cg-text rounded-lg px-2 py-1 text-[11px] focus:outline-none"
                      >
                        <option value="rename">同名自动编号保留</option>
                        <option value="overwrite">同名覆盖更新</option>
                        <option value="skip">同名安全跳过</option>
                      </select>
                    </div>
                  </div>

                  {/* 第一排：网盘根切换 + 常用目录胶囊 */}
                  <div className="flex flex-wrap items-center gap-1.5">
                    {activeDriveRoots.map((drv) => {
                      const currentRoot = extractDriveRootPath(targetDir);
                      const isDriveActive = currentRoot === drv.mountPath;
                      return (
                        <button
                          key={drv.mountPath}
                          type="button"
                          onClick={() => {
                            setFolderPickerOpen(true);
                            void loadPickerFolder(drv.mountPath, { syncTarget: true });
                          }}
                          className={`cg-tap inline-flex items-center gap-1 rounded-full border px-3 py-1 text-[11px] ${
                            isDriveActive
                              ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                              : "cg-divider cg-text-muted bg-white/80"
                          }`}
                        >
                          <DriveBrandIcon kind={drv.kind} size={14} />
                          <span>{drv.label}</span>
                        </button>
                      );
                    })}
                    {quickTargetDirs.map((item) => {
                      const active = normalizeCloudDirPath(targetDir) === item.path;
                      return (
                        <button
                          key={item.path}
                          type="button"
                          onClick={() => {
                            setTargetDir(item.path);
                            if (folderPickerOpen) {
                              void loadPickerFolder(item.path, {
                                syncTarget: false,
                                allowFallbackToRoot: true,
                              });
                            }
                          }}
                          className={`cg-tap rounded-full border px-2.5 py-1 text-[11px] ${
                            active
                              ? "liquid-glass cg-text border-[var(--cg-ink)] font-semibold"
                              : "cg-divider cg-text-muted bg-white/70"
                          }`}
                        >
                          {item.label}
                        </button>
                      );
                    })}
                  </div>

                  {/* 第二排：清透光学液态玻璃子文件夹层级浏览器 */}
                  {folderPickerOpen && (
                    <div className="cg-well space-y-2 rounded-2xl p-2.5">
                      {/* 面包屑导航 + 返回上级 + 新建子文件夹 + 刷新 */}
                      <div className="flex flex-wrap items-center justify-between gap-2 px-1">
                        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1 text-[11px]">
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
                                  className={`cg-tap max-w-[160px] truncate rounded px-1 py-0.5 ${
                                    isLast
                                      ? "cg-text font-semibold underline decoration-[var(--cg-ink)]/30 underline-offset-2"
                                      : "cg-text-muted hover:opacity-100"
                                  }`}
                                >
                                  {crumb.label}
                                </button>
                              </span>
                            );
                          })}
                        </div>

                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => setCreatingSubFolder((v) => !v)}
                            className="cg-btn-secondary inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-medium"
                            title="在当前网盘目录下新建子文件夹"
                          >
                            <FolderPlus className="h-3 w-3" />
                            <span>新建文件夹</span>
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
                            className="cg-btn-secondary inline-flex h-6 w-6 items-center justify-center rounded-full disabled:opacity-45"
                            title="刷新当前目录"
                          >
                            <RefreshCw
                              className={`h-3 w-3 ${pickerLoading ? "animate-spin" : ""}`}
                            />
                          </button>
                        </div>
                      </div>

                      {/* 内联新建文件夹输入行 */}
                      {creatingSubFolder && (
                        <div className="flex items-center gap-1.5 px-1">
                          <input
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
                            placeholder={`在 ${pickerDir} 下新建文件夹名称...`}
                            className="cg-divider flex-1 rounded-xl border bg-white px-2.5 py-1.5 text-xs focus:outline-none"
                            autoFocus
                          />
                          <button
                            type="button"
                            disabled={creatingBusy || !newFolderName.trim()}
                            onClick={() => void handleCreatePickerSubFolder()}
                            className="cg-btn-primary inline-flex items-center gap-1 rounded-xl px-3 py-1.5 text-[11px] font-semibold disabled:opacity-45"
                          >
                            {creatingBusy ? (
                              <DirectoryReadLoader variant="ring" size={13} />
                            ) : (
                              <Check className="h-3 w-3" />
                            )}
                            <span>创建并选定</span>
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
                      )}

                      {pickerFallbackHint && (
                        <div className="cg-text-muted rounded-xl bg-white/80 px-2.5 py-1.5 text-[10px] leading-relaxed">
                          {pickerFallbackHint}
                        </div>
                      )}

                      {/* 子文件夹可点击列表 */}
                      <div className="cg-divider max-h-40 divide-y overflow-y-auto rounded-xl border bg-white/90">
                        {pickerLoading && pickerSubFolders.length === 0 ? (
                          <div className="cg-text-muted flex items-center justify-center gap-2 py-5 text-xs">
                            <DirectoryReadLoader variant="waveform" size={20} />
                            <span>正在读取网盘文件夹列表...</span>
                          </div>
                        ) : pickerError ? (
                          <div className="cg-text-muted flex items-center justify-between gap-2 px-3 py-3 text-[11px]">
                            <span className="truncate">读取目录暂不可用：{pickerError}</span>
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
                          <div className="cg-text-muted flex flex-col items-center justify-center gap-1 py-4 text-[11px]">
                            <span>
                              当前文件夹 <strong className="cg-text font-mono">{pickerDir}</strong>{" "}
                              下无更多子文件夹
                            </span>
                            <span className="text-[10px] opacity-80">
                              已将此目录作为保存位置，也可点击右上角「新建文件夹」
                            </span>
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
                                  isTargetExact ? "cg-ink-tint font-semibold" : "hover:bg-black/[0.02]"
                                }`}
                              >
                                <span className="flex min-w-0 items-center gap-2">
                                  <Folder className="cg-text h-3.5 w-3.5 shrink-0" />
                                  <span className="cg-text truncate">{sub.name}</span>
                                </span>
                                <span className="cg-text-muted inline-flex shrink-0 items-center gap-0.5 text-[10px]">
                                  <span>选择并进入</span>
                                  <ChevronRight className="h-3 w-3" />
                                </span>
                              </button>
                            );
                          })
                        )}
                      </div>
                    </div>
                  )}

                  {/* 当前最终保存路径展示与支持手动微调输入 */}
                  <div className="flex items-center gap-2">
                    <span className="cg-text-muted shrink-0 text-[11px]">保存路径：</span>
                    <input
                      value={targetDir}
                      onChange={(e) => setTargetDir(e.target.value)}
                      placeholder="例如 /quark/电视剧 或点击上方文件夹直接选定"
                      className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-xs"
                    />
                  </div>
                </section>
              )}
            </div>

            {/* 底部高定操作栏 */}
            {(shareData || videoInfo) && (
              <div className="cg-divider flex shrink-0 items-center justify-between gap-3 border-t bg-[#FAFBFD] px-5 py-3.5 sm:px-6">
                <span className="cg-text-muted truncate text-[11px]">
                  目标位置：
                  <span className="cg-text ml-1 font-mono font-semibold">
                    {targetDir}
                  </span>
                </span>
                <div className="flex shrink-0 items-center gap-2">
                  <button
                    type="button"
                    onClick={onClose}
                    className="cg-btn-secondary rounded-xl px-4 py-2 text-xs font-semibold"
                  >
                    取消
                  </button>
                  {shareData ? (
                    <button
                      type="button"
                      disabled={submittingSave || selectedIds.size === 0}
                      onClick={handleSubmitShareSave}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-5 py-2 text-xs font-semibold disabled:opacity-45"
                    >
                      {submittingSave ? (
                        <StreamFlowLoader variant="infinity" size={18} color="#FFFFFF" />
                      ) : (
                        <Zap className="h-3.5 w-3.5" />
                      )}
                      <span>
                        {isSameCloudNativeSave(shareData.kind, targetDir)
                          ? `立即秒存 (${selectedIds.size})`
                          : `跨盘流式转存 (${selectedIds.size})`}
                      </span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={submittingVideo}
                      onClick={handleSubmitVideoIngest}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-5 py-2 text-xs font-semibold disabled:opacity-45"
                    >
                      {submittingVideo ? (
                        <StreamFlowLoader variant="dotStream" size={20} color="#FFFFFF" />
                      ) : (
                        <CloudDownload className="h-3.5 w-3.5" />
                      )}
                      <span>开始流式入盘</span>
                    </button>
                  )}
                </div>
              </div>
            )}
          </motion.div>
        </div>
  );
}
