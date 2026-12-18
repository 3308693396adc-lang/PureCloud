import { MembershipAction } from "../../library/MembershipAction";
import { AnimatePresence, motion } from "framer-motion";
import {
  Check,
  Copy,
  Download,
  Eye,
  FolderOpen,
  FolderOutput,
  Info,
  Pencil,
  ShoppingBasket,
  Trash2,
} from "lucide-react";
import {
  formatBytes,
  SPRING_POPOVER,
  SPRING_SHEET_ELASTIC,
  type FsEntry,
} from "../../types/cloud";
import { isArchiveFile, isWordFile } from "../../utils/cloudBinary";
import { FileTypeGlyph, getFileTypeLabel } from "../ui/FileTypeIcon";

interface FileContextMenuProps {
  x: number;
  y: number;
  entry: FsEntry | null;
  inBasket?: boolean;
  isLocalMountEntry?: boolean;
  onClose: () => void;
  onOpenOrPreview: (entry: FsEntry) => void;
  onRename: (entry: FsEntry) => void;
  onDelete: (entry: FsEntry) => void;
  onRemoveLocalMount?: (entry: FsEntry) => void;
  onCopyLink: (entry: FsEntry) => void;
  onDownload: (entry: FsEntry) => void;
  onShowInfo: (entry: FsEntry) => void;
  onAddToBasket?: (entry: FsEntry) => void;
  onExtractArchiveHere?: (entry: FsEntry) => void;
  onToast?: (msg: string) => void;
}

