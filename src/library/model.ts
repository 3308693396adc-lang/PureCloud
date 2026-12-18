import type { FsEntry } from "../types/cloud";

export type Shelf = "View" | "Read";
export type Kind = "video" | "comic" | "pdf" | "novel";
type Ref = Pick<
  FsEntry,
  "full_path" | "name" | "size" | "modified" | "drive_kind" | "category"
>;
export type Rect = [number, number, number, number];
export type Highlight = {
  at: number;
  page: number;
  quote: string;
  text: string;
  color: "gold" | "mint" | "rose";
  rects: Rect[];
  deleted?: false;
};
export type Note = Highlight | { at: number; deleted: true };
export type Item = {
  ref: Ref;
  kind: Kind;
  member: { at: number; value: boolean };
  position: { at: number; value: number; total: number };
  hiddenAt: number;
  notes: Record<string, Note>;
};

export function kindOf(name: string, category?: string): Kind | null {
  if (
    category === "video" ||
    /\.(mp4|mkv|mov|avi|m4v|webm|flv|wmv|mts|m2ts|mpg|mpeg|3gp)$/i.test(name)
  )
    return "video";
  if (/\.(zip|cbz|7z)$/i.test(name)) return "comic";
  if (/\.pdf$/i.test(name)) return "pdf";
  return /\.(txt|srt|vtt|epub|mobi|azw3|azw|prc|html?|md)$/i.test(name)
    ? "novel"
    : null;
}

export function importKind(name: string, category: string) {
  return /\.ts$/i.test(name) ? "video" : kindOf(name, category);
}

export function folderTrail(path: string) {
  let current = "";
  return path.split("/").filter(Boolean).map((name) => {
    current += "/" + name;
    return { name, path: current };
  });
}

export function shelfFor(kind: Kind): Shelf {
  return kind === "video" || kind === "comic" ? "View" : "Read";
}

export function makeItem(entry: Ref): Item {
  const { full_path, name, size, modified, drive_kind, category } = entry;
  const kind = kindOf(name, category);
  if (!kind) throw new Error("暂不支持这种格式");
  return {
    ref: { full_path, name, size, modified, drive_kind, category },
    kind,
    member: { at: 0, value: false },
    position: { at: 0, value: 0, total: 0 },
    hiddenAt: 0,
    notes: {},
  };
}

export function entryFor(item: Item): FsEntry {
  return {
    ...item.ref,
    is_dir: false,
    stream_url: "",
    created: "",
    sign: "",
    thumb: "",
  };
}

export function toggle(item: Item, at = Date.now()): Item {
  return { ...item, member: { at, value: !item.member.value } };
}

export function progress(
  item: Item,
  value: number,
  total: number,
  at = Date.now(),
): Item {
  if (
    !Number.isFinite(value) ||
    value <= 0 ||
    !Number.isFinite(total) ||
    total < 0
  )
    return item;
  return { ...item, position: { at, value, total } };
}

export function history(items: Item[]) {
  return items
    .filter(
      (x) =>
        x.kind === "video" &&
        x.position.at > x.hiddenAt &&
        x.position.value > 0,
    )
    .sort((a, b) => b.position.at - a.position.at)
    .slice(0, 24);
}

function latest<T extends { at: number }>(a: T, b: T) {
  if (a.at !== b.at) return a.at > b.at ? a : b;
  return JSON.stringify(a) > JSON.stringify(b) ? a : b;
}

export function merge(a: Item, b: Item): Item {
  if (
    a.ref.full_path !== b.ref.full_path ||
    a.ref.drive_kind !== b.ref.drive_kind ||
    a.kind !== b.kind ||
    (a.ref.size && b.ref.size && a.ref.size !== b.ref.size)
  )
    return a;
  const notes = { ...a.notes };
  for (const [id, note] of Object.entries(b.notes)) {
    notes[id] = Object.hasOwn(notes, id) ? latest(notes[id], note) : note;
  }
  return {
    ...a,
    member: latest(a.member, b.member),
    position: latest(a.position, b.position),
    hiddenAt: Math.max(a.hiddenAt, b.hiddenAt),
    notes,
  };
}

export function exportable(item: Item) {
  return item.member.at > 0 && cloudRef(item.ref);
}

export function cloudRef(ref: Pick<Ref, "drive_kind" | "full_path">) {
  return (
    [
      "aliyun",
      "quark",
      "gdrive",
      "baidu",
      "pan123",
      "pan115",
      "onedrive",
      "tianyi",
      "pikpak",
      "webdav",
    ].includes(ref.drive_kind) &&
    !/^\/(local|computer)(\/|$)/i.test(ref.full_path)
  );
}

function validTime(value: number) {
  return (
    Number.isSafeInteger(value) && value >= 0 && value <= Date.now() + 300_000
  );
}
function bounded(x: unknown, n: number): x is string {
  return typeof x === "string" && x.length <= n;
}

// Reconstruct the allowlisted shape on both sides of the sync boundary.
export function parseItem(input: unknown): Item | null {
  if (!input || typeof input !== "object") return null;
  const { ref, kind, member, position, hiddenAt, notes } = input as Item;
  if (
    !ref ||
    !ref.name ||
    !bounded(ref.name, 512) ||
    !bounded(ref.full_path, 4096) ||
    !ref.full_path.startsWith("/") ||
    ref.full_path.includes("//") ||
    ref.full_path.startsWith("/.pure-offline/") ||
    /[\\\0]/.test(ref.full_path) ||
    ref.full_path.split("/").some((part) => part === "." || part === "..") ||
    ref.full_path.split("/").at(-1) !== ref.name ||
    !bounded(ref.modified, 128) ||
    !bounded(ref.category, 32) ||
    !bounded(ref.drive_kind, 64) ||
    !Number.isSafeInteger(ref.size) ||
    ref.size < 0 ||
    !kind ||
    kindOf(ref.name, ref.category) !== kind ||
    !member ||
    !validTime(member.at) ||
    typeof member.value !== "boolean" ||
    !position ||
    !validTime(position.at) ||
    !validTime(hiddenAt) ||
    ![position.value, position.total].every(
      (x) => Number.isFinite(x) && x >= 0,
    ) ||
    !notes ||
    typeof notes !== "object" ||
    Array.isArray(notes)
  )
    return null;
  const item = makeItem(ref);
  item.member = { at: member.at, value: member.value };
  item.position = {
    at: position.at,
    value: position.value,
    total: position.total,
  };
  item.hiddenAt = hiddenAt;
  for (const [id, n] of Object.entries(notes)) {
    if (
      !/^[\w-]{1,80}$/.test(id) ||
      id === "__proto__" ||
      !n ||
      !validTime(n.at)
    )
      return null;
    if (n.deleted) {
      item.notes[id] = { at: n.at, deleted: true };
      continue;
    }
    if (
      !bounded(n.text, 16000) ||
      !bounded(n.quote, 16000) ||
      !Number.isSafeInteger(n.page) ||
      n.page < 1 ||
      !["gold", "rose", "mint"].includes(n.color) ||
      !Array.isArray(n.rects) ||
      n.rects.length > 500 ||
      !n.rects.every(
        (r) =>
          Array.isArray(r) &&
          r.length === 4 &&
          r.every((v) => Number.isFinite(v) && v >= 0 && v <= 1),
      )
    )
      return null;
    item.notes[id] = {
      at: n.at,
      page: n.page,
      quote: n.quote,
      text: n.text,
      color: n.color,
      rects: n.rects,
    };
  }
  return item;
}
