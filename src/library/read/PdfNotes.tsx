import { createContext, useContext, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Highlighter, NotebookPen, Trash2, X } from "lucide-react";
import type { FsEntry } from "../../types/cloud";
import type { Highlight, Item, Rect } from "../model";
import { recordPosition, snapshot, useLibrary, writeNote } from "../store";
import { clip, rotate } from "./geometry";

const swatches = { gold: "#f7cd37", mint: "#34cf9a", rose: "#fd8196" };
export const NotesContext = createContext<Item["notes"]>({});

export function PageMarks({ page, angle }: { page: number; angle: number }) {
  const notes = useContext(NotesContext);
  return (
    <div
      aria-hidden
      className="pointer-events-none absolute inset-0 mix-blend-multiply"
    >
      {Object.entries(notes).map(
        ([id, n]) =>
          !n.deleted &&
          n.page === page &&
          n.rects.map((rect, i) => {
            const [x, y, w, h] = rotate(rect, angle);
            return (
              <span
                key={id + i}
                className="absolute opacity-45"
                style={{
                  left: x * 100 + "%",
                  top: y * 100 + "%",
                  width: w * 100 + "%",
                  height: h * 100 + "%",
                  background: swatches[n.color],
                  borderBottom: n.text ? "2px solid currentColor" : undefined,
                }}
              />
            );
          }),
      )}
    </div>
  );
}

export function PdfNotes({
  entry,
  page,
  total,
  angle,
  jump,
  root,
}: {
  entry: FsEntry;
  page: number;
  total: number;
  angle: number;
  jump: (p: number) => void;
  root: HTMLElement | null;
}) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [quote, setQuote] = useState("");
  const [color, setColor] = useState<Highlight["color"]>("gold");
  const [groups, setGroups] = useState<Map<number, Rect[]>>(new Map());
  const notes = useLibrary().get(entry.full_path)?.notes ?? {};
  const restored = useRef(false);
  useEffect(() => {
    restored.current = false;
    if (!root || !total) return;
    const saved =
      entry.initialPage ?? snapshot().get(entry.full_path)?.position.value ?? 1;
    const frame = requestAnimationFrame(() => {
      if (saved > 1) jump(saved);
      restored.current = true;
    });
    return () => cancelAnimationFrame(frame);
  }, [entry, root, total, jump]);
  useEffect(() => {
    if (!root || !total) return;
    const timeout = setTimeout(() => {
      if (restored.current) recordPosition(entry, page, total);
    }, 650);
    return () => clearTimeout(timeout);
  }, [entry, page, root, total]);

  function begin() {
    const selection = window.getSelection();
    const slices = new Map<number, Rect[]>();
    if (
      selection &&
      !selection.isCollapsed &&
      selection.rangeCount &&
      root?.contains(selection.anchorNode)
    ) {
      const range = selection.getRangeAt(0);
      const rects = Array.from(range.getClientRects()).slice(0, 500);
      for (const node of root.querySelectorAll<HTMLElement>(
        "[data-pdf-page]",
      )) {
        if (!range.intersectsNode(node)) continue;
        const bounds = node.getBoundingClientRect();
        const marks = rects.flatMap((r) => {
          const rect = clip(bounds, r);
          return rect && rect[3] < 0.2 ? [rotate(rect, -angle)] : [];
        });
        if (marks.length) slices.set(Number(node.dataset.pdfPage), marks);
      }
    }
    setQuote(slices.size ? String(selection).slice(0, 16000) : "");
    setGroups(slices);
    setText("");
    setOpen(true);
  }
  function save() {
    const sections = groups.size
      ? groups
      : new Map<number, Rect[]>([[page, []]]);
    for (const [number, rects] of sections) {
      writeNote(entry, crypto.randomUUID(), {
        at: Date.now(),
        page: number,
        text: text.trim(),
        quote,
        color,
        rects,
      });
    }
    window.getSelection()?.removeAllRanges();
    setOpen(false);
  }
  return (
    <>
      <button
        type="button"
        disabled={!total}
        aria-label="笔记与高亮"
        title="笔记与高亮"
        className="cg-btn-secondary rounded-xl p-2"
        onMouseDown={(e) => e.preventDefault()}
        onClick={begin}
      >
        <NotebookPen size={15} />
      </button>
      {open &&
        createPortal(
          <div
            className="fixed inset-0 z-[250] flex justify-end bg-black/10"
            onClick={() => setOpen(false)}
          >
            <aside
              className="cg-text flex h-full w-[min(90%,340px)] flex-col gap-3 overflow-y-auto bg-[var(--cg-surface-card-solid)] px-5 pt-[calc(1.25rem+var(--cg-safe-top,0px))] pb-[calc(1.25rem+var(--cg-safe-bottom,0px))] shadow-xl"
              onClick={(e) => e.stopPropagation()}
            >
              <header className="flex items-center justify-between text-sm font-semibold">
                笔记
                <button aria-label="关闭" onClick={() => setOpen(false)}>
                  <X size={17} />
                </button>
              </header>
              {quote && (
                <blockquote className="cg-text-muted max-h-32 overflow-auto text-sm">
                  {quote}
                </blockquote>
              )}
              <textarea
                className="cg-input min-h-24 rounded-2xl p-3 text-sm"
                maxLength={16000}
                value={text}
                placeholder={"第 " + page + " 页 · 写下想法"}
                onChange={(e) => setText(e.target.value)}
              />
              <div className="flex items-center gap-3">
                {(["gold", "mint", "rose"] as const).map((c) => (
                  <button
                    key={c}
                    aria-label={c}
                    aria-pressed={color === c}
                    onClick={() => setColor(c)}
                    style={{ background: swatches[c] }}
                    className={
                      "h-5 w-5 rounded-full " +
                      (color === c ? "ring-1 ring-current ring-offset-2" : "")
                    }
                  />
                ))}
                <button
                  disabled={!quote && !text.trim()}
                  onClick={save}
                  className="cg-btn-primary ml-auto flex items-center gap-2 rounded-full px-4 py-2 text-xs disabled:opacity-40"
                >
                  <Highlighter size={14} />
                  保存
                </button>
              </div>
              {Object.entries(notes)
                .sort((a, b) => b[1].at - a[1].at)
                .map(
                  ([id, n]) =>
                    !n.deleted && (
                      <div
                        className="cg-card flex items-start gap-2 rounded-2xl p-3"
                        key={id}
                      >
                        <button
                          className="min-w-0 flex-1 text-left text-sm"
                          onClick={() => {
                            jump(n.page);
                            setOpen(false);
                          }}
                        >
                          <span className="cg-text-muted text-xs">
                            第 {n.page} 页
                          </span>
                          <p
                            className="mt-1 line-clamp-4 border-l-2 pl-2"
                            style={{ borderColor: swatches[n.color] }}
                          >
                            {n.quote}
                          </p>
                          <p className="mt-1 whitespace-pre-wrap break-words">
                            {n.text}
                          </p>
                        </button>
                        <button
                          aria-label="删除笔记"
                          onClick={() =>
                            writeNote(entry, id, {
                              at: Date.now(),
                              deleted: true,
                            })
                          }
                        >
                          <Trash2 size={14} />
                        </button>
                      </div>
                    ),
                )}
            </aside>
          </div>,
          document.body,
        )}
    </>
  );
}
