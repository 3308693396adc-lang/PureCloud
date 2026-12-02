import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { CloudDriveKind, FileCategory, FsEntry } from "../types/cloud";

export type RecentActivitySource =
  | "opened"
  | "saved"
  | "uploaded"
  | "converted"
  | "synced";

export interface RecentActivityItem {
  full_path: string;
  name: string;
  size: number;
  is_dir: false;
  category: FileCategory;
  drive_kind: CloudDriveKind;
  thumb: string;
  stream_url: string;
  modified: string;
  source: RecentActivitySource;
  updatedAt: number;
  playbackTime?: number;
  duration?: number;
  lastFrameDataUrl?: string;
  /** 本地轻量化持久化封面（PDF 首页缩略图、视频导入封面、图片小图），重启永不失效 */
  coverDataUrl?: string;
}

interface RustCloudRecentItem {
  full_path: string;
  name: string;
  size: number;
  category: FileCategory;
  drive_kind: CloudDriveKind;
  thumb: string;
  stream_url: string;
  modified: string;
  source: string;
  updated_at_ms: number;
  playback_time?: number | null;
  duration?: number | null;
  last_frame_data_url?: string | null;
  cover_data_url?: string | null;
}

interface RustCloudRecentSyncReport {
  items: RustCloudRecentItem[];
  synced_drives: string[];
  drive_counts?: Record<string, number>;
  drive_notes?: Record<string, string>;
  synced_at_ms: number;
}

export interface CloudRecentSyncResult {
  items: RecentActivityItem[];
  syncedDrives: string[];
  driveCounts: Record<string, number>;
  driveNotes: Record<string, string>;
  summaryText: string;
}

const DB_NAME = "cloudglass_activity_v1";
const DB_VERSION = 1;
const STORE_NAME = "recent_items";
const CLEAN_MIGRATION_KEY = "cg_recent_clean_v2_done";
/** 长期顺延保留：最多 300 条、至少 30 天 */
const MAX_RECORDS = 300;
const RETENTION_MS = 30 * 24 * 3600 * 1000;
const MIN_VALID_EPOCH_MS = 978_307_200_000;

let memoryCache: RecentActivityItem[] = [];
let hydrated = false;
let hydratingPromise: Promise<RecentActivityItem[]> | null = null;
let backendSaveTimer: number | null = null;

// 云端同步状态管理
let cloudSyncing = false;
let lastCloudSyncAt = 0;
let lastCloudSyncError: string | null = null;
let lastSyncedDrives: string[] = [];
let lastDriveNotes: Record<string, string> = {};
let inflightCloudSync: Promise<CloudRecentSyncResult> | null = null;
const syncStateListeners = new Set<
  (state: {
    syncing: boolean;
    lastSyncAt: number;
    lastError: string | null;
    syncedDrives: string[];
    driveNotes: Record<string, string>;
  }) => void
>();

// 暂存链接转存刚解析到的视频高清封面（按规范文件名或目录+文件名映射，入盘完成后立即写入封面）
const pendingCoversByKey = new Map<string, string>();

const listeners = new Set<(items: RecentActivityItem[]) => void>();

function notifyListeners(): void {
  const snapshot = memoryCache.slice();
  for (const fn of listeners) {
    try {
      fn(snapshot);
    } catch {
      // ignore subscriber failure
    }
  }
}

function notifySyncState(): void {
  const snap = {
    syncing: cloudSyncing,
    lastSyncAt: lastCloudSyncAt,
    lastError: lastCloudSyncError,
    syncedDrives: lastSyncedDrives.slice(),
    driveNotes: { ...lastDriveNotes },
  };
  for (const fn of syncStateListeners) {
    try {
      fn(snap);
    } catch {
      // ignore
    }
  }
}

function isLocalGatewayUrl(url: string | undefined | null): boolean {
  if (!url) return false;
  const s = url.trim();
  return s.startsWith("http://127.0.0.1:") && s.includes("/cg-media/");
}

function normalizePathKey(raw: string): string {
  const clean = (raw || "")
    .trim()
    .replace(/\\/g, "/")
    .replace(/\/+/g, "/")
    .replace(/\/+$/, "");
  if (!clean) return "/";
  return clean.startsWith("/") ? clean : `/${clean}`;
}

