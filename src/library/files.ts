import { invoke } from "@tauri-apps/api/core";
import type { FsEntry, FsListResponse } from "../types/cloud";
import { entryFor, importKind, shelfFor, type Item, type Shelf } from "./model";

export const natural = new Intl.Collator("zh-CN", {
  numeric: true,
  sensitivity: "base",
});

export function isDriveRootPath(path: string): boolean {
  const clean = path.trim().replace(/\/+$/, "");
  if (!clean || clean === "/") return true;
  const parts = clean.split("/").filter(Boolean);
  // 顶级网盘根目录（如 /quark、/aliyun、/gdrive-2、/local、/computer）禁止整盘递归扫爆
  return parts.length <= 1;
}

export function parentFolderPath(fullPath: string): string {
  const clean = fullPath.trim().replace(/\/+$/, "");
  const idx = clean.lastIndexOf("/");
  if (idx <= 0) return "/";
  return clean.slice(0, idx);
}

export function folderDisplayName(dirPath: string): string {
  const clean = dirPath.trim().replace(/\/+$/, "");
  if (!clean || clean === "/") return "根目录";
  const idx = clean.lastIndexOf("/");
  return idx >= 0 ? clean.slice(idx + 1) : clean;
}

export async function folder(path: string, shelf: Shelf) {
  const data = await invoke<FsListResponse>("fs_list_dir", {
    path,
    refresh: false,
    includeHidden: false,
  });
  return data.items
    .filter((entry) => {
      const kind = importKind(entry.name, entry.category);
      return entry.is_dir || (kind && shelfFor(kind) === shelf);
    })
    .sort(
      (a, b) =>
        Number(b.is_dir) - Number(a.is_dir) || natural.compare(a.name, b.name),
    );
}

export interface FolderCollectResult {
  entries: FsEntry[];
  truncated: boolean;
  scannedDirs: number;
}

export async function collectFolderMedia(
  dirPath: string,
  shelf: Shelf,
  options?: {
    maxDepth?: number;
    maxFiles?: number;
    listDir?: (path: string) => Promise<FsEntry[]>;
  },
): Promise<FolderCollectResult> {
  const normalizedRoot = dirPath.trim().replace(/\/+$/, "") || "/";
  if (normalizedRoot === "/") {
    return { entries: [], truncated: false, scannedDirs: 0 };
  }
  const maxDepth = Math.max(0, Math.min(8, options?.maxDepth ?? 4));
  const maxFiles = Math.max(1, Math.min(2000, options?.maxFiles ?? 500));
  const listDir =
    options?.listDir ??
    (async (target: string) => {
      const data = await invoke<FsListResponse>("fs_list_dir", {
        path: target,
        refresh: false,
        includeHidden: false,
      });
      return data.items;
    });

  const queue: Array<{ path: string; depth: number }> = [
    { path: normalizedRoot, depth: 0 },
  ];
  const visited = new Set<string>([normalizedRoot]);
  const seenFiles = new Set<string>();
  const collected: FsEntry[] = [];
  let truncated = false;
  let scannedDirs = 0;

  while (queue.length > 0) {
    const current = queue.shift()!;
    scannedDirs += 1;
    let items: FsEntry[] = [];
    try {
      items = await listDir(current.path);
    } catch {
      if (current.depth === 0) {
        throw new Error("无法读取该文件夹，请检查网盘或设备连接");
      }
      continue;
    }

    const sorted = [...items].sort(
      (a, b) =>
        Number(a.is_dir) - Number(b.is_dir) || natural.compare(a.name, b.name),
    );

    for (const entry of sorted) {
      if (entry.is_dir) {
        if (current.depth < maxDepth && !visited.has(entry.full_path)) {
          visited.add(entry.full_path);
          queue.push({ path: entry.full_path, depth: current.depth + 1 });
        }
        continue;
      }
      const kind = importKind(entry.name, entry.category);
      if (!kind || shelfFor(kind) !== shelf) continue;
      if (seenFiles.has(entry.full_path)) continue;
      seenFiles.add(entry.full_path);
      collected.push(entry);
      if (collected.length >= maxFiles) {
        truncated = true;
        break;
      }
    }
    if (truncated) break;
  }

  collected.sort((a, b) => {
    const dirCmp = natural.compare(
      parentFolderPath(a.full_path),
      parentFolderPath(b.full_path),
    );
    return dirCmp !== 0 ? dirCmp : natural.compare(a.name, b.name);
  });

  return { entries: collected, truncated, scannedDirs };
}

