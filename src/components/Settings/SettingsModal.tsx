import thirdPartyText from "../../../LICENSES/THIRD-PARTY.txt?raw";
import licenseText from "../../../LICENSE?raw";
import { UpdateSettings } from "../PublicUpdates";
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import {
  AlertCircle,
  Check,
  ChevronDown,
  Download,
  Globe,
  HardDrive,
  Layers,
  Link2,
  Monitor,
  Palette,
  QrCode,
  RefreshCw,
  RotateCcw,
  SlidersHorizontal,
  Wrench,
  X,
} from "lucide-react";
import {
  DRIVE_META,
  isCoreDriveBrand,
  SPRING_SHEET_ELASTIC,
  type ConflictPolicy,
  type MountedDriveSummary,
} from "../../types/cloud";
import {
  DEFAULT_USER_PREFERENCES,
  type EngineStatusSnapshot,
  type FileSortBy,
  type FileSortOrder,
  type ProxyMode,
  type UserPreferences,
} from "../../types/engine";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";
import type { MediaToolchainStatus } from "../../types/ingest";
import { triggerHaptic } from "../../utils/haptics";
import {
  syncCloudRecentActivity,
  useRecentCloudSyncState,
} from "../../utils/recentActivity";
import {
  closeSettingsModal,
  useSettingsDriveBrand,
  useSettingsInitialSection,
  useSettingsOpen,
  type SettingsSectionKey,
} from "../../utils/uiOverlayStore";
import {
  applyInkColor,
  applyThemeMode,
  computeAccessibleInkPalette,
  DEFAULT_INK_COLOR,
  derivePureThemeTokens,
  getCachedInkColor,
  INK_PRESETS,
  isPresetInkColor,
  parseHexStrict,
  useThemeMode,
} from "../../utils/theme";
import { useLiveRefreshRate } from "../../utils/refreshRateProbe";
import {
  DesktopWindowControls,
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
  useRegisterModalWindowOverlay,
} from "../Layout/DesktopWindowControls";
import { DriveMountDrawer, type DrawerBrandTab } from "../Drives/DriveMountDrawer";
import { IngestAuthControls } from "../Ingest/IngestAuthControls";
import { CgCollapse, CgSelect, CgSwitch } from "../ui/Primitives";
import { DeviceSyncCard, useEmbeddedNetwork } from "../../library/DeviceSyncCard";
import { refreshTogether } from "../../library/sync";
import { needsAttention } from "../../library/deviceSync";
import { DevicesSettingsSection } from "./DevicesSettingsSection";

interface SettingsModalProps {
  open?: boolean;
  status: EngineStatusSnapshot | null;
  drives?: MountedDriveSummary[];
  currentPath?: string;
  inkColor: string;
  onInkColorChange: (hex: string) => void;
  onClose?: () => void;
  onOpenSync?: (tab?: "scan" | "generate") => void;
  onMountedDrive?: (mounted: MountedDriveSummary) => void;
  onDrivesChanged?: (list: MountedDriveSummary[]) => void;
  onDriveRenamed?: (oldMountPath: string, newMountPath: string) => void;
  onReorderDrives?: (orderedMountPaths: string[]) => void;
  onRefreshProbe?: () => Promise<void>;
  onStatusUpdated: (snap: EngineStatusSnapshot) => void;
  onDevicesChanged?: () => void;
  onToast: (msg: string) => void;
}

type SettingsSection = SettingsSectionKey;

const SETTINGS_NAV: {
  key: SettingsSection;
  label: string;
  icon: typeof Palette;
}[] = [
  { key: "drives", label: "网盘", icon: HardDrive },
  { key: "companion", label: "同步", icon: Link2 },
  { key: "appearance", label: "外观", icon: Palette },
  { key: "transfer", label: "传输", icon: SlidersHorizontal },
  { key: "devices", label: "设备", icon: Monitor },
  { key: "network", label: "网络", icon: Globe },
];

const PROXY_TABS: readonly [ProxyMode, string][] = [
  ["auto", "自动"],
  ["manual", "手动"],
  ["direct", "直连"],
];