function inferCategoryFromName(name: string): FileCategory {
  const dot = name.lastIndexOf(".");
  const ext = dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
  if (
    ["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "avif", "ico", "heic"].includes(
      ext
    )
  ) {
    return "image";
  }
  if (
    ["mp4", "mkv", "webm", "mov", "avi", "flv", "m4v", "mts", "m2ts", "wmv"].includes(
      ext
    )
  ) {
    return "video";
  }
  if (
    ["mp3", "flac", "wav", "m4a", "ogg", "aac", "opus", "wma"].includes(ext)
  ) {
    return "audio";
  }
  if (
    [
      "pdf",
      "doc",
      "docx",
      "xls",
      "xlsx",
      "ppt",
      "pptx",
      "txt",
      "md",
      "markdown",
      "epub",
      "csv",
    ].includes(ext)
  ) {
    return "document";
  }
  if (
    [
      "rs",
      "ts",
      "tsx",
      "js",
      "jsx",
      "json",
      "toml",
      "yaml",
      "yml",
      "py",
      "go",
      "java",
      "kt",
      "css",
      "html",
      "xml",
      "sh",
      "ps1",
      "log",
      "ini",
    ].includes(ext)
  ) {
    return "code";
  }
  if (
    ["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst", "iso"].includes(ext)
  ) {
    return "archive";
  }
  return "other";
}

function inferDriveKindFromPath(fullPath: string): CloudDriveKind {
  const lower = fullPath.toLowerCase();
  if (lower.startsWith("/aliyun")) return "aliyun";
  if (lower.startsWith("/quark")) return "quark";
  if (lower.startsWith("/gdrive")) return "gdrive";
  if (lower.startsWith("/local")) return "local";
  if (lower.startsWith("/computer")) return "computer";
  if (lower.startsWith("/baidu")) return "baidu";
  if (lower.startsWith("/123")) return "pan123";
  if (lower.startsWith("/115")) return "pan115";
  if (lower.startsWith("/onedrive")) return "onedrive";
  if (lower.startsWith("/189") || lower.startsWith("/tianyi")) return "tianyi";
  if (lower.startsWith("/pikpak")) return "pikpak";
  if (lower.startsWith("/webdav")) return "webdav";
  return "other";
}

function normalizeSource(raw: string | undefined): RecentActivitySource {
  if (
    raw === "opened" ||
    raw === "saved" ||
    raw === "uploaded" ||
    raw === "converted" ||
    raw === "synced"
  ) {
    return raw;
  }
  return "synced";
}

function fromRustItem(r: RustCloudRecentItem): RecentActivityItem | null {
  const fullPath = normalizePathKey(r.full_path);
  let ts = typeof r.updated_at_ms === "number" ? r.updated_at_ms : 0;
  if (ts < MIN_VALID_EPOCH_MS && r.modified) {
    const parsed = Date.parse(r.modified);
    if (Number.isFinite(parsed) && parsed >= MIN_VALID_EPOCH_MS) {
      ts = parsed;
    }
  }
  // 严禁把缺失或为 0 的时间戳伪造为 Date.now()（“刚刚”）
  if (ts < MIN_VALID_EPOCH_MS) {
    return null;
  }
  return {
    full_path: fullPath,
    name: r.name,
    size: r.size || 0,
    is_dir: false,
    category: r.category || inferCategoryFromName(r.name),
    drive_kind: r.drive_kind || inferDriveKindFromPath(fullPath),
    thumb: r.thumb || "",
    stream_url: r.stream_url || "",
    modified: r.modified || "",
    source: normalizeSource(r.source),
    updatedAt: ts,
    playbackTime:
      typeof r.playback_time === "number" && r.playback_time > 0
        ? r.playback_time
        : undefined,
    duration:
      typeof r.duration === "number" && r.duration > 0 ? r.duration : undefined,
    lastFrameDataUrl: r.last_frame_data_url || undefined,
    coverDataUrl: r.cover_data_url || undefined,
  };
}

