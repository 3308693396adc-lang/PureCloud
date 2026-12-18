import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  ChevronLeft,
  ChevronRight,
  List,
  Settings2,
} from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import { CgSelect } from "../components/ui/Primitives";
import type {
  ArchiveEntryPreviewResult,
  ArchiveInspectResult,
  FsEntry,
} from "../types/cloud";
import { copy } from "./files";
import { kindOf } from "./model";
import { ready, recordPosition, snapshot } from "./store";
import { readBook } from "./read/books";
import "./reader.css";
import { SubtitleArticle } from "./read/SubtitleArticle";
import { isSubtitle, trackReading, seekReading } from "./read/text";

type Page = { title: string; text?: string; path?: string };
type Layout = "单页" | "双页" | "条漫";
function useChoice<T extends string>(key: string, values: readonly T[]) {
  const [value, setValue] = useState<T>(
    () => values.find((v) => v === localStorage.getItem(key)) ?? values[0],
  );
  return [
    value,
    (v: T) => {
      setValue(v);
      localStorage.setItem(key, v);
    },
  ] as const;
}

type ImageProps = {
  file: string;
  page: Page;
  password: string;
  onFailure: (reason: string) => void;
};
function ComicImage({ file, page, password, onFailure }: ImageProps) {
  const [url, setUrl] = useState("");
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let live = true;
    setUrl("");
    invoke<ArchiveEntryPreviewResult>("archive_preview_entry", {
      archivePath: file,
      entryPath: page.path,
      password: password || null,
      maxMb: 24,
      rangeOnly: true,
    })
      .then((data) => {
        if (live)
          setUrl(
            !data.truncated && data.data_uri?.startsWith("data:image/")
              ? data.data_uri
              : "error",
          );
      })
      .catch((error) => {
        if (live) {
          setUrl("error");
          onFailure(String(error));
        }
      });
    return () => {
      live = false;
    };
  }, [file, page, password, retry]);
  if (url === "error")
    return (
      <button
        onClick={(e) => {
          e.stopPropagation();
          setRetry(retry + 1);
        }}
      >
        本页未加载，重试
      </button>
    );
  return url ? (
    <img className="min-w-0 object-contain" src={url} alt={page.title} />
  ) : (
    <div aria-busy="true" />
  );
}

