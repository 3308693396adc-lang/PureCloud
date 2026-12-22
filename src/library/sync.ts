import { useEffect, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { cleanPath, recentMetadata, syncable } from "./deviceSync";
import {
  ensureRecentActivityHydrated,
  getRecentActivitySnapshot,
  isInternalSyncSystemFile,
  mergeDeviceRecents,
  recentRemovals,
  syncCloudRecentActivity,
} from "../utils/recentActivity";
import type { SyncImportReport, UnifiedSyncStatusDto } from "../types/cloud";
import { merge, parseItem, type Item } from "./model";
import { put, ready, snapshot } from "./store";

type Mode = "off" | "host" | "peer" | "tailscale";
type Status = {
  mode: Mode;
  network?: string;
  code?: string;
  error?: string;
  last?: number;
  peer_hostname?: string;
  peer_ip?: string;
};
let status: Status = { mode: "off" };
let unifiedSnapshot: UnifiedSyncStatusDto | null = null;
const observers = new Set<() => void>();
function publish(next: Status) {
  status = next;
  observers.forEach((fn) => fn());
}
function subscribe(fn: () => void) {
  observers.add(fn);
  return () => {
    observers.delete(fn);
  };
}
export const useLink = () => useSyncExternalStore(subscribe, () => status);
export const useUnifiedSync = () =>
  useSyncExternalStore(subscribe, () => unifiedSnapshot);
export const remote = () =>
  status.mode === "peer" || status.mode === "tailscale";
let epoch = 0;
let flight: Promise<void> | undefined;

export async function discoverUnifiedSync(): Promise<UnifiedSyncStatusDto | null> {
  try {
    const dto = await invoke<UnifiedSyncStatusDto>("unified_sync_discover");
    unifiedSnapshot = dto;
    if (status.mode !== "peer" && status.mode !== "host") {
      if (dto.connected_peer && dto.library_authorized) {
        publish({
          ...status,
          mode: "tailscale",
          network: "Tailscale",
          peer_hostname: dto.connected_peer.hostname,
          peer_ip: dto.connected_peer.ip,
          error: undefined,
        });
      } else if (status.mode === "tailscale") {
        publish({
          mode: "off",
          network: dto.tailscale_running && dto.tailscale_logged_in ? "Tailscale" : undefined,
        });
      } else {
        observers.forEach((fn) => fn());
      }
    } else {
      observers.forEach((fn) => fn());
    }
    return dto;
  } catch {
    return null;
  }
}

export const SYNCED_FRONTEND_PREF_KEYS = [
  "pc.reader.paper",
  "pc.reader.font",
  "pc.reader.line",
  "pc.comic.layout",
  "pc.comic.direction",
  "pc.library.layout.View",
  "pc.library.layout.Read",
  "cg_video_player_prefs_v1",
  "cg_view_player_prefs_v1",
  "cg_ingest_last_target_v1",
  "cg_theme_mode",
  "cg_ink_color",
] as const;

const SYNCED_FRONTEND_PREF_SET = new Set<string>(SYNCED_FRONTEND_PREF_KEYS);

export function collectSyncedFrontendPrefs(): Record<string, string> {
  const out: Record<string, string> = {};
  if (typeof localStorage === "undefined") return out;
  for (const key of SYNCED_FRONTEND_PREF_KEYS) {
    try {
      const val = localStorage.getItem(key);
      if (typeof val === "string" && val.length > 0 && val.length <= 4096) {
        out[key] = val;
      }
    } catch {
      // 忽略 WebView 存储异常
    }
  }
  return out;
}

function mergeIngestTargetMemoryPref(
  localRaw: string | null | undefined,
  incomingRaw: string,
): string {
  if (!localRaw || !localRaw.trim()) return incomingRaw;
  try {
    const local = JSON.parse(localRaw) as { last?: unknown; updatedAt?: unknown };
    const incoming = JSON.parse(incomingRaw) as { last?: unknown; updatedAt?: unknown };
    const localHas = typeof local?.last === "string" && local.last.trim().length > 0;
    const incomingHas = typeof incoming?.last === "string" && incoming.last.trim().length > 0;
    if (!localHas) return incomingRaw;
    if (!incomingHas) return localRaw;
    const localTs =
      typeof local.updatedAt === "number" && Number.isFinite(local.updatedAt) && local.updatedAt > 0
        ? Math.floor(local.updatedAt)
        : 0;
    const incomingTs =
      typeof incoming.updatedAt === "number" &&
      Number.isFinite(incoming.updatedAt) &&
      incoming.updatedAt > 0
        ? Math.floor(incoming.updatedAt)
        : 0;
    return incomingTs > localTs ? incomingRaw : localRaw;
  } catch {
    return localRaw;
  }
}

export function applySyncedFrontendPrefs(
  prefs?: Record<string, string> | null,
  extra?: { theme_mode?: string; ink_color?: string } | null,
): boolean {
  let changed = false;
  const merged: Record<string, string> = {};
  if (prefs && typeof prefs === "object") {
    for (const [key, rawVal] of Object.entries(prefs)) {
      if (
        SYNCED_FRONTEND_PREF_SET.has(key) &&
        typeof rawVal === "string" &&
        rawVal.length > 0 &&
        rawVal.length <= 4096
      ) {
        merged[key] = rawVal;
      }
    }
  }
  if (extra?.theme_mode === "light" || extra?.theme_mode === "dark") {
    merged.cg_theme_mode = extra.theme_mode;
  }
  if (
    typeof extra?.ink_color === "string" &&
    /^#[0-9a-fA-F]{6}$/.test(extra.ink_color.trim())
  ) {
    merged.cg_ink_color = extra.ink_color.trim().toUpperCase();
  }
  if (typeof localStorage !== "undefined") {
    for (const [key, val] of Object.entries(merged)) {
      try {
        if (key === "cg_ingest_last_target_v1") {
          const existing = localStorage.getItem(key);
          const winner = mergeIngestTargetMemoryPref(existing, val);
          if (winner && winner !== existing) {
            localStorage.setItem(key, winner);
            changed = true;
          }
          continue;
        }
        if (localStorage.getItem(key) !== val) {
          localStorage.setItem(key, val);
          changed = true;
        }
      } catch {
        // 忽略 WebView 存储异常
      }
    }
  }
  if (typeof window !== "undefined") {
    if (changed || extra?.theme_mode || extra?.ink_color) {
      window.dispatchEvent(
        new CustomEvent("purecloud-synced-prefs-applied", {
          detail: {
            themeMode: merged.cg_theme_mode,
            inkColor: merged.cg_ink_color,
            prefs: merged,
          },
        }),
      );
    }
  }
  return changed;
}

export async function pullAllUnifiedSync(
  peerIp?: string,
  pushLocal = true,
): Promise<SyncImportReport> {
  if (pushLocal) {
    const localPrefs = collectSyncedFrontendPrefs();
    if (Object.keys(localPrefs).length > 0) {
      await invoke("update_synced_frontend_prefs", {
        prefs: localPrefs,
        themeMode: localPrefs.cg_theme_mode ?? null,
        inkColor: localPrefs.cg_ink_color ?? null,
      }).catch(() => undefined);
    }
  }
  const report = await invoke<SyncImportReport>("unified_sync_pull_all", {
    peerIp: peerIp ?? null,
    pushLocal,
  });
  if (report?.applied_preferences) {
    applySyncedFrontendPrefs(report.applied_preferences.frontend_prefs, {
      theme_mode: report.applied_preferences.theme_mode,
      ink_color: report.applied_preferences.ink_color,
    });
  }
  await discoverUnifiedSync();
  await syncNow();
  return report;
}

export async function pair(action: "host" | "connect" | "off", code?: string) {
  const next = await invoke<Status>("library_pair", { action, code });
  epoch++;
  flight = undefined;
  publish(next);
  if (next.mode === "peer") await syncNow();
}

async function hydrated() {
  await Promise.all([ready, ensureRecentActivityHydrated()]);
}

function shared() {
  const files = getRecentActivitySnapshot().flatMap((row) => {
    const file = recentMetadata(row);
    return file && !isInternalSyncSystemFile(row.full_path, row.name)
      ? [file]
      : [];
  });
  const prefs = collectSyncedFrontendPrefs();
  return {
    items: [...snapshot().values()].filter(
      (item) => syncable(item) && !isInternalSyncSystemFile(item.ref.full_path),
    ),
    files,
    removed: recentRemovals().filter(
      (r) => cleanPath(r.full_path) && !isInternalSyncSystemFile(r.full_path),
    ),
    ...(Object.keys(prefs).length > 0 ? { prefs } : {}),
  };
}

type Exchange = {
  items: unknown;
  files?: unknown;
  removed?: unknown;
  prefs?: unknown;
};
function accept({ items, files = [], removed = [], prefs }: Exchange) {
  if (
    !Array.isArray(items) ||
    !Array.isArray(files) ||
    !Array.isArray(removed) ||
    files.length > 300 ||
    removed.length > 300
  )
    throw new Error("同步内容无效");
  const next: Item[] = [];
  for (const raw of items) {
    const item = parseItem(raw);
    if (
      !item ||
      !syncable(item) ||
      isInternalSyncSystemFile(item.ref.full_path)
    )
      throw new Error("同步内容无效");
    const old = snapshot().get(item.ref.full_path);
    const value = old ? merge(old, item) : item;
    if (!old || JSON.stringify(old) !== JSON.stringify(value)) next.push(value);
  }
  const recents = files.map((row) => {
    const file = recentMetadata(row);
    if (!file || isInternalSyncSystemFile(file.full_path))
      throw new Error("同步内容无效");
    return file;
  });
  const tombstones = removed.map((row) => {
    if (
      typeof row?.full_path !== "string" ||
      row.full_path.length > 4096 ||
      !cleanPath(row.full_path) ||
      isInternalSyncSystemFile(row.full_path) ||
      !Number.isSafeInteger(row.at) ||
      row.at <= 0 ||
      row.at > Date.now() + 300000
    )
      throw new Error("同步内容无效");
    return { full_path: row.full_path as string, at: row.at as number };
  });
  put(next);
  mergeDeviceRecents(recents, tombstones);
  if (prefs && typeof prefs === "object" && !Array.isArray(prefs)) {
    applySyncedFrontendPrefs(prefs as Record<string, string>);
  }
}
function complete() {
  publish({ ...status, last: Date.now(), error: undefined });
}
function fail(err: unknown) {
  const detail = String(err instanceof Error ? err.message : err);
  const error =
    /^(配对已失效|无法连接另一台设备|同步内容过大|同步内容无效|另一台设备)/.test(
      detail,
    )
      ? detail
      : "同步未完成，请检查另一台设备后重试";
  publish({ ...status, error });
}

// The receiver initiates encrypted requests. The sender waits for the next real
// exchange so that a local refresh or a listening socket cannot report success.
export function syncNow(): Promise<void> {
  if (status.mode === "off") return Promise.resolve();
  if (flight) return flight;
  const current = epoch;
  const task = (async () => {
    try {
      if (status.mode === "host") {
        const previous = status.last;
        await new Promise<void>((resolve, reject) => {
          const stop = subscribe(() => {
            if (current !== epoch || status.last !== previous || status.error) {
              clearTimeout(timer);
              stop();
              resolve();
            }
          });
          const timer = setTimeout(() => {
            stop();
            reject(
              new Error("另一台设备尚未响应，请打开 PureCloud 并确认配对"),
            );
          }, 15000);
        });
        return;
      }
      await hydrated();
      if (epoch !== current) return;
      const reply = await invoke<Exchange>("library_exchange", {
        payload: { kind: "sync", ...shared() },
      });
      if (epoch === current && remote()) {
        accept(reply);
        complete();
      }
    } catch (err) {
      if (epoch === current) fail(err);
    }
  })();
  flight = task;
  void task.finally(() => {
    if (flight === task) flight = undefined;
  });
  return task;
}

export async function refreshTogether() {
  const [report] = await Promise.all([
    syncCloudRecentActivity(true),
    syncNow(),
  ]);
  if (status.error) return { ...report, summaryText: status.error };
  if (status.mode !== "off" && status.last) {
    const warning = report.summaryText.includes("异常")
      ? " · " + report.summaryText
      : "";
    return { ...report, summaryText: "已同步 View、Read 和最近记录" + warning };
  }
  return report;
}

type Request = {
  id: string;
  trusted?: boolean;
  payload: {
    kind: "ask" | "models" | "sync";
    model?: string;
    provider?: "codex"|"agy";
    items: unknown;
    files?: unknown;
    removed?: unknown;
    question: string;
    path: string;
  };
};
async function respond({ id, trusted, payload }: Request) {
  await hydrated();
  const current = epoch;
  let result: unknown;
  try {
    if (!trusted && status.mode !== "host") throw new Error("连接已关闭");
    if (payload.kind === "sync") {
      accept(payload);
      result = shared();
    } else {
      result = { error: "阅读助手功能已移除" };
    }
  } catch (err) {
    if (payload.kind === "sync" && current === epoch) fail(err);
    result = {
      error: payload.kind === "sync" ? "同步内容无效" : "阅读助手功能已移除",
    };
  }
  try {
    await invoke("library_reply", { id, payload: result });
    if (
      current === epoch &&
      payload.kind === "sync" &&
      result &&
      typeof result === "object" &&
      !("error" in result)
    )
      complete();
  } catch (err) {
    if (current === epoch && payload.kind === "sync") fail(err);
  }
}

export function LibrarySync() {
  const { mode } = useLink();
  useEffect(() => {
    let live = true;
    let timer = 0;
    async function restore() {
      if (!live || epoch) return;
      try {
        const saved = await invoke<Status>("library_pair", { action:"status" });
        if (live && !epoch && saved?.mode && (saved.mode !== "off" || status.mode === "off")) publish(saved);
        if (live && !epoch && (!saved?.mode || saved.mode === "off" || saved.mode === "tailscale")) {
          void discoverUnifiedSync();
        }
      } catch (err) {
        if (!live || epoch) return;
        publish({mode:"off",error:String(err)});
        timer = window.setTimeout(restore, 8000);
      }
    }
    const off = listen<Request>("library-request", (e) => {
      if (live) void respond(e.payload);
    }).catch(() => undefined);
    void off.then(restore);
    return () => {
      live = false;
      clearTimeout(timer);
      void off.then((fn) => fn?.());
    };
  }, []);
  useEffect(() => {
    if (mode !== "peer" && mode !== "tailscale") return;
    void syncNow();
    const id = window.setInterval(syncNow, 12000);
    window.addEventListener("focus", syncNow);
    return () => {
      clearInterval(id);
      window.removeEventListener("focus", syncNow);
    };
  }, [mode]);
  useEffect(() => {
    if (mode === "peer" || mode === "host" || typeof window === "undefined") return;
    const onFocus = () => {
      void discoverUnifiedSync();
    };
    const fast1 =
      mode === "off"
        ? window.setTimeout(() => {
            void discoverUnifiedSync();
          }, 3000)
        : 0;
    const fast2 =
      mode === "off"
        ? window.setTimeout(() => {
            void discoverUnifiedSync();
          }, 8000)
        : 0;
    const id = window.setInterval(() => {
      void discoverUnifiedSync();
    }, 20000);
    window.addEventListener("focus", onFocus);
    return () => {
      if (fast1) clearTimeout(fast1);
      if (fast2) clearTimeout(fast2);
      clearInterval(id);
      window.removeEventListener("focus", onFocus);
    };
  }, [mode]);
  return null;
}
