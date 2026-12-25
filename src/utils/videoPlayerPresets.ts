/**
 * Pure Cloud 跨端统一影院级视频播放器预设与偏好同步层（Windows + Android 100% 同步）：
 * - 画质：Z 至臻画质增强（实时 CAS/卷积超清锐化 + 动态 HDR 去雾通透）+ 全档位清晰度偏好
 * - 音效：完整对齐 7 大影院声学音效（清晰人声 / 立体环绕 / 超重低音 / 轻柔护耳 / 超强质感 / 沉浸现场 / 标准音效）+ 100%~200% 响度增强
 * - 滤镜：8 大实时电影级调色滤镜（原片 / 浓彩 / 暖阳 / 明亮 / 复古 / 清冷 / 森系 / 影院）+ 强度精调
 */

export type FitMode = "contain" | "cover" | "fill";

export type SoundEffectId =
  | "standard"
  | "clear_vocal"
  | "stereo_surround"
  | "super_bass"
  | "gentle_ear"
  | "ultra_texture"
  | "immersive_live";

export type VideoFilterId =
  | "original"
  | "vivid"
  | "warm_sun"
  | "bright"
  | "retro"
  | "cool"
  | "forest"
  | "cinema";

export interface SoundEffectPreset {
  id: SoundEffectId;
  label: string;
  desc: string;
  tag: string;
  hpFreq: number;
  bassGain: number;
  vocalGain: number;
  presenceGain: number;
  airGain: number;
  ambientWet: number;
  ambientDelaySec: number;
  compThreshold: number;
  compRatio: number;
  makeupGain: number;
}

export interface VideoFilterPreset {
  id: VideoFilterId;
  label: string;
  desc: string;
  tag: string;
  /**
   * 4×5 线性色彩矩阵（行主序 20 个数值，与 SVG feColorMatrix & Android ColorMatrix / GLSL 严格对齐）：
   * [ rR, rG, rB, rA, rOff,
   *   gR, gG, gB, gA, gOff,
   *   bR, bG, bB, bA, bOff,
   *   0,  0,  0,  1,  0 ]
   */
  matrix: readonly number[];
  /** 柔和微调对比度（1.0 为原始）与伽马提亮（1.0 为原始，<1 提亮暗部，>1 压深暗部） */
  contrast: number;
  gamma: number;
  /** 仅用于无 SVG 滤镜回退时的 CSS 近似滤镜 */
  cssPreviewFilter: string;
}

export interface VideoPlayerPrefs {
  /** 是否开启 Z 至臻画质增强（实时超清锐化 + 动态 HDR 去雾） */
  enhanceEnabled: boolean;
  deband: number;
  /** 至臻画质锐化与通透增强强度（0 ~ 100） */
  enhanceStrength: number;
  /** 7 大音效 ID */
  soundEffect: SoundEffectId;
  /** 音量响度增强倍率（1.0 ~ 2.0） */
  volumeBoost: number;
  /** 8 大滤镜 ID */
  filterId: VideoFilterId;
  /** 滤镜强度（0 ~ 100） */
  filterIntensity: number;
  /** 默认播放倍速（0.5 ~ 3.0） */
  playbackRate: number;
  /** 画面比例适配模式 */
  fitMode: FitMode;
  /** View 播放器专属：播完自动连播下一集 */
  autoNext?: boolean;
  /** View 播放器专属：新开/切集自动跳过片头秒数（0 ~ 300） */
  skipIntroSec?: number;
  /** View 播放器专属：夜间护眼柔暗压暗百分比（0 ~ 45） */
  dimScreen?: number;
}

export const SPEED_OPTIONS = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0] as const;

export const FIT_LABELS: Record<FitMode, string> = {
  contain: "适应",
  cover: "铺满",
  fill: "拉伸",
};

