export interface InkPreset {
  id: string;
  name: string;
  shortName: string;
  hex: string;
}

export const DEFAULT_INK_COLOR = "#09090B";

export const INK_STORAGE_KEY = "cg_ink_color";

/**
 * 「设置 -> 外观设置」全局主色 / 文字图标颜色替换预设（固定纯白亮色基底）
 */
export const INK_PRESETS: readonly InkPreset[] = [
  { id: "obsidian", name: "纯正曜石黑", shortName: "纯正曜石黑", hex: "#09090B" },
  { id: "titanium", name: "深空钛灰", shortName: "深空钛灰", hex: "#3A3A3C" },
  { id: "klein", name: "克莱因蓝", shortName: "克莱因蓝", hex: "#0047AB" },
  { id: "pine", name: "松石墨绿", shortName: "松石墨绿", hex: "#0F5132" },
  { id: "burgundy", name: "勃艮第酒红", shortName: "勃艮第酒红", hex: "#721C24" },
  { id: "royal", name: "皇家暗紫", shortName: "皇家暗紫", hex: "#4A148C" },
] as const;

export interface ComputedInkPalette {
  /** 用户输入的标准化 HEX (#RRGGBB) */
  inputHex: string;
  /** 经过白底可读性保护后的生效主色 HEX (#RRGGBB) */
  effectiveHex: string;
  /** 是否因所选颜色在白底上过浅而触发了自动加深保护 */
  autoAdjusted: boolean;
  /** 与纯净白底 (#FFFFFF) 的 WCAG 2.1 对比度 */
  contrastOnWhite: number;
  /** 空格分隔的 RGB 通道字符串，用于 `rgb(var(--cg-ink-rgb) / <alpha>)` */
  inkRgb: string;
}

