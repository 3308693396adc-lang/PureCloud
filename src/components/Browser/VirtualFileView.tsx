import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronRight,
  MoreHorizontal,
  ShoppingBasket,
} from "lucide-react";
import { formatBytes, formatDateTime, type FsEntry } from "../../types/cloud";
import type { FileSortBy, FileSortOrder } from "../../types/engine";
import { triggerHaptic } from "../../utils/haptics";
import { EntryThumbnail } from "../ui/EntryThumbnail";
import { getFileTypeLabel } from "../ui/FileTypeIcon";

export interface VideoPosterOverride {
  poster?: string;
  progressPct?: number;
}

interface VirtualFileViewProps {
  items: FsEntry[];
  viewMode: "list" | "grid";
  scrollContainer: HTMLElement | null;
  basketPathSet: Set<string>;
  videoPosterMap?: Record<string, VideoPosterOverride>;
  selectionMode?: boolean;
  selectedPathSet?: Set<string>;
  sortBy?: FileSortBy;
  sortOrder?: FileSortOrder;
  onSortColumn?: (field: FileSortBy) => void;
  isTopDriveMountEntry: (entry: FsEntry) => boolean;
  onOpenOrPreview: (entry: FsEntry) => void;
  onToggleBasket: (entry: FsEntry) => void;
  onToggleSelect?: (entry: FsEntry) => void;
  onOpenContextMenu: (x: number, y: number, entry: FsEntry) => void;
  onPrefetchDir: (fullPath: string) => void;
  onPrefetchVideo?: (fullPath: string) => void;
  onCloudDragStateChange?: (dragging: boolean) => void;
}

const LIST_ROW_HEIGHT = 58;
const LIST_OVERSCAN = 12;
const VIRTUAL_THRESHOLD = 40;

const GRID_ROW_HEIGHT = 212;
const GRID_GAP = 14;
const GRID_OVERSCAN_ROWS = 4;

function computeGridColumns(width: number): number {
  if (width >= 1320) return 6;
  if (width >= 1040) return 5;
  if (width >= 768) return 4;
  if (width >= 540) return 3;
  return 2;
}

function buildMobileSubtitle(entry: FsEntry, isMountRoot: boolean): string {
  if (isMountRoot) {
    if (entry.full_path === "/aliyun") return "阿里云盘 · 点击进入";
    if (entry.full_path === "/quark") return "夸克网盘 · 点击进入";
    if (entry.full_path === "/gdrive") return "Google Drive · 点击进入";
    if (entry.drive_kind === "baidu") return "百度网盘 · 点击进入";
    if (entry.drive_kind === "pan123") return "123云盘 · 点击进入";
    return "已挂载云盘 · 点击进入";
  }
  const dateShort = entry.modified ? formatDateTime(entry.modified).slice(0, 10) : "";
  if (entry.is_dir) {
    return dateShort ? `文件夹 · ${dateShort}` : "文件夹";
  }
  return dateShort
    ? `${formatBytes(entry.size)} · ${dateShort}`
    : formatBytes(entry.size);
}

interface RowItemProps {
  entry: FsEntry;
  inBasket: boolean;
  posterOverride?: VideoPosterOverride;
  selectionMode: boolean;
  isSelected: boolean;
  isMountRoot: boolean;
  showTopDivider: boolean;
  fixedHeight?: number;
  onOpenOrPreview: (entry: FsEntry) => void;
  onToggleBasket: (entry: FsEntry) => void;
  onToggleSelect?: (entry: FsEntry) => void;
  onOpenContextMenu: (x: number, y: number, entry: FsEntry) => void;
  onPrefetchDir: (fullPath: string) => void;
  onPrefetchVideo?: (fullPath: string) => void;
  onCloudDragStateChange?: (dragging: boolean) => void;
}

