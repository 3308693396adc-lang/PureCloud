import { useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import {
  ArrowLeft,
  Smartphone,
  Monitor,
  Check,
  ChevronRight,
  CircleCheck,
  Cloud,
  Download,
  Folder,
  FolderPlus,
  Image,
  Layers,
  LayoutGrid,
  List,
  Play,
  RotateCcw,
  House,
  MoreHorizontal,
  Plus,
  Trash2,
  X,
} from "lucide-react";
import { resolveDriveMenuLabel } from "../utils/multiMount";
import type { MountedDriveSummary, FsEntry } from "../types/cloud";
import { DriveBrandIcon } from "../components/ui/FileTypeIcon";
import { SPRING_SELECT_ELASTIC } from "../components/ui/Primitives";
import { useRecentActivity } from "../utils/recentActivity";
import { useCustomCover } from "./covers";
import { entryFor, folderTrail, shelfFor, type Item, type Shelf } from "./model";
import {
  addFiles,
  changeMembership,
  removeMembers,
  useLibrary,
  useLibraryError,
} from "./store";
import {
  collectFolderMedia,
  copy,
  folder,
  folderDisplayName,
  groupViewItems,
  isDriveRootPath,
  type ViewSeriesGroup,
} from "./files";
import { localBlob } from "./store";
import { kindOf, type Kind } from "./model";
import { isSubtitle } from "./read/text";
import { resolveTitleCoverMeta } from "./titleCover";

type Open = (entry: FsEntry) => void;
type Props = {
  drives: MountedDriveSummary[];
  shelf: Shelf;
  query: string;
  open: Open;
  toast: (message: string) => void;
};
const labels = { video: "视频", comic: "漫画", novel: "小说", pdf: "PDF" };
const pill = "cg-tap rounded-full px-3 py-1.5 text-xs font-medium ";
const buttons =
  "cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-3 py-2 text-xs font-medium";

function TitleInitialCover({
  name,
  kind,
  row,
}: {
  name: string;
  kind: Kind | "series";
  row: boolean;
}) {
  const meta = useMemo(
    () => resolveTitleCoverMeta(name, kind, row),
    [name, kind, row],
  );
  return (
    <div
      data-testid="title-initial-cover"
      data-cover-title={meta.title}
      data-cover-badge={meta.badge}
      style={{
        background: `linear-gradient(145deg, ${meta.palette.bgFrom} 0%, ${meta.palette.bgTo} 100%)`,
        color: meta.palette.textColor,
      }}
      className={`relative flex h-full w-full flex-col justify-center overflow-hidden text-left select-none ${
        row ? "px-2.5 py-1.5" : "px-4 py-5"
      }`}
    >
      {/* 精装书脊微光线 */}
      <span
        aria-hidden="true"
        style={{ backgroundColor: meta.palette.spine }}
        className="pointer-events-none absolute inset-y-0 left-2.5 w-[1.5px]"
      />
      <div
        style={{
          fontSize: `${meta.fontSizePx}px`,
          lineHeight: row ? 1.25 : 1.34,
        }}
        className={`relative z-10 pl-2 font-semibold tracking-tight break-words ${
          row ? "line-clamp-2" : "line-clamp-3"
        }`}
      >
        {meta.title}
      </div>
      {!row && (
        <span
          style={{
            backgroundColor: meta.palette.badgeBg,
            color: meta.palette.subColor,
          }}
          className="absolute right-2.5 bottom-2 z-10 rounded-md px-1.5 py-0.5 text-[9.5px] font-semibold tracking-wider uppercase"
        >
          {meta.badge}
        </span>
      )}
    </div>
  );
}

function Picker({ shelf, close, drives }: Pick<Props,"shelf"|"drives"> & { close: () => void }) {
  function mountLabel(path:string, fallback:string) {
    if (path==="/computer") return "电脑";
    if (path==="/local") return "本机目录";
    const drive=drives.find(d=>d.mount_path===path);
    return drive ? resolveDriveMenuLabel(drive,drives) : fallback;
  }
  const local = useRef<HTMLInputElement>(null);
  async function importLocal(files: File[]) {
    setAdding(true);
    let count = 0;
    try {
      for (const file of files) {
        const kind = kindOf(file.name);
        if (!kind || shelfFor(kind)!=="Read" || file.size > (kind==="pdf"?150:64)*1048576) continue;
        const key = "/local/.read-imports/"+crypto.randomUUID()+"/"+file.name;
        await localBlob("books",key,file);
        await addFiles([{name:file.name,full_path:key,category:"document",size:file.size,
          modified:String(file.lastModified),drive_kind:"local",is_dir:false,created:"",sign:"",thumb:"",stream_url:""}]);
        count++;
      }
      setMessage(count===files.length ? "已加入 "+count+" 本" : "已加入 "+count+" 本，其余格式不支持或过大（PDF 150 MB，其他 64 MB）");
    } catch { setMessage("无法导入，请检查本机空间和文件权限"); }
    finally { setAdding(false); }
  }
  const [path, setPath] = useState("/");
  const [files, setFiles] = useState<FsEntry[]>([]);
  const [message, setMessage] = useState("");
  const [pickerReloadTick, setPickerReloadTick] = useState(0);
  const lib = useLibrary();
  useEffect(() => {
    let live = true;
    setFiles([]);
    setMessage("");
    folder(path, shelf)
      .then((rows) => {
        if (!live) return;
        setFiles(rows);
        if (!rows.length) setMessage("没有可加入的文件");
      })
      .catch(() => {
        if (live) setMessage("无法读取，请检查网盘连接");
      });
    return () => {
      live = false;
    };
  }, [path, shelf, pickerReloadTick]);
  useEffect(() => {
    const onRecover = () => {
      if (document.visibilityState === "hidden") return;
      if (message === "无法读取，请检查网盘连接") {
        setPickerReloadTick((t) => t + 1);
      }
    };
    window.addEventListener("online", onRecover);
    document.addEventListener("visibilitychange", onRecover);
    return () => {
      window.removeEventListener("online", onRecover);
      document.removeEventListener("visibilitychange", onRecover);
    };
  }, [message]);
  const [adding, setAdding] = useState(false);
  async function add(entries: FsEntry[]) {
    setAdding(true);
    try {
      const skipped = await addFiles(entries);
      setMessage(skipped ? "部分文件无法识别，已跳过" : "");
    } finally {
      setAdding(false);
    }
  }
  async function addFolderTree(targetPath: string, title: string) {
    setAdding(true);
    setMessage(`正在扫描「${title}」…`);
    try {
      const res = await collectFolderMedia(targetPath, shelf);
      if (!res.entries.length) {
        setMessage(`「${title}」内暂未找到可加入 ${shelf} 的文件`);
        return;
      }
      const pending = res.entries.filter((f) => !lib.get(f.full_path)?.member.value);
      if (!pending.length) {
        setMessage(`「${title}」共 ${res.entries.length} 项均已在 ${shelf} 中`);
        return;
      }
      const skipped = await addFiles(pending);
      const addedCount = pending.length - skipped;
      setMessage(
        addedCount > 0
          ? `已将「${title}」共 ${addedCount} 项加入 ${shelf}${res.truncated ? "（已达单次 500 项上限）" : ""}`
          : `「${title}」中没有可识别的新文件`,
      );
    } catch (err) {
      setMessage(err instanceof Error ? err.message : "扫描文件夹失败，请检查网盘连接");
    } finally {
      setAdding(false);
    }
  }
  const all = files.filter(
    (f) => !f.is_dir && !lib.get(f.full_path)?.member.value,
  );
  const canImportCurrentFolder = !isDriveRootPath(path) && (all.length > 0 || files.some((f) => f.is_dir));
  return (
    <div className="mx-auto max-w-3xl">
      <div className="mb-2 flex items-center gap-2">
        <button
          className={buttons}
          disabled={adding}
          aria-label="返回"
          onClick={() =>
            path === "/"
              ? close()
              : setPath(path.slice(0, path.lastIndexOf("/")) || "/")
          }
        >
          <ArrowLeft size={16} />
        </button>
        <nav aria-label="导入路径" className="flex min-w-0 flex-1 items-center gap-1 text-sm">
          {path === "/" ? <span>选择位置</span> : <>
            <button aria-label="全部网盘" className="cg-tap shrink-0 p-1.5" disabled={adding} onClick={() => setPath("/")}>
              <House size={16} />
            </button>
            <div key={path} className="flex min-w-0 items-center overflow-x-auto">
              {folderTrail(path).map(part => (
                <button key={part.path} type="button" aria-current={part.path === path ? "location" : undefined}
                  disabled={adding || part.path === path}
                  className="cg-tap flex shrink-0 items-center gap-1 whitespace-nowrap py-2 pr-1.5 font-medium enabled:cg-accent-text"
                  onClick={() => setPath(part.path)}>
                  <ChevronRight size={13} className="cg-text-muted" />{mountLabel(part.path,part.name)}
                </button>
              ))}
            </div>
          </>}
        </nav>
        {canImportCurrentFolder ? (
          <button
            className={buttons}
            disabled={adding}
            onClick={() => void addFolderTree(path, folderDisplayName(path))}
          >
            <FolderPlus size={14} />
            整夹加入
          </button>
        ) : all.length > 1 ? (
          <button
            className={buttons}
            disabled={adding}
            onClick={() => add(all)}
          >
            全部加入
          </button>
        ) : null}
        <button
          className="cg-btn-primary rounded-full px-4 py-2 text-xs"
          disabled={adding}
          onClick={close}
        >
          完成
        </button>
      </div>
      {shelf==="Read" && <>
        <input type="file" hidden multiple ref={local} onChange={e=>{
          const files=Array.from(e.currentTarget.files??[]);
          e.currentTarget.value="";
          if(files.length) void importLocal(files);
        }}/>

      </>}
      <div className="cg-card divide-y divide-current/5 overflow-hidden rounded-3xl px-4">
        {shelf==="Read" && path==="/" && <button type="button" className="cg-tap flex w-full items-center gap-3 py-3 text-left text-sm" disabled={adding} onClick={()=>local.current?.click()}>
          <Smartphone size={17}/><span className="flex-1 font-medium">本地文件</span>
          <span className="cg-text-muted text-xs">系统文件管理器</span><ChevronRight size={16} className="cg-accent-text"/>
        </button>}
        {files.map((f) => {
          const saved = lib.get(f.full_path)?.member.value;
          const Icon = f.is_dir ? ChevronRight : saved ? Check : Plus;
          const canQuickImportDir = f.is_dir && !isDriveRootPath(f.full_path);
          return (
            <div key={f.full_path} className="flex items-center gap-2">
              <button
                type="button"
                className="cg-tap flex min-w-0 flex-1 items-center gap-3 py-3 text-left text-sm"
                disabled={adding}
                onClick={() =>
                  f.is_dir
                    ? setPath(f.full_path)
                    : saved
                      ? changeMembership(f)
                      : add([f])
                }
              >
                {path==="/" && f.full_path==="/computer" ? <Monitor size={17}/> :
                  f.is_dir && (path!=="/" || f.full_path==="/local") ? (
                  <Folder size={17} />
                ) : (
                  <DriveBrandIcon kind={f.drive_kind} size={16} />
                )}
                <span className="flex-1 truncate">{path==="/" ? mountLabel(f.full_path,f.name) : f.name}</span>
                <Icon size={16} className="cg-accent-text shrink-0" />
              </button>
              {canQuickImportDir && (
                <button
                  type="button"
                  disabled={adding}
                  aria-label={`导入整个文件夹 ${f.name}`}
                  className="cg-btn-secondary inline-flex shrink-0 items-center gap-1 rounded-full px-2.5 py-1.5 text-[11px] font-medium disabled:opacity-50"
                  onClick={() => void addFolderTree(f.full_path, f.name)}
                >
                  <FolderPlus size={13} />
                  <span>整夹加入</span>
                </button>
              )}
            </div>
          );
        })}
        {message && (
          <p className="cg-text-muted p-5 text-center text-sm">{message}</p>
        )}
      </div>
    </div>
  );
}

function Card({
  item,
  open,
  cover: automatic,
  row,
  toast,
}: {
  item: Item;
  open: Open;
  cover?: string;
  row: boolean;
  toast: Props["toast"];
}) {
  const picker = useRef<HTMLInputElement>(null);
  const custom = useCustomCover(item.ref);
  const cover = custom.url || automatic;
  const [coverBroken, setCoverBroken] = useState(false);
  const [coverRetryTick, setCoverRetryTick] = useState(0);
  useEffect(() => {
    setCoverBroken(false);
  }, [cover]);
  useEffect(() => {
    if (!coverBroken || !cover) return;
    const onRecover = () => {
      if (document.visibilityState === "hidden") return;
      setCoverBroken(false);
      setCoverRetryTick((n) => n + 1);
    };
    window.addEventListener("online", onRecover);
    document.addEventListener("visibilitychange", onRecover);
    return () => {
      window.removeEventListener("online", onRecover);
      document.removeEventListener("visibilitychange", onRecover);
    };
  }, [coverBroken, cover]);
  async function changeCover(file: File | null) {
    setMore(false);
    setSaving(true);
    try {
      await custom.save(file);
      toast(file ? "已设置本机封面" : "已恢复默认封面");
    } catch (err) {
      toast(err instanceof Error && err.message.startsWith("请选择") ? err.message : "无法保存封面，请检查图片和可用空间");
    } finally {
      setSaving(false);
    }
  }
  const [more, setMore] = useState(false);
  const [offline, setOffline] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const entry = useMemo(
    () => ({ ...entryFor(item), libraryOpen: true }),
    [item],
  );
  useEffect(() => {
    let live = true;
    copy(entry, "status")
      .then((id) => {
        if (live) setOffline(id);
      })
      .catch(() => {
        if (live) setOffline(null);
      });
    return () => {
      live = false;
    };
  }, [entry]);
  const pos = item.position;
  const video = item.kind === "video";
  const label =
    pos.value > 0
      ? video
        ? Math.floor(pos.value / 60) +
          ":" +
          String(Math.floor(pos.value % 60)).padStart(2, "0")
        : item.kind === "novel"
          ? Math.min(
              100,
              Math.round(((pos.value - 1) / Math.max(1, pos.total)) * 100),
            ) + "%"
          : "第 " + pos.value + " 页"
      : (isSubtitle(item.ref.name) ? "字幕" : labels[item.kind]);
  const manage = async () => {
    setSaving(true);
    setMore(false);
    try {
      const id = await copy(entry, offline ? "remove" : "save");
      setOffline(id);
      toast(id ? "已离线保存" : "已清除离线副本");
    } catch {
      toast("离线操作失败，请检查连接和可用空间");
    } finally {
      setSaving(false);
    }
  };
  return (
    <article
      className={`cg-card relative min-w-0 rounded-[20px] p-2 ${more ? "z-20" : ""}`}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setMore(false);
      }}
    >
      <button
        className={`cg-tap w-full text-left ${row ? "flex items-center gap-3 pr-10" : ""}`}
        onClick={() => open({ ...entry, offlinePath: offline ?? undefined })}
      >
        <div
          data-testid="library-cover-box"
          className={`cg-icon-tray relative flex aspect-[16/10] items-center justify-center overflow-hidden rounded-2xl ${row ? "w-20 shrink-0 sm:w-32" : ""}`}
        >
          <TitleInitialCover name={entry.name} kind={item.kind} row={row} />
          {cover && !coverBroken && (
            <img
              alt=""
              loading="lazy"
              key={`${cover}#${coverRetryTick}`}
              src={cover}
              className="absolute inset-0 z-10 h-full w-full object-cover"
              onError={() => setCoverBroken(true)}
            />
          )}
          {offline && (
            <CircleCheck
              className="absolute top-2 right-2 z-20 rounded-full bg-white text-emerald-600"
              size={18}
            />
          )}
          {pos.total > 0 && (
            <span className="absolute inset-x-0 bottom-0 z-20 h-0.5 bg-current/10">
              <span
                className="block h-full bg-[var(--cg-accent)]"
                style={{
                  width: Math.min(100, Math.max(0, (pos.value - (item.kind==="novel" ? 1 : 0)) / pos.total) * 100) + "%",
                }}
              />
            </span>
          )}
        </div>
        <div className="min-w-0 flex-1">
        <div
          className={row ? "line-clamp-2 break-words text-sm font-medium" : "truncate px-1 pt-2 text-[13px] font-medium"}
          title={entry.name}
        >
          {entry.name}
        </div>
        <div
          data-testid="library-card-meta"
          className="cg-text-muted flex items-center gap-1.5 px-1 py-1 text-[11px]"
        >
          <span
            data-testid="library-drive-badge"
            className="inline-flex shrink-0 items-center"
          >
            <DriveBrandIcon kind={entry.drive_kind} size={13} />
          </span>
          <span className="min-w-0 truncate">
            {row && label !== (isSubtitle(item.ref.name) ? "字幕" : labels[item.kind]) && (isSubtitle(item.ref.name) ? "字幕" : labels[item.kind]) + " · "}{saving ? "正在保存" : label}
          </span>
        </div>
        </div>
      </button>
      <input type="file" hidden ref={picker} accept="image/png,image/jpeg,image/webp,image/avif"
        onChange={e => {
          const file = e.currentTarget.files?.[0];
          e.currentTarget.value = "";
          if (file) void changeCover(file);
        }}
      />
      <button
        aria-label={"管理 " + entry.name}
        aria-expanded={more}
        className={`cg-tap absolute right-2 rounded-full p-2 ${row ? "top-1/2 -translate-y-1/2" : "bottom-1"}`}
        onClick={() => setMore(!more)}
      >
        <MoreHorizontal size={16} />
      </button>
      <AnimatePresence>
        {more && (
          <motion.div
            key="library-card-more-menu"
            data-testid="library-card-more-menu"
            data-cg-select-spring="true"
            initial={{ opacity: 0, scale: 0.92, y: -6 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.94, y: -4 }}
            transition={SPRING_SELECT_ELASTIC}
            style={{ transformOrigin: "top right" }}
            className="cg-card cg-gpu-layer absolute right-2 top-8 z-30 grid min-w-32 rounded-2xl bg-[var(--cg-surface-card-solid)] p-1.5 text-xs shadow-lg ring-1 ring-[var(--cg-border)]"
          >
            <button className="cg-tap flex items-center gap-2 rounded-xl p-2.5 hover:bg-[var(--cg-hover-fill)]" disabled={saving}
              onClick={() => { setMore(false); picker.current?.click(); }}>
              <Image size={15} />{custom.url ? "更换封面" : "自定义封面"}
            </button>
            {custom.url && <button className="cg-tap flex items-center gap-2 rounded-xl p-2.5 hover:bg-[var(--cg-hover-fill)]" disabled={saving} onClick={() => changeCover(null)}>
              <RotateCcw size={15} />恢复默认封面
            </button>}
            {offline && (
              <button
                className="cg-tap flex items-center gap-2 rounded-xl p-2.5 hover:bg-[var(--cg-hover-fill)]"
                onClick={() => {
                  setMore(false);
                  open(entry);
                }}
              >
                <Cloud size={15} />
                在线打开
              </button>
            )}
            {(offline || entry.drive_kind !== "local") && (
              <button
                disabled={saving}
                className="cg-tap flex items-center gap-2 rounded-xl p-2.5 hover:bg-[var(--cg-hover-fill)]"
                onClick={manage}
              >
                <Download size={15} />
                {offline ? "清除离线副本" : "离线保存"}
              </button>
            )}
            <button
              className="cg-tap rounded-xl p-2.5 text-left hover:bg-[var(--cg-hover-fill)]"
              onClick={() => changeMembership(entry)}
            >
              移出 {shelfFor(item.kind)}
            </button>
          </motion.div>
        )}
      </AnimatePresence>
    </article>
  );
}

