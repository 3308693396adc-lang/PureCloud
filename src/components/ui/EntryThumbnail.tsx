import { memo, useEffect, useState } from "react";
import { Play } from "lucide-react";
import type { FsEntry } from "../../types/cloud";
import { FileTypeGlyph } from "./FileTypeIcon";

interface EntryThumbnailProps {
  entry: FsEntry;
  isMountRoot?: boolean;
  mode: "row" | "grid";
  overridePoster?: string | null;
  playbackProgressPct?: number | null;
  /** 列表模式下更醒目的圆角文档/视频封面框（如首页最近文件） */
  sizeClassName?: string;
}

const IMAGE_INLINE_FALLBACK_MAX_BYTES = 15 * 1024 * 1024;

/**
 * 零碎图、零乱码媒体缩略图展示器：
 * - 先在底层渲染精致矢量 FileTypeGlyph；
 * - 仅当 <img> 真实解码出 naturalWidth > 0 后平滑淡入；
 * - alt 严格留空，彻底根除加载失败时文字/文件名挤破图标框变成“乱码”的现象；
 * - 支持优先展示视频上次退出帧画面或 PDF 首页缩略图 (overridePoster) 与播放进度细线。
 */
export const EntryThumbnail = memo(function EntryThumbnail({
  entry,
  isMountRoot = false,
  mode,
  overridePoster,
  playbackProgressPct,
  sizeClassName,
}: EntryThumbnailProps) {
  const candidateSrc = !entry.is_dir
    ? overridePoster ||
      entry.thumb ||
      (entry.category === "image" &&
      entry.size > 0 &&
      entry.size <= IMAGE_INLINE_FALLBACK_MAX_BYTES
        ? entry.stream_url
        : "")
    : "";

  const [loadedSrc, setLoadedSrc] = useState<string>("");
  const [failedSrc, setFailedSrc] = useState<string>("");

  useEffect(() => {
    setFailedSrc("");
  }, [candidateSrc]);

  const showImg = Boolean(candidateSrc) && failedSrc !== candidateSrc;
  const isLoaded = showImg && loadedSrc === candidateSrc;
  const pct =
    typeof playbackProgressPct === "number" && Number.isFinite(playbackProgressPct)
      ? Math.max(0, Math.min(100, playbackProgressPct))
      : 0;
  const isVideo = !entry.is_dir && entry.category === "video";

  if (mode === "grid") {
    return (
      <div className="relative flex h-full w-full items-center justify-center overflow-hidden">
        <FileTypeGlyph entry={entry} isMountRoot={isMountRoot} size="grid" />
        {showImg && (
          <img
            src={candidateSrc}
            alt=""
            loading="lazy"
            decoding="async"
            onLoad={(e) => {
              if (
                e.currentTarget.naturalWidth > 0 &&
                e.currentTarget.naturalHeight > 0
              ) {
                setLoadedSrc(candidateSrc);
              } else {
                setFailedSrc(candidateSrc);
              }
            }}
            onError={() => setFailedSrc(candidateSrc)}
            className={`absolute inset-0 h-full w-full object-cover transition-opacity duration-150 group-hover:scale-[1.03] ${
              isLoaded ? "opacity-100" : "opacity-0"
            }`}
          />
        )}
        {isVideo && isLoaded && (
          <span className="pointer-events-none absolute right-2 bottom-2 flex h-6 w-6 items-center justify-center rounded-full bg-black/60 text-white ring-1 ring-white/25">
            <Play className="ml-0.5 h-3 w-3 fill-current" />
          </span>
        )}
        {isVideo && pct > 0 && pct < 99 && (
          <span className="pointer-events-none absolute inset-x-0 bottom-0 h-[3px] bg-black/20">
            <span
              style={{ width: `${pct}%`, backgroundColor: "var(--cg-ink)" }}
              className="block h-full"
            />
          </span>
        )}
      </div>
    );
  }

  const isPdfOrDoc =
    !entry.is_dir &&
    (entry.category === "document" || entry.name.toLowerCase().endsWith(".pdf"));

  return (
    <div
      className={`relative flex ${
        sizeClassName || "h-9.5 w-9.5"
      } shrink-0 items-center justify-center overflow-hidden ${
        showImg && isLoaded
          ? "rounded-xl border border-slate-900/[0.08] bg-white shadow-2xs"
          : ""
      }`}
    >
      <FileTypeGlyph entry={entry} isMountRoot={isMountRoot} size="row" />
      {showImg && (
        <img
          src={candidateSrc}
          alt=""
          loading="lazy"
          decoding="async"
          onLoad={(e) => {
            if (
              e.currentTarget.naturalWidth > 0 &&
              e.currentTarget.naturalHeight > 0
            ) {
              setLoadedSrc(candidateSrc);
            } else {
              setFailedSrc(candidateSrc);
            }
          }}
          onError={() => setFailedSrc(candidateSrc)}
          className={`absolute inset-0 h-full w-full rounded-xl ${
            isPdfOrDoc ? "object-cover object-top" : "object-cover"
          } transition-opacity duration-150 ${
            isLoaded ? "opacity-100" : "opacity-0"
          }`}
        />
      )}
      {isVideo && isLoaded && (
        <span className="pointer-events-none absolute right-0.5 bottom-0.5 flex h-4 w-4 items-center justify-center rounded-full bg-black/65 text-white">
          <Play className="ml-0.2 h-2 w-2 fill-current" />
        </span>
      )}
      {isVideo && pct > 0 && pct < 99 && (
        <span className="pointer-events-none absolute inset-x-0 bottom-0 h-[2.5px] bg-black/20">
          <span
            style={{ width: `${pct}%`, backgroundColor: "var(--cg-ink)" }}
            className="block h-full rounded-r-full"
          />
        </span>
      )}
    </div>
  );
});
