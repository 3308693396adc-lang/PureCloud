import type { Kind } from "./model";

export interface TitleCoverPalette {
  id: string;
  bgFrom: string;
  bgTo: string;
  spine: string;
  badgeBg: string;
  textColor: string;
  subColor: string;
}

export interface TitleCoverMeta {
  title: string;
  badge: string;
  palette: TitleCoverPalette;
  compact: boolean;
  fontSizePx: number;
}

const BOOK_EXT_RE =
  /\.(pdf|epub|txt|md|markdown|srt|vtt|ass|ssa|lrc|cbz|cbr|zip|rar|7z|mp4|mkv|mov|webm|avi|ts|m4v|flv|wmv|rmvb)$/i;

const TITLE_COVER_PALETTES: readonly TitleCoverPalette[] = [
  {
    id: "indigo",
    bgFrom: "#2B3A67",
    bgTo: "#182038",
    spine: "rgba(186, 206, 255, 0.28)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#F8FAFF",
    subColor: "rgba(226, 234, 255, 0.78)",
  },
  {
    id: "teal",
    bgFrom: "#1E4D5C",
    bgTo: "#122C36",
    spine: "rgba(165, 236, 245, 0.28)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#F4FDFF",
    subColor: "rgba(209, 244, 250, 0.78)",
  },
  {
    id: "forest",
    bgFrom: "#284B3B",
    bgTo: "#162B22",
    spine: "rgba(176, 238, 204, 0.26)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#F5FFF9",
    subColor: "rgba(213, 245, 227, 0.78)",
  },
  {
    id: "plum",
    bgFrom: "#4B2E59",
    bgTo: "#2B1836",
    spine: "rgba(232, 198, 252, 0.26)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#FDF7FF",
    subColor: "rgba(239, 217, 252, 0.78)",
  },
  {
    id: "amber",
    bgFrom: "#6B4226",
    bgTo: "#3B2212",
    spine: "rgba(255, 220, 178, 0.28)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#FFFBF5",
    subColor: "rgba(255, 232, 204, 0.8)",
  },
  {
    id: "slate",
    bgFrom: "#334155",
    bgTo: "#1E293B",
    spine: "rgba(203, 213, 225, 0.28)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#F8FAFC",
    subColor: "rgba(226, 232, 240, 0.78)",
  },
  {
    id: "crimson",
    bgFrom: "#5E2638",
    bgTo: "#35141F",
    spine: "rgba(255, 196, 214, 0.26)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#FFF7FA",
    subColor: "rgba(255, 218, 230, 0.78)",
  },
  {
    id: "bronze",
    bgFrom: "#4A3F35",
    bgTo: "#28221D",
    spine: "rgba(235, 222, 206, 0.26)",
    badgeBg: "rgba(255, 255, 255, 0.16)",
    textColor: "#FCFBF9",
    subColor: "rgba(235, 226, 216, 0.78)",
  },
];

function fnv1aHash(text: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

/** 去除常见书影音文件扩展名，得到用于初始封面展示的清晰书名/片名 */
export function extractCoverTitle(rawName: string): string {
  const trimmed = (rawName || "").trim();
  if (!trimmed) return "未命名";
  const withoutExt = trimmed.replace(BOOK_EXT_RE, "").trim();
  return withoutExt || trimmed;
}

/** 根据原始文件名与书库类型推断右下角格式角标 */
export function resolveCoverFormatBadge(
  rawName: string,
  kind: Kind | "series"
): string {
  if (kind === "series") return "剧集";
  const lower = (rawName || "").trim().toLowerCase();
  if (lower.endsWith(".pdf")) return "PDF";
  if (lower.endsWith(".epub")) return "EPUB";
  if (lower.endsWith(".txt")) return "TXT";
  if (/\.(srt|vtt|ass|ssa|lrc)$/i.test(lower)) return "字幕";
  if (kind === "pdf") return "PDF";
  if (kind === "novel") return "小说";
  if (kind === "comic") return "漫画";
  return "视频";
}

/**
 * 为尚未生成封面或刚导入的小说、PDF、漫画、视频、剧集生成稳定的「书名初始封面」样式元数据：
 * - 同名书目跨端颜色与排版保持稳定；
 * - 按书名长度自动计算易读字号，避免被卡片圆角或左上角网盘图标遮挡。
 */
export function resolveTitleCoverMeta(
  rawName: string,
  kind: Kind | "series",
  row = false
): TitleCoverMeta {
  const title = extractCoverTitle(rawName);
  const badge = resolveCoverFormatBadge(rawName, kind);
  const hash = fnv1aHash(`${kind}:${title.toLowerCase()}`);
  const palette = TITLE_COVER_PALETTES[hash % TITLE_COVER_PALETTES.length];
  const charCount = Array.from(title).length;

  let fontSizePx: number;
  if (row) {
    fontSizePx = charCount <= 6 ? 12 : 10.5;
  } else if (charCount <= 6) {
    fontSizePx = 18;
  } else if (charCount <= 12) {
    fontSizePx = 16;
  } else if (charCount <= 20) {
    fontSizePx = 14;
  } else {
    fontSizePx = 12.5;
  }

  return {
    title,
    badge,
    palette,
    compact: row,
    fontSizePx,
  };
}