function toRustItem(item: RecentActivityItem): RustCloudRecentItem {
  return {
    full_path: item.full_path,
    name: item.name,
    size: item.size || 0,
    category: item.category,
    drive_kind: item.drive_kind,
    thumb: item.thumb || "",
    stream_url: item.stream_url || "",
    modified: item.modified || "",
    source: item.source,
    updated_at_ms: Math.floor(item.updatedAt || 0),
    playback_time: item.playbackTime ?? null,
    duration: item.duration ?? null,
    last_frame_data_url: item.lastFrameDataUrl ?? null,
    cover_data_url: item.coverDataUrl ?? null,
  };
}

function mergeTwoItems(
  base: RecentActivityItem,
  incoming: RecentActivityItem,
  incomingThumbIsFresh = false
): RecentActivityItem {
  // 旧版 v0.5.4 同步遗留的假 "uploaded" 污染条目（无播放进度/无本地帧），允许云端真实时间与来源向下校准
  const baseIsLegacySyncPollution =
    base.source === "uploaded" &&
    !(base.playbackTime && base.playbackTime > 0.5) &&
    !base.lastFrameDataUrl &&
    !base.coverDataUrl &&
    incoming.source === "synced" &&
    incoming.updatedAt >= MIN_VALID_EPOCH_MS &&
    incoming.updatedAt < base.updatedAt;

  const effectiveBaseUpdatedAt = baseIsLegacySyncPollution
    ? incoming.updatedAt
    : base.updatedAt || 0;
  const effectiveBaseSource: RecentActivitySource = baseIsLegacySyncPollution
    ? incoming.source
    : base.source;

  const incomingNewer = (incoming.updatedAt || 0) >= effectiveBaseUpdatedAt;
  const chosenThumb =
    incomingThumbIsFresh && incoming.thumb
      ? incoming.thumb
      : incoming.thumb && (!base.thumb || incomingNewer)
        ? incoming.thumb
        : base.thumb || "";

  const chosenStream = incoming.stream_url || base.stream_url || "";

  let chosenSource: RecentActivitySource = effectiveBaseSource;
  if (
    incoming.source === "opened" &&
    (incomingNewer || (incoming.playbackTime ?? 0) > 0.5)
  ) {
    chosenSource = "opened";
  } else if (incomingNewer && effectiveBaseSource === "synced") {
    chosenSource = incoming.source;
  } else if (
    incomingNewer &&
    effectiveBaseSource !== "opened" &&
    incoming.source !== "synced"
  ) {
    chosenSource = incoming.source;
  }

  const chosenPlayback =
    incoming.playbackTime && incoming.playbackTime > 0.5
      ? incomingNewer || !(base.playbackTime && base.playbackTime > 0.5)
        ? incoming.playbackTime
        : base.playbackTime
      : base.playbackTime;

  const chosenDuration =
    Math.max(base.duration ?? 0, incoming.duration ?? 0) || undefined;

  return {
    full_path: base.full_path,
    name: incomingNewer && incoming.name ? incoming.name : base.name,
    size:
      incoming.size > 0 && (base.size === 0 || incomingNewer)
        ? incoming.size
        : base.size,
    is_dir: false,
    category: incoming.category || base.category,
    drive_kind: incoming.drive_kind || base.drive_kind,
    thumb: chosenThumb,
    stream_url: chosenStream,
    modified:
      incomingNewer && incoming.modified ? incoming.modified : base.modified,
    source: chosenSource,
    updatedAt: Math.max(effectiveBaseUpdatedAt, incoming.updatedAt || 0),
    playbackTime: chosenPlayback,
    duration: chosenDuration,
    lastFrameDataUrl: incomingNewer
      ? incoming.lastFrameDataUrl || base.lastFrameDataUrl
      : base.lastFrameDataUrl || incoming.lastFrameDataUrl,
    coverDataUrl: incomingNewer
      ? incoming.coverDataUrl || base.coverDataUrl
      : base.coverDataUrl || incoming.coverDataUrl,
  };
}

