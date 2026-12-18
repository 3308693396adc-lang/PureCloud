export type TransferHistoryOp = "copy" | "move" | "upload" | "ingest";
export type TransferHistoryState =
  | "completed"
  | "skipped"
  | "failed"
  | "cancelled";

export interface TransferHistoryEntry {
  id: string;
  name: string;
  isDir: boolean;
  operation: TransferHistoryOp;
  srcLabel: string;
  dstDir: string;
  sizeBytes: number;
  state: TransferHistoryState;
  detail?: string;
  finishedAt: number;
}

const STORAGE_KEY = "cg_transfer_history_v1";
const MAX_HISTORY_ITEMS = 80;

export function loadTransferHistory(): TransferHistoryEntry[] {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (x): x is TransferHistoryEntry =>
          Boolean(x) &&
          typeof x.id === "string" &&
          typeof x.name === "string" &&
          typeof x.dstDir === "string" &&
          typeof x.finishedAt === "number"
      )
      .slice(0, MAX_HISTORY_ITEMS);
  } catch {
    return [];
  }
}

function persistHistory(list: TransferHistoryEntry[]): TransferHistoryEntry[] {
  const trimmed = list.slice(0, MAX_HISTORY_ITEMS);
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    // 忽略隐私模式或配额异常
  }
  return trimmed;
}

export function appendTransferHistory(
  entry: TransferHistoryEntry
): TransferHistoryEntry[] {
  const existing = loadTransferHistory();
  const deduped = existing.filter((item) => item.id !== entry.id);
  const next = [entry, ...deduped].sort((a, b) => b.finishedAt - a.finishedAt);
  return persistHistory(next);
}

export function clearTransferHistory(): TransferHistoryEntry[] {
  try {
    window.localStorage.removeItem(STORAGE_KEY);
  } catch {
    // ignore
  }
  return [];
}
