import type { IngestLinkKind } from "../types/ingest";

/**
 * 链接解析「保存位置」记忆：默认回到上次导入的目录，而不是固定的默认媒体目录。
 * - `last`：最近一次选择或提交的目录。
 * - `byKind`：最近目录不可用时，可回退到同类型分享的上次保存目录。
 * - `updatedAt`：毫秒级单调递增时间戳，用于跨设备/后端快照合并时防止旧路径覆盖新路径。
 */
export interface IngestTargetMemory {
  last?: string;
  byKind: Partial<Record<IngestLinkKind, string>>;
  updatedAt?: number;
}

const STORAGE_KEY = "cg_ingest_last_target_v1";
let persistTimer: number | undefined;

function normalizeDir(raw: unknown): string | undefined {
  if (typeof raw !== "string") return undefined;
  const parts = raw.trim().replace(/\\/g, "/").split("/").filter(Boolean);
  return parts.length === 0 ? undefined : `/${parts.join("/")}`;
}

function normalizeTimestamp(raw: unknown): number | undefined {
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw <= 0) return undefined;
  return Math.floor(raw);
}

export function parseIngestTargetMemoryJson(raw: unknown): IngestTargetMemory {
  if (typeof raw !== "string" || !raw.trim()) return { byKind: {} };
  try {
    const parsed = JSON.parse(raw) as {
      last?: unknown;
      byKind?: Record<string, unknown>;
      updatedAt?: unknown;
    };
    const byKind: Partial<Record<IngestLinkKind, string>> = {};
    if (parsed && typeof parsed.byKind === "object" && parsed.byKind) {
      for (const [k, v] of Object.entries(parsed.byKind)) {
        const dir = normalizeDir(v);
        if (dir) byKind[k as IngestLinkKind] = dir;
      }
    }
    const updatedAt = normalizeTimestamp(parsed?.updatedAt);
    return {
      last: normalizeDir(parsed?.last),
      byKind,
      ...(updatedAt ? { updatedAt } : {}),
    };
  } catch {
    return { byKind: {} };
  }
}

/**
 * 合并本地与同步回传的 `cg_ingest_last_target_v1` JSON 字符串：
 * - 优先保留 `updatedAt` 较新的一方，彻底杜绝后端旧快照或对端旧心跳把新选路径覆写回固定旧路径；
 * - 若本地已有较新时间戳而远端数据为无时间戳的旧格式，坚决保留本地；
 * - 若双方均无时间戳且本地已有有效路径，同样保留本地。
 */
export function mergeIngestTargetMemoryJson(
  localRaw: string | null | undefined,
  incomingRaw: string | null | undefined
): string | null {
  const local = parseIngestTargetMemoryJson(localRaw);
  const incoming = parseIngestTargetMemoryJson(incomingRaw);
  const localHasData = Boolean(local.last || Object.keys(local.byKind).length > 0);
  const incomingHasData = Boolean(incoming.last || Object.keys(incoming.byKind).length > 0);

  if (!localHasData && !incomingHasData) return null;
  if (!localHasData) return incomingRaw ?? JSON.stringify(incoming);
  if (!incomingHasData) return localRaw ?? JSON.stringify(local);

  const localTs = local.updatedAt ?? 0;
  const incomingTs = incoming.updatedAt ?? 0;
  if (incomingTs > localTs) {
    return incomingRaw ?? JSON.stringify(incoming);
  }
  return localRaw ?? JSON.stringify(local);
}

function persistTargetMemoryToBackend(serialized: string): void {
  if (typeof window === "undefined") return;
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: {
        invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
      };
    }
  ).__TAURI_INTERNALS__;
  const nativeInvoke = internals?.invoke;
  if (typeof nativeInvoke !== "function") return;

  if (persistTimer !== undefined) {
    window.clearTimeout(persistTimer);
  }
  persistTimer = window.setTimeout(() => {
    persistTimer = undefined;
    void Promise.resolve(
      nativeInvoke("update_synced_frontend_prefs", {
        prefs: { [STORAGE_KEY]: serialized },
        themeMode: null,
        inkColor: null,
      })
    ).catch(() => {});
  }, 120);
}

export function loadIngestTargetMemory(): IngestTargetMemory {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    return parseIngestTargetMemoryJson(raw);
  } catch {
    return { byKind: {} };
  }
}

export function rememberIngestTarget(kind: IngestLinkKind, dir: string): IngestTargetMemory {
  const clean = normalizeDir(dir);
  const prev = loadIngestTargetMemory();
  if (!clean) return prev;
  const updatedAt = Math.max(Date.now(), (prev.updatedAt ?? 0) + 1);
  const next: IngestTargetMemory = {
    last: clean,
    byKind: { ...prev.byKind, [kind]: clean },
    updatedAt,
  };
  const serialized = JSON.stringify(next);
  try {
    window.localStorage.setItem(STORAGE_KEY, serialized);
  } catch {
    // 忽略存储配额或隐私模式异常
  }
  persistTargetMemoryToBackend(serialized);
  return next;
}

/** 目录所属挂载根是否仍处于已挂载可用状态（mountRoots 为空时视为无法判断，直接放行；大小写不敏感） */
export function isDirOnMountedRoot(dir: string, mountRoots: string[]): boolean {
  if (mountRoots.length === 0) return true;
  const clean = normalizeDir(dir);
  if (!clean) return false;
  const cleanLower = clean.toLowerCase();
  return mountRoots.some((rawRoot) => {
    const root = normalizeDir(rawRoot);
    if (!root) return false;
    const rootLower = root.toLowerCase();
    return cleanLower === rootLower || cleanLower.startsWith(`${rootLower}/`);
  });
}

/**
 * 计算链接解析弹窗打开时的默认保存目录。
 * 优先级：上次导入目录 > 当前浏览目录 > 设置中的默认视频目录 > 默认媒体根 > 第一个可用挂载盘。
 */
export function pickInitialIngestTarget(input: {
  memory: IngestTargetMemory;
  mountRoots: string[];
  currentPath?: string;
  preferredVideoDir?: string;
  defaultMediaRoot?: string;
}): string | undefined {
  const { memory, mountRoots } = input;
  if (memory.last && isDirOnMountedRoot(memory.last, mountRoots)) return memory.last;
  const fallbacks = [input.currentPath, input.preferredVideoDir, input.defaultMediaRoot];
  for (const raw of fallbacks) {
    const dir = normalizeDir(raw);
    if (dir) return dir;
  }
  return mountRoots[0];
}

/**
 * 解析完成后按链接类型决定是否需要切换保存目录；返回 undefined 表示保持当前目录不变。
 * - 弹窗已按最近导入目录初始化，有可用记忆就保持当前选择。
 * - 最近目录不可用时，网盘分享可回退到历史分享目录或同品牌网盘根。
 */
export function pickResolvedIngestTarget(input: {
  kind: IngestLinkKind;
  memory: IngestTargetMemory;
  mountRoots: string[];
  nativeRootForShare?: string;
}): string | undefined {
  const { kind, memory, mountRoots } = input;
  if (kind === "video_url" || (memory.last && isDirOnMountedRoot(memory.last, mountRoots))) {
    return undefined;
  }
  const kindDir = memory.byKind[kind];
  if (kindDir && isDirOnMountedRoot(kindDir, mountRoots)) return kindDir;
  return input.nativeRootForShare;
}
