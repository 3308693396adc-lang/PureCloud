import { memo, useCallback, useEffect, useState, type MouseEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, Square, X } from "lucide-react";

const INTERACTIVE_SELECTOR =
  "button, a, input, textarea, select, [role='button'], [data-no-drag='true']";

function isTauriDesktopWindow(): boolean {
  if (typeof window === "undefined") return false;
  if (window.CloudGlassAndroid) return false;
  return "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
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
    void getCurrentWindow().toggleMaximize();
  } catch {
    // 忽略非桌面环境
  }
}

interface DesktopWindowControlsProps {
  compact?: boolean;
}

/**
 * 桌面端无边框沉浸式窗口控制组（最小化 / 最大化还原 / 关闭）
 * - 零原生灰标题栏框线，自然融入纯白光学主舞台右上角
 * - 关闭按钮正常触发 Tauri CloseRequested（完整兼容最小化到托盘配置）
 */
export const DesktopWindowControls = memo(function DesktopWindowControls({
  compact = false,
}: DesktopWindowControlsProps) {
  const [maximized, setMaximized] = useState(false);
  const desktopAvailable = isTauriDesktopWindow();

  useEffect(() => {
    if (!desktopAvailable) return;
    let alive = true;
    const syncState = async () => {
      try {
        const isMax = await getCurrentWindow().isMaximized();
        if (alive) setMaximized(isMax);
      } catch {
        // 忽略探测异常
      }
    };
    void syncState();

    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWindow()
        .onResized(() => {
          void syncState();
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
      if (unlisten) unlisten();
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
      void win.toggleMaximize().then(() => {
        void win.isMaximized().then(setMaximized).catch(() => {});
      });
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

  return (
    <div
      data-no-drag="true"
      className="ml-1 flex shrink-0 items-center gap-0.5 pl-1.5 border-l border-slate-900/[0.08]"
    >
      <button
        type="button"
        onClick={handleMinimize}
        title="最小化"
        aria-label="最小化窗口"
        className={`cg-btn-ghost flex ${btnSize} items-center justify-center rounded-xl`}
      >
        <Minus className="h-3.5 w-3.5" />
      </button>
      <button
        type="button"
        onClick={handleToggleMaximize}
        title={maximized ? "还原窗口" : "最大化窗口"}
        aria-label={maximized ? "还原窗口" : "最大化窗口"}
        className={`cg-btn-ghost flex ${btnSize} items-center justify-center rounded-xl`}
      >
        {maximized ? (
          <Copy className="h-3 w-3 -scale-x-100" />
        ) : (
          <Square className="h-3 w-3" />
        )}
      </button>
      <button
        type="button"
        onClick={handleClose}
        title="关闭窗口"
        aria-label="关闭窗口"
        className={`cg-tap cg-text-muted flex ${btnSize} items-center justify-center rounded-xl transition-colors hover:bg-rose-500 hover:text-white`}
      >
        <X className="h-4 w-4" />
      </button>
    </div>
  );
});
