import { ShelfNav } from "../../library/MembershipAction";
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  animate,
  motion,
  useMotionValue,
  useTransform,
  type AnimationPlaybackControls,
} from "framer-motion";
import {
  GripVertical,
  HardDrive,
  Monitor,
  Settings2,
  Smartphone,
  X,
} from "lucide-react";
import {
  isCoreDriveBrand,
  SPRING_DRAWER,
  type DriveTabFilter,
  type MountedDriveSummary,
} from "../../types/cloud";
import { triggerHaptic } from "../../utils/haptics";
import { useLongPressReorder } from "../../utils/useLongPressReorder";
import {
  closeRightDrawer,
  openRightDrawer,
  useRightDrawerOpen,
} from "../../utils/uiOverlayStore";
import { DriveBrandIcon } from "../ui/FileTypeIcon";
import type { DriveNavTabItem } from "./DesktopSidebar";

interface RightNavDrawerProps {
  visibleDriveTabs: DriveNavTabItem[];
  activeTab: DriveTabFilter;
  drives: MountedDriveSummary[];
  hasConfiguredGdrive: boolean;
  isAndroidApp?: boolean;
  localPermissionGranted?: boolean;
  computerConfigured?: boolean;
  gestureDisabled?: boolean;
  onSelectDriveTab: (tab: DriveTabFilter) => void;
  onReorderDrives?: (orderedMountPaths: string[]) => void;
  onPrefetchDir: (path: string) => void;
  onOpenDriveSettings: () => void;
  onOpenSettings: () => void;
}

const EDGE_THRESHOLD_PX = 28;
const LOCK_DX_PX = 14;
const DRAWER_MAX_WIDTH = 304;

function getDrawerWidth(): number {
  if (typeof window === "undefined") return 280;
  return Math.min(DRAWER_MAX_WIDTH, Math.round(window.innerWidth * 0.76));
}

