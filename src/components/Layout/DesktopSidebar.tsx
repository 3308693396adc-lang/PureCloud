import { ShelfNav } from "../../library/MembershipAction";
import { memo, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import {
  GripVertical,
  HardDrive,
  Monitor,
  PanelLeftClose,
  Settings2,
  ShoppingBasket,
  Smartphone,
} from "lucide-react";
import {
  isCoreDriveBrand,
  type CloudDriveKind,
  type DriveTabFilter,
  type MountedDriveSummary,
} from "../../types/cloud";
import type { EngineStatusSnapshot } from "../../types/engine";
import { useLongPressReorder } from "../../utils/useLongPressReorder";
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
  driveKind?: CloudDriveKind;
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
  onReorderDrives?: (orderedMountPaths: string[]) => void;
  onPrefetchDir: (path: string) => void;
  onOpenSettings: () => void;
  onOpenDriveSettings: () => void;
  onToggleBasket: () => void;
  onRefreshProbe: () => void;
}

function resolveTabDriveKind(tab: DriveNavTabItem, drives: MountedDriveSummary[]) {
  if (tab.key === "all") return "all" as const;
  if (tab.driveKind) return tab.driveKind;
  if (isCoreDriveBrand(tab.key)) {
    return tab.key;
  }
  const matched = drives.find(
    (d) => d.mount_path.toLowerCase() === tab.rootPath.toLowerCase()
  );
  return matched?.kind ?? ("other" as const);
}