function pruneAndSort(items: RecentActivityItem[]): RecentActivityItem[] {
  const now = Date.now();
  const cutoff = now - RETENTION_MS;
  const map = new Map<string, RecentActivityItem>();
  for (const raw of items) {
    const key = normalizePathKey(raw.full_path);
    if (key === "/" || !raw.name) continue;
    if (!raw.updatedAt || raw.updatedAt < MIN_VALID_EPOCH_MS || raw.updatedAt < cutoff) {
      continue;
    }
    const clampedTs = raw.updatedAt > now + 300_000 ? now : raw.updatedAt;
    const item: RecentActivityItem = {
      ...raw,
      full_path: key,
      is_dir: false,
      updatedAt: clampedTs,
    };
    const prev = map.get(key);
    map.set(key, prev ? mergeTwoItems(prev, item) : item);
  }
  return Array.from(map.values())
    .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
    .slice(0, MAX_RECORDS);
}

function needsLegacySyncCleanup(): boolean {
  try {
    return typeof window !== "undefined" &&
      window.localStorage.getItem(CLEAN_MIGRATION_KEY) !== "1";
  } catch {
    return false;
  }
}

function markLegacySyncCleanupDone(): void {
  try {
    if (typeof window !== "undefined") {
      window.localStorage.setItem(CLEAN_MIGRATION_KEY, "1");
    }
  } catch {
    // ignore
  }
}

function filterOutLegacyPollutedUploaded(
  items: RecentActivityItem[]
): RecentActivityItem[] {
  // 一次性清洗 v0.5.4 及之前把云端扫描文件误标为 "uploaded"+"刚刚" 的脏记录，
  // 同时完整保留所有用户真正看过(opened/有进度/有截帧)以及转存/转换记录
  return items.filter((it) => {
    if (
      it.source === "uploaded" &&
      !(it.playbackTime && it.playbackTime > 0.5) &&
      !it.lastFrameDataUrl
    ) {
      return false;
    }
    return true;
  });
}

function openActivityDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") {
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          const store = db.createObjectStore(STORE_NAME, { keyPath: "full_path" });
          store.createIndex("updatedAt", "updatedAt", { unique: false });
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function readAllFromDb(): Promise<RecentActivityItem[]> {
  const db = await openActivityDb();
  if (!db) return memoryCache.slice();
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readonly");
      const store = tx.objectStore(STORE_NAME);
      const req = store.getAll();
      req.onsuccess = () => {
        const raw = Array.isArray(req.result) ? (req.result as RecentActivityItem[]) : [];
        const cleaned = raw.map((it) => ({
          ...it,
          thumb: isLocalGatewayUrl(it.thumb) ? "" : it.thumb || "",
          stream_url: isLocalGatewayUrl(it.stream_url) ? "" : it.stream_url || "",
        }));
        resolve(pruneAndSort(cleaned));
      };
      req.onerror = () => resolve(memoryCache.slice());
    } catch {
      resolve(memoryCache.slice());
    }
  });
}

async function persistAllToDb(items: RecentActivityItem[]): Promise<void> {
  const db = await openActivityDb();
  if (!db) return;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      const store = tx.objectStore(STORE_NAME);
      store.clear();
      for (const it of items) {
        store.put(it);
      }
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
      tx.onabort = () => resolve();
    } catch {
      resolve();
    }
  });
}

async function putAndTrimDb(
  item: RecentActivityItem,
  deleteKeys: string[] = []
): Promise<void> {
  const db = await openActivityDb();
  if (!db) return;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      const store = tx.objectStore(STORE_NAME);
      store.put(item);
      for (const k of deleteKeys) {
        store.delete(k);
      }
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
      tx.onabort = () => resolve();
    } catch {
      resolve();
    }
  });
}

function scheduleBackendStoreSave(): void {
  if (typeof window === "undefined") return;
  if (backendSaveTimer !== null) {
    window.clearTimeout(backendSaveTimer);
  }
  backendSaveTimer = window.setTimeout(() => {
    backendSaveTimer = null;
    const payload = memoryCache.slice(0, MAX_RECORDS).map(toRustItem);
    void invoke("fs_save_recent_activity_store", { items: payload }).catch(() => {});
  }, 1200);
}