export function FileContextMenu({
  x,
  y,
  entry,
  inBasket = false,
  isLocalMountEntry = false,
  onClose,
  onOpenOrPreview,
  onRename,
  onDelete,
  onRemoveLocalMount,
  onCopyLink,
  onDownload,
  onShowInfo,
  onAddToBasket,
  onExtractArchiveHere,
  onToast,
}: FileContextMenuProps) {
  const isMobile = typeof window !== "undefined" && window.innerWidth < 640;
  const safeX =
    typeof window !== "undefined"
      ? Math.max(12, Math.min(x, window.innerWidth - 248))
      : x;
  const safeY =
    typeof window !== "undefined"
      ? Math.max(12, Math.min(y, window.innerHeight - 360))
      : y;

  const act = (fn: () => void) => {
    fn();
    onClose();
  };

  return (
    <AnimatePresence>
      {entry && (
        <div
          className="fixed inset-0 z-50"
          onClick={onClose}
          onContextMenu={(e) => {
            e.preventDefault();
            onClose();
          }}
        >
          {isMobile ? (
            /* 移动端：高定原生手感底部操作面板 (Action Sheet) */
            <>
              <motion.div
                initial={{ opacity: 0 }}
                animate={{ opacity: 1 }}
                exit={{ opacity: 0 }}
                transition={{ duration: 0.14 }}
                className="cg-overlay fixed inset-0"
              />
              <motion.div
                initial={{ y: "100%" }}
                animate={{ y: 0 }}
                exit={{ y: "100%" }}
                transition={SPRING_SHEET_ELASTIC}
                onClick={(e) => e.stopPropagation()}
                className="cg-gpu-layer fixed inset-x-0 bottom-0 z-50 will-change-transform"
              >
                <div className="liquid-glass-elevated cg-text relative overflow-hidden rounded-t-[30px] px-4 pt-3 pb-7 text-sm">
                  <div
                    aria-hidden="true"
                    className="liquid-refract-rim absolute inset-x-8 top-0 h-[1px]"
                  />
                  <div className="mx-auto mb-3.5 h-1 w-10 rounded-full bg-slate-400/30" />

                  <div className="cg-card flex items-center gap-3 rounded-2xl p-3">
                    <FileTypeGlyph entry={entry} size="row" />
                    <div className="min-w-0 flex-1">
                      <div className="cg-text truncate text-sm font-semibold">
                        {entry.name}
                      </div>
                      <div className="cg-num cg-text-muted mt-0.5 text-[11px]">
                        {getFileTypeLabel(entry)}
                        {!entry.is_dir ? ` · ${formatBytes(entry.size)}` : ""}
                      </div>
                    </div>
                  </div>

                  <div className="mt-2.5 space-y-0.5">
                    <button
                      type="button"
                      onClick={() => act(() => onOpenOrPreview(entry))}
                      className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      {entry.is_dir ? (
                        <FolderOpen className="cg-text-muted h-4 w-4" />
                      ) : (
                        <Eye className="cg-text-muted h-4 w-4" />
                      )}
                      <span>
                        {entry.is_dir
                          ? "打开"
                          : isWordFile(entry.name)
                          ? "阅读 / 编辑"
                          : entry.category === "archive" || isArchiveFile(entry.name)
                          ? "解析 / 浏览压缩包"
                          : "预览"}
                      </span>
                    </button>

                    <MembershipAction entry={entry} onDone={onClose} onToast={onToast} />
                    {!entry.is_dir &&
                      onExtractArchiveHere &&
                      (entry.category === "archive" || isArchiveFile(entry.name)) && (
                        <button
                          type="button"
                          onClick={() => act(() => onExtractArchiveHere(entry))}
                          className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                        >
                          <FolderOutput className="cg-text-muted h-4 w-4" />
                          <span>解压到当前网盘目录</span>
                        </button>
                      )}

                    {onAddToBasket && (
                      <button
                        type="button"
                        onClick={() => act(() => onAddToBasket(entry))}
                        className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-semibold active:bg-slate-900/[0.05]"
                      >
                        {inBasket ? (
                          <Check className="cg-text h-4 w-4" />
                        ) : (
                          <ShoppingBasket className="cg-text h-4 w-4" />
                        )}
                        <span>
                          {inBasket ? "移出中转栏" : "加入中转栏"}
                        </span>
                      </button>
                    )}

                    {!isLocalMountEntry && (
                      <button
                        type="button"
                        onClick={() => act(() => onRename(entry))}
                        className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                      >
                        <Pencil className="cg-text-muted h-4 w-4" />
                        <span>重命名</span>
                      </button>
                    )}

                    {!entry.is_dir && (
                      <>
                        <button
                          type="button"
                          onClick={() => act(() => onCopyLink(entry))}
                          className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                        >
                          <Copy className="cg-text-muted h-4 w-4" />
                          <span>复制链接</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => act(() => onDownload(entry))}
                          className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                        >
                          <Download className="cg-text-muted h-4 w-4" />
                          <span>下载</span>
                        </button>
                      </>
                    )}

                    <button
                      type="button"
                      onClick={() => act(() => onShowInfo(entry))}
                      className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      <Info className="cg-text-muted h-4 w-4" />
                      <span>详情</span>
                    </button>

                    <div className="cg-divider my-1.5 border-t" />

                    {isLocalMountEntry && onRemoveLocalMount ? (
                      <button
                        type="button"
                        onClick={() => act(() => onRemoveLocalMount(entry))}
                        className="cg-tap flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-semibold text-amber-700 active:bg-amber-50"
                      >
                        <Trash2 className="h-4 w-4" />
                        <span>移出此目录</span>
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => act(() => onDelete(entry))}
                        className="cg-tap flex w-full items-center gap-3 rounded-xl px-3.5 py-2.5 text-left text-[13.5px] font-semibold text-rose-600 active:bg-rose-50"
                      >
                        <Trash2 className="h-4 w-4" />
                        <span>删除</span>
                      </button>
                    )}
                  </div>

                  <button
                    type="button"
                    onClick={onClose}
                    className="cg-btn-secondary mt-3 w-full rounded-2xl py-3 text-center text-[13px] font-semibold"
                  >
                    取消
                  </button>
                </div>
              </motion.div>
            </>
          ) : (
            /* 桌面端：光学微晶悬浮上下文菜单 */
            <motion.div
              initial={{ opacity: 0, scale: 0.96, y: -4 }}
              animate={{ opacity: 1, scale: 1, y: 0 }}
              exit={{ opacity: 0, scale: 0.97, y: -3 }}
              transition={SPRING_POPOVER}
              style={{ left: safeX, top: safeY }}
              onClick={(e) => e.stopPropagation()}
              className="liquid-glass-elevated cg-gpu-layer cg-text fixed w-56 origin-top-left overflow-hidden rounded-[20px] p-1.5 text-xs"
            >
              <div
                aria-hidden="true"
                className="liquid-refract-rim absolute inset-x-4 top-0 h-[1px]"
              />
              <div className="cg-card flex items-center gap-2.5 rounded-xl px-2.5 py-2">
                <FileTypeGlyph entry={entry} size="row" />
                <div className="min-w-0 flex-1">
                  <div className="cg-text truncate font-semibold">{entry.name}</div>
                  <div className="cg-num cg-text-subtle mt-0.5 text-[10.5px]">
                    {getFileTypeLabel(entry)}
                    {!entry.is_dir ? ` · ${formatBytes(entry.size)}` : ""}
                  </div>
                </div>
              </div>

              <div className="mt-1.5 space-y-0.5">
                <button
                  type="button"
                  onClick={() => act(() => onOpenOrPreview(entry))}
                  className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                >
                  {entry.is_dir ? (
                    <FolderOpen className="cg-text-muted h-3.5 w-3.5" />
                  ) : (
                    <Eye className="cg-text-muted h-3.5 w-3.5" />
                  )}
                  <span>
                    {entry.is_dir
                      ? "打开"
                      : isWordFile(entry.name)
                      ? "阅读 / 编辑"
                      : entry.category === "archive" || isArchiveFile(entry.name)
                      ? "解析 / 浏览压缩包"
                      : "预览"}
                  </span>
                </button>

                <MembershipAction entry={entry} onDone={onClose} onToast={onToast} />
                {!entry.is_dir &&
                  onExtractArchiveHere &&
                  (entry.category === "archive" || isArchiveFile(entry.name)) && (
                    <button
                      type="button"
                      onClick={() => act(() => onExtractArchiveHere(entry))}
                      className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      <FolderOutput className="cg-text-muted h-3.5 w-3.5" />
                      <span>解压到当前网盘目录</span>
                    </button>
                  )}

                {onAddToBasket && (
                  <button
                    type="button"
                    onClick={() => act(() => onAddToBasket(entry))}
                    className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-semibold hover:bg-slate-900/[0.05]"
                  >
                    {inBasket ? (
                      <Check className="cg-text h-3.5 w-3.5" />
                    ) : (
                      <ShoppingBasket className="cg-text h-3.5 w-3.5" />
                    )}
                    <span>{inBasket ? "移出中转栏" : "加入中转栏"}</span>
                  </button>
                )}

                <div className="cg-divider my-1 border-t" />

                {!isLocalMountEntry && (
                  <button
                    type="button"
                    onClick={() => act(() => onRename(entry))}
                    className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                  >
                    <Pencil className="cg-text-muted h-3.5 w-3.5" />
                    <span>重命名</span>
                  </button>
                )}

                {!entry.is_dir && (
                  <>
                    <button
                      type="button"
                      onClick={() => act(() => onCopyLink(entry))}
                      className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      <Copy className="cg-text-muted h-3.5 w-3.5" />
                      <span>复制链接</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => act(() => onDownload(entry))}
                      className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                    >
                      <Download className="cg-text-muted h-3.5 w-3.5" />
                      <span>下载</span>
                    </button>
                  </>
                )}

                <button
                  type="button"
                  onClick={() => act(() => onShowInfo(entry))}
                  className="cg-tap cg-text flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-medium hover:bg-white/40 dark:hover:bg-white/[0.06]"
                >
                  <Info className="cg-text-muted h-3.5 w-3.5" />
                  <span>详情</span>
                </button>

                <div className="cg-divider my-1 border-t" />

                {isLocalMountEntry && onRemoveLocalMount ? (
                  <button
                    type="button"
                    onClick={() => act(() => onRemoveLocalMount(entry))}
                    className="cg-tap flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-semibold text-amber-700 hover:bg-amber-50"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                    <span>移出此目录</span>
                  </button>
                ) : (
                  <button
                    type="button"
                    onClick={() => act(() => onDelete(entry))}
                    className="cg-tap flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left font-semibold text-rose-600 hover:bg-rose-50"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                    <span>删除</span>
                  </button>
                )}
              </div>
            </motion.div>
          )}
        </div>
      )}
    </AnimatePresence>
  );
}
