import {
  memo,
  useCallback,
  useEffect,
  useState,
  useSyncExternalStore,
  type MouseEvent,
} from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Minus, X } from "lucide-react";

const INTERACTIVE_SELECTOR =
  "button, a, input, textarea, select, label, summary, [role='button'], [role='switch'], [data-no-drag='true']";

export function isTauriDesktopWindow(): boolean {
  if (typeof window === "undefined") return false;
  if (window.CloudGlassAndroid) return false;
  return "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
}

// 全局全屏模态层计数：当设置页/全屏对话框打开时，底层 WorkspaceHeader 自动静默隐去原位按钮防双影，由模态顶层浮窗无缝接管
let modalWindowOverlayCount = 0;
const modalOverlayListeners = new Set<() => void>();
const windowStateSyncListeners = new Set<() => void>();

function notifyWindowStateMaybeChanged(): void {
  for (const fn of windowStateSyncListeners) {
    fn();
  }
}

function notifyModalOverlayChange(): void {
  for (const fn of modalOverlayListeners) {
    fn();
  }
}

function subscribeModalOverlay(fn: () => void): () => void {
  modalOverlayListeners.add(fn);
  return () => {
    modalOverlayListeners.delete(fn);
  };
}

export function useHasModalWindowOverlay(): boolean {
  return useSyncExternalStore(
    subscribeModalOverlay,
    () => modalWindowOverlayCount > 0,
    () => false
  );
}

export function useRegisterModalWindowOverlay(active: boolean): void {
  useEffect(() => {
    if (!active || !isTauriDesktopWindow()) return;
    modalWindowOverlayCount += 1;
    notifyModalOverlayChange();
    return () => {
      modalWindowOverlayCount = Math.max(0, modalWindowOverlayCount - 1);
      notifyModalOverlayChange();
    };
  }, [active]);
}

/** 仅在点击非交互空白区时启动原生无边框窗口拖拽，绝不干扰按钮与输入框点击 */
export function startDesktopWindowDragIfBlank(e: MouseEvent<HTMLElement>): void {
  if (e.button !== 0 || e.detail >= 2 || !isTauriDesktopWindow()) return;
  const target = e.target as HTMLElement | null;
  if (target?.closest(INTERACTIVE_SELECTOR)) return;
  try {
    void getCurrentWindow().startDragging();
  } catch {
    // 非桌面 Tauri 容器忽略
  }
}

/** 双击顶栏空白处切换窗口最大化 / 还原 */
export function toggleDesktopWindowMaximizeIfBlank(
  e: MouseEvent<HTMLElement>
): void {
  if (!isTauriDesktopWindow()) return;
  const target = e.target as HTMLElement | null;
  if (target?.closest(INTERACTIVE_SELECTOR)) return;
  try {
    void getCurrentWindow()
      .toggleMaximize()
      .then(() => {
        notifyWindowStateMaybeChanged();
      })
      .catch(() => {});
  } catch {
    // 忽略非桌面环境
  }
}

function WindowMaximizeRestoreIcon({ maximized }: { maximized: boolean }) {
  if (maximized) {
    return (
      <svg
        viewBox="0 0 12 12"
        className="h-3 w-3 pointer-events-none"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.45"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <path d="M3.6 2.8V2.1C3.6 1.77 3.87 1.5 4.2 1.5H9.9C10.23 1.5 10.5 1.77 10.5 2.1V7.8C10.5 8.13 10.23 8.4 9.9 8.4H9.2" />
        <rect x="1.5" y="3.6" width="6.9" height="6.9" rx="1.25" />
      </svg>
    );
  }
  return (
    <svg
      viewBox="0 0 12 12"
      className="h-3 w-3 pointer-events-none"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.45"
      aria-hidden="true"
    >
      <rect x="1.75" y="1.75" width="8.5" height="8.5" rx="1.6" />
    </svg>
  );
}

interface DesktopWindowControlsProps {
  compact?: boolean;
  /** 作为模态遮罩层右上角悬浮窗口控制胶囊渲染 */
  floating?: boolean;
  /** 全屏独立覆盖层（如 View 播放器顶栏）内嵌窗口控制组时，不因自身注册了 modal overlay 而隐藏 */
  ignoreModalSuppression?: boolean;
}

/**
 * 桌面端无边框沉浸式窗口控制组（最小化 / 最大化还原 / 关闭）
 * - 零原生灰标题栏框线，自然融入光学主舞台与模态页右上角
 * - 严格仅对 GPU `transform` 与 `opacity` 做按压/悬停微动效
 * - 关闭按钮正常触发 Tauri CloseRequested（完整兼容最小化到托盘配置）
 */