export const DEFAULT_VIDEO_PLAYER_PREFS: VideoPlayerPrefs = {
  enhanceEnabled: true,
  deband: 0,
  enhanceStrength: 55,
  soundEffect: "standard",
  volumeBoost: 1.0,
  filterId: "original",
  filterIntensity: 80,
  playbackRate: 1.0,
  fitMode: "contain",
  autoNext: true,
  skipIntroSec: 0,
  dimScreen: 0,
};

/** 完整对齐夸克 7 大影院音效（Windows Web Audio API 与 Android 原生 Media3 DSP 同源调校） */
export const SOUND_EFFECT_PRESETS: SoundEffectPreset[] = [
  {
    id: "clear_vocal",
    label: "清晰人声",
    desc: "突出人物台词对白，抑制环境低频浑浊",
    tag: "人声",
    hpFreq: 95,
    bassGain: -2.5,
    vocalGain: 5.8,
    presenceGain: 3.2,
    airGain: 1.5,
    ambientWet: 0,
    ambientDelaySec: 0.018,
    compThreshold: -20,
    compRatio: 3.2,
    makeupGain: 1.18,
  },
  {
    id: "stereo_surround",
    label: "立体环绕",
    desc: "双声道空间声场拓宽，营造影院环绕包围感",
    tag: "3D",
    hpFreq: 35,
    bassGain: 3.0,
    vocalGain: 1.2,
    presenceGain: 2.5,
    airGain: 3.8,
    ambientWet: 0.34,
    ambientDelaySec: 0.022,
    compThreshold: -18,
    compRatio: 2.5,
    makeupGain: 1.12,
  },
  {
    id: "super_bass",
    label: "超重低音",
    desc: "深潜低频动态激励 + 智能峰值防破音保护",
    tag: "低音",
    hpFreq: 28,
    bassGain: 8.0,
    vocalGain: 0.5,
    presenceGain: 1.5,
    airGain: 2.0,
    ambientWet: 0.1,
    ambientDelaySec: 0.016,
    compThreshold: -16,
    compRatio: 4.0,
    makeupGain: 1.1,
  },
  {
    id: "gentle_ear",
    label: "轻柔护耳",
    desc: "平滑夜间突发巨响，柔化刺耳高频齿音",
    tag: "夜间",
    hpFreq: 65,
    bassGain: -1.0,
    vocalGain: 2.2,
    presenceGain: -3.5,
    airGain: -4.5,
    ambientWet: 0,
    ambientDelaySec: 0.015,
    compThreshold: -26,
    compRatio: 6.0,
    makeupGain: 1.22,
  },
  {
    id: "ultra_texture",
    label: "超强质感",
    desc: "Hi-Fi 黄金微笑曲线，提升配乐层次与通透泛音",
    tag: "Hi-Fi",
    hpFreq: 32,
    bassGain: 4.5,
    vocalGain: 1.0,
    presenceGain: 3.6,
    airGain: 5.5,
    ambientWet: 0.14,
    ambientDelaySec: 0.014,
    compThreshold: -18,
    compRatio: 2.8,
    makeupGain: 1.14,
  },
  {
    id: "immersive_live",
    label: "沉浸现场",
    desc: "剧场声学反射纵深模拟，身临演出现场",
    tag: "剧场",
    hpFreq: 38,
    bassGain: 3.8,
    vocalGain: 0.8,
    presenceGain: 2.2,
    airGain: 3.0,
    ambientWet: 0.46,
    ambientDelaySec: 0.036,
    compThreshold: -19,
    compRatio: 3.0,
    makeupGain: 1.15,
  },
  {
    id: "standard",
    label: "标准音效",
    desc: "原始无损音轨直通，零染色还原母片原声",
    tag: "",
    hpFreq: 20,
    bassGain: 0,
    vocalGain: 0,
    presenceGain: 0,
    airGain: 0,
    ambientWet: 0,
    ambientDelaySec: 0.018,
    compThreshold: -6,
    compRatio: 1.0,
    makeupGain: 1.0,
  },
];

