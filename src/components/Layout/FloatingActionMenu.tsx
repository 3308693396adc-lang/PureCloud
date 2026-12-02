import { memo, useEffect, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import {
  FolderPlus,
  FolderUp,
  HardDrive,
  Link2,
  Plus,
  QrCode,
  RefreshCw,
  Upload,
} from "lucide-react";
import { SPRING_BOUNCY, SPRING_POPOVER } from "../../types/cloud";
import { triggerHaptic } from "../../utils/haptics";

interface FloatingActionMenuProps {
  visible: boolean;
  isHome: boolean;
  canMutateHere: boolean;
  isAndroidApp: boolean;
  hasCollapsedBasket: boolean;
  onUploadFiles: () => void;
  onUploadFolders: () => void;
  onOpenMkdir: () => void;
  onOpenIngest: () => void;
  onOpenSync: () => void;
  onOpenMountWizard: () => void;
  onRefreshDir: () => void;
}

interface ActionRowItem {
  id: string;
  label: string;
  sub?: string;
  icon: typeof Upload;
  onRun: () => void;
  primary?: boolean;
}

/**
 * 右下角悬浮 `+` 快捷操作菜单：
 * - 专注纯网盘核心高频操作（上传、新建文件夹、链接转存、扫码同步、网盘管理、刷新）；
 * - 智能感知底部中转灵动舱位置，零重叠遮挡、零 backdrop-filter。
 */
export const FloatingActionMenu = memo(function FloatingActionMenu({
  visible,
  isHome,
  canMutateHere,
  isAndroidApp,
  hasCollapsedBasket,
  onUploadFiles,
  onUploadFolders,
  onOpenMkdir,
  onOpenIngest,
  onOpenSync,
  onOpenMountWizard,
  onRefreshDir,
}: FloatingActionMenuProps) {
  const [open, setOpen] = useState(false);

  // 打开抽屉/弹窗时自动收起菜单，但不卸载 DOM，避免同帧销毁引发抽屉首帧卡顿
  useEffect(() => {
    if (!visible && open) {
      setOpen(false);
    }
  }, [visible, open]);

  const actions: ActionRowItem[] = canMutateHere
    ? [
        {
          id: "upload",
          label: "上传文件",
          icon: Upload,
          onRun: onUploadFiles,
          primary: true,
        },
        ...(!isAndroidApp
          ? [
              {
                id: "upload_dir",
                label: "上传文件夹",
                icon: FolderUp,
                onRun: onUploadFolders,
              } satisfies ActionRowItem,
            ]
          : []),
        {
          id: "mkdir",
          label: "新建文件夹",
          icon: FolderPlus,
          onRun: onOpenMkdir,
        },
        {
          id: "ingest",
          label: "链接转存",
          icon: Link2,
          onRun: onOpenIngest,
        },
        {
          id: "refresh",
          label: "刷新",
          icon: RefreshCw,
          onRun: onRefreshDir,
        },
        {
          id: "mount",
          label: "网盘管理",
          icon: HardDrive,
          onRun: onOpenMountWizard,
        },
      ]
    : [
        {
          id: "ingest",
          label: "链接转存",
          icon: Link2,
          onRun: onOpenIngest,
          primary: true,
        },
        {
          id: "sync",
          label: "扫码同步",
          icon: QrCode,
          onRun: onOpenSync,
        },
        {
          id: "mount",
          label: isHome ? "网盘管理" : "添加网盘",
          icon: HardDrive,
          onRun: onOpenMountWizard,
        },
      ];

  const bottomClass = hasCollapsedBasket
    ? "bottom-[84px] lg:bottom-22"
    : "bottom-5 lg:bottom-7";

  return (
    <>
      <AnimatePresence>
        {open && visible && (
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.14 }}
            onClick={() => {
              triggerHaptic("light");
              setOpen(false);
            }}
            className="fixed inset-0 z-30 bg-black/15"
          />
        )}
      </AnimatePresence>

      <div
        aria-hidden={!visible}
        className={`pointer-events-none fixed right-4 z-40 flex flex-col items-end gap-2.5 pb-[env(safe-area-inset-bottom)] transition-opacity duration-150 lg:right-7 ${bottomClass} ${
          visible ? "opacity-100" : "opacity-0"
        }`}
      >
        <AnimatePresence>
          {open && visible && (
            <motion.div
              initial={{ opacity: 0, y: 12, scale: 0.94 }}
              animate={{ opacity: 1, y: 0, scale: 1 }}
              exit={{ opacity: 0, y: 8, scale: 0.96 }}
              transition={SPRING_POPOVER}
              className="liquid-glass-elevated cg-gpu-layer pointer-events-auto w-[212px] origin-bottom-right overflow-hidden rounded-[22px] p-1.5"
            >
              {actions.map((item, idx) => {
                const Icon = item.icon;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => {
                      triggerHaptic("medium");
                      setOpen(false);
                      item.onRun();
                    }}
                    className={`cg-tap flex w-full items-center gap-3 rounded-2xl px-3 py-2.5 text-left ${
                      idx > 0 ? "mt-0.5" : ""
                    } ${
                      item.primary
                        ? "cg-ink-tint cg-text font-semibold"
                        : "hover:bg-slate-900/[0.045]"
                    }`}
                  >
                    <span
                      className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-xl ${
                        item.primary
                          ? "cg-ink-badge"
                          : "cg-icon-lens cg-text"
                      }`}
                    >
                      <Icon className="h-4 w-4" />
                    </span>
                    <div className="min-w-0 flex-1">
                      <div className="cg-text truncate text-[12.5px] font-semibold leading-tight">
                        {item.label}
                      </div>
                      {item.sub && (
                        <div className="cg-text-muted mt-0.5 truncate text-[10px]">
                          {item.sub}
                        </div>
                      )}
                    </div>
                  </button>
                );
              })}
            </motion.div>
          )}
        </AnimatePresence>

        {/* 主悬浮 + 按钮 */}
        <motion.button
          type="button"
          disabled={!visible}
          whileTap={{ scale: 0.93 }}
          transition={SPRING_BOUNCY}
          onClick={() => {
            if (!visible) return;
            triggerHaptic("medium");
            setOpen((v) => !v);
          }}
          aria-label="快捷操作"
          title="快捷操作"
          className={`cg-btn-primary flex h-13.5 w-13.5 items-center justify-center rounded-[19px] shadow-[0_14px_30px_-8px_rgba(15,23,42,0.34)] ${
            visible ? "pointer-events-auto" : "pointer-events-none"
          }`}
        >
          <motion.span
            animate={{ rotate: open ? 45 : 0 }}
            transition={SPRING_BOUNCY}
            className="flex items-center justify-center"
          >
            <Plus className="h-6 w-6 stroke-[2.3]" />
          </motion.span>
        </motion.button>
      </div>
    </>
  );
});
