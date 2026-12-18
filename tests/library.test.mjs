import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

async function load(path) {
  const source = readFileSync(
    new URL("../src/" + path + ".ts", import.meta.url),
    "utf8",
  );
  const code = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.ESNext,
      target: ts.ScriptTarget.ES2022,
    },
  }).outputText;
  return import(
    "data:text/javascript;base64," + Buffer.from(code).toString("base64")
  );
}
const {
  makeItem,
  progress,
  history,
  merge,
  toggle,
  exportable,
  parseItem,
  importKind,
  kindOf,
} = await load("library/model");
const entry = (name) => ({
  full_path: "/quark/" + name,
  name,
  size: 10,
  category: "video",
  drive_kind: "quark",
  stream_url: "private_link",
  sign: "private_sign",
  thumb: "private_cover",
  modified: "2026",
});
const a = makeItem(entry("A.mp4"));
const b = makeItem(entry("B.mp4"));
test("PC-BUG-019 only advancing playback enters history, cloud churn cannot reorder it", () => {
  const first = progress(a, 61, 90, 100);
  const second = progress(b, 23, 90, 200);
  const imported = Array.from({ length: 320 }, (_, i) =>
    toggle(makeItem(entry(i + ".mp4")), 500 + i),
  );
  assert.deepEqual(history([a, b, progress(a, 0, 90, 20)]), []);
  const after = merge(first, toggle(a, 300));
  assert.deepEqual(
    history([after, second, ...imported]).map((x) => x.ref.name),
    ["B.mp4", "A.mp4"],
  );
  assert.equal(after.position.value, 61);
  assert.equal(after.member.value, true);
  assert.equal(history([progress(after, 0, 0, 400)])[0].position.value, 61);
});
test("membership, notes and progress merge independently, including removals and rewinds", () => {
  const added = toggle(a, 30);
  const removed = toggle(added, 60);
  const newer = progress(added, 8, 90, 70);
  const older = progress(removed, 75, 90, 40);
  newer.notes.n = {
    at: 65,
    page: 2,
    quote: "q",
    text: "note",
    color: "gold",
    rects: [],
  };
  older.notes.n = { at: 82, deleted: true };
  const merged = merge(newer, older);
  assert.equal(merged.member.value, false);
  assert.equal(merged.position.value, 8);
  assert.equal(merged.notes.n.deleted, true);
  assert.deepEqual(merge(older, newer), merged);
  assert.deepEqual(merge(merged, older), merged);
});
test("sync omits local and private data, rejects malformed or unrelated records", () => {
  const item = toggle(a, 25);
  assert.equal(JSON.stringify(item).includes("private_"), false);
  assert.equal(exportable(a), false);
  assert.equal(exportable(item), true);
  assert.equal(
    exportable({ ...item, ref: { ...a.ref, drive_kind: "local" } }),
    false,
  );
  assert.deepEqual(parseItem(JSON.parse(JSON.stringify(item))), item);
  assert.equal(
    parseItem({ ...item, ref: { ...a.ref, full_path: "/quark/../a" } }),
    null,
  );
  assert.equal(
    parseItem({ ...item, position: { at: 1, value: -2, total: 2 } }),
    null,
  );
  assert.equal(kindOf(entry("A.cbz").name), "comic");
  assert.equal(kindOf("教材.PDF"), "pdf");
  assert.equal(kindOf("book.epub"), "novel");
  assert.equal(kindOf("setup.exe"), null);
});
const { decodeText, chapters, rankPassages } = await load("library/read/text");
const { rotate, clip } = await load("library/read/geometry");
test("Chinese novel encoding and chapters, heading recognition and cited passages", () => {
  assert.equal(decodeText(Uint8Array.from([0xd6, 0xd0, 0xce, 0xc4])), "中文");
  const parts = chapters("第一章 初遇\n小桥流水\n第二章 离别\n青山绿水");
  assert.equal(parts.length, 2);
  assert.equal(parts[1].title, "第二章 离别");
  const hits = rankPassages(
    "青山",
    parts.map((p, i) => ({ text: p.text, page: i + 1 })),
  );
  assert.equal(hits[0].page, 2);
  assert.ok(hits[0].text.includes("青山绿水"));
  assert.equal(rankPassages("冬雨", parts).length, 0);
});
test("PDF marks retain page coordinates when the document is zoomed or rotated", () => {
  const page = {
    left: 10,
    top: 20,
    right: 410,
    bottom: 820,
    width: 400,
    height: 800,
  };
  const rect = clip(page, { left: 110, top: 120, right: 210, bottom: 170 });
  assert.deepEqual(rect, [0.25, 0.125, 0.25, 0.0625]);
  assert.deepEqual(rotate(rotate(rect, 90), -90), rect);
  assert.equal(
    clip(page, { left: 110, top: 821, right: 250, bottom: 841 }),
    null,
  );
});
test("PC-BUG-019 palettes change both panel and foreground, maintaining contrast", async () => {
  const source = readFileSync(
    new URL("../src/utils/theme.ts", import.meta.url),
    "utf8",
  );
  const code = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
    },
  }).outputText;
  const { runInNewContext } = await import("node:vm");
  const ctx = { exports: {}, require: () => ({}) };
  runInNewContext(code, ctx, { timeout: 1000 });
  const { derivePureThemeTokens: derive, getContrastRatio: contrast } =
    ctx.exports;
  for (const mode of ["light", "dark"]) {
    const blue = derive("#2563EB", mode),
      green = derive("#10B981", mode);
    for (const key of [
      "surfaceCardTopHex",
      "surfacePanelBottomHex",
      "selectedFillHex",
      "canvasTopHex",
      "textPrimaryHex",
    ]) {
      assert.notEqual(blue[key], green[key], key);
    }
    for (const t of [blue, green])
      assert.ok(contrast(t.textPrimaryHex, t.surfaceCardBottomHex) > 4.5);
  }
});

test("PC-BUG-020 a TS candidate must be confirmed as transport stream before it enters playback history", () => {
  assert.equal(importKind("talk.TS", "code"), "video");
  assert.equal(kindOf("main.ts", "code"), null);
  assert.equal(kindOf("talk.TS", "video"), "video");
  assert.throws(() => makeItem({ ...entry("main.ts"), category: "code" }));
});