// Retain measured space outside the viewport without retaining decoded images.
function StripPage(props: ImageProps) {
  const el = useRef<HTMLDivElement>(null);
  const [near, setNear] = useState(false);
  useEffect(() => {
    const node = el.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      ([hit]) => {
        if (!hit.isIntersecting && node.offsetHeight)
          node.style.height = node.offsetHeight + "px";
        setNear(hit.isIntersecting);
      },
      { root: node.parentElement, rootMargin: "80% 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  return (
    <div
      ref={el}
      style={{ height: "85vh" }}
      onLoadCapture={(e) => {
        e.currentTarget.style.height = "auto";
      }}
    >
      {near && <ComicImage {...props} />}
    </div>
  );
}

export default function Reader({
  entry,
  close,
}: {
  entry: FsEntry;
  close: () => void;
}) {
  const comic = kindOf(entry.name) === "comic";
  const [cached, setCached] = useState(entry.offlinePath);
  const [needCopy, setNeedCopy] = useState(false);
  const [saving, setSaving] = useState(false);
  const file = cached ?? entry.full_path;
  const requireCopy = () => {
    setNeedCopy(true);
    setMessage("请先保存到本机");
  };
  const failedPage = (error: string) => {
    if (error.includes("ARCHIVE_NEEDS_COPY")) requireCopy();
    else if (/密码|加密|password/i.test(error)) {
      setLocked(true);
      setMessage("请检查密码");
    }
  };
  const saveCopy = async () => {
    setSaving(true);
    try {
      const id = await copy(entry, "save");
      if (!id) throw new Error();
      setCached(id);
      setNeedCopy(false);
    } catch {
      setMessage("保存失败，请检查连接和空间");
    } finally {
      setSaving(false);
    }
  };
  const [pages, setPages] = useState<Page[]>([]);
  const [message, setMessage] = useState("");
  const [locked, setLocked] = useState(false);
  const [password, setPassword] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [index, setIndex] = useState(0);
  const [layout, setLayout] = useChoice("pc.comic.layout", [
    "单页",
    "双页",
    "条漫",
  ] as const);
  const [direction, setDirection] = useChoice("pc.comic.direction", [
    "向左",
    "向右",
  ] as const);
  const [paper, setPaper] = useChoice("pc.reader.paper", [
    "跟随",
    "纸张",
    "夜间",
  ] as const);
  const [size, setSize] = useChoice("pc.reader.font", [
    "19",
    "16",
    "22",
    "25",
    "28",
  ] as const);
  const [line, setLine] = useChoice("pc.reader.line", [
    "1.6",
    "1.9",
    "2.2",
  ] as const);
  const [panel, setPanel] = useState<"目录" | "排版" | null>(null);
  const [chrome, setChrome] = useState(true);
  const body = useRef<HTMLDivElement>(null);
  const touch = useRef<{ x: number; y: number } | null>(null);
  const rtl = comic && direction === "向右";
  const step = comic && layout === "双页" ? 2 : 1;
  const strip = comic && layout === "条漫";
  const count = pages.length;
  const [fraction,setFraction] = useState(0);
  const tracking = useRef<ReturnType<typeof trackReading>|null>(null);
  const pendingSeek = useRef<number|null>(null);
  function seek(value:number) {
    if (comic) { jump(value); return; }
    const next=seekReading(value,count);
    if (next.index!==index) {
      pendingSeek.current=next.ratio;
      setIndex(next.index);
    } else if (body.current) {
      const el=body.current;
      el.scrollTop=next.ratio*Math.max(0,el.scrollHeight-el.clientHeight);
      tracking.current?.scroll();
    }
  }
  function turn(delta:number) {
    const el=body.current;
    if (!comic && el) {
      if (delta>0 ? el.scrollTop+el.clientHeight<el.scrollHeight-2 : el.scrollTop>2) {
        el.scrollBy({top:delta*el.clientHeight*.9,behavior:"smooth"});
        return;
      }
      if (delta<0 && index>0) pendingSeek.current=1;
    }
    go(delta);
  }
  const jump = (next: number) => {
    if (strip) body.current?.children[next]?.scrollIntoView({ block: "start" });
    setIndex(next);
  };
  const go = (delta: number) =>
    jump(Math.max(0, Math.min(count - 1, index + delta * step)));
  useEffect(() => {
    let live = true;
    setMessage("");
    setLocked(false);
    async function load() {
      if (!comic) return readBook(entry);
      if (!cached && /\.7z$/i.test(entry.name))
        throw new Error("ARCHIVE_NEEDS_COPY");
      const info = await invoke<ArchiveInspectResult>(
        "archive_inspect_entries",
        { fullPath: file, password: password || null, rangeOnly: true },
      );
      const files = info.entries.filter(
        (e) =>
          !e.is_dir &&
          /\.(jpe?g|png|webp|gif|bmp|avif)$/i.test(e.path) &&
          !/(^|\/)(__MACOSX|[.])/i.test(e.path),
      );
      if (!password && files.some((e) => e.encrypted)) throw new Error("密码");
      return files
        .sort((a, b) =>
          a.path.localeCompare(b.path, "zh-CN", { numeric: true }),
        )
        .map((e) => ({ title: e.name, path: e.path }));
    }
    load()
      .then(async (result) => {
        await ready;
        if (!live) return;
        if (!result.length) {
          setMessage(comic ? "未找到漫画图片" : "没有可读正文");
          return;
        }
        const last =
          entry.initialPage ??
          snapshot().get(entry.full_path)?.position.value ??
          1;
        setIndex(
          Math.max(0, Math.min(result.length - 1, Math.floor(last) - 1)),
        );
        setPages(result);
      })
      .catch((err) => {
        if (!live) return;
        if (String(err).includes("ARCHIVE_NEEDS_COPY")) {
          requireCopy();
          return;
        }
        setLocked(comic && /密码|加密|password|7z/i.test(String(err)));
        setMessage("无法打开，请检查文件或连接");
      });
    return () => {
      live = false;
    };
  }, [entry, comic, file, refresh, password, cached]);
  useEffect(() => {
    if (!strip || !count || message) return;
    const root = body.current;
    if (!root) return;
    const saved = snapshot().get(entry.full_path)?.position.value ?? 1;
    root.children[Math.max(0, Math.floor(saved) - 1)]?.scrollIntoView({
      block: "start",
    });
    let frame = 0;
    const check = () => {
      const y = root.getBoundingClientRect().top + root.clientHeight * 0.3;
      let lo = 0,
        hi = count - 1;
      while (lo < hi) {
        const mid = Math.floor((lo + hi) / 2);
        if (root.children[mid].getBoundingClientRect().bottom <= y)
          lo = mid + 1;
        else hi = mid;
      }
      setIndex(lo);
    };
    const scroll = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(check);
    };
    root.addEventListener("scroll", scroll);
    return () => {
      root.removeEventListener("scroll", scroll);
      cancelAnimationFrame(frame);
    };
  }, [entry, strip, count, message]);
  useLayoutEffect(() => {
    const root = body.current;
    if (!root || !count || message) return;
    if (comic) {
      if (!strip) root.scrollTop=0;
      recordPosition(entry,index+1,count);
      return;
    }
    const saved = snapshot().get(entry.full_path)?.position.value ?? 0;
    const same = Math.floor(saved) === index+1;
    const seekTo = pendingSeek.current;
    pendingSeek.current = null;
    const ratio = seekTo ?? (same ? saved%1 : 0);
    const save=(within:number)=>recordPosition(entry,index+1+Math.min(.999,within),count);
    const watch=trackReading(root,ratio,within=>setFraction((index+within)/count),save,window);
    tracking.current=watch;
    if (!same || seekTo!==null) save(ratio);
    const resize = new ResizeObserver(watch.layout);
    resize.observe(root);
    const article=root.querySelector("article");
    if (article) resize.observe(article);
    return () => {
      resize.disconnect();
      watch.dispose();
      tracking.current=null;
    };
  }, [entry, comic, count, index, strip, message]);
  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (e.key === "Escape") {
        if (panel) setPanel(null);
        else close();
      }
      if (!count || e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
      if (e.key === "ArrowRight") turn(rtl ? -1 : 1);
      if (e.key === "ArrowLeft") turn(rtl ? 1 : -1);
    }
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });
  const button = "cg-btn-secondary rounded-full px-3 py-1.5 text-xs";
  return (
    <section className="pc-reader" data-chrome={chrome} data-paper={paper} aria-label={entry.name}>
      <header className={chrome ? "" : "invisible"}>
        <button onClick={close} aria-label="返回">
          <ArrowLeft size={19} />
        </button>
        <span className="flex-1 truncate text-sm font-medium">
          {entry.name}
        </span>
        <button
          aria-label="目录"
          onClick={() => setPanel(panel === "目录" ? null : "目录")}
        >
          <List size={18} />
        </button>
        <button
          aria-label="排版"
          onClick={() => setPanel(panel === "排版" ? null : "排版")}
        >
          <Settings2 size={18} />
        </button>
      </header>
      {message && (
        <div className="m-auto text-center text-sm">
          {needCopy ? (
            <div>
              <p className="mb-3">{message}</p>
              <button className={button} disabled={saving} onClick={saveCopy}>
                {saving ? "正在保存" : "保存并打开"}
              </button>
            </div>
          ) : locked ? (
            <form
              onSubmit={(e) => {
                e.preventDefault();
                setPassword(String(new FormData(e.currentTarget).get("pass")));
                setRefresh(refresh + 1);
              }}
            >
              <input
                aria-label="压缩包密码"
                name="pass"
                type="password"
                placeholder="压缩包密码"
                className="cg-input rounded-xl p-2"
              />
              <button className={button}>打开</button>
            </form>
          ) : (
            <button onClick={() => setRefresh(refresh + 1)}>
              {message} · 重试
            </button>
          )}
        </div>
      )}
      {!message && (
        <div
          ref={body}
          className={comic ? "pc-comic" : "pc-prose"}
          data-strip={strip}
          onTouchStart={(e) => {
            const p = e.touches[0];
            touch.current =
              e.touches.length === 1 ? { x: p.clientX, y: p.clientY } : null;
          }}
          onTouchEnd={(e) => {
            const p = e.changedTouches[0];
            const from = touch.current;
            touch.current = null;
            if (
              !from ||
              Boolean(window.getSelection()?.toString()) ||
              !count ||
              Math.abs(from.y - p.clientY) > 55 ||
              Math.abs(from.x - p.clientX) < 65
            )
              return;
            turn(from.x > p.clientX !== rtl ? 1 : -1);
          }}
          onClick={(e) => {
            if (!count || window.getSelection()?.toString()) return;
            const x = e.clientX / window.innerWidth;
            if (x < 0.24 || x > 0.76) {
              const dir = x > 0.5 !== rtl ? 1 : -1;
              const el = e.currentTarget;
              if (
                !comic &&
                ((dir > 0 &&
                  el.scrollTop + el.clientHeight < el.scrollHeight - 4) ||
                  (dir < 0 && el.scrollTop > 1))
              ) {
                el.scrollBy({
                  top: dir * (el.clientHeight - 45),
                  behavior: "smooth",
                });
                return;
              }
              go(dir);
            } else setChrome(!chrome);
          }}
        >
          {strip ? (
            pages.map((p) => (
              <StripPage
                key={p.path}
                file={file}
                page={p}
                password={password}
                onFailure={failedPage}
              />
            ))
          ) : comic ? (
            (rtl
              ? [...pages.slice(index, index + step)].reverse()
              : pages.slice(index, index + step)
            ).map((p) => (
              <ComicImage
                key={p.path}
                file={file}
                page={p}
                password={password}
                onFailure={failedPage}
              />
            ))
          ) : (
            isSubtitle(entry.name) ? <SubtitleArticle key={entry.full_path+":"+index}
              entry={entry} page={index+1} pages={pages} size={Number(size)} line={String(line)} /> :
            <article style={{ fontSize: Number(size), lineHeight: line }}>
              {pages[index]?.text}
            </article>
          )}
        </div>
      )}
      <footer className={chrome ? "" : "invisible"}>
        <button
          disabled={index === 0 && (comic || fraction === 0)}
          onClick={() => turn(-1)}
          aria-label="上一页"
        >
          <ChevronLeft size={18} />
        </button>
        <input
          type="range"
          min={0}
          max={comic ? Math.max(0,count-1) : 1}
          step={comic ? 1 : .0001}
          value={comic ? index : fraction}
          aria-valuetext={comic ? undefined : Math.round(fraction*100)+"%"}
          aria-label="进度"
          onChange={(e) => seek(+e.target.value)}
        />
        <span className="text-xs tabular-nums">
          {comic ? (count ? index + 1 : 0)+" / "+count : Math.round(fraction*100)+"%"}
        </span>
        <button
          disabled={comic ? index + step >= count : fraction >= 1}
          onClick={() => turn(1)}
          aria-label="下一页"
        >
          <ChevronRight size={18} />
        </button>
      </footer>
      {panel && (
        <aside className="cg-card absolute top-14 right-4 z-10 max-h-[72vh] w-72 overflow-auto rounded-3xl bg-[var(--cg-surface-card-solid)] p-3 shadow-xl">
          {panel === "目录" ? (
            pages.map((p, j) => (
              <button
                key={j}
                className={
                  "block w-full truncate rounded-xl p-2.5 text-left text-sm " +
                  (j === index ? "cg-nav-active" : "")
                }
                onClick={() => {
                  jump(j);
                  setPanel(null);
                }}
              >
                {j + 1}　{p.title}
              </button>
            ))
          ) : (
            <div className="flex flex-wrap gap-2">
              {comic ? (
                <>
                  <CgSelect
                    aria-label="阅读模式"
                    value={layout}
                    wrapperClassName="min-w-[88px]"
                    className="rounded-full py-1.5 text-xs"
                    onChange={(e) => setLayout(e.target.value as Layout)}
                  >
                    {["单页", "双页", "条漫"].map((s) => (
                      <option key={s} value={s}>
                        {s}
                      </option>
                    ))}
                  </CgSelect>
                  <button
                    className={button}
                    onClick={() => setDirection(rtl ? "向左" : "向右")}
                  >
                    {direction}翻页
                  </button>
                  <button
                    className={button}
                    onClick={() => {
                      setPages([]);
                      setPassword("");
                      setRefresh(refresh + 1);
                    }}
                  >
                    重新打开
                  </button>
                </>
              ) : (
                <>
                  <button
                    className={button}
                    onClick={() =>
                      setSize(
                        (
                          {
                            "16": "19",
                            "19": "22",
                            "22": "25",
                            "25": "28",
                            "28": "16",
                          } as const
                        )[size],
                      )
                    }
                  >
                    字号 {size}
                  </button>
                  <button
                    className={button}
                    onClick={() =>
                      setLine(
                        line === "1.9" ? "2.2" : line === "2.2" ? "1.6" : "1.9",
                      )
                    }
                  >
                    行距 {line}
                  </button>
                </>
              )}
              <button
                className={button}
                onClick={() =>
                  setPaper(
                    paper === "跟随"
                      ? "纸张"
                      : paper === "纸张"
                        ? "夜间"
                        : "跟随",
                  )
                }
              >
                {paper}
              </button>
            </div>
          )}
        </aside>
      )}
    </section>
  );
}