function formatWatchTime(sec: number): string {
  return (
    Math.floor(sec / 60) + ":" + String(Math.floor(sec % 60)).padStart(2, "0")
  );
}

function SeriesCard({
  group,
  open,
  covers,
  row,
  toast,
}: {
  group: ViewSeriesGroup;
  open: Open;
  covers: Map<string, string | undefined>;
  row: boolean;
  toast: Props["toast"];
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const activeEntry = useMemo(
    () => ({ ...entryFor(group.active), libraryOpen: true }),
    [group.active],
  );
  const custom = useCustomCover(group.active.ref);
  const automaticCover =
    covers.get(group.active.ref.full_path) ||
    group.episodes.map((ep) => covers.get(ep.ref.full_path)).find(Boolean);
  const cover = custom.url || automaticCover;
  const [coverBroken, setCoverBroken] = useState(false);
  const [coverRetryTick, setCoverRetryTick] = useState(0);
  useEffect(() => {
    setCoverBroken(false);
  }, [cover]);
  useEffect(() => {
    if (!coverBroken || !cover) return;
    const onRecover = () => {
      if (document.visibilityState === "hidden") return;
      setCoverBroken(false);
      setCoverRetryTick((n) => n + 1);
    };
    window.addEventListener("online", onRecover);
    document.addEventListener("visibilitychange", onRecover);
    return () => {
      window.removeEventListener("online", onRecover);
      document.removeEventListener("visibilitychange", onRecover);
    };
  }, [coverBroken, cover]);
  const activeIndex = Math.max(
    0,
    group.episodes.findIndex((e) => e.ref.full_path === group.active.ref.full_path),
  );
  const pos = group.active.position;
  const subtitle =
    pos.value > 0
      ? row
        ? `共 ${group.episodes.length} 集 · 续播 第 ${activeIndex + 1} 集 · ${formatWatchTime(pos.value)}`
        : `续播 第 ${activeIndex + 1} 集 · ${formatWatchTime(pos.value)}`
      : `剧集 · 共 ${group.episodes.length} 集`;

  return (
    <article className="cg-card relative min-w-0 rounded-[20px] p-2">
      <button
        type="button"
        className={`cg-tap w-full text-left ${row ? "flex items-center gap-3 pr-16" : ""}`}
        onClick={() => open(activeEntry)}
      >
        <div
          data-testid="library-cover-box"
          className={`cg-icon-tray relative flex aspect-[16/10] items-center justify-center overflow-hidden rounded-2xl ${
            row ? "w-20 shrink-0 sm:w-32" : ""
          }`}
        >
          <TitleInitialCover name={group.title} kind="series" row={row} />
          {cover && !coverBroken && (
            <img
              alt=""
              loading="lazy"
              key={`${cover}#${coverRetryTick}`}
              src={cover}
              className="absolute inset-0 z-10 h-full w-full object-cover"
              onError={() => setCoverBroken(true)}
            />
          )}
          {!row && (
            <span className="cg-pill-white cg-text absolute top-2 right-2 z-20 inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold">
              <Layers size={11} />
              {group.episodes.length} 集
            </span>
          )}
          {pos.total > 0 && (
            <span className="absolute inset-x-0 bottom-0 z-20 h-0.5 bg-current/10">
              <span
                className="block h-full bg-[var(--cg-accent)]"
                style={{
                  width:
                    Math.min(100, Math.max(0, (pos.value / pos.total) * 100)) +
                    "%",
                }}
              />
            </span>
          )}
        </div>
        <div className="min-w-0 flex-1">
          <div
            className={
              row
                ? "line-clamp-2 break-words text-sm font-medium"
                : "truncate px-1 pt-2 text-[13px] font-medium"
            }
            title={group.title}
          >
            {group.title}
          </div>
          <div
            data-testid="library-card-meta"
            className="cg-text-muted flex items-center gap-1.5 px-1 py-1 text-[11px]"
          >
            <span
              data-testid="library-drive-badge"
              className="inline-flex shrink-0 items-center"
            >
              <DriveBrandIcon kind={activeEntry.drive_kind} size={13} />
            </span>
            <span className="min-w-0 truncate">{subtitle}</span>
          </div>
        </div>
      </button>

      <button
        type="button"
        aria-label={`选集 ${group.title}`}
        className={`cg-tap cg-pill-white cg-accent-text absolute right-2 inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium ${
          row ? "top-1/2 -translate-y-1/2" : "bottom-2"
        }`}
        onClick={() => dialogRef.current?.showModal()}
      >
        <span>选集</span>
      </button>

      <dialog
        ref={dialogRef}
        aria-label={`${group.title} 选集`}
        className="pc-choice cg-text"
        onClick={(e) => {
          if (e.target === e.currentTarget) dialogRef.current?.close();
        }}
        onKeyDown={(e) => e.stopPropagation()}
      >
        <div className="flex max-h-[75dvh] flex-col p-3.5">
          <div className="mb-2.5 flex items-center justify-between gap-2 pl-1">
            <div className="min-w-0">
              <h3 className="truncate text-sm font-semibold">{group.title}</h3>
              <p className="cg-text-muted text-[11px]">
                共 {group.episodes.length} 集
                {group.watchedCount > 0 ? ` · 已看 ${group.watchedCount} 集` : ""}
              </p>
            </div>
            <button
              type="button"
              aria-label="关闭"
              className="cg-pill-white cg-tap shrink-0 rounded-full p-2"
              onClick={() => dialogRef.current?.close()}
            >
              <X size={16} />
            </button>
          </div>
          <div className="min-h-0 flex-1 space-y-1 overflow-y-auto overscroll-contain">
            {group.episodes.map((ep, idx) => {
              const isCurrent = ep.ref.full_path === group.active.ref.full_path;
              const watched = ep.position.value > 0;
              return (
                <button
                  key={ep.ref.full_path}
                  type="button"
                  className={
                    "cg-tap flex w-full items-center gap-2.5 rounded-2xl px-3 py-2.5 text-left text-xs " +
                    (isCurrent
                      ? "cg-nav-active cg-accent-text font-semibold"
                      : "hover:bg-current/5")
                  }
                  onClick={() => {
                    dialogRef.current?.close();
                    open({ ...entryFor(ep), libraryOpen: true });
                  }}
                >
                  <span className="cg-well cg-num grid h-6 w-6 shrink-0 place-items-center rounded-lg text-[11px] font-semibold">
                    {idx + 1}
                  </span>
                  <span className="min-w-0 flex-1 truncate">{ep.ref.name}</span>
                  {watched ? (
                    <span className="cg-text-muted cg-num shrink-0 text-[10.5px]">
                      {formatWatchTime(ep.position.value)}
                    </span>
                  ) : (
                    <Play size={13} className="cg-text-muted shrink-0" />
                  )}
                </button>
              );
            })}
          </div>
          <div className="cg-divider mt-2.5 flex items-center justify-between gap-2 border-t pt-2.5">
            <button
              type="button"
              className="cg-text-muted hover:text-rose-600 inline-flex items-center gap-1.5 rounded-xl px-2.5 py-1.5 text-xs"
              onClick={() => {
                const count = removeMembers(group.episodes);
                dialogRef.current?.close();
                toast(`已将「${group.title}」共 ${count} 集移出 View`);
              }}
            >
              <Trash2 size={14} />
              <span>整部剧移出 View</span>
            </button>
            <button
              type="button"
              className="cg-btn-primary inline-flex items-center gap-1.5 rounded-full px-4 py-1.5 text-xs font-semibold"
              onClick={() => {
                dialogRef.current?.close();
                open(activeEntry);
              }}
            >
              <Play size={13} />
              <span>{pos.value > 0 ? "继续观看" : "开始播放"}</span>
            </button>
          </div>
        </div>
      </dialog>
    </article>
  );
}

export default function LibraryPage({ shelf, query, open, toast, drives }: Props) {
  const lib = useLibrary();
  const error = useLibraryError();
  const layoutKey = "pc.library.layout." + shelf;
  const [row, setRow] = useState(() => localStorage.getItem(layoutKey) === "row");
  const [pick, setPick] = useState(false);
  const [tab, setTab] = useState("全部");
  const recent = useRecentActivity();
  const covers = useMemo(
    () =>
      new Map(
        recent.map((r) => [
          r.full_path,
          r.lastFrameDataUrl || r.coverDataUrl || r.thumb,
        ]),
      ),
    [recent],
  );
  const normalizedQuery = query.trim().toLowerCase();
  const list = [...lib.values()]
    .filter(
      (i) =>
        i.member.value &&
        shelfFor(i.kind) === shelf &&
        (tab === "全部" || (isSubtitle(i.ref.name) ? "字幕" : labels[i.kind]) === tab) &&
        (!normalizedQuery ||
          i.ref.name.toLowerCase().includes(normalizedQuery) ||
          i.ref.full_path.toLowerCase().includes(normalizedQuery)),
    )
    .sort(
      (a, b) =>
        Math.max(b.position.at, b.member.at) -
        Math.max(a.position.at, a.member.at),
    );
  const displayEntries = useMemo(
    () =>
      shelf === "View" && tab !== "漫画"
        ? groupViewItems(list)
        : list.map((item) => ({ type: "single" as const, item })),
    [shelf, tab, list],
  );
  if (pick) return <Picker drives={drives} shelf={shelf} close={() => setPick(false)} />;
  return (
    <section className="mx-auto max-w-6xl pb-12">
      <div className="pc-shelf-tools mb-3 flex items-center justify-between gap-1.5">
        <div className="cg-icon-tray inline-flex min-w-0 rounded-full p-1">
          {(shelf === "View"
            ? ["全部", "视频", "漫画"]
            : ["全部", "小说", "PDF", "字幕"]
          ).map((t) => (
            <button
              key={t}
              aria-pressed={t === tab}
              className={
                pill + " pc-spring " +
                (tab === t ? "cg-pill-white cg-accent-text" : "cg-text-muted")
              }
              onClick={() => setTab(t)}
            >
              {t}
            </button>
          ))}
        </div>
        <div className="flex shrink-0 gap-1.5">
          <button className={buttons} aria-label={row ? "切换到网格" : "切换到单列"}
            title={row ? "切换到网格" : "切换到单列"} onClick={() => {
              setRow(!row);
              localStorage.setItem(layoutKey, row ? "grid" : "row");
            }}>
            {row ? <LayoutGrid size={15} /> : <List size={15} />}
          </button>
          <button
            aria-label={"加入 " + shelf}
            className="cg-btn-primary flex items-center gap-1 rounded-full px-3 py-2 text-xs"
            onClick={() => setPick(true)}
          >
            <Plus size={16} />
            <span>加入</span>
          </button>
        </div>
      </div>
      {error && <p role="alert">{error}</p>}
      {!displayEntries.length ? (
        <div className="cg-text-muted flex min-h-56 items-center justify-center text-sm">
          {query ? "没有匹配的文件" : "暂无内容"}
        </div>
      ) : (
        <div className={row ? "grid grid-cols-1 gap-2" : "grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5"}>
          {displayEntries.map((entry) =>
            entry.type === "series" ? (
              <SeriesCard
                key={entry.id}
                group={entry}
                row={row}
                open={open}
                toast={toast}
                covers={covers}
              />
            ) : (
              <Card
                key={entry.item.ref.full_path}
                row={row}
                item={entry.item}
                open={open}
                toast={toast}
                cover={covers.get(entry.item.ref.full_path)}
              />
            ),
          )}
        </div>
      )}
    </section>
  );
}
