import { useSyncExternalStore } from "react";
import { resolveImport } from "./files";
import type { FsEntry } from "../types/cloud";
import {
  makeItem,
  merge,
  parseItem,
  progress,
  toggle,
  type Item,
  type Note,
} from "./model";

const listeners = new Set<() => void>();
let records = new Map<string, Item>();
let failure = "";
const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
};
export const snapshot = () => records;
export const useLibrary = () => useSyncExternalStore(subscribe, snapshot);
export const useLibraryError = () =>
  useSyncExternalStore(subscribe, () => failure);
function emit() {
  listeners.forEach((fn) => fn());
}
function failed() {
  failure = "书库保存失败，请检查可用空间";
  emit();
}
const db = new Promise<IDBDatabase>((resolve, reject) => {
  const request = indexedDB.open("purecloud_library", 3);
  request.onupgradeneeded = () => {
    for (const name of ["items", "covers", "books"]) {
      if (!request.result.objectStoreNames.contains(name)) request.result.createObjectStore(name);
    }
  };
  request.onerror = () => reject(request.error);
  request.onsuccess = () => resolve(request.result);
});

// Keep image bytes out of the synchronised Item and the recent activity store.
export function localCover(key: string, change?: Blob | null) {
  return localBlob("covers",key,change);
}

export async function localBlob(store: "books"|"covers",key: string, change?: Blob | null): Promise<Blob | undefined> {
  const database = await db;
  return new Promise((resolve, reject) => {
    const tx = database.transaction(store, change === undefined ? "readonly" : "readwrite");
    const covers = tx.objectStore(store);
    if (change === null) covers.delete(key);
    else if (change) covers.put(change, key);
    const read = change === undefined ? covers.get(key) : null;
    tx.oncomplete = () => resolve(read ? read.result : change ?? undefined);
    tx.onabort = () => reject(tx.error);
  });
}

export const ready = db
  .then(
    (database) =>
      new Promise<void>((resolve, reject) => {
        const request = database
          .transaction("items")
          .objectStore("items")
          .getAll();
        request.onerror = () => reject(request.error);
        request.onsuccess = () => {
          const next = new Map(records);
          for (const raw of request.result) {
            const item = parseItem(raw);
            if (!item) continue;
            const key = item.ref.full_path;
            const local = next.get(key);
            next.set(key, local ? merge(local, item) : item);
          }
          records = next;
          emit();
          resolve();
        };
      }),
  )
  .catch(failed);

export function put(items: Item[]) {
  if (!items.length) return;
  const next = new Map(records);
  for (const item of items) next.set(item.ref.full_path, item);
  records = next;
  emit();
  void ready
    .then(() => db)
    .then((database) => {
      const tx = database.transaction("items", "readwrite");
      tx.onabort = failed;
      const store = tx.objectStore("items");
      for (const { ref } of items)
        store.put(records.get(ref.full_path), ref.full_path);
    })
    .catch(failed);
}

function existing(entry: FsEntry) {
  const old = records.get(entry.full_path);
  if (
    old &&
    old.ref.drive_kind === entry.drive_kind &&
    (!old.ref.size || !entry.size || old.ref.size === entry.size)
  )
    return old;
  return makeItem(entry);
}
export async function addFiles(entries: FsEntry[]) {
  const added: Item[] = [];
  const seen = new Set<string>();
  for (const entry of entries) {
    if (seen.has(entry.full_path)) continue;
    seen.add(entry.full_path);
    const file = await resolveImport(entry).catch(() => null);
    if (file && !records.get(file.full_path)?.member.value)
      added.push(toggle(existing(file)));
  }
  put(added);
  return seen.size - added.length;
}

export function changeMembership(entry: FsEntry) {
  const item = toggle(existing(entry));
  put([item]);
  return item;
}
export function removeMembers(items: Item[]) {
  const at = Date.now();
  const next = items
    .filter((i) => i.member.value)
    .map((i) => ({ ...i, member: { at, value: false } }));
  put(next);
  return next.length;
}
export function recordPosition(entry: FsEntry, value: number, total: number) {
  const old = existing(entry);
  const next = progress(old, value, total);
  if (next !== old) put([next]);
}
export function writeNote(entry: FsEntry, id: string, note: Note) {
  const old = existing(entry);
  put([{ ...old, notes: { ...old.notes, [id]: note } }]);
}
export function hideHistory(path?: string) {
  const at = Date.now();
  put(
    [...records.values()]
      .filter(
        (i) =>
          i.kind === "video" &&
          i.position.at > i.hiddenAt &&
          (!path || i.ref.full_path === path),
      )
      .map((i) => ({ ...i, hiddenAt: at })),
  );
}

/** 修改已挂载网盘的挂载 ID（如 `/aliyun` -> `/xxx`）后，同步迁移书库中对应前缀的路径引用 */
export function renameLibraryMountPrefix(oldMount: string, newMount: string): number {
  const oldNorm = oldMount.trim().replace(/\/+$/, "");
  const newNorm = newMount.trim().replace(/\/+$/, "");
  if (!oldNorm || !newNorm || oldNorm === "/" || newNorm === "/" || oldNorm.toLowerCase() === newNorm.toLowerCase()) {
    return 0;
  }
  const oldPrefix = `${oldNorm.toLowerCase()}/`;
  const rewrite = (raw: string): string | null => {
    const clean = raw.trim();
    const low = clean.toLowerCase();
    if (low === oldNorm.toLowerCase()) return newNorm;
    if (low.startsWith(oldPrefix)) return `${newNorm}${clean.slice(oldNorm.length)}`;
    return null;
  };
  const updated: Item[] = [];
  for (const item of records.values()) {
    const nextPath = rewrite(item.ref.full_path);
    if (nextPath) {
      updated.push({
        ...item,
        ref: { ...item.ref, full_path: nextPath },
      });
    }
  }
  if (updated.length > 0) {
    put(updated);
  }
  return updated.length;
}
