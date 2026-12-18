import { useEffect, useState } from "react";
import { syncAndroidThemeMode } from "./androidBridge";

export type ThemeMode = "light" | "dark";

export interface InkPreset {
  id: string;
  name: string;
  shortName: string;
  hex: string;
}

export const DEFAULT_INK_COLOR = "#09090B";
export const DEFAULT_THEME_MODE: ThemeMode = "light";

export const INK_STORAGE_KEY = "cg_ink_color";
export const THEME_MODE_STORAGE_KEY = "cg_theme_mode";
const THEME_EVENT_NAME = "cg-theme-changed";

let cachedInkHexMem: string | null = null;
let cachedThemeModeMem: ThemeMode | null = null;
let hasAppliedInitialTheme = false;
let themeSwitchRaf1 = 0;
let themeSwitchRaf2 = 0;
let themeSwitchFallbackTimer = 0;

const paletteCache = new Map<string, ComputedInkPalette>();
const tokensCache = new Map<string, PureThemeTokens>();

/** 供渲染器与动画组件判断当前是否处于主题切换瞬态（瞬态期跳过非必要 DOM 快照捕获） */
export function isThemeSwitchingTransient(): boolean {
  if (typeof document === "undefined") return false;
  return document.documentElement.dataset.themeSwitching === "true";
}

function clearThemeSwitchMarkers(): void {
  if (typeof window !== "undefined") {
    if (themeSwitchRaf1) {
      window.cancelAnimationFrame(themeSwitchRaf1);
      themeSwitchRaf1 = 0;
    }
    if (themeSwitchRaf2) {
      window.cancelAnimationFrame(themeSwitchRaf2);
      themeSwitchRaf2 = 0;
    }
    if (themeSwitchFallbackTimer) {
      window.clearTimeout(themeSwitchFallbackTimer);
      themeSwitchFallbackTimer = 0;
    }
  }
  if (typeof document !== "undefined") {
    delete document.documentElement.dataset.themeSwitching;
  }
}

/**
 * 在切换深浅色或主题强调色的瞬态，临时挂起全树非合成器过渡（color / background-color / border / box-shadow），
 * 确保数百个卡片与列表项在单帧内零重绘风暴完成变色，仅保留胶囊滑块自身 GPU transform 丝滑动画。
 */
function withInstantThemeSwitch(mutate: () => void): void {
  if (typeof document === "undefined" || typeof window === "undefined") {
    mutate();
    return;
  }
  const root = document.documentElement;
  if (!hasAppliedInitialTheme) {
    mutate();
    hasAppliedInitialTheme = true;
    return;
  }

  clearThemeSwitchMarkers();
  root.dataset.themeSwitching = "true";
  mutate();

  const release = () => {
    clearThemeSwitchMarkers();
  };

  themeSwitchRaf1 = window.requestAnimationFrame(() => {
    themeSwitchRaf1 = 0;
    themeSwitchRaf2 = window.requestAnimationFrame(() => {
      themeSwitchRaf2 = 0;
      release();
    });
  });
  themeSwitchFallbackTimer = window.setTimeout(release, 120);
}

/**
 * Pure Series 主题色预设：保持简洁直观的纯色命名
 */
export const INK_PRESETS: readonly InkPreset[] = [
  { id: "obsidian", name: "黑色", shortName: "黑色", hex: "#09090B" },
  { id: "glacier", name: "蓝色", shortName: "蓝色", hex: "#2563EB" },
  { id: "aurora", name: "青色", shortName: "青色", hex: "#0284C7" },
  { id: "lavender", name: "紫色", shortName: "紫色", hex: "#6366F1" },
  { id: "emerald", name: "绿色", shortName: "绿色", hex: "#10B981" },
  { id: "amber", name: "橙色", shortName: "橙色", hex: "#F59E0B" },
] as const;

export type RgbTuple = readonly [number, number, number];

export interface ComputedInkPalette {
  /** 用户输入的标准化 HEX (#RRGGBB) */
  inputHex: string;
  /** 经过可读性保护后的浅色生效主色 HEX (#RRGGBB) */
  effectiveHex: string;
  /** 是否因所选颜色过浅而触发了自动调整保护 */
  autoAdjusted: boolean;
  /** 与纯净白底 (#FFFFFF) 的 WCAG 2.1 对比度 */
  contrastOnWhite: number;
  /** 空格分隔的 RGB 通道字符串 */
  inkRgb: string;
}

export interface PureThemeTokens {
  inputHex: string;
  mode: ThemeMode;
  isNeutral: boolean;
  isObsidian: boolean;
  autoAdjustedLight: boolean;
  accentHex: string;
  accentRgb: string;
  accentTextHex: string;
  accentTextRgb: string;
  onAccentHex: string;
  canvasTopHex: string;
  canvasMidHex: string;
  canvasBottomHex: string;
  auroraAHex: string;
  auroraARgb: string;
  auroraBHex: string;
  auroraBRgb: string;
  auroraCHex: string;
  auroraCRgb: string;
  auroraABg: string;
  auroraBBg: string;
  auroraCBg: string;
  surfaceCardTopHex: string;
  surfaceCardBottomHex: string;
  surfacePanelTopHex: string;
  surfacePanelBottomHex: string;
  surfaceElevatedTopHex: string;
  surfaceElevatedBottomHex: string;
  surfacePillTopHex: string;
  surfacePillBottomHex: string;
  wellBgHex: string;
  slotTrackTintHex: string;
  slotThumbHex: string;
  borderRgb: string;
  refractRgb: string;
  refractHex: string;
  shadowRgb: string;
  iconTrayBgHex: string;
  selectedFillHex: string;
  textPrimaryHex: string;
  textSecondaryHex: string;
  textMutedHex: string;
}

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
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

export function isPresetInkColor(raw?: string | null): boolean {
  const norm = parseHexStrict(raw ?? "");
  if (!norm) return false;
  return INK_PRESETS.some((p) => p.hex.toUpperCase() === norm);
}

function hexToRgb(hex: string): [number, number, number] {
  const norm = normalizeHexOrFallback(hex).slice(1);
  const r = parseInt(norm.slice(0, 2), 16);
  const g = parseInt(norm.slice(2, 4), 16);
  const b = parseInt(norm.slice(4, 6), 16);
  return [r, g, b];
}

function rgbToHex(r: number, g: number, b: number): string {
  const ch = (v: number) => clamp(Math.round(v), 0, 255);
  return (
    "#" +
    [ch(r), ch(g), ch(b)]
      .map((v) => v.toString(16).padStart(2, "0").toUpperCase())
      .join("")
  );
}