/** 严格校验并标准化 HEX 色值，非法输入返回 null */
export function parseHexStrict(raw: string): string | null {
  const cleaned = raw.trim().replace(/^#/, "");
  if (/^[0-9a-fA-F]{6}$/.test(cleaned)) {
    return `#${cleaned.toUpperCase()}`;
  }
  if (/^[0-9a-fA-F]{3}$/.test(cleaned)) {
    const expanded = cleaned
      .split("")
      .map((c) => c + c)
      .join("")
      .toUpperCase();
    return `#${expanded}`;
  }
  return null;
}

export function normalizeHexOrFallback(raw?: string | null): string {
  if (!raw) return DEFAULT_INK_COLOR;
  return parseHexStrict(raw) ?? DEFAULT_INK_COLOR;
}

function hexToRgb(hex: string): [number, number, number] {
  const norm = normalizeHexOrFallback(hex).slice(1);
  const r = parseInt(norm.slice(0, 2), 16);
  const g = parseInt(norm.slice(2, 4), 16);
  const b = parseInt(norm.slice(4, 6), 16);
  return [r, g, b];
}

function rgbToHex(r: number, g: number, b: number): string {
  const clamp = (v: number) => Math.max(0, Math.min(255, Math.round(v)));
  return (
    "#" +
    [clamp(r), clamp(g), clamp(b)]
      .map((v) => v.toString(16).padStart(2, "0").toUpperCase())
      .join("")
  );
}

/** 计算 WCAG 2.1 相对亮度 (0.0 ~ 1.0) */
export function getRelativeLuminance(r: number, g: number, b: number): number {
  const toLinear = (c: number) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

/** 计算在纯白亮色基底 (#FFFFFF, L = 1.0) 上的对比度 */
export function getContrastOnWhite(r: number, g: number, b: number): number {
  const lum = getRelativeLuminance(r, g, b);
  return 1.05 / (lum + 0.05);
}

function rgbToHsl(r: number, g: number, b: number): [number, number, number] {
  const rn = r / 255;
  const gn = g / 255;
  const bn = b / 255;
  const max = Math.max(rn, gn, bn);
  const min = Math.min(rn, gn, bn);
  const l = (max + min) / 2;
  if (max === min) return [0, 0, l];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h = 0;
  if (max === rn) {
    h = (gn - bn) / d + (gn < bn ? 6 : 0);
  } else if (max === gn) {
    h = (bn - rn) / d + 2;
  } else {
    h = (rn - gn) / d + 4;
  }
  return [h / 6, s, l];
}

function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  if (s === 0) {
    const gray = Math.round(l * 255);
    return [gray, gray, gray];
  }
  const hue2rgb = (p: number, q: number, t: number) => {
    let tt = t;
    if (tt < 0) tt += 1;
    if (tt > 1) tt -= 1;
    if (tt < 1 / 6) return p + (q - p) * 6 * tt;
    if (tt < 1 / 2) return q;
    if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6;
    return p;
  };
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  const p = 2 * l - q;
  return [
    Math.round(hue2rgb(p, q, h + 1 / 3) * 255),
    Math.round(hue2rgb(p, q, h) * 255),
    Math.round(hue2rgb(p, q, h - 1 / 3) * 255),
  ];
}

/**
 * 保留用户自选色相与饱和度，当颜色在纯白背景上过浅时平滑加深，确保文字、图标与 60% 次级说明文字清晰锐利
 */
function ensureReadableInkOnWhite(
  r: number,
  g: number,
  b: number,
  maxLuminance: number
): [number, number, number] {
  if (getRelativeLuminance(r, g, b) <= maxLuminance) {
    return [r, g, b];
  }
  const [h, s, origL] = rgbToHsl(r, g, b);
  let low = 0;
  let high = origL;
  let best: [number, number, number] = [9, 9, 11];
  for (let i = 0; i < 18; i++) {
    const mid = (low + high) / 2;
    const candidate = hslToRgb(h, Math.min(0.95, s), mid);
    if (getRelativeLuminance(candidate[0], candidate[1], candidate[2]) <= maxLuminance) {
      best = candidate;
      low = mid;
    } else {
      high = mid;
    }
  }
  return best;
}

/**
 * 根据输入 HEX 计算纯白基底上的全局主色（Ink / Accent Color）及衍生透明度通道
 */
export function computeAccessibleInkPalette(rawHex: string): ComputedInkPalette {
  const inputHex = normalizeHexOrFallback(rawHex);
  const [ir, ig, ib] = hexToRgb(inputHex);

  // 允许最高相对亮度 0.25（对比度 >= 3.5:1；6 款内置预设色相对亮度均 <= 0.062，对比度 >= 9.3:1，100% 原色直出）
  const MAX_INK_LUM = 0.25;
  const origLum = getRelativeLuminance(ir, ig, ib);
  const autoAdjusted = origLum > MAX_INK_LUM;

  const [r, g, b] = autoAdjusted
    ? ensureReadableInkOnWhite(ir, ig, ib, 0.19)
    : [ir, ig, ib];

  const effectiveHex = rgbToHex(r, g, b);
  const contrastOnWhite = Number(getContrastOnWhite(r, g, b).toFixed(1));

  return {
    inputHex,
    effectiveHex,
    autoAdjusted,
    contrastOnWhite,
    inkRgb: `${r} ${g} ${b}`,
  };
}

export function getCachedInkColor(): string {
  if (typeof window === "undefined") return DEFAULT_INK_COLOR;
  try {
    const saved = window.localStorage.getItem(INK_STORAGE_KEY);
    return normalizeHexOrFallback(saved);
  } catch {
    return DEFAULT_INK_COLOR;
  }
}

/**
 * 将全局主色（文字、图标、强调元素及衍生透明度层级）实时注入 `:root` CSS 变量并持久化缓存
 */
export function applyInkColor(rawHex: string): ComputedInkPalette {
  const palette = computeAccessibleInkPalette(rawHex);

  if (typeof document !== "undefined") {
    const root = document.documentElement;
    root.style.setProperty("--cg-ink", palette.effectiveHex);
    root.style.setProperty("--cg-ink-rgb", palette.inkRgb);
    root.style.setProperty("--cg-on-ink", "#FFFFFF");
  }

  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(INK_STORAGE_KEY, palette.inputHex);
    } catch {
      // ignore storage quota errors
    }
  }

  return palette;
}
