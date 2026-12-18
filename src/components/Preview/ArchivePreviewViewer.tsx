import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Archive,
  CheckSquare,
  ChevronRight,
  Eye,
  File,
  FileArchive,
  FileWarning,
  Folder,
  FolderOutput,
  Lock,
  RefreshCw,
  Search,
  Square,
  X,
} from "lucide-react";
import {
  formatBytes,
  type ArchiveEntryDto,
  type ArchiveEntryPreviewResult,
  type ArchiveExtractSubmitResult,
  type ArchiveInspectResult,
  type ConflictPolicy,
  type FsEntry,
  type MountedDriveSummary,
} from "../../types/cloud";
import { splitParentAndName } from "../../utils/cloudBinary";
import { DirectoryReadLoader } from "../Loaders/LdrsIndicators";
import { CgSelect, CgSwitch, QuickDriveTargetPills } from "../ui/Primitives";

interface ArchivePreviewViewerProps {
  entry: FsEntry;
  drives?: MountedDriveSummary[];
  currentPath?: string;
  onOpenTransferBasket?: () => void;
  onClose?: () => void;
  onToast: (msg: string) => void;
}

export default function ArchivePreviewViewer({
  entry,
  drives,
  currentPath,
  onOpenTransferBasket,
  onClose,
  onToast,
}: ArchivePreviewViewerProps) {
  const { parentDir: archiveParentDir } = useMemo(
    () => splitParentAndName(entry.full_path),
    [entry.full_path]
  );

  const [inspectData, setInspectData] = useState<ArchiveInspectResult | null>(null);
  const [loading, setLoading] = useState(true);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [innerDir, setInnerDir] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(new Set());
  const [password, setPassword] = useState("");
  const [showPasswordBox, setShowPasswordBox] = useState(false);

  // 解压目标配置
  const [targetDir, setTargetDir] = useState<string>(
    archiveParentDir && archiveParentDir !== "/"
      ? archiveParentDir
      : currentPath && currentPath !== "/"
      ? currentPath
      : "/aliyun"
  );
  const [createSubfolder, setCreateSubfolder] = useState(true);
  const [conflictPolicy, setConflictPolicy] = useState<ConflictPolicy>("rename");
  const [submittingExtract, setSubmittingExtract] = useState(false);

  // 单条目在线速览
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewResult, setPreviewResult] = useState<ArchiveEntryPreviewResult | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);

  const loadArchive = useCallback(
    async (pwdOverride?: string) => {
      setLoading(true);
      setErrorMsg(null);
      setPreviewResult(null);
      setPreviewError(null);
      try {
        const res = await invoke<ArchiveInspectResult>("archive_inspect_entries", {
          fullPath: entry.full_path,
          password: (pwdOverride ?? password).trim() || null,
        });
        setInspectData(res);
        setInnerDir("");
        setSelectedPaths(new Set());
        if (res.has_encrypted_entries) {
          setShowPasswordBox(true);
        }
      } catch (err) {
        const msg = String(err);
        setErrorMsg(msg);
        if (msg.includes("密码") || msg.toLowerCase().includes("password")) {
          setShowPasswordBox(true);
        }
      } finally {
        setLoading(false);
      }
    },
    [entry.full_path, password]
  );

  useEffect(() => {
    const initialTarget =
      archiveParentDir && archiveParentDir !== "/"
        ? archiveParentDir
        : currentPath && currentPath !== "/"
        ? currentPath
        : "/aliyun";
    setTargetDir(initialTarget);
    void loadArchive("");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entry.full_path]);

  const visibleEntries = useMemo(() => {
    if (!inspectData) return [];
    const q = searchQuery.trim().toLowerCase();
    if (q) {
      return inspectData.entries.filter(
        (item) =>
          item.name.toLowerCase().includes(q) ||
          item.path.toLowerCase().includes(q)
      );
    }
    return inspectData.entries.filter((item) => item.parent_dir === innerDir);
  }, [inspectData, innerDir, searchQuery]);

  const crumbs = useMemo(() => {
    if (!innerDir) return [];
    const segs = innerDir.split("/").filter(Boolean);
    return segs.map((label, idx) => ({
      label,
      path: segs.slice(0, idx + 1).join("/"),
    }));
  }, [innerDir]);

  const toggleSelect = (p: string) => {
    setSelectedPaths((prev) => {
      const next = new Set(prev);
      if (next.has(p)) next.delete(p);
      else next.add(p);
      return next;
    });
  };

  const toggleSelectAllVisible = () => {
    if (visibleEntries.length === 0) return;
    const allSelected = visibleEntries.every((e) => selectedPaths.has(e.path));
    setSelectedPaths((prev) => {
      const next = new Set(prev);
      for (const e of visibleEntries) {
        if (allSelected) next.delete(e.path);
        else next.add(e.path);
      }
      return next;
    });
  };

  const handlePreviewEntry = async (item: ArchiveEntryDto) => {
    if (item.is_dir) {
      setInnerDir(item.path);
      setSearchQuery("");
      return;
    }
    setPreviewLoading(true);
    setPreviewError(null);
    setPreviewResult(null);
    try {
      const res = await invoke<ArchiveEntryPreviewResult>("archive_preview_entry", {
        archivePath: entry.full_path,
        entryPath: item.path,
        password: password.trim() || null,
        maxMb: 12,
      });
      setPreviewResult(res);
    } catch (err) {
      const msg = String(err);
      setPreviewError(msg);
      if (msg.includes("密码") || msg.toLowerCase().includes("password")) {
        setShowPasswordBox(true);
      }
      onToast(msg);
    } finally {
      setPreviewLoading(false);
    }
  };

  const handleExtractToCloud = async (extractSelectedOnly: boolean) => {
    const cleanTarget = targetDir.trim();
    if (!cleanTarget || cleanTarget === "/") {
      onToast("请先选择有效的目标网盘目录");
      return;
    }
    const chosen = extractSelectedOnly ? Array.from(selectedPaths) : null;
    if (extractSelectedOnly && (!chosen || chosen.length === 0)) {
      onToast("请先勾选要解压的文件或文件夹");
      return;
    }

    setSubmittingExtract(true);
    try {
      const res = await invoke<ArchiveExtractSubmitResult>("archive_extract_to_cloud", {
        archivePath: entry.full_path,
        entryPaths: chosen,
        targetDir: cleanTarget,
        createSubfolder,
        conflictPolicy,
        password: password.trim() || null,
      });
      onToast(res.message);
      onOpenTransferBasket?.();
      onClose?.();
    } catch (err) {
      onToast(`提交解压任务失败：${String(err)}`);
    } finally {
      setSubmittingExtract(false);
    }
  };

  const allVisibleSelected =
    visibleEntries.length > 0 && visibleEntries.every((e) => selectedPaths.has(e.path));

  return (
    <div className="liquid-glass-elevated flex h-full w-full flex-col overflow-hidden rounded-[26px]">
      {/* 顶部概览与搜索栏 */}
      <div className="cg-divider cg-panel-header flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          <span className="cg-ink-badge inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold">
            <FileArchive className="h-3.5 w-3.5" />
            <span>{inspectData?.format || "ARCHIVE"}</span>
          </span>
          {inspectData && (
            <>
              <span className="cg-text-muted text-[11px]">
                {inspectData.total_files} 个文件 · {inspectData.total_dirs} 个目录 · 解压约{" "}
                {formatBytes(inspectData.total_uncompressed_size)}
              </span>
              {inspectData.remote_range_browsed && (
                <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-emerald-700 dark:text-emerald-300">
                  远程免下载秒解析
                </span>
              )}
              {inspectData.has_encrypted_entries && (
                <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-semibold text-amber-700 dark:text-amber-300">
                  <Lock className="h-3 w-3" />
                  <span>含加密文件</span>
                </span>
              )}
            </>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <div className="cg-well flex items-center gap-1.5 rounded-xl px-2.5 py-1">
            <Search className="cg-text-muted h-3.5 w-3.5" />
            <input
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="搜索包内文件..."
              className="cg-text w-28 bg-transparent text-xs outline-none sm:w-40"
            />
            {searchQuery && (
              <button
                type="button"
                onClick={() => setSearchQuery("")}
                className="cg-text-muted hover:cg-text"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
          <button
            type="button"
            onClick={() => setShowPasswordBox((v) => !v)}
            className={`cg-tap flex h-7 items-center gap-1 rounded-xl px-2 text-[11px] font-medium ${
              showPasswordBox || password ? "cg-ink-badge" : "cg-btn-secondary"
            }`}
            title="输入加密压缩包密码"
          >
            <Lock className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">密码</span>
          </button>
          <button
            type="button"
            onClick={() => void loadArchive()}
            className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-xl"
            title="重新解析"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* 可选密码输入栏 */}
      {showPasswordBox && (
        <div className="cg-divider flex shrink-0 flex-wrap items-center gap-2 border-b bg-amber-50/50 px-4 py-2 text-xs dark:bg-amber-950/25">
          <Lock className="h-3.5 w-3.5 text-amber-600" />
          <input
            type="password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void loadArchive(password);
            }}
            placeholder="输入压缩包解压密码（预览与解压回存共用）..."
            className="cg-well cg-text min-w-[180px] flex-1 rounded-xl px-2.5 py-1 text-xs outline-none"
          />
          <button
            type="button"
            onClick={() => void loadArchive(password)}
            className="cg-btn-primary rounded-xl px-3 py-1 text-[11px] font-semibold"
          >
            应用密码
          </button>
        </div>
      )}

      {/* 主体目录树 + 右侧单文件速览 */}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden md:flex-row">
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
          {/* 面包屑与多选条 */}
          {inspectData && (
            <div className="cg-divider flex shrink-0 items-center justify-between gap-2 border-b px-4 py-2 text-[11px]">
              <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => {
                    setInnerDir("");
                    setSearchQuery("");
                  }}
                  className={`cg-tap rounded-lg px-2 py-0.5 font-semibold ${
                    innerDir === "" ? "cg-slot-thumb cg-text" : "cg-text-muted hover:cg-text"
                  }`}
                >
                  根目录
                </button>
                {crumbs.map((c) => (
                  <div key={c.path} className="flex items-center gap-1">
                    <ChevronRight className="cg-text-subtle h-3 w-3 shrink-0" />
                    <button
                      type="button"
                      onClick={() => {
                        setInnerDir(c.path);
                        setSearchQuery("");
                      }}
                      className={`cg-tap rounded-lg px-2 py-0.5 font-medium ${
                        innerDir === c.path
                          ? "cg-slot-thumb cg-text font-semibold"
                          : "cg-text-muted hover:cg-text"
                      }`}
                    >
                      {c.label}
                    </button>
                  </div>
                ))}
              </div>
              <button
                type="button"
                onClick={toggleSelectAllVisible}
                className="cg-tap cg-text-muted hover:cg-text inline-flex shrink-0 items-center gap-1 font-medium"
              >
                {allVisibleSelected ? (
                  <CheckSquare className="h-3.5 w-3.5 text-[var(--cg-accent)]" />
                ) : (
                  <Square className="h-3.5 w-3.5" />
                )}
                <span>全选当前 ({selectedPaths.size})</span>
              </button>
            </div>
          )}

          {/* 条目列表 */}
          <div className="cg-surface-subtle flex-1 overflow-y-auto p-2.5 sm:p-3">
            {loading ? (
              <div className="cg-text-muted flex h-full flex-col items-center justify-center gap-3 py-12 text-xs">
                <DirectoryReadLoader variant="waveform" size={24} className="cg-text" />
                <span>正在在线解析压缩包目录结构...</span>
              </div>
            ) : errorMsg ? (
              <div className="cg-card mx-auto mt-8 max-w-md rounded-3xl p-6 text-center">
                <div className="cg-icon-lens mx-auto flex h-12 w-12 items-center justify-center rounded-2xl">
                  <FileWarning className="cg-text h-5 w-5" />
                </div>
                <div className="cg-text mt-3 text-sm font-bold">无法解析该压缩包</div>
                <p className="cg-well cg-text-muted mt-2 rounded-xl p-3 text-left text-xs leading-relaxed break-all">
                  {errorMsg}
                </p>
                <button
                  type="button"
                  onClick={() => void loadArchive()}
                  className="cg-btn-primary mt-4 inline-flex items-center gap-1.5 rounded-full px-4 py-2 text-xs font-semibold"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  <span>重试解析</span>
                </button>
              </div>
            ) : visibleEntries.length === 0 ? (
              <div className="cg-text-muted flex h-full flex-col items-center justify-center py-12 text-xs">
                <Archive className="mb-2 h-8 w-8 opacity-40" />
                <span>{searchQuery ? "没有匹配的压缩包条目" : "当前目录为空"}</span>
              </div>
            ) : (
              <div className="space-y-1">
                {visibleEntries.map((item) => {
                  const checked = selectedPaths.has(item.path);
                  return (
                    <div
                      key={item.path}
                      className={`cg-card flex items-center gap-2.5 rounded-2xl px-3 py-2 text-xs transition-colors ${
                        checked ? "ring-1 ring-[var(--cg-accent)]" : ""
                      }`}
                    >
                      <button
                        type="button"
                        onClick={() => toggleSelect(item.path)}
                        className="cg-tap shrink-0 p-0.5"
                        title="勾选解压此项"
                      >
                        {checked ? (
                          <CheckSquare className="h-4 w-4 text-[var(--cg-accent)]" />
                        ) : (
                          <Square className="cg-text-muted h-4 w-4" />
                        )}
                      </button>

                      <button
                        type="button"
                        onClick={() => void handlePreviewEntry(item)}
                        className="flex min-w-0 flex-1 items-center gap-2.5 text-left"
                      >
                        {item.is_dir ? (
                          <Folder className="h-4 w-4 shrink-0 text-amber-500" />
                        ) : (
                          <File className="cg-text-muted h-4 w-4 shrink-0" />
                        )}
                        <div className="min-w-0 flex-1">
                          <div className="cg-text flex items-center gap-1.5 truncate font-medium">
                            <span className="truncate">{item.name}</span>
                            {item.encrypted && (
                              <Lock className="h-3 w-3 shrink-0 text-amber-600" />
                            )}
                          </div>
                          <div className="cg-num cg-text-subtle truncate font-mono text-[10.5px]">
                            {item.is_dir
                              ? "文件夹"
                              : `${formatBytes(item.size)}${
                                  item.compressed_size > 0
                                    ? ` · 压缩后 ${formatBytes(item.compressed_size)}`
                                    : ""
                                }`}
                            {searchQuery && item.parent_dir ? ` · /${item.parent_dir}` : ""}
                          </div>
                        </div>
                      </button>

                      {!item.is_dir && (
                        <button
                          type="button"
                          onClick={() => void handlePreviewEntry(item)}
                          className="cg-btn-ghost flex h-7 w-7 shrink-0 items-center justify-center rounded-lg"
                          title="速览该文件"
                        >
                          <Eye className="h-3.5 w-3.5" />
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>

        {/* 右侧/下侧单文件速览区 */}
        {(previewLoading || previewResult || previewError) && (
          <div className="cg-divider cg-panel-sidebar flex max-h-[42%] flex-col border-t md:max-h-none md:w-[340px] md:border-t-0 md:border-l">
            <div className="cg-divider flex shrink-0 items-center justify-between gap-2 border-b px-3 py-2 text-xs">
              <span className="cg-text truncate font-semibold">
                {previewResult?.file_name || "文件速览"}
              </span>
              <button
                type="button"
                onClick={() => {
                  setPreviewResult(null);
                  setPreviewError(null);
                }}
                className="cg-btn-ghost flex h-6 w-6 items-center justify-center rounded-lg"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
            <div className="flex-1 overflow-auto p-3 text-xs">
              {previewLoading ? (
                <div className="cg-text-muted flex h-full items-center justify-center gap-2 py-8">
                  <DirectoryReadLoader variant="waveform" size={18} className="cg-text" />
                  <span>正在提取单文件...</span>
                </div>
              ) : previewError ? (
                <p className="text-rose-600 dark:text-rose-400">{previewError}</p>
              ) : previewResult?.kind === "image" && previewResult.data_uri ? (
                <div className="flex flex-col items-center gap-2">
                  <img
                    src={previewResult.data_uri}
                    alt={previewResult.file_name}
                    className="max-h-64 rounded-xl object-contain shadow-sm"
                  />
                  <span className="cg-text-subtle font-mono text-[10.5px]">
                    {formatBytes(previewResult.size)}
                  </span>
                </div>
              ) : previewResult?.kind === "text" && previewResult.text_content !== null ? (
                <div>
                  {previewResult.truncated && (
                    <div className="mb-2 rounded-lg bg-amber-500/15 px-2 py-1 text-[10.5px] text-amber-700 dark:text-amber-300">
                      文件较大，仅展示前段内容，完整查看请解压保存到网盘
                    </div>
                  )}
                  <pre className="cg-text font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-words">
                    {previewResult.text_content}
                  </pre>
                </div>
              ) : (
                <div className="cg-text-muted py-6 text-center">
                  <p className="font-medium">{previewResult?.file_name}</p>
                  <p className="mt-1 text-[11px]">
                    体积 {formatBytes(previewResult?.size || 0)} · 该格式请解压到网盘后在线打开
                  </p>
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      {/* 底部：解压并保存到网盘控制面板 */}
      {inspectData && (
        <div className="cg-divider cg-panel-header shrink-0 space-y-2.5 border-t px-4 py-3 text-xs">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="cg-text font-semibold">解压保存到网盘</span>
            <QuickDriveTargetPills
              drives={drives}
              targetDir={targetDir}
              disabled={submittingExtract}
              onSelectRoot={(mountPath) => setTargetDir(mountPath)}
            />
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <input
              type="text"
              value={targetDir}
              onChange={(e) => setTargetDir(e.target.value)}
              disabled={submittingExtract}
              placeholder="目标网盘路径，例如 /aliyun/资料"
              className="cg-well cg-text min-w-[180px] flex-1 rounded-xl px-3 py-1.5 font-mono text-xs outline-none"
            />
            <CgSelect
              value={conflictPolicy}
              disabled={submittingExtract}
              onChange={(e) => setConflictPolicy(e.target.value as ConflictPolicy)}
              wrapperClassName="w-28"
            >
              <option value="rename">同名重命名</option>
              <option value="overwrite">覆盖同名</option>
              <option value="skip">跳过同名</option>
            </CgSelect>
            <label className="flex cursor-pointer items-center gap-1.5 text-[11px]">
              <CgSwitch
                checked={createSubfolder}
                onChange={setCreateSubfolder}
                disabled={submittingExtract}
                label="创建同名子目录"
              />
              <span className="cg-text-muted">建同名文件夹</span>
            </label>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="cg-text-subtle truncate font-mono text-[10.5px]">
              最终路径：
              {createSubfolder
                ? `${targetDir.replace(/\/+$/, "")}/${inspectData.default_subfolder_name}`
                : targetDir}
            </span>
            <div className="flex items-center gap-2">
              {selectedPaths.size > 0 && (
                <button
                  type="button"
                  disabled={submittingExtract}
                  onClick={() => void handleExtractToCloud(true)}
                  className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-3.5 py-1.5 text-xs font-semibold disabled:opacity-50"
                >
                  <FolderOutput className="h-3.5 w-3.5" />
                  <span>解压已选 ({selectedPaths.size})</span>
                </button>
              )}
              <button
                type="button"
                disabled={submittingExtract}
                onClick={() => void handleExtractToCloud(false)}
                className="cg-btn-primary inline-flex items-center gap-1.5 rounded-full px-4 py-1.5 text-xs font-semibold disabled:opacity-50"
              >
                <FolderOutput className="h-3.5 w-3.5" />
                <span>{submittingExtract ? "提交中..." : "全部解压到网盘"}</span>
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