function rgbToSpaced(rgb: RgbTuple): string {
  return `${clamp(Math.round(rgb[0]), 0, 255)} ${clamp(Math.round(rgb[1]), 0, 255)} ${clamp(Math.round(rgb[2]), 0, 255)}`;
}

function rgbToComma(rgb: RgbTuple): string {
  return `${clamp(Math.round(rgb[0]), 0, 255)}, ${clamp(Math.round(rgb[1]), 0, 255)}, ${clamp(Math.round(rgb[2]), 0, 255)}`;
}

function mixRgb(a: RgbTuple, b: RgbTuple, t: number): [number, number, number] {
  const k = clamp(t, 0, 1);
  return [
    Math.round(a[0] * (1 - k) + b[0] * k),
    Math.round(a[1] * (1 - k) + b[1] * k),
    Math.round(a[2] * (1 - k) + b[2] * k),
  ];
}

/** 计算 WCAG 2.1 相对亮度 (0.0 ~ 1.0) */
export function getRelativeLuminance(r: number, g: number, b: number): number {
  const toLinear = (c: number) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

/** 计算两色 WCAG 2.1 对比度 (1.0 ~ 21.0) */
export function getContrastRatio(hexA: string, hexB: string): number {
  const [ar, ag, ab] = hexToRgb(hexA);
  const [br, bg, bb] = hexToRgb(hexB);
  const l1 = getRelativeLuminance(ar, ag, ab);
  const l2 = getRelativeLuminance(br, bg, bb);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function contrastRgb(a: RgbTuple, b: RgbTuple): number {
  const l1 = getRelativeLuminance(a[0], a[1], a[2]);
  const l2 = getRelativeLuminance(b[0], b[1], b[2]);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

/** 计算在纯白亮色基底 (#FFFFFF, L = 1.0) 上的对比度 */
export function getContrastOnWhite(r: number, g: number, b: number): number {
  const lum = getRelativeLuminance(r, g, b);
  return 1.05 / (lum + 0.05);
}

/** 标准 sRGB -> HSL（色相角度 H ∈ [0, 360)，S/L ∈ [0, 1]） */
function rgbToHslDeg(r: number, g: number, b: number): [number, number, number] {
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
  return [(((h * 60) % 360) + 360) % 360, s, l];
}

/** 标准 HSL -> sRGB（H 角度制，与 Flutter HSLColor 完全数学等价） */
function hslDegToRgb(hDeg: number, s: number, l: number): [number, number, number] {
  const h = (((hDeg % 360) + 360) % 360) / 360;
  if (s <= 0) {
    const gray = Math.round(clamp(l, 0, 1) * 255);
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
    Math.round(clamp(hue2rgb(p, q, h + 1 / 3), 0, 1) * 255),
    Math.round(clamp(hue2rgb(p, q, h), 0, 1) * 255),
    Math.round(clamp(hue2rgb(p, q, h - 1 / 3), 0, 1) * 255),
  ];
}

function ensureMaxLuminance(
  rgb: RgbTuple,
  maxLuminance: number
): [number, number, number] {
  if (getRelativeLuminance(rgb[0], rgb[1], rgb[2]) <= maxLuminance) {
    return [rgb[0], rgb[1], rgb[2]];
  }
  const [h, s, origL] = rgbToHslDeg(rgb[0], rgb[1], rgb[2]);
  let low = 0;
  let high = origL;
  let best: [number, number, number] = [24, 32, 50];
  const sat = Math.min(0.95, s);
  for (let i = 0; i < 18; i++) {
    const mid = (low + high) / 2;
    const candidate = hslDegToRgb(h, sat, mid);
    if (getRelativeLuminance(candidate[0], candidate[1], candidate[2]) <= maxLuminance) {
      best = candidate;
      low = mid;
    } else {
      high = mid;
    }
  }
  return best;
}

function ensureMinLuminance(
  rgb: RgbTuple,
  minLuminance: number,
  isNeutral: boolean
): [number, number, number] {
  if (getRelativeLuminance(rgb[0], rgb[1], rgb[2]) >= minLuminance) {
    return [rgb[0], rgb[1], rgb[2]];
  }
  const [h, s, origL] = rgbToHslDeg(rgb[0], rgb[1], rgb[2]);
  let low = origL;
  let high = 0.9;
  let best: [number, number, number] = [226, 232, 240];
  const sat = isNeutral ? Math.min(0.08, s) : clamp(s, 0.48, 0.9);
  for (let i = 0; i < 18; i++) {
    const mid = (low + high) / 2;
    const candidate = hslDegToRgb(h, sat, mid);
    if (getRelativeLuminance(candidate[0], candidate[1], candidate[2]) >= minLuminance) {
      best = candidate;
      high = mid;
    } else {
      low = mid;
    }
  }
  return best;
}

function pickOnAccentRgb(bgRgb: RgbTuple): [number, number, number] {
  const white: RgbTuple = [255, 255, 255];
  const dark: RgbTuple = [11, 16, 27]; // #0B101B
  const cWhite = contrastRgb(white, bgRgb);
  if (cWhite >= 4.0) return [255, 255, 255];
  const cDark = contrastRgb(dark, bgRgb);
  return cWhite >= cDark ? [255, 255, 255] : [11, 16, 27];
}

/**
 * Pure Series 四端唯一权威全局主题色派生引擎
 * 严格遵循 docs/PURE_SERIES_THEME_AND_APPEARANCE_SPEC.md §4.1~§4.7，与 Flutter 三端数学等价
 */
export function derivePureThemeTokens(
  rawHex: string,
  mode: ThemeMode
): PureThemeTokens {
  const inputHex = normalizeHexOrFallback(rawHex);
  const cacheKey = `${mode}:${inputHex}`;
  const hit = tokensCache.get(cacheKey);
  if (hit) return hit;

  const inputRgb = hexToRgb(inputHex);
  const [h, s] = rgbToHslDeg(inputRgb[0], inputRgb[1], inputRgb[2]);
  const origLum = getRelativeLuminance(inputRgb[0], inputRgb[1], inputRgb[2]);
  const chroma = (Math.max(...inputRgb) - Math.min(...inputRgb)) / 255;

  const isNeutral = chroma <= 0.085 || s < 0.12;
  const isObsidian =
    inputHex === DEFAULT_INK_COLOR || (isNeutral && origLum < 0.03);

  // 1) 主强调色、文本强调色与按钮前景
  const autoAdjustedLight = !isObsidian && origLum > 0.45;
  const lightAccent: RgbTuple = isObsidian
    ? [20, 25, 35] // #141923
    : autoAdjustedLight
      ? ensureMaxLuminance(inputRgb, 0.36)
      : inputRgb;
  const lightAccentText: RgbTuple = isObsidian
    ? [20, 25, 35]
    : ensureMaxLuminance(lightAccent, 0.125);

  const darkAccent: RgbTuple = isObsidian
    ? [241, 245, 255] // #F1F5FF
    : ensureMinLuminance(inputRgb, 0.3, isNeutral);
  const darkAccentText: RgbTuple = isObsidian
    ? [241, 245, 255]
    : ensureMinLuminance(inputRgb, 0.48, isNeutral);

  const accent = mode === "dark" ? darkAccent : lightAccent;
  const accentText = mode === "dark" ? darkAccentText : lightAccentText;
  const onAccent = pickOnAccentRgb(accent);

  // 2) 三点极光色相与环境饱和度
  const sEnv = isNeutral ? 0.06 : clamp(s, 0.56, 0.92);
  const hueA = isNeutral ? 218 : h;
  const hueB = isNeutral ? 226 : (h + 26) % 360;
  const hueC = isNeutral ? 204 : (h + 336) % 360;

  let tokens: PureThemeTokens;

  if (mode === "light") {
    const canvasTop = isNeutral
      ? hslDegToRgb(218, 0.09, 0.895)
      : hslDegToRgb(hueA, clamp(sEnv * 0.86, 0.58, 0.84), 0.86);
    const canvasMid = isNeutral
      ? hslDegToRgb(218, 0.08, 0.928)
      : hslDegToRgb(hueA, clamp(sEnv * 0.8, 0.52, 0.78), 0.9);
    const canvasBottom = isNeutral
      ? hslDegToRgb(214, 0.07, 0.952)
      : hslDegToRgb(hueC, clamp(sEnv * 0.72, 0.46, 0.74), 0.93);

    const auroraA = isNeutral
      ? hslDegToRgb(218, 0.1, 0.8)
      : hslDegToRgb(hueA, clamp(sEnv * 0.94, 0.68, 0.94), 0.72);
    const auroraB = isNeutral
      ? hslDegToRgb(228, 0.08, 0.84)
      : hslDegToRgb(hueB, clamp(sEnv * 0.84, 0.58, 0.86), 0.76);
    const auroraC = isNeutral
      ? hslDegToRgb(205, 0.09, 0.83)
      : hslDegToRgb(hueC, clamp(sEnv * 0.88, 0.62, 0.88), 0.75);

    const tintSeed = isNeutral
      ? hslDegToRgb(218, 0.09, 0.54)
      : hslDegToRgb(hueA, clamp(sEnv * 0.88, 0.58, 0.88), 0.52);

    const white: RgbTuple = [255, 255, 255];
    const surfaceCardTop = mixRgb(white, tintSeed, isNeutral ? 0.012 : 0.115);
    const surfaceCardBottom = mixRgb(white, tintSeed, isNeutral ? 0.042 : 0.125);
    const surfacePanelTop = mixRgb(white, tintSeed, isNeutral ? 0.022 : 0.145);
    const surfacePanelBottom = mixRgb(white, tintSeed, isNeutral ? 0.055 : 0.245);
    const surfaceElevatedTop = mixRgb(white, tintSeed, isNeutral ? 0.008 : 0.03);
    const surfaceElevatedBottom = mixRgb(white, tintSeed, isNeutral ? 0.034 : 0.095);
    const surfacePillTop: RgbTuple = white;
    const surfacePillBottom = mixRgb(white, tintSeed, isNeutral ? 0.036 : 0.095);
    const wellBg = mixRgb(white, tintSeed, isNeutral ? 0.075 : 0.175);
    const slotTrackTint = mixRgb(white, tintSeed, isNeutral ? 0.13 : 0.3);
    const slotThumb = mixRgb(white, tintSeed, isNeutral ? 0 : 0.015);

    const borderRgb: RgbTuple = isNeutral ? [118, 126, 140] : tintSeed;
    const refractRgb = isNeutral
      ? hslDegToRgb(218, 0.11, 0.78)
      : hslDegToRgb(hueA, clamp(sEnv * 0.88, 0.6, 0.88), 0.7);
    const shadowRgb: RgbTuple = isNeutral
      ? [64, 72, 86]
      : hslDegToRgb(hueA, clamp(sEnv * 0.68, 0.44, 0.7), 0.45);
    const iconTrayBg = mixRgb(white, tintSeed, isNeutral ? 0.08 : 0.165);
    const selectedFill = mixRgb(white, tintSeed, isNeutral ? 0.065 : 0.225);
    const textPrimary: RgbTuple = isNeutral ? [24, 32, 50] : mixRgb([24, 32, 50], accentText, 0.45);
    const textSecondary: RgbTuple = isNeutral
      ? [96, 104, 118]
      : mixRgb([94, 106, 126], shadowRgb, 0.22);
    const textMuted: RgbTuple = isNeutral
      ? [138, 146, 160]
      : mixRgb([138, 150, 170], shadowRgb, 0.18);

    const a1 = isNeutral ? 0.38 : 0.58;
    const a2 = isNeutral ? 0.14 : 0.24;
    const b1 = isNeutral ? 0.3 : 0.46;
    const b2 = isNeutral ? 0.11 : 0.18;
    const c1 = isNeutral ? 0.3 : 0.48;
    const c2 = isNeutral ? 0.1 : 0.18;

    tokens = {
      inputHex,
      mode,
      isNeutral,
      isObsidian,
      autoAdjustedLight,
      accentHex: rgbToHex(accent[0], accent[1], accent[2]),
      accentRgb: rgbToSpaced(accent),
      accentTextHex: rgbToHex(accentText[0], accentText[1], accentText[2]),
      accentTextRgb: rgbToSpaced(accentText),
      onAccentHex: rgbToHex(onAccent[0], onAccent[1], onAccent[2]),
      canvasTopHex: rgbToHex(canvasTop[0], canvasTop[1], canvasTop[2]),
      canvasMidHex: rgbToHex(canvasMid[0], canvasMid[1], canvasMid[2]),
      canvasBottomHex: rgbToHex(canvasBottom[0], canvasBottom[1], canvasBottom[2]),
      auroraAHex: rgbToHex(auroraA[0], auroraA[1], auroraA[2]),
      auroraARgb: rgbToSpaced(auroraA),
      auroraBHex: rgbToHex(auroraB[0], auroraB[1], auroraB[2]),
      auroraBRgb: rgbToSpaced(auroraB),
      auroraCHex: rgbToHex(auroraC[0], auroraC[1], auroraC[2]),
      auroraCRgb: rgbToSpaced(auroraC),
      auroraABg: `radial-gradient(66% 54% at 12% 8%, rgba(${rgbToComma(auroraA)}, ${a1}) 0%, rgba(${rgbToComma(auroraA)}, ${a2}) 45%, rgba(${rgbToComma(canvasTop)}, 0) 78%)`,
      auroraBBg: `radial-gradient(62% 50% at 88% 12%, rgba(${rgbToComma(auroraB)}, ${b1}) 0%, rgba(${rgbToComma(auroraB)}, ${b2}) 45%, rgba(${rgbToComma(canvasMid)}, 0) 78%)`,
      auroraCBg: `radial-gradient(74% 56% at 52% 88%, rgba(${rgbToComma(auroraC)}, ${c1}) 0%, rgba(${rgbToComma(auroraC)}, ${c2}) 45%, rgba(${rgbToComma(canvasBottom)}, 0) 78%)`,
      surfaceCardTopHex: rgbToHex(surfaceCardTop[0], surfaceCardTop[1], surfaceCardTop[2]),
      surfaceCardBottomHex: rgbToHex(surfaceCardBottom[0], surfaceCardBottom[1], surfaceCardBottom[2]),
      surfacePanelTopHex: rgbToHex(surfacePanelTop[0], surfacePanelTop[1], surfacePanelTop[2]),
      surfacePanelBottomHex: rgbToHex(surfacePanelBottom[0], surfacePanelBottom[1], surfacePanelBottom[2]),
      surfaceElevatedTopHex: rgbToHex(surfaceElevatedTop[0], surfaceElevatedTop[1], surfaceElevatedTop[2]),
      surfaceElevatedBottomHex: rgbToHex(surfaceElevatedBottom[0], surfaceElevatedBottom[1], surfaceElevatedBottom[2]),
      surfacePillTopHex: rgbToHex(surfacePillTop[0], surfacePillTop[1], surfacePillTop[2]),
      surfacePillBottomHex: rgbToHex(surfacePillBottom[0], surfacePillBottom[1], surfacePillBottom[2]),
      wellBgHex: rgbToHex(wellBg[0], wellBg[1], wellBg[2]),
      slotTrackTintHex: rgbToHex(slotTrackTint[0], slotTrackTint[1], slotTrackTint[2]),
      slotThumbHex: rgbToHex(slotThumb[0], slotThumb[1], slotThumb[2]),
      borderRgb: rgbToSpaced(borderRgb),
      refractRgb: rgbToSpaced(refractRgb),
      refractHex: rgbToHex(refractRgb[0], refractRgb[1], refractRgb[2]),
      shadowRgb: rgbToSpaced(shadowRgb),
      iconTrayBgHex: rgbToHex(iconTrayBg[0], iconTrayBg[1], iconTrayBg[2]),
      selectedFillHex: rgbToHex(selectedFill[0], selectedFill[1], selectedFill[2]),
      textPrimaryHex: rgbToHex(textPrimary[0], textPrimary[1], textPrimary[2]),
      textSecondaryHex: rgbToHex(textSecondary[0], textSecondary[1], textSecondary[2]),
      textMutedHex: rgbToHex(textMuted[0], textMuted[1], textMuted[2]),
    };
  } else {
    const canvasTop = isNeutral
      ? hslDegToRgb(220, 0.08, 0.048)
      : hslDegToRgb(hueA, clamp(sEnv * 0.56, 0.36, 0.56), 0.066);
    const canvasMid = isNeutral
      ? hslDegToRgb(220, 0.07, 0.072)
      : hslDegToRgb(hueA, clamp(sEnv * 0.52, 0.34, 0.52), 0.094);
    const canvasBottom = isNeutral
      ? hslDegToRgb(216, 0.06, 0.098)
      : hslDegToRgb(hueC, clamp(sEnv * 0.46, 0.3, 0.48), 0.12);

    const auroraA = isNeutral
      ? hslDegToRgb(220, 0.07, 0.28)
      : hslDegToRgb(hueA, clamp(sEnv * 0.88, 0.62, 0.88), 0.44);
    const auroraB = isNeutral
      ? hslDegToRgb(228, 0.06, 0.24)
      : hslDegToRgb(hueB, clamp(sEnv * 0.8, 0.54, 0.8), 0.42);
    const auroraC = isNeutral
      ? hslDegToRgb(208, 0.06, 0.23)
      : hslDegToRgb(hueC, clamp(sEnv * 0.8, 0.54, 0.82), 0.38);

    const tintSeed = isNeutral
      ? hslDegToRgb(220, 0.06, 0.32)
      : hslDegToRgb(hueA, clamp(sEnv * 0.7, 0.44, 0.7), 0.34);

    const darkBaseTop: RgbTuple = isNeutral
      ? [26, 28, 34]
      : mixRgb([22, 26, 34], tintSeed, 0.31);
    const darkBaseBottom: RgbTuple = isNeutral
      ? [16, 18, 23]
      : mixRgb([13, 16, 23], tintSeed, 0.15);

    const white: RgbTuple = [255, 255, 255];
    const black: RgbTuple = [0, 0, 0];

    const surfaceCardTop = mixRgb(darkBaseTop, white, 0.025);
    const surfaceCardBottom: RgbTuple = darkBaseBottom;
    const surfacePanelTop: RgbTuple = darkBaseTop;
    const surfacePanelBottom = mixRgb(darkBaseBottom, black, 0.12);
    const surfaceElevatedTop = mixRgb(darkBaseTop, black, 0.06);
    const surfaceElevatedBottom = mixRgb(darkBaseBottom, black, 0.18);
    const surfacePillTop = mixRgb(darkBaseTop, white, 0.075);
    const surfacePillBottom = mixRgb(darkBaseTop, black, 0.04);
    const wellBg = mixRgb([10, 12, 17], tintSeed, isNeutral ? 0.03 : 0.13);
    const slotTrackTint = mixRgb([9, 11, 16], tintSeed, isNeutral ? 0.04 : 0.15);
    const slotThumb = mixRgb(darkBaseTop, tintSeed, isNeutral ? 0.14 : 0.28);

    const borderRgb: RgbTuple = isNeutral
      ? [216, 222, 232]
      : hslDegToRgb(hueA, clamp(sEnv * 0.76, 0.52, 0.78), 0.66);
    const refractRgb: RgbTuple = isNeutral
      ? [184, 192, 206]
      : hslDegToRgb(hueA, clamp(sEnv * 0.84, 0.58, 0.84), 0.62);
    const shadowRgb: RgbTuple = [0, 0, 0];
    const iconTrayBg = mixRgb(darkBaseBottom, tintSeed, isNeutral ? 0.14 : 0.22);
    const selectedFill = mixRgb(darkBaseTop, tintSeed, isNeutral ? 0.12 : 0.22);
    const textPrimary: RgbTuple = isNeutral ? [241, 245, 255] : mixRgb([241, 245, 255], accentText, 0.24);
    const textSecondary: RgbTuple = isNeutral
      ? [156, 163, 175]
      : mixRgb([150, 162, 180], borderRgb, 0.18);
    const textMuted: RgbTuple = isNeutral
      ? [107, 114, 128]
      : mixRgb([104, 116, 134], borderRgb, 0.14);

    const a1 = isNeutral ? 0.18 : 0.34;
    const a2 = isNeutral ? 0.07 : 0.14;
    const b1 = isNeutral ? 0.14 : 0.26;
    const b2 = isNeutral ? 0.05 : 0.1;
    const c1 = isNeutral ? 0.13 : 0.24;
    const c2 = isNeutral ? 0.05 : 0.09;

    tokens = {
      inputHex,
      mode,
      isNeutral,
      isObsidian,
      autoAdjustedLight,
      accentHex: rgbToHex(accent[0], accent[1], accent[2]),
      accentRgb: rgbToSpaced(accent),
      accentTextHex: rgbToHex(accentText[0], accentText[1], accentText[2]),
      accentTextRgb: rgbToSpaced(accentText),
      onAccentHex: rgbToHex(onAccent[0], onAccent[1], onAccent[2]),
      canvasTopHex: rgbToHex(canvasTop[0], canvasTop[1], canvasTop[2]),
      canvasMidHex: rgbToHex(canvasMid[0], canvasMid[1], canvasMid[2]),
      canvasBottomHex: rgbToHex(canvasBottom[0], canvasBottom[1], canvasBottom[2]),
      auroraAHex: rgbToHex(auroraA[0], auroraA[1], auroraA[2]),
      auroraARgb: rgbToSpaced(auroraA),
      auroraBHex: rgbToHex(auroraB[0], auroraB[1], auroraB[2]),
      auroraBRgb: rgbToSpaced(auroraB),
      auroraCHex: rgbToHex(auroraC[0], auroraC[1], auroraC[2]),
      auroraCRgb: rgbToSpaced(auroraC),
      auroraABg: `radial-gradient(66% 54% at 12% 8%, rgba(${rgbToComma(auroraA)}, ${a1}) 0%, rgba(${rgbToComma(auroraA)}, ${a2}) 45%, rgba(${rgbToComma(canvasTop)}, 0) 78%)`,
      auroraBBg: `radial-gradient(62% 50% at 88% 12%, rgba(${rgbToComma(auroraB)}, ${b1}) 0%, rgba(${rgbToComma(auroraB)}, ${b2}) 45%, rgba(${rgbToComma(canvasMid)}, 0) 78%)`,
      auroraCBg: `radial-gradient(74% 56% at 52% 88%, rgba(${rgbToComma(auroraC)}, ${c1}) 0%, rgba(${rgbToComma(auroraC)}, ${c2}) 45%, rgba(${rgbToComma(canvasBottom)}, 0) 78%)`,
      surfaceCardTopHex: rgbToHex(surfaceCardTop[0], surfaceCardTop[1], surfaceCardTop[2]),
      surfaceCardBottomHex: rgbToHex(surfaceCardBottom[0], surfaceCardBottom[1], surfaceCardBottom[2]),
      surfacePanelTopHex: rgbToHex(surfacePanelTop[0], surfacePanelTop[1], surfacePanelTop[2]),
      surfacePanelBottomHex: rgbToHex(surfacePanelBottom[0], surfacePanelBottom[1], surfacePanelBottom[2]),
      surfaceElevatedTopHex: rgbToHex(surfaceElevatedTop[0], surfaceElevatedTop[1], surfaceElevatedTop[2]),
      surfaceElevatedBottomHex: rgbToHex(surfaceElevatedBottom[0], surfaceElevatedBottom[1], surfaceElevatedBottom[2]),
      surfacePillTopHex: rgbToHex(surfacePillTop[0], surfacePillTop[1], surfacePillTop[2]),
      surfacePillBottomHex: rgbToHex(surfacePillBottom[0], surfacePillBottom[1], surfacePillBottom[2]),
      wellBgHex: rgbToHex(wellBg[0], wellBg[1], wellBg[2]),
      slotTrackTintHex: rgbToHex(slotTrackTint[0], slotTrackTint[1], slotTrackTint[2]),
      slotThumbHex: rgbToHex(slotThumb[0], slotThumb[1], slotThumb[2]),
      borderRgb: rgbToSpaced(borderRgb),
      refractRgb: rgbToSpaced(refractRgb),
      refractHex: rgbToHex(refractRgb[0], refractRgb[1], refractRgb[2]),
      shadowRgb: rgbToSpaced(shadowRgb),
      iconTrayBgHex: rgbToHex(iconTrayBg[0], iconTrayBg[1], iconTrayBg[2]),
      selectedFillHex: rgbToHex(selectedFill[0], selectedFill[1], selectedFill[2]),
      textPrimaryHex: rgbToHex(textPrimary[0], textPrimary[1], textPrimary[2]),
      textSecondaryHex: rgbToHex(textSecondary[0], textSecondary[1], textSecondary[2]),
      textMutedHex: rgbToHex(textMuted[0], textMuted[1], textMuted[2]),
    };
  }

  tokensCache.set(cacheKey, tokens);
  return tokens;
}

/**
 * 计算主题色板与白底可读性（供浅色水滴及主题选择器复用）
 */
export function computeAccessibleInkPalette(rawHex: string): ComputedInkPalette {
  const inputHex = normalizeHexOrFallback(rawHex);
  const hit = paletteCache.get(inputHex);
  if (hit) return hit;

  const lightTokens = derivePureThemeTokens(inputHex, "light");
  const isDefaultObsidian = inputHex === DEFAULT_INK_COLOR;
  const effectiveHex = isDefaultObsidian ? DEFAULT_INK_COLOR : lightTokens.accentHex;
  const [r, g, b] = hexToRgb(effectiveHex);
  const contrastOnWhite = Number(getContrastOnWhite(r, g, b).toFixed(1));

  const computed: ComputedInkPalette = {
    inputHex,
    effectiveHex,
    autoAdjusted: lightTokens.autoAdjustedLight,
    contrastOnWhite,
    inkRgb: `${r} ${g} ${b}`,
  };
  paletteCache.set(inputHex, computed);
  return computed;
}

export function getCachedInkColor(): string {
  if (cachedInkHexMem) return cachedInkHexMem;
  if (typeof window === "undefined") return DEFAULT_INK_COLOR;
  try {
    const saved = window.localStorage.getItem(INK_STORAGE_KEY);
    cachedInkHexMem = normalizeHexOrFallback(saved);
    return cachedInkHexMem;
  } catch {
    return DEFAULT_INK_COLOR;
  }
}

export function getCachedThemeMode(): ThemeMode {
  if (cachedThemeModeMem) return cachedThemeModeMem;
  if (typeof window === "undefined") return DEFAULT_THEME_MODE;
  try {
    const saved = window.localStorage.getItem(THEME_MODE_STORAGE_KEY);
    cachedThemeModeMem = saved === "dark" ? "dark" : "light";
    return cachedThemeModeMem;
  } catch {
    return DEFAULT_THEME_MODE;
  }
}

function hexAlpha(hex: string, alpha: number): string {
  const [r, g, b] = hexToRgb(hex);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

function syncDocumentCssTokens(rawHex: string, mode: ThemeMode): ComputedInkPalette {
  const palette = computeAccessibleInkPalette(rawHex);
  const tokens = derivePureThemeTokens(palette.inputHex, mode);

  if (typeof document !== "undefined") {
    const root = document.documentElement;
    const s = root.style;
    const isDark = mode === "dark";

    const modeChanged = root.dataset.theme !== mode;
    queueMicrotask(() => {
      syncAndroidThemeMode(mode, tokens.canvasTopHex, tokens.canvasBottomHex, tokens.accentHex, modeChanged);
    });
    root.dataset.theme = mode;
    root.dataset.ink = palette.inputHex;
    root.classList.toggle("dark", isDark);
    s.colorScheme = mode;

    const themeMeta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]');
    if (themeMeta) {
      themeMeta.content = tokens.canvasMidHex;
    }

    // 1. 底层画布与三层极光
    s.setProperty("--cg-canvas-top", tokens.canvasTopHex);
    s.setProperty("--cg-canvas", tokens.canvasMidHex);
    s.setProperty("--cg-canvas-deep", tokens.canvasTopHex);
    s.setProperty("--cg-canvas-bottom", tokens.canvasBottomHex);
    s.setProperty(
      "--cg-canvas-gradient",
      `linear-gradient(135deg, ${tokens.canvasTopHex} 0%, ${tokens.canvasMidHex} 50%, ${tokens.canvasBottomHex} 100%)`
    );
    s.setProperty("--cg-aurora-a-rgb", tokens.auroraARgb);
    s.setProperty("--cg-aurora-b-rgb", tokens.auroraBRgb);
    s.setProperty("--cg-aurora-c-rgb", tokens.auroraCRgb);
    s.setProperty("--cg-aurora-a-bg", tokens.auroraABg);
    s.setProperty("--cg-aurora-b-bg", tokens.auroraBBg);
    s.setProperty("--cg-aurora-c-bg", tokens.auroraCBg);

    // 2. 语义文字与强调色
    s.setProperty("--cg-text-primary", tokens.textPrimaryHex);
    s.setProperty("--cg-text-secondary", tokens.textSecondaryHex);
    s.setProperty("--cg-text-muted", tokens.textMutedHex);
    s.setProperty("--cg-ink", tokens.textPrimaryHex);
    s.setProperty("--cg-ink-rgb", rgbToSpaced(hexToRgb(tokens.textPrimaryHex)));
    s.setProperty("--cg-on-ink", isDark ? "#0B101B" : "#FFFFFF");

    s.setProperty("--cg-accent", tokens.accentHex);
    s.setProperty("--cg-accent-rgb", tokens.accentRgb);
    s.setProperty("--cg-accent-text", tokens.accentTextHex);
    s.setProperty("--cg-accent-text-rgb", tokens.accentTextRgb);
    s.setProperty("--cg-on-accent", tokens.onAccentHex);

    // 3. 主题微光边框、折射棱边与阴影染色
    s.setProperty("--cg-border-rgb", tokens.borderRgb);
    s.setProperty("--cg-refract-rgb", tokens.refractRgb);
    s.setProperty("--cg-shadow-rgb", tokens.shadowRgb);

    if (isDark) {
      s.setProperty("--cg-border", `rgb(${tokens.borderRgb} / ${tokens.isNeutral ? 0.1 : 0.16})`);
      s.setProperty("--cg-border-strong", `rgb(${tokens.borderRgb} / ${tokens.isNeutral ? 0.18 : 0.28})`);
      s.setProperty("--cg-refract-bottom", `rgb(${tokens.refractRgb} / ${tokens.isNeutral ? 0.14 : 0.24})`);
      s.setProperty("--cg-specular-top", "rgba(255, 255, 255, 0.16)");
      s.setProperty(
        "--cg-refract-rim",
        `linear-gradient(90deg, rgba(255, 255, 255, 0) 0%, rgb(${tokens.refractRgb} / 0.34) 50%, rgba(255, 255, 255, 0) 100%)`
      );
      s.setProperty(
        "--cg-shadow-card",
        `0 14px 34px -4px rgba(0, 0, 0, 0.50), 0 4px 12px rgb(${tokens.auroraARgb} / ${tokens.isNeutral ? 0.14 : 0.18})`
      );
      s.setProperty(
        "--cg-shadow-pill",
        "0 8px 18px -2px rgba(0, 0, 0, 0.45), 0 2px 6px rgba(5, 10, 20, 0.30)"
      );
      s.setProperty(
        "--cg-shadow-elevated",
        `0 26px 64px -12px rgba(0, 0, 0, 0.64), 0 8px 22px -4px rgb(${tokens.auroraARgb} / ${tokens.isNeutral ? 0.12 : 0.18})`
      );
      s.setProperty("--cg-shadow-slot-thumb", "0 3px 10px rgba(0, 0, 0, 0.38)");

      // 4. 深色微染表面层级
      s.setProperty(
        "--cg-surface-pill-white",
        `linear-gradient(180deg, ${tokens.surfacePillTopHex} 0%, ${tokens.surfacePillBottomHex} 100%)`
      );
      s.setProperty(
        "--cg-surface-panel",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfacePanelTopHex, 0.84)} 0%, ${hexAlpha(tokens.surfacePanelBottomHex, 0.78)} 100%)`
      );
      s.setProperty(
        "--cg-surface-card",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceCardTopHex, 0.86)} 0%, ${hexAlpha(tokens.surfaceCardBottomHex, 0.8)} 100%)`
      );
      s.setProperty("--cg-surface-card-solid", tokens.surfaceCardTopHex);
      s.setProperty(
        "--cg-surface-elevated",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.98)} 0%, ${hexAlpha(tokens.surfaceElevatedBottomHex, 0.96)} 100%)`
      );
      s.setProperty(
        "--cg-surface-stage",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfacePanelTopHex, 0.82)} 0%, ${hexAlpha(tokens.surfacePanelBottomHex, 0.76)} 100%)`
      );
      s.setProperty(
        "--cg-surface-drawer",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.985)} 0%, ${hexAlpha(tokens.surfaceElevatedBottomHex, 0.975)} 100%)`
      );
      s.setProperty(
        "--cg-panel-sidebar",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.94)} 0%, ${hexAlpha(tokens.canvasMidHex, 0.92)} 100%)`
      );
      s.setProperty(
        "--cg-panel-header",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceCardTopHex, 0.92)} 0%, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.9)} 100%)`
      );
      s.setProperty(
        "--cg-panel-body",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.95)} 0%, ${hexAlpha(tokens.surfaceElevatedBottomHex, 0.95)} 100%)`
      );
      s.setProperty("--cg-surface-subtle", hexAlpha(tokens.surfaceCardTopHex, 0.72));
      s.setProperty("--cg-list-header", hexAlpha(tokens.surfaceElevatedTopHex, 0.76));
      s.setProperty("--cg-surface-slot-track", hexAlpha(tokens.slotTrackTintHex, 0.64));
      s.setProperty("--cg-surface-slot-track-tint", hexAlpha(tokens.slotTrackTintHex, 0.72));
      s.setProperty("--cg-surface-slot-thumb", hexAlpha(tokens.slotThumbHex, 0.94));
      s.setProperty("--cg-well-bg", hexAlpha(tokens.wellBgHex, 0.74));
      s.setProperty("--cg-well-focus-bg", hexAlpha(tokens.surfaceCardTopHex, 0.94));
      s.setProperty("--cg-video-flat-bg", hexAlpha(tokens.surfaceCardTopHex, 0.68));
      s.setProperty("--cg-video-flat-hover-bg", hexAlpha(tokens.surfacePillTopHex, 0.86));
      s.setProperty("--cg-icon-tray-bg", tokens.iconTrayBgHex);
      s.setProperty(
        "--cg-selected-fill",
        `linear-gradient(180deg, ${hexAlpha(tokens.selectedFillHex, 0.94)} 0%, ${hexAlpha(tokens.surfaceCardBottomHex, 0.88)} 100%)`
      );
      s.setProperty("--cg-selected-border", `rgb(${tokens.accentRgb} / ${tokens.isNeutral ? 0.24 : 0.36})`);
      s.setProperty("--cg-hover-fill", `rgb(${tokens.accentRgb} / 0.10)`);
      s.setProperty("--cg-press-fill", `rgb(${tokens.accentRgb} / 0.16)`);
      s.setProperty("--cg-switch-off-bg", `rgb(${tokens.borderRgb} / 0.22)`);
      s.setProperty("--cg-scrollbar-thumb", `rgb(${tokens.borderRgb} / 0.24)`);
      s.setProperty("--cg-scrollbar-thumb-hover", `rgb(${tokens.borderRgb} / 0.42)`);
      s.setProperty("--cg-overlay-bg", hexAlpha(tokens.canvasTopHex, 0.62));
    } else {
      s.setProperty("--cg-border", `rgb(${tokens.borderRgb} / ${tokens.isNeutral ? 0.16 : 0.2})`);
      s.setProperty("--cg-border-strong", `rgb(${tokens.borderRgb} / ${tokens.isNeutral ? 0.26 : 0.34})`);
      s.setProperty("--cg-refract-bottom", `rgb(${tokens.refractRgb} / ${tokens.isNeutral ? 0.48 : 0.58})`);
      s.setProperty("--cg-specular-top", "rgba(255, 255, 255, 0.96)");
      s.setProperty(
        "--cg-refract-rim",
        "linear-gradient(90deg, rgba(255, 255, 255, 0) 0%, rgba(255, 255, 255, 0.88) 50%, rgba(255, 255, 255, 0) 100%)"
      );
      s.setProperty(
        "--cg-shadow-card",
        `0 12px 28px -4px rgb(${tokens.shadowRgb} / 0.16), 0 4px 10px -2px rgb(${tokens.shadowRgb} / 0.09)`
      );
      s.setProperty(
        "--cg-shadow-pill",
        `0 6px 16px -2px rgb(${tokens.shadowRgb} / 0.16), 0 2px 5px rgb(${tokens.shadowRgb} / 0.09)`
      );
      s.setProperty(
        "--cg-shadow-elevated",
        `0 24px 60px -12px rgb(${tokens.shadowRgb} / 0.24), 0 8px 20px -4px rgb(${tokens.shadowRgb} / 0.14)`
      );
      s.setProperty("--cg-shadow-slot-thumb", `0 3px 10px rgb(${tokens.shadowRgb} / 0.18)`);

      // 4. 浅色微染表面层级
      s.setProperty(
        "--cg-surface-pill-white",
        `linear-gradient(180deg, ${tokens.surfacePillTopHex} 0%, ${tokens.surfacePillBottomHex} 100%)`
      );
      s.setProperty(
        "--cg-surface-panel",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfacePanelTopHex, 0.91)} 0%, ${hexAlpha(tokens.surfacePanelBottomHex, 0.84)} 100%)`
      );
      s.setProperty(
        "--cg-surface-card",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceCardTopHex, 0.94)} 0%, ${hexAlpha(tokens.surfaceCardBottomHex, 0.88)} 100%)`
      );
      s.setProperty("--cg-surface-card-solid", tokens.surfaceCardTopHex);
      s.setProperty(
        "--cg-surface-elevated",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.985)} 0%, ${hexAlpha(tokens.surfaceElevatedBottomHex, 0.965)} 100%)`
      );
      s.setProperty(
        "--cg-surface-stage",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfacePanelTopHex, 0.66)} 0%, ${hexAlpha(tokens.surfacePanelBottomHex, 0.54)} 100%)`
      );
      s.setProperty(
        "--cg-surface-drawer",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.988)} 0%, ${hexAlpha(tokens.surfaceElevatedBottomHex, 0.972)} 100%)`
      );
      s.setProperty(
        "--cg-panel-sidebar",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceCardBottomHex, 0.9)} 0%, ${hexAlpha(tokens.wellBgHex, 0.84)} 100%)`
      );
      s.setProperty(
        "--cg-panel-header",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.94)} 0%, ${hexAlpha(tokens.surfaceCardBottomHex, 0.86)} 100%)`
      );
      s.setProperty(
        "--cg-panel-body",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceElevatedTopHex, 0.92)} 0%, ${hexAlpha(tokens.surfaceCardBottomHex, 0.88)} 100%)`
      );
      s.setProperty("--cg-surface-subtle", hexAlpha(tokens.wellBgHex, 0.72));
      s.setProperty("--cg-list-header", hexAlpha(tokens.wellBgHex, 0.7));
      s.setProperty("--cg-surface-slot-track", hexAlpha(tokens.surfaceCardTopHex, 0.42));
      s.setProperty("--cg-surface-slot-track-tint", hexAlpha(tokens.slotTrackTintHex, 0.52));
      s.setProperty("--cg-surface-slot-thumb", hexAlpha(tokens.slotThumbHex, 0.98));
      s.setProperty("--cg-well-bg", hexAlpha(tokens.wellBgHex, 0.82));
      s.setProperty("--cg-well-focus-bg", "rgba(255, 255, 255, 0.97)");
      s.setProperty("--cg-video-flat-bg", hexAlpha(tokens.surfaceCardTopHex, 0.74));
      s.setProperty("--cg-video-flat-hover-bg", hexAlpha(tokens.surfaceCardTopHex, 0.94));
      s.setProperty("--cg-icon-tray-bg", tokens.iconTrayBgHex);
      s.setProperty(
        "--cg-selected-fill",
        `linear-gradient(180deg, ${hexAlpha(tokens.surfaceCardTopHex, 0.96)} 0%, ${hexAlpha(tokens.selectedFillHex, 0.92)} 100%)`
      );
      s.setProperty("--cg-selected-border", `rgb(${tokens.accentRgb} / ${tokens.isNeutral ? 0.18 : 0.30})`);
      s.setProperty("--cg-hover-fill", `rgb(${tokens.accentRgb} / ${tokens.isNeutral ? 0.06 : 0.09})`);
      s.setProperty("--cg-press-fill", `rgb(${tokens.accentRgb} / ${tokens.isNeutral ? 0.11 : 0.15})`);
      s.setProperty("--cg-switch-off-bg", `rgb(${tokens.borderRgb} / 0.28)`);
      s.setProperty("--cg-scrollbar-thumb", `rgb(${tokens.shadowRgb} / 0.24)`);
      s.setProperty("--cg-scrollbar-thumb-hover", `rgb(${tokens.shadowRgb} / 0.40)`);
      s.setProperty("--cg-overlay-bg", `rgb(${tokens.shadowRgb} / 0.28)`);
    }
  }

  return palette;
}

