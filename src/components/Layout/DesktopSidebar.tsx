import { memo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import {
  HardDrive,
  Monitor,
  PanelLeftClose,
  Plus,
  RefreshCw,
  Settings2,
  ShoppingBasket,
  Smartphone,
  Sparkles,
  Wifi,
  WifiOff,
} from "lucide-react";
import type { DriveTabFilter, MountedDriveSummary } from "../../types/cloud";
import type { EngineStatusSnapshot } from "../../types/engine";
import { GdriveAuthLoader } from "../Loaders/LdrsIndicators";
import { DriveBrandIcon } from "../ui/FileTypeIcon";
import {
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
} from "./DesktopWindowControls";

export const DESKTOP_SIDEBAR_MIN_WIDTH = 188;
export const DESKTOP_SIDEBAR_MAX_WIDTH = 420;
export const DESKTOP_SIDEBAR_DEFAULT_WIDTH = 252;

export interface DriveNavTabItem {
  key: DriveTabFilter;
  label: string;
  mobileLabel: string;
  rootPath: string;
}

interface DesktopSidebarProps {
  visibleDriveTabs: DriveNavTabItem[];
  activeTab: DriveTabFilter;
  drives: MountedDriveSummary[];
  engineStatus: EngineStatusSnapshot | null;
  probingVpn: boolean;
  gdriveOk: boolean;
  hasConfiguredGdrive: boolean;
  isAndroidApp?: boolean;
  localPermissionGranted?: boolean;
  computerConfigured?: boolean;
  stagingCount: number;
  collapsed?: boolean;
  sidebarWidth?: number;
  onPreviewSidebarWidth?: (nextWidth: number) => void;
  onCommitSidebarWidth?: (nextWidth: number) => void;
  onResetSidebarWidth?: () => void;
  onToggleCollapse?: () => void;
  onSelectDriveTab: (tab: DriveTabFilter) => void;
  onPrefetchDir: (path: string) => void;
  onOpenMountWizard: (brand?: DriveTabFilter) => void;
  onOpenSettings: () => void;
  onToggleBasket: () => void;
  onRefreshProbe: () => void;
}

function resolveTabDriveKind(tab: DriveNavTabItem, drives: MountedDriveSummary[]) {
  if (tab.key === "all") return "all" as const;
  if (tab.key === "aliyun" || tab.key === "quark" || tab.key === "gdrive") {
    return tab.key;
  }
  const matched = drives.find((d) => d.mount_path === tab.rootPath);
  return matched?.kind ?? ("other" as const);
}

export const DesktopSidebar = memo(function DesktopSidebar({
  visibleDriveTabs,
  activeTab,
  drives,
  engineStatus,
  probingVpn,
  gdriveOk,
  hasConfiguredGdrive,
  isAndroidApp = false,
  localPermissionGranted = false,
  computerConfigured = false,
  stagingCount,
  collapsed = false,
  sidebarWidth = DESKTOP_SIDEBAR_DEFAULT_WIDTH,
  onPreviewSidebarWidth,
  onCommitSidebarWidth,
  onResetSidebarWidth,
  onToggleCollapse,
  onSelectDriveTab,
  onPrefetchDir,
  onOpenMountWizard,
  onOpenSettings,
  onToggleBasket,
  onRefreshProbe,
}: DesktopSidebarProps) {
  const [resizing, setResizing] = useState(false);
  const asideRef = useRef<HTMLElement | null>(null);
  const dragStateRef = useRef<{
    startX: number;
    startWidth: number;
    lastWidth: number;
  } | null>(null);

  const mountedCount = drives.filter(
    (d) => !d.disabled && d.show_on_home !== false
  ).length;

  const handleResizePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const currentW =
      asideRef.current?.getBoundingClientRect().width || sidebarWidth;
    dragStateRef.current = {
      startX: e.clientX,
      startWidth: currentW,
      lastWidth: currentW,
    };
    setResizing(true);
    e.currentTarget.setPointerCapture(e.pointerId);
    document.body.style.cursor = "col-resize";
  };

  const handleResizePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const state = dragStateRef.current;
    if (!state) return;
    const clamped = Math.round(
      Math.max(
        DESKTOP_SIDEBAR_MIN_WIDTH,
        Math.min(DESKTOP_SIDEBAR_MAX_WIDTH, state.startWidth + (e.clientX - state.startX))
      )
    );
    if (clamped !== state.lastWidth) {
      state.lastWidth = clamped;
      onPreviewSidebarWidth?.(clamped);
    }
  };

  const handleResizePointerEnd = (e: ReactPointerEvent<HTMLDivElement>) => {
    const state = dragStateRef.current;
    if (!state) return;
    dragStateRef.current = null;
    setResizing(false);
    document.body.style.cursor = "";
    try {
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId);
      }
    } catch {
      // 忽略已释放的指针捕获
    }
    onCommitSidebarWidth?.(state.lastWidth);
  };

  if (collapsed) {
    return null;
  }

  return (
    <aside
      ref={asideRef}
      style={{ width: "var(--cg-sidebar-width, 252px)" }}
      className="cg-rail-bg relative z-20 hidden h-full shrink-0 flex-col px-3.5 py-3.5 select-none lg:flex"
    >
      {/* 1. 顶部品牌栏（空白处支持直接拖拽移动窗口 / 双击最大化） */}
      <div
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        className="flex items-center justify-between gap-1.5 px-1.5 pt-0.5 pb-4"
      >
        <button
          type="button"
          onClick={() => onSelectDriveTab("all")}
          className="cg-tap group flex min-w-0 items-center text-left"
        >
          <span className="cg-text truncate text-[16px] font-bold tracking-tight leading-none">
            PureCloud
          </span>
        </button>

        <div className="flex shrink-0 items-center gap-1">
          {onToggleCollapse && (
            <button
              type="button"
              onClick={onToggleCollapse}
              title="收起侧栏 (Ctrl+B)"
              aria-label="收起侧栏"
              className="cg-card-white cg-tap cg-text-muted hover:cg-text flex h-7.5 w-7.5 shrink-0 items-center justify-center rounded-xl"
            >
              <PanelLeftClose className="h-3.5 w-3.5" />
            </button>
          )}
          <button
            type="button"
            onClick={onOpenSettings}
            title="设置"
            aria-label="设置"
            className="cg-card-white cg-tap cg-text-muted hover:cg-text flex h-7.5 w-7.5 shrink-0 items-center justify-center rounded-xl"
          >
            <Settings2 className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* 2. 网盘导航主区 */}
      <div className="no-scrollbar flex-1 space-y-4 overflow-y-auto pr-0.5">
        <div>
          <div className="mb-2 flex items-center justify-between px-2">
            <span className="cg-text-subtle text-[11px] font-semibold tracking-wider">
              网盘
            </span>
            <button
              type="button"
              onClick={() =>
                onOpenMountWizard(activeTab === "all" ? "aliyun" : activeTab)
              }
              title="添加网盘"
              className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg"
            >
              <Plus className="h-3.5 w-3.5" />
            </button>
          </div>

          <nav className="space-y-1">
            {visibleDriveTabs
              .filter((tab) => tab.key !== "local" && tab.key !== "computer")
              .map((tab) => {
              const selected = activeTab === tab.key;
              const kind = resolveTabDriveKind(tab, drives);
              const matchedDrive =
                tab.key === "all"
                  ? undefined
                  : drives.find(
                      (d) =>
                        d.kind === tab.key || d.mount_path === tab.rootPath
                    );
              const isWorking = Boolean(
                matchedDrive &&
                  !matchedDrive.disabled &&
                  matchedDrive.status === "work"
              );
              const isGdriveStandby =
                tab.key === "gdrive" && !isWorking && hasConfiguredGdrive;

              const handlePrefetch = () => {
                if (tab.key === "all") {
                  onPrefetchDir("/");
                } else if (isWorking) {
                  onPrefetchDir(tab.rootPath);
                }
              };

              return (
                <button
                  key={tab.key}
                  type="button"
                  onPointerEnter={handlePrefetch}
                  onClick={() => onSelectDriveTab(tab.key)}
                  className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                    selected
                      ? "liquid-glass cg-text font-semibold"
                      : "cg-text-strong font-medium hover:bg-white/65"
                  }`}
                >
                  {selected && (
                    <span
                      aria-hidden="true"
                      style={{ backgroundColor: "var(--cg-ink)" }}
                      className="absolute top-2.5 bottom-2.5 left-1 w-[3px] rounded-full"
                    />
                  )}
                  <div className="flex min-w-0 items-center gap-2.5 pl-1">
                    <DriveBrandIcon
                      kind={kind}
                      size={tab.key === "all" ? 19 : 21}
                      className={
                        tab.key === "all"
                          ? selected
                            ? "cg-text shrink-0"
                            : "cg-text-muted shrink-0"
                          : "shrink-0"
                      }
                    />
                    <span className="truncate">{tab.label}</span>
                  </div>

                  {tab.key === "all" ? (
                    mountedCount > 0 && (
                      <span
                        className={`cg-num rounded-full px-2 py-0.5 text-[10.5px] font-semibold ${
                          selected
                            ? "cg-ink-tint-strong cg-text"
                            : "bg-slate-900/[0.05] cg-text-muted"
                        }`}
                      >
                        {mountedCount}
                      </span>
                    )
                  ) : isWorking ? (
                    <span
                      title="已在线就绪"
                      className="relative flex h-2 w-2 shrink-0 items-center justify-center"
                    >
                      <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
                    </span>
                  ) : isGdriveStandby ? (
                    <span
                      title="未开启 VPN · 待机保护中"
                      className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-400"
                    />
                  ) : (
                    <span
                      title="点击接入"
                      className="cg-text-subtle rounded-md bg-slate-900/[0.04] px-1.5 py-0.5 text-[10px] font-medium opacity-0 transition-opacity group-hover:opacity-100"
                    >
                      接入
                    </span>
                  )}
                </button>
              );
            })}
          </nav>

          <button
            type="button"
            onClick={() =>
              onOpenMountWizard(activeTab === "all" ? "aliyun" : activeTab)
            }
            className="cg-tap cg-text-muted mt-2 flex w-full items-center justify-center gap-1.5 rounded-2xl border border-dashed border-slate-900/[0.12] bg-white/45 px-3 py-2 text-xs font-medium hover:border-slate-900/[0.22] hover:bg-white hover:text-[var(--cg-ink)]"
          >
            <Plus className="h-3.5 w-3.5" />
            <span>添加网盘</span>
          </button>
        </div>

        {/* 3.5 设备 */}
        {(() => {
          const localMount = drives.find(
            (d) =>
              d.kind === "local" ||
              d.mount_path.toLowerCase() === "/local" ||
              d.mount_path.toLowerCase().startsWith("/local/")
          );
          const localWorking = Boolean(
            localMount && !localMount.disabled && localMount.status === "work"
          );
          const computerMount = drives.find(
            (d) =>
              d.kind === "computer" || d.mount_path.toLowerCase() === "/computer"
          );
          const computerWorking = Boolean(
            computerMount && !computerMount.disabled && computerMount.status === "work"
          );
          return (
            <div>
              <div className="mb-1.5 px-2">
                <span className="cg-text-subtle text-[11px] font-semibold tracking-wider">
                  设备
                </span>
              </div>
              <div className="space-y-1">
                <button
                  type="button"
                  onPointerEnter={() => {
                    if (localWorking) onPrefetchDir("/local");
                  }}
                  onClick={() => onSelectDriveTab("local")}
                  className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                    activeTab === "local"
                      ? "liquid-glass cg-text font-semibold"
                      : "cg-text-strong font-medium hover:bg-white/65"
                  }`}
                >
                  {activeTab === "local" && (
                    <span
                      aria-hidden="true"
                      style={{ backgroundColor: "var(--cg-ink)" }}
                      className="absolute top-2.5 bottom-2.5 left-1 w-[3px] rounded-full"
                    />
                  )}
                  <span className="flex min-w-0 items-center gap-2.5 pl-1">
                    {isAndroidApp ? (
                      <Smartphone className="h-4.5 w-4.5 shrink-0 text-emerald-600" />
                    ) : (
                      <HardDrive className="h-4.5 w-4.5 shrink-0 text-emerald-600" />
                    )}
                    <span className="truncate">本地</span>
                  </span>
                  <span
                    className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                      localWorking
                        ? "bg-emerald-500"
                        : localPermissionGranted
                          ? "bg-amber-400"
                          : "bg-slate-300"
                    }`}
                  />
                </button>

                {isAndroidApp && (
                  <button
                    type="button"
                    onClick={() => onSelectDriveTab("computer")}
                    className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                      activeTab === "computer"
                        ? "liquid-glass cg-text font-semibold"
                        : "cg-text-strong font-medium hover:bg-white/65"
                    }`}
                  >
                    {activeTab === "computer" && (
                      <span
                        aria-hidden="true"
                        style={{ backgroundColor: "var(--cg-ink)" }}
                        className="absolute top-2.5 bottom-2.5 left-1 w-[3px] rounded-full"
                      />
                    )}
                    <span className="flex min-w-0 items-center gap-2.5 pl-1">
                      <Monitor className="h-4.5 w-4.5 shrink-0 text-sky-600" />
                      <span className="truncate">电脑</span>
                    </span>
                    <span
                      className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                        computerWorking
                          ? "bg-emerald-500"
                          : computerConfigured
                            ? "bg-amber-400"
                            : "bg-slate-300"
                      }`}
                    />
                  </button>
                )}
              </div>
            </div>
          );
        })()}

        {/* 更多 */}
        <div>
          <div className="mb-1.5 px-2">
            <span className="cg-text-subtle text-[11px] font-semibold tracking-wider">
              更多
            </span>
          </div>
          <div className="space-y-1">
            <button
              type="button"
              onClick={onToggleBasket}
              className="cg-tap cg-text-strong flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2 text-[13px] font-medium hover:bg-white/65"
            >
              <span className="flex min-w-0 items-center gap-2.5">
                <ShoppingBasket className="cg-text-muted h-4 w-4 shrink-0" />
                <span className="truncate">中转栏</span>
              </span>
              {stagingCount > 0 ? (
                <span className="cg-ink-badge cg-num shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-semibold leading-none">
                  {stagingCount}
                </span>
              ) : null}
            </button>

            <button
              type="button"
              onClick={onOpenSettings}
              className="cg-tap cg-text-strong flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2 text-[13px] font-medium hover:bg-white/65"
            >
              <span className="flex min-w-0 items-center gap-2.5">
                <Sparkles className="cg-text-muted h-4 w-4 shrink-0" />
                <span className="truncate">外观与设置</span>
              </span>
            </button>
          </div>
        </div>
      </div>

      {/* 4. 底部按需显示 Google 网络连接状态（仅在已接入 Google Drive 时显示，极简克制） */}
      {hasConfiguredGdrive && (
        <div className="mt-3 shrink-0">
          <button
            type="button"
            onClick={onRefreshProbe}
            title="点击重新检测网络"
            className="liquid-glass cg-tap group flex w-full items-center justify-between gap-2.5 rounded-2xl p-2.5 text-left"
          >
            <div className="flex min-w-0 items-center gap-2.5">
              <div
                className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-xl ${
                  gdriveOk
                    ? "bg-emerald-50 text-emerald-600 ring-1 ring-emerald-500/15"
                    : "bg-slate-100 text-slate-600 ring-1 ring-slate-900/[0.06]"
                }`}
              >
                {probingVpn ? (
                  <GdriveAuthLoader
                    variant="orbit"
                    size={15}
                    color="currentColor"
                  />
                ) : gdriveOk ? (
                  <Wifi className="h-3.5 w-3.5" />
                ) : (
                  <WifiOff className="h-3.5 w-3.5" />
                )}
              </div>
              <div className="min-w-0">
                <div className="cg-text truncate text-xs font-semibold">
                  {probingVpn
                    ? "检测网络..."
                    : gdriveOk
                      ? "Google 已连接"
                      : "Google 待连接"}
                </div>
                <div className="cg-text-muted mt-0.5 truncate text-[10.5px]">
                  {engineStatus?.google_drive.latency_ms
                    ? `延迟 ${engineStatus.google_drive.latency_ms}ms`
                    : gdriveOk
                      ? "连接正常"
                      : "开启 VPN 后刷新"}
                </div>
              </div>
            </div>
            <RefreshCw
              className={`cg-text-subtle h-3.5 w-3.5 shrink-0 transition-transform group-hover:text-[var(--cg-ink)] ${
                probingVpn ? "animate-spin" : ""
              }`}
            />
          </button>
        </div>
      )}

      {/* 右边缘 120Hz 可拖拽宽度调节手柄（双击恢复默认 252px） */}
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="拖拽调节左侧导航栏宽度"
        title="左右拖动调节菜单宽度 · 双击恢复默认"
        data-no-drag="true"
        onPointerDown={handleResizePointerDown}
        onPointerMove={handleResizePointerMove}
        onPointerUp={handleResizePointerEnd}
        onPointerCancel={handleResizePointerEnd}
        onDoubleClick={() => onResetSidebarWidth?.()}
        className="group/resize absolute top-2 -right-1 bottom-2 z-30 flex w-2.5 cursor-col-resize items-center justify-center"
      >
        <span
          style={{ backgroundColor: "var(--cg-ink)" }}
          className={`h-12 w-[3px] rounded-full transition-opacity duration-150 ${
            resizing
              ? "h-24 opacity-60"
              : "opacity-0 group-hover/resize:opacity-30"
          }`}
        />
      </div>
    </aside>
  );
});