const FileListRow = memo(function FileListRow({
  entry,
  inBasket,
  posterOverride,
  selectionMode,
  isSelected,
  isMountRoot,
  showTopDivider,
  fixedHeight,
  onOpenOrPreview,
  onToggleBasket,
  onToggleSelect,
  onOpenContextMenu,
  onPrefetchDir,
  onPrefetchVideo,
  onCloudDragStateChange,
}: RowItemProps) {
  const longPressRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const canCheck = selectionMode && !isMountRoot;
  const dateDisplay = entry.modified ? formatDateTime(entry.modified) : "—";

  return (
    <div
      style={fixedHeight ? { height: fixedHeight } : undefined}
      draggable={!isMountRoot}
      onDragStart={(e) => {
        if (isMountRoot) return;
        e.dataTransfer.effectAllowed = "copyMove";
        e.dataTransfer.setData(
          "application/x-cloudglass-entry",
          JSON.stringify(entry)
        );
        onCloudDragStateChange?.(true);
      }}
      onDragEnd={() => {
        onCloudDragStateChange?.(false);
      }}
      onClick={() => {
        triggerHaptic("light");
        if (canCheck && onToggleSelect) {
          onToggleSelect(entry);
        } else {
          onOpenOrPreview(entry);
        }
      }}
      onPointerEnter={() => {
        if (entry.is_dir) onPrefetchDir(entry.full_path);
        else if (entry.category === "video") onPrefetchVideo?.(entry.full_path);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        triggerHaptic("heavy");
        onOpenContextMenu(e.clientX, e.clientY, entry);
      }}
      onTouchStart={(e) => {
        if (entry.is_dir) onPrefetchDir(entry.full_path);
        else if (entry.category === "video") onPrefetchVideo?.(entry.full_path);
        const t = e.touches[0];
        longPressRef.current = setTimeout(() => {
          triggerHaptic("heavy");
          onOpenContextMenu(t.clientX, t.clientY, entry);
        }, 460);
      }}
      onTouchEnd={() => {
        if (longPressRef.current) clearTimeout(longPressRef.current);
      }}
      onTouchMove={() => {
        if (longPressRef.current) clearTimeout(longPressRef.current);
      }}
      className={`cg-file-row group relative flex h-[58px] cursor-pointer items-center gap-3 px-4 sm:px-5 ${
        showTopDivider ? "cg-divider border-t" : ""
      } ${isSelected ? "cg-ink-tint" : inBasket ? "bg-slate-900/[0.024]" : ""}`}
    >
      {/* 选中 / 入舱左侧精密主色光柱 */}
      {(isSelected || inBasket) && (
        <span
          aria-hidden="true"
          style={{ backgroundColor: "var(--cg-ink)" }}
          className="absolute top-2.5 bottom-2.5 left-0 w-[3px] rounded-r-full"
        />
      )}

      {/* 第 1 列：复选框 + 立体图标/缩略图 + 名称 */}
      <div className="flex min-w-0 flex-1 items-center gap-3.5">
        {canCheck && (
          <span
            aria-checked={isSelected}
            className={`flex h-5 w-5 shrink-0 items-center justify-center rounded-md border transition-colors ${
              isSelected
                ? "cg-ink-badge border-transparent"
                : "border-slate-900/20 bg-white shadow-2xs"
            }`}
          >
            {isSelected && <Check className="h-3.5 w-3.5 stroke-[2.8]" />}
          </span>
        )}
        <EntryThumbnail
          entry={entry}
          isMountRoot={isMountRoot}
          mode="row"
          overridePoster={posterOverride?.poster}
          playbackProgressPct={posterOverride?.progressPct}
        />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="cg-text truncate text-[13.5px] font-medium tracking-[-0.006em] leading-snug">
              {entry.name}
            </span>
            {inBasket && (
              <span className="cg-ink-tint-strong cg-text hidden shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold sm:inline-block">
                已入舱
              </span>
            )}
          </div>
          <div className="cg-num cg-text-muted mt-0.5 truncate text-[11px] md:hidden">
            {buildMobileSubtitle(entry, isMountRoot)}
          </div>
        </div>
      </div>

      {/* 第 2 列（大桌面）：类型 */}
      <div className="cg-text-muted hidden w-28 shrink-0 truncate text-xs xl:block">
        {getFileTypeLabel(entry, isMountRoot)}
      </div>

      {/* 第 3 列（桌面）：大小 */}
      <div className="cg-num cg-text-muted hidden w-24 shrink-0 text-right font-mono text-xs md:block">
        {entry.is_dir ? "—" : formatBytes(entry.size)}
      </div>

      {/* 第 4 列（桌面）：修改时间 */}
      <div className="cg-num cg-text-subtle hidden w-38 shrink-0 text-right font-mono text-[11.5px] md:block">
        {dateDisplay}
      </div>

      {/* 第 5 列：动作按钮 */}
      <div className="flex w-auto shrink-0 items-center justify-end gap-1 md:w-[78px]">
        {!isMountRoot && (
          <button
            type="button"
            title={inBasket ? "移出中转舱" : "加入中转舱"}
            onClick={(e) => {
              e.stopPropagation();
              triggerHaptic("medium");
              onToggleBasket(entry);
            }}
            className={`cg-tap flex h-8 w-8 items-center justify-center rounded-xl ${
              inBasket
                ? "cg-ink-badge"
                : "cg-text-muted opacity-85 hover:bg-slate-900/[0.06] hover:text-[var(--cg-ink)] md:opacity-0 md:group-hover:opacity-100"
            }`}
          >
            {inBasket ? (
              <Check className="h-3.5 w-3.5 stroke-[2.6]" />
            ) : (
              <ShoppingBasket className="h-3.5 w-3.5" />
            )}
          </button>
        )}

        {isMountRoot ? (
          <ChevronRight className="cg-text-subtle h-4 w-4" />
        ) : (
          <button
            type="button"
            title="更多操作"
            onClick={(e) => {
              e.stopPropagation();
              const rect = e.currentTarget.getBoundingClientRect();
              onOpenContextMenu(rect.left - 172, rect.bottom + 6, entry);
            }}
            className="cg-tap cg-text-muted flex h-8 w-8 items-center justify-center rounded-xl hover:bg-slate-900/[0.06] hover:text-[var(--cg-ink)]"
          >
            <MoreHorizontal className="h-4 w-4" />
          </button>
        )}
      </div>
    </div>
  );
});