function resolveTabDriveKind(
  tab: DriveNavTabItem,
  drives: MountedDriveSummary[]
) {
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

/**
 * 左侧滑出式极简导航抽屉（120Hz 单一 GPU 合成层驱动）
 * - 零高斯模糊、零 scale 重绘、零双层 motion 嵌套
 * - 单一 MotionValue `drawerX` (-drawerW -> 0) 同时驱动抽屉位移与遮罩透明度
 * - 严格对齐 android_v3_cloud_drawer.png：水滴面板、高亮首页、网盘/设备分组、底部黑曜设置胶囊
 */
export const RightNavDrawer = memo(function RightNavDrawer({
  visibleDriveTabs,
  activeTab,
  drives,
  hasConfiguredGdrive,
  isAndroidApp = false,
  localPermissionGranted = false,
  computerConfigured = false,
  gestureDisabled = false,
  onSelectDriveTab,
  onReorderDrives,
  onPrefetchDir,
  onOpenDriveSettings,
  onOpenSettings,
}: RightNavDrawerProps) {
  const open = useRightDrawerOpen();
  const [rendered, setRendered] = useState(open);
  const [drawerWidth, setDrawerWidth] = useState(() => getDrawerWidth());

  const drawerX = useMotionValue(-getDrawerWidth());
  const backdropOpacity = useTransform(
    drawerX,
    [-Math.max(1, drawerWidth), 0],
    [0, 1]
  );

  const openRef = useRef(open);
  openRef.current = open;
  const renderedRef = useRef(rendered);
  renderedRef.current = rendered;
  const drawerWidthRef = useRef(drawerWidth);
  drawerWidthRef.current = drawerWidth;
  const gestureDisabledRef = useRef(gestureDisabled);
  gestureDisabledRef.current = gestureDisabled;
  const animRef = useRef<AnimationPlaybackControls | null>(null);
  const draggingRef = useRef(false);

  const stopAnim = useCallback(() => {
    if (animRef.current) {
      animRef.current.stop();
      animRef.current = null;
    }
  }, []);

  const animateTo = useCallback(
    (target: number, velocity = 0, onComplete?: () => void) => {
      stopAnim();
      const ctrl = animate(drawerX, target, {
        ...SPRING_DRAWER,
        velocity,
        onComplete: () => {
          if (animRef.current === ctrl) {
            animRef.current = null;
          }
          onComplete?.();
        },
      });
      animRef.current = ctrl;
    },
    [drawerX, stopAnim]
  );

  // 响应视口变化更新抽屉宽度
  useEffect(() => {
    const onResize = () => {
      const nextW = getDrawerWidth();
      setDrawerWidth(nextW);
      if (!openRef.current && !draggingRef.current) {
        drawerX.set(-nextW);
      }
    };
    window.addEventListener("resize", onResize, { passive: true });
    return () => window.removeEventListener("resize", onResize);
  }, [drawerX]);

  // 响应 open 状态变化（按钮点击 / 外部关闭）
  useEffect(() => {
    const w = getDrawerWidth();
    if (w !== drawerWidthRef.current) {
      setDrawerWidth(w);
    }

    if (open) {
      if (!renderedRef.current) {
        drawerX.set(-w);
        setRendered(true);
        // 等待首帧挂载后再滑入，确保纯 GPU 动画 0 掉帧起步
        const raf = window.requestAnimationFrame(() => {
          animateTo(0);
        });
        return () => window.cancelAnimationFrame(raf);
      }
      if (!draggingRef.current) {
        animateTo(0);
      }
    } else if (renderedRef.current && !draggingRef.current) {
      animateTo(-w, 0, () => {
        if (!openRef.current && !draggingRef.current) {
          setRendered(false);
        }
      });
    }
  }, [open, animateTo, drawerX]);

  // 卸载清理
  useEffect(() => stopAnim, [stopAnim]);

  // Escape 键关闭
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && openRef.current) {
        e.stopPropagation();
        closeRightDrawer();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [open]);

  // 全局左边缘右滑拉出 & 抽屉打开时左滑关闭（纯 GPU 单层跟手 + 惯性归位）
  useEffect(() => {
    let mode: "idle" | "candidate-open" | "open-drag" | "candidate-close" | "close-drag" =
      "idle";
    let startX = 0;
    let startY = 0;
    let lastX = 0;
    let lastT = 0;
    let velocityPxPerSec = 0;
    let width = getDrawerWidth();

    const resetGesture = () => {
      mode = "idle";
      velocityPxPerSec = 0;
      draggingRef.current = false;
    };

    const onTouchStart = (e: TouchEvent) => {
      if (e.touches.length !== 1 || reorderDraggingRef.current) {
        resetGesture();
        return;
      }
      const touch = e.touches[0];
      startX = touch.clientX;
      startY = touch.clientY;
      lastX = startX;
      lastT = performance.now();
      velocityPxPerSec = 0;
      width = getDrawerWidth();

      if (!openRef.current) {
        if (!gestureDisabledRef.current && startX <= EDGE_THRESHOLD_PX) {
          mode = "candidate-open";
        } else {
          mode = "idle";
        }
      } else {
        mode = "candidate-close";
      }
    };

    const onTouchMove = (e: TouchEvent) => {
      if (reorderDraggingRef.current) {
        resetGesture();
        return;
      }
      if (mode === "idle" || e.touches.length !== 1) return;
      const touch = e.touches[0];
      const now = performance.now();
      const dt = Math.max(4, now - lastT);
      velocityPxPerSec = ((touch.clientX - lastX) / dt) * 1000;
      lastX = touch.clientX;
      lastT = now;

      const dx = touch.clientX - startX;
      const dy = touch.clientY - startY;

      if (mode === "candidate-open") {
        if (Math.abs(dy) > 12 && Math.abs(dy) > Math.abs(dx)) {
          resetGesture();
          return;
        }
        if (dx >= LOCK_DX_PX && Math.abs(dx) > Math.abs(dy) * 1.35) {
          mode = "open-drag";
          draggingRef.current = true;
          stopAnim();
          if (width !== drawerWidthRef.current) {
            setDrawerWidth(width);
          }
          const tx = Math.max(-width, Math.min(0, -width + dx));
          drawerX.set(tx);
          if (!renderedRef.current) {
            setRendered(true);
          }
        }
        return;
      }

      if (mode === "open-drag") {
        const tx = Math.max(-width, Math.min(0, -width + dx));
        drawerX.set(tx);
        return;
      }

      if (mode === "candidate-close") {
        if (Math.abs(dy) > 12 && Math.abs(dy) > Math.abs(dx)) {
          resetGesture();
          return;
        }
        if (dx <= -12 && Math.abs(dx) > Math.abs(dy) * 1.25) {
          mode = "close-drag";
          draggingRef.current = true;
          stopAnim();
          drawerX.set(Math.max(-width, Math.min(0, dx)));
        }
        return;
      }

      if (mode === "close-drag") {
        const tx = Math.max(-width, Math.min(0, dx));
        drawerX.set(tx);
      }
    };

    const onTouchEnd = () => {
      if (mode === "open-drag") {
        const curTx = drawerX.get();
        const openProgress = 1 + curTx / Math.max(1, width);
        const shouldOpen = openProgress > 0.28 || velocityPxPerSec > 340;
        const releaseVelocity = Math.max(-1800, Math.min(1800, velocityPxPerSec));

        draggingRef.current = false;
        if (shouldOpen) {
          triggerHaptic("light");
          openRightDrawer();
          animateTo(0, releaseVelocity);
        } else {
          animateTo(-width, releaseVelocity, () => {
            if (!openRef.current && !draggingRef.current) {
              setRendered(false);
            }
          });
        }
      } else if (mode === "close-drag") {
        const curTx = drawerX.get();
        const closeProgress = -curTx / Math.max(1, width);
        const shouldClose = closeProgress > 0.26 || velocityPxPerSec < -340;
        const releaseVelocity = Math.max(-1800, Math.min(1800, velocityPxPerSec));

        draggingRef.current = false;
        if (shouldClose) {
          triggerHaptic("light");
          closeRightDrawer();
          animateTo(-width, releaseVelocity, () => {
            if (!openRef.current && !draggingRef.current) {
              setRendered(false);
            }
          });
        } else {
          animateTo(0, releaseVelocity);
        }
      }
      resetGesture();
    };

    window.addEventListener("touchstart", onTouchStart, { passive: true });
    window.addEventListener("touchmove", onTouchMove, { passive: true });
    window.addEventListener("touchend", onTouchEnd, { passive: true });
    window.addEventListener("touchcancel", onTouchEnd, { passive: true });

    return () => {
      window.removeEventListener("touchstart", onTouchStart);
      window.removeEventListener("touchmove", onTouchMove);
      window.removeEventListener("touchend", onTouchEnd);
      window.removeEventListener("touchcancel", onTouchEnd);
    };
  }, [animateTo, drawerX, stopAnim]);

  const cloudTabs = useMemo(
    () =>
      visibleDriveTabs.filter(
        (t) => t.key !== "all" && t.key !== "local" && t.key !== "computer"
      ),
    [visibleDriveTabs]
  );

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
    items: cloudTabs,
    getKey: (tab) => tab.rootPath,
    disabled: !onReorderDrives || cloudTabs.length < 2,
    onCommitReorder: (nextTabs) => {
      onReorderDrives?.(nextTabs.map((t) => t.rootPath));
    },
  });

  const reorderDraggingRef = useRef(false);
  reorderDraggingRef.current = isDragging;

  if (!rendered) {
    return null;
  }

  const homeTab = visibleDriveTabs.find((t) => t.key === "all") ?? {
    key: "all" as DriveTabFilter,
    label: "首页",
    mobileLabel: "首页",
    rootPath: "/",
  };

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
    (d) => d.kind === "computer" || d.mount_path.toLowerCase() === "/computer"
  );
  const computerWorking = Boolean(
    computerMount && !computerMount.disabled && computerMount.status === "work"
  );

  const handlePickTab = (tabKey: DriveTabFilter) => {
    triggerHaptic("light");
    closeRightDrawer();
    onSelectDriveTab(tabKey);
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="导航菜单"
      className="fixed inset-0 z-50 overflow-hidden"
    >
      {/* 纯色半透明遮罩（透明度与抽屉位移 1:1 实时同步） */}
      <motion.div
        style={{
          opacity: backdropOpacity,
        }}
        onClick={() => {
          triggerHaptic("light");
          closeRightDrawer();
        }}
        className="cg-overlay-drawer cg-gpu-layer fixed inset-0 will-change-[opacity]"
      />

      {/* 左侧单层 GPU 滑出抽屉（水滴白/黑曜双态面板，零硬边框） */}
      <motion.aside
        style={{
          x: drawerX,
          width: drawerWidth,
          contain: "layout style paint",
        }}
        className="liquid-glass-elevated cg-drawer-surface cg-gpu-layer cg-text fixed top-0 bottom-0 left-0 z-10 flex flex-col overflow-hidden rounded-r-[26px] pt-[var(--cg-safe-top,env(safe-area-inset-top,0px))] pb-[var(--cg-safe-bottom,env(safe-area-inset-bottom,0px))] pl-[var(--cg-safe-left,env(safe-area-inset-left,0px))] will-change-transform select-none"
      >
        {/* 极简顶部栏 */}
        <div className="flex shrink-0 items-center justify-between px-5 pt-4 pb-3">
          <span className="cg-text truncate text-[16px] font-bold tracking-tight">
            PureCloud
          </span>
          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              closeRightDrawer();
            }}
            aria-label="关闭菜单"
            className="cg-btn-ghost flex h-8 w-8 shrink-0 items-center justify-center rounded-full"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* 纵向精简导航区 */}
        <div className="no-scrollbar flex-1 space-y-5 overflow-y-auto px-3.5 py-2">
          {/* 1. 首页 */}
          <div>
            <button
              type="button"
              onTouchStart={() => onPrefetchDir("/")}
              onPointerEnter={() => onPrefetchDir("/")}
              onClick={() => handlePickTab(homeTab.key)}
              className={`cg-tap relative flex w-full items-center justify-between gap-2.5 rounded-full px-4 py-2.5 text-[13.5px] ${
                activeTab === "all"
                  ? "cg-nav-active font-semibold"
                  : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
              }`}
            >
              <span className="flex items-center gap-2.5">
                <DriveBrandIcon
                  kind="all"
                  size={19}
                  className="cg-accent-text"
                />
                <span>{homeTab.label}</span>
              </span>
            </button>
          </div>

          {/* 2. 已挂载网盘（长按可拖动排序） */}
          <div>
            <div className="mb-1.5 flex items-center justify-between px-2">
              <span className="cg-text-subtle text-[10.5px] font-semibold tracking-wider">
                网盘
              </span>
              {isDragging && (
                <span className="cg-text-muted text-[10px] font-medium">
                  松手保存顺序
                </span>
              )}
            </div>
            {cloudTabs.length === 0 ? (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  closeRightDrawer();
                  window.requestAnimationFrame(() => {
                    onOpenDriveSettings();
                  });
                }}
                className="cg-tap cg-text-muted w-full rounded-2xl px-3.5 py-2.5 text-left text-xs hover:bg-white/40 dark:hover:bg-white/[0.06]"
              >
                暂未挂载网盘 · 前往设置添加
              </button>
            ) : (
              <nav className="space-y-1">
                {cloudTabs.map((tab, idx) => {
                  const selected = activeTab === tab.key;
                  const kind = resolveTabDriveKind(tab, drives);
                  const matched = drives.find(
                    (d) => d.mount_path.toLowerCase() === tab.rootPath.toLowerCase()
                  );
                  const isWorking = Boolean(
                    matched && !matched.disabled && matched.status === "work"
                  );
                  const isGdriveStandby =
                    kind === "gdrive" && !isWorking && hasConfiguredGdrive;

                  const draggingThis = dragState.draggingKey === tab.rootPath;
                  const shiftY = getItemShiftY(idx);
                  const transformStyle = draggingThis
                    ? `translate3d(0, ${dragState.dragDeltaY}px, 0) scale(1.02)`
                    : shiftY !== 0
                      ? `translate3d(0, ${shiftY}px, 0)`
                      : undefined;

                  return (
                    <button
                      key={tab.rootPath}
                      ref={registerItemRef(tab.rootPath)}
                      type="button"
                      onTouchStart={() => {
                        if (!isDragging && isWorking) onPrefetchDir(tab.rootPath);
                      }}
                      onPointerEnter={() => {
                        if (!isDragging && isWorking) onPrefetchDir(tab.rootPath);
                      }}
                      onPointerDown={(e) => startLongPress(e, tab.rootPath, idx)}
                      onPointerMove={handlePointerMove}
                      onPointerUp={handlePointerUp}
                      onPointerCancel={handlePointerCancel}
                      onClick={() => {
                        if (shouldSuppressClick()) return;
                        handlePickTab(tab.key);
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
                      className={`relative flex w-full items-center justify-between gap-2.5 rounded-full px-3.5 py-2.5 text-[13.5px] ${
                        draggingThis
                          ? "liquid-glass-elevated cg-text z-30 font-semibold"
                          : selected
                            ? "cg-tap cg-nav-active font-semibold"
                            : "cg-tap cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                      }`}
                    >
                      <span className="flex min-w-0 items-center gap-2.5">
                        <DriveBrandIcon kind={kind} size={21} />
                        <span className="truncate">{tab.label}</span>
                      </span>
                      <span className="flex shrink-0 items-center gap-1.5">
                        {draggingThis && (
                          <GripVertical className="cg-text-subtle h-3.5 w-3.5 shrink-0" />
                        )}
                        <span
                          title={
                            isWorking
                              ? "已连接"
                              : isGdriveStandby
                                ? "待连 VPN"
                                : matched?.status_message || "需检查连接"
                          }
                          className={`h-2 w-2 shrink-0 rounded-full ${
                            isWorking
                              ? "bg-emerald-500"
                              : isGdriveStandby
                                ? "bg-amber-400"
                                : "bg-rose-400"
                          }`}
                        />
                      </span>
                    </button>
                  );
                })}
              </nav>
            )}
          </div>

          {/* 3. 设备 */}
          <div>
            <div className="mb-1.5 px-2">
              <span className="cg-text-subtle text-[10.5px] font-semibold tracking-wider">
                设备
              </span>
            </div>
            <div className="space-y-1">
              <button
                type="button"
                onTouchStart={() => {
                  if (localWorking) onPrefetchDir("/local");
                }}
                onPointerEnter={() => {
                  if (localWorking) onPrefetchDir("/local");
                }}
                onClick={() => handlePickTab("local")}
                className={`cg-tap relative flex w-full items-center justify-between gap-2.5 rounded-full px-3.5 py-2.5 text-[13.5px] ${
                  activeTab === "local"
                    ? "cg-nav-active font-semibold"
                    : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                }`}
              >
                <span className="flex min-w-0 items-center gap-2.5">
                  {isAndroidApp ? (
                    <Smartphone className="h-[19px] w-[19px] shrink-0 text-emerald-600" />
                  ) : (
                    <HardDrive className="h-[19px] w-[19px] shrink-0 text-emerald-600" />
                  )}
                  <span className="truncate">本地</span>
                </span>
                <span
                  title={
                    localWorking
                      ? "已就绪"
                      : localPermissionGranted
                        ? "点击开启"
                        : "未开启"
                  }
                  className={`h-2 w-2 shrink-0 rounded-full ${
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
                  onClick={() => handlePickTab("computer")}
                  className={`cg-tap relative flex w-full items-center justify-between gap-2.5 rounded-full px-3.5 py-2.5 text-[13.5px] ${
                    activeTab === "computer"
                      ? "cg-nav-active font-semibold"
                      : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]"
                  }`}
                >
                  <span className="flex min-w-0 items-center gap-2.5">
                    <Monitor className="h-[19px] w-[19px] shrink-0 text-sky-600" />
                    <span className="truncate">电脑</span>
                  </span>
                  <span
                    title={
                      computerWorking
                        ? "已连接"
                        : computerConfigured
                          ? "待连接"
                          : "未配置"
                    }
                    className={`h-2 w-2 shrink-0 rounded-full ${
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
          <ShelfNav active={activeTab} select={handlePickTab} />
        </div>

        {/* 底部固定黑曜设置胶囊（对齐 android_v3_cloud_drawer.png，无延迟卡片） */}
        <div className="shrink-0 p-4 pt-2">
          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              closeRightDrawer();
              window.requestAnimationFrame(() => {
                onOpenSettings();
              });
            }}
            className="cg-btn-primary inline-flex w-full items-center justify-center gap-2 rounded-full px-4 py-3 text-[13px] font-semibold"
          >
            <Settings2 className="h-4 w-4" />
            <span>设置</span>
          </button>
        </div>
      </motion.aside>
    </div>
  );
});