export async function ensureRecentActivityHydrated(): Promise<RecentActivityItem[]> {
  if (hydrated) return memoryCache.slice();
  if (!hydratingPromise) {
    hydratingPromise = (async () => {
      const [idbRows, rustRowsRaw] = await Promise.all([
        readAllFromDb(),
        invoke<RustCloudRecentItem[]>("fs_load_recent_activity_store").catch(
          () => [] as RustCloudRecentItem[]
        ),
      ]);
      const rustRows = Array.isArray(rustRowsRaw)
        ? rustRowsRaw
            .map(fromRustItem)
            .filter((x): x is RecentActivityItem => x !== null)
        : [];
      let merged = pruneAndSort([...idbRows, ...rustRows, ...memoryCache]);
      if (needsLegacySyncCleanup()) {
        merged = filterOutLegacyPollutedUploaded(merged);
        markLegacySyncCleanupDone();
        memoryCache = merged;
        void persistAllToDb(merged);
        const payload = merged.slice(0, MAX_RECORDS).map(toRustItem);
        void invoke("fs_save_recent_activity_store", { items: payload }).catch(() => {});
      } else {
        memoryCache = merged;
      }
      hydrated = true;
      notifyListeners();
      return memoryCache.slice();
    })();
  }
  return hydratingPromise;
}

function buildSyncSummaryText(
  driveNotes: Record<string, string>,
  driveCounts: Record<string, number>
): string {
  const labels: Array<[string, string]> = [
    ["quark", "夸克"],
    ["aliyun", "阿里"],
    ["gdrive", "Google"],
  ];
  const parts: string[] = [];
  for (const [k, title] of labels) {
    const note = driveNotes[k];
    const cnt = driveCounts[k] ?? 0;
    if (note && note !== "未挂载") {
      parts.push(`${title} ${note}`);
    } else if (cnt > 0) {
      parts.push(`${title} ${cnt} 条`);
    }
  }
  if (parts.length === 0) {
    return "三盘同步完成，暂无近 30 天云端新记录";
  }
  return `三盘同步：${parts.join(" · ")}`;
}

/**
 * 并发拉取三大网盘（夸克、阿里云盘、Google Drive）云端最近打开/播放/更新记录，
 * 包含用户在夸克官方软件与阿里云盘上播放过的视频与进度，并签发当前存活网关缩略图代理 URL。
 */
export async function syncCloudRecentActivity(
  force = false
): Promise<CloudRecentSyncResult> {
  await ensureRecentActivityHydrated();
  const now = Date.now();
  if (!force && lastCloudSyncAt > 0 && now - lastCloudSyncAt < 35_000) {
    return {
      items: memoryCache.slice(),
      syncedDrives: lastSyncedDrives.slice(),
      driveCounts: {},
      driveNotes: { ...lastDriveNotes },
      summaryText: "",
    };
  }
  if (inflightCloudSync) {
    return inflightCloudSync;
  }

  cloudSyncing = true;
  notifySyncState();

  inflightCloudSync = (async () => {
    try {
      const report = await invoke<RustCloudRecentSyncReport>(
        "fs_sync_cloud_recent_activity",
        { force }
      );
      const cloudItems = Array.isArray(report?.items)
        ? report.items
            .map(fromRustItem)
            .filter((x): x is RecentActivityItem => x !== null)
        : [];
      const map = new Map<string, RecentActivityItem>();
      for (const local of memoryCache) {
        map.set(local.full_path, local);
      }
      for (const remote of cloudItems) {
        const prev = map.get(remote.full_path);
        map.set(
          remote.full_path,
          prev ? mergeTwoItems(prev, remote, true) : remote
        );
      }
      memoryCache = pruneAndSort(Array.from(map.values()));
      lastCloudSyncAt = Date.now();
      lastSyncedDrives = Array.isArray(report?.synced_drives)
        ? report.synced_drives
        : [];
      const driveCounts = report?.drive_counts ?? {};
      const driveNotes = report?.drive_notes ?? {};
      lastDriveNotes = driveNotes;
      const errNote = Object.entries(driveNotes).find(([, v]) =>
        /401|403|过期|失效|unauthorized|cookie|token/i.test(v || "")
      );
      lastCloudSyncError = errNote ? `${errNote[0]}：${errNote[1]}` : null;
      notifyListeners();
      void persistAllToDb(memoryCache);
      return {
        items: memoryCache.slice(),
        syncedDrives: lastSyncedDrives.slice(),
        driveCounts,
        driveNotes,
        summaryText: buildSyncSummaryText(driveNotes, driveCounts),
      };
    } catch (err) {
      lastCloudSyncError = String(err);
      return {
        items: memoryCache.slice(),
        syncedDrives: lastSyncedDrives.slice(),
        driveCounts: {},
        driveNotes: { ...lastDriveNotes },
        summaryText: `网盘近期记录同步异常：${String(err)}`,
      };
    } finally {
      cloudSyncing = false;
      inflightCloudSync = null;
      notifySyncState();
    }
  })();

  return inflightCloudSync;
}