export const DesktopWindowControls = memo(function DesktopWindowControls({
  compact = false,
  floating = false,
  ignoreModalSuppression = false,
}: DesktopWindowControlsProps) {
  const [maximized, setMaximized] = useState(false);
  const desktopAvailable = isTauriDesktopWindow();
  const hasModalOverlay = useHasModalWindowOverlay();
  const suppressedByModal = ignoreModalSuppression
    ? false
    : floating
      ? !hasModalOverlay
      : hasModalOverlay;

  useEffect(() => {
    if (!desktopAvailable) return;
    let alive = true;
    let verifyTimer = 0;

    const syncState = async () => {
      try {
        const isMax = await getCurrentWindow().isMaximized();
        if (alive) setMaximized(isMax);
      } catch {
        // 忽略探测异常
      }
    };
    void syncState();

    const scheduleSync = () => {
      void syncState();
      if (verifyTimer) window.clearTimeout(verifyTimer);
      verifyTimer = window.setTimeout(() => {
        void syncState();
      }, 80);
    };

    window.addEventListener("resize", scheduleSync, { passive: true });
    windowStateSyncListeners.add(scheduleSync);

    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWindow()
        .onResized(() => {
          scheduleSync();
        })
        .then((fn) => {
          if (alive) {
            unlisten = fn;
          } else {
            fn();
          }
        })
        .catch(() => {});
    } catch {
      // 忽略监听异常
    }

    return () => {
      alive = false;
      window.removeEventListener("resize", scheduleSync);
      windowStateSyncListeners.delete(scheduleSync);
      if (verifyTimer) window.clearTimeout(verifyTimer);
      if (unlisten) {
        try {
          unlisten();
        } catch {
          // 忽略非桌面环境监听清理异常
        }
      }
    };
  }, [desktopAvailable]);

  const handleMinimize = useCallback(() => {
    try {
      void getCurrentWindow().minimize();
    } catch {
      // 忽略
    }
  }, []);

  const handleToggleMaximize = useCallback(() => {
    try {
      const win = getCurrentWindow();
      void win
        .toggleMaximize()
        .then(() => {
          notifyWindowStateMaybeChanged();
        })
        .catch(() => {});
    } catch {
      // 忽略
    }
  }, []);

  const handleClose = useCallback(() => {
    try {
      void getCurrentWindow().close();
    } catch {
      // 忽略
    }
  }, []);

  if (!desktopAvailable) {
    return null;
  }

  const btnSize = compact ? "h-8 w-8" : "h-8.5 w-8.5";
  const wrapperClass = floating
    ? `liquid-glass cg-gpu-layer fixed top-2.5 right-3.5 z-[70] flex items-center gap-0.5 rounded-2xl p-1 lg:top-[20px] lg:right-[26px] xl:right-[30px] ${
        suppressedByModal ? "invisible pointer-events-none" : "pointer-events-auto"
      }`
    : `cg-divider ml-1 flex shrink-0 items-center gap-0.5 border-l pl-1.5 ${
        suppressedByModal ? "invisible pointer-events-none" : ""
      }`;

  return (
    <div
      data-no-drag="true"
      data-window-controls={floating ? "floating" : "inline"}
      aria-hidden={suppressedByModal || undefined}
      onDoubleClick={(e) => e.stopPropagation()}
      className={wrapperClass}
    >
      <button
        type="button"
        tabIndex={suppressedByModal ? -1 : 0}
        onClick={handleMinimize}
        title="最小化"
        aria-label="最小化窗口"
        className={`cg-win-ctrl-btn flex ${btnSize} items-center justify-center rounded-xl`}
      >
        <Minus className="h-3.5 w-3.5 pointer-events-none" />
      </button>
      <button
        type="button"
        tabIndex={suppressedByModal ? -1 : 0}
        data-maximized={maximized ? "true" : "false"}
        onClick={handleToggleMaximize}
        title={maximized ? "还原窗口" : "最大化窗口"}
        aria-label={maximized ? "还原窗口" : "最大化窗口"}
        className={`cg-win-ctrl-btn flex ${btnSize} items-center justify-center rounded-xl`}
      >
        <WindowMaximizeRestoreIcon maximized={maximized} />
      </button>
      <button
        type="button"
        tabIndex={suppressedByModal ? -1 : 0}
        onClick={handleClose}
        title="关闭窗口"
        aria-label="关闭窗口"
        className={`cg-win-ctrl-btn cg-win-ctrl-close flex ${btnSize} items-center justify-center rounded-xl`}
      >
        <X className="h-4 w-4 pointer-events-none" />
      </button>
    </div>
  );
});
