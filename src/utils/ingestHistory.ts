import type { IngestLinkKind } from "../types/ingest";

export interface IngestHistoryItem {
  url: string;
  title: string;
  kind: IngestLinkKind;
  targetDir?: string;
  updatedAt: number;
}

const STORAGE_KEY = "cg_ingest_history_v1";
const MAX_HISTORY_ITEMS = 12;

export function loadIngestHistory(): IngestHistoryItem[] {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (item): item is IngestHistoryItem =>
          Boolean(item) &&
          typeof item.url === "string" &&
          item.url.trim().length > 0 &&
          typeof item.title === "string"
      )
      .slice(0, MAX_HISTORY_ITEMS);
  } catch {
    return [];
  }
}

export function upsertIngestHistory(entry: {
  url: string;
  title: string;
  kind: IngestLinkKind;
  targetDir?: string;
}): IngestHistoryItem[] {
  const cleanUrl = entry.url.trim();
  if (!cleanUrl) return loadIngestHistory();

  const prev = loadIngestHistory();
  const existing = prev.find((i) => i.url === cleanUrl);
  const nextItem: IngestHistoryItem = {
    url: cleanUrl,
    title: entry.title.trim() || existing?.title || cleanUrl,
    kind: entry.kind,
    targetDir: entry.targetDir ?? existing?.targetDir,
    updatedAt: Date.now(),
  };

  const merged = [
    nextItem,
    ...prev.filter((i) => i.url !== cleanUrl),
  ].slice(0, MAX_HISTORY_ITEMS);

  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(merged));
  } catch {
    // 忽略存储配额或隐私模式异常
  }
  return merged;
}

export function clearIngestHistory(): IngestHistoryItem[] {
  try {
    window.localStorage.removeItem(STORAGE_KEY);
  } catch {
    // 忽略存储异常
  }
  return [];
}
