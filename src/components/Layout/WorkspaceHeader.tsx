import { memo, useEffect, useRef, type FormEvent, type RefObject } from "react";
import { AnimatePresence, motion } from "framer-motion";
import {
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  CheckSquare,
  ChevronRight,
  FolderPlus,
  FolderUp,
  LayoutGrid,
  Link2,
  List as ListIcon,
  PanelLeft,
  PanelLeftOpen,
  RefreshCw,
  Search,
  Settings2,
  ShoppingBasket,
  Upload,
  X,
} from "lucide-react";
import {
  SPRING_POPOVER,
  type CoreDriveBrand,
  type DriveTabFilter,
  type MountedDriveSummary,
} from "../../types/cloud";
import type {
  EngineStatusSnapshot,
  FileSortBy,
  FileSortOrder,
} from "../../types/engine";
import { triggerHaptic } from "../../utils/haptics";
import {
  DirectoryReadLoader,
  StreamFlowLoader,
} from "../Loaders/LdrsIndicators";
import type { DriveNavTabItem } from "./DesktopSidebar";
import {
  DesktopWindowControls,
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
} from "./DesktopWindowControls";

interface CrumbItem {
  label: string;
  path: string;
}

interface WorkspaceHeaderProps {
  currentPath: string;
  currentHeaderTitle: string;
  isDriveRootOrHome: boolean;
  breadcrumbs: CrumbItem[];
  visibleDriveTabs: DriveNavTabItem[];
  activeTab: DriveTabFilter;
  activeTabIndex: number;
  drives: MountedDriveSummary[];
  engineStatus: EngineStatusSnapshot | null;
  displayedCount: number;
  selectableCount: number;
  showWelcomeOnboarding: boolean;
  unmountedBrand: CoreDriveBrand | null;
  hasConfiguredGdrive: boolean;
  gdriveOk: boolean;
  probingVpn: boolean;
  isAndroidApp: boolean;
  uploading: boolean;
  loadingDir: boolean;
  revalidating: boolean;
  searching: boolean;
  searchQuery: string;
  hasDeepSearch: boolean;
  desktopSearchOpen: boolean;
  mobileSearchOpen: boolean;
  isVirtualLocalRoot?: boolean;
  desktopSearchInputRef: RefObject<HTMLInputElement | null>;
  mobileSearchInputRef: RefObject<HTMLInputElement | null>;
  viewMode: "list" | "grid";
  selectionMode: boolean;
  sortBy: FileSortBy;
  sortOrder: FileSortOrder;
  onNavigateUp: () => void;
  onNavigateTo: (path: string, forceRefresh?: boolean) => void;
  onPrefetchDir: (path: string) => void;
  onSelectDriveTab: (tab: DriveTabFilter) => void;
  onSearchQueryChange: (val: string) => void;
  onClearSearch: () => void;
  onRunDeepSearch: (e?: FormEvent) => void;
  onOpenDesktopSearch: () => void;
  onCloseDesktopSearch: () => void;
  onToggleMobileSearch: () => void;
  onCloseMobileSearch: () => void;
  onOpenIngest: () => void;
  onOpenSync: () => void;
  onOpenMountWizard: (brand?: DriveTabFilter) => void;
  onOpenSettings: () => void;
  onOpenRightDrawer: () => void;
  desktopSidebarCollapsed?: boolean;
  onToggleDesktopSidebar?: () => void;
  onRefreshProbe: () => void;
  onUploadFiles: () => void;
  onUploadFolders: () => void;
  onOpenMkdir: () => void;
  onCycleSortField: () => void;
  onToggleSortOrder: () => void;
  onToggleSelectionMode: () => void;
  onAddVisibleToBasket: () => void;
  onToggleViewMode: (next?: "list" | "grid") => void;
}

const SORT_FIELD_LABELS: Record<FileSortBy, string> = {
  name: "名称",
  modified: "时间",
  size: "大小",
};