function broadcastThemeChange(): void {
  if (typeof window !== "undefined") {
    try {
      window.dispatchEvent(new CustomEvent(THEME_EVENT_NAME));
    } catch {
      // ignore
    }
  }
}

/**
 * 切换浅色冰川极光 / 深色黑曜液态水晶模式并持久化（单帧瞬切零重绘风暴）
 */
export function applyThemeMode(mode: ThemeMode): ThemeMode {
  const next: ThemeMode = mode === "dark" ? "dark" : "light";
  const alreadyApplied =
    hasAppliedInitialTheme &&
    cachedThemeModeMem === next &&
    typeof document !== "undefined" &&
    document.documentElement.dataset.theme === next;

  cachedThemeModeMem = next;
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(THEME_MODE_STORAGE_KEY, next);
    } catch {
      // ignore storage quota errors
    }
  }
  if (alreadyApplied) {
    return next;
  }

  const ink = getCachedInkColor();
  withInstantThemeSwitch(() => {
    syncDocumentCssTokens(ink, next);
  });
  broadcastThemeChange();
  return next;
}

/**
 * 将全局主题强调色与整套派生表面/极光变量实时注入 `:root` 并持久化缓存
 */
export function applyInkColor(rawHex: string): ComputedInkPalette {
  const normalized = normalizeHexOrFallback(rawHex);
  const currentMode = getCachedThemeMode();
  const alreadyApplied =
    hasAppliedInitialTheme &&
    cachedInkHexMem === normalized &&
    typeof document !== "undefined" &&
    document.documentElement.dataset.theme === currentMode &&
    document.documentElement.dataset.ink === normalized;

  cachedInkHexMem = normalized;
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(INK_STORAGE_KEY, normalized);
    } catch {
      // ignore storage quota errors
    }
  }
  if (alreadyApplied) {
    return computeAccessibleInkPalette(normalized);
  }

  let palette = computeAccessibleInkPalette(normalized);
  withInstantThemeSwitch(() => {
    palette = syncDocumentCssTokens(normalized, currentMode);
  });
  broadcastThemeChange();
  return palette;
}