export function useRecentCloudSyncState(): {
  syncing: boolean;
  lastSyncAt: number;
  lastError: string | null;
  syncedDrives: string[];
  driveNotes: Record<string, string>;
} {
  const [state, setState] = useState(() => ({
    syncing: cloudSyncing,
    lastSyncAt: lastCloudSyncAt,
    lastError: lastCloudSyncError,
    syncedDrives: lastSyncedDrives.slice(),
    driveNotes: { ...lastDriveNotes },
  }));

  useEffect(() => {
    syncStateListeners.add(setState);
    return () => {
      syncStateListeners.delete(setState);
    };
  }, []);

  return state;
}

function upsertInMemoryAndPersist(next: RecentActivityItem): void {
  const prev = memoryCache.find((it) => it.full_path === next.full_path);
  const merged = prev ? mergeTwoItems(prev, next, Boolean(next.thumb)) : next;
  const filtered = memoryCache.filter((it) => it.full_path !== merged.full_path);
  filtered.unshift(merged);
  filtered.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0));

  const trimmedOut = filtered.slice(MAX_RECORDS).map((it) => it.full_path);
  memoryCache = filtered.slice(0, MAX_RECORDS);
  notifyListeners();
  void putAndTrimDb(merged, trimmedOut);
  scheduleBackendStoreSave();
}

export function getRecentActivitySnapshot(): RecentActivityItem[] {
  return memoryCache.slice();
}

export function subscribeRecentActivity(
  fn: (items: RecentActivityItem[]) => void
): () => void {
  listeners.add(fn);
  void ensureRecentActivityHydrated();
  return () => {
    listeners.delete(fn);
  };
}

export function useRecentActivity(): RecentActivityItem[] {
  const [list, setList] = useState<RecentActivityItem[]>(() =>
    memoryCache.slice()
  );

  useEffect(() => {
    let alive = true;
    const unsub = subscribeRecentActivity((next) => {
      if (alive) setList(next);
    });
    void ensureRecentActivityHydrated().then((rows) => {
      if (alive) setList(rows);
    });
    return () => {
      alive = false;
      unsub();
    };
  }, []);

  return list;
}

export function toFsEntry(item: RecentActivityItem): FsEntry {
  return {
    name: item.name,
    full_path: item.full_path,
    size: item.size,
    is_dir: false,
    modified: item.modified || "",
    created: item.modified || "",
    thumb: item.coverDataUrl || item.thumb || "",
    sign: "",
    category: item.category,
    drive_kind: item.drive_kind,
    stream_url: item.stream_url || "",
  };
}

/** 暂存待入盘视频的高清封面 Data URI，待传输队列落盘时自动贴入最近视频卡片 */
export function registerPendingVideoCover(
  nameOrStem: string,
  coverDataUrl?: string | null
): void {
  if (!nameOrStem || !coverDataUrl || !coverDataUrl.startsWith("data:image/")) {
    return;
  }
  const cleanKey = nameOrStem.trim().toLowerCase().replace(/\.[a-z0-9]{2,5}$/i, "");
  if (!cleanKey) return;
  pendingCoversByKey.set(cleanKey, coverDataUrl);
  if (pendingCoversByKey.size > 40) {
    const first = pendingCoversByKey.keys().next().value;
    if (first) pendingCoversByKey.delete(first);
  }
}