export const DesktopSidebar = memo(function DesktopSidebar({
  visibleDriveTabs,
  activeTab,
  drives,
  engineStatus,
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
  onReorderDrives,
  onPrefetchDir,
  onOpenSettings,
  onOpenDriveSettings,
  onToggleBasket,
}: DesktopSidebarProps) {
  const [resizing, setResizing] = useState(false);
  const asideRef = useRef<HTMLElement | null>(null);
  const dragStateRef = useRef<{
    startX: number;
    startWidth: number;
    lastWidth: number;
  } | null>(null);

  const homeTab = useMemo(
    () =>
      visibleDriveTabs.find((t) => t.key === "all") ?? {
        key: "all" as DriveTabFilter,
        label: "首页",
        mobileLabel: "首页",
        rootPath: "/",
      },
    [visibleDriveTabs]
  );

  const mountedCloudTabs = useMemo(
    () =>
      visibleDriveTabs.filter(
        (tab) => tab.key !== "all" && tab.key !== "local" && tab.key !== "computer"
      ),
    [visibleDriveTabs]
  );
  const mountedCount = mountedCloudTabs.length;

  const {
    dragState,
    isDragging,
    registerItemRef,
    startLongPress,
    handlePointerMove,
    handlePointerUp,
    handlePointerCancel,
    shouldSuppressClick,
    getItemShiftY,
  } = useLongPressReorder({
    items: mountedCloudTabs,
    getKey: (tab) => tab.rootPath,
    disabled: !onReorderDrives || mountedCloudTabs.length < 2,
    onCommitReorder: (nextTabs) => {
      onReorderDrives?.(nextTabs.map((t) => t.rootPath));
    },
  });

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

  const standbyMounts = engineStatus?.standby_drives ?? [];

  return (
    <aside
      ref={asideRef}
      aria-hidden={collapsed}
      data-collapsed={collapsed ? "true" : "false"}
      style={{
        width: collapsed ? "0px" : "var(--cg-sidebar-width, 252px)",
        transition: resizing
          ? "none"
          : "width 280ms cubic-bezier(0.22, 1.04, 0.36, 1)",
      }}
      className={`cg-rail-bg relative z-20 hidden h-full shrink-0 overflow-hidden select-none lg:flex ${
        collapsed ? "pointer-events-none" : ""
      }`}
    >
      {/* 内层保持恒定宽度并做克制微弹滑移，彻底杜绝收起/展开过程中文字折行抖动 */}
      <div
        style={{
          width: "var(--cg-sidebar-width, 252px)",
          transform: collapsed
            ? "translate3d(-14px, 0, 0) scale(0.985)"
            : "translate3d(0, 0, 0) scale(1)",
          opacity: collapsed ? 0 : 1,
          transition: resizing
            ? "none"
            : "transform 280ms cubic-bezier(0.22, 1.04, 0.36, 1), opacity 210ms ease",
        }}
        className="cg-gpu-layer flex h-full shrink-0 flex-col px-3.5 py-3.5"
      >
      {/* 1. 顶部品牌栏（空白处支持直接拖拽移动窗口 / 双击最大化） */}
      <div
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        className="flex items-center justify-between gap-1.5 px-1.5 pt-0.5 pb-4"
      >
        <button
          type="button"
          tabIndex={collapsed ? -1 : 0}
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
              tabIndex={collapsed ? -1 : 0}
              onClick={onToggleCollapse}
              title="收起侧栏 (Ctrl+B)"
              aria-label="收起侧栏"
              className="cg-pill-white cg-text-muted hover:cg-text group/collapse flex h-8 w-8 shrink-0 items-center justify-center rounded-full transition-[transform,opacity] duration-200 ease-[cubic-bezier(0.22,1.08,0.36,1)] active:scale-[0.91]"
            >
              <PanelLeftClose className="h-3.5 w-3.5 transition-transform duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] group-hover/collapse:-translate-x-[1px]" />
            </button>
          )}
        </div>
      </div>

      {/* 2. 网盘导航主区 */}
      <div className="no-scrollbar flex-1 space-y-4 overflow-y-auto pr-0.5">
        <div>
          <div className="mb-2 flex items-center justify-between px-2">
            <span className="cg-text-subtle text-[11px] font-semibold tracking-wider">
              空间
            </span>
            {isDragging && (
              <span className="cg-text-muted text-[10px] font-medium">
                松手保存顺序
              </span>
            )}
          </div>

          <nav className="space-y-1">
            {/* 首页固定首位，不参与网盘排序 */}
            <button
              key="all"
              type="button"
              tabIndex={collapsed ? -1 : 0}
              onPointerEnter={() => onPrefetchDir("/")}
              onClick={() => onSelectDriveTab("all")}
              className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                activeTab === "all"
                  ? "cg-nav-active font-semibold"
                  : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
              }`}
            >
              <div className="flex min-w-0 items-center gap-2.5">
                <DriveBrandIcon
                  kind="all"
                  size={19}
                  className="cg-accent-text shrink-0"
                />
                <span className="truncate">{homeTab.label}</span>
              </div>

              {mountedCount > 0 && (
                <span
                  className={`cg-num rounded-full px-2 py-0.5 text-[10.5px] font-semibold ${
                    activeTab === "all"
                      ? "cg-ink-tint-strong cg-text"
                      : "cg-ink-tint-subtle cg-text-muted"
                  }`}
                >
                  {mountedCount}
                </span>
              )}
            </button>

            {/* 已挂载云盘（长按 280ms 浮起拖拽调整顺序，松手自动持久化） */}
            {mountedCloudTabs.map((tab, idx) => {
              const selected = activeTab === tab.key;
              const kind = resolveTabDriveKind(tab, drives);
              const matchedDrive = drives.find(
                (d) => d.mount_path.toLowerCase() === tab.rootPath.toLowerCase()
              );
              const isWorking = Boolean(
                matchedDrive &&
                  !matchedDrive.disabled &&
                  matchedDrive.status === "work"
              );
              const isGdriveStandby =
                kind === "gdrive" &&
                !isWorking &&
                (standbyMounts.some(
                  (mp) => mp.toLowerCase() === tab.rootPath.toLowerCase()
                ) ||
                  Boolean(matchedDrive?.status?.includes("待机")) ||
                  hasConfiguredGdrive);

              const draggingThis = dragState.draggingKey === tab.rootPath;
              const shiftY = getItemShiftY(idx);
              const transformStyle = draggingThis
                ? `translate3d(0, ${dragState.dragDeltaY}px, 0) scale(1.02)`
                : shiftY !== 0
                  ? `translate3d(0, ${shiftY}px, 0)`
                  : undefined;

              const handlePrefetch = () => {
                if (!isDragging && isWorking) {
                  onPrefetchDir(tab.rootPath);
                }
              };

              return (
                <button
                  key={tab.rootPath}
                  ref={registerItemRef(tab.rootPath)}
                  type="button"
                  tabIndex={collapsed ? -1 : 0}
                  data-drive-mount={tab.rootPath}
                  data-dragging={draggingThis ? "true" : "false"}
                  title={
                    mountedCloudTabs.length > 1
                      ? `${tab.label} · 长按可拖动排序`
                      : tab.label
                  }
                  onPointerEnter={handlePrefetch}
                  onPointerDown={(e) => startLongPress(e, tab.rootPath, idx)}
                  onPointerMove={handlePointerMove}
                  onPointerUp={handlePointerUp}
                  onPointerCancel={handlePointerCancel}
                  onClick={() => {
                    if (shouldSuppressClick()) return;
                    onSelectDriveTab(tab.key);
                  }}
                  style={{
                    transform: transformStyle,
                    transition: draggingThis
                      ? "box-shadow 150ms ease, background-color 120ms ease"
                      : isDragging
                        ? "transform 180ms cubic-bezier(0.22, 1, 0.36, 1)"
                        : undefined,
                    touchAction: draggingThis ? "none" : "pan-y",
                  }}
                  className={`group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                    draggingThis
                      ? "liquid-glass-elevated cg-text z-30 cursor-grabbing font-semibold"
                      : selected
                        ? "cg-tap cg-nav-active font-semibold"
                        : "cg-tap cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                  }`}
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    <DriveBrandIcon
                      kind={kind}
                      size={21}
                      className="shrink-0"
                    />
                    <span className="truncate">{tab.label}</span>
                  </div>

                  <div className="flex shrink-0 items-center gap-1.5">
                    {draggingThis && (
                      <GripVertical className="cg-text-subtle h-3.5 w-3.5 shrink-0" />
                    )}
                    {isWorking ? (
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
                        title={matchedDrive?.status_message || "需检查连接"}
                        className="h-1.5 w-1.5 shrink-0 rounded-full bg-rose-400"
                      />
                    )}
                  </div>
                </button>
              );
            })}
          </nav>

          {mountedCloudTabs.length === 0 && (
            <button
              type="button"
              tabIndex={collapsed ? -1 : 0}
              onClick={onOpenDriveSettings}
              className="cg-tap cg-text-muted mt-1.5 w-full rounded-xl px-3 py-2 text-left text-[11.5px] hover:bg-white/40 dark:hover:bg-white/[0.06]"
            >
              在设置中挂载网盘后会显示于此
            </button>
          )}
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
                  tabIndex={collapsed ? -1 : 0}
                  onPointerEnter={() => {
                    if (localWorking) onPrefetchDir("/local");
                  }}
                  onClick={() => onSelectDriveTab("local")}
                  className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                    activeTab === "local"
                      ? "cg-nav-active font-semibold"
                      : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                  }`}
                >
                  <span className="flex min-w-0 items-center gap-2.5">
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
                    tabIndex={collapsed ? -1 : 0}
                    onClick={() => onSelectDriveTab("computer")}
                    className={`cg-tap group relative flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2.5 text-[13px] ${
                      activeTab === "computer"
                        ? "cg-nav-active font-semibold"
                        : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                    }`}
                  >
                    <span className="flex min-w-0 items-center gap-2.5">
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

        <ShelfNav active={activeTab} select={onSelectDriveTab} collapsed={collapsed} />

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
              tabIndex={collapsed ? -1 : 0}
              onClick={onToggleBasket}
              className="cg-tap cg-text-strong flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2 text-[13px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
            >
              <span className="flex min-w-0 items-center gap-2.5">
                <ShoppingBasket className="cg-accent-text h-4 w-4 shrink-0" />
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
              tabIndex={collapsed ? -1 : 0}
              onClick={onOpenSettings}
              className="cg-tap cg-text-strong flex w-full items-center justify-between gap-2 rounded-2xl px-3 py-2 text-[13px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
            >
              <span className="flex min-w-0 items-center gap-2.5">
                <Settings2 className="cg-accent-text h-4 w-4 shrink-0" />
                <span className="truncate">设置</span>
              </span>
            </button>
          </div>
        </div>
      </div>
      </div>

      {/* 右边缘 120Hz 可拖拽宽度调节手柄（双击恢复默认 252px） */}
      {!collapsed && (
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
      )}
    </aside>
  );
});