export type ViewSeriesGroup = {
  type: "series";
  id: string;
  title: string;
  episodes: Item[];
  active: Item;
  watchedCount: number;
  latestAt: number;
};

export type ViewDisplayEntry =
  | { type: "single"; item: Item }
  | ViewSeriesGroup;

export function groupViewItems(items: Item[]): ViewDisplayEntry[] {
  const byDir = new Map<string, Item[]>();
  const singles: Item[] = [];

  for (const item of items) {
    if (item.kind !== "video") {
      singles.push(item);
      continue;
    }
    const dir = parentFolderPath(item.ref.full_path);
    if (isDriveRootPath(dir)) {
      singles.push(item);
      continue;
    }
    const bucket = byDir.get(dir);
    if (bucket) bucket.push(item);
    else byDir.set(dir, [item]);
  }

  const out: ViewDisplayEntry[] = [];
  for (const item of singles) {
    out.push({ type: "single", item });
  }

  for (const [dir, groupItems] of byDir.entries()) {
    if (groupItems.length < 2) {
      out.push({ type: "single", item: groupItems[0] });
      continue;
    }
    const sortedEpisodes = [...groupItems].sort((a, b) =>
      natural.compare(a.ref.name, b.ref.name),
    );
    let active = sortedEpisodes[0];
    let bestWatchAt = -1;
    let watchedCount = 0;
    let latestAt = 0;
    for (const ep of sortedEpisodes) {
      const stamp = Math.max(ep.position.at, ep.member.at);
      if (stamp > latestAt) latestAt = stamp;
      if (ep.position.value > 0) {
        watchedCount += 1;
        if (ep.position.at > bestWatchAt) {
          bestWatchAt = ep.position.at;
          active = ep;
        }
      }
    }
    out.push({
      type: "series",
      id: dir,
      title: folderDisplayName(dir),
      episodes: sortedEpisodes,
      active,
      watchedCount,
      latestAt,
    });
  }

  out.sort((a, b) => {
    const atA =
      a.type === "series"
        ? a.latestAt
        : Math.max(a.item.position.at, a.item.member.at);
    const atB =
      b.type === "series"
        ? b.latestAt
        : Math.max(b.item.position.at, b.item.member.at);
    return atB - atA;
  });

  return out;
}

export async function resolveImport(entry: FsEntry): Promise<FsEntry | null> {
  if (entry.category === "video" || !/\.ts$/i.test(entry.name)) return entry;
  const result = await invoke<{ kind: string }>("fs_preview_content", {
    fullPath: entry.full_path,
  });
  return result.kind === "video" ? { ...entry, category: "video" } : null;
}
export function copy(entry: FsEntry, action: "save" | "remove" | "status") {
  return invoke<string | null>("library_copy", {
    path: entry.full_path,
    size: entry.size,
    modified: entry.modified,
    action,
  });
}
export function episodes(library: Map<string, Item>, current: FsEntry) {
  const dir = current.full_path.slice(
    0,
    current.full_path.lastIndexOf("/") + 1,
  );
  return [...library.values()]
    .filter(
      (i) =>
        i.kind === "video" &&
        i.member.value &&
        i.ref.full_path.slice(0, i.ref.full_path.lastIndexOf("/") + 1) === dir,
    )
    .map((item) => ({ ...entryFor(item), libraryOpen: true }))
    .sort((a, b) => natural.compare(a.name, b.name));
}