function getDriveDisplayLabel(drive: MountedDriveSummary): string {
  if (drive.remark?.trim()) return drive.remark.trim();
  if (isCoreDriveBrand(drive.kind)) return DRIVE_META[drive.kind].label;
  return drive.mount_path.replace(/^\//, "") || drive.driver;
}

function isSelectableCloudDrive(drive: MountedDriveSummary): boolean {
  const lower = drive.mount_path.toLowerCase();
  return (
    !drive.disabled &&
    drive.kind !== "local" &&
    drive.kind !== "computer" &&
    lower !== "/" &&
    lower !== "/local" &&
    !lower.startsWith("/local/") &&
    lower !== "/computer" &&
    !lower.startsWith("/computer/") &&
    !lower.startsWith("/pc_")
  );
}

/**
 * 设置页「外观」卡片角落低调实时刷新率次要读数：
 * - 独立叶节点隔离 state，杜绝采样更新触发外层表单重渲染；
 * - 仅在外观页挂载可见时运行 requestAnimationFrame，切走或关闭设置立即 cancelAnimationFrame。
 */
const SubtleRefreshRateReadout = memo(function SubtleRefreshRateReadout({
  modalOpen,
}: {
  modalOpen: boolean;
}) {
  const hz = useLiveRefreshRate(modalOpen);
  if (!hz) return null;
  return (
    <span
      data-testid="settings-live-hz"
      aria-label={`当前实时刷新率 ${hz} Hz`}
      className="cg-text-subtle cg-num shrink-0 text-[10.5px] font-normal tracking-tight opacity-70 select-none"
    >
      {hz} Hz
    </span>
  );
});

export const SettingsModal = memo(function SettingsModal(props: SettingsModalProps) {
  const storeOpen = useSettingsOpen();
  const initialSection = useSettingsInitialSection();
  const initialDriveBrand = useSettingsDriveBrand();
  const isOpen = props.open ?? storeOpen;

  useRegisterModalWindowOverlay(isOpen);

  const handleClose = useCallback(() => {
    if (props.onClose) {
      props.onClose();
    } else {
      closeSettingsModal();
    }
  }, [props.onClose]);

  useEffect(() => {
    if (!isOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        handleClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [isOpen, handleClose]);

  return (
    <AnimatePresence>
      {isOpen && (
        <div
          key="settings-modal"
          className="cg-safe-modal-frame pointer-events-none fixed inset-0 z-50 flex items-end justify-center sm:items-center"
        >
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1, pointerEvents: "auto" }}
            exit={{ opacity: 0, pointerEvents: "none" }}
            transition={{ duration: 0.18 }}
            onClick={() => {
              triggerHaptic("light");
              handleClose();
            }}
            className="cg-overlay cg-gpu-layer fixed inset-0"
          />

          <DesktopWindowControls floating />

          <motion.div
            initial={{ opacity: 0, y: 24 }}
            animate={{ opacity: 1, y: 0, pointerEvents: "auto" }}
            exit={{ opacity: 0, y: 16, pointerEvents: "none" }}
            transition={SPRING_SHEET_ELASTIC}
            className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex h-[92%] max-h-full w-full max-w-4xl flex-col overflow-hidden rounded-t-[28px] pb-[var(--cg-safe-bottom,0px)] sm:h-[min(86vh,700px)] sm:flex-row sm:rounded-[26px] sm:pb-0"
          >
            <SettingsModalContent
              controlledOpen={props.open}
              status={props.status}
              drives={props.drives}
              currentPath={props.currentPath}
              initialSection={initialSection}
              initialDriveBrand={initialDriveBrand}
              inkColor={props.inkColor}
              onInkColorChange={props.onInkColorChange}
              onClose={handleClose}
              onOpenSync={props.onOpenSync}
              onMountedDrive={props.onMountedDrive}
              onDrivesChanged={props.onDrivesChanged}
              onDriveRenamed={props.onDriveRenamed}
              onReorderDrives={props.onReorderDrives}
              onRefreshProbe={props.onRefreshProbe}
              onStatusUpdated={props.onStatusUpdated}
              onDevicesChanged={props.onDevicesChanged}
              onToast={props.onToast}
            />
          </motion.div>
        </div>
      )}
    </AnimatePresence>
  );
});

const SettingsModalContent = memo(function SettingsModalContent({
  controlledOpen,
  status,
  drives: externalDrives,
  currentPath = "/",
  initialSection = "drives",
  initialDriveBrand = "aliyun",
  inkColor,
  onInkColorChange,
  onClose,
  onOpenSync,
  onMountedDrive,
  onDrivesChanged,
  onDriveRenamed,
  onReorderDrives,
  onRefreshProbe,
  onStatusUpdated,
  onDevicesChanged,
  onToast,
}: Omit<SettingsModalProps, "open" | "onClose"> & {
  controlledOpen?: boolean;
  initialSection?: SettingsSection;
  initialDriveBrand?: DrawerBrandTab;
  onClose: () => void;
}) {
  const storeOpen = useSettingsOpen();
  const effectiveOpen = controlledOpen ?? storeOpen;
  const themeMode = useThemeMode();
  const [section, setSection] = useState<SettingsSection>(initialSection);
  const [aboutOpen, setAboutOpen] = useState(false);
  const [showCustomColor, setShowCustomColor] = useState(false);
  const [showNetworkAdvanced, setShowNetworkAdvanced] = useState(false);
  const [showTransferAdvanced, setShowTransferAdvanced] = useState(false);
  const [customStartupOpen, setCustomStartupOpen] = useState(false);
  const [customVideoDirOpen, setCustomVideoDirOpen] = useState(false);

  useEffect(() => {
    setSection(initialSection);
  }, [initialSection]);
  const [bodyReady, setBodyReady] = useState(false);
  const [proxyMode, setProxyMode] = useState<ProxyMode>("auto");
  const [manualProxy, setManualProxy] = useState("");
  const [hexDraft, setHexDraft] = useState(inkColor || getCachedInkColor());
  const [busy, setBusy] = useState(false);

  // 后台常驻开关
  const [closeToTray, setCloseToTray] = useState(true);
  const [keepAliveBg, setKeepAliveBg] = useState(true);

  // 传输、浏览与入盘默认偏好表单
  const [prefs, setPrefs] = useState<UserPreferences>(DEFAULT_USER_PREFERENCES);
  const [savingPrefs, setSavingPrefs] = useState(false);

  const [mountedDrives, setMountedDrives] = useState<MountedDriveSummary[]>(
    () => externalDrives ?? []
  );
  const recentSyncState = useRecentCloudSyncState();
  const embeddedIp = useEmbeddedNetwork(section === "companion");
  const openSyncTab = (tab: "scan" | "generate") => {
    onClose();
    window.requestAnimationFrame(() => onOpenSync?.(tab));
  };

  useEffect(() => {
    if (externalDrives) {
      setMountedDrives(externalDrives);
    }
  }, [externalDrives]);

  const selectableCloudDrives = useMemo(
    () => mountedDrives.filter(isSelectableCloudDrive),
    [mountedDrives]
  );

  // 桌面便携媒体解析工具链状态
  const [toolchain, setToolchain] = useState<MediaToolchainStatus | null>(null);
  const [installingTools, setInstallingTools] = useState(false);

  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loadedToolchainRef = useRef(false);

  // 首帧优先：先以纯 GPU 动画弹出外壳骨架，下一帧再挂载表单内容
  useEffect(() => {
    const raf = window.requestAnimationFrame(() => {
      setBodyReady(true);
    });
    return () => window.cancelAnimationFrame(raf);
  }, []);

  useEffect(() => {
    setHexDraft(inkColor);
  }, [inkColor]);

  useEffect(() => {
    if (status) {
      setProxyMode(status.proxy.mode);
      if (status.proxy.effective_proxy && status.proxy.mode === "manual") {
        setManualProxy(status.proxy.effective_proxy);
      }
      setCloseToTray(status.close_to_tray);
      setKeepAliveBg(status.keep_alive_background);
      if (status.preferences) {
        setPrefs(status.preferences);
      }
    }
  }, [status]);

  const persistUserPrefs = async (
    nextPrefs: UserPreferences,
    toastLabel?: string
  ) => {
    setPrefs(nextPrefs);
    setSavingPrefs(true);
    try {
      const snap = await invoke<EngineStatusSnapshot>("update_user_preferences", {
        preferences: nextPrefs,
      });
      if (snap.preferences) {
        setPrefs(snap.preferences);
      }
      onStatusUpdated(snap);
      if (toastLabel) {
        onToast(toastLabel);
      }
    } catch (err) {
      onToast(String(err));
    } finally {
      setSavingPrefs(false);
    }
  };

  const loadToolchainStatus = useCallback(async () => {
    if (loadedToolchainRef.current) return;
    loadedToolchainRef.current = true;
    try {
      const tc = await invoke<MediaToolchainStatus>("video_get_toolchain_status");
      setToolchain(tc);
    } catch {
      loadedToolchainRef.current = false;
    }
  }, []);

  // 逻辑后置：入场动画落地（180ms）后，按需拉取当前分区状态
  useEffect(() => {
    const timer = window.setTimeout(() => {
      if (!externalDrives) {
        invoke<MountedDriveSummary[]>("list_drives")
          .then((list) => setMountedDrives(list))
          .catch(() => {});
      }
      if (section === "network") {
        void loadToolchainStatus();
      }
    }, 140);
    return () => window.clearTimeout(timer);
  }, [section, externalDrives, loadToolchainStatus]);

  useEffect(() => {
    return () => {
      if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
    };
  }, []);

  const persistInkColor = async (
    normalizedHex: string,
    toastLabel?: string,
    nextThemeMode?: "light" | "dark",
  ) => {
    try {
      const snap = await invoke<EngineStatusSnapshot>("update_ui_preferences", {
        inkColor: normalizedHex,
        themeMode: nextThemeMode ?? themeMode,
      });
      onStatusUpdated(snap);
      if (toastLabel) {
        onToast(toastLabel);
      }
    } catch (err) {
      onToast(String(err));
    }
  };

  const handleSelectColor = (
    rawHex: string,
    immediatePersist = true,
    label?: string
  ) => {
    const parsed = parseHexStrict(rawHex);
    if (!parsed) return;

    applyInkColor(parsed);
    onInkColorChange(parsed);
    setHexDraft(parsed);

    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }

    if (immediatePersist) {
      void persistInkColor(
        parsed,
        label ? `已切换主题色：${label}` : undefined
      );
    } else {
      saveTimerRef.current = setTimeout(() => {
        void persistInkColor(parsed);
      }, 220);
    }
  };

  const handleApplyHexDraft = () => {
    const parsed = parseHexStrict(hexDraft);
    if (!parsed) {
      onToast("请输入有效的色值，如 #0047AB");
      return;
    }
    handleSelectColor(parsed, true, "自定义");
  };

  const handleToggleResident = async (
    nextCloseToTray: boolean,
    nextKeepAliveBg: boolean
  ) => {
    setCloseToTray(nextCloseToTray);
    setKeepAliveBg(nextKeepAliveBg);
    try {
      const snap = await invoke<EngineStatusSnapshot>(
        "update_background_resident_settings",
        {
          closeToTray: nextCloseToTray,
          keepAliveBackground: nextKeepAliveBg,
        }
      );
      onStatusUpdated(snap);
      onToast("后台设置已更新");
    } catch (err) {
      onToast(String(err));
    }
  };

  const handleInstallToolchain = async () => {
    setInstallingTools(true);
    try {
      const tc = await invoke<MediaToolchainStatus>("video_install_toolchain", {
        installFfmpeg: true,
      });
      setToolchain(tc);
      onToast("下载组件已安装");
    } catch (err) {
      onToast(String(err));
    } finally {
      setInstallingTools(false);
    }
  };

  const handleApplyProxy = async () => {
    setBusy(true);
    try {
      const snap = await invoke<EngineStatusSnapshot>("update_proxy_settings", {
        mode: proxyMode,
        manualProxy,
      });
      onStatusUpdated(snap);
      onToast("网络代理已生效");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRestartEngine = async () => {
    setBusy(true);
    try {
      const snap = await invoke<EngineStatusSnapshot>("restart_openlist_engine");
      onStatusUpdated(snap);
      onToast("本地服务已重启");
    } catch (err) {
      onToast(String(err));
    } finally {
      setBusy(false);
    }
  };

  const palette = useMemo(
    () => computeAccessibleInkPalette(inkColor),
    [inkColor]
  );
  const activeTokens = useMemo(
    () => derivePureThemeTokens(inkColor, themeMode),
    [inkColor, themeMode]
  );
  const isCustomColorSelected = useMemo(
    () => !isPresetInkColor(palette.inputHex),
    [palette.inputHex]
  );
  const proxyIdx = Math.max(
    0,
    PROXY_TABS.findIndex(([m]) => m === proxyMode)
  );
  const currentNavMeta =
    SETTINGS_NAV.find((n) => n.key === section) ?? SETTINGS_NAV[0];

  return (
    <>
      <div
        aria-hidden="true"
        className="liquid-refract-rim absolute inset-x-10 top-0 z-20 h-[1px]"
      />

      {/* ==================== 左侧分类栏 (sm+) ==================== */}
      <aside className="cg-divider cg-panel-sidebar hidden w-[184px] shrink-0 flex-col border-r p-4 sm:flex">
        <div
          onMouseDown={startDesktopWindowDragIfBlank}
          onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
          className="cg-text mb-4 px-2.5 pt-0.5 text-[15px] font-bold tracking-tight"
        >
          设置
        </div>

        <nav className="flex-1 space-y-1">
          {SETTINGS_NAV.map((item) => {
            const Icon = item.icon;
            const active = section === item.key;
            return (
              <button
                key={item.key}
                type="button"
                aria-pressed={active}
                onClick={() => {
                  triggerHaptic("light");
                  setSection(item.key);
                }}
                className={`pc-spring cg-tap relative flex w-full items-center gap-2.5 rounded-2xl px-3 py-2.5 text-left ${
                  active
                    ? "cg-nav-active font-semibold"
                    : "cg-text-strong hover:bg-[var(--cg-hover-fill)]"
                }`}
              >
                <Icon
                  className={`h-4 w-4 shrink-0 ${
                    active ? "cg-accent-text" : "cg-text-muted"
                  }`}
                />
                <span className="truncate text-[13px]">{item.label}</span>
              </button>
            );
          })}
        </nav>
      </aside>

      {/* ==================== 右侧设置内容 ==================== */}
      <div className="cg-panel-body flex min-w-0 flex-1 flex-col overflow-hidden">
        {/* 顶栏 */}
        <div
          onMouseDown={startDesktopWindowDragIfBlank}
          onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
          className="cg-divider cg-panel-header shrink-0 border-b px-4 py-2 sm:px-6 sm:py-4"
        >
          <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-400/30 sm:hidden" />
          <div className="mx-auto flex w-full max-w-[720px] items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <h2 className="cg-text text-[15.5px] font-bold tracking-tight">
                {currentNavMeta.label}
              </h2>
              {savingPrefs && (
                <DirectoryReadLoader
                  variant="ring"
                  size={14}
                  className="cg-text-muted"
                />
              )}
            </div>
            <button
              type="button"
              onClick={onClose}
              className="cg-pill-white cg-tap flex h-8 w-8 items-center justify-center rounded-full"
              title="关闭"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {/* 移动端横向分类切换 */}
          <div className="liquid-pill-track no-scrollbar mt-3 flex items-center gap-0.5 overflow-x-auto rounded-full p-0.5 sm:hidden">
            {SETTINGS_NAV.map((item) => {
              const active = section === item.key;
              return (
                <button
                  key={item.key}
                  type="button"
                  aria-pressed={section === item.key}
                  onClick={() => { triggerHaptic("light"); setSection(item.key); }}
                  className={`pc-spring cg-tap flex-1 shrink-0 rounded-full px-2.5 py-1.5 text-[11.5px] whitespace-nowrap ${
                    active
                      ? "cg-slot-thumb font-semibold"
                      : "cg-text-muted font-medium"
                  }`}
                >
                  {item.label}
                </button>
              );
            })}
          </div>
        </div>

          {/* 滚动设置表单区（桌面端严格居中 max-width: 720px） */}
          <div className="flex-1 overflow-y-auto p-3 text-xs sm:p-6">
            <div className="mx-auto w-full max-w-[720px] space-y-3 sm:space-y-5">
            {!bodyReady ? (
              <div className="space-y-4">
                <div className="cg-ink-tint-subtle h-5 w-44 rounded-lg" />
                <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
                  <div className="cg-ink-tint-subtle h-14 rounded-2xl" />
                  <div className="cg-ink-tint-subtle h-14 rounded-2xl" />
                  <div className="cg-ink-tint-subtle h-14 rounded-2xl" />
                </div>
                <div className="cg-ink-tint-subtle h-24 rounded-2xl" />
              </div>
            ) : (
              <>
            {/* ==================== 分区 0：网盘（挂载与管理统一入口） ==================== */}
            {section === "drives" && (
              <DriveMountDrawer
                embedded
                open
                initialBrand={initialDriveBrand}
                drives={mountedDrives}
                engineStatus={status}
                onClose={onClose}
                onMounted={(mounted) => {
                  onMountedDrive?.(mounted);
                }}
                onDrivesChanged={(next) => {
                  setMountedDrives(next);
                  onDrivesChanged?.(next);
                }}
                onDriveRenamed={onDriveRenamed}
                onReorderDrives={onReorderDrives}
                onRefreshProbe={async () => {
                  if (onRefreshProbe) {
                    await onRefreshProbe();
                  }
                }}
                onToast={onToast}
              />
            )}

            {/* ==================== 分区 1：外观 ==================== */}

          {section === "appearance" && (
              <>
                <section className="space-y-3.5" data-testid="appearance-mode-section">
                  <div className="flex items-baseline justify-between gap-3">
                    <div>
                      <div className="cg-text text-[13.5px] font-bold">
                        外观模式
                      </div>
                      <p className="cg-text-muted mt-0.5 text-[11px]">
                        切换浅色与深色模式
                      </p>
                    </div>
                    <SubtleRefreshRateReadout modalOpen={effectiveOpen} />
                  </div>

                  <div className="liquid-pill-track relative grid grid-cols-2 rounded-full p-1">
                    <div
                      data-keep-theme-motion="true"
                      style={{
                        width: "calc((100% - 8px) / 2)",
                        transform: `translate3d(${themeMode === "dark" ? 100 : 0}%, 0, 0)`,
                        transition:
                          "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                      }}
                      className="cg-slot-thumb pointer-events-none absolute top-1 bottom-1 left-1 rounded-full"
                    />
                    {(
                      [
                        ["light", "浅色"],
                        ["dark", "深色"],
                      ] as const
                    ).map(([m, label]) => {
                      const active = themeMode === m;
                      return (
                        <button
                          key={m}
                          type="button"
                          onClick={() => {
                            triggerHaptic("light");
                            applyThemeMode(m);
                            void persistInkColor(inkColor, undefined, m);
                          }}
                          className={`cg-tap relative z-10 rounded-full py-2 text-xs ${
                            active ? "cg-text font-semibold" : "cg-text-muted font-medium"
                          }`}
                        >
                          {label}
                        </button>
                      );
                    })}
                  </div>
                </section>

                <div className="cg-divider border-t" />

                <section className="space-y-3.5" data-testid="appearance-theme-color-section">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="cg-text text-[13.5px] font-bold">
                        主题色
                      </div>
                      <p className="cg-text-muted mt-0.5 text-[11px]">
                        选择界面主题色
                      </p>
                    </div>
                    <div className="flex items-center gap-1.5">
                      {inkColor.toUpperCase() !== DEFAULT_INK_COLOR && (
                        <button
                          type="button"
                          onClick={() =>
                            handleSelectColor(
                              DEFAULT_INK_COLOR,
                              true,
                              "黑色"
                            )
                          }
                          className="cg-btn-secondary shrink-0 rounded-full px-3 py-1.5 text-[11px] font-semibold"
                        >
                          恢复默认
                        </button>
                      )}
                      <button
                        type="button"
                        data-testid="custom-color-trigger"
                        data-custom-selected={isCustomColorSelected ? "true" : "false"}
                        onClick={() => {
                          triggerHaptic("light");
                          setShowCustomColor((v) => !v);
                        }}
                        style={
                          isCustomColorSelected
                            ? {
                                backgroundColor: "var(--cg-icon-tray-bg)",
                                boxShadow: "inset 0 0 0 1.5px var(--cg-accent)",
                                color: "var(--cg-text-primary)",
                              }
                            : undefined
                        }
                        className={`cg-tap inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1.5 text-[11px] ${
                          isCustomColorSelected
                            ? "font-semibold"
                            : "cg-btn-ghost font-medium"
                        }`}
                      >
                        {isCustomColorSelected && (
                          <span
                            aria-hidden="true"
                            style={{
                              backgroundColor: activeTokens.accentHex,
                              boxShadow: "inset 0 0 0 1px rgba(255,255,255,0.45)",
                            }}
                            className="h-3 w-3 shrink-0 rounded-full"
                          />
                        )}
                        <span>
                          {showCustomColor
                            ? "收起自定义"
                            : isCustomColorSelected
                              ? `自定义 · ${palette.inputHex}`
                              : "自定义颜色"}
                        </span>
                      </button>
                    </div>
                  </div>

                  {/* 圆形水滴色块选择器（3×2 居中网格，带双圈外环选中态与深色黑色可见度保护） */}
                  <div
                    data-testid="theme-swatch-grid"
                    className="cg-card grid grid-cols-3 gap-2.5 rounded-[22px] p-3.5 sm:grid-cols-6"
                  >
                    {INK_PRESETS.map((preset) => {
                      const selected =
                        inkColor.toUpperCase() === preset.hex.toUpperCase();
                      const isObsidianSwatch = preset.id === "obsidian";
                      const ringColor =
                        themeMode === "dark" && isObsidianSwatch
                          ? "#F1F5FF"
                          : preset.hex;
                      const swatchShadow = selected
                        ? `0 0 0 2.5px var(--cg-surface-card-solid), 0 0 0 4.5px ${ringColor}, 0 6px 14px -2px ${preset.hex}55${
                            themeMode === "dark" && isObsidianSwatch
                              ? ", inset 0 0 0 1px rgba(241,245,255,0.34)"
                              : ""
                          }`
                        : themeMode === "dark" && isObsidianSwatch
                          ? `inset 0 0 0 1.5px rgba(241,245,255,0.34), 0 4px 10px -2px rgba(0,0,0,0.45)`
                          : `0 4px 10px -2px ${preset.hex}44, inset 0 1px 0 rgba(255,255,255,0.34)`;
                      return (
                        <button
                          key={preset.id}
                          type="button"
                          data-testid={`theme-swatch-${preset.id}`}
                          data-selected={selected ? "true" : "false"}
                          onClick={() =>
                            handleSelectColor(preset.hex, true, preset.name)
                          }
                          className="cg-tap flex flex-col items-center gap-1.5 rounded-2xl py-1.5 text-center"
                        >
                          <span
                            style={{
                              backgroundColor: preset.hex,
                              boxShadow: swatchShadow,
                            }}
                            className="relative flex h-10 w-10 shrink-0 items-center justify-center rounded-full transition-transform"
                          >
                            {selected && (
                              <Check className="h-4 w-4 stroke-[2.8] text-white" />
                            )}
                          </span>
                          <span
                            className={`truncate text-[11.5px] ${
                              selected
                                ? "cg-text font-semibold"
                                : "cg-text-muted font-medium"
                            }`}
                          >
                            {preset.shortName}
                          </span>
                        </button>
                      );
                    })}
                  </div>

                  {/* 自定义取色（默认折叠） */}
                  <CgCollapse open={showCustomColor}>
                    <div
                      data-testid="custom-color-panel"
                      className="cg-card flex flex-wrap items-center gap-2.5 rounded-2xl p-3"
                    >
                      <label
                        title="自定义颜色"
                        className="relative flex h-9 w-11 shrink-0 cursor-pointer items-center justify-center overflow-hidden rounded-xl shadow-xs"
                        style={{ backgroundColor: activeTokens.accentHex }}
                      >
                        <input
                          type="color"
                          value={parseHexStrict(inkColor) ?? DEFAULT_INK_COLOR}
                          onChange={(e) => handleSelectColor(e.target.value, false)}
                          className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
                        />
                      </label>
                      <input
                        value={hexDraft}
                        onChange={(e) => {
                          const v = e.target.value;
                          setHexDraft(v);
                          const valid = parseHexStrict(v);
                          if (valid && v.replace(/^#/, "").length === 6) {
                            handleSelectColor(valid, false);
                          }
                        }}
                        onKeyDown={(e) =>
                          e.key === "Enter" && handleApplyHexDraft()
                        }
                        placeholder="#09090B"
                        className="cg-well min-w-[130px] flex-1 rounded-xl px-3 py-2 font-mono text-xs"
                      />
                      <button
                        type="button"
                        onClick={handleApplyHexDraft}
                        className="cg-btn-primary shrink-0 rounded-xl px-4 py-2 text-xs font-semibold"
                      >
                        应用
                      </button>
                    </div>
                  </CgCollapse>

                  {palette.autoAdjusted && (
                    <div className="cg-text-subtle px-0.5 text-[11px]">
                      已自动优化明度以保证文字清晰
                    </div>
                  )}
                </section>

                <div className="cg-divider border-t" />

                {/* 启动位置与默认排序 */}
                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">
                    浏览
                  </div>

                  <div className="cg-card divide-y divide-[var(--cg-border)] rounded-[22px]">
                    {(() => {
                      const mountedStartupOptions = selectableCloudDrives.map((d) => ({
                        path: d.mount_path,
                        label: `${getDriveDisplayLabel(d)} (${d.mount_path})`,
                      }));
                      const isMountedPathSelected =
                        prefs.startup_behavior === "custom" &&
                        mountedStartupOptions.some(
                          (o) => o.path === prefs.startup_custom_path
                        );
                      const startupSelectValue =
                        prefs.startup_behavior === "last"
                          ? "last"
                          : prefs.startup_behavior === "home"
                            ? "home"
                            : isMountedPathSelected && !customStartupOpen
                              ? `mount:${prefs.startup_custom_path}`
                              : "custom";

                      return (
                        <div className="space-y-2.5 p-4">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="cg-text font-semibold">启动页面</span>
                            <CgSelect
                              aria-label="选择启动页面"
                              value={startupSelectValue}
                              onChange={(e) => {
                                const val = e.target.value;
                                if (val === "last") {
                                  setCustomStartupOpen(false);
                                  void persistUserPrefs(
                                    { ...prefs, startup_behavior: "last" },
                                    "启动页面已设为：记住上次"
                                  );
                                } else if (val === "home") {
                                  setCustomStartupOpen(false);
                                  void persistUserPrefs(
                                    { ...prefs, startup_behavior: "home" },
                                    "启动页面已设为：首页"
                                  );
                                } else if (val === "current" && currentPath !== "/") {
                                  setCustomStartupOpen(false);
                                  void persistUserPrefs(
                                    {
                                      ...prefs,
                                      startup_behavior: "custom",
                                      startup_custom_path: currentPath,
                                    },
                                    `启动页面已设为：${currentPath}`
                                  );
                                } else if (val.startsWith("mount:")) {
                                  const mp = val.slice("mount:".length);
                                  setCustomStartupOpen(false);
                                  void persistUserPrefs(
                                    {
                                      ...prefs,
                                      startup_behavior: "custom",
                                      startup_custom_path: mp,
                                    },
                                    `启动页面已设为：${mp}`
                                  );
                                } else if (val === "custom") {
                                  setCustomStartupOpen(true);
                                  if (prefs.startup_behavior !== "custom") {
                                    setPrefs((p) => ({
                                      ...p,
                                      startup_behavior: "custom",
                                    }));
                                  }
                                }
                              }}
                              wrapperClassName="w-full sm:w-52"
                            >
                              <option value="last">记住上次位置</option>
                              <option value="home">首页</option>
                              {mountedStartupOptions.length > 0 && (
                                <optgroup label="已挂载网盘">
                                  {mountedStartupOptions.map((opt) => (
                                    <option key={opt.path} value={`mount:${opt.path}`}>
                                      {opt.label}
                                    </option>
                                  ))}
                                </optgroup>
                              )}
                              {currentPath !== "/" && (
                                <option value="current">
                                  当前目录 ({currentPath})
                                </option>
                              )}
                              <option value="custom">自定义路径...</option>
                            </CgSelect>
                          </div>

                          {startupSelectValue === "custom" && (
                            <div className="flex gap-2 pt-0.5">
                              <input
                                value={prefs.startup_custom_path}
                                onChange={(e) =>
                                  setPrefs((p) => ({
                                    ...p,
                                    startup_behavior: "custom",
                                    startup_custom_path: e.target.value,
                                  }))
                                }
                                onKeyDown={(e) =>
                                  e.key === "Enter" &&
                                  void persistUserPrefs(
                                    { ...prefs, startup_behavior: "custom" },
                                    "已保存启动路径"
                                  )
                                }
                                placeholder="输入路径，如 /quark/文档"
                                className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-xs"
                              />
                              <button
                                type="button"
                                onClick={() =>
                                  void persistUserPrefs(
                                    { ...prefs, startup_behavior: "custom" },
                                    "已保存启动路径"
                                  )
                                }
                                className="cg-btn-primary shrink-0 rounded-xl px-4 py-1.5 text-[11px] font-semibold"
                              >
                                保存
                              </button>
                            </div>
                          )}
                        </div>
                      );
                    })()}

                    <div className="flex flex-wrap items-center justify-between gap-2 p-4">
                      <div className="cg-text font-semibold">默认排序</div>
                      <div className="flex w-full items-center gap-1.5 sm:w-auto">
                        <CgSelect
                          aria-label="默认排序方式"
                          value={prefs.file_sort_by}
                          onChange={(e) =>
                            void persistUserPrefs({
                              ...prefs,
                              file_sort_by: e.target.value as FileSortBy,
                            })
                          }
                          wrapperClassName="flex-1 sm:w-32 sm:flex-none"
                        >
                          <option value="name">按名称</option>
                          <option value="size">按大小</option>
                          <option value="modified">按修改时间</option>
                        </CgSelect>
                        <button
                          type="button"
                          onClick={() => {
                            const nextOrd: FileSortOrder =
                              prefs.file_sort_order === "asc" ? "desc" : "asc";
                            void persistUserPrefs({
                              ...prefs,
                              file_sort_order: nextOrd,
                            });
                          }}
                          className="cg-btn-secondary shrink-0 rounded-xl px-3 py-2 text-[11px] font-semibold"
                        >
                          {prefs.file_sort_order === "asc" ? "升序 ↑" : "降序 ↓"}
                        </button>
                      </div>
                    </div>
                  </div>
                </section>
              </>
            )}

            {/* ==================== 分区 2：传输 ==================== */}
            {section === "transfer" && (
              <>
                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">传输</div>

                  <div className="cg-card divide-y divide-[var(--cg-border)] rounded-[22px]">
                    <div className="flex flex-wrap items-center justify-between gap-2 p-4">
                      <div>
                        <div className="cg-text font-semibold">同名文件处理</div>
                        <p className="cg-text-muted mt-0.5 text-[10.5px]">
                          上传或跨盘传输遇到同名文件时的默认策略
                        </p>
                      </div>
                      <CgSelect
                        aria-label="同名文件处理"
                        value={prefs.default_conflict_policy}
                        onChange={(e) => {
                          const pol = e.target.value as ConflictPolicy;
                          const label =
                            pol === "rename"
                              ? "自动重命名"
                              : pol === "overwrite"
                                ? "覆盖原文件"
                                : "跳过";
                          void persistUserPrefs(
                            { ...prefs, default_conflict_policy: pol },
                            `同名处理已设为：${label}`
                          );
                        }}
                        wrapperClassName="w-full sm:w-40"
                      >
                        <option value="rename">自动重命名</option>
                        <option value="skip">跳过</option>
                        <option value="overwrite">覆盖原文件</option>
                      </CgSelect>
                    </div>

                    <div
                      onClick={() =>
                        void persistUserPrefs(
                          {
                            ...prefs,
                            auto_clear_completed: !prefs.auto_clear_completed,
                          },
                          !prefs.auto_clear_completed
                            ? "已开启自动清理"
                            : "已关闭自动清理"
                        )
                      }
                      className="cg-tap flex cursor-pointer items-center justify-between gap-4 p-4"
                    >
                      <div className="cg-text font-semibold">
                        完成后自动清理传输记录
                      </div>
                      <CgSwitch checked={prefs.auto_clear_completed} />
                    </div>
                  </div>
                </section>

                {/* 链接解析账号授权（视频站点账号与百度网盘授权） */}
                <section className="space-y-3" data-testid="settings-ingest-auth-section">
                  <div>
                    <div className="cg-text text-[13.5px] font-bold">链接解析账号</div>
                    <p className="cg-text-muted mt-0.5 text-[11px]">
                      管理视频站点登录凭证；夸克、阿里云盘与 Google Drive 自动复用已挂载账号，仅百度分享需单独授权
                    </p>
                  </div>
                  <IngestAuthControls
                    active={effectiveOpen && section === "transfer"}
                    onToast={onToast}
                  />
                </section>

                {/* 默认折叠：并发参数与视频保存路径等低频配置 */}
                <section className="space-y-2.5">
                  <button
                    type="button"
                    onClick={() => {
                      triggerHaptic("light");
                      setShowTransferAdvanced((v) => !v);
                    }}
                    className="cg-text-muted hover:cg-text flex w-full items-center justify-between rounded-xl px-1 py-1.5 text-[11.5px] font-medium transition-colors"
                  >
                    <span>更多高级设置</span>
                    <ChevronDown
                      className={`h-3.5 w-3.5 transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                        showTransferAdvanced ? "rotate-180" : ""
                      }`}
                    />
                  </button>

                  <CgCollapse open={showTransferAdvanced}>
                    <div className="cg-card divide-y divide-[var(--cg-border)] rounded-[22px]">
                      <div className="flex flex-wrap items-center justify-between gap-2 p-4">
                        <div>
                          <div className="cg-text font-semibold">同时传输数</div>
                          <p className="cg-text-muted mt-0.5 text-[10.5px]">
                            并发队列最大任务数
                          </p>
                        </div>
                        <CgSelect
                          aria-label="同时传输数"
                          value={String(prefs.transfer_concurrency)}
                          onChange={(e) => {
                            const n = Number(e.target.value) || 3;
                            void persistUserPrefs(
                              { ...prefs, transfer_concurrency: n },
                              `同时传输数已设为 ${n}`
                            );
                          }}
                          wrapperClassName="w-full sm:w-40"
                        >
                          {[2, 3, 4, 6, 8, 12, 16].map((n) => (
                            <option key={n} value={String(n)}>
                              {n} 个并发任务
                            </option>
                          ))}
                        </CgSelect>
                      </div>

                      <div className="flex flex-wrap items-center justify-between gap-2 p-4">
                        <span className="cg-text font-semibold">视频默认画质</span>
                        <CgSelect
                          aria-label="默认视频画质"
                          value={prefs.default_video_quality}
                          onChange={(e) => {
                            const qid = e.target.value;
                            const labelMap: Record<string, string> = {
                              best: "最高画质",
                              "1080": "1080P",
                              "720": "720P",
                              "480": "480P",
                            };
                            void persistUserPrefs(
                              { ...prefs, default_video_quality: qid },
                              `默认画质已设为：${labelMap[qid] || qid}`
                            );
                          }}
                          wrapperClassName="w-full sm:w-44"
                        >
                          <option value="best">最高画质</option>
                          <option value="1080">1080P</option>
                          <option value="720">720P</option>
                          <option value="480">480P</option>
                        </CgSelect>
                      </div>

                      {(() => {
                        const presetVideoDirs = selectableCloudDrives.map((d) => {
                          const clean = d.mount_path.replace(/\/+$/, "");
                          return {
                            path: `${clean}/Videos`,
                            label: `${getDriveDisplayLabel(d)} (${clean}/Videos)`,
                          };
                        });
                        const trimmedDir = prefs.default_video_dir.trim();
                        const isPresetDir = presetVideoDirs.some(
                          (p) => p.path === trimmedDir
                        );
                        const videoDirSelectValue = customVideoDirOpen
                          ? "__custom__"
                          : !trimmedDir
                            ? ""
                            : isPresetDir
                              ? trimmedDir
                              : "__custom__";

                        return (
                          <div className="space-y-2.5 p-4">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div>
                                <div className="cg-text font-semibold">视频保存目录</div>
                                <p className="cg-text-muted mt-0.5 text-[10.5px]">
                                  留空时默认跟随当前浏览目录
                                </p>
                              </div>
                              <CgSelect
                                aria-label="视频默认保存目录"
                                value={videoDirSelectValue}
                                onChange={(e) => {
                                  const val = e.target.value;
                                  if (val === "") {
                                    setCustomVideoDirOpen(false);
                                    void persistUserPrefs(
                                      { ...prefs, default_video_dir: "" },
                                      "保存目录已设为：跟随当前目录"
                                    );
                                  } else if (val === "__custom__") {
                                    setCustomVideoDirOpen(true);
                                  } else {
                                    setCustomVideoDirOpen(false);
                                    void persistUserPrefs(
                                      { ...prefs, default_video_dir: val },
                                      `保存目录已设为 ${val}`
                                    );
                                  }
                                }}
                                wrapperClassName="w-full sm:w-52"
                              >
                                <option value="">跟随当前目录（默认）</option>
                                {presetVideoDirs.length > 0 && (
                                  <optgroup label="已挂载网盘">
                                    {presetVideoDirs.map((opt) => (
                                      <option key={opt.path} value={opt.path}>
                                        {opt.label}
                                      </option>
                                    ))}
                                  </optgroup>
                                )}
                                <option value="__custom__">自定义路径...</option>
                              </CgSelect>
                            </div>

                            {videoDirSelectValue === "__custom__" && (
                              <div className="flex gap-2 pt-0.5">
                                <input
                                  value={prefs.default_video_dir}
                                  onChange={(e) =>
                                    setPrefs((p) => ({
                                      ...p,
                                      default_video_dir: e.target.value,
                                    }))
                                  }
                                  onKeyDown={(e) =>
                                    e.key === "Enter" &&
                                    void persistUserPrefs(prefs, "已保存")
                                  }
                                  placeholder="例如 /quark/Videos"
                                  className="cg-well min-w-0 flex-1 rounded-xl px-3 py-1.5 font-mono text-xs"
                                />
                                <button
                                  type="button"
                                  onClick={() =>
                                    void persistUserPrefs(prefs, "已保存")
                                  }
                                  className="cg-btn-primary shrink-0 rounded-xl px-4 py-1.5 text-[11px] font-semibold"
                                >
                                  保存
                                </button>
                              </div>
                            )}
                          </div>
                        );
                      })()}
                    </div>
                  </CgCollapse>
                </section>
              </>
            )}

            {/* ==================== 分区 3：网络 ==================== */}
            {section === "network" && (
              <>
                <section className="space-y-3">
                  <div>
                    <div className="cg-text text-[13.5px] font-bold">
                      网络代理
                    </div>
                    <p className="cg-text-muted mt-0.5 text-[11px]">
                      供 Google Drive 及海外视频站点（YouTube / X / Telegram / TikTok）连接分流，国内网盘始终直连；默认自动识别系统代理
                    </p>
                  </div>

                  <div className="cg-card space-y-3 rounded-[22px] p-4">
                    <div className="liquid-pill-track relative grid grid-cols-3 rounded-full p-1">
                      <div
                        style={{
                          width: "calc((100% - 8px) / 3)",
                          transform: `translate3d(${proxyIdx * 100}%, 0, 0)`,
                          transition:
                            "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                        }}
                        className="cg-slot-thumb pointer-events-none absolute top-1 bottom-1 left-1 rounded-full"
                      />
                      {PROXY_TABS.map(([m, label]) => {
                        const active = proxyMode === m;
                        return (
                          <button
                            key={m}
                            type="button"
                            onClick={() => {
                              setProxyMode(m);
                              if (m !== "manual") {
                                void (async () => {
                                  setBusy(true);
                                  try {
                                    const snap = await invoke<EngineStatusSnapshot>(
                                      "update_proxy_settings",
                                      { mode: m, manualProxy }
                                    );
                                    onStatusUpdated(snap);
                                    onToast(`网络模式已设为：${label}`);
                                  } catch (err) {
                                    onToast(String(err));
                                  } finally {
                                    setBusy(false);
                                  }
                                })();
                              }
                            }}
                            className={`cg-tap relative z-10 rounded-full py-1.5 font-medium ${
                              active ? "cg-text font-semibold" : "cg-text-muted"
                            }`}
                          >
                            {label}
                          </button>
                        );
                      })}
                    </div>

                    {proxyMode === "manual" && (
                      <div className="flex gap-2">
                        <input
                          value={manualProxy}
                          onChange={(e) => setManualProxy(e.target.value)}
                          placeholder="代理地址，如 http://127.0.0.1:7897"
                          className="cg-well min-w-0 flex-1 rounded-xl px-3 py-2 font-mono text-xs"
                        />
                        <button
                          type="button"
                          disabled={busy}
                          onClick={handleApplyProxy}
                          className="cg-btn-primary shrink-0 rounded-xl px-4 py-2 font-semibold whitespace-nowrap disabled:opacity-45"
                        >
                          应用
                        </button>
                      </div>
                    )}

                    <div className="flex flex-wrap items-center justify-between gap-2 px-0.5 text-[11px]">
                      <div className="cg-text-muted">
                        当前状态：
                        <span className="cg-text font-semibold">
                          {status?.proxy.source_label || "直连"}
                        </span>
                        {status?.google_drive.pill_text
                          ? ` · ${status.google_drive.pill_text}`
                          : ""}
                      </div>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => {
                          void (async () => {
                            setBusy(true);
                            try {
                              const snap = await invoke<EngineStatusSnapshot>(
                                "refresh_network_probe"
                              );
                              onStatusUpdated(snap);
                              onToast(
                                snap.google_drive.pill_text || "网络连通状态已刷新"
                              );
                            } catch (err) {
                              onToast(String(err));
                            } finally {
                              setBusy(false);
                            }
                          })();
                        }}
                        className="cg-btn-secondary rounded-lg px-2.5 py-1 text-[11px] font-medium disabled:opacity-50"
                      >
                        重新检测网络
                      </button>
                    </div>
                  </div>
                </section>

                {/* 高级服务与下载组件收纳在低调折叠行中 */}
                <section className="space-y-2.5">
                  <button
                    type="button"
                    onClick={() => {
                      triggerHaptic("light");
                      setShowNetworkAdvanced((v) => !v);
                    }}
                    className="cg-text-muted hover:cg-text flex w-full items-center justify-between rounded-xl px-1 py-1.5 text-[11.5px] font-medium transition-colors"
                  >
                    <span>更多高级设置</span>
                    <ChevronDown
                      className={`h-3.5 w-3.5 transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                        showNetworkAdvanced ? "rotate-180" : ""
                      }`}
                    />
                  </button>

                  <CgCollapse open={showNetworkAdvanced}>
                    <div className="space-y-2.5 text-[11.5px]">
                      <div className="cg-card-white flex items-center justify-between gap-3 rounded-2xl p-3.5">
                        <div className="min-w-0">
                          <div className="cg-text font-semibold">本地文件服务</div>
                          <div className="cg-text-muted mt-0.5 text-[11px]">
                            网盘加载异常时可尝试重启
                          </div>
                        </div>
                        <button
                          type="button"
                          disabled={busy}
                          onClick={handleRestartEngine}
                          className="cg-btn-secondary inline-flex shrink-0 items-center gap-1.5 rounded-xl px-3 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                        >
                          <RotateCcw className="h-3 w-3" />
                          <span>重启服务</span>
                        </button>
                      </div>

                      {toolchain?.platform === "windows" && (
                        <div className="cg-card-white flex flex-wrap items-center justify-between gap-2 rounded-2xl p-3.5">
                          <div className="min-w-0">
                            <div className="cg-text flex items-center gap-1.5 font-semibold">
                              <Wrench className="h-3.5 w-3.5" />
                              <span>视频下载组件</span>
                            </div>
                            <div className="cg-text-muted mt-0.5 font-mono text-[11px]">
                              yt-dlp: {toolchain.ytdlp_ready ? "已安装" : "未安装"}{" "}
                              · FFmpeg:{" "}
                              {toolchain.ffmpeg_ready ? "已安装" : "未安装"}
                            </div>
                          </div>
                          {(!toolchain.ytdlp_ready || !toolchain.ffmpeg_ready) && (
                            <button
                              type="button"
                              disabled={installingTools}
                              onClick={handleInstallToolchain}
                              className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-[11px] font-semibold"
                            >
                              {installingTools ? (
                                <DirectoryReadLoader
                                  variant="ring"
                                  size={13}
                                  color="#FFFFFF"
                                />
                              ) : (
                                <Download className="h-3 w-3" />
                              )}
                              <span>
                                {installingTools ? "安装中..." : "安装"}
                              </span>
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  </CgCollapse>
                </section>
              </>
            )}

            {/* ==================== 分区：设备 ==================== */}
            {section === "devices" && (
              <DevicesSettingsSection
                onStatusUpdated={onStatusUpdated}
                onDevicesChanged={onDevicesChanged}
                onToast={onToast}
              />
            )}

            {/* ==================== 分区 4：同步 ==================== */}
            {section === "companion" && (
              <>
                <DeviceSyncCard
                  online={embeddedIp || undefined}
                  onScan={() => openSyncTab("scan")}
                  onOpenLanSync={onOpenSync ? () => openSyncTab("generate") : undefined}
                  onToast={onToast}
                  onUnifiedSynced={async (report) => {
                    const [latest, nextStatus] = await Promise.all([
                      invoke<MountedDriveSummary[]>("list_drives").catch(() => mountedDrives),
                      invoke<EngineStatusSnapshot>("get_engine_status").catch(() => null),
                    ]);
                    setMountedDrives(latest);
                    onDrivesChanged?.(latest);
                    if (nextStatus) {
                      onStatusUpdated(nextStatus);
                      if (nextStatus.ink_color) {
                        applyInkColor(nextStatus.ink_color);
                        onInkColorChange(nextStatus.ink_color);
                      }
                      if (
                        nextStatus.theme_mode === "light" ||
                        nextStatus.theme_mode === "dark"
                      ) {
                        applyThemeMode(nextStatus.theme_mode);
                      }
                    } else if (report.applied_preferences) {
                      if (report.applied_preferences.ink_color) {
                        applyInkColor(report.applied_preferences.ink_color);
                        onInkColorChange(report.applied_preferences.ink_color);
                      }
                      if (
                        report.applied_preferences.theme_mode === "light" ||
                        report.applied_preferences.theme_mode === "dark"
                      ) {
                        applyThemeMode(report.applied_preferences.theme_mode);
                      }
                    }
                    onDevicesChanged?.();
                  }}
                  onRefresh={async () => {
                    const report = await refreshTogether();
                    const latest = await invoke<MountedDriveSummary[]>("list_drives").catch(() => mountedDrives);
                    setMountedDrives(latest);
                    onDrivesChanged?.(latest);
                    if (report.summaryText) onToast(report.summaryText);
                  }}
                />

                <details className="cg-card space-y-3 rounded-2xl p-4">
                  <summary className="cg-text cursor-pointer text-xs font-semibold">
                    更多同步方式与网盘状态
                    {(recentSyncState.lastError || mountedDrives.some(d => isSelectableCloudDrive(d) && needsAttention(d))) &&
                      <span className="ml-2 text-amber-700 dark:text-amber-300">查看异常</span>}
                  </summary>
                  {onOpenSync && (
                    <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-current/5 p-3 text-xs">
                      <div className="min-w-0">
                        <div className="cg-text font-semibold">局域网 6 位码 / 离线备份</div>
                        <p className="cg-text-muted mt-0.5 text-[11px]">
                          不使用 Tailscale 时，可在同一 Wi-Fi 下用 6 位码或离线码同步网盘与外观
                        </p>
                      </div>
                      <button
                        type="button"
                        className="cg-btn-secondary inline-flex shrink-0 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-medium"
                        onClick={() => openSyncTab("generate")}
                      >
                        <QrCode size={14} /> 打开
                      </button>
                    </div>
                  )}

                  {/* 静默同步与网盘健康状态概览 */}
                  <div className="cg-card-white space-y-2 rounded-xl p-3 text-[11px]">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-1.5">
                        <span
                          className={`inline-block h-2 w-2 rounded-full ${
                            recentSyncState.lastError ||
                            mountedDrives.some(
                              (d) => isSelectableCloudDrive(d) && needsAttention(d)
                            )
                              ? "bg-amber-500"
                              : "bg-emerald-500"
                          }`}
                        />
                        <span className="cg-text font-semibold">
                          {recentSyncState.syncing
                            ? "静默同步中"
                            : recentSyncState.lastSyncAt > 0
                              ? `网盘刷新 ${new Date(
                                  recentSyncState.lastSyncAt
                                ).toLocaleTimeString([], {
                                  hour: "2-digit",
                                  minute: "2-digit",
                                  second: "2-digit",
                                })}`
                              : "尚未刷新网盘"}
                        </span>
                      </div>
                      <button
                        type="button"
                        disabled={recentSyncState.syncing}
                        onClick={() => {
                          triggerHaptic("light");
                          void (async () => {
                            const res = await syncCloudRecentActivity(true);
                            const latestDrives = await invoke<
                              MountedDriveSummary[]
                            >("list_drives").catch(() => mountedDrives);
                            setMountedDrives(latestDrives);
                            if (res.summaryText) onToast(res.summaryText);
                          })();
                        }}
                        className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium disabled:opacity-50"
                      >
                        <RefreshCw className="h-3 w-3" />
                        <span>刷新网盘</span>
                      </button>
                    </div>

                    {mountedDrives
                      .filter((d) => isSelectableCloudDrive(d) && needsAttention(d))
                      .map((d) => (
                        <div
                          key={d.id}
                          className="flex items-start gap-1.5 rounded-lg border border-rose-200/80 bg-rose-50/80 px-2.5 py-1.5 text-rose-700"
                        >
                          <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-600" />
                          <span className="leading-snug">
                            <strong>{d.remark || d.mount_path}</strong>：
                            {d.status_message ||
                              `登录过期或连接异常（${d.status}），请在网盘管理中重新扫码或更新令牌`}
                          </span>
                        </div>
                      ))}

                    {recentSyncState.lastError && (
                      <div className="flex items-start gap-1.5 rounded-lg border border-amber-200/80 bg-amber-50/80 px-2.5 py-1.5 text-amber-800">
                        <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600" />
                        <span className="leading-snug">
                          同步提示：{recentSyncState.lastError}
                        </span>
                      </div>
                    )}
                  </div>
                </details>

                <div className="cg-divider border-t" />

                <section className="space-y-3">
                  <div className="cg-text flex items-center gap-2 text-[13.5px] font-bold">
                    <Layers className="h-4 w-4" />
                    <span>后台运行</span>
                  </div>

                  <div className="space-y-2.5">
                    <div
                      onClick={() =>
                        handleToggleResident(!closeToTray, keepAliveBg)
                      }
                      className="cg-card-white cg-tap flex cursor-pointer items-center justify-between gap-4 rounded-2xl p-4"
                    >
                      <div>
                        <div className="cg-text font-semibold">
                          关闭窗口时最小化到托盘
                        </div>
                        <p className="cg-text-muted mt-0.5 text-[11px]">
                          保持传输与联动，可在托盘菜单彻底退出
                        </p>
                      </div>
                      <CgSwitch checked={closeToTray} />
                    </div>

                    <div
                      onClick={() =>
                        handleToggleResident(closeToTray, !keepAliveBg)
                      }
                      className="cg-card-white cg-tap flex cursor-pointer items-center justify-between gap-4 rounded-2xl p-4"
                    >
                      <div>
                        <div className="cg-text font-semibold">
                          保持后台服务（Android）
                        </div>
                        <p className="cg-text-muted mt-0.5 text-[11px]">
                          切换应用后继续传输，可在通知栏停止
                        </p>
                      </div>
                      <CgSwitch checked={keepAliveBg} />
                    </div>
                  </div>
                </section>
              </>
            )}

            {/* ==================== 设置最底部：低对比度可折叠「关于 PureCloud」 ==================== */}
            <div className="pt-4 pb-1">
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  setAboutOpen((v) => !v);
                }}
                className="cg-text-subtle hover:cg-text-muted mx-auto flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] transition-colors"
              >
                <span>
                  PureCloud
                  {status?.app_version ? ` v${status.app_version}` : ""} · 关于与诊断
                </span>
                <ChevronDown
                  className={`h-3 w-3 transition-transform duration-200 ease-[cubic-bezier(0.34,1.56,0.64,1)] ${
                    aboutOpen ? "rotate-180" : ""
                  }`}
                />
              </button>

              <CgCollapse open={aboutOpen}>
                <UpdateSettings />
                <details className="cg-card mt-2.5 rounded-2xl p-3.5 text-xs leading-relaxed">
                  <summary className="cursor-pointer">版权与许可 · Copyright and license</summary>
                  <p className="mt-2">© 2026 PureCloud 著作权人 · AGPL-3.0-only</p>
                  <p className="cg-text-muted mt-1">
                    PureCloud 采用 GNU Affero 通用公共许可证第 3 版。允许商用、修改和再分发，须遵守许可条件。软件不提供担保，适用法律另有规定的除外。第三方组件保留原许可。
                  </p>
                  <pre className="mt-3 max-h-64 overflow-y-auto whitespace-pre-wrap break-words font-sans">{licenseText}</pre>
                  <details className="mt-3">
                    <summary className="cursor-pointer">第三方声明 · Third-party notices</summary>
                    <pre className="mt-2 max-h-64 overflow-y-auto whitespace-pre-wrap break-words font-sans">{thirdPartyText}</pre>
                  </details>
                </details>
                <div className="cg-card mt-2.5 space-y-2.5 rounded-2xl p-3.5 text-[11px] leading-relaxed">
                  <p className="cg-text-muted">
                    PureCloud 是一款纯净的多网盘空间，统一管理阿里云盘、夸克网盘、Google
                    Drive 以及本机与电脑文件，支持原画播放、文档轻编、格式转换与跨盘安全移动。
                  </p>
                  <div className="cg-divider cg-text-subtle space-y-1 border-t pt-2.5 font-mono text-[10.5px]">
                    <div>
                      版本：v{status?.app_version ?? "1.0.0"} · 存储内核：
                      {status?.version ?? "OpenList v4.2.9"}
                    </div>
                    {status?.base_url && (
                      <div>
                        本地服务：{status.base_url} (PID {status.pid ?? "—"})
                      </div>
                    )}
                    {status?.data_dir && (
                      <div className="break-all">
                        数据目录：{status.data_dir}（当前用户）
                      </div>
                    )}
                    {status?.proxy.no_proxy && (
                      <div className="break-all">
                        国内直连白名单：{status.proxy.no_proxy}
                      </div>
                    )}
                  </div>
                </div>
              </CgCollapse>
            </div>
              </>
            )}
            </div>
          </div>
        </div>
    </>
  );
});
