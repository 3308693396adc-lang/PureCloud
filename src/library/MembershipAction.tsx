import { useMemo, useState } from "react";
import { BookOpen, Clapperboard, FolderPlus, MinusCircle } from "lucide-react";
import type { FsEntry } from "../types/cloud";
import { collectFolderMedia, isDriveRootPath } from "./files";
import { importKind, shelfFor } from "./model";
import { addFiles, changeMembership, removeMembers, useLibrary } from "./store";

export function MembershipAction({
  entry,
  onDone,
  onToast,
}: {
  entry: FsEntry;
  onDone: () => void;
  onToast?: (msg: string) => void;
}) {
  const [warning, setWarning] = useState("");
  const [busy, setBusy] = useState(false);
  const lib = useLibrary();

  const folderMembers = useMemo(() => {
    if (!entry.is_dir) return [];
    const prefix = entry.full_path.replace(/\/+$/, "") + "/";
    return [...lib.values()].filter(
      (i) =>
        i.member.value &&
        shelfFor(i.kind) === "View" &&
        i.ref.full_path.startsWith(prefix),
    );
  }, [entry.is_dir, entry.full_path, lib]);

  if (entry.is_dir) {
    if (isDriveRootPath(entry.full_path)) return null;
    const handleImportFolder = async () => {
      if (busy) return;
      setBusy(true);
      setWarning("");
      try {
        const res = await collectFolderMedia(entry.full_path, "View");
        if (res.entries.length === 0) {
          setWarning("该文件夹内暂无视频或漫画");
          onToast?.(`「${entry.name}」内暂未找到视频或漫画`);
          return;
        }
        const existingSet = new Set(folderMembers.map((i) => i.ref.full_path));
        const toAdd = res.entries.filter((f) => !existingSet.has(f.full_path));
        if (toAdd.length === 0) {
          onToast?.(`「${entry.name}」共 ${res.entries.length} 项均已在 View 中`);
          onDone();
          return;
        }
        const skipped = await addFiles(toAdd);
        const addedCount = toAdd.length - skipped;
        onToast?.(
          addedCount > 0
            ? `已将「${entry.name}」共 ${addedCount} 项导入 View${res.truncated ? "（已达单次 500 项上限）" : ""}`
            : `「${entry.name}」中没有可识别的新视频或漫画`,
        );
        onDone();
      } catch (err) {
        const msg = err instanceof Error ? err.message : "扫描文件夹失败";
        setWarning(msg);
        onToast?.(msg);
      } finally {
        setBusy(false);
      }
    };

    return (
      <>
        <button
          type="button"
          disabled={busy}
          className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-[13px] font-medium hover:bg-[var(--cg-hover-fill)] disabled:opacity-60"
          onClick={() => void handleImportFolder()}
        >
          <FolderPlus className="cg-accent-text" size={16} />
          <span>
            {busy
              ? "正在扫描文件夹…"
              : warning
                ? warning
                : folderMembers.length > 0
                  ? `更新文件夹到 View（已有 ${folderMembers.length} 项）`
                  : "整个文件夹加入 View"}
          </span>
        </button>
        {folderMembers.length > 0 && !busy && (
          <button
            type="button"
            className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-[13px] font-medium hover:bg-[var(--cg-hover-fill)]"
            onClick={() => {
              const count = removeMembers(folderMembers);
              onToast?.(`已将「${entry.name}」共 ${count} 项移出 View`);
              onDone();
            }}
          >
            <MinusCircle className="cg-text-muted" size={16} />
            <span>整文件夹移出 View</span>
          </button>
        )}
      </>
    );
  }

  const item = lib.get(entry.full_path);
  const kind = importKind(entry.name, entry.category);
  if (!kind) return null;
  const shelf = shelfFor(kind);
  const saved = item?.member.value;
  const Icon = saved ? MinusCircle : shelf === "View" ? Clapperboard : BookOpen;
  return (
    <button
      type="button"
      className="cg-tap cg-text flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-[13px] font-medium hover:bg-[var(--cg-hover-fill)]"
      onClick={async () => {
        if (saved) changeMembership(entry);
        else if (await addFiles([entry])) {
          setWarning("无法识别为视频");
          return;
        }
        onDone();
      }}
    >
      <Icon className="cg-accent-text" size={16} />
      {warning || (saved ? "移出 " : "加入 ") + shelf}
    </button>
  );
}

export function ShelfNav({
  active,
  select,
  collapsed = false,
}: {
  active: string;
  select: (key: string) => void;
  collapsed?: boolean;
}) {
  return (
    <nav aria-label="书影音" className="space-y-1">
      <div className="cg-text-subtle mb-1.5 px-2 text-[11px] font-semibold tracking-wider">
        书影音
      </div>
      {(["View", "Read"] as const).map((shelf) => {
        const Icon = shelf === "View" ? Clapperboard : BookOpen;
        const key = ":" + shelf;
        return (
          <button
            key={key}
            type="button"
            tabIndex={collapsed ? -1 : 0}
            aria-current={active === key ? "page" : undefined}
            onClick={() => select(key)}
            className={
              "cg-tap relative flex w-full items-center gap-2.5 rounded-2xl px-3 py-2.5 text-[13px] " +
              (active === key
                ? "cg-nav-active font-semibold"
                : "cg-text-strong font-medium hover:bg-[var(--cg-hover-fill)]")
            }
          >
            <Icon size={17} className="cg-accent-text" />
            {shelf}
          </button>
        );
      })}
    </nav>
  );
}
