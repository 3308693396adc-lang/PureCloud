import type { IngestLinkKind } from "../types/ingest";

/**
 * 链接解析「保存位置」记忆：默认回到上次导入的目录，而不是固定的默认媒体目录。
 * - `last`：最近一次成功提交的目录。
 * - `byKind`：最近目录不可用时，可回退到同类型分享的上次保存目录。
 */
export interface IngestTargetMemory {
  last?: string;
  byKind: Partial<Record<IngestLinkKind, string>>;
}

const STORAGE_KEY = "cg_ingest_last_target_v1";

function normalizeDir(raw: unknown): string | undefined {
  if (typeof raw !== "string") return undefined;
  const parts = raw.trim().replace(/\\/g, "/").split("/").filter(Boolean);
  return parts.length === 0 ? undefined : `/${parts.join("/")}`;
}

export function loadIngestTargetMemory(): IngestTargetMemory {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return { byKind: {} };
    const parsed = JSON.parse(raw) as { last?: unknown; byKind?: Record<string, unknown> };
    const byKind: Partial<Record<IngestLinkKind, string>> = {};
    if (parsed && typeof parsed.byKind === "object" && parsed.byKind) {
      for (const [k, v] of Object.entries(parsed.byKind)) {
        const dir = normalizeDir(v);
        if (dir) byKind[k as IngestLinkKind] = dir;
      }
    }
    return { last: normalizeDir(parsed?.last), byKind };
  } catch {
    return { byKind: {} };
  }
}

export function rememberIngestTarget(kind: IngestLinkKind, dir: string): IngestTargetMemory {
  const clean = normalizeDir(dir);
  const prev = loadIngestTargetMemory();
  if (!clean) return prev;
  const next: IngestTargetMemory = {
    last: clean,
    byKind: { ...prev.byKind, [kind]: clean },
  };
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // 忽略存储配额或隐私模式异常
  }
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