interface GridCardProps {
  entry: FsEntry;
  inBasket: boolean;
  posterOverride?: VideoPosterOverride;
  selectionMode: boolean;
  isSelected: boolean;
  isMountRoot: boolean;
  onOpenOrPreview: (entry: FsEntry) => void;
  onToggleBasket: (entry: FsEntry) => void;
  onToggleSelect?: (entry: FsEntry) => void;
  onOpenContextMenu: (x: number, y: number, entry: FsEntry) => void;
  onPrefetchDir: (fullPath: string) => void;
  onPrefetchVideo?: (fullPath: string) => void;
  onCloudDragStateChange?: (dragging: boolean) => void;
}

const FileGridCard = memo(function FileGridCard({
  entry,
  inBasket,
  posterOverride,
  selectionMode,
  isSelected,
  isMountRoot,
  onOpenOrPreview,
  onToggleBasket,
  onToggleSelect,
  onOpenContextMenu,
  onPrefetchDir,
  onPrefetchVideo,
  onCloudDragStateChange,
}: GridCardProps) {
  const longPressRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const canCheck = selectionMode && !isMountRoot;
  const dateShort = entry.modified ? formatDateTime(entry.modified).slice(0, 10) : "";

  return (
    <div
      draggable={!isMountRoot}
      onDragStart={(e) => {
        if (isMountRoot) return;
        e.dataTransfer.effectAllowed = "copyMove";
        e.dataTransfer.setData(
          "application/x-cloudglass-entry",
          JSON.stringify(entry)
        );
        onCloudDragStateChange?.(true);
      }}
      onDragEnd={() => {
        onCloudDragStateChange?.(false);
      }}
      onClick={() => {
        triggerHaptic("light");
        if (canCheck && onToggleSelect) {
          onToggleSelect(entry);
        } else {
          onOpenOrPreview(entry);
        }
      }}
      onPointerEnter={() => {
        if (entry.is_dir) onPrefetchDir(entry.full_path);
        else if (entry.category === "video") onPrefetchVideo?.(entry.full_path);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        triggerHaptic("heavy");
        onOpenContextMenu(e.clientX, e.clientY, entry);
      }}
      onTouchStart={(e) => {
        if (entry.is_dir) onPrefetchDir(entry.full_path);
        else if (entry.category === "video") onPrefetchVideo?.(entry.full_path);
        const t = e.touches[0];
        longPressRef.current = setTimeout(() => {
          triggerHaptic("heavy");
          onOpenContextMenu(t.clientX, t.clientY, entry);
        }, 460);
      }}
      onTouchEnd={() => {
        if (longPressRef.current) clearTimeout(longPressRef.current);
      }}
      onTouchMove={() => {
        if (longPressRef.current) clearTimeout(longPressRef.current);
      }}
      className={`cg-file-card group relative flex h-[198px] cursor-pointer flex-col overflow-hidden rounded-[20px] p-2.5 ${
        isSelected || inBasket ? "ring-2 ring-[var(--cg-ink)]" : ""
      } ${isSelected ? "cg-ink-tint" : ""}`}
    >
      {/* 左上角：勾选 / 入舱钮 */}
      {canCheck ? (
        <span
          aria-checked={isSelected}
          className={`absolute top-3.5 left-3.5 z-10 flex h-6 w-6 items-center justify-center rounded-lg border ${
            isSelected
              ? "cg-ink-badge border-transparent"
              : "border-slate-900/18 bg-white/95 shadow-xs"
          }`}
        >
          {isSelected && <Check className="h-3.5 w-3.5 stroke-[2.8]" />}
        </span>
      ) : (
        !isMountRoot && (
          <button
            type="button"
            title={inBasket ? "移出中转舱" : "加入中转舱"}
            onClick={(e) => {
              e.stopPropagation();
              triggerHaptic("medium");
              onToggleBasket(entry);
            }}
            className={`cg-tap absolute top-3.5 left-3.5 z-10 flex h-7.5 w-7.5 items-center justify-center rounded-xl border ${
              inBasket
                ? "cg-ink-badge border-transparent"
                : "border-slate-900/[0.09] bg-white/95 cg-text shadow-xs opacity-90 sm:opacity-0 sm:group-hover:opacity-100"
            }`}
          >
            {inBasket ? (
              <Check className="h-3.5 w-3.5 stroke-[2.6]" />
            ) : (
              <ShoppingBasket className="h-3.5 w-3.5" />
            )}
          </button>
        )
      )}

      {/* 右上角：更多菜单 */}
      {!isMountRoot && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            const rect = e.currentTarget.getBoundingClientRect();
            onOpenContextMenu(rect.left, rect.bottom + 6, entry);
          }}
          className="cg-tap absolute top-3.5 right-3.5 z-10 flex h-7.5 w-7.5 items-center justify-center rounded-xl border border-slate-900/[0.09] bg-white/95 cg-text shadow-xs opacity-90 sm:opacity-0 sm:group-hover:opacity-100"
        >
          <MoreHorizontal className="h-3.5 w-3.5" />
        </button>
      )}

      {/* 拍立得圆角预览视窗 */}
      <div className="flex flex-1 items-center justify-center overflow-hidden rounded-[14px] border border-slate-900/[0.045] bg-[#F2F6FD]">
        <EntryThumbnail
          entry={entry}
          isMountRoot={isMountRoot}
          mode="grid"
          overridePoster={posterOverride?.poster}
          playbackProgressPct={posterOverride?.progressPct}
        />
      </div>

      {/* 底部元信息 */}
      <div className="mt-2.5 min-w-0 px-1">
        <div
          title={entry.name}
          className="cg-text truncate text-[12.5px] font-semibold leading-snug"
        >
          {entry.name}
        </div>
        <div className="cg-num cg-text-muted mt-0.5 flex items-center justify-between gap-1 text-[10.5px]">
          <span className="truncate">
            {entry.is_dir ? "文件夹" : formatBytes(entry.size)}
          </span>
          {dateShort && (
            <span className="cg-text-subtle hidden shrink-0 font-mono sm:inline">
              {dateShort.slice(5)}
            </span>
          )}
        </div>
      </div>
    </div>
  );
});

