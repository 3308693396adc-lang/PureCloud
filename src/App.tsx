import { refreshTogether } from "./library/sync";
import { kindOf } from "./library/model";
import { renameLibraryMountPrefix, snapshot as librarySnapshot } from "./library/store";
import { copy as offlineCopy, episodes } from "./library/files";
import { LibrarySync } from "./library/sync";
import {
  lazy,
  memo,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { AnimatePresence, motion } from "framer-motion";
import {
  Folder,
  FolderOpen,
  HardDrive,
  Monitor,
  Plus,
  QrCode,
  RefreshCw,
  Settings2,
  ShoppingBasket,
  Smartphone,
  Trash2,
  Upload,
  WifiOff,
  X,
} from "lucide-react";
import {
  DirectoryReadLoader,
  GdriveAuthLoader,
} from "./components/Loaders/LdrsIndicators";
import { AmbientBackground } from "./components/LiquidGlass/AmbientBackground";
import {
  DESKTOP_SIDEBAR_DEFAULT_WIDTH,
  DESKTOP_SIDEBAR_MAX_WIDTH,
  DESKTOP_SIDEBAR_MIN_WIDTH,
  DesktopSidebar,
  type DriveNavTabItem,
} from "./components/Layout/DesktopSidebar";
import {
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
} from "./components/Layout/DesktopWindowControls";
import { FloatingActionMenu } from "./components/Layout/FloatingActionMenu";
import { RightNavDrawer } from "./components/Layout/RightNavDrawer";
import { WorkspaceHeader } from "./components/Layout/WorkspaceHeader";
import { HomeWorkspace } from "./components/Home/HomeWorkspace";
import { DriveBrandIcon, getFileTypeLabel } from "./components/ui/FileTypeIcon";
import { CgDialogFrame } from "./components/ui/Primitives";
import { type DrawerBrandTab } from "./components/Drives/DriveMountDrawer";
import { SettingsModal } from "./components/Settings/SettingsModal";
import { MediaPreviewModal } from "./components/Preview/MediaPreviewModal";
import { FileContextMenu } from "./components/Browser/FileContextMenu";
import { VirtualFileView, type VideoPosterOverride } from "./components/Browser/VirtualFileView";
import { TransferBasket } from "./components/Transfer/TransferBasket";
import { SyncModal } from "./components/Sync/SyncModal";
import {
  buildCloudStagingItem,
  DRIVE_META,
  formatBytes,
  formatDateTime,
  isCoreDriveBrand,
  resolveCoreMountPath,
  SPRING_LIQUID,
  SPRING_PAGE,
  type BaiduAuthStatus,
  type CloudStagingItem,
  type CoreDriveBrand,
  type DeviceBridgeConfigDto,
  type DriveTabFilter,
  type EnsureComputerMountResultDto,
  type FsEntry,
  type LocalMountEntryDto,
  type LocalPathStatDto,
  type LocalStagingItem,
  type MountedDriveSummary,
  type StagingItem,
  type TransferQueueSnapshot,
  type WebStreamStartResult,
} from "./types/cloud";
import { isCloudMountDrive, resolveDriveMenuLabel } from "./utils/multiMount";
import { rememberIngestTarget } from "./utils/ingestTargetMemory";
import {
  checkAndroidStoragePermission,
  requestAndroidStoragePermission,
} from "./utils/androidBridge";
import { triggerHaptic } from "./utils/haptics";
import {
  recordSavedFiles,
  removeRecentItem,
  syncCloudRecentActivity,
  useRecentActivity,
} from "./utils/recentActivity";

const LibraryPage = lazy(() => import("./library/LibraryPage"));
const Reader = lazy(() => import("./library/Reader"));
const ViewVideoPlayer = lazy(() => import("./library/ViewVideoPlayer"));
const LinkIngestModal = lazy(() =>
  import("./components/Ingest/LinkIngestModal").then((m) => ({
    default: m.LinkIngestModal,
  }))
);
import {
  DEFAULT_USER_PREFERENCES,
  type EngineStatusSnapshot,
  type FileSortBy,
  type FileSortOrder,
  type UserPreferences,
} from "./types/engine";
import { copyTextSafe, openExternalBrowser } from "./utils/external";
import {
  applyInkColor,
  applyThemeMode,
  getCachedInkColor,
  normalizeHexOrFallback,
} from "./utils/theme";
import { applySyncedFrontendPrefs } from "./library/sync";
import type { SyncedAppPreferences } from "./types/cloud";
import {
  areFsEntriesEqual,
  fetchAndCacheDirectory,
  invalidateDirectoryCache,
  normalizeDirKey,
  peekCachedDirectory,
  prefetchDirectory,
  readPersistedDrivesSnapshot,
  readPersistedStartupPath,
  writePersistedDrivesSnapshot,
  writePersistedStartupPath,
} from "./utils/dirCache";
import {
  closeSettingsModal,
  getOverlaySnapshot,
  openRightDrawer,
  openSettingsModal,
  useAnyOverlayOpen,
} from "./utils/uiOverlayStore";

const ZH_NATURAL_COLLATOR = new Intl.Collator("zh-CN", {
  numeric: true,
  sensitivity: "base",
});

const SORT_FIELD_CYCLE: FileSortBy[] = ["name", "modified", "size"];

function parseModifiedTimestamp(raw?: string | null): number {
  if (!raw) return 0;
  const ts = Date.parse(raw);
  return Number.isFinite(ts) ? ts : 0;
}

function resolveStartupTargetPath(
  snap: EngineStatusSnapshot,
  mountedList: MountedDriveSummary[]
): string {
  const prefs = snap.preferences ?? DEFAULT_USER_PREFERENCES;
  let candidate = "/";
  if (prefs.startup_behavior === "last") {
    candidate = normalizeDirKey(prefs.last_browsed_path || "/");
  } else if (prefs.startup_behavior === "custom") {
    candidate = normalizeDirKey(prefs.startup_custom_path || "/");
  }
  if (candidate === "/") return "/";
  // 电脑在后台预连接，启动页无需等待远程挂载
  if (candidate === "/computer" || candidate.startsWith("/computer/")) {
    return "/";
  }

  const firstSeg = candidate.split("/").filter(Boolean)[0];
  if (!firstSeg) return "/";
  const rootMount = `/${firstSeg}`;
  const isAvailable = mountedList.some(
    (d) => !d.disabled && d.mount_path === rootMount
  );
  return isAvailable ? candidate : "/";
}

const FloatingActionMenuHost = memo(function FloatingActionMenuHost({
  hiddenOnHome,
  blockingOverlayOpen,
  ...rest
}: Omit<ComponentProps<typeof FloatingActionMenu>, "visible"> & {
  hiddenOnHome?: boolean;
  blockingOverlayOpen: boolean;
}) {
  const overlayOpen = useAnyOverlayOpen();
  if (hiddenOnHome) return null;
  return (
    <FloatingActionMenu
      visible={!blockingOverlayOpen && !overlayOpen}
      {...rest}
    />
  );
});

function deriveTabFromPath(
  normalized: string,
  drivesList?: MountedDriveSummary[]
): DriveTabFilter {
  if (normalized === "/") return "all";
  const lower = normalized.toLowerCase();
  if (lower === "/local" || lower.startsWith("/local/")) {
    return "local";
  }
  if (lower === "/computer" || lower.startsWith("/computer/")) {
    return "computer";
  }
  if (drivesList && drivesList.length > 0) {
    // 按挂载路径长度降序精确匹配，完整支持同类型多实例（如 /gdrive、/gdrive-2、/gdrive-3）
    const sorted = drivesList
      .filter((d) => isCloudMountDrive(d))
      .slice()
      .sort((a, b) => b.mount_path.length - a.mount_path.length);
    const matched = sorted.find((d) => {
      const mp = d.mount_path.toLowerCase();
      return lower === mp || lower.startsWith(`${mp}/`);
    });
    if (matched) {
      return matched.mount_path;
    }
  }
  const firstSeg = normalized.split("/").filter(Boolean)[0];
  return firstSeg ? `/${firstSeg}` : "all";
}

function readAndroidStoragePermission(): boolean {
  return checkAndroidStoragePermission();
}

export default function App() {
  const isAndroidApp =
    typeof window !== "undefined" && Boolean(window.CloudGlassAndroid);

  const [engineStatus, setEngineStatus] = useState<EngineStatusSnapshot | null>(null);
  const [inkColor, setInkColor] = useState<string>(() => getCachedInkColor());
  const [drives, setDrives] = useState<MountedDriveSummary[]>(() =>
    readPersistedDrivesSnapshot()
  );

  // Local 权限与 Computer 按需懒连接状态
  const [androidLocalPermGranted, setAndroidLocalPermGranted] = useState<boolean>(
    () => (isAndroidApp ? readAndroidStoragePermission() : true)
  );
  const [localMounting, setLocalMounting] = useState(false);
  const [computerConfigured, setComputerConfigured] = useState(false);
  const [computerConnecting, setComputerConnecting] = useState(false);
  const [computerError, setComputerError] = useState<string | null>(null);

  const preferences = engineStatus?.preferences ?? DEFAULT_USER_PREFERENCES;
  const preferencesRef = useRef(preferences);
  preferencesRef.current = preferences;

  // 浏览与视图状态（冷启动第 0 毫秒直接从本地持久化目录快照恢复，彻底消灭重新空白加载；/computer 绝不在冷启动自动打开）
  const [currentPath, setCurrentPath] = useState<string>(() => {
    const savedPath = readPersistedStartupPath();
    if (savedPath === "/computer" || savedPath.startsWith("/computer/")) {
      return "/";
    }
    return peekCachedDirectory(savedPath) ? savedPath : "/";
  });
  const [activeTab, setActiveTab] = useState<DriveTabFilter>(() => {
    const savedPath = readPersistedStartupPath();
    const safePath =
      savedPath === "/computer" || savedPath.startsWith("/computer/")
        ? "/"
        : peekCachedDirectory(savedPath)
          ? savedPath
          : "/";
    return deriveTabFromPath(safePath, readPersistedDrivesSnapshot());
  });
  const [viewMode, setViewMode] = useState<"grid" | "list">("list");
  const [items, setItems] = useState<FsEntry[]>(() => {
    const savedPath = readPersistedStartupPath();
    const hit = peekCachedDirectory(savedPath) || peekCachedDirectory("/");
    return hit ? hit.items : [];
  });
  const [loadingDir, setLoadingDir] = useState<boolean>(false);
  const [revalidating, setRevalidating] = useState<boolean>(false);
  const [dirError, setDirError] = useState<string | null>(null);
  const [mainScrollEl, setMainScrollEl] = useState<HTMLElement | null>(null);

  // 多选批量操作状态（切换目录自动清空防误删）
  const [selectionMode, setSelectionMode] = useState(false);
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(() => new Set());
  const [batchDeleteConfirmOpen, setBatchDeleteConfirmOpen] = useState(false);
  const [batchDeleting, setBatchDeleting] = useState(false);

  // 搜索状态（桌面端默认收起为单个放大镜图标，按需展开，留足面包屑路径宽度）
  const [searchQuery, setSearchQuery] = useState("");
  const [desktopSearchOpen, setDesktopSearchOpen] = useState(false);
  const [mobileSearchOpen, setMobileSearchOpen] = useState(false);
  const [deepSearchResults, setDeepSearchResults] = useState<FsEntry[] | null>(null);
  const [searching, setSearching] = useState(false);

  // 桌面左侧边栏折叠与自由调宽状态（持久化记忆，支持 Ctrl+B 折叠 & 拖拽边缘 120Hz 调节宽度）
  const appRootRef = useRef<HTMLDivElement | null>(null);
  const [desktopSidebarCollapsed, setDesktopSidebarCollapsed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem("cg_desktop_sidebar_collapsed") === "1";
    } catch {
      return false;
    }
  });
  const [desktopSidebarWidth, setDesktopSidebarWidth] = useState<number>(() => {
    try {
      const raw = Number(window.localStorage.getItem("cg_desktop_sidebar_width"));
      if (Number.isFinite(raw) && raw >= DESKTOP_SIDEBAR_MIN_WIDTH) {
        return Math.round(
          Math.max(DESKTOP_SIDEBAR_MIN_WIDTH, Math.min(DESKTOP_SIDEBAR_MAX_WIDTH, raw))
        );
      }
    } catch {
      // 忽略本地存储读取异常
    }
    return DESKTOP_SIDEBAR_DEFAULT_WIDTH;
  });

  const handlePreviewSidebarWidth = useCallback((nextWidth: number) => {
    const el = appRootRef.current;
    if (!el) return;
    el.style.setProperty("--cg-sidebar-width", `${nextWidth}px`);
    el.style.setProperty("--cg-sidebar-offset", `${nextWidth}px`);
  }, []);

  const handleCommitSidebarWidth = useCallback((nextWidth: number) => {
    const clamped = Math.round(
      Math.max(DESKTOP_SIDEBAR_MIN_WIDTH, Math.min(DESKTOP_SIDEBAR_MAX_WIDTH, nextWidth))
    );
    setDesktopSidebarWidth(clamped);
    try {
      window.localStorage.setItem("cg_desktop_sidebar_width", String(clamped));
    } catch {
      // 忽略存储配额异常
    }
  }, []);

  const handleResetSidebarWidth = useCallback(() => {
    handlePreviewSidebarWidth(DESKTOP_SIDEBAR_DEFAULT_WIDTH);
    handleCommitSidebarWidth(DESKTOP_SIDEBAR_DEFAULT_WIDTH);
  }, [handlePreviewSidebarWidth, handleCommitSidebarWidth]);

  const handleToggleDesktopSidebar = useCallback(() => {
    triggerHaptic("light");
    setDesktopSidebarCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem("cg_desktop_sidebar_collapsed", next ? "1" : "0");
      } catch {
        // 忽略存储配额异常
      }
      return next;
    });
  }, []);

  // 弹窗状态（右侧导航抽屉与全局设置由 uiOverlayStore 隔离订阅，开关时不重渲染主树）
  const [syncInitial, setSyncInitial] = useState<"scan" | "generate">();
  const [syncModalOpen, setSyncModalOpen] = useState(false);
  const [ingestModalOpen, setIngestModalOpen] = useState(false);
  const shelf = activeTab === ":View" ? "View" : activeTab === ":Read" ? "Read" : null;
  const [previewEntry, setPreviewEntry] = useState<FsEntry | null>(null);
  const [navDirection, setNavDirection] = useState<number>(1);
  const recentActivity = useRecentActivity();

  const videoPosterMap = useMemo(() => {
    const map: Record<string, VideoPosterOverride> = {};
    for (const item of recentActivity) {
      const pct =
        item.category === "video" &&
        item.playbackTime &&
        item.duration &&
        item.duration > 0
          ? Math.max(0, Math.min(100, (item.playbackTime / item.duration) * 100))
          : 0;
      const poster = item.lastFrameDataUrl || item.coverDataUrl;
      if (poster || pct > 0) {
        map[item.full_path] = {
          poster,
          progressPct: pct,
        };
      }
    }
    return map;
  }, [recentActivity]);

  // 上下文菜单
  const [ctxMenu, setCtxMenu] = useState<{ x: number; y: number; entry: FsEntry } | null>(
    null
  );

  // 轻量级对话框
  const [mkdirModalOpen, setMkdirModalOpen] = useState(false);
  const [mkdirName, setMkdirName] = useState("");
  const [renameTarget, setRenameTarget] = useState<FsEntry | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<FsEntry | null>(null);
  const [infoTarget, setInfoTarget] = useState<FsEntry | null>(null);
  const [uploading, setUploading] = useState(false);
  const [probingVpn, setProbingVpn] = useState(false);
  const [dragHover, setDragHover] = useState(false);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const desktopSearchInputRef = useRef<HTMLInputElement | null>(null);
  const mobileSearchInputRef = useRef<HTMLInputElement | null>(null);
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const initialNavDoneRef = useRef(false);
  const [toast, setToast] = useState<string | null>(null);

  // 液态玻璃双通道中转栏（区分 kind: 'cloud' 与 kind: 'local'）
  const [stagingItems, setStagingItems] = useState<StagingItem[]>([]);
  const [basketExpanded, setBasketExpanded] = useState(false);
  const [cloudDragging, setCloudDragging] = useState(false);
  const basketExpandedRef = useRef(basketExpanded);
  basketExpandedRef.current = basketExpanded;

  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;
  const currentPathRef = useRef(currentPath);
  currentPathRef.current = currentPath;
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const drivesRef = useRef(drives);
  drivesRef.current = drives;
  const requestSeqRef = useRef(0);

  // 目录切换时强制清空多选勾选并退出多选模式，防止跨目录误删
  useEffect(() => {
    setSelectionMode(false);
    setSelectedPaths((prev) => (prev.size > 0 ? new Set() : prev));
    setBatchDeleteConfirmOpen(false);
  }, [currentPath]);

  const showToast = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimerRef.current) {
      clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = setTimeout(() => {
      setToast((prev) => (prev === msg ? null : prev));
    }, 3600);
  }, []);

  const syncInkFromSnapshot = useCallback((snap: EngineStatusSnapshot) => {
    if (snap.ink_color) {
      const normalized = normalizeHexOrFallback(snap.ink_color);
      applyInkColor(normalized);
      setInkColor(normalized);
    }
    if (snap.theme_mode === "light" || snap.theme_mode === "dark") {
      applyThemeMode(snap.theme_mode);
    }
    if (snap.frontend_sync_prefs && Object.keys(snap.frontend_sync_prefs).length > 0) {
      applySyncedFrontendPrefs(snap.frontend_sync_prefs, {
        theme_mode: snap.theme_mode,
        ink_color: snap.ink_color,
      });
    }
  }, []);

  const loadDrives = useCallback(async () => {
    try {
      const list = await invoke<MountedDriveSummary[]>("list_drives");
      setDrives(list);
      writePersistedDrivesSnapshot(list);
      return list;
    } catch {
      return drivesRef.current;
    }
  }, []);

  /**
   * Stale-While-Revalidate 目录加载：
   * - 命中内存 LRU 缓存时 0ms 瞬开渲染，无全屏转圈闪烁；
   * - 后台静默拉取最新快照，仅在目录项发生实质变更时无感局部替换；
   * - 连接偶发中断时自动在后台静默退避重连（最多 2 次），全程零提示、零错误闪烁。
   */
  const loadDirectory = useCallback(
    async (
      targetPath: string,
      forceRefresh = false,
      silent = false
    ): Promise<boolean> => {
      const normalized = normalizeDirKey(targetPath);
      const reqId = ++requestSeqRef.current;

      if (!silent) {
        setDirError(null);
        setDeepSearchResults(null);
      }

      const cached = !forceRefresh && !silent ? peekCachedDirectory(normalized) : null;
      const isSameDirWithItems =
        normalizeDirKey(currentPathRef.current) === normalized &&
        itemsRef.current.length > 0;

      if (cached) {
        setCurrentPath(cached.path);
        setItems(cached.items);
        setLoadingDir(false);
        setRevalidating(true);

        try {
          const fresh = await fetchAndCacheDirectory(normalized, false);
          if (reqId !== requestSeqRef.current) return true;
          setCurrentPath(fresh.path);
          if (!areFsEntriesEqual(cached.items, fresh.items)) {
            setItems(fresh.items);
          }
        } catch {
          // 已有有效缓存展示时，后台静默校验偶发抖动不打断浏览
        } finally {
          if (reqId === requestSeqRef.current) {
            setRevalidating(false);
          }
        }
        return true;
      }

      if (!silent) {
        if (isSameDirWithItems && forceRefresh) {
          setLoadingDir(true);
          setRevalidating(true);
        } else {
          if (!isSameDirWithItems) {
            setItems([]);
          }
          setLoadingDir(true);
        }
      }

      const maxSilentRetries = silent ? 0 : 2;
      const retryDelaysMs = [400, 900];
      let lastErr: unknown = null;

      try {
        for (let attempt = 0; attempt <= maxSilentRetries; attempt += 1) {
          if (attempt > 0) {
            await new Promise<void>((resolve) =>
              window.setTimeout(resolve, retryDelaysMs[attempt - 1] ?? 900)
            );
            if (reqId !== requestSeqRef.current) return false;
            // 重连前先静默触发一次网络/代理探活，绝不弹任何提示
            await invoke("refresh_network_probe").catch(() => {});
            if (reqId !== requestSeqRef.current) return false;
          }
          try {
            const res = await fetchAndCacheDirectory(
              normalized,
              forceRefresh || attempt > 0
            );
            if (reqId !== requestSeqRef.current) return true;
            setCurrentPath(res.path);
            setItems(res.items);
            setDirError(null);
            return true;
          } catch (err) {
            lastErr = err;
            if (reqId !== requestSeqRef.current) return false;
          }
        }

        if (!silent) {
          if (!isSameDirWithItems) {
            setItems([]);
          }
          setDirError(String(lastErr));
        }
        return false;
      } finally {
        if (!silent && reqId === requestSeqRef.current) {
          setLoadingDir(false);
          setRevalidating(false);
        }
      }
    },
    []
  );

  // 连接中断后台静默自愈轮询：目录报错后无需手动点重试，后台退避自动静默刷新，绝不弹窗或提示
  const dirErrorRef = useRef<string | null>(dirError);
  dirErrorRef.current = dirError;
  useEffect(() => {
    if (!dirError) return;
    let cancelled = false;
    const target = normalizeDirKey(currentPathRef.current);
    const delays = [3500, 8000, 15000];
    let step = 0;
    let timerId: number | null = null;

    const scheduleNext = () => {
      if (cancelled || step >= delays.length) return;
      const waitMs = delays[step];
      step += 1;
      timerId = window.setTimeout(async () => {
        if (cancelled) return;
        if (normalizeDirKey(currentPathRef.current) !== target) return;
        await invoke("refresh_network_probe").catch(() => {});
        if (cancelled) return;
        await loadDrives();
        if (cancelled) return;
        const ok = await loadDirectory(target, true, true);
        if (!ok && !cancelled) {
          scheduleNext();
        }
      }, waitMs);
    };

    scheduleNext();
    return () => {
      cancelled = true;
      if (timerId !== null) window.clearTimeout(timerId);
    };
  }, [dirError, loadDirectory, loadDrives]);

  useEffect(() => {
    let mounted = true;

    const performInitialStartupNavigation = async (
      snap: EngineStatusSnapshot,
      list: MountedDriveSummary[]
    ) => {
      initialNavDoneRef.current = true;
      const startupPath = resolveStartupTargetPath(snap, list);
      setActiveTab(deriveTabFromPath(startupPath, list));
      writePersistedStartupPath(startupPath);
      const ok = await loadDirectory(startupPath);
      if (!ok && startupPath !== "/" && mounted) {
        // 若上次记住的子目录在云端已被移除，优雅无感回退至首页
        setActiveTab("all");
        writePersistedStartupPath("/");
        await loadDirectory("/");
      }
      // 空闲预取主页可见网盘根目录，确保首次点击顶栏胶囊 0ms 秒开
      setTimeout(() => {
        if (!mounted) return;
        if (startupPath !== "/") {
          prefetchDirectory("/");
        }
        for (const d of list) {
          if (
            !d.disabled &&
            d.show_on_home !== false &&
            d.mount_path &&
            !d.mount_path.toLowerCase().startsWith("/computer")
          ) {
            prefetchDirectory(d.mount_path);
          }
        }
      }, 120);
    };

    const bootstrap = async () => {
      try {
        const snap = await invoke<EngineStatusSnapshot>("get_engine_status");
        if (!mounted) return;
        setEngineStatus(snap);
        syncInkFromSnapshot(snap);
        if (snap.state === "running") {
          const list = await loadDrives();
          if (!mounted) return;
          await performInitialStartupNavigation(snap, list);
        }
      } catch {
        // 等待后台守护启动完成后的事件广播
      }
    };
    bootstrap();

    const unlistenPromise = listen<EngineStatusSnapshot>(
      "engine-status-updated",
      async (ev) => {
        const snap = ev.payload;
        syncInkFromSnapshot(snap);
        setEngineStatus((prev) => {
          const becameRunning = prev?.state !== "running" && snap.state === "running";
          if (becameRunning) {
            loadDrives().then((list) => {
              if (!mounted) return;
              if (!initialNavDoneRef.current) {
                void performInitialStartupNavigation(snap, list);
              } else {
                for (const d of list) {
                  if (!d.disabled && d.show_on_home !== false && d.mount_path) {
                    prefetchDirectory(d.mount_path);
                  }
                }
                void loadDirectory(currentPathRef.current);
              }
            });
          }
          return snap;
        });
      }
    );

    const unlistenDrivesPromise = listen("drives-updated", async () => {
      invalidateDirectoryCache("/");
      invalidateDirectoryCache("/gdrive");
      const list = await loadDrives();
      if (!mounted) return;
      for (const d of list) {
        if (d.kind === "gdrive" && d.mount_path) {
          invalidateDirectoryCache(d.mount_path);
        }
      }
      const cur = normalizeDirKey(currentPathRef.current);
      const curLower = cur.toLowerCase();
      const inAnyGdrive =
        curLower === "/gdrive" ||
        curLower.startsWith("/gdrive/") ||
        list.some((d) => {
          if (d.kind !== "gdrive") return false;
          const mp = d.mount_path.toLowerCase();
          return curLower === mp || curLower.startsWith(`${mp}/`);
        });
      if (cur === "/" || inAnyGdrive) {
        void loadDirectory(cur, true);
      }
      for (const d of list) {
        if (!d.disabled && d.show_on_home !== false && d.mount_path) {
          prefetchDirectory(d.mount_path);
        }
      }
    });

    const unlistenUnifiedPrefs = listen<SyncedAppPreferences>(
      "unified-sync-preferences-updated",
      (ev) => {
        const sp = ev.payload;
        if (!mounted || !sp) return;
        if (sp.ink_color) {
          const normalized = normalizeHexOrFallback(sp.ink_color);
          applyInkColor(normalized);
          setInkColor(normalized);
        }
        if (sp.theme_mode === "light" || sp.theme_mode === "dark") {
          applyThemeMode(sp.theme_mode);
        }
        applySyncedFrontendPrefs(sp.frontend_prefs, {
          theme_mode: sp.theme_mode,
          ink_color: sp.ink_color,
        });
      },
    );

    const unlistenUnifiedUpdated = listen("unified-sync-updated", async () => {
      try {
        const snap = await invoke<EngineStatusSnapshot>("get_engine_status");
        if (!mounted) return;
        setEngineStatus(snap);
        syncInkFromSnapshot(snap);
      } catch {
        // 忽略后台刷新异常
      }
    });

    const onSyncedPrefsApplied = (ev: Event) => {
      const detail = (ev as CustomEvent<{ themeMode?: string; inkColor?: string }>).detail;
      if (!mounted || !detail) return;
      if (detail.inkColor) {
        const normalized = normalizeHexOrFallback(detail.inkColor);
        applyInkColor(normalized);
        setInkColor(normalized);
      }
      if (detail.themeMode === "light" || detail.themeMode === "dark") {
        applyThemeMode(detail.themeMode);
      }
    };
    window.addEventListener("purecloud-synced-prefs-applied", onSyncedPrefsApplied);

    const unlistenOpenIngest = listen("open-link-ingest", () => {
      setIngestModalOpen(true);
    });
    const unlistenOpenSettings = listen("open-settings-modal", () => {
      openSettingsModal();
    });

    // 接收 Android 内嵌百度网盘登录窗口回传的授权 Cookie（BDUSS / STOKEN）
    window.__onAndroidBaiduCookiesCaptured = (json: string) => {
      invoke<BaiduAuthStatus>("baidu_save_auth_cookie", { rawCookie: json })
        .then((st) => {
          if (!mounted) return;
          if (st.configured) {
            showToast(
              `百度转存授权成功${st.nickname ? ` (${st.nickname})` : ""} · 默认仅后台保活不占主页`
            );
          }
        })
        .catch((err) => {
          if (!mounted) return;
          showToast(`保存百度授权失败: ${String(err)}`);
        });
    };

    // 移动端/桌面端从外部 VPN 或切回前台、或网络恢复在线时，自动静默探测并无感刷新当前目录与网盘（零提示、零转圈）
    let lastResumeProbeAt = 0;
    const handleSilentReconnect = (isOnlineEvent = false) => {
      if (!isOnlineEvent && document.visibilityState && document.visibilityState !== "visible") {
        return;
      }
      const now = Date.now();
      if (!isOnlineEvent && now - lastResumeProbeAt < 2500) return;
      lastResumeProbeAt = now;
      invoke<EngineStatusSnapshot>("refresh_network_probe")
        .then(async (snap) => {
          if (!mounted) return;
          setEngineStatus(snap);
          if (snap.state === "running") {
            void syncCloudRecentActivity(false);
            await loadDrives();
            if (!mounted) return;
            const cur = normalizeDirKey(currentPathRef.current);
            if (cur !== "/" && cur !== "/local") {
              if (dirErrorRef.current || isOnlineEvent) {
                void loadDirectory(cur, true, true);
              } else {
                void loadDirectory(cur, false, true);
              }
            }
          }
        })
        .catch(() => {});
    };

    const handleVisibilityOrFocus = () => handleSilentReconnect(false);
    const handleNetworkOnline = () => handleSilentReconnect(true);

    document.addEventListener("visibilitychange", handleVisibilityOrFocus);
    window.addEventListener("focus", handleVisibilityOrFocus);
    window.addEventListener("online", handleNetworkOnline);

    return () => {
      mounted = false;
      delete window.__onAndroidBaiduCookiesCaptured;
      document.removeEventListener("visibilitychange", handleVisibilityOrFocus);
      window.removeEventListener("focus", handleVisibilityOrFocus);
      window.removeEventListener("online", handleNetworkOnline);
      window.removeEventListener("purecloud-synced-prefs-applied", onSyncedPrefsApplied);
      unlistenPromise.then((fn) => fn());
      unlistenDrivesPromise.then((fn) => fn());
      unlistenUnifiedPrefs.then((fn) => fn());
      unlistenUnifiedUpdated.then((fn) => fn());
      unlistenOpenIngest.then((fn) => fn());
      unlistenOpenSettings.then((fn) => fn());
    };
  }, [loadDrives, loadDirectory, showToast, syncInkFromSnapshot]);

  // 引擎就绪后静默同步三大网盘近期活动（含夸克官方播放记录与三盘最新封面），并在空闲时预热工具台弹窗 chunk 实现 0ms 秒开
  const engineIsRunning = engineStatus?.state === "running";
  useEffect(() => {
    if (!engineIsRunning) return;
    const syncTimer = window.setTimeout(() => {
      void syncCloudRecentActivity(false);
    }, 650);

    const preloadTimer = window.setTimeout(() => {
      const preload = () => {
        void import("./components/Preview/VideoPlayerView");
        void import("./components/Ingest/LinkIngestModal");
      };
      if ("requestIdleCallback" in window) {
        (
          window as unknown as {
            requestIdleCallback: (cb: () => void, opts?: { timeout: number }) => number;
          }
        ).requestIdleCallback(preload, { timeout: 3000 });
      } else {
        preload();
      }
    }, 1200);

    return () => {
      window.clearTimeout(syncTimer);
      window.clearTimeout(preloadTimer);
    };
  }, [engineIsRunning]);

  const handleAddLocalFilesToStaging = useCallback(
    (files: File[]) => {
      if (!files || files.length === 0) return;
      setStagingItems((prev) => {
        const next = [...prev];
        for (const f of files) {
          const id = `external:web:${f.name}:${f.size}:${f.lastModified}`;
          if (!next.some((it) => it.id === id)) {
            const item: LocalStagingItem = {
              id,
              kind: "external",
              file: f,
              name: f.name,
              size: f.size,
              isDir: false,
            };
            next.push(item);
          }
        }
        return next;
      });
      setBasketExpanded(true);
      showToast(
        `已将 ${files.length} 个本地文件暂存至中转栏，切换到目标网盘后点击保存即可`
      );
    },
    [showToast]
  );

  // 桌面端原生文件/文件夹/快捷方式拖拽监听：支持暂存至底部中转栏（kind: 'local'）或直传当前目录
  useEffect(() => {
    let unlistenDrop: (() => void) | undefined;
    try {
      getCurrentWebview()
        .onDragDropEvent(async (event) => {
          if (event.payload.type === "over" || event.payload.type === "enter") {
            setDragHover(true);
          } else if (event.payload.type === "leave") {
            setDragHover(false);
          } else if (event.payload.type === "drop") {
            setDragHover(false);
            const paths = event.payload.paths;
            if (!paths || paths.length === 0) return;
            const targetDir = normalizeDirKey(currentPathRef.current);

            // 检查松开位置是否靠近底部中转栏区域，或处于根目录 "/"，或中转栏已展开等待收集
            const dropY = event.payload.position?.y ?? 0;
            const winH = window.innerHeight || 800;
            const dpr = window.devicePixelRatio || 1;
            const cssY = dropY > winH ? dropY / dpr : dropY;
            const droppedNearStagingBar = cssY >= winH - 220;

            if (
              targetDir === "/" ||
              droppedNearStagingBar ||
              basketExpandedRef.current
            ) {
              try {
                const stats = await invoke<LocalPathStatDto[]>(
                  "fs_stat_local_paths",
                  { localPaths: paths }
                );
                if (stats.length > 0) {
                  setStagingItems((prev) => {
                    const map = new Map(prev.map((i) => [i.id, i]));
                    for (const st of stats) {
                      const id = `external:path:${st.local_path}`;
                      map.set(id, {
                        id,
                        kind: "external",
                        localPath: st.local_path,
                        name: st.name,
                        size: st.size,
                        isDir: st.is_dir,
                      });
                    }
                    return Array.from(map.values());
                  });
                  setBasketExpanded(true);
                  showToast(
                    targetDir === "/"
                      ? `已暂存 ${stats.length} 个本地项目至中转栏，请进入目标网盘目录点击保存`
                      : `已暂存 ${stats.length} 个本地项目至中转栏`
                  );
                }
              } catch (err) {
                showToast(`读取拖入文件信息失败: ${String(err)}`);
              }
              return;
            }

            setUploading(true);
            try {
              await invoke<TransferQueueSnapshot>("fs_enqueue_local_paths", {
                localPaths: paths,
                targetDir,
                conflictPolicy: preferencesRef.current.default_conflict_policy,
              });
              if (targetDir !== "/" && !targetDir.startsWith("/local") && !targetDir.startsWith("/computer")) {
                rememberIngestTarget("video_url", targetDir);
              }
              setBasketExpanded(true);
              showToast(`已将 ${paths.length} 个本地项目加入高速流式上传队列`);
            } catch (err) {
              showToast(`添加本地文件失败: ${String(err)}`);
            } finally {
              setUploading(false);
            }
          }
        })
        .then((fn) => {
          unlistenDrop = fn;
        })
        .catch(() => {});
    } catch {
      // 非桌面 WebView 环境忽略
    }
    return () => {
      if (unlistenDrop) unlistenDrop();
    };
  }, [showToast]);

  const navigateTo = useCallback(
    (path: string, forceRefresh = false) => {
      const normalized = normalizeDirKey(path);
      const prevNorm = normalizeDirKey(currentPathRef.current);
      const pathChanged = prevNorm !== normalized;
      if (pathChanged) {
        const prevDepth = prevNorm === "/" ? 0 : prevNorm.split("/").filter(Boolean).length;
        const nextDepth = normalized === "/" ? 0 : normalized.split("/").filter(Boolean).length;
        setNavDirection(nextDepth >= prevDepth ? 1 : -1);
      }
      setCurrentPath(normalized);
      setSearchQuery("");
      setDesktopSearchOpen(false);
      setDeepSearchResults(null);
      setActiveTab(deriveTabFromPath(normalized, drivesRef.current));
      writePersistedStartupPath(normalized);

      if (pathChanged) {
        if (mainScrollEl) {
          mainScrollEl.scrollTo({ top: 0 });
        }
        setEngineStatus((prev) =>
          prev
            ? {
                ...prev,
                preferences: {
                  ...(prev.preferences ?? DEFAULT_USER_PREFERENCES),
                  last_browsed_path: normalized,
                },
              }
            : prev
        );
        void invoke("record_last_browsed_path", { path: normalized }).catch(() => {});
      }

      void loadDirectory(normalized, forceRefresh);
    },
    [loadDirectory, mainScrollEl]
  );

  const refreshDeviceBridgeMeta = useCallback(async () => {
    try {
      const cfg = await invoke<DeviceBridgeConfigDto>("device_get_config");
      setComputerConfigured(Boolean(cfg.computer_remote?.host?.trim()));
    } catch {
      // 忽略启动期偶发读取失败
    }
  }, []);

  const tryMountLocalAndOpen = useCallback(
    async (explicitRoot?: string, navigateOnSuccess = true) => {
      if (isAndroidApp && !readAndroidStoragePermission()) {
        setAndroidLocalPermGranted(false);
        return false;
      }
      setLocalMounting(true);
      try {
        await invoke<MountedDriveSummary>("mount_local_storage", {
          rootPath: explicitRoot ?? null,
          showOnHome: true,
        });
        const list = await loadDrives();
        invalidateDirectoryCache("/local");
        const nowOnline = list.some(
          (d) =>
            (d.kind === "local" ||
              d.mount_path.toLowerCase() === "/local" ||
              d.mount_path.toLowerCase().startsWith("/local/")) &&
            !d.disabled
        );
        if (nowOnline && navigateOnSuccess) {
          await loadDirectory("/local", true);
        }
        return nowOnline;
      } catch (err) {
        if (explicitRoot || navigateOnSuccess) {
          showToast(String(err));
        }
        return false;
      } finally {
        setLocalMounting(false);
      }
    },
    [isAndroidApp, loadDrives, loadDirectory, showToast]
  );

  const handleMountAllLocalDrives = useCallback(async () => {
    if (isAndroidApp) return;
    setLocalMounting(true);
    try {
      const entries = await invoke<LocalMountEntryDto[]>("mount_all_local_drives");
      invalidateDirectoryCache();
      await loadDrives();
      setActiveTab("local");
      setCurrentPath("/local");
      await loadDirectory("/local", true);
      showToast(`已挂载本机全部 ${entries.length} 个磁盘与目录，可自由进入任意盘符`);
    } catch (err) {
      showToast(`挂载全部本机磁盘失败：${String(err)}`);
    } finally {
      setLocalMounting(false);
    }
  }, [isAndroidApp, loadDrives, loadDirectory, showToast]);

  const handlePickAndAddLocalFolders = useCallback(
    async (replaceExisting = false) => {
      if (isAndroidApp) return;
      try {
        const picked = await invoke<string[]>("pick_local_folders");
        if (!picked || picked.length === 0) return;
        setLocalMounting(true);
        const entries = await invoke<LocalMountEntryDto[]>("add_local_folders", {
          paths: picked,
          replaceExisting,
        });
        invalidateDirectoryCache();
        await loadDrives();
        setActiveTab("local");
        setCurrentPath("/local");
        await loadDirectory("/local", true);
        showToast(
          replaceExisting
            ? `已切换本机目录为所选 ${entries.length} 个文件夹`
            : `已添加 ${picked.length} 个本机目录到 Local 本机`
        );
      } catch (err) {
        showToast(String(err));
      } finally {
        setLocalMounting(false);
      }
    },
    [isAndroidApp, loadDrives, loadDirectory, showToast]
  );

  const handleRemoveLocalMount = useCallback(
    async (entry: FsEntry) => {
      try {
        await invoke<LocalMountEntryDto[]>("remove_local_mount", {
          mountPath: entry.full_path,
        });
        invalidateDirectoryCache();
        const list = await loadDrives();
        const stillHasLocal = list.some(
          (d) =>
            !d.disabled &&
            (d.kind === "local" ||
              d.mount_path.toLowerCase() === "/local" ||
              d.mount_path.toLowerCase().startsWith("/local/"))
        );
        if (stillHasLocal) {
          await loadDirectory("/local", true);
        } else {
          setItems([]);
        }
        showToast(`已从 Local 本机移出「${entry.name}」（未删除原文件）`);
      } catch (err) {
        showToast(`移出本机目录失败：${String(err)}`);
      }
    },
    [loadDrives, loadDirectory, showToast]
  );

  const computerFlight = useRef(false);
  const warmedComputer = useRef(false);
  const connectComputerOnDemand = useCallback(async (background = false) => {
    if (computerFlight.current) return;
    computerFlight.current = true;
    setComputerConnecting(true);
    setComputerError(null);
    try {
      const res = await invoke<EnsureComputerMountResultDto>(
        "ensure_computer_mounted"
      );
      setComputerConfigured(res.configured);
      if (res.mounted) {
        await loadDrives();
        invalidateDirectoryCache("/computer");
        if (currentPathRef.current !== "/computer" || activeTabRef.current !== "computer") {
          prefetchDirectory("/computer");
          return;
        }
        await loadDirectory("/computer", true);
        if (background) return;
        showToast(
          res.latency_ms > 0
            ? `已通过 Tailscale 直连电脑 (${res.latency_ms} ms)`
            : "已连接我的电脑 (/computer)"
        );
      } else if (res.configured) {
        setComputerError(res.error || "无法连接到我的电脑，请确认 Tailscale 状态");
      }
    } catch (err) {
      setComputerError(String(err));
    } finally {
      computerFlight.current = false;
      setComputerConnecting(false);
    }
  }, [loadDrives, loadDirectory, showToast]);

  useEffect(() => {
    if (!isAndroidApp || !engineIsRunning || !computerConfigured || warmedComputer.current) return;
    warmedComputer.current = true;
    void connectComputerOnDemand(true);
  }, [isAndroidApp, engineIsRunning, computerConfigured, connectComputerOnDemand]);

  // 后台异步检测设备配置 + Android 权限自动回刷
  useEffect(() => {
    const metaTimer = window.setTimeout(() => {
      void refreshDeviceBridgeMeta();
    }, 900);

    const handleAndroidPermUpdate = (granted: boolean) => {
      setAndroidLocalPermGranted((prev) => {
        if (!prev && granted) {
          void tryMountLocalAndOpen(
            undefined,
            currentPathRef.current.startsWith("/local")
          );
          showToast("已检测到所有文件访问权限，正在自动刷新本机文件...");
        }
        return granted;
      });
    };

    window.__onAndroidStoragePermissionChanged = handleAndroidPermUpdate;

    const recheckOnResume = () => {
      if (!isAndroidApp || document.visibilityState !== "visible") return;
      const granted = readAndroidStoragePermission();
      handleAndroidPermUpdate(granted);
    };

    window.addEventListener("focus", recheckOnResume);
    document.addEventListener("visibilitychange", recheckOnResume);

    return () => {
      window.clearTimeout(metaTimer);
      window.removeEventListener("focus", recheckOnResume);
      document.removeEventListener("visibilitychange", recheckOnResume);
    };
  }, [isAndroidApp, refreshDeviceBridgeMeta, tryMountLocalAndOpen, showToast]);

  const handleSelectDriveTab = useCallback(
    (tab: DriveTabFilter) => {
      setActiveTab(tab);
      setSearchQuery("");
      setDesktopSearchOpen(false);
      setMobileSearchOpen(false);
      setDeepSearchResults(null);
      if (tab === ":View" || tab === ":Read") {
        requestSeqRef.current++;
        setLoadingDir(false);
        setRevalidating(false);
        setSelectionMode(false);
        setSelectedPaths(new Set());
        return;
      }
      if (tab === "all") {
        navigateTo("/");
        return;
      }
      if (tab === "local") {
        requestSeqRef.current += 1;
        setCurrentPath("/local");
        setDirError(null);
        if (isAndroidApp && !readAndroidStoragePermission()) {
          setAndroidLocalPermGranted(false);
          setItems([]);
          setLoadingDir(false);
          setRevalidating(false);
          return;
        }
        const localMounted = drivesRef.current.some(
          (d) =>
            (d.kind === "local" ||
              d.mount_path.toLowerCase() === "/local" ||
              d.mount_path.toLowerCase().startsWith("/local/")) &&
            !d.disabled
        );
        if (localMounted) {
          navigateTo("/local");
        } else if (isAndroidApp) {
          setItems([]);
          void tryMountLocalAndOpen(undefined, true);
        } else {
          setItems([]);
          setLoadingDir(false);
          setRevalidating(false);
        }
        return;
      }
      if (tab === "computer") {
        if (!isAndroidApp) {
          setActiveTab("local");
          navigateTo("/local");
          return;
        }
        requestSeqRef.current += 1;
        setCurrentPath("/computer");
        setDirError(null);
        setComputerError(null);
        const compMounted = drivesRef.current.find(
          (d) => d.kind === "computer" || d.mount_path.toLowerCase() === "/computer"
        );
        if (compMounted && !compMounted.disabled && compMounted.status === "work") {
          navigateTo("/computer");
        } else {
          setItems([]);
          setLoadingDir(false);
          setRevalidating(false);
          void connectComputerOnDemand();
        }
        return;
      }
      if (isCoreDriveBrand(tab)) {
        const targetMount = resolveCoreMountPath(tab, drivesRef.current);
        const isMounted = drivesRef.current.some(
          (d) => d.kind === tab && !d.disabled
        );
        if (!isMounted) {
          requestSeqRef.current += 1;
          setCurrentPath(targetMount);
          setItems([]);
          setLoadingDir(false);
          setRevalidating(false);
          setDirError(null);
          return;
        }
        navigateTo(targetMount);
        return;
      }
      const matchedDrive = drivesRef.current.find(
        (d) => d.mount_path.toLowerCase() === tab.toLowerCase()
      );
      if (matchedDrive && matchedDrive.disabled) {
        requestSeqRef.current += 1;
        setCurrentPath(matchedDrive.mount_path);
        setItems([]);
        setLoadingDir(false);
        setRevalidating(false);
        setDirError(null);
        return;
      }
      if (
        !matchedDrive &&
        (engineStatus?.standby_drives ?? []).some(
          (mp) => mp.toLowerCase() === tab.toLowerCase()
        )
      ) {
        requestSeqRef.current += 1;
        setCurrentPath(tab);
        setItems([]);
        setLoadingDir(false);
        setRevalidating(false);
        setDirError(null);
        return;
      }
      navigateTo(tab);
    },
    [
      isAndroidApp,
      navigateTo,
      tryMountLocalAndOpen,
      connectComputerOnDemand,
      engineStatus?.standby_drives,
    ]
  );

  const openMountWizard = useCallback(
    (brand?: DriveTabFilter | DrawerBrandTab) => {
      if (brand === "local" || brand === "computer") {
        openSettingsModal("devices");
        return;
      }
      let target: DrawerBrandTab = "aliyun";
      if (isCoreDriveBrand(brand) || brand === "more") {
        target = brand;
      } else if (!brand || brand === "all") {
        target = "aliyun";
      } else {
        const matched = drivesRef.current.find(
          (d) => d.mount_path.toLowerCase() === brand.toLowerCase()
        );
        if (matched && isCoreDriveBrand(matched.kind)) {
          target = matched.kind;
        } else if (brand.toLowerCase().startsWith("/gdrive")) {
          target = "gdrive";
        } else {
          target = "more";
        }
      }
      openSettingsModal("drives", target);
    },
    []
  );

  const handleRefreshProbe = useCallback(async () => {
    if (probingVpn) return;
    setProbingVpn(true);
    try {
      const snap = await invoke<EngineStatusSnapshot>("refresh_network_probe");
      setEngineStatus(snap);
      const list = await loadDrives();
      const curPathNow = normalizeDirKey(currentPathRef.current);
      if (snap.google_drive.reachable) {
        invalidateDirectoryCache("/");
        invalidateDirectoryCache("/gdrive");
        for (const d of list) {
          if (d.kind === "gdrive" && d.mount_path) {
            invalidateDirectoryCache(d.mount_path);
          }
        }
        const curLower = curPathNow.toLowerCase();
        const activeGdriveNow = list.find((d) => {
          if (d.kind !== "gdrive" || d.disabled) return false;
          const mp = d.mount_path.toLowerCase();
          return curLower === mp || curLower.startsWith(`${mp}/`);
        });
        if (activeGdriveNow) {
          await loadDirectory(curPathNow, true);
        } else if (curPathNow === "/") {
          await loadDirectory("/", true);
        }
        showToast("VPN 已连通 · Google Drive 已就绪");
      } else {
        showToast(`${snap.google_drive.pill_text} · 阿里云盘与夸克保持直连可用`);
      }
    } catch (err) {
      showToast(String(err));
    } finally {
      setProbingVpn(false);
    }
  }, [probingVpn, loadDrives, loadDirectory, showToast]);

  const handleRunDeepSearch = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (shelf) return;
    const kw = searchQuery.trim();
    if (!kw) {
      setDeepSearchResults(null);
      return;
    }
    setSearching(true);
    try {
      const res = await invoke<FsEntry[]>("fs_search_items", {
        parentDir: currentPath,
        keyword: kw,
      });
      setDeepSearchResults(res);
    } catch (err) {
      showToast(`搜索失败: ${String(err)}`);
    } finally {
      setSearching(false);
    }
  };

  const handleTriggerUploadClick = async () => {
    const targetDir = normalizeDirKey(currentPathRef.current);
    if (targetDir === "/") {
      showToast("请先进入任意网盘目录再上传文件");
      return;
    }
    if (uploading) return;
    setUploading(true);
    try {
      const snap = await invoke<TransferQueueSnapshot | null>(
        "fs_pick_and_enqueue_local_files",
        {
          targetDir,
          conflictPolicy: preferencesRef.current.default_conflict_policy,
        }
      );
      if (snap) {
        if (targetDir !== "/" && !targetDir.startsWith("/local") && !targetDir.startsWith("/computer")) {
          rememberIngestTarget("video_url", targetDir);
        }
        setBasketExpanded(true);
        showToast("已将所选本地文件加入高速流式上传队列");
      }
    } catch (err) {
      const msg = String(err);
      if (msg.includes("__USE_WEB_INPUT__")) {
        fileInputRef.current?.click();
      } else {
        showToast(`上传失败: ${msg}`);
      }
    } finally {
      setUploading(false);
    }
  };

  const handleTriggerUploadFolderClick = async () => {
    const targetDir = normalizeDirKey(currentPathRef.current);
    if (targetDir === "/") {
      showToast("请先进入任意网盘目录再上传文件夹");
      return;
    }
    if (uploading) return;
    setUploading(true);
    try {
      const snap = await invoke<TransferQueueSnapshot | null>(
        "fs_pick_and_enqueue_local_folders",
        {
          targetDir,
          conflictPolicy: preferencesRef.current.default_conflict_policy,
        }
      );
      if (snap) {
        if (targetDir !== "/" && !targetDir.startsWith("/local") && !targetDir.startsWith("/computer")) {
          rememberIngestTarget("video_url", targetDir);
        }
        setBasketExpanded(true);
        showToast("已将所选本地文件夹递归加入高速流式上传队列");
      }
    } catch (err) {
      showToast(`选择文件夹上传失败: ${String(err)}`);
    } finally {
      setUploading(false);
    }
  };

  const encodeUint8ToBase64 = (bytes: Uint8Array): string => {
    let binary = "";
    const step = 0x8000;
    for (let i = 0; i < bytes.length; i += step) {
      binary += String.fromCharCode(...bytes.subarray(i, i + step));
    }
    return btoa(binary);
  };

  const handleFileInputChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const fileList = e.target.files;
    if (!fileList || fileList.length === 0) return;
    const selectedFiles = Array.from(fileList);
    e.target.value = "";

    const targetDir = normalizeDirKey(currentPathRef.current);
    if (targetDir === "/" || basketExpandedRef.current) {
      handleAddLocalFilesToStaging(selectedFiles);
      return;
    }

    // Android / Web 分块 ReadableStream 流式直传（严禁调用 file.arrayBuffer() 一次性读入内存！）
    const CHUNK_BYTES = 2 * 1024 * 1024;
    setUploading(true);
    try {
      for (const file of selectedFiles) {
        const startRes = await invoke<WebStreamStartResult>(
          "staging_web_stream_start",
          {
            itemId: `direct:${file.name}:${Date.now()}`,
            fileName: file.name,
            fileSize: file.size,
            dstDir: targetDir,
            conflictPolicy: preferencesRef.current.default_conflict_policy,
          }
        );
        if (startRes.skipped || !startRes.sessionId) {
          continue;
        }
        const sessionId = startRes.sessionId;
        try {
          const reader = file.stream().getReader();
          const pending = new Uint8Array(CHUNK_BYTES);
          let pendingLen = 0;

          while (true) {
            const { done, value } = await reader.read();
            if (done) break;
            if (!value || value.byteLength === 0) continue;

            let offset = 0;
            while (offset < value.byteLength) {
              const space = CHUNK_BYTES - pendingLen;
              const take = Math.min(space, value.byteLength - offset);
              pending.set(value.subarray(offset, offset + take), pendingLen);
              pendingLen += take;
              offset += take;

              if (pendingLen >= CHUNK_BYTES) {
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

          const out = await invoke<{ state: string; error: string | null }>(
            "staging_web_stream_finish",
            { sessionId }
          );
          if (out.state === "failed") {
            throw new Error(out.error || "流式上传失败");
          }
        } catch (innerErr) {
          await invoke("staging_web_stream_abort", { sessionId }).catch(
            () => {}
          );
          throw innerErr;
        }
      }
      invalidateDirectoryCache(targetDir);
      if (targetDir !== "/" && !targetDir.startsWith("/local") && !targetDir.startsWith("/computer")) {
        rememberIngestTarget("video_url", targetDir);
      }
      await loadDirectory(targetDir, true);
      recordSavedFiles(
        selectedFiles.map((f) => ({
          full_path: targetDir === "/" ? `/${f.name}` : `${targetDir}/${f.name}`,
          name: f.name,
          size: f.size,
        })),
        "uploaded"
      );
      showToast(`已成功流式上传 ${selectedFiles.length} 个文件至 ${targetDir}`);
    } catch (err) {
      showToast(`上传失败: ${String(err)}`);
    } finally {
      setUploading(false);
    }
  };

  // ==================== 排序切换与持久化记忆 ====================
  const persistSortPreference = useCallback(
    async (nextSortBy: FileSortBy, nextSortOrder: FileSortOrder) => {
      const nextPrefs: UserPreferences = {
        ...preferencesRef.current,
        file_sort_by: nextSortBy,
        file_sort_order: nextSortOrder,
      };
      setEngineStatus((prev) =>
        prev ? { ...prev, preferences: nextPrefs } : prev
      );
      try {
        const snap = await invoke<EngineStatusSnapshot>("update_user_preferences", {
          preferences: nextPrefs,
        });
        setEngineStatus(snap);
      } catch {
        // 偶发落盘失败不阻塞前端实时排序体验
      }
    },
    []
  );

  const handleCycleSortField = useCallback(() => {
    const cur = preferencesRef.current.file_sort_by;
    const idx = SORT_FIELD_CYCLE.indexOf(cur);
    const nextField = SORT_FIELD_CYCLE[(idx + 1) % SORT_FIELD_CYCLE.length];
    // 切换到大小或修改时间时默认降序（最新/最大在前）更符合直觉，切回名称默认升序
    const suggestedOrder: FileSortOrder =
      nextField === "name" ? "asc" : "desc";
    void persistSortPreference(nextField, suggestedOrder);
  }, [persistSortPreference]);

  const handleToggleSortOrder = useCallback(() => {
    const cur = preferencesRef.current;
    const nextOrder: FileSortOrder =
      cur.file_sort_order === "asc" ? "desc" : "asc";
    void persistSortPreference(cur.file_sort_by, nextOrder);
  }, [persistSortPreference]);

  const handleSortColumn = useCallback(
    (field: FileSortBy) => {
      const cur = preferencesRef.current;
      if (cur.file_sort_by === field) {
        const nextOrder: FileSortOrder =
          cur.file_sort_order === "asc" ? "desc" : "asc";
        void persistSortPreference(field, nextOrder);
      } else {
        const suggestedOrder: FileSortOrder = field === "name" ? "asc" : "desc";
        void persistSortPreference(field, suggestedOrder);
      }
    },
    [persistSortPreference]
  );

  const handleConfirmMkdir = async () => {
    const trimmed = mkdirName.trim();
    if (!trimmed) return;
    const full = currentPath === "/" ? `/${trimmed}` : `${currentPath}/${trimmed}`;
    try {
      await invoke("fs_create_dir", { fullPath: full });
      invalidateDirectoryCache(currentPath);
      if (currentPath !== "/" && !currentPath.startsWith("/local") && !currentPath.startsWith("/computer")) {
        rememberIngestTarget("video_url", full);
      }
      setMkdirModalOpen(false);
      setMkdirName("");
      showToast(`已新建「${trimmed}」`);
      await loadDirectory(currentPath, true);
    } catch (err) {
      showToast(String(err));
    }
  };

  const handleConfirmRename = async () => {
    if (!renameTarget || !renameValue.trim()) return;
    try {
      await invoke("fs_rename_item", {
        srcFullPath: renameTarget.full_path,
        newName: renameValue.trim(),
      });
      invalidateDirectoryCache(currentPath);
      if (renameTarget.is_dir) {
        invalidateDirectoryCache(renameTarget.full_path);
      }
      setRenameTarget(null);
      showToast("重命名成功");
      await loadDirectory(currentPath, true);
    } catch (err) {
      showToast(String(err));
    }
  };

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return;
    const targetSnapshot = deleteTarget;
    const lastSlash = targetSnapshot.full_path.lastIndexOf("/");
    const parentDir = lastSlash <= 0 ? "/" : targetSnapshot.full_path.slice(0, lastSlash);
    try {
      await invoke("fs_remove_items", {
        parentDir,
        names: [targetSnapshot.name],
      });
      invalidateDirectoryCache(parentDir);
      invalidateDirectoryCache(currentPath);
      if (targetSnapshot.is_dir) {
        invalidateDirectoryCache(targetSnapshot.full_path);
      } else {
        void removeRecentItem(targetSnapshot.full_path);
      }
      triggerHaptic("success");
      setDeleteTarget(null);
      showToast(`已删除「${targetSnapshot.name}」`);
      await loadDirectory(currentPath, true);
    } catch (err) {
      setDeleteTarget(null);
      invalidateDirectoryCache(parentDir);
      invalidateDirectoryCache(currentPath);
      if (targetSnapshot.is_dir) {
        invalidateDirectoryCache(targetSnapshot.full_path);
      }
      showToast(String(err));
      await loadDirectory(currentPath, true);
    }
  };

  const videoPrefetchCooldownRef = useRef<Map<string, number>>(new Map());
  const handlePrefetchVideo = useCallback((fullPath: string) => {
    const clean = normalizeDirKey(fullPath);
    if (!clean || clean === "/") return;
    const now = Date.now();
    const map = videoPrefetchCooldownRef.current;
    const last = map.get(clean);
    if (last && now - last < 20_000) return;
    if (map.size > 80) {
      map.clear();
    }
    map.set(clean, now);
    void invoke("fs_prefetch_video", { fullPath: clean }).catch(() => {});
  }, []);

  const handleOpenOrPreview = useCallback(
    (entry: FsEntry) => {
      if (entry.is_dir) {
        navigateTo(entry.full_path);
      } else {
        setPreviewEntry(entry);
      }
    },
    [navigateTo]
  );

  // ==================== 中转篮与多选批量操作处理 ====================
  const isTopDriveMountEntry = useCallback(
    (entry: FsEntry) =>
      (currentPath === "/" || currentPath === "/local") &&
      drives.some(
        (d) => d.mount_path.toLowerCase() === entry.full_path.toLowerCase()
      ),
    [currentPath, drives]
  );

  const basketPathSet = useMemo(
    () =>
      new Set(
        stagingItems
          .filter((b): b is CloudStagingItem => b.kind === "vfs")
          .map((b) => b.fullPath)
      ),
    [stagingItems]
  );

  const handleAddCloudEntryOnly = useCallback(
    (entry: FsEntry) => {
      const built = buildCloudStagingItem(entry, drives);
      if (!built) {
        showToast("请先进入网盘内部，再拣选文件或文件夹");
        return;
      }
      setStagingItems((prev) => {
        if (prev.some((p) => p.id === built.id)) return prev;
        return [...prev, built];
      });
    },
    [drives, showToast]
  );

  const handleToggleBasketEntry = useCallback(
    (entry: FsEntry) => {
      const built = buildCloudStagingItem(entry, drives);
      if (!built) {
        showToast("请先进入网盘内部，再拣选文件或文件夹");
        return;
      }

      setStagingItems((prev) => {
        const exists = prev.some((p) => p.id === built.id);
        if (exists) {
          return prev.filter((p) => p.id !== built.id);
        }
        return [...prev, built];
      });
    },
    [drives, showToast]
  );

  const displayedItems = useMemo(() => {
    const base =
      deepSearchResults !== null
        ? deepSearchResults
        : (() => {
            const kw = searchQuery.trim().toLowerCase();
            return kw
              ? items.filter((i) => i.name.toLowerCase().includes(kw))
              : items;
          })();

    // 顶层挂载盘首页且未在深度搜索时保持网盘固定顺序，并自动隐藏「仅后台保活」的网盘
    if (currentPath === "/" && deepSearchResults === null) {
      const hiddenMounts = new Set(
        drives.filter((d) => d.show_on_home === false).map((d) => d.mount_path)
      );
      return hiddenMounts.size > 0
        ? base.filter((entry) => !hiddenMounts.has(entry.full_path))
        : base;
    }
    if (base.length <= 1) return base;

    const sortBy = preferences.file_sort_by;
    const dirMul = preferences.file_sort_order === "desc" ? -1 : 1;

    return [...base].sort((a, b) => {
      if (a.is_dir !== b.is_dir) {
        return a.is_dir ? -1 : 1;
      }
      let cmp = 0;
      if (sortBy === "size") {
        cmp = a.size - b.size;
      } else if (sortBy === "modified") {
        const ta = parseModifiedTimestamp(a.modified);
        const tb = parseModifiedTimestamp(b.modified);
        cmp = ta !== tb ? ta - tb : (a.modified || "").localeCompare(b.modified || "");
      }
      if (cmp === 0) {
        cmp = ZH_NATURAL_COLLATOR.compare(a.name, b.name);
      }
      return cmp * dirMul;
    });
  }, [
    items,
    drives,
    deepSearchResults,
    searchQuery,
    currentPath,
    preferences.file_sort_by,
    preferences.file_sort_order,
  ]);

  const currentDirEntryNames = useMemo(
    () => (currentPath === "/" ? [] : items.map((entry) => entry.name)),
    [currentPath, items]
  );

  const mountedPaths = useMemo(
    () => drives.map((d) => d.mount_path).filter(Boolean),
    [drives]
  );

  const selectableItems = useMemo(
    () => displayedItems.filter((entry) => !isTopDriveMountEntry(entry)),
    [displayedItems, isTopDriveMountEntry]
  );

  const allVisibleSelected = useMemo(
    () =>
      selectableItems.length > 0 &&
      selectableItems.every((entry) => selectedPaths.has(entry.full_path)),
    [selectableItems, selectedPaths]
  );

  const selectedEntries = useMemo(() => {
    if (selectedPaths.size === 0) return [] as FsEntry[];
    const lookup = new Map<string, FsEntry>();
    for (const it of items) lookup.set(it.full_path, it);
    if (deepSearchResults) {
      for (const it of deepSearchResults) lookup.set(it.full_path, it);
    }
    const list: FsEntry[] = [];
    for (const p of selectedPaths) {
      const found = lookup.get(p);
      if (found && !isTopDriveMountEntry(found)) {
        list.push(found);
      }
    }
    return list;
  }, [selectedPaths, items, deepSearchResults, isTopDriveMountEntry]);

  const handleToggleSelectEntry = useCallback(
    (entry: FsEntry) => {
      if (isTopDriveMountEntry(entry)) return;
      setSelectedPaths((prev) => {
        const next = new Set(prev);
        if (next.has(entry.full_path)) {
          next.delete(entry.full_path);
        } else {
          next.add(entry.full_path);
        }
        return next;
      });
    },
    [isTopDriveMountEntry]
  );

  const handleToggleSelectAllVisible = useCallback(() => {
    if (selectableItems.length === 0) return;
    if (allVisibleSelected) {
      setSelectedPaths(new Set());
    } else {
      setSelectedPaths(new Set(selectableItems.map((i) => i.full_path)));
    }
  }, [selectableItems, allVisibleSelected]);

  const handleBatchAddToBasket = useCallback(() => {
    if (selectedEntries.length === 0) return;
    let added = 0;
    setStagingItems((prev) => {
      const map = new Map(prev.map((i) => [i.id, i]));
      for (const entry of selectedEntries) {
        const built = buildCloudStagingItem(entry, drives);
        if (built && !map.has(built.id)) {
          map.set(built.id, built);
          added += 1;
        }
      }
      return Array.from(map.values());
    });
    setSelectionMode(false);
    setSelectedPaths(new Set());
    setBasketExpanded(true);
    showToast(
      added > 0
        ? `已将 ${added} 个选中项目加入中转栏`
        : "所选项目已在底部中转栏内"
    );
  }, [drives, selectedEntries, showToast]);

  const handleConfirmBatchDelete = async () => {
    if (selectedEntries.length === 0 || batchDeleting) return;
    setBatchDeleting(true);
    const grouped = new Map<string, { names: string[]; dirs: string[] }>();
    for (const entry of selectedEntries) {
      const lastSlash = entry.full_path.lastIndexOf("/");
      const parentDir =
        lastSlash <= 0 ? "/" : entry.full_path.slice(0, lastSlash);
      const bucket = grouped.get(parentDir) ?? { names: [], dirs: [] };
      bucket.names.push(entry.name);
      if (entry.is_dir) {
        bucket.dirs.push(entry.full_path);
      }
      grouped.set(parentDir, bucket);
    }

    try {
      const deletedSet = new Set(selectedEntries.map((e) => e.full_path));
      for (const [parentDir, bucket] of grouped.entries()) {
        await invoke("fs_remove_items", {
          parentDir,
          names: bucket.names,
        });
        invalidateDirectoryCache(parentDir);
        for (const dirPath of bucket.dirs) {
          invalidateDirectoryCache(dirPath);
        }
      }
      invalidateDirectoryCache(currentPath);
      for (const entry of selectedEntries) {
        if (!entry.is_dir) {
          void removeRecentItem(entry.full_path);
        }
      }
      triggerHaptic("success");
      setBatchDeleteConfirmOpen(false);
      setSelectionMode(false);
      setSelectedPaths(new Set());
      if (deepSearchResults !== null) {
        setDeepSearchResults((prev) =>
          prev ? prev.filter((item) => !deletedSet.has(item.full_path)) : null
        );
      }
      showToast(`已批量删除 ${selectedEntries.length} 个项目`);
      await loadDirectory(currentPath, true);
    } catch (err) {
      setBatchDeleteConfirmOpen(false);
      setSelectionMode(false);
      setSelectedPaths(new Set());
      for (const [parentDir, bucket] of grouped.entries()) {
        invalidateDirectoryCache(parentDir);
        for (const dirPath of bucket.dirs) {
          invalidateDirectoryCache(dirPath);
        }
      }
      invalidateDirectoryCache(currentPath);
      showToast(`批量删除出错: ${String(err)}`);
      await loadDirectory(currentPath, true);
    } finally {
      setBatchDeleting(false);
    }
  };

  const handleAddVisibleToBasket = () => {
    if (currentPath === "/" || displayedItems.length === 0) return;
    let added = 0;
    setStagingItems((prev) => {
      const map = new Map(prev.map((i) => [i.id, i]));
      for (const entry of displayedItems) {
        const built = buildCloudStagingItem(entry, drives);
        if (built && !map.has(built.id)) {
          map.set(built.id, built);
          added += 1;
        }
      }
      return Array.from(map.values());
    });
    if (added > 0) {
      showToast(`已将 ${added} 个项目加入中转栏`);
    } else {
      setBasketExpanded(true);
    }
  };

  const handleTransferTaskCompleted = useCallback(
    (srcParentDir: string, dstDir: string) => {
      if (srcParentDir) {
        invalidateDirectoryCache(srcParentDir);
      }
      invalidateDirectoryCache(dstDir);
      const active = normalizeDirKey(currentPathRef.current);
      if (
        (srcParentDir && active === normalizeDirKey(srcParentDir)) ||
        active === normalizeDirKey(dstDir)
      ) {
        void loadDirectory(active, true);
      }
    },
    [loadDirectory]
  );

  const handleOpenContextMenu = useCallback((x: number, y: number, entry: FsEntry) => {
    setCtxMenu({ x, y, entry });
  }, []);

  // 面包屑与顶栏标题推导（支持同类型多实例别名显示，并移除多余「全部」前缀）
  const breadcrumbs = useMemo(() => {
    if (currentPath === "/") return [] as { label: string; path: string }[];
    const cloudDrives = drives.filter((d) => isCloudMountDrive(d));
    const segs = currentPath.split("/").filter(Boolean);
    const list: { label: string; path: string }[] = [];
    let acc = "";
    for (const seg of segs) {
      acc += `/${seg}`;
      const accLower = acc.toLowerCase();
      let display = seg;
      if (accLower === "/local") {
        display = "本地";
      } else if (accLower === "/computer") {
        display = "电脑";
      } else {
        const matchedDrive = drives.find(
          (d) => d.mount_path.toLowerCase() === accLower
        );
        if (matchedDrive) {
          display = resolveDriveMenuLabel(matchedDrive, cloudDrives);
        } else if (accLower === "/aliyun") {
          display = "阿里云盘";
        } else if (accLower === "/quark") {
          display = "夸克网盘";
        } else if (accLower === "/gdrive") {
          display = "Google Drive";
        }
      }
      list.push({ label: display, path: acc });
    }
    return list;
  }, [currentPath, drives]);

  const isDriveRootOrHome =
    currentPath === "/" ||
    currentPath === "/aliyun" ||
    currentPath === "/quark" ||
    currentPath === "/gdrive" ||
    currentPath === "/local" ||
    currentPath === "/computer" ||
    drives.some(
      (d) =>
        d.mount_path.toLowerCase() === currentPath.toLowerCase() &&
        !d.mount_path.toLowerCase().startsWith("/local/")
    );

  const currentHeaderTitle = useMemo(() => {
    if (currentPath === "/") return "";
    const last = breadcrumbs[breadcrumbs.length - 1];
    return last ? last.label : "";
  }, [currentPath, breadcrumbs]);

  const handleNavigateUp = useCallback(() => {
    const cur = currentPathRef.current;
    const idx = cur.lastIndexOf("/");
    navigateTo(idx <= 0 ? "/" : cur.slice(0, idx));
  }, [navigateTo]);

  const standbyDrivePathSet = useMemo(() => {
    const set = new Set<string>();
    for (const mp of engineStatus?.standby_drives ?? []) {
      if (mp) set.add(mp.toLowerCase());
    }
    return set;
  }, [engineStatus?.standby_drives]);

  // 菜单严格遵循用户拖拽排序后的 `drives` 顺序，原生支持同类型多实例（如 3 个 Google Drive）
  const visibleDriveTabs = useMemo<DriveNavTabItem[]>(() => {
    const tabs: DriveNavTabItem[] = [
      { key: "all", label: "首页", mobileLabel: "首页", rootPath: "/" },
    ];
    const cloudDrives = drives.filter((d) => isCloudMountDrive(d));
    const emittedPaths = new Set<string>();

    for (const d of cloudDrives) {
      if (d.show_on_home === false) continue;
      const lowerPath = d.mount_path.toLowerCase();
      const isStandbyGdrive =
        d.kind === "gdrive" &&
        (standbyDrivePathSet.has(lowerPath) ||
          (d.disabled && (d.status_message || d.status || "").includes("待机")));
      if (d.disabled && !isStandbyGdrive) {
        continue;
      }
      emittedPaths.add(lowerPath);
      const label = resolveDriveMenuLabel(d, cloudDrives);
      const mobileLabel =
        d.kind === "gdrive" && label === "Google Drive"
          ? "Google"
          : isCoreDriveBrand(d.kind) && label === DRIVE_META[d.kind].label
            ? DRIVE_META[d.kind].shortLabel
            : label.slice(0, 8);
      tabs.push({
        key: d.mount_path,
        label,
        mobileLabel,
        rootPath: d.mount_path,
        driveKind: d.kind,
      });
    }

    // 兜底：若冷启动瞬间存在待机保护中的 Google Drive 尚未出现在 drives 列表
    for (const rawStandby of engineStatus?.standby_drives ?? []) {
      const lower = rawStandby.toLowerCase();
      if (!lower || emittedPaths.has(lower)) continue;
      const isGdrivePath =
        lower === "/gdrive" ||
        lower.startsWith("/gdrive-") ||
        lower.startsWith("/gdrive_");
      if (!isGdrivePath) continue;
      emittedPaths.add(lower);
      const suffix = rawStandby.replace(/^\/gdrive[-_]?/i, "");
      const label = suffix ? `Google Drive ${suffix}` : "Google Drive";
      tabs.push({
        key: rawStandby,
        label,
        mobileLabel: suffix ? `Google ${suffix}` : "Google",
        rootPath: rawStandby,
        driveKind: "gdrive",
      });
    }

    return tabs;
  }, [drives, standbyDrivePathSet, engineStatus?.standby_drives]);

  const foundTabIdx = visibleDriveTabs.findIndex(
    (t) => t.key.toLowerCase() === activeTab.toLowerCase()
  );
  const activeTabIndex = foundTabIdx >= 0 ? foundTabIdx : 0;
  const gdriveOk = engineStatus?.google_drive.reachable ?? false;
  const hasConfiguredGdrive =
    drives.some((d) => d.kind === "gdrive") ||
    (engineStatus?.standby_drives?.length ?? 0) > 0;

  const activeDriveEntry = useMemo(
    () =>
      drives.find(
        (d) =>
          d.mount_path.toLowerCase() === activeTab.toLowerCase() ||
          (isCoreDriveBrand(activeTab) && d.kind === activeTab)
      ),
    [drives, activeTab]
  );

  const gdriveStandby = useMemo(() => {
    const activeLower = activeTab.toLowerCase();
    const isActiveGdrive =
      activeLower === "gdrive" ||
      activeDriveEntry?.kind === "gdrive" ||
      standbyDrivePathSet.has(activeLower);
    if (!isActiveGdrive) return false;
    if (activeDriveEntry) {
      return activeDriveEntry.disabled && hasConfiguredGdrive;
    }
    return hasConfiguredGdrive && !drives.some((d) => d.kind === "gdrive" && !d.disabled);
  }, [activeTab, activeDriveEntry, standbyDrivePathSet, hasConfiguredGdrive, drives]);

  const unmountedBrand: CoreDriveBrand | null =
    isCoreDriveBrand(activeTab) &&
    !gdriveStandby &&
    !drives.some((d) => d.kind === activeTab && !d.disabled)
      ? activeTab
      : null;

  const hasSubLocalMounts = drives.some(
    (d) => !d.disabled && d.mount_path.toLowerCase().startsWith("/local/")
  );
  const isLegacySingleLocalRoot =
    !isAndroidApp &&
    !hasSubLocalMounts &&
    drives.some(
      (d) => !d.disabled && d.mount_path.toLowerCase() === "/local"
    );
  const isVirtualLocalRoot =
    !isAndroidApp && currentPath === "/local" && hasSubLocalMounts;
  const isLocalMounted =
    hasSubLocalMounts ||
    drives.some(
      (d) =>
        (d.kind === "local" || d.mount_path.toLowerCase() === "/local") &&
        !d.disabled
    );
  const showLocalGuideCard =
    activeTab === "local" &&
    currentPath.startsWith("/local") &&
    ((isAndroidApp && !androidLocalPermGranted) || !isLocalMounted);

  const isComputerMounted = drives.some(
    (d) =>
      (d.kind === "computer" || d.mount_path.toLowerCase() === "/computer") &&
      !d.disabled &&
      d.status === "work"
  );
  const showComputerOverlayCard =
    isAndroidApp &&
    activeTab === "computer" &&
    currentPath.startsWith("/computer") &&
    (computerConnecting || !isComputerMounted || Boolean(computerError));

  // 严苛防误闪条件：仅在后端引擎已确认就绪且确实零已配网盘、零待机盘、零缓存目录项时展示新手引导
  const showWelcomeOnboarding =
    currentPath === "/" &&
    drives.length === 0 &&
    items.length === 0 &&
    !loadingDir &&
    engineStatus?.state === "running" &&
    (engineStatus?.mounted_storages_count ?? 0) === 0 &&
    (engineStatus?.standby_drives?.length ?? 0) === 0;

  // 全局效率快捷键：Ctrl/Cmd+K 聚焦搜索 · Esc 退出多选/清搜索 · Backspace 返回上级
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const isEditing =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (window.innerWidth >= 1024) {
          setDesktopSearchOpen(true);
          setTimeout(() => {
            desktopSearchInputRef.current?.focus();
            desktopSearchInputRef.current?.select();
          }, 40);
        } else {
          setMobileSearchOpen(true);
          setTimeout(() => mobileSearchInputRef.current?.focus(), 60);
        }
        return;
      }

      if (
        (e.ctrlKey || e.metaKey) &&
        !e.shiftKey &&
        !e.altKey &&
        e.key.toLowerCase() === "b" &&
        window.innerWidth >= 1024 &&
        !isEditing
      ) {
        e.preventDefault();
        handleToggleDesktopSidebar();
        return;
      }

      if (e.key === "Escape") {
        if (selectionMode) {
          setSelectionMode(false);
          setSelectedPaths(new Set());
        } else if (searchQuery || deepSearchResults !== null || desktopSearchOpen) {
          setSearchQuery("");
          setDeepSearchResults(null);
          setDesktopSearchOpen(false);
          setMobileSearchOpen(false);
        }
        return;
      }

      if (
        e.key === "Backspace" &&
        !isEditing &&
        !getOverlaySnapshot().settingsOpen &&
        !getOverlaySnapshot().rightDrawerOpen &&
        !syncModalOpen &&
        !ingestModalOpen &&
        !previewEntry &&
        !mkdirModalOpen &&
        !renameTarget &&
        !deleteTarget &&
        !batchDeleteConfirmOpen &&
        !infoTarget &&
        !isDriveRootOrHome
      ) {
        e.preventDefault();
        const idx = currentPathRef.current.lastIndexOf("/");
        navigateTo(idx <= 0 ? "/" : currentPathRef.current.slice(0, idx));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    selectionMode,
    searchQuery,
    desktopSearchOpen,
    deepSearchResults,
    syncModalOpen,
    ingestModalOpen,
    previewEntry,
    handleToggleDesktopSidebar,
    mkdirModalOpen,
    renameTarget,
    deleteTarget,
    batchDeleteConfirmOpen,
    infoTarget,
    isDriveRootOrHome,
    navigateTo,
  ]);

  const showHomeWorkspace = !shelf &&
    currentPath === "/" &&
    deepSearchResults === null &&
    !searchQuery.trim() &&
    !showWelcomeOnboarding &&
    (drives.length > 0 ||
      (engineStatus?.mounted_storages_count ?? 0) > 0 ||
      (engineStatus?.standby_drives?.length ?? 0) > 0);

  const anyModalOrBlockingOverlayOpen = Boolean(
    basketExpanded ||
      selectionMode ||
      syncModalOpen ||
      ingestModalOpen ||
      previewEntry ||
      mkdirModalOpen ||
      renameTarget ||
      deleteTarget ||
      batchDeleteConfirmOpen ||
      infoTarget ||
      ctxMenu
  );

  // 稳定化高频事件回调，配合 memo 子组件隔离重渲染
  const handleToggleBasket = useCallback(() => setBasketExpanded((v) => !v), []);
  const handleToggleBasketExpand = useCallback(
    (next?: boolean) =>
      setBasketExpanded((prev) => (typeof next === "boolean" ? next : !prev)),
    []
  );
  const handleOpenIngest = useCallback(() => setIngestModalOpen(true), []);
  const handleOpenSync = useCallback(() => setSyncModalOpen(true), []);
  const handleOpenMkdir = useCallback(() => {
    setMkdirName("");
    setMkdirModalOpen(true);
  }, []);
  const handleSearchQueryChange = useCallback((val: string) => {
    setSearchQuery(val);
    if (!val.trim()) setDeepSearchResults(null);
  }, []);
  const handleClearSearch = useCallback(() => {
    setSearchQuery("");
    setDeepSearchResults(null);
  }, []);
  const handleOpenDesktopSearch = useCallback(() => {
    setDesktopSearchOpen(true);
    setTimeout(() => {
      desktopSearchInputRef.current?.focus();
      desktopSearchInputRef.current?.select();
    }, 35);
  }, []);
  const handleCloseDesktopSearch = useCallback(() => {
    setDesktopSearchOpen(false);
  }, []);
  const handleToggleMobileSearch = useCallback(() => {
    setMobileSearchOpen((v) => {
      const next = !v;
      if (next) {
        setTimeout(() => mobileSearchInputRef.current?.focus(), 50);
      } else {
        setSearchQuery("");
        setDeepSearchResults(null);
      }
      return next;
    });
  }, []);
  const handleCloseMobileSearch = useCallback(() => {
    setMobileSearchOpen(false);
    setSearchQuery("");
    setDeepSearchResults(null);
  }, []);
  const handleToggleSelectionMode = useCallback(() => {
    setSelectionMode((prev) => {
      const next = !prev;
      if (!next) setSelectedPaths(new Set());
      return next;
    });
  }, []);
  const handleToggleViewMode = useCallback(
    (next?: "list" | "grid") =>
      setViewMode((m) => next ?? (m === "list" ? "grid" : "list")),
    []
  );
  const handleSettingsStatusUpdated = useCallback(
    (snap: EngineStatusSnapshot) => {
      setEngineStatus(snap);
      syncInkFromSnapshot(snap);
    },
    [syncInkFromSnapshot]
  );
  const handleDevicesChanged = useCallback(async () => {
    invalidateDirectoryCache();
    const [list] = await Promise.all([loadDrives(), refreshDeviceBridgeMeta()]);
    const computerReady = list.some(
      (d) =>
        (d.kind === "computer" || d.mount_path.toLowerCase() === "/computer") &&
        !d.disabled &&
        d.status === "work"
    );
    if (computerReady) {
      setComputerError(null);
    }
    const cur = currentPathRef.current;
    if (cur.startsWith("/local") || cur.startsWith("/computer")) {
      void loadDirectory(cur, true);
    }
  }, [loadDrives, refreshDeviceBridgeMeta, loadDirectory]);
  const handleDriveRenamed = useCallback(
    (oldMountPath: string, newMountPath: string) => {
      invalidateDirectoryCache();
      renameLibraryMountPrefix(oldMountPath, newMountPath);
      const oldClean = normalizeDirKey(oldMountPath);
      const newClean = normalizeDirKey(newMountPath);
      const cur = normalizeDirKey(currentPathRef.current);
      if (
        cur.toLowerCase() === oldClean.toLowerCase() ||
        cur.toLowerCase().startsWith(`${oldClean.toLowerCase()}/`)
      ) {
        const nextPath = `${newClean}${cur.slice(oldClean.length)}`;
        void loadDirectory(nextPath, true);
      } else if (cur === "/") {
        void loadDirectory("/", true);
      }
    },
    [loadDirectory]
  );
  const handleRemoveStagingItem = useCallback(
    (id: string) => setStagingItems((prev) => prev.filter((p) => p.id !== id)),
    []
  );
  const handleClearStaging = useCallback(() => setStagingItems([]), []);
  const handleRefreshDirFromFab = useCallback(
    () => navigateTo(currentPathRef.current, true),
    [navigateTo]
  );
  const handleOpenDriveSettings = useCallback(
    () => openSettingsModal("drives"),
    []
  );
  const handleOpenSyncFromSettings = useCallback(
    (tab?: "scan" | "generate") => {
      setSyncInitial(tab);
      handleOpenSync();
    },
    [handleOpenSync]
  );
  const handleMountedDrive = useCallback(
    async (mounted: MountedDriveSummary) => {
      invalidateDirectoryCache();
      const list = await loadDrives();
      closeSettingsModal();
      if (mounted.show_on_home !== false) {
        navigateTo(mounted.mount_path, true);
      } else if (list.length > 0) {
        await loadDirectory(currentPathRef.current, true);
      }
    },
    [loadDrives, navigateTo, loadDirectory]
  );
  const handleDrivesChanged = useCallback(
    async (next: MountedDriveSummary[]) => {
      invalidateDirectoryCache();
      setDrives(next);
      writePersistedDrivesSnapshot(next);
      const cur = currentPathRef.current;
      if (cur !== "/" && !cur.startsWith("/local") && !cur.startsWith("/computer")) {
        const stillMounted = next.some(
          (d) =>
            !d.disabled &&
            (cur.toLowerCase() === d.mount_path.toLowerCase() ||
              cur.toLowerCase().startsWith(`${d.mount_path.toLowerCase()}/`))
        );
        if (!stillMounted) {
          navigateTo("/", true);
          return;
        }
      }
      await loadDirectory(cur, true);
    },
    [loadDirectory, navigateTo]
  );

  /** 长按拖拽网盘排序：先乐观更新实现 0ms 跟手反馈，再调用后端持久化 `drive_order` */
  const handleReorderDrives = useCallback(
    async (orderedMountPaths: string[]) => {
      const rank = new Map<string, number>();
      orderedMountPaths.forEach((mp, idx) => {
        rank.set(mp.toLowerCase(), idx);
      });

      const applyLocalOrder = (list: MountedDriveSummary[]): MountedDriveSummary[] => {
        const cloud: MountedDriveSummary[] = [];
        const nonCloud: MountedDriveSummary[] = [];
        for (const d of list) {
          if (isCloudMountDrive(d)) cloud.push(d);
          else nonCloud.push(d);
        }
        cloud.sort((a, b) => {
          const ra = rank.get(a.mount_path.toLowerCase()) ?? Number.MAX_SAFE_INTEGER;
          const rb = rank.get(b.mount_path.toLowerCase()) ?? Number.MAX_SAFE_INTEGER;
          if (ra !== rb) return ra - rb;
          return 0;
        });
        return [...cloud, ...nonCloud];
      };

      setDrives((prev) => {
        const next = applyLocalOrder(prev);
        writePersistedDrivesSnapshot(next);
        return next;
      });

      try {
        const persisted = await invoke<MountedDriveSummary[]>("reorder_drives", {
          mountPaths: orderedMountPaths,
        });
        setDrives(persisted);
        writePersistedDrivesSnapshot(persisted);
      } catch (err) {
        showToast(`保存网盘排序失败：${String(err)}`);
        await loadDrives();
      }
    },
    [loadDrives, showToast]
  );

  // ==================== 120Hz 原生感下拉刷新同步（Android 触屏 + Windows 鼠标顶拉） ====================
  const PULL_THRESHOLD = 56;
  const PULL_MAX = 82;
  const [pullOffset, setPullOffset] = useState(0);
  const [pullRefreshing, setPullRefreshing] = useState(false);
  const pullRefreshingRef = useRef(false);
  const pullOffsetRef = useRef(0);
  const pullHapticFiredRef = useRef(false);

  const handlePullToRefresh = useCallback(async () => {
    if (pullRefreshingRef.current) return;
    pullRefreshingRef.current = true;
    setPullRefreshing(true);
    setPullOffset(44);
    triggerHaptic("medium");
    try {
      const curPath = currentPathRef.current;
      const inHome = showHomeWorkspace || !!shelf;
      let message = "已刷新文件夹";
      const probePromise = invoke<EngineStatusSnapshot>("refresh_network_probe")
        .then((snap) => setEngineStatus(snap))
        .catch(() => {});

      if (inHome) {
        await Promise.all([
          refreshTogether().then(report => { message = report.summaryText || "已刷新网盘记录"; }),
          loadDrives(),
          refreshDeviceBridgeMeta(),
          probePromise,
        ]);
      } else {
        invalidateDirectoryCache(curPath);
        await Promise.all([
          loadDirectory(curPath, true),
          loadDrives(),
          probePromise,
        ]);
      }
      showToast(message);
    } catch (err) {
      showToast(`刷新失败：${String(err)}`);
    } finally {
      pullRefreshingRef.current = false;
      setPullRefreshing(false);
      pullOffsetRef.current = 0;
      setPullOffset(0);
    }
  }, [
    showHomeWorkspace,
    shelf,
    loadDrives,
    refreshDeviceBridgeMeta,
    loadDirectory,
    showToast,
  ]);

  useEffect(() => {
    const el = mainScrollEl;
    if (!el) return;

    let active = false;
    let pointerMode: "touch" | "mouse" | null = null;
    let startX = 0;
    let startY = 0;

    const isInteractiveTarget = (target: EventTarget | null) => {
      if (!(target instanceof HTMLElement)) return false;
      return Boolean(
        target.closest(
          "input, textarea, select, button, a, [contenteditable='true'], [draggable='true']"
        )
      );
    };

    const startPull = (
      mode: "touch" | "mouse",
      x: number,
      y: number,
      target: EventTarget | null
    ) => {
      if (pullRefreshingRef.current || el.scrollTop > 1) return;
      if (mode === "mouse" && isInteractiveTarget(target)) return;
      active = true;
      pointerMode = mode;
      startX = x;
      startY = y;
      pullHapticFiredRef.current = false;
    };

    const movePull = (x: number, y: number, cancelableEvent?: Event) => {
      if (!active || pullRefreshingRef.current) return;
      if (el.scrollTop > 1) {
        active = false;
        if (pullOffsetRef.current > 0) {
          pullOffsetRef.current = 0;
          setPullOffset(0);
        }
        return;
      }
      const dy = y - startY;
      const dx = x - startX;
      if (dy <= 6) {
        if (pullOffsetRef.current > 0) {
          pullOffsetRef.current = 0;
          setPullOffset(0);
        }
        return;
      }
      if (Math.abs(dx) > dy * 0.85 && pullOffsetRef.current === 0) {
        active = false;
        return;
      }
      // 柔和阻尼曲线
      const damped = Math.min(PULL_MAX, (dy - 6) * 0.48);
      if (damped > 8 && cancelableEvent?.cancelable) {
        cancelableEvent.preventDefault();
      }
      if (damped >= PULL_THRESHOLD && !pullHapticFiredRef.current) {
        pullHapticFiredRef.current = true;
        triggerHaptic("light");
      } else if (damped < PULL_THRESHOLD) {
        pullHapticFiredRef.current = false;
      }
      pullOffsetRef.current = damped;
      setPullOffset(damped);
    };

    const endPull = () => {
      if (!active) return;
      active = false;
      pointerMode = null;
      const dist = pullOffsetRef.current;
      if (dist >= PULL_THRESHOLD) {
        void handlePullToRefresh();
      } else if (dist > 0) {
        pullOffsetRef.current = 0;
        setPullOffset(0);
      }
    };

    const onTouchStart = (e: TouchEvent) => {
      if (e.touches.length !== 1) return;
      startPull("touch", e.touches[0].clientX, e.touches[0].clientY, e.target);
    };
    const onTouchMove = (e: TouchEvent) => {
      if (pointerMode !== "touch" || e.touches.length !== 1) return;
      movePull(e.touches[0].clientX, e.touches[0].clientY, e);
    };
    const onTouchEnd = () => {
      if (pointerMode === "touch") endPull();
    };
    const onPointerDown = (e: PointerEvent) => {
      if (e.pointerType !== "mouse" || e.button !== 0) return;
      startPull("mouse", e.clientX, e.clientY, e.target);
    };
    const onPointerMove = (e: PointerEvent) => {
      if (pointerMode !== "mouse") return;
      movePull(e.clientX, e.clientY);
    };
    const onPointerUp = () => {
      if (pointerMode === "mouse") endPull();
    };

    el.addEventListener("touchstart", onTouchStart, { passive: true });
    el.addEventListener("touchmove", onTouchMove, { passive: false });
    el.addEventListener("touchend", onTouchEnd, { passive: true });
    el.addEventListener("touchcancel", onTouchEnd, { passive: true });
    el.addEventListener("pointerdown", onPointerDown, { passive: true });
    window.addEventListener("pointermove", onPointerMove, { passive: true });
    window.addEventListener("pointerup", onPointerUp, { passive: true });
    window.addEventListener("pointercancel", onPointerUp, { passive: true });

    return () => {
      el.removeEventListener("touchstart", onTouchStart);
      el.removeEventListener("touchmove", onTouchMove);
      el.removeEventListener("touchend", onTouchEnd);
      el.removeEventListener("touchcancel", onTouchEnd);
      el.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerUp);
    };
  }, [mainScrollEl, handlePullToRefresh]);


  return (
    <div
      ref={appRootRef}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          startDesktopWindowDragIfBlank(e);
        }
      }}
      onDoubleClick={(e) => {
        if (e.target === e.currentTarget) {
          toggleDesktopWindowMaximizeIfBlank(e);
        }
      }}
      style={
        {
          "--cg-sidebar-width": `${desktopSidebarWidth}px`,
          "--cg-sidebar-offset": desktopSidebarCollapsed
            ? "0px"
            : `${desktopSidebarWidth}px`,
        } as React.CSSProperties
      }
      className={`cg-canvas-bg cg-text cg-safe-shell relative flex h-full w-full overflow-hidden lg:transition-[padding] lg:duration-[280ms] lg:ease-[cubic-bezier(0.22,1.04,0.36,1)] ${
        desktopSidebarCollapsed ? "cg-safe-shell-collapsed" : ""
      }`}
    >
      <AmbientBackground />

      {/* 隐藏通用文件上传选择器 */}
      <input
        ref={fileInputRef}
        type="file"
        multiple
        className="hidden"
        onChange={handleFileInputChange}
      />

      {/* ==================== 桌面端：左侧无界光学导轨（支持自由拖拽调节宽度 >= lg） ==================== */}
      <DesktopSidebar
        visibleDriveTabs={visibleDriveTabs}
        activeTab={activeTab}
        drives={drives}
        engineStatus={engineStatus}
        probingVpn={probingVpn}
        gdriveOk={gdriveOk}
        hasConfiguredGdrive={hasConfiguredGdrive}
        isAndroidApp={isAndroidApp}
        localPermissionGranted={androidLocalPermGranted}
        computerConfigured={computerConfigured}
        stagingCount={stagingItems.length}
        collapsed={desktopSidebarCollapsed}
        sidebarWidth={desktopSidebarWidth}
        onPreviewSidebarWidth={handlePreviewSidebarWidth}
        onCommitSidebarWidth={handleCommitSidebarWidth}
        onResetSidebarWidth={handleResetSidebarWidth}
        onToggleCollapse={handleToggleDesktopSidebar}
        onSelectDriveTab={handleSelectDriveTab}
        onReorderDrives={handleReorderDrives}
        onPrefetchDir={prefetchDirectory}
        onOpenSettings={openSettingsModal}
        onOpenDriveSettings={handleOpenDriveSettings}
        onToggleBasket={handleToggleBasket}
        onRefreshProbe={handleRefreshProbe}
      />

      {/* ==================== 右侧：水滴微晶悬浮主舞台 (Floating Inset Stage) ==================== */}
      <div className="cg-floating-stage relative z-10 flex min-w-0 flex-1 flex-col overflow-hidden lg:rounded-[26px]">
        <WorkspaceHeader
          currentPath={shelf ? "/" : currentPath}
          currentHeaderTitle={shelf ?? currentHeaderTitle}
          isDriveRootOrHome={!!shelf || isDriveRootOrHome}
          breadcrumbs={breadcrumbs}
          visibleDriveTabs={visibleDriveTabs}
          activeTab={activeTab}
          activeTabIndex={activeTabIndex}
          drives={drives}
          engineStatus={engineStatus}
          displayedCount={displayedItems.length}
          selectableCount={selectableItems.length}
          showWelcomeOnboarding={showWelcomeOnboarding}
          unmountedBrand={unmountedBrand}
          hasConfiguredGdrive={hasConfiguredGdrive}
          gdriveOk={gdriveOk}
          probingVpn={probingVpn}
          isAndroidApp={isAndroidApp}
          uploading={uploading}
          loadingDir={loadingDir}
          revalidating={revalidating}
          searching={searching}
          searchQuery={searchQuery}
          hasDeepSearch={deepSearchResults !== null}
          desktopSearchOpen={desktopSearchOpen}
          mobileSearchOpen={mobileSearchOpen}
          isVirtualLocalRoot={isVirtualLocalRoot}
          desktopSearchInputRef={desktopSearchInputRef}
          mobileSearchInputRef={mobileSearchInputRef}
          viewMode={viewMode}
          selectionMode={selectionMode}
          sortBy={preferences.file_sort_by}
          sortOrder={preferences.file_sort_order}
          onNavigateUp={handleNavigateUp}
          onNavigateTo={navigateTo}
          onPrefetchDir={prefetchDirectory}
          onSelectDriveTab={handleSelectDriveTab}
          onSearchQueryChange={handleSearchQueryChange}
          onClearSearch={handleClearSearch}
          onRunDeepSearch={handleRunDeepSearch}
          onOpenDesktopSearch={handleOpenDesktopSearch}
          onCloseDesktopSearch={handleCloseDesktopSearch}
          onToggleMobileSearch={handleToggleMobileSearch}
          onCloseMobileSearch={handleCloseMobileSearch}
          onOpenIngest={handleOpenIngest}
          onOpenSync={handleOpenSync}
          onOpenSettings={openSettingsModal}
          onOpenRightDrawer={openRightDrawer}
          desktopSidebarCollapsed={desktopSidebarCollapsed}
          onToggleDesktopSidebar={handleToggleDesktopSidebar}
          onRefreshProbe={handleRefreshProbe}
          onUploadFiles={handleTriggerUploadClick}
          onUploadFolders={handleTriggerUploadFolderClick}
          onOpenMkdir={handleOpenMkdir}
          onCycleSortField={handleCycleSortField}
          onToggleSortOrder={handleToggleSortOrder}
          onToggleSelectionMode={handleToggleSelectionMode}
          onAddVisibleToBasket={handleAddVisibleToBasket}
          onToggleViewMode={handleToggleViewMode}
        />

        {/* 主画布：120Hz 虚拟滚动文件浏览区 + 方向感知 GPU 过渡 + 下拉刷新同步 */}
        <main
          ref={setMainScrollEl}
          className={"relative flex-1 overflow-y-auto overscroll-y-contain px-3.5 sm:px-6 lg:px-7 " + (shelf ? "pt-1 pb-5" : "pt-4 pb-24 lg:pt-6 lg:pb-28")}
        >
          {/* 纯白光学液态下拉刷新胶囊（仅 GPU transform + opacity，零高斯模糊） */}
          {(pullOffset > 4 || pullRefreshing) && (
            <div
              aria-live="polite"
              style={{
                transform: `translate3d(-50%, ${Math.round(pullOffset - 26)}px, 0)`,
                opacity: pullRefreshing
                  ? 1
                  : Math.min(1, (pullOffset - 4) / 36),
                transition:
                  pullOffset === 0 || pullRefreshing
                    ? "transform 200ms cubic-bezier(0.22, 1, 0.36, 1), opacity 160ms ease"
                    : "none",
              }}
              className="liquid-glass-elevated cg-gpu-layer pointer-events-none fixed top-[calc(4rem+var(--cg-safe-top,0px))] left-1/2 z-30 flex items-center gap-2 rounded-full px-3.5 py-1.5 text-[11.5px] font-semibold"
            >
              <RefreshCw
                style={{
                  transform: pullRefreshing
                    ? undefined
                    : `rotate(${Math.round(pullOffset * 4.5)}deg)`,
                }}
                className={`cg-text h-3.5 w-3.5 ${pullRefreshing ? "animate-spin" : ""}`}
              />
              <span className="cg-text">
                {pullRefreshing
                  ? "正在刷新同步..."
                  : pullOffset >= PULL_THRESHOLD
                    ? "松开刷新同步"
                    : "下拉刷新同步"}
              </span>
            </div>
          )}

          <motion.div
            key={`${currentPath}:${deepSearchResults !== null ? "search" : "browse"}`}
            initial={{ opacity: 0.78, x: navDirection * 12 }}
            animate={{ opacity: 1, x: 0 }}
            transition={SPRING_PAGE}
            className="cg-gpu-layer mx-auto w-full max-w-[1360px]"
          >
            {/* 深度搜索结果微晶提示条 */}
            {deepSearchResults !== null && (
              <div className="cg-card-white mb-4 flex items-center justify-between gap-2 rounded-2xl px-4 py-2.5 text-xs">
                <div className="cg-text-muted flex items-center gap-2">
                  <span className="cg-ink-badge rounded-full px-2 py-0.5 text-[10px] font-semibold">
                    深度检索
                  </span>
                  <span>
                    关键词「
                    <span className="cg-text font-semibold">{searchQuery}</span>
                    」共命中{" "}
                    <span className="cg-num cg-text font-semibold">
                      {deepSearchResults.length}
                    </span>{" "}
                    项
                  </span>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    setSearchQuery("");
                    setDeepSearchResults(null);
                  }}
                  className="cg-btn-secondary rounded-xl px-3 py-1 text-[11px] font-semibold"
                >
                  退出检索
                </button>
              </div>
            )}

            {/* 多选模式：吸顶悬浮光学胶囊动作岛（仅 GPU transform + opacity） */}
            <AnimatePresence initial={false}>
              {selectionMode && currentPath !== "/" && (
                <motion.div
                  initial={{ opacity: 0, y: -8 }}
                  animate={{ opacity: 1, y: 0 }}
                  exit={{ opacity: 0, y: -8 }}
                  transition={{ duration: 0.15, ease: [0.22, 1, 0.36, 1] }}
                  className="liquid-glass-elevated sticky top-0 z-20 mb-4 flex flex-wrap items-center justify-between gap-2 rounded-2xl px-4 py-2.5 text-xs"
                >
                  <div className="flex items-center gap-2.5">
                    <span className="cg-ink-badge cg-num rounded-full px-2.5 py-1 text-[11px] font-semibold">
                      已选 {selectedEntries.length} 项
                    </span>
                    <button
                      type="button"
                      onClick={handleToggleSelectAllVisible}
                      className="cg-btn-secondary rounded-xl px-3 py-1 text-[11px] font-semibold"
                    >
                      {allVisibleSelected
                        ? "取消全选"
                        : `全选 (${selectableItems.length})`}
                    </button>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      disabled={selectedEntries.length === 0}
                      onClick={handleBatchAddToBasket}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-[11px] font-semibold disabled:opacity-40"
                    >
                      <ShoppingBasket className="h-3.5 w-3.5" />
                      <span>加入中转栏</span>
                    </button>
                    <button
                      type="button"
                      disabled={selectedEntries.length === 0}
                      onClick={() => setBatchDeleteConfirmOpen(true)}
                      className="cg-tap inline-flex items-center gap-1 rounded-xl border border-rose-200 bg-rose-50 px-3 py-1.5 text-[11px] font-semibold text-rose-600 hover:bg-rose-100 disabled:opacity-40"
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                      <span>删除</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setSelectionMode(false);
                        setSelectedPaths(new Set());
                      }}
                      className="cg-btn-ghost rounded-xl px-2.5 py-1.5 text-[11px] font-semibold"
                    >
                      完成
                    </button>
                  </div>
                </motion.div>
              )}
            </AnimatePresence>

            {/* 桌面拖拽上传提示 */}
            {dragHover && (
              <div className="liquid-glass-elevated pointer-events-none fixed inset-6 z-40 flex flex-col items-center justify-center rounded-[28px] border-2 border-dashed border-[var(--cg-ink)] lg:left-[calc(var(--cg-sidebar-offset,252px)+16px)]">
                <div className="cg-icon-lens flex h-15 w-15 items-center justify-center rounded-2xl">
                  <Upload className="cg-text h-7 w-7 animate-bounce" />
                </div>
                <div className="cg-text mt-4 text-base font-bold">
                  松开上传文件或文件夹
                </div>
                <div className="cg-text-muted mt-1 font-mono text-xs">
                  目标：{currentPath === "/" ? "中转栏" : currentPath}
                </div>
              </div>
            )}

            {/* 场景 1：首次使用引导（Pure 极简欢迎页，统一引导至「设置 → 网盘」挂载或扫码同步） */}
            {shelf ? (
              <Suspense fallback={null}>
                <LibraryPage key={shelf} drives={drives} shelf={shelf} open={handleOpenOrPreview} query={searchQuery} toast={showToast} />
              </Suspense>
            ) : showWelcomeOnboarding ? (
              <div className="mx-auto mt-10 max-w-md sm:mt-16">
                <div className="liquid-surface relative overflow-hidden rounded-[28px] p-7 text-center sm:p-9">
                  <div
                    aria-hidden="true"
                    className="liquid-refract-rim absolute inset-x-12 top-0 h-[1px]"
                  />
                  <div className="cg-icon-lens mx-auto flex h-14 w-14 items-center justify-center rounded-2xl">
                    <HardDrive className="cg-text h-6 w-6" />
                  </div>
                  <h2 className="cg-text mt-4 text-xl font-bold tracking-tight">
                    连接你的网盘空间
                  </h2>
                  <p className="cg-text-muted mt-2 text-xs leading-relaxed">
                    在「设置 → 网盘」中挂载你常用的网盘，挂载后将自动出现在菜单中；也可扫码从其他设备一键同步配置。
                  </p>

                  <div className="mt-6 flex flex-wrap items-center justify-center gap-2.5">
                    <button
                      type="button"
                      onClick={() => openSettingsModal("drives")}
                      className="cg-btn-primary inline-flex items-center gap-2 rounded-2xl px-5 py-2.5 text-xs font-semibold"
                    >
                      <Settings2 className="h-4 w-4" />
                      <span>前往设置挂载网盘</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => setSyncModalOpen(true)}
                      className="cg-btn-secondary inline-flex items-center gap-2 rounded-2xl px-4.5 py-2.5 text-xs font-semibold"
                    >
                      <QrCode className="h-4 w-4" />
                      <span>扫码同步</span>
                    </button>
                  </div>
                </div>
              </div>
            ) : showHomeWorkspace ? (
              /* 首页：最近视频 + 最近文件 */
              <HomeWorkspace
                drives={drives}
                onOpenEntry={async (entry) => {
                  const item = librarySnapshot().get(entry.full_path);
                  if (!item?.member.value) { handleOpenOrPreview(entry); return; }
                  const cached = await offlineCopy(entry,"status").catch(() => null);
                  handleOpenOrPreview({...entry,libraryOpen:true,offlinePath:cached ?? undefined});
                }}
                onNavigateDir={navigateTo}
                onPrefetchVideo={handlePrefetchVideo}
                onToast={showToast}
              />
            ) : showLocalGuideCard ? (
              /* 场景 2L：本地文件引导 */
              <div className="mx-auto mt-12 max-w-md">
                <div className="liquid-surface rounded-[28px] p-8 text-center">
                  <div className="mx-auto flex h-14 w-14 items-center justify-center rounded-2xl bg-emerald-50 text-emerald-600 ring-1 ring-emerald-500/15">
                    {isAndroidApp ? (
                      <Smartphone className="h-6 w-6" />
                    ) : (
                      <HardDrive className="h-6 w-6" />
                    )}
                  </div>
                  <h3 className="cg-text mt-4 text-base font-bold">
                    {isAndroidApp
                      ? androidLocalPermGranted
                        ? localMounting
                          ? "正在加载本地文件..."
                          : "本地访问已开启"
                        : "需要文件访问权限"
                      : "选择本地目录"}
                  </h3>
                  <p className="cg-text-muted mt-2 text-xs leading-relaxed">
                    {isAndroidApp
                      ? androidLocalPermGranted
                        ? "已取得权限，点击下方即可浏览手机文件并与网盘互传。"
                        : "开启系统「所有文件访问权限」后返回，即可浏览手机文件。"
                      : "添加本机磁盘或文件夹，即可与网盘直接互传文件。"}
                  </p>
                  <div className="mt-6 flex flex-wrap items-center justify-center gap-2.5">
                    {isAndroidApp ? (
                      !androidLocalPermGranted ? (
                        <button
                          type="button"
                          onClick={() => {
                            requestAndroidStoragePermission();
                            showToast("请在系统设置中开启所有文件访问权限后返回");
                          }}
                          className="cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold"
                        >
                          <Smartphone className="h-4 w-4" />
                          <span>去开启权限</span>
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={localMounting}
                          onClick={() => void tryMountLocalAndOpen(undefined, true)}
                          className="cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold disabled:opacity-55"
                        >
                          <RefreshCw className={`h-4 w-4 ${localMounting ? "animate-spin" : ""}`} />
                          <span>{localMounting ? "加载中..." : "刷新本机"}</span>
                        </button>
                      )
                    ) : (
                      <>
                        <button
                          type="button"
                          disabled={localMounting}
                          onClick={() => void handleMountAllLocalDrives()}
                          className="cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold disabled:opacity-55"
                        >
                          <HardDrive className="h-4 w-4" />
                          <span>{localMounting ? "添加中..." : "添加全部磁盘"}</span>
                        </button>
                        <button
                          type="button"
                          disabled={localMounting}
                          onClick={() => void handlePickAndAddLocalFolders(true)}
                          className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-2xl px-4 py-2.5 text-xs font-semibold disabled:opacity-55"
                        >
                          <FolderOpen className="h-4 w-4" />
                          <span>选择文件夹</span>
                        </button>
                      </>
                    )}
                    <button
                      type="button"
                      onClick={() => openSettingsModal("devices")}
                      className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-2xl px-4 py-2.5 text-xs font-semibold"
                    >
                      <span>设备设置</span>
                    </button>
                  </div>
                </div>
              </div>
            ) : showComputerOverlayCard ? (
              /* 场景 2C：远程电脑连接状态 */
              <div className="mx-auto mt-12 max-w-md">
                <div className="liquid-surface rounded-[28px] p-8 text-center">
                  <div className="mx-auto flex h-14 w-14 items-center justify-center rounded-2xl bg-sky-50 text-sky-600 ring-1 ring-sky-500/15">
                    {computerConnecting ? (
                      <DirectoryReadLoader variant="ring" size={24} />
                    ) : (
                      <Monitor className="h-6 w-6" />
                    )}
                  </div>
                  <h3 className="cg-text mt-4 text-base font-bold">
                    {computerConnecting
                      ? "正在连接电脑..."
                      : !computerConfigured
                        ? "未配置电脑连接"
                        : "暂未连接到电脑"}
                  </h3>
                  <p className="cg-text-muted mt-2 text-xs leading-relaxed break-all">
                    {computerConnecting
                      ? "正在建立远程连接，请稍候..."
                      : !computerConfigured
                        ? "在「设置 → 设备」中登录 Tailscale 并选择你的电脑，即可远程访问电脑文件。"
                        : computerError || "请确认电脑已开机并在电脑端开启了远程共享。"}
                  </p>
                  <div className="mt-6 flex flex-wrap items-center justify-center gap-2.5">
                    {computerConfigured && (
                      <button
                        type="button"
                        disabled={computerConnecting}
                        onClick={() => void connectComputerOnDemand()}
                        className="cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold disabled:opacity-55"
                      >
                        <RefreshCw
                          className={`h-4 w-4 ${computerConnecting ? "animate-spin" : ""}`}
                        />
                        <span>{computerConnecting ? "连接中..." : "重试连接"}</span>
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => openSettingsModal("devices")}
                      className={
                        computerConfigured
                          ? "cg-btn-secondary inline-flex items-center gap-1.5 rounded-2xl px-4 py-2.5 text-xs font-semibold"
                          : "cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold"
                      }
                    >
                      <span>{computerConfigured ? "连接设置" : "去配置"}</span>
                    </button>
                  </div>
                </div>
              </div>
            ) : gdriveStandby ? (
              /* 场景 2A：Google Drive 等待 VPN */
              <div className="mx-auto mt-12 max-w-md">
                <div className="liquid-surface rounded-[28px] p-8 text-center">
                  <div className="mx-auto flex h-13 w-13 items-center justify-center rounded-2xl bg-amber-50 text-amber-600 ring-1 ring-amber-500/20">
                    <WifiOff className="h-6 w-6" />
                  </div>
                  <h3 className="cg-text mt-4 text-base font-bold">
                    Google Drive 需要开启 VPN
                  </h3>
                  <p className="cg-text-muted mt-2 text-xs leading-relaxed">
                    未检测到可用代理，开启 VPN 后点击下方即可连接。
                  </p>
                  <div className="mt-6 flex flex-wrap items-center justify-center gap-2.5">
                    <button
                      type="button"
                      disabled={probingVpn}
                      onClick={handleRefreshProbe}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold disabled:opacity-55"
                    >
                      {probingVpn ? (
                        <GdriveAuthLoader variant="quantum" size={16} color="#FFFFFF" />
                      ) : (
                        <RefreshCw className="h-4 w-4" />
                      )}
                      <span>{probingVpn ? "检测中..." : "重新连接"}</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => openMountWizard("gdrive")}
                      className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-2xl px-4 py-2.5 text-xs font-semibold"
                    >
                      <span>管理</span>
                    </button>
                  </div>
                </div>
              </div>
            ) : unmountedBrand ? (
              /* 场景 2B：尚未连接该网盘 */
              <div className="mx-auto mt-12 max-w-sm">
                <div className="liquid-surface rounded-[28px] p-8 text-center">
                  <div className="cg-icon-lens mx-auto flex h-15 w-15 items-center justify-center rounded-2xl">
                    <DriveBrandIcon kind={unmountedBrand} size={32} />
                  </div>
                  <h3 className="cg-text mt-4 text-base font-bold">
                    尚未连接 {DRIVE_META[unmountedBrand].label}
                  </h3>
                  <p className="cg-text-muted mt-1.5 text-xs leading-relaxed">
                    {DRIVE_META[unmountedBrand].tagline}
                  </p>
                  <button
                    type="button"
                    onClick={() => openMountWizard(unmountedBrand)}
                    className="cg-btn-primary mt-5 inline-flex items-center gap-1.5 rounded-2xl px-5 py-2.5 text-xs font-semibold"
                  >
                    <Plus className="h-4 w-4" />
                    <span>去连接</span>
                  </button>
                </div>
              </div>
            ) : (loadingDir || searching) && displayedItems.length === 0 ? (
              /* 加载状态 */
              <div className="cg-text-muted flex h-72 flex-col items-center justify-center gap-3.5 text-xs">
                <DirectoryReadLoader
                  variant="waveform"
                  size={30}
                  stroke={2.5}
                  speed={1}
                  color="var(--cg-ink)"
                />
                <span className="font-medium">
                  {searching ? "搜索中..." : "加载中..."}
                </span>
              </div>
            ) : dirError && displayedItems.length === 0 ? (
              /* 错误状态 */
              <div className="mx-auto mt-10 max-w-md">
                <div className="liquid-surface space-y-3 rounded-[26px] p-7 text-center">
                  <div className="cg-text text-sm font-bold">无法打开此目录</div>
                  <p className="cg-text-muted text-xs leading-relaxed break-all">
                    {dirError}
                  </p>
                  <div className="flex justify-center gap-2.5 pt-2">
                    <button
                      type="button"
                      onClick={() => navigateTo(currentPath, true)}
                      className="cg-btn-secondary rounded-xl px-4 py-2 text-xs font-semibold"
                    >
                      重试
                    </button>
                    {activeTab !== "all" && (
                      <button
                        type="button"
                        onClick={() => openMountWizard(activeTab)}
                        className="cg-btn-primary rounded-xl px-4 py-2 text-xs font-semibold"
                      >
                        检查连接
                      </button>
                    )}
                  </div>
                </div>
              </div>
            ) : displayedItems.length === 0 && engineStatus?.state !== "running" ? (
              /* 服务启动中 */
              <div className="cg-text-muted flex h-72 flex-col items-center justify-center gap-3.5 text-xs">
                <DirectoryReadLoader
                  variant="waveform"
                  size={30}
                  stroke={2.5}
                  speed={1}
                  color="var(--cg-ink)"
                />
                <span className="font-medium">正在启动服务...</span>
              </div>
            ) : displayedItems.length === 0 ? (
              /* 空目录 */
              <div className="cg-text-muted flex h-72 flex-col items-center justify-center text-center text-xs">
                <div className="cg-icon-lens mb-3.5 flex h-15 w-15 items-center justify-center rounded-2xl">
                  <Folder className="cg-text-muted h-7 w-7" />
                </div>
                <div className="cg-text text-sm font-bold">
                  {searchQuery ? "没有匹配的文件" : "空文件夹"}
                </div>
                <p className="cg-text-muted mt-1 max-w-xs text-[11.5px]">
                  {searchQuery
                    ? "换个关键词试试，或按回车全盘搜索"
                    : "拖入文件即可上传，或点击下方新建"}
                </p>
                {!searchQuery && currentPath !== "/" && (
                  <div className="mt-5 flex items-center gap-2.5">
                    <button
                      type="button"
                      onClick={handleTriggerUploadClick}
                      className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold"
                    >
                      <Upload className="h-3.5 w-3.5" />
                      <span>上传</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setMkdirName("");
                        setMkdirModalOpen(true);
                      }}
                      className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold"
                    >
                      <Plus className="h-3.5 w-3.5" />
                      <span>新建</span>
                    </button>
                  </div>
                )}
              </div>
            ) : (
              /* 120Hz 虚拟列表 / 网格 */
              <div className="relative">
                {/* 桌面端本机根目录快捷条 */}
                {!isAndroidApp &&
                  currentPath === "/local" &&
                  deepSearchResults === null && (
                    <div className="cg-card-white mb-4 flex flex-wrap items-center justify-between gap-2.5 rounded-2xl px-4 py-2.5 text-xs">
                      <div className="flex min-w-0 items-center gap-2.5">
                        <span className="cg-ink-tint flex h-7.5 w-7.5 shrink-0 items-center justify-center rounded-xl">
                          <HardDrive className="cg-text h-3.5 w-3.5" />
                        </span>
                        <div className="cg-text truncate font-semibold">
                          本机磁盘与文件夹
                        </div>
                      </div>

                      <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          disabled={localMounting}
                          onClick={() => void handleMountAllLocalDrives()}
                          className={`${
                            isLegacySingleLocalRoot ? "cg-btn-primary" : "cg-btn-secondary"
                          } inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-[11.5px] font-semibold disabled:opacity-50`}
                        >
                          <HardDrive className="h-3.5 w-3.5" />
                          <span>
                            {localMounting ? "处理中..." : "添加全部磁盘"}
                          </span>
                        </button>
                        <button
                          type="button"
                          disabled={localMounting}
                          onClick={() =>
                            void handlePickAndAddLocalFolders(isLegacySingleLocalRoot)
                          }
                          className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-xl px-3 py-1.5 text-[11.5px] font-semibold disabled:opacity-50"
                        >
                          <FolderOpen className="h-3.5 w-3.5" />
                          <span>+ 添加文件夹</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => openSettingsModal("devices")}
                          className="cg-btn-ghost rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
                        >
                          管理
                        </button>
                      </div>
                    </div>
                  )}

                {(loadingDir || searching) && (
                  <div className="pointer-events-none sticky top-2 z-20 flex justify-center pb-2.5">
                    <div className="liquid-glass-elevated inline-flex items-center gap-2 rounded-full px-4 py-1.5 text-xs font-semibold">
                      <DirectoryReadLoader
                        variant="waveform"
                        size={18}
                        stroke={2.2}
                        speed={1}
                        color="var(--cg-ink)"
                      />
                      <span className="cg-text">
                        {searching ? "搜索中..." : "加载中..."}
                      </span>
                    </div>
                  </div>
                )}
                <VirtualFileView
                  items={displayedItems}
                  viewMode={viewMode}
                  scrollContainer={mainScrollEl}
                  basketPathSet={basketPathSet}
                  videoPosterMap={videoPosterMap}
                  selectionMode={selectionMode}
                  selectedPathSet={selectedPaths}
                  sortBy={preferences.file_sort_by}
                  sortOrder={preferences.file_sort_order}
                  onSortColumn={handleSortColumn}
                  isTopDriveMountEntry={isTopDriveMountEntry}
                  onOpenOrPreview={handleOpenOrPreview}
                  onToggleBasket={handleToggleBasketEntry}
                  onToggleSelect={handleToggleSelectEntry}
                  onOpenContextMenu={handleOpenContextMenu}
                  onPrefetchDir={prefetchDirectory}
                  onPrefetchVideo={handlePrefetchVideo}
                  onCloudDragStateChange={setCloudDragging}
                />
              </div>
            )}
          </motion.div>
        </main>
      </div>

      {/* ==================== 设置（含网盘挂载、同步与全局偏好）、预览灯箱与自适应操作菜单 ==================== */}
      <SettingsModal
        status={engineStatus}
        drives={drives}
        currentPath={currentPath}
        inkColor={inkColor}
        onInkColorChange={setInkColor}
        onClose={closeSettingsModal}
        onOpenSync={handleOpenSyncFromSettings}
        onMountedDrive={handleMountedDrive}
        onDrivesChanged={handleDrivesChanged}
        onDriveRenamed={handleDriveRenamed}
        onReorderDrives={handleReorderDrives}
        onRefreshProbe={handleRefreshProbe}
        onStatusUpdated={handleSettingsStatusUpdated}
        onDevicesChanged={handleDevicesChanged}
        onToast={showToast}
      />

      <Suspense fallback={null}>
        <LinkIngestModal
          open={ingestModalOpen}
          currentPath={currentPath}
          drives={drives}
          preferences={preferences}
          onClose={() => setIngestModalOpen(false)}
          onDirectoryMutated={(dirPath) => {
            invalidateDirectoryCache(dirPath);
            const norm = normalizeDirKey(dirPath);
            if (normalizeDirKey(currentPathRef.current) === norm) {
              void loadDirectory(norm, true);
            }
          }}
          onOpenTransferBasket={() => setBasketExpanded(true)}
          onToast={showToast}
        />
      </Suspense>

      <SyncModal
        open={syncModalOpen}
        initialTab={syncInitial}
        drives={drives}
        hasDrives={drives.length > 0}
        hasGdrive={drives.some((d) => d.kind === "gdrive" && !d.disabled)}
        onClose={() => { setSyncModalOpen(false); setSyncInitial(undefined); }}
        onImported={async () => {
          invalidateDirectoryCache();
          try {
            const snap = await invoke<EngineStatusSnapshot>("get_engine_status");
            setEngineStatus(snap);
            syncInkFromSnapshot(snap);
          } catch {
            // 忽略状态读取瞬时异常
          }
          await loadDrives();
          await loadDirectory(currentPath, true);
        }}
        onToast={showToast}
      />

      <LibrarySync />
      {previewEntry?.libraryOpen && ["novel", "comic"].includes(kindOf(previewEntry.name, previewEntry.category) ?? "") ? (
        <Suspense fallback={null}>
          <Reader key={previewEntry.full_path} entry={previewEntry} close={() => setPreviewEntry(null)} />
        </Suspense>
      ) : previewEntry?.libraryOpen && (previewEntry.category === "video" || kindOf(previewEntry.name, previewEntry.category) === "video") ? (
        <Suspense fallback={null}>
          <ViewVideoPlayer
            key={previewEntry.full_path}
            entry={previewEntry}
            episodes={episodes(librarySnapshot(), previewEntry)}
            onSelectEpisode={async (next) => {
              const cached = await offlineCopy(next, "status").catch(() => null);
              setPreviewEntry((cur) =>
                cur === previewEntry
                  ? { ...next, libraryOpen: true, offlinePath: cached ?? undefined }
                  : cur
              );
            }}
            onClose={() => setPreviewEntry(null)}
            onToast={showToast}
          />
        </Suspense>
      ) : <MediaPreviewModal
        entry={previewEntry}
        siblings={displayedItems}
        drives={drives}
        currentPath={currentPath}
        onSelectEntry={(next) => {
          setPreviewEntry(next);
        }}
        onClose={() => setPreviewEntry(null)}
        onOpenTransferBasket={() => setBasketExpanded(true)}
        onFileSaved={(savedPath, parentDir, newSize, isNewCopy) => {
          invalidateDirectoryCache(parentDir);
          if (normalizeDirKey(currentPath) === normalizeDirKey(parentDir)) {
            void loadDirectory(parentDir, true);
          }
          if (!isNewCopy && previewEntry && previewEntry.full_path === savedPath) {
            setPreviewEntry({
              ...previewEntry,
              size: newSize,
              modified: new Date().toISOString(),
            });
          }
        }}
        onToast={showToast}
      />}

      <FileContextMenu
        x={ctxMenu?.x ?? 0}
        y={ctxMenu?.y ?? 0}
        entry={ctxMenu?.entry ?? null}
        inBasket={ctxMenu?.entry ? basketPathSet.has(ctxMenu.entry.full_path) : false}
        isLocalMountEntry={Boolean(
          ctxMenu?.entry &&
            currentPath === "/local" &&
            drives.some(
              (d) => d.mount_path.toLowerCase() === ctxMenu.entry.full_path.toLowerCase()
            )
        )}
        onClose={() => setCtxMenu(null)}
        onToast={showToast}
        onOpenOrPreview={handleOpenOrPreview}
        onExtractArchiveHere={async (entry) => {
          const parentDir =
            entry.full_path.lastIndexOf("/") > 0
              ? entry.full_path.slice(0, entry.full_path.lastIndexOf("/"))
              : currentPath;
          if (!parentDir || parentDir === "/") {
            setPreviewEntry(entry);
            return;
          }
          try {
            const res = await invoke<{ message: string }>("archive_extract_to_cloud", {
              archivePath: entry.full_path,
              entryPaths: null,
              targetDir: parentDir,
              createSubfolder: true,
              conflictPolicy: null,
              password: null,
            });
            showToast(res.message);
            setBasketExpanded(true);
          } catch (err) {
            showToast(`解压失败：${String(err)}`);
            setPreviewEntry(entry);
          }
        }}
        onRename={(entry) => {
          setRenameTarget(entry);
          setRenameValue(entry.name);
        }}
        onDelete={(entry) => setDeleteTarget(entry)}
        onRemoveLocalMount={handleRemoveLocalMount}
        onCopyLink={async (entry) => {
          const ok = await copyTextSafe(entry.stream_url);
          showToast(ok ? "已复制流媒体直链" : "复制失败");
        }}
        onDownload={async (entry) => {
          const ok = await openExternalBrowser(entry.stream_url);
          if (!ok) {
            await copyTextSafe(entry.stream_url);
            showToast("已复制下载直链，请在系统浏览器中粘贴下载");
          }
        }}
        onShowInfo={(entry) => setInfoTarget(entry)}
        onAddToBasket={
          ctxMenu?.entry && !isTopDriveMountEntry(ctxMenu.entry)
            ? handleToggleBasketEntry
            : undefined
        }
      />

      {/* ==================== 右下角悬浮 `+` 快捷操作菜单（仅在网盘目录显示，首页不渲染） ==================== */}
      <FloatingActionMenuHost
        hiddenOnHome={!shelf && currentPath === "/"}
        blockingOverlayOpen={!!shelf || anyModalOrBlockingOverlayOpen}
        canMutateHere={
          currentPath !== "/" &&
          !unmountedBrand &&
          !showLocalGuideCard &&
          !showComputerOverlayCard &&
          !isVirtualLocalRoot
        }
        isAndroidApp={isAndroidApp}
        hasCollapsedBasket={!basketExpanded && stagingItems.length > 0}
        onUploadFiles={handleTriggerUploadClick}
        onUploadFolders={handleTriggerUploadFolderClick}
        onOpenMkdir={handleOpenMkdir}
        onOpenIngest={handleOpenIngest}
        onOpenSync={handleOpenSync}
        onOpenSettings={openSettingsModal}
        onRefreshDir={handleRefreshDirFromFab}
      />

      {/* ==================== 左侧滑出导航抽屉 ==================== */}
      <RightNavDrawer
        visibleDriveTabs={visibleDriveTabs}
        activeTab={activeTab}
        drives={drives}
        hasConfiguredGdrive={hasConfiguredGdrive}
        isAndroidApp={isAndroidApp}
        localPermissionGranted={androidLocalPermGranted}
        computerConfigured={computerConfigured}
        gestureDisabled={anyModalOrBlockingOverlayOpen}
        onSelectDriveTab={handleSelectDriveTab}
        onReorderDrives={handleReorderDrives}
        onPrefetchDir={prefetchDirectory}
        onOpenDriveSettings={handleOpenDriveSettings}
        onOpenSettings={openSettingsModal}
      />

      {/* ==================== 底部悬浮中转灵动岛（Dynamic Capsule + DistortionWave） ==================== */}
      <TransferBasket
        stagingItems={stagingItems}
        currentPath={currentPath}
        currentDirEntryNames={currentDirEntryNames}
        mountedPaths={mountedPaths}
        defaultConflictPolicy={preferences.default_conflict_policy}
        expanded={basketExpanded}
        dragAnticipating={dragHover || cloudDragging}
        isAndroid={isAndroidApp}
        onToggleExpand={handleToggleBasketExpand}
        onAddCloudEntry={handleAddCloudEntryOnly}
        onAddLocalFiles={handleAddLocalFilesToStaging}
        onRemoveStagingItem={handleRemoveStagingItem}
        onClearStaging={handleClearStaging}
        onToast={showToast}
        onTaskCompleted={handleTransferTaskCompleted}
      />

      {/* ==================== 响应式高定轻模态窗（桌面居中 / 移动原生 Bottom Sheet） ==================== */}
      <AnimatePresence>
        {mkdirModalOpen && (
          <CgDialogFrame onClose={() => setMkdirModalOpen(false)} maxWidthClass="max-w-sm">
            <div className="space-y-4">
              <div className="flex items-center justify-between">
                <h3 className="cg-text text-[15.5px] font-bold">新建文件夹</h3>
                <button
                  type="button"
                  onClick={() => setMkdirModalOpen(false)}
                  className="cg-btn-secondary flex h-7.5 w-7.5 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>

              <div className="space-y-2.5">
                <input
                  autoFocus
                  value={mkdirName}
                  onChange={(e) => setMkdirName(e.target.value)}
                  onKeyDown={(e) => e.key === "Enter" && handleConfirmMkdir()}
                  placeholder="输入文件夹名称..."
                  className="cg-well w-full rounded-xl px-3.5 py-2.5 text-xs"
                />
                <div className="flex justify-end gap-2 text-xs">
                  <button
                    type="button"
                    onClick={() => setMkdirModalOpen(false)}
                    className="cg-btn-secondary rounded-xl px-4 py-2 font-semibold"
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    onClick={handleConfirmMkdir}
                    className="cg-btn-primary rounded-xl px-4.5 py-2 font-semibold"
                  >
                    创建文件夹
                  </button>
                </div>
              </div>
            </div>
          </CgDialogFrame>
        )}

        {renameTarget && (
          <CgDialogFrame onClose={() => setRenameTarget(null)} maxWidthClass="max-w-sm">
            <div className="space-y-4">
              <div className="flex items-center justify-between">
                <h3 className="cg-text text-[15.5px] font-bold">重命名项目</h3>
                <button
                  type="button"
                  onClick={() => setRenameTarget(null)}
                  className="cg-btn-secondary flex h-7.5 w-7.5 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
              <input
                autoFocus
                value={renameValue}
                onChange={(e) => setRenameValue(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && handleConfirmRename()}
                className="cg-well w-full rounded-xl px-3.5 py-2.5 text-xs"
              />
              <div className="flex justify-end gap-2 text-xs">
                <button
                  type="button"
                  onClick={() => setRenameTarget(null)}
                  className="cg-btn-secondary rounded-xl px-4 py-2 font-semibold"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={handleConfirmRename}
                  className="cg-btn-primary rounded-xl px-5 py-2 font-semibold"
                >
                  保存修改
                </button>
              </div>
            </div>
          </CgDialogFrame>
        )}

        {deleteTarget && (
          <CgDialogFrame onClose={() => setDeleteTarget(null)} maxWidthClass="max-w-sm">
            <div className="space-y-3.5">
              <h3 className="cg-text text-[15.5px] font-bold">确认删除该项目？</h3>
              <p className="cg-text-muted text-xs leading-relaxed break-all">
                即将从云端删除「
                <span className="cg-text font-semibold">{deleteTarget.name}</span>
                」，请确认操作无误。
              </p>
              <div className="flex justify-end gap-2 pt-2 text-xs">
                <button
                  type="button"
                  onClick={() => setDeleteTarget(null)}
                  className="cg-btn-secondary rounded-xl px-4 py-2 font-semibold"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={handleConfirmDelete}
                  className="cg-tap rounded-xl bg-rose-600 px-5 py-2 font-semibold text-white shadow-xs hover:bg-rose-700"
                >
                  确认删除
                </button>
              </div>
            </div>
          </CgDialogFrame>
        )}

        {batchDeleteConfirmOpen && selectedEntries.length > 0 && (
          <CgDialogFrame
            onClose={() => !batchDeleting && setBatchDeleteConfirmOpen(false)}
            maxWidthClass="max-w-sm"
          >
            <div className="space-y-3.5">
              <h3 className="cg-text text-[15.5px] font-bold">
                确认批量删除 {selectedEntries.length} 个项目？
              </h3>
              <div className="cg-card max-h-36 space-y-1 overflow-y-auto rounded-2xl p-3.5 text-[11px]">
                {selectedEntries.slice(0, 6).map((entry) => (
                  <div key={entry.full_path} className="cg-text-strong truncate font-medium">
                    {entry.is_dir ? "[文件夹] " : ""}
                    {entry.name}
                  </div>
                ))}
                {selectedEntries.length > 6 && (
                  <div className="cg-text-muted pt-0.5">
                    … 等共 {selectedEntries.length} 个项目
                  </div>
                )}
              </div>
              <div className="flex justify-end gap-2 pt-1 text-xs">
                <button
                  type="button"
                  disabled={batchDeleting}
                  onClick={() => setBatchDeleteConfirmOpen(false)}
                  className="cg-btn-secondary rounded-xl px-4 py-2 font-semibold disabled:opacity-50"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={batchDeleting}
                  onClick={handleConfirmBatchDelete}
                  className="cg-tap inline-flex items-center gap-1.5 rounded-xl bg-rose-600 px-5 py-2 font-semibold text-white shadow-xs hover:bg-rose-700 disabled:opacity-50"
                >
                  {batchDeleting && (
                    <DirectoryReadLoader variant="ring" size={14} stroke={2} color="#FFFFFF" />
                  )}
                  <span>{batchDeleting ? "正在删除..." : "确认批量删除"}</span>
                </button>
              </div>
            </div>
          </CgDialogFrame>
        )}

        {infoTarget && (
          <CgDialogFrame onClose={() => setInfoTarget(null)} maxWidthClass="max-w-md">
            <div className="space-y-4 text-xs">
              <div className="cg-divider flex items-center justify-between border-b pb-3">
                <span className="cg-text text-[15.5px] font-bold">文件属性详情</span>
                <button
                  type="button"
                  onClick={() => setInfoTarget(null)}
                  className="cg-btn-secondary flex h-7.5 w-7.5 items-center justify-center rounded-xl"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
              <div className="cg-card divide-y divide-[var(--cg-border)] rounded-2xl text-xs">
                <div className="flex justify-between gap-4 px-4 py-3">
                  <span className="cg-text-muted shrink-0">名称</span>
                  <span className="cg-text text-right font-semibold break-all">
                    {infoTarget.name}
                  </span>
                </div>
                <div className="flex justify-between gap-4 px-4 py-3">
                  <span className="cg-text-muted shrink-0">完整路径</span>
                  <span className="cg-text text-right font-mono text-[11px] break-all">
                    {infoTarget.full_path}
                  </span>
                </div>
                <div className="flex justify-between gap-4 px-4 py-3">
                  <span className="cg-text-muted shrink-0">文件类型</span>
                  <span className="cg-text font-semibold">
                    {getFileTypeLabel(infoTarget, isTopDriveMountEntry(infoTarget))}
                  </span>
                </div>
                {!infoTarget.is_dir && (
                  <div className="flex justify-between gap-4 px-4 py-3">
                    <span className="cg-text-muted shrink-0">文件大小</span>
                    <span className="cg-num cg-text font-mono font-semibold">
                      {formatBytes(infoTarget.size)}
                    </span>
                  </div>
                )}
                {infoTarget.modified && (
                  <div className="flex justify-between gap-4 px-4 py-3">
                    <span className="cg-text-muted shrink-0">修改时间</span>
                    <span className="cg-num cg-text font-mono font-medium">
                      {formatDateTime(infoTarget.modified)}
                    </span>
                  </div>
                )}
              </div>
            </div>
          </CgDialogFrame>
        )}
      </AnimatePresence>

      {/* 悬浮高定胶囊轻提示 Toast */}
      <AnimatePresence>
        {toast && (
          <motion.div
            initial={{ opacity: 0, y: -14, scale: 0.95 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -14, scale: 0.95 }}
            transition={SPRING_LIQUID}
            className="cg-ink-badge pointer-events-none fixed top-4 left-1/2 z-[120] w-max max-w-[88vw] -translate-x-1/2 rounded-full px-4.5 py-2.5 text-center text-xs leading-relaxed font-semibold shadow-xl sm:max-w-md lg:left-[calc(50%+var(--cg-sidebar-offset,252px)/2)]"
          >
            {toast}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