function consumePendingCover(name: string): string | undefined {
  const cleanKey = name.trim().toLowerCase().replace(/\.[a-z0-9]{2,5}$/i, "");
  if (!cleanKey) return undefined;
  const hit = pendingCoversByKey.get(cleanKey);
  if (hit) {
    pendingCoversByKey.delete(cleanKey);
    return hit;
  }
  // 兼容自动重命名带 (1)/(2) 后缀
  const noDup = cleanKey.replace(/\s*\(\d+\)$/, "");
  const hit2 = pendingCoversByKey.get(noDup);
  if (hit2) {
    pendingCoversByKey.delete(noDup);
    return hit2;
  }
  return undefined;
}

/** 为任意已记录的文件写入轻量化持久化封面 Data URI（PDF 首页缩略图、图片小图等） */
export function updateItemCover(fullPath: string, coverDataUrl: string): void {
  if (!coverDataUrl || !coverDataUrl.startsWith("data:image/")) return;
  const key = normalizePathKey(fullPath);
  const existing = memoryCache.find((it) => it.full_path === key);
  if (!existing) return;
  if (existing.coverDataUrl === coverDataUrl) return;
  const updated: RecentActivityItem = {
    ...existing,
    coverDataUrl,
  };
  memoryCache = memoryCache.map((it) => (it.full_path === key ? updated : it));
  notifyListeners();
  void putAndTrimDb(updated);
  scheduleBackendStoreSave();
}

export function recordFileOpened(
  entry: FsEntry,
  source: RecentActivitySource = "opened"
): void {
  if (!entry || entry.is_dir) return;
  const fullPath = normalizePathKey(entry.full_path);
  if (fullPath === "/") return;

  const existing = memoryCache.find((it) => it.full_path === fullPath);
  const now = Date.now();
  const next: RecentActivityItem = {
    full_path: fullPath,
    name: entry.name,
    size: entry.size || existing?.size || 0,
    is_dir: false,
    category: entry.category || inferCategoryFromName(entry.name),
    drive_kind: entry.drive_kind || inferDriveKindFromPath(fullPath),
    thumb: entry.thumb || existing?.thumb || "",
    stream_url: entry.stream_url || existing?.stream_url || "",
    modified: entry.modified || existing?.modified || new Date(now).toISOString(),
    source:
      source === "opened" &&
      existing?.source &&
      existing.source !== "opened" &&
      now - existing.updatedAt < 60_000
        ? existing.source
        : source,
    updatedAt: now,
    playbackTime: existing?.playbackTime,
    duration: existing?.duration,
    lastFrameDataUrl: existing?.lastFrameDataUrl,
    coverDataUrl: existing?.coverDataUrl,
  };
  upsertInMemoryAndPersist(next);
}

export function recordSavedFiles(
  items: Array<{
    full_path: string;
    name: string;
    size?: number;
    drive_kind?: CloudDriveKind;
    category?: FileCategory;
    thumb?: string;
    stream_url?: string;
    coverDataUrl?: string;
  }>,
  source: "saved" | "uploaded" | "converted"
): void {
  if (!items || items.length === 0) return;
  const baseTs = Date.now();
  items.forEach((raw, idx) => {
    const fullPath = normalizePathKey(raw.full_path);
    if (fullPath === "/" || !raw.name) return;
    const existing = memoryCache.find((it) => it.full_path === fullPath);
    const pendingCover =
      raw.coverDataUrl || consumePendingCover(raw.name) || existing?.coverDataUrl;
    const next: RecentActivityItem = {
      full_path: fullPath,
      name: raw.name,
      size: raw.size ?? existing?.size ?? 0,
      is_dir: false,
      category: raw.category ?? inferCategoryFromName(raw.name),
      drive_kind: raw.drive_kind ?? inferDriveKindFromPath(fullPath),
      thumb: raw.thumb || existing?.thumb || "",
      stream_url: raw.stream_url || existing?.stream_url || "",
      modified: new Date(baseTs + idx).toISOString(),
      source,
      updatedAt: baseTs + idx,
      playbackTime: existing?.playbackTime,
      duration: existing?.duration,
      lastFrameDataUrl: existing?.lastFrameDataUrl,
      coverDataUrl: pendingCover,
    };
    upsertInMemoryAndPersist(next);
  });
}

