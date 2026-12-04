import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import { QRCodeSVG } from "qrcode.react";
import {
  AlertCircle,
  Check,
  ChevronDown,
  Copy,
  Download,
  Globe,
  HardDrive,
  KeyRound,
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
import type { CompanionBridgeStatus, MediaToolchainStatus } from "../../types/ingest";
import { copyTextSafe } from "../../utils/external";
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
  computeAccessibleInkPalette,
  DEFAULT_INK_COLOR,
  getCachedInkColor,
  INK_PRESETS,
  parseHexStrict,
} from "../../utils/theme";
import { DriveMountDrawer, type DrawerBrandTab } from "../Drives/DriveMountDrawer";
import { CgSelect, CgSwitch } from "../ui/Primitives";
import { DevicesSettingsSection } from "./DevicesSettingsSection";

interface SettingsModalProps {
  open?: boolean;
  status: EngineStatusSnapshot | null;
  drives?: MountedDriveSummary[];
  currentPath?: string;
  inkColor: string;
  onInkColorChange: (hex: string) => void;
  onClose?: () => void;
  onOpenSync?: () => void;
  onMountedDrive?: (mounted: MountedDriveSummary) => void;
  onDrivesChanged?: (list: MountedDriveSummary[]) => void;
  onRefreshProbe?: () => Promise<void>;
  onStatusUpdated: (snap: EngineStatusSnapshot) => void;
  onBridgeUpdated?: (bridge: CompanionBridgeStatus) => void;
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

export const SettingsModal = memo(function SettingsModal(props: SettingsModalProps) {
  const storeOpen = useSettingsOpen();
  const initialSection = useSettingsInitialSection();
  const initialDriveBrand = useSettingsDriveBrand();
  const isOpen = props.open ?? storeOpen;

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
          className="fixed inset-0 z-50 flex items-end justify-center p-0 sm:items-center sm:p-4"
        >
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.18 }}
            onClick={() => {
              triggerHaptic("light");
              handleClose();
            }}
            style={{ backgroundColor: "rgba(15, 23, 42, 0.28)" }}
            className="cg-gpu-layer fixed inset-0"
          />