export const VirtualFileView = memo(function VirtualFileView({
  items,
  viewMode,
  scrollContainer,
  basketPathSet,
  videoPosterMap,
  selectionMode = false,
  selectedPathSet,
  sortBy,
  sortOrder,
  onSortColumn,
  isTopDriveMountEntry,
  onOpenOrPreview,
  onToggleBasket,
  onToggleSelect,
  onOpenContextMenu,
  onPrefetchDir,
  onPrefetchVideo,
  onCloudDragStateChange,
}: VirtualFileViewProps) {
  const wrapperRef = useRef<HTMLDivElement | null>(null);
  const [viewportHeight, setViewportHeight] = useState(720);
  const [containerWidth, setContainerWidth] = useState(960);
  const [quantizedAnchor, setQuantizedAnchor] = useState(0);

  const useVirtual = items.length > VIRTUAL_THRESHOLD;
  const rowStep = viewMode === "list" ? LIST_ROW_HEIGHT : GRID_ROW_HEIGHT;
  const anchorRef = useRef(0);

  const syncMetrics = useCallback(() => {
    if (scrollContainer) {
      setViewportHeight(scrollContainer.clientHeight || 720);
      if (useVirtual) {
        const nextAnchor = Math.floor(scrollContainer.scrollTop / rowStep);
        if (nextAnchor !== anchorRef.current) {
          anchorRef.current = nextAnchor;
          setQuantizedAnchor(nextAnchor);
        }
      }
    }
    if (wrapperRef.current) {
      setContainerWidth(wrapperRef.current.clientWidth || 960);
    }
  }, [scrollContainer, useVirtual, rowStep]);

  useEffect(() => {
    syncMetrics();
    if (!scrollContainer) return;

    const ro = new ResizeObserver(() => {
      syncMetrics();
    });
    ro.observe(scrollContainer);
    if (wrapperRef.current) ro.observe(wrapperRef.current);

    if (!useVirtual) {
      return () => {
        ro.disconnect();
      };
    }

    let rafId: number | null = null;
    const onScroll = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        const nextAnchor = Math.floor(scrollContainer.scrollTop / rowStep);
        if (nextAnchor !== anchorRef.current) {
          anchorRef.current = nextAnchor;
          setQuantizedAnchor(nextAnchor);
        }
      });
    };

    scrollContainer.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      scrollContainer.removeEventListener("scroll", onScroll);
      if (rafId !== null) cancelAnimationFrame(rafId);
      ro.disconnect();
    };
  }, [scrollContainer, syncMetrics, useVirtual, rowStep]);

  // ==================== 列表模式 ====================
  const useVirtualList = viewMode === "list" && useVirtual;

  const listRange = useMemo(() => {
    if (!useVirtualList) {
      return { start: 0, end: items.length, totalHeight: 0, offsetY: 0 };
    }
    const totalHeight = items.length * LIST_ROW_HEIGHT;
    const start = Math.max(0, quantizedAnchor - LIST_OVERSCAN);
    const visibleCount =
      Math.ceil(viewportHeight / LIST_ROW_HEIGHT) + LIST_OVERSCAN * 2;
    const end = Math.min(items.length, start + visibleCount);
    return {
      start,
      end,
      totalHeight,
      offsetY: start * LIST_ROW_HEIGHT,
    };
  }, [useVirtualList, items.length, quantizedAnchor, viewportHeight]);

  // ==================== 画廊网格模式 ====================
  const gridCols = useMemo(
    () => computeGridColumns(containerWidth),
    [containerWidth]
  );
  const totalGridRows = Math.ceil(items.length / gridCols);
  const useVirtualGrid = viewMode === "grid" && useVirtual;

  const gridRange = useMemo(() => {
    if (!useVirtualGrid) {
      return { startRow: 0, endRow: totalGridRows, totalHeight: 0, offsetY: 0 };
    }
    const totalHeight = totalGridRows * GRID_ROW_HEIGHT;
    const startRow = Math.max(0, quantizedAnchor - GRID_OVERSCAN_ROWS);
    const visibleRows =
      Math.ceil(viewportHeight / GRID_ROW_HEIGHT) + GRID_OVERSCAN_ROWS * 2;
    const endRow = Math.min(totalGridRows, startRow + visibleRows);
    return {
      startRow,
      endRow,
      totalHeight,
      offsetY: startRow * GRID_ROW_HEIGHT,
    };
  }, [useVirtualGrid, totalGridRows, quantizedAnchor, viewportHeight]);

  const renderSortIcon = (field: FileSortBy) => {
    if (sortBy !== field) return null;
    return sortOrder === "asc" ? (
      <ArrowUp className="h-3 w-3" />
    ) : (
      <ArrowDown className="h-3 w-3" />
    );
  };

  if (viewMode === "list") {
    const listHeader = (
      <div className="cg-divider hidden h-10 items-center gap-3 border-b bg-[#F4F7FE] px-5 text-[11px] font-semibold tracking-wider text-slate-400 uppercase md:flex">
        <button
          type="button"
          onClick={() => onSortColumn?.("name")}
          className={`flex min-w-0 flex-1 items-center gap-1 text-left transition-colors hover:text-[var(--cg-ink)] ${
            sortBy === "name" ? "cg-text" : ""
          }`}
        >
          <span>名称</span>
          {renderSortIcon("name")}
        </button>
        <div className="hidden w-28 shrink-0 xl:block">格式类型</div>
        <button
          type="button"
          onClick={() => onSortColumn?.("size")}
          className={`flex w-24 shrink-0 items-center justify-end gap-1 transition-colors hover:text-[var(--cg-ink)] ${
            sortBy === "size" ? "cg-text" : ""
          }`}
        >
          <span>大小</span>
          {renderSortIcon("size")}
        </button>
        <button
          type="button"
          onClick={() => onSortColumn?.("modified")}
          className={`flex w-38 shrink-0 items-center justify-end gap-1 transition-colors hover:text-[var(--cg-ink)] ${
            sortBy === "modified" ? "cg-text" : ""
          }`}
        >
          <span>修改时间</span>
          {renderSortIcon("modified")}
        </button>
        <div className="w-[78px] shrink-0 text-right">操作</div>
      </div>
    );

    if (!useVirtualList) {
      return (
        <div
          ref={wrapperRef}
          className="liquid-surface overflow-hidden rounded-[22px]"
        >
          {listHeader}
          {items.map((entry, index) => (
            <FileListRow
              key={entry.full_path}
              entry={entry}
              inBasket={basketPathSet.has(entry.full_path)}
              posterOverride={videoPosterMap?.[entry.full_path]}
              selectionMode={selectionMode}
              isSelected={selectedPathSet?.has(entry.full_path) ?? false}
              isMountRoot={isTopDriveMountEntry(entry)}
              showTopDivider={index > 0}
              onOpenOrPreview={onOpenOrPreview}
              onToggleBasket={onToggleBasket}
              onToggleSelect={onToggleSelect}
              onOpenContextMenu={onOpenContextMenu}
              onPrefetchDir={onPrefetchDir}
              onPrefetchVideo={onPrefetchVideo}
              onCloudDragStateChange={onCloudDragStateChange}
            />
          ))}
        </div>
      );
    }

    const visibleSlice = items.slice(listRange.start, listRange.end);
    return (
      <div
        ref={wrapperRef}
        className="liquid-surface overflow-hidden rounded-[22px]"
      >
        {listHeader}
        <div style={{ height: listRange.totalHeight, position: "relative" }}>
          <div
            style={{
              transform: `translate3d(0, ${listRange.offsetY}px, 0)`,
              willChange: "transform",
            }}
          >
            {visibleSlice.map((entry, localIdx) => {
              const globalIdx = listRange.start + localIdx;
              return (
                <FileListRow
                  key={entry.full_path}
                  entry={entry}
                  inBasket={basketPathSet.has(entry.full_path)}
                  posterOverride={videoPosterMap?.[entry.full_path]}
                  selectionMode={selectionMode}
                  isSelected={selectedPathSet?.has(entry.full_path) ?? false}
                  isMountRoot={isTopDriveMountEntry(entry)}
                  showTopDivider={globalIdx > 0}
                  fixedHeight={LIST_ROW_HEIGHT}
                  onOpenOrPreview={onOpenOrPreview}
                  onToggleBasket={onToggleBasket}
                  onToggleSelect={onToggleSelect}
                  onOpenContextMenu={onOpenContextMenu}
                  onPrefetchDir={onPrefetchDir}
                  onPrefetchVideo={onPrefetchVideo}
                  onCloudDragStateChange={onCloudDragStateChange}
                />
              );
            })}
          </div>
        </div>
      </div>
    );
  }

  // ==================== 画廊网格模式 ====================
  if (!useVirtualGrid) {
    return (
      <div
        ref={wrapperRef}
        className="grid grid-cols-2 gap-3.5 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6"
      >
        {items.map((entry) => (
          <FileGridCard
            key={entry.full_path}
            entry={entry}
            inBasket={basketPathSet.has(entry.full_path)}
            posterOverride={videoPosterMap?.[entry.full_path]}
            selectionMode={selectionMode}
            isSelected={selectedPathSet?.has(entry.full_path) ?? false}
            isMountRoot={isTopDriveMountEntry(entry)}
            onOpenOrPreview={onOpenOrPreview}
            onToggleBasket={onToggleBasket}
            onToggleSelect={onToggleSelect}
            onOpenContextMenu={onOpenContextMenu}
            onPrefetchDir={onPrefetchDir}
            onPrefetchVideo={onPrefetchVideo}
            onCloudDragStateChange={onCloudDragStateChange}
          />
        ))}
      </div>
    );
  }

  const visibleGridItems = items.slice(
    gridRange.startRow * gridCols,
    gridRange.endRow * gridCols
  );

  return (
    <div
      ref={wrapperRef}
      style={{ height: gridRange.totalHeight, position: "relative" }}
    >
      <div
        style={{
          transform: `translate3d(0, ${gridRange.offsetY}px, 0)`,
          willChange: "transform",
          display: "grid",
          gridTemplateColumns: `repeat(${gridCols}, minmax(0, 1fr))`,
          gap: `${GRID_GAP}px`,
        }}
      >
        {visibleGridItems.map((entry) => (
          <FileGridCard
            key={entry.full_path}
            entry={entry}
            inBasket={basketPathSet.has(entry.full_path)}
            posterOverride={videoPosterMap?.[entry.full_path]}
            selectionMode={selectionMode}
            isSelected={selectedPathSet?.has(entry.full_path) ?? false}
            isMountRoot={isTopDriveMountEntry(entry)}
            onOpenOrPreview={onOpenOrPreview}
            onToggleBasket={onToggleBasket}
            onToggleSelect={onToggleSelect}
            onOpenContextMenu={onOpenContextMenu}
            onPrefetchDir={onPrefetchDir}
            onPrefetchVideo={onPrefetchVideo}
            onCloudDragStateChange={onCloudDragStateChange}
          />
        ))}
      </div>
    </div>
  );
});