/**
 * 订阅当前主题模式（浅色冰川极光 / 深色黑曜液态水晶）
 */
export function useThemeMode(): ThemeMode {
  const [mode, setMode] = useState<ThemeMode>(() => getCachedThemeMode());
  useEffect(() => {
    const sync = () => {
      if (typeof window !== "undefined") {
        try {
          const saved = window.localStorage.getItem(THEME_MODE_STORAGE_KEY);
          cachedThemeModeMem = saved === "dark" ? "dark" : "light";
        } catch {
          // ignore
        }
      }
      setMode(getCachedThemeMode());
    };
    window.addEventListener(THEME_EVENT_NAME, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(THEME_EVENT_NAME, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);
  return mode;
}

/**
 * 订阅当前全局主题色 HEX
 */
export function useInkColor(): string {
  const [ink, setInk] = useState<string>(() => getCachedInkColor());
  useEffect(() => {
    const sync = () => {
      if (typeof window !== "undefined") {
        try {
          const saved = window.localStorage.getItem(INK_STORAGE_KEY);
          cachedInkHexMem = normalizeHexOrFallback(saved);
        } catch {
          // ignore
        }
      }
      setInk(getCachedInkColor());
    };
    window.addEventListener(THEME_EVENT_NAME, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(THEME_EVENT_NAME, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);
  return ink;
}