export function updateVideoPlaybackSnapshot(
  entry: FsEntry,
  playbackTime: number,
  duration: number,
  frameDataUrl?: string | null
): void {
  if (!entry || entry.is_dir) return;
  const fullPath = normalizePathKey(entry.full_path);
  const existing = memoryCache.find((it) => it.full_path === fullPath);
  const now = Date.now();

  const cleanTime =
    Number.isFinite(playbackTime) && playbackTime >= 0
      ? playbackTime
      : existing?.playbackTime ?? 0;
  const cleanDuration =
    Number.isFinite(duration) && duration > 0 ? duration : existing?.duration ?? 0;
  const chosenFrame =
    frameDataUrl && frameDataUrl.startsWith("data:image/")
      ? frameDataUrl
      : existing?.lastFrameDataUrl;

  const next: RecentActivityItem = {
    full_path: fullPath,
    name: entry.name,
    size: entry.size || existing?.size || 0,
    is_dir: false,
    category: "video",
    drive_kind: entry.drive_kind || inferDriveKindFromPath(fullPath),
    thumb: entry.thumb || existing?.thumb || "",
    stream_url: entry.stream_url || existing?.stream_url || "",
    modified: entry.modified || existing?.modified || new Date(now).toISOString(),
    source: existing?.source || "opened",
    updatedAt: now,
    playbackTime: cleanTime,
    duration: cleanDuration,
    lastFrameDataUrl: chosenFrame,
    coverDataUrl: existing?.coverDataUrl,
  };
  upsertInMemoryAndPersist(next);
}

/** 0ms 同步从内存读取最近观看断点（供视频极速起播首帧免 await IndexedDB） */
export function peekVideoResumeInfo(fullPath: string): {
  playbackTime: number;
  duration: number;
  lastFrameDataUrl?: string;
} | null {
  const key = normalizePathKey(fullPath);
  const hit = memoryCache.find((it) => it.full_path === key);
  if (!hit) return null;
  if (!hit.playbackTime && !hit.lastFrameDataUrl) return null;
  return {
    playbackTime: hit.playbackTime ?? 0,
    duration: hit.duration ?? 0,
    lastFrameDataUrl: hit.lastFrameDataUrl,
  };
}

export async function getVideoResumeInfo(
  fullPath: string
): Promise<{
  playbackTime: number;
  duration: number;
  lastFrameDataUrl?: string;
} | null> {
  await ensureRecentActivityHydrated();
  return peekVideoResumeInfo(fullPath);
}

export async function removeRecentItem(fullPath: string): Promise<void> {
  const key = normalizePathKey(fullPath);
  memoryCache = memoryCache.filter((it) => it.full_path !== key);
  notifyListeners();
  scheduleBackendStoreSave();
  const db = await openActivityDb();
  if (!db) return;
  await new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      tx.objectStore(STORE_NAME).delete(key);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    } catch {
      resolve();
    }
  });
}

export async function clearRecentItems(
  scope: "all" | "videos" | "files" = "all"
): Promise<void> {
  await ensureRecentActivityHydrated();
  const toDelete: string[] = [];
  if (scope === "all") {
    toDelete.push(...memoryCache.map((i) => i.full_path));
    memoryCache = [];
  } else if (scope === "videos") {
    for (const i of memoryCache) {
      if (i.category === "video") toDelete.push(i.full_path);
    }
    memoryCache = memoryCache.filter((i) => i.category !== "video");
  } else {
    for (const i of memoryCache) {
      if (i.category !== "video") toDelete.push(i.full_path);
    }
    memoryCache = memoryCache.filter((i) => i.category === "video");
  }
  notifyListeners();
  scheduleBackendStoreSave();
  if (toDelete.length === 0) return;
  const db = await openActivityDb();
  if (!db) return;
  await new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      const store = tx.objectStore(STORE_NAME);
      for (const k of toDelete) store.delete(k);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    } catch {
      resolve();
    }
  });
}
