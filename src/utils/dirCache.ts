import { invoke } from "@tauri-apps/api/core";
import type { FsEntry, FsListResponse, MountedDriveSummary } from "../types/cloud";

export interface DirCacheEntry {
  path: string;
  items: FsEntry[];
  updatedAt: number;
}

const MAX_CACHE_ENTRIES = 96;
const MAX_PERSISTED_DIRS = 18;
const MAX_PERSISTED_ITEMS_PER_DIR = 240;
/** 25 秒内视为新鲜快照，预取时若已新鲜则免重复请求 */
const FRESH_TTL_MS = 25_000;

const DRIVES_STORAGE_KEY = "cg.drives.snap.v2";
const DIRS_STORAGE_KEY = "cg.dirs.snap.v2";
const LAST_PATH_STORAGE_KEY = "cg.last_path.snap.v2";

const lruMap = new Map<string, DirCacheEntry>();
const inflightMap = new Map<string, Promise<FsListResponse>>();
let persistTimer: ReturnType<typeof setTimeout> | null = null;

export function normalizeDirKey(rawPath: string): string {
  const trimmed = (rawPath || "").trim();
  if (!trimmed || trimmed === "/") return "/";
  const withLead = trimmed.startsWith("/") ? trimmed : `/${trimmed}`;
  return withLead.replace(/\/+$/, "") || "/";
}

/** 模块加载瞬间预热持久化目录快照，实现冷启动第 0 毫秒直接渲染上次文件列表 */
function hydratePersistedDirsOnce(): void {
  if (typeof window === "undefined") return;
  try {
    const raw = window.localStorage.getItem(DIRS_STORAGE_KEY);
    if (!raw) return;
    const parsed = JSON.parse(raw) as Array<{ path: string; items: FsEntry[] }>;
    if (!Array.isArray(parsed)) return;
    for (const entry of parsed) {
      if (!entry || typeof entry.path !== "string" || !Array.isArray(entry.items)) {
        continue;
      }
      const key = normalizeDirKey(entry.path);
      lruMap.set(key, {
        path: key,
        items: entry.items,
        // 标记 updatedAt=0：首屏 0ms 瞬开展示，随后后台静默 SWR 刷新最新变更
        updatedAt: 0,
      });
    }
  } catch {
    // 忽略损坏的本地快照
  }
}

hydratePersistedDirsOnce();

function schedulePersistDirs(): void {
  if (typeof window === "undefined") return;
  if (persistTimer) return;
  persistTimer = setTimeout(() => {
    persistTimer = null;
    try {
      const all = Array.from(lruMap.values());
      // 取最近访问的 MAX_PERSISTED_DIRS 个目录，并确保 "/" 首页若存在一定保留
      const tail = all.slice(-MAX_PERSISTED_DIRS);
      const homeEntry = lruMap.get("/");
      if (homeEntry && !tail.some((e) => e.path === "/")) {
        if (tail.length >= MAX_PERSISTED_DIRS) {
          tail.shift();
        }
        tail.unshift(homeEntry);
      }
      const compact = tail.map((e) => ({
        path: e.path,
        items: e.items.slice(0, MAX_PERSISTED_ITEMS_PER_DIR),
      }));
      window.localStorage.setItem(DIRS_STORAGE_KEY, JSON.stringify(compact));
    } catch {
      // localStorage 配额满时静默跳过，不影响运行
    }
  }, 350);
}

/** 读取上次持久化的已挂载网盘列表，确保冷启动 0ms 渲染网盘胶囊而不误闪新手引导页 */
export function readPersistedDrivesSnapshot(): MountedDriveSummary[] {
  if (typeof window === "undefined") return [];
  try {
    const raw = window.localStorage.getItem(DRIVES_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as MountedDriveSummary[]) : [];
  } catch {
    return [];
  }
}

export function writePersistedDrivesSnapshot(drives: MountedDriveSummary[]): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(DRIVES_STORAGE_KEY, JSON.stringify(drives));
  } catch {
    // ignore
  }
}