          <motion.div
            initial={{ opacity: 0, y: 24 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 16 }}
            transition={SPRING_SHEET_ELASTIC}
            className="liquid-glass-elevated cg-gpu-layer cg-text relative z-10 flex h-[90vh] w-full max-w-3xl flex-col overflow-hidden rounded-t-[28px] sm:h-[min(84vh,680px)] sm:flex-row sm:rounded-[26px]"
          >
            <SettingsModalContent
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
              onRefreshProbe={props.onRefreshProbe}
              onStatusUpdated={props.onStatusUpdated}
              onBridgeUpdated={props.onBridgeUpdated}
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
  onRefreshProbe,
  onStatusUpdated,
  onBridgeUpdated,
  onDevicesChanged,
  onToast,
}: Omit<SettingsModalProps, "open" | "onClose"> & {
  initialSection?: SettingsSection;
  initialDriveBrand?: DrawerBrandTab;
  onClose: () => void;
}) {
  const [section, setSection] = useState<SettingsSection>(initialSection);
  const [aboutOpen, setAboutOpen] = useState(false);
  const [showCustomColor, setShowCustomColor] = useState(false);
  const [showNetworkAdvanced, setShowNetworkAdvanced] = useState(false);
  const [showCompanionAdvanced, setShowCompanionAdvanced] = useState(false);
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

  // Pure 系列实时同步中枢状态与表单（默认空串：不偏向任何网盘，不自动创建 Pure Series）
  const [bridgeStatus, setBridgeStatus] = useState<CompanionBridgeStatus | null>(null);
  const [bridgeEnabled, setBridgeEnabled] = useState(true);
  const [bridgePort, setBridgePort] = useState("5245");
  const [bridgeAllowLan, setBridgeAllowLan] = useState(true);
  const [syncRoot, setSyncRoot] = useState("");
  const [createSyncDirOnSave, setCreateSyncDirOnSave] = useState(true);
  const [savingBridge, setSavingBridge] = useState(false);
  const [showBridgeQr, setShowBridgeQr] = useState(false);
  const [mountedDrives, setMountedDrives] = useState<MountedDriveSummary[]>(
    () => externalDrives ?? []
  );
  const recentSyncState = useRecentCloudSyncState();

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
  const onBridgeUpdatedRef = useRef(onBridgeUpdated);
  onBridgeUpdatedRef.current = onBridgeUpdated;
  const loadedBridgeRef = useRef(false);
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

  const loadBridgeStatus = useCallback(async () => {
    if (loadedBridgeRef.current) return;
    loadedBridgeRef.current = true;
    try {
      const br = await invoke<CompanionBridgeStatus>("bridge_get_status");
      setBridgeStatus(br);
      setBridgeEnabled(br.config.enabled);
      setBridgePort(String(br.config.port));
      setBridgeAllowLan(br.config.allow_lan);
      setSyncRoot((br.sync_root || br.config.sync_root || "").trim());
      onBridgeUpdatedRef.current?.(br);
    } catch {
      loadedBridgeRef.current = false;
    }
  }, []);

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
      } else if (section === "companion") {
        void loadBridgeStatus();
      }
    }, 140);
    return () => window.clearTimeout(timer);
  }, [section, externalDrives, loadBridgeStatus, loadToolchainStatus]);

  useEffect(() => {
    return () => {
      if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
    };
  }, []);

  const persistInkColor = async (normalizedHex: string, toastLabel?: string) => {
    try {
      const snap = await invoke<EngineStatusSnapshot>("update_ui_preferences", {
        inkColor: normalizedHex,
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

  const normalizedSyncRootPreview = useMemo(() => {
    const raw = syncRoot.trim().replace(/\\/g, "/").replace(/\/+$/, "");
    if (!raw || raw === "/") return "";
    return raw.startsWith("/") ? raw : `/${raw}`;
  }, [syncRoot]);

  const syncDriveOptions = useMemo(() => {
    const list = selectableCloudDrives.map((d) => {
      const mountClean = d.mount_path.replace(/\/+$/, "");
      return {
        value: `${mountClean}/Pure Series`,
        label: `${getDriveDisplayLabel(d)} (${mountClean})`,
      };
    });
    return list;
  }, [selectableCloudDrives]);

  const hasCustomExistingSyncRoot = Boolean(
    normalizedSyncRootPreview &&
      !syncDriveOptions.some((o) => o.value === normalizedSyncRootPreview)
  );

  const handleSaveBridgeConfig = async (
    regenerateToken = false,
    options?: { overrideSyncRoot?: string; createDir?: boolean }
  ) => {
    const parsedPort = Number.parseInt(bridgePort, 10) || 5245;
    const rawTarget = (options?.overrideSyncRoot ?? syncRoot).trim();
    const shouldCreateDir = Boolean(
      options?.createDir && rawTarget && rawTarget !== "/"
    );
    setSavingBridge(true);
    try {
      const updated = await invoke<CompanionBridgeStatus>("bridge_update_config", {
        input: {
          enabled: bridgeEnabled,
          port: parsedPort,
          allow_lan: bridgeAllowLan,
          sync_root: rawTarget,
          regenerate_token: regenerateToken,
          create_sync_dir: shouldCreateDir,
        },
      });
      setBridgeStatus(updated);
      setBridgePort(String(updated.config.port));
      setBridgeAllowLan(updated.config.allow_lan);
      setSyncRoot((updated.sync_root || updated.config.sync_root || "").trim());
      onBridgeUpdated?.(updated);
      if (regenerateToken) {
        onToast("已重置配对令牌");
      } else if (shouldCreateDir) {
        onToast(`已保存同步位置并创建目录：${updated.sync_root || rawTarget}`);
      } else if (!rawTarget) {
        onToast("已设为暂不指定同步网盘（不会自动创建目录）");
      } else {
        onToast("同步设置已保存");
      }
    } catch (err) {
      loadedBridgeRef.current = false;
      void loadBridgeStatus();
      onToast(String(err));
    } finally {
      setSavingBridge(false);
    }
  };

  const handleCopyBridgeUri = async () => {
    if (!bridgeStatus) return;
    const targetUri = bridgeAllowLan
      ? bridgeStatus.qr_pairing_uri
      : bridgeStatus.connection_uri;
    const ok = await copyTextSafe(targetUri);
    onToast(ok ? "已复制统一连接码（PureView / PureRead / PureNote 通用）" : "复制失败，请重试");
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
      <aside className="cg-divider hidden w-[184px] shrink-0 flex-col border-r bg-[#F7F8FA] p-4 sm:flex">
        <div className="cg-text mb-4 px-2.5 pt-0.5 text-[15px] font-bold tracking-tight">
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
                onClick={() => {
                  triggerHaptic("light");
                  setSection(item.key);
                }}
                className={`cg-tap relative flex w-full items-center gap-2.5 rounded-xl px-3 py-2.5 text-left ${
                  active
                    ? "liquid-glass cg-text font-semibold"
                    : "cg-text-strong hover:bg-white/75"
                }`}
              >
                {active && (
                  <span
                    aria-hidden="true"
                    style={{ backgroundColor: "var(--cg-ink)" }}
                    className="absolute top-2 bottom-2 left-1 w-[3px] rounded-full"
                  />
                )}
                <Icon
                  className={`ml-0.5 h-4 w-4 shrink-0 ${
                    active ? "cg-text" : "cg-text-muted"
                  }`}
                />
                <span className="truncate text-[13px]">{item.label}</span>
              </button>
            );
          })}
        </nav>
      </aside>

      {/* ==================== 右侧设置内容 ==================== */}
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden bg-white">
        {/* 顶栏 */}
        <div className="cg-divider shrink-0 border-b bg-[#FAFBFD] px-5 py-3.5 sm:px-6 sm:py-4">
          <div className="mx-auto mb-3 h-1 w-10 rounded-full bg-slate-900/14 sm:hidden" />
          <div className="flex items-center justify-between gap-2">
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
              className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-xl"
              title="关闭"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {/* 移动端横向分类切换 */}
          <div className="liquid-pill-track no-scrollbar mt-3 flex items-center gap-0.5 overflow-x-auto rounded-xl p-0.5 sm:hidden">
            {SETTINGS_NAV.map((item) => {
              const active = section === item.key;
              return (
                <button
                  key={item.key}
                  type="button"
                  onClick={() => setSection(item.key)}
                  className={`cg-tap flex-1 shrink-0 rounded-[9px] px-2.5 py-1.5 text-[11.5px] whitespace-nowrap ${
                    active
                      ? "bg-white cg-text font-semibold shadow-2xs"
                      : "cg-text-muted font-medium"
                  }`}
                >
                  {item.label}
                </button>
              );
            })}
          </div>
        </div>

          {/* 滚动设置表单区 */}
          <div className="flex-1 space-y-5 overflow-y-auto p-5 text-xs sm:p-6">
            {!bodyReady ? (
              <div className="space-y-4">
                <div className="h-5 w-44 rounded-lg bg-slate-100" />
                <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
                  <div className="h-14 rounded-2xl bg-slate-100/80" />
                  <div className="h-14 rounded-2xl bg-slate-100/80" />
                  <div className="h-14 rounded-2xl bg-slate-100/80" />
                </div>
                <div className="h-24 rounded-2xl bg-slate-100/75" />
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
                <section className="space-y-3.5">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="cg-text text-[13.5px] font-bold">
                        主题色
                      </div>
                      <p className="cg-text-muted mt-0.5 text-[11px]">
                        切换文字、图标与按钮颜色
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
                              "曜石黑"
                            )
                          }
                          className="cg-btn-secondary shrink-0 rounded-xl px-3 py-1.5 text-[11px] font-semibold"
                        >
                          恢复默认
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          triggerHaptic("light");
                          setShowCustomColor((v) => !v);
                        }}
                        className="cg-btn-ghost shrink-0 rounded-xl px-2.5 py-1.5 text-[11px] font-medium"
                      >
                        {showCustomColor ? "收起自定义" : "自定义颜色"}
                      </button>
                    </div>
                  </div>

                  {/* 6 款色板 */}
                  <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
                    {INK_PRESETS.map((preset) => {
                      const selected =
                        inkColor.toUpperCase() === preset.hex.toUpperCase();
                      return (
                        <button
                          key={preset.id}
                          type="button"
                          onClick={() =>
                            handleSelectColor(preset.hex, true, preset.name)
                          }
                          className={`cg-tap flex items-center gap-3 rounded-2xl border p-3 text-left ${
                            selected
                              ? "liquid-glass border-[var(--cg-ink)] ring-1 ring-[var(--cg-ink)]/15"
                              : "cg-card-white hover:border-slate-900/20"
                          }`}
                        >
                          <span
                            style={{
                              backgroundColor: preset.hex,
                              boxShadow: `0 3px 8px -2px ${preset.hex}55, inset 0 1px 0 rgba(255,255,255,0.28)`,
                            }}
                            className="relative flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
                          >
                            {selected && (
                              <Check className="h-4 w-4 stroke-[2.8] text-white" />
                            )}
                          </span>
                          <div className="min-w-0 flex-1">
                            <div
                              style={{ color: preset.hex }}
                              className="truncate text-xs font-bold"
                            >
                              {preset.shortName}
                            </div>
                          </div>
                        </button>
                      );
                    })}
                  </div>

                  {/* 自定义取色（默认折叠，保持外观区极简） */}
                  {showCustomColor && (
                    <div className="cg-card flex flex-wrap items-center gap-2.5 rounded-2xl p-3">
                      <label
                        title="自定义颜色"
                        className="relative flex h-9 w-11 shrink-0 cursor-pointer items-center justify-center overflow-hidden rounded-xl border border-black/15 shadow-xs"
                        style={{ backgroundColor: palette.effectiveHex }}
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
                        className="cg-well min-w-[130px] flex-1 rounded-xl bg-white px-3 py-2 font-mono text-xs"
                      />
                      <button
                        type="button"
                        onClick={handleApplyHexDraft}
                        className="cg-btn-primary shrink-0 rounded-xl px-4 py-2 text-xs font-semibold"
                      >
                        应用
                      </button>
                    </div>
                  )}

                  {palette.autoAdjusted && (
                    <div className="cg-text-subtle px-0.5 text-[11px]">
                      已自动加深浅色以保证文字清晰
                    </div>
                  )}
                </section>

                <div className="cg-divider border-t" />

                {/* 启动位置与默认排序（Pure 下拉框统一收纳） */}
                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">
                    浏览
                  </div>

                  <div className="cg-card divide-y divide-slate-900/[0.06] rounded-2xl">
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
                                className="cg-well min-w-0 flex-1 rounded-xl bg-white px-3 py-1.5 font-mono text-xs"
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

            {/* ==================== 分区 2：传输（Pure 下拉表单收纳） ==================== */}
            {section === "transfer" && (
              <>
                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">传输</div>

                  <div className="cg-card divide-y divide-slate-900/[0.06] rounded-2xl">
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
                        {[2, 3, 4, 6, 8].map((n) => (
                          <option key={n} value={String(n)}>
                            {n} 个并发任务
                          </option>
                        ))}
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

                <div className="cg-divider border-t" />

                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">
                    视频保存
                  </div>

                  <div className="cg-card divide-y divide-slate-900/[0.06] rounded-2xl">
                    <div className="flex flex-wrap items-center justify-between gap-2 p-4">
                      <span className="cg-text font-semibold">默认画质</span>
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
                              <div className="cg-text font-semibold">保存目录</div>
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
                                className="cg-well min-w-0 flex-1 rounded-xl bg-white px-3 py-1.5 font-mono text-xs"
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

                    <div
                      onClick={() =>
                        void persistUserPrefs(
                          {
                            ...prefs,
                            default_save_companion_meta:
                              !prefs.default_save_companion_meta,
                          },
                          !prefs.default_save_companion_meta
                            ? "已开启同时保存字幕与章节"
                            : "已关闭"
                        )
                      }
                      className="cg-tap flex cursor-pointer items-center justify-between gap-4 p-4"
                    >
                      <div>
                        <div className="cg-text font-semibold">
                          同时保存字幕与章节
                        </div>
                        <p className="cg-text-muted mt-0.5 text-[10.5px]">
                          保存学习课程时建议开启
                        </p>
                      </div>
                      <CgSwitch checked={prefs.default_save_companion_meta} />
                    </div>
                  </div>
                </section>
              </>
            )}

            {/* ==================== 分区 3：网络 ==================== */}
            {section === "network" && (
              <>
                <section className="space-y-3">
                  <div className="cg-text text-[13.5px] font-bold">
                    网络代理
                  </div>

                  <div className="cg-card space-y-3 rounded-2xl p-4">
                    <div className="liquid-pill-track relative grid grid-cols-3 rounded-xl p-1">
                      <div
                        style={{
                          width: "calc((100% - 8px) / 3)",
                          transform: `translate3d(${proxyIdx * 100}%, 0, 0)`,
                          transition:
                            "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)",
                        }}
                        className="pointer-events-none absolute top-1 bottom-1 left-1 rounded-lg bg-white shadow-2xs"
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
                            className={`cg-tap relative z-10 rounded-lg py-1.5 font-medium ${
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
                          className="cg-well min-w-0 flex-1 rounded-xl bg-white px-3 py-2 font-mono text-xs"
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
                    <span>高级维护与组件</span>
                    <ChevronDown
                      className={`h-3.5 w-3.5 transition-transform duration-150 ${
                        showNetworkAdvanced ? "rotate-180" : ""
                      }`}
                    />
                  </button>

                  {showNetworkAdvanced && (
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
                  )}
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

            {/* ==================== 分区 4：联动 ==================== */}
            {section === "companion" && (
              <>
                {onOpenSync && (
                  <>
                    <section className="cg-card-white flex flex-wrap items-center justify-between gap-3 rounded-2xl p-4">
                      <div className="flex min-w-0 items-center gap-3">
                        <span className="cg-ink-tint flex h-9 w-9 shrink-0 items-center justify-center rounded-xl">
                          <QrCode className="cg-text h-4.5 w-4.5" />
                        </span>
                        <div className="min-w-0">
                          <div className="cg-text text-[13px] font-bold">
                            扫码同步
                          </div>
                          <p className="cg-text-muted mt-0.5 text-[11px]">
                            在电脑与手机间同步已登录的网盘与外观设置
                          </p>
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => {
                          triggerHaptic("light");
                          onClose();
                          window.requestAnimationFrame(() => onOpenSync());
                        }}
                        className="cg-btn-primary shrink-0 rounded-xl px-3.5 py-2 text-xs font-semibold"
                      >
                        打开
                      </button>
                    </section>
                    <div className="cg-divider border-t" />
                  </>
                )}

                <section className="space-y-3">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="cg-text text-[13.5px] font-bold">
                        Pure 系列同步
                      </div>
                      <p className="cg-text-muted mt-0.5 text-[11px]">
                        为 PureView · PureRead · PureNote 选择统一同步网盘
                      </p>
                    </div>
                    <CgSwitch
                      checked={bridgeEnabled}
                      onChange={(next) => {
                        setBridgeEnabled(next);
                        void (async () => {
                          const parsedPort = Number.parseInt(bridgePort, 10) || 5245;
                          const targetRoot = syncRoot.trim();
                          setSavingBridge(true);
                          try {
                            const updated = await invoke<CompanionBridgeStatus>(
                              "bridge_update_config",
                              {
                                input: {
                                  enabled: next,
                                  port: parsedPort,
                                  allow_lan: bridgeAllowLan,
                                  sync_root: targetRoot,
                                  regenerate_token: false,
                                  create_sync_dir: false,
                                },
                              }
                            );
                            setBridgeStatus(updated);
                            onBridgeUpdated?.(updated);
                            onToast(next ? "已开启 Pure 系列同步中枢" : "已关闭同步中枢");
                          } catch (err) {
                            onToast(String(err));
                          } finally {
                            setSavingBridge(false);
                          }
                        })();
                      }}
                      label="启用同步中枢"
                    />
                  </div>

                  <div className="cg-card space-y-3.5 rounded-2xl p-4">
                    {/* 同步网盘选择（Pure 下拉框收纳：支持任意已挂载网盘，绝不自动建目录） */}
                    <div className="cg-card-white space-y-3 rounded-xl p-3.5">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div>
                          <div className="cg-text text-xs font-semibold">
                            同步网盘
                          </div>
                          <p className="cg-text-muted mt-0.5 text-[10.5px]">
                            仅在选定网盘根下使用 Pure Series 目录，不自动创建到其他网盘
                          </p>
                        </div>
                        <CgSelect
                          aria-label="选择同步网盘"
                          value={normalizedSyncRootPreview}
                          onChange={(e) => setSyncRoot(e.target.value)}
                          wrapperClassName="w-full sm:w-52"
                        >
                          <option value="">暂不指定（不自动创建）</option>
                          {syncDriveOptions.length > 0 && (
                            <optgroup label="已挂载网盘">
                              {syncDriveOptions.map((opt) => (
                                <option key={opt.value} value={opt.value}>
                                  {opt.label}
                                </option>
                              ))}
                            </optgroup>
                          )}
                          {hasCustomExistingSyncRoot && (
                            <optgroup label="当前配置">
                              <option value={normalizedSyncRootPreview}>
                                {normalizedSyncRootPreview}
                              </option>
                            </optgroup>
                          )}
                        </CgSelect>
                      </div>

                      {syncDriveOptions.length === 0 && (
                        <div className="cg-divider flex items-center justify-between gap-2 border-t pt-2.5 text-[11px]">
                          <span className="cg-text-muted">
                            还没有已挂载的网盘，请先挂载任意网盘后再选择
                          </span>
                          <button
                            type="button"
                            onClick={() => setSection("drives")}
                            className="cg-text shrink-0 font-semibold hover:underline"
                          >
                            去挂载 →
                          </button>
                        </div>
                      )}

                      {normalizedSyncRootPreview ? (
                        <div className="cg-divider space-y-2.5 border-t pt-2.5">
                          <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                            <span className="cg-text-muted">同步路径</span>
                            <span className="cg-text font-mono text-[11px] font-semibold">
                              {normalizedSyncRootPreview}
                            </span>
                          </div>
                          <div
                            onClick={() => setCreateSyncDirOnSave((v) => !v)}
                            className="cg-tap flex cursor-pointer items-center justify-between gap-3"
                          >
                            <div className="min-w-0">
                              <div className="cg-text text-[11.5px] font-medium">
                                保存时立即创建 Pure Series 文件夹
                              </div>
                              <p className="cg-text-muted text-[10.5px]">
                                关闭则仅记录配置，等待子应用首次写入时按需创建
                              </p>
                            </div>
                            <CgSwitch checked={createSyncDirOnSave} />
                          </div>
                        </div>
                      ) : (
                        <div className="cg-divider cg-text-muted border-t pt-2.5 text-[11px]">
                          未指定同步网盘，PureCloud 不会主动向任何网盘创建文件夹。
                        </div>
                      )}

                      <div className="flex justify-end pt-0.5">
                        <button
                          type="button"
                          disabled={savingBridge}
                          onClick={() =>
                            handleSaveBridgeConfig(false, {
                              createDir:
                                Boolean(normalizedSyncRootPreview) &&
                                createSyncDirOnSave,
                            })
                          }
                          className="cg-btn-primary inline-flex items-center gap-1.5 rounded-xl px-4 py-1.5 text-xs font-semibold disabled:opacity-50"
                        >
                          {savingBridge && (
                            <DirectoryReadLoader
                              variant="ring"
                              size={13}
                              color="#FFFFFF"
                            />
                          )}
                          <span>
                            {normalizedSyncRootPreview && createSyncDirOnSave
                              ? "保存并创建目录"
                              : "保存设置"}
                          </span>
                        </button>
                      </div>
                    </div>

                    {/* 静默同步与网盘健康状态概览（不转圈、不闪烁，进设置一眼可知同步结果与异常原因） */}
                    <div className="cg-card-white space-y-2 rounded-xl p-3 text-[11px]">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-1.5">
                          <span
                            className={`inline-block h-2 w-2 rounded-full ${
                              recentSyncState.lastError ||
                              bridgeStatus?.last_error ||
                              mountedDrives.some(
                                (d) => !d.disabled && d.status !== "work"
                              )
                                ? "bg-amber-500"
                                : "bg-emerald-500"
                            }`}
                          />
                          <span className="cg-text font-semibold">
                            {recentSyncState.syncing
                              ? "静默同步中"
                              : recentSyncState.lastSyncAt > 0
                                ? `最近同步：${new Date(
                                    recentSyncState.lastSyncAt
                                  ).toLocaleTimeString([], {
                                    hour: "2-digit",
                                    minute: "2-digit",
                                    second: "2-digit",
                                  })}`
                                : "尚未执行近期记录同步"}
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
                              loadedBridgeRef.current = false;
                              await loadBridgeStatus();
                              if (res.summaryText) onToast(res.summaryText);
                            })();
                          }}
                          className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium disabled:opacity-50"
                        >
                          <RefreshCw className="h-3 w-3" />
                          <span>立即同步</span>
                        </button>
                      </div>

                      {mountedDrives
                        .filter((d) => !d.disabled && d.status !== "work")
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

                      {bridgeStatus?.last_error && (
                        <div className="flex items-start gap-1.5 rounded-lg border border-rose-200/80 bg-rose-50/80 px-2.5 py-1.5 text-rose-700">
                          <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-600" />
                          <span className="leading-snug">
                            中枢服务异常：{bridgeStatus.last_error}
                          </span>
                        </div>
                      )}
                    </div>

                    {bridgeStatus && (
                      <div className="space-y-2.5 text-[11px]">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex flex-wrap items-center gap-2">
                            <div className="flex items-center gap-1.5">
                              <span
                                className={`inline-block h-2 w-2 rounded-full ${
                                  bridgeStatus.running
                                    ? "bg-emerald-500"
                                    : "bg-slate-300"
                                }`}
                              />
                              <span className="cg-text font-semibold">
                                {bridgeStatus.running
                                  ? "同步中枢运行中"
                                  : "同步中枢未运行"}
                              </span>
                            </div>
                            <span className="cg-text-subtle font-mono text-[10.5px]">
                              Note #{bridgeStatus.revisions.purenote} · Read #
                              {bridgeStatus.revisions.pureread} · View #
                              {bridgeStatus.revisions.pureview}
                            </span>
                          </div>
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              onClick={handleCopyBridgeUri}
                              className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                            >
                              <Copy className="h-3 w-3" />
                              <span>复制连接码</span>
                            </button>
                            <button
                              type="button"
                              onClick={() => {
                                triggerHaptic("light");
                                setShowBridgeQr((v) => !v);
                              }}
                              className="cg-btn-secondary inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                            >
                              <QrCode className="h-3 w-3" />
                              <span>
                                {showBridgeQr ? "收起二维码" : "配对二维码"}
                              </span>
                            </button>
                          </div>
                        </div>

                        {showBridgeQr && (
                          <div className="flex flex-col items-center gap-2 pt-2">
                            <div className="rounded-2xl border border-slate-900/10 bg-white p-3 shadow-xs">
                              <QRCodeSVG
                                value={
                                  bridgeAllowLan
                                    ? bridgeStatus.qr_pairing_uri
                                    : bridgeStatus.connection_uri
                                }
                                size={164}
                                level="M"
                              />
                            </div>
                            <span className="cg-text-muted text-center text-[10.5px]">
                              使用手机端 PureView · PureRead · PureNote 扫码或粘贴连接码即可绑定
                            </span>
                          </div>
                        )}
                      </div>
                    )}

                    {/* 技术参数默认折叠收纳，保持主视图纯净 */}
                    <div className="cg-divider border-t pt-2">
                      <button
                        type="button"
                        onClick={() => {
                          triggerHaptic("light");
                          setShowCompanionAdvanced((v) => !v);
                        }}
                        className="cg-text-muted hover:cg-text flex w-full items-center justify-between py-1 text-[11px] font-medium transition-colors"
                      >
                        <span>高级同步与技术参数</span>
                        <ChevronDown
                          className={`h-3.5 w-3.5 transition-transform duration-150 ${
                            showCompanionAdvanced ? "rotate-180" : ""
                          }`}
                        />
                      </button>

                      {showCompanionAdvanced && (
                        <div className="mt-3 space-y-3">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="cg-text-muted text-[11px]">端口</span>
                              <input
                                value={bridgePort}
                                onChange={(e) => setBridgePort(e.target.value)}
                                className="cg-well w-18 rounded-xl bg-white px-2 py-1 text-center font-mono text-xs"
                              />
                              <button
                                type="button"
                                onClick={() => {
                                  triggerHaptic("light");
                                  setBridgeAllowLan((v) => !v);
                                }}
                                className={`cg-tap rounded-xl border px-2.5 py-1 text-[11px] ${
                                  bridgeAllowLan
                                    ? "border-[var(--cg-ink)] bg-white cg-text font-semibold"
                                    : "cg-divider cg-text-muted bg-white/70"
                                }`}
                              >
                                局域网 / Tailscale 跨设备接入
                              </button>
                            </div>

                            <div className="flex items-center gap-1.5">
                              <button
                                type="button"
                                disabled={savingBridge}
                                onClick={() =>
                                  handleSaveBridgeConfig(true, { createDir: false })
                                }
                                className="cg-btn-secondary inline-flex items-center gap-1 rounded-xl px-2.5 py-1.5 text-[11px] font-semibold"
                              >
                                <KeyRound className="h-3 w-3" />
                                <span>重置令牌</span>
                              </button>
                              <button
                                type="button"
                                disabled={savingBridge}
                                onClick={() =>
                                  handleSaveBridgeConfig(false, { createDir: false })
                                }
                                className="cg-btn-primary inline-flex items-center gap-1 rounded-xl px-3.5 py-1.5 text-xs font-semibold disabled:opacity-50"
                              >
                                {savingBridge && (
                                  <DirectoryReadLoader
                                    variant="ring"
                                    size={13}
                                    color="#FFFFFF"
                                  />
                                )}
                                <span>应用网络参数</span>
                              </button>
                            </div>
                          </div>

                          {bridgeStatus && (
                            <div className="cg-card-white grid grid-cols-1 gap-1.5 rounded-xl p-3 font-mono text-[10.5px] sm:grid-cols-3">
                              <div className="truncate">
                                <span className="cg-text-subtle font-sans">本机：</span>
                                <span className="cg-text font-semibold">
                                  {bridgeStatus.local_endpoint}
                                </span>
                              </div>
                              <div className="truncate">
                                <span className="cg-text-subtle font-sans">局域网：</span>
                                <span className="cg-text">
                                  {bridgeStatus.lan_endpoint ?? "未开启"}
                                </span>
                              </div>
                              <div className="truncate">
                                <span className="cg-text-subtle font-sans">Tailscale：</span>
                                <span className="cg-text">
                                  {bridgeStatus.tailscale_endpoint ?? "未检测到"}
                                </span>
                              </div>
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                </section>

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
                  {status?.app_version ? ` v${status.app_version}` : ""} · 关于
                </span>
                <ChevronDown
                  className={`h-3 w-3 transition-transform duration-150 ${
                    aboutOpen ? "rotate-180" : ""
                  }`}
                />
              </button>

              {aboutOpen && (
                <div className="cg-card mt-2.5 space-y-2.5 rounded-2xl p-3.5 text-[11px] leading-relaxed">
                  <p className="cg-text-muted">
                    PureCloud 是一款纯净的多网盘空间，统一管理阿里云盘、夸克网盘、Google
                    Drive 以及本机与电脑文件，支持原画播放、文档轻编、格式转换与跨盘安全移动。
                  </p>
                  <div className="cg-divider cg-text-subtle space-y-1 border-t pt-2.5 font-mono text-[10.5px]">
                    <div>
                      版本：v{status?.app_version ?? "0.5.11"} · 存储内核：
                      {status?.version ?? "OpenList v4.2.9"}
                    </div>
                    {status?.base_url && (
                      <div>
                        本地服务：{status.base_url} (PID {status.pid ?? "—"})
                      </div>
                    )}
                    {status?.data_dir && (
                      <div className="break-all">
                        数据目录：{status.data_dir}（便携独立，不写入 AppData）
                      </div>
                    )}
                    {status?.proxy.no_proxy && (
                      <div className="break-all">
                        国内直连白名单：{status.proxy.no_proxy}
                      </div>
                    )}
                  </div>
                </div>
              )}
            </div>
              </>
            )}
          </div>
        </div>
    </>
  );
});