export const WorkspaceHeader = memo(function WorkspaceHeader({
  currentPath,
  currentHeaderTitle,
  isDriveRootOrHome,
  breadcrumbs,
  displayedCount,
  selectableCount,
  unmountedBrand,
  isAndroidApp,
  uploading,
  loadingDir,
  revalidating,
  searching,
  searchQuery,
  hasDeepSearch,
  desktopSearchOpen,
  mobileSearchOpen,
  isVirtualLocalRoot = false,
  desktopSearchInputRef,
  mobileSearchInputRef,
  viewMode,
  selectionMode,
  sortBy,
  sortOrder,
  onNavigateUp,
  onNavigateTo,
  onPrefetchDir,
  onSearchQueryChange,
  onClearSearch,
  onRunDeepSearch,
  onOpenDesktopSearch,
  onCloseDesktopSearch,
  onToggleMobileSearch,
  onCloseMobileSearch,
  onOpenIngest,
  onOpenSettings,
  onOpenRightDrawer,
  desktopSidebarCollapsed = false,
  onToggleDesktopSidebar,
  onUploadFiles,
  onUploadFolders,
  onOpenMkdir,
  onCycleSortField,
  onToggleSortOrder,
  onToggleSelectionMode,
  onAddVisibleToBasket,
  onToggleViewMode,
}: WorkspaceHeaderProps) {
  const canBrowseDrive = currentPath !== "/" && !unmountedBrand;
  const canMutateHere = canBrowseDrive && !isVirtualLocalRoot;
  const showMobileSubToolbar = currentPath !== "/" || hasDeepSearch;
  const isDesktopSearchExpanded =
    desktopSearchOpen || Boolean(searchQuery) || hasDeepSearch;

  const desktopCrumbNavRef = useRef<HTMLElement | null>(null);
  const mobileCrumbNavRef = useRef<HTMLDivElement | null>(null);

  // 进入深层目录时自动滚到面包屑最右侧，确保当前所在文件夹路径清晰可见
  useEffect(() => {
    const raf = window.requestAnimationFrame(() => {
      if (desktopCrumbNavRef.current) {
        desktopCrumbNavRef.current.scrollLeft =
          desktopCrumbNavRef.current.scrollWidth;
      }
      if (mobileCrumbNavRef.current) {
        mobileCrumbNavRef.current.scrollLeft =
          mobileCrumbNavRef.current.scrollWidth;
      }
    });
    return () => window.cancelAnimationFrame(raf);
  }, [currentPath, breadcrumbs.length]);

  return (
    <header className="relative z-20 shrink-0 border-b border-transparent bg-transparent lg:border-[var(--cg-border)] lg:bg-white/45">
      {/* ==================== 桌面端：悬浮主舞台一体化 Command Bar (>= lg) ==================== */}
      <div
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        className="hidden h-[62px] items-center justify-between gap-3 px-5 lg:flex xl:px-6"
      >
        {/* 左：展开左侧栏按钮（收起时出现）+ 微晶返回钮 + 宽裕面包屑路径导航 */}
        <div className="flex min-w-0 flex-1 items-center gap-2">
          {desktopSidebarCollapsed && onToggleDesktopSidebar && (
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onToggleDesktopSidebar();
              }}
              title="展开左侧导航栏 (Ctrl+B)"
              aria-label="展开左侧导航栏"
              className="cg-btn-secondary flex h-8.5 w-8.5 shrink-0 items-center justify-center rounded-xl"
            >
              <PanelLeftOpen className="h-4 w-4" />
            </button>
          )}
          {!isDriveRootOrHome && (
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onNavigateUp();
              }}
              onPointerEnter={() => {
                const idx = currentPath.lastIndexOf("/");
                onPrefetchDir(idx <= 0 ? "/" : currentPath.slice(0, idx));
              }}
              title="返回上一级 (Backspace)"
              className="cg-btn-secondary flex h-8.5 w-8.5 shrink-0 items-center justify-center rounded-xl"
            >
              <ArrowLeft className="h-4 w-4" />
            </button>
          )}

          {breadcrumbs.length > 0 && currentPath !== "/" ? (
            <nav
              ref={desktopCrumbNavRef}
              aria-label="当前路径"
              className="no-scrollbar flex min-w-0 flex-1 items-center gap-1 overflow-x-auto text-[13.5px] whitespace-nowrap"
            >
              {breadcrumbs.map((crumb, idx) => {
                const isLast = idx === breadcrumbs.length - 1;
                return (
                  <div key={crumb.path} className="flex shrink-0 items-center gap-1">
                    {idx > 0 && (
                      <span className="cg-text-subtle px-0.5 font-mono text-xs select-none">
                        /
                      </span>
                    )}
                    <button
                      type="button"
                      onPointerEnter={() => onPrefetchDir(crumb.path)}
                      onClick={() => onNavigateTo(crumb.path)}
                      title={crumb.label}
                      className={`cg-tap rounded-xl px-2.5 py-1 transition-colors ${
                        isLast
                          ? "cg-ink-tint cg-text text-[14px] font-semibold"
                          : "cg-text-muted hover:bg-slate-900/[0.045] hover:text-[var(--cg-ink)]"
                      }`}
                    >
                      {crumb.label}
                    </button>
                  </div>
                );
              })}
              {displayedCount > 0 && (
                <span className="cg-num cg-text-muted ml-1 shrink-0 rounded-full bg-slate-900/[0.045] px-2 py-0.5 text-[11px] font-semibold">
                  {displayedCount} 项
                </span>
              )}
            </nav>
          ) : (
            <div className="flex items-center gap-3">
              <h1 className="cg-text text-[17px] font-bold tracking-tight">
                首页
              </h1>
            </div>
          )}
        </div>

        {/* 右：折叠式搜索图标/展开输入框 + 精简操作组 + 无边框窗口控制 */}
        <div className="flex shrink-0 items-center gap-1.5">
          {isDesktopSearchExpanded ? (
            <motion.form
              initial={{ opacity: 0, x: 8 }}
              animate={{ opacity: 1, x: 0 }}
              transition={SPRING_POPOVER}
              onSubmit={onRunDeepSearch}
              className="cg-gpu-layer relative origin-right"
            >
              <Search className="cg-text-subtle pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2" />
              <input
                ref={desktopSearchInputRef}
                value={searchQuery}
                onChange={(e) => onSearchQueryChange(e.target.value)}
                onBlur={() => {
                  window.setTimeout(() => {
                    if (
                      document.activeElement !== desktopSearchInputRef.current &&
                      !searchQuery.trim() &&
                      !hasDeepSearch
                    ) {
                      onCloseDesktopSearch();
                    }
                  }, 140);
                }}
                placeholder="搜索当前目录，回车搜全部..."
                className="cg-well h-9 w-52 rounded-xl pr-8 pl-9 text-xs xl:w-64"
              />
              <button
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  onClearSearch();
                  onCloseDesktopSearch();
                }}
                className="cg-text-muted hover:cg-text absolute top-1/2 right-2 -translate-y-1/2 rounded-md p-0.5"
                title="清空搜索 (Esc)"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </motion.form>
          ) : (
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onOpenDesktopSearch();
              }}
              title="搜索 (Ctrl+K)"
              aria-label="搜索"
              className="cg-btn-ghost flex h-9 w-9 items-center justify-center rounded-xl"
            >
              <Search className="h-4 w-4" />
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              onOpenIngest();
            }}
            title="链接转存"
            aria-label="链接转存"
            className="cg-btn-ghost flex h-9 w-9 items-center justify-center rounded-xl"
          >
            <Link2 className="h-4 w-4" />
          </button>

          {canMutateHere && (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={uploading}
                onClick={onUploadFiles}
                title="上传文件"
                className="cg-btn-primary inline-flex h-9 items-center gap-1.5 rounded-xl px-3.5 text-xs font-semibold disabled:opacity-45"
              >
                {uploading ? (
                  <StreamFlowLoader variant="dotStream" size={18} color="#FFFFFF" />
                ) : (
                  <Upload className="h-3.5 w-3.5" />
                )}
                <span>上传</span>
              </button>

              {!isAndroidApp && (
                <button
                  type="button"
                  disabled={uploading}
                  onClick={onUploadFolders}
                  title="上传文件夹"
                  className="cg-btn-secondary inline-flex h-9 items-center gap-1.5 rounded-xl px-2.5 text-xs font-medium disabled:opacity-45"
                >
                  <FolderUp className="h-3.5 w-3.5" />
                  <span className="hidden 2xl:inline">文件夹</span>
                </button>
              )}

              <button
                type="button"
                onClick={onOpenMkdir}
                title="新建"
                className="cg-btn-secondary inline-flex h-9 items-center gap-1.5 rounded-xl px-2.5 text-xs font-medium"
              >
                <FolderPlus className="h-3.5 w-3.5" />
                <span className="hidden xl:inline">新建</span>
              </button>
            </div>
          )}

          <div className="flex items-center gap-1.5">
            {canBrowseDrive && displayedCount > 0 && (
              <div className="liquid-pill-track flex h-9 items-center rounded-xl p-0.5 text-xs">
                <button
                  type="button"
                  onClick={onCycleSortField}
                  title="切换排序方式"
                  className="cg-tap cg-text flex h-7.5 items-center rounded-[9px] bg-white px-2.5 text-[11.5px] font-semibold shadow-2xs"
                >
                  {SORT_FIELD_LABELS[sortBy]}
                </button>
                <button
                  type="button"
                  onClick={onToggleSortOrder}
                  title={sortOrder === "asc" ? "升序" : "降序"}
                  className="cg-tap cg-text-muted hover:cg-text flex h-7.5 w-7 items-center justify-center rounded-[9px]"
                >
                  {sortOrder === "asc" ? (
                    <ArrowUp className="h-3.5 w-3.5" />
                  ) : (
                    <ArrowDown className="h-3.5 w-3.5" />
                  )}
                </button>
              </div>
            )}

            {canMutateHere && selectableCount > 0 && (
              <button
                type="button"
                onClick={onToggleSelectionMode}
                title={selectionMode ? "退出多选" : "多选"}
                className={`inline-flex h-9 items-center gap-1.5 rounded-xl px-2.5 text-xs font-semibold ${
                  selectionMode ? "cg-btn-primary" : "cg-btn-secondary"
                }`}
              >
                <CheckSquare className="h-3.5 w-3.5" />
                <span className="hidden xl:inline">
                  {selectionMode ? "完成" : "多选"}
                </span>
              </button>
            )}

            {canMutateHere && !selectionMode && displayedCount > 0 && (
              <button
                type="button"
                onClick={onAddVisibleToBasket}
                title="全部加入中转栏"
                className="cg-btn-ghost hidden h-9 w-9 items-center justify-center rounded-xl 2xl:flex"
              >
                <ShoppingBasket className="h-4 w-4" />
              </button>
            )}

            {canBrowseDrive && (
              <button
                type="button"
                onClick={() => onNavigateTo(currentPath, true)}
                title="刷新"
                className="cg-btn-ghost flex h-9 w-9 items-center justify-center rounded-xl"
              >
                {loadingDir || revalidating || searching ? (
                  <DirectoryReadLoader
                    variant="ring"
                    size={16}
                    stroke={2}
                    speed={2}
                    color="currentColor"
                  />
                ) : (
                  <RefreshCw className="h-3.5 w-3.5" />
                )}
              </button>
            )}

            {canBrowseDrive && (
              <div className="liquid-pill-track flex h-9 items-center rounded-xl p-0.5">
                <button
                  type="button"
                  onClick={() => onToggleViewMode("list")}
                  title="列表视图"
                  className={`cg-tap flex h-7.5 w-7.5 items-center justify-center rounded-[9px] ${
                    viewMode === "list"
                      ? "bg-white cg-text shadow-2xs"
                      : "cg-text-muted hover:text-[var(--cg-ink)]"
                  }`}
                >
                  <ListIcon className="h-3.5 w-3.5" />
                </button>
                <button
                  type="button"
                  onClick={() => onToggleViewMode("grid")}
                  title="网格视图"
                  className={`cg-tap flex h-7.5 w-7.5 items-center justify-center rounded-[9px] ${
                    viewMode === "grid"
                      ? "bg-white cg-text shadow-2xs"
                      : "cg-text-muted hover:text-[var(--cg-ink)]"
                  }`}
                >
                  <LayoutGrid className="h-3.5 w-3.5" />
                </button>
              </div>
            )}

            <DesktopWindowControls />
          </div>
        </div>
      </div>

      {/* ==================== 移动端 / 窄窗口：极简纯净顶栏 (< lg) ==================== */}
      <div
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        className="px-3.5 pt-2.5 pb-2 sm:px-5 lg:hidden"
      >
        {/* 第 1 行：左侧菜单按钮 + 按需返回/目录标题 + 右侧极简操作 */}
        <div className="flex h-10 items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onOpenRightDrawer();
              }}
              title="打开菜单"
              aria-label="打开菜单"
              className="liquid-glass cg-tap cg-text flex h-9 w-9 shrink-0 items-center justify-center rounded-full"
            >
              <PanelLeft className="h-[18px] w-[18px]" />
            </button>

            {!isDriveRootOrHome && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  onNavigateUp();
                }}
                onPointerEnter={() => {
                  const idx = currentPath.lastIndexOf("/");
                  onPrefetchDir(idx <= 0 ? "/" : currentPath.slice(0, idx));
                }}
                className="cg-btn-secondary flex h-8.5 w-8.5 shrink-0 items-center justify-center rounded-xl"
                title="返回上一级"
              >
                <ArrowLeft className="h-4 w-4" />
              </button>
            )}

            {currentPath !== "/" && currentHeaderTitle && (
              <h1 className="cg-text ml-1 truncate text-[16.5px] font-bold tracking-tight leading-tight">
                {currentHeaderTitle}
              </h1>
            )}

            {currentPath !== "/" && revalidating && (
              <DirectoryReadLoader
                variant="ring"
                size={13}
                stroke={2}
                speed={2}
                color="var(--cg-ink)"
              />
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onOpenIngest();
              }}
              title="链接转存"
              aria-label="链接转存"
              className="cg-btn-ghost flex h-9 w-9 items-center justify-center rounded-xl"
            >
              <Link2 className="h-4.5 w-4.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onToggleMobileSearch();
              }}
              title="搜索"
              aria-label="搜索"
              className={`flex h-9 w-9 items-center justify-center rounded-xl ${
                mobileSearchOpen || searchQuery
                  ? "cg-ink-tint-strong cg-text"
                  : "cg-btn-ghost"
              }`}
            >
              <Search className="h-4.5 w-4.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                triggerHaptic("light");
                onOpenSettings();
              }}
              title="设置"
              aria-label="设置"
              className="cg-btn-ghost flex h-9 w-9 items-center justify-center rounded-xl"
            >
              <Settings2 className="h-4.5 w-4.5" />
            </button>
            <DesktopWindowControls compact />
          </div>
        </div>

        {/* 按需展开的移动端搜索栏 */}
        <AnimatePresence initial={false}>
          {mobileSearchOpen && (
            <motion.form
              initial={{ opacity: 0, y: -8 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -6 }}
              transition={SPRING_POPOVER}
              onSubmit={onRunDeepSearch}
              className="cg-gpu-layer mt-2 origin-top"
            >
              <div className="flex items-center gap-2">
                <div className="relative flex-1">
                  <Search className="cg-text-subtle pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2" />
                  <input
                    ref={mobileSearchInputRef}
                    value={searchQuery}
                    onChange={(e) => onSearchQueryChange(e.target.value)}
                    placeholder="搜索当前目录，回车搜全部..."
                    className="cg-well h-9.5 w-full rounded-xl pr-8 pl-9 text-xs"
                  />
                  {searchQuery && (
                    <button
                      type="button"
                      onClick={onClearSearch}
                      className="cg-text-muted absolute top-1/2 right-2.5 -translate-y-1/2"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  )}
                </div>
                <button
                  type="button"
                  onClick={onCloseMobileSearch}
                  className="cg-tap cg-text-muted shrink-0 px-1.5 text-xs font-semibold"
                >
                  取消
                </button>
              </div>
            </motion.form>
          )}
        </AnimatePresence>

        {/* 第 2 行（仅在进入网盘或深度搜索时显示）：宽裕面包屑 + 极简 3 件套，不再拥堵 */}
        {showMobileSubToolbar && (
          <div className="mt-2 flex min-h-8 items-center justify-between gap-2.5">
            <div
              ref={mobileCrumbNavRef}
              className="no-scrollbar flex min-w-0 flex-1 items-center gap-1 overflow-x-auto text-xs whitespace-nowrap"
            >
              {breadcrumbs.map((crumb, idx) => {
                const isLast = idx === breadcrumbs.length - 1;
                return (
                  <div key={crumb.path} className="flex items-center gap-0.5">
                    {idx > 0 && (
                      <ChevronRight className="cg-text-subtle h-3 w-3 shrink-0" />
                    )}
                    <button
                      type="button"
                      onTouchStart={() => onPrefetchDir(crumb.path)}
                      onClick={() => {
                        triggerHaptic("light");
                        onNavigateTo(crumb.path);
                      }}
                      className={`cg-tap rounded-lg px-2 py-0.5 ${
                        isLast
                          ? "cg-ink-tint cg-text font-semibold"
                          : "cg-text-muted"
                      }`}
                    >
                      {crumb.label}
                    </button>
                  </div>
                );
              })}
            </div>

            {canMutateHere && (
              <div className="flex shrink-0 items-center gap-1.5">
                {displayedCount > 0 && (
                  <div className="liquid-pill-track flex h-7.5 items-center rounded-xl p-0.5 text-[11px]">
                    <button
                      type="button"
                      onClick={() => {
                        triggerHaptic("light");
                        onCycleSortField();
                      }}
                      className="cg-tap cg-text flex h-6.5 items-center rounded-lg bg-white px-2 font-semibold shadow-2xs"
                    >
                      {SORT_FIELD_LABELS[sortBy]}
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        triggerHaptic("light");
                        onToggleSortOrder();
                      }}
                      className="cg-tap cg-text-strong flex h-6.5 w-5.5 items-center justify-center rounded-lg"
                    >
                      {sortOrder === "asc" ? (
                        <ArrowUp className="h-3 w-3" />
                      ) : (
                        <ArrowDown className="h-3 w-3" />
                      )}
                    </button>
                  </div>
                )}

                {selectableCount > 0 && (
                  <button
                    type="button"
                    onClick={() => {
                      triggerHaptic("light");
                      onToggleSelectionMode();
                    }}
                    title={selectionMode ? "退出多选" : "多选模式"}
                    className={`flex h-7.5 w-7.5 items-center justify-center rounded-xl ${
                      selectionMode ? "cg-btn-primary" : "cg-btn-secondary"
                    }`}
                  >
                    <CheckSquare className="h-3.5 w-3.5" />
                  </button>
                )}

                <button
                  type="button"
                  onClick={() => {
                    triggerHaptic("light");
                    onToggleViewMode();
                  }}
                  title={viewMode === "list" ? "切换网格视图" : "切换列表视图"}
                  className="cg-btn-secondary flex h-7.5 w-7.5 items-center justify-center rounded-xl"
                >
                  {viewMode === "list" ? (
                    <LayoutGrid className="h-3.5 w-3.5" />
                  ) : (
                    <ListIcon className="h-3.5 w-3.5" />
                  )}
                </button>
              </div>
            )}
          </div>
        )}
      </div>
    </header>
  );
});