export function readPersistedStartupPath(): string {
  if (typeof window === "undefined") return "/";
  try {
    return normalizeDirKey(window.localStorage.getItem(LAST_PATH_STORAGE_KEY) || "/");
  } catch {
    return "/";
  }
}

export function writePersistedStartupPath(path: string): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(LAST_PATH_STORAGE_KEY, normalizeDirKey(path));
  } catch {
    // ignore
  }
}

/** 0ms 同步读取 LRU 缓存中的文件列表（命中时立即更新最近访问顺序） */
export function peekCachedDirectory(path: string): DirCacheEntry | null {
  const key = normalizeDirKey(path);
  const found = lruMap.get(key);
  if (!found) return null;
  lruMap.delete(key);
  lruMap.set(key, found);
  return found;
}

/** 写入或更新 LRU 目录缓存并异步持久化 */
export function writeCachedDirectory(path: string, items: FsEntry[]): void {
  const key = normalizeDirKey(path);
  if (lruMap.has(key)) {
    lruMap.delete(key);
  }
  lruMap.set(key, {
    path: key,
    items,
    updatedAt: Date.now(),
  });

  if (lruMap.size > MAX_CACHE_ENTRIES) {
    const oldestKey = lruMap.keys().next().value;
    if (oldestKey !== undefined) {
      lruMap.delete(oldestKey);
    }
  }
  schedulePersistDirs();
}

/** 当目录发生增删改查或挂载变动时，精确失效单个目录或清空全量缓存 */
export function invalidateDirectoryCache(path?: string): void {
  if (!path) {
    lruMap.clear();
    schedulePersistDirs();
    return;
  }
  const key = normalizeDirKey(path);
  lruMap.delete(key);
  schedulePersistDirs();
}

/** 带并发去重 (Deduplication) 的目录拉取并自动刷新 LRU 缓存 */
export function fetchAndCacheDirectory(
  targetPath: string,
  forceRefresh = false
): Promise<FsListResponse> {
  const key = normalizeDirKey(targetPath);
  const dedupeKey = `${key}::${forceRefresh ? "1" : "0"}`;
  const existing = inflightMap.get(dedupeKey);
  if (existing) {
    return existing;
  }

  const req = invoke<FsListResponse>("fs_list_dir", {
    path: key,
    refresh: forceRefresh,
  })
    .then((res) => {
      const resolvedKey = normalizeDirKey(res.path || key);
      writeCachedDirectory(resolvedKey, res.items);
      if (resolvedKey !== key) {
        writeCachedDirectory(key, res.items);
      }
      return res;
    })
    .finally(() => {
      inflightMap.delete(dedupeKey);
    });

  inflightMap.set(dedupeKey, req);
  return req;
}

/**
 * 鼠标悬停 / 手指触摸按下瞬间静默预取（Prefetch）子目录：
 * - 若已在新鲜期内则 0 开销跳过
 * - 后台静默拉取填入 LRU，确保随后点击进入时 0ms 瞬开零转圈
 */
export function prefetchDirectory(targetPath: string): void {
  const key = normalizeDirKey(targetPath);
  const cached = lruMap.get(key);
  if (cached && cached.updatedAt > 0 && Date.now() - cached.updatedAt < FRESH_TTL_MS) {
    return;
  }
  void fetchAndCacheDirectory(key, false).catch(() => {
    // 预取静默容错，不打扰前台交互
  });
}

/** 判断列表内容是否有实质变更，避免 Stale-While-Revalidate 后台返回相同数据时触发多余重渲染 */
export function areFsEntriesEqual(a: FsEntry[], b: FsEntry[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.full_path !== y.full_path ||
      x.name !== y.name ||
      x.size !== y.size ||
      x.modified !== y.modified ||
      x.is_dir !== y.is_dir ||
      x.thumb !== y.thumb
    ) {
      return false;
    }
  }
  return true;
}