const IDENTITY_COLOR_MATRIX: readonly number[] = [
  1, 0, 0, 0, 0,
  0, 1, 0, 0, 0,
  0, 0, 1, 0, 0,
  0, 0, 0, 1, 0,
];

/** 8 大影院实时滤镜（对齐夸克 原片/浓彩/暖阳/明亮/复古/清冷/森系 + 独家「影院」青橙调色） */
export const VIDEO_FILTER_PRESETS: VideoFilterPreset[] = [
  {
    id: "original",
    label: "原片",
    desc: "还原片源原始白平衡与色彩层次",
    tag: "",
    matrix: IDENTITY_COLOR_MATRIX,
    contrast: 1.0,
    gamma: 1.0,
    cssPreviewFilter: "none",
  },
  {
    id: "vivid",
    label: "浓彩",
    desc: "鲜活饱和增强，画面明艳通透不溢色",
    tag: "鲜活",
    matrix: [
      1.24, -0.15, -0.07, 0, 0.0,
      -0.06, 1.22, -0.14, 0, 0.0,
      -0.08, -0.14, 1.24, 0, 0.0,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.08,
    gamma: 0.98,
    cssPreviewFilter: "saturate(1.42) contrast(1.09) brightness(1.02)",
  },
  {
    id: "warm_sun",
    label: "暖阳",
    desc: "金色日光暖调润色，肤色温暖明媚",
    tag: "暖调",
    matrix: [
      1.13, 0.04, -0.03, 0, 0.02,
      0.01, 1.04, -0.02, 0, 0.01,
      -0.04, -0.03, 0.89, 0, -0.015,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.05,
    gamma: 0.96,
    cssPreviewFilter: "sepia(0.22) saturate(1.25) brightness(1.05) contrast(1.04)",
  },
  {
    id: "bright",
    label: "明亮",
    desc: "提亮暗部细节，老剧暗场清澈通透",
    tag: "提亮",
    matrix: [
      1.08, 0.0, 0.0, 0, 0.045,
      0.0, 1.09, 0.0, 0, 0.045,
      0.0, 0.0, 1.11, 0, 0.05,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.03,
    gamma: 0.84,
    cssPreviewFilter: "brightness(1.18) contrast(1.04) saturate(1.08)",
  },
  {
    id: "retro",
    label: "复古",
    desc: "经典胶片暖棕影调与柔和褪色暗部",
    tag: "胶片",
    matrix: [
      0.98, 0.16, 0.04, 0, 0.025,
      0.08, 0.94, 0.06, 0, 0.018,
      0.02, 0.10, 0.76, 0, 0.022,
      0, 0, 0, 1, 0,
    ],
    contrast: 0.96,
    gamma: 0.95,
    cssPreviewFilter: "sepia(0.36) contrast(0.96) brightness(1.03) saturate(0.88)",
  },
  {
    id: "cool",
    label: "清冷",
    desc: "冷冽青蓝影调，高级干净空气感",
    tag: "冷调",
    matrix: [
      0.90, -0.02, 0.04, 0, -0.01,
      -0.01, 1.02, 0.04, 0, 0.005,
      0.02, 0.06, 1.14, 0, 0.025,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.06,
    gamma: 0.99,
    cssPreviewFilter: "hue-rotate(10deg) saturate(1.06) brightness(1.01) contrast(1.08)",
  },
  {
    id: "forest",
    label: "森系",
    desc: "日系胶片清透绿意，清新自然舒缓",
    tag: "清新",
    matrix: [
      0.94, 0.04, -0.02, 0, 0.005,
      -0.02, 1.11, 0.03, 0, 0.018,
      -0.02, 0.05, 0.97, 0, 0.01,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.02,
    gamma: 0.94,
    cssPreviewFilter: "hue-rotate(-8deg) saturate(1.12) brightness(1.05) contrast(1.02)",
  },
  {
    id: "cinema",
    label: "影院",
    desc: "青橙好莱坞电影调色，深邃暗部与暖金高光",
    tag: "HDR",
    matrix: [
      1.16, -0.04, -0.06, 0, 0.012,
      -0.03, 1.04, 0.01, 0, 0.0,
      -0.06, 0.06, 1.12, 0, -0.012,
      0, 0, 0, 1, 0,
    ],
    contrast: 1.14,
    gamma: 1.02,
    cssPreviewFilter: "contrast(1.16) saturate(1.18) brightness(0.99)",
  },
];

const PREFS_STORAGE_KEY = "cg_video_player_prefs_v1";

const VALID_SOUND_IDS = new Set<string>(SOUND_EFFECT_PRESETS.map((p) => p.id));
const VALID_FILTER_IDS = new Set<string>(VIDEO_FILTER_PRESETS.map((p) => p.id));

export function sanitizeVideoPlayerPrefs(
  raw: Partial<VideoPlayerPrefs> | null | undefined
): VideoPlayerPrefs {
  const src = raw || {};
  const soundEffect: SoundEffectId =
    typeof src.soundEffect === "string" && VALID_SOUND_IDS.has(src.soundEffect)
      ? (src.soundEffect as SoundEffectId)
      : DEFAULT_VIDEO_PLAYER_PREFS.soundEffect;

  const filterId: VideoFilterId =
    typeof src.filterId === "string" && VALID_FILTER_IDS.has(src.filterId)
      ? (src.filterId as VideoFilterId)
      : DEFAULT_VIDEO_PLAYER_PREFS.filterId;

  const fitMode: FitMode =
    src.fitMode === "contain" || src.fitMode === "cover" || src.fitMode === "fill"
      ? src.fitMode
      : DEFAULT_VIDEO_PLAYER_PREFS.fitMode;

  const enhanceStrength =
    typeof src.enhanceStrength === "number" && Number.isFinite(src.enhanceStrength)
      ? Math.max(0, Math.min(100, Math.round(src.enhanceStrength)))
      : DEFAULT_VIDEO_PLAYER_PREFS.enhanceStrength;

  const filterIntensity =
    typeof src.filterIntensity === "number" && Number.isFinite(src.filterIntensity)
      ? Math.max(0, Math.min(100, Math.round(src.filterIntensity)))
      : DEFAULT_VIDEO_PLAYER_PREFS.filterIntensity;

  const volumeBoost =
    typeof src.volumeBoost === "number" && Number.isFinite(src.volumeBoost)
      ? Math.max(1.0, Math.min(2.0, Math.round(src.volumeBoost * 20) / 20))
      : DEFAULT_VIDEO_PLAYER_PREFS.volumeBoost;

  const playbackRate =
    typeof src.playbackRate === "number" && Number.isFinite(src.playbackRate)
      ? Math.max(0.5, Math.min(3.0, Math.round(src.playbackRate * 100) / 100))
      : DEFAULT_VIDEO_PLAYER_PREFS.playbackRate;

  return {
    enhanceEnabled:
      typeof src.enhanceEnabled === "boolean"
        ? src.enhanceEnabled
        : DEFAULT_VIDEO_PLAYER_PREFS.enhanceEnabled,
    enhanceStrength,
    deband: Number.isFinite(src.deband) ? Math.min(100, Math.max(0, Math.round(src.deband ?? 0))) : 0,
    soundEffect,
    volumeBoost,
    filterId,
    filterIntensity,
    playbackRate,
    fitMode,
    autoNext:
      typeof src.autoNext === "boolean"
        ? src.autoNext
        : DEFAULT_VIDEO_PLAYER_PREFS.autoNext,
    skipIntroSec:
      typeof src.skipIntroSec === "number" && Number.isFinite(src.skipIntroSec)
        ? Math.max(0, Math.min(300, Math.round(src.skipIntroSec)))
        : 0,
    dimScreen:
      typeof src.dimScreen === "number" && Number.isFinite(src.dimScreen)
        ? Math.max(0, Math.min(45, Math.round(src.dimScreen)))
        : 0,
  };
}

function playerKey(view: boolean) {
  return view ? "cg_view_player_prefs_v1" : PREFS_STORAGE_KEY;
}

export function loadVideoPlayerPrefs(view = false): VideoPlayerPrefs {
  if (typeof window === "undefined") return { ...DEFAULT_VIDEO_PLAYER_PREFS };
  try {
    const text = window.localStorage.getItem(playerKey(view));
    if (!text) return { ...DEFAULT_VIDEO_PLAYER_PREFS };
    return sanitizeVideoPlayerPrefs(JSON.parse(text) as Partial<VideoPlayerPrefs>);
  } catch {
    return { ...DEFAULT_VIDEO_PLAYER_PREFS };
  }
}

export function saveVideoPlayerPrefs(prefs: VideoPlayerPrefs, view = false): VideoPlayerPrefs {
  const clean = sanitizeVideoPlayerPrefs(prefs);
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(playerKey(view), JSON.stringify(clean));
    } catch {
      // ignore storage quota errors
    }
  }
  return clean;
}

/** 按强度 0~1 将任意 4×5 色彩矩阵与单位矩阵平滑插值，并输出 SVG feColorMatrix values 字符串 */
export function interpolateColorMatrixString(
  preset: VideoFilterPreset,
  intensity01: number
): string {
  const t = Math.max(0, Math.min(1, intensity01));
  const out = new Array<string>(20);
  for (let i = 0; i < 20; i++) {
    const val = IDENTITY_COLOR_MATRIX[i] + (preset.matrix[i] - IDENTITY_COLOR_MATRIX[i]) * t;
    out[i] = val.toFixed(4);
  }
  return out.join(" ");
}

/**
 * 构建 3×3 自适应柔和锐化卷积核（SVG feConvolveMatrix）：
 * - amount = 0 时退化为单位脉冲核 [0,0,0, 0,1,0, 0,0,0]
 * - 适度强度范围 0 ~ 0.65，显著消除低码率/压制画面发糊发虚，同时严格避免过度锐化白边振铃
 */
export function buildSharpenKernelMatrix(enhanceStrength0to100: number): string {
  const s = Math.max(0, Math.min(1, enhanceStrength0to100 / 100));
  const edge = -(0.52 * s);
  const center = 1.0 - 4.0 * edge;
  return `0 ${edge.toFixed(4)} 0 ${edge.toFixed(4)} ${center.toFixed(4)} ${edge.toFixed(4)} 0 ${edge.toFixed(4)} 0`;
}

/**
 * 计算合并后的 SVG feComponentTransfer (slope / intercept / exponent) 参数：
 * 同时融合「至臻画质增强（去灰雾 + 动态 HDR 对比）」与当前滤镜的对比度/伽马提亮。
 */
export function computeToneTransferParams(
  enhanceEnabled: boolean,
  enhanceStrength0to100: number,
  preset: VideoFilterPreset,
  filterIntensity0to100: number
): { slope: number; intercept: number; exponent: number } {
  const e = enhanceEnabled ? Math.max(0, Math.min(1, enhanceStrength0to100 / 100)) : 0;
  const f = preset.id === "original" ? 0 : Math.max(0, Math.min(1, filterIntensity0to100 / 100));

  const filterContrast = 1 + (preset.contrast - 1) * f;
  const filterGamma = 1 + (preset.gamma - 1) * f;

  // 至臻增强：轻微拉黑去灰雾（-0.018*e）+ 动态对比度增强（+0.11*e）+ 微清透伽马
  const enhanceContrast = 1 + 0.11 * e;
  const enhanceGamma = 1 - 0.04 * e;

  const slope = filterContrast * enhanceContrast;
  const intercept = (1 - slope) * 0.5 - 0.014 * e;
  const exponent = Math.max(0.72, Math.min(1.3, filterGamma * enhanceGamma));

  return { slope, intercept, exponent };
}

/**
 * 离线矢量阿尔卑斯山谷红顶木屋高清预览图（1:1 呼应夸克经典绿坡雪山木屋构图，零外链秒加载，供滤镜预览卡片套用真实滤镜）
 */
export const ALPINE_FILTER_PREVIEW_DATA_URI =
  "data:image/svg+xml;utf8," +
  encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 180">
      <defs>
        <linearGradient id="sky" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#3F8EE0"/>
          <stop offset="55%" stop-color="#8EC7F5"/>
          <stop offset="100%" stop-color="#E7F3FF"/>
        </linearGradient>
        <linearGradient id="sun" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#FFF7D6" stop-opacity="0.95"/>
          <stop offset="100%" stop-color="#FDE08B" stop-opacity="0"/>
        </linearGradient>
        <linearGradient id="mtFar" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#F6F2E9"/>
          <stop offset="38%" stop-color="#C8B698"/>
          <stop offset="100%" stop-color="#7B8B9E"/>
        </linearGradient>
        <linearGradient id="mtMid" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#DEC69F"/>
          <stop offset="45%" stop-color="#8F7D6A"/>
          <stop offset="100%" stop-color="#536373"/>
        </linearGradient>
        <linearGradient id="hillBack" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#85B83B"/>
          <stop offset="55%" stop-color="#4C8625"/>
          <stop offset="100%" stop-color="#29591A"/>
        </linearGradient>
        <linearGradient id="hillFront" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#5F9A29"/>
          <stop offset="50%" stop-color="#2E641A"/>
          <stop offset="100%" stop-color="#173812"/>
        </linearGradient>
      </defs>
      <rect width="320" height="180" fill="url(#sky)"/>
      <circle cx="248" cy="36" r="56" fill="url(#sun)"/>
      <path d="M0 95 L42 52 L88 78 L142 36 L196 68 L248 26 L296 58 L320 44 L320 120 L0 120 Z" fill="url(#mtFar)"/>
      <path d="M126 48 L142 36 L158 49 L146 47 L139 54 Z M230 39 L248 26 L266 40 L253 38 L244 45 Z" fill="#FFFDF7" opacity="0.88"/>
      <path d="M0 105 L56 66 L108 88 L174 58 L228 84 L286 52 L320 74 L320 132 L0 132 Z" fill="url(#mtMid)" opacity="0.82"/>
      <path d="M0 108 Q84 78 178 104 T320 96 L320 180 L0 180 Z" fill="url(#hillBack)"/>
      <path d="M0 126 Q116 98 228 128 T320 116 L320 180 L0 180 Z" fill="url(#hillFront)"/>
      <g opacity="0.92">
        <circle cx="78" cy="108" r="10" fill="#295218"/>
        <circle cx="90" cy="106" r="12" fill="#3B6E1F"/>
        <circle cx="104" cy="110" r="9" fill="#234715"/>
        <circle cx="238" cy="109" r="12" fill="#2F621B"/>
        <circle cx="254" cy="106" r="14" fill="#467E24"/>
        <circle cx="272" cy="111" r="11" fill="#214615"/>
      </g>
      <g transform="translate(132, 92)">
        <rect x="8" y="13" width="38" height="20" rx="1.5" fill="#7D4A2A"/>
        <rect x="30" y="13" width="16" height="20" fill="#5A331C"/>
        <polygon points="3,15 22,1 48,15" fill="#B53827"/>
        <polygon points="22,1 48,15 51,14 24,0" fill="#8B2618"/>
        <rect x="13" y="18" width="6" height="6" rx="0.8" fill="#FFE6A8"/>
        <rect x="22" y="18" width="5" height="6" rx="0.8" fill="#FFE6A8"/>
        <rect x="35" y="19" width="6" height="14" rx="0.8" fill="#3D2213"/>
      </g>
      <ellipse cx="160" cy="176" rx="170" ry="18" fill="#0B1E0B" opacity="0.35"/>
    </svg>`
  );
