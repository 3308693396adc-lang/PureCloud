import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import Hls from "hls.js";
import {
  Activity,
  AudioWaveform,
  Check,
  Captions,
  Columns2,
  Ear,
  ExternalLink,
  FastForward,
  Headphones,
  Maximize,
  Mic2,
  Minimize,
  Pause,
  Play,
  Radio,
  Ratio,
  RefreshCw,
  Rewind,
  SkipBack,
  SkipForward,

  Speaker,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";
import {
  formatBytes,
  type FsEntry,
  type VideoFastStartResponse,
  type VideoPlaySourcesResponse,
  type VideoQualitySource,
} from "../../types/cloud";
import { openExternalBrowser } from "../../utils/external";
import { triggerHaptic } from "../../utils/haptics";
import {
  closeAndroidNativeVideoPlayer,
  isAndroidNativeVideoPlayerAvailable,
  openAndroidNativeVideoPlayer,
  updateAndroidNativeSubtitles,
  updateAndroidNativeVideoSources,
} from "../../utils/androidBridge";
import { useVideoSubtitles } from "./useVideoSubtitles";
import {
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
} from "../Layout/DesktopWindowControls";
import {
  getVideoResumeInfo,
  peekVideoResumeInfo,
  updateVideoPlaybackSnapshot,
} from "../../utils/recentActivity";
import {
  ALPINE_FILTER_PREVIEW_DATA_URI,
  buildSharpenKernelMatrix,
  computeToneTransferParams,
  FIT_LABELS,
  interpolateColorMatrixString,
  loadVideoPlayerPrefs,
  sanitizeVideoPlayerPrefs,
  saveVideoPlayerPrefs,
  SOUND_EFFECT_PRESETS,
  SPEED_OPTIONS,
  VIDEO_FILTER_PRESETS,
  type FitMode,
  type SoundEffectId,
  type VideoFilterId,
  type VideoPlayerPrefs,
} from "../../utils/videoPlayerPresets";
import { StreamFlowLoader } from "../Loaders/LdrsIndicators";

export type { SoundEffectId, VideoFilterId, VideoPlayerPrefs };

/**
 * 从当前解码中的 <video> 抓取最后一帧高清缩略图（最大宽 480px JPEG）。
 * 若刚加载完毕还未解码出任何有效像素（全黑帧），返回 null 以避免覆盖已保存的亮帧封面。
 */
function captureVideoFrameDataUrl(video: HTMLVideoElement | null): string | null {
  if (!video || video.readyState < 2 || video.videoWidth <= 0 || video.videoHeight <= 0) {
    return null;
  }
  try {
    const targetW = Math.min(480, Math.max(160, video.videoWidth));
    const targetH = Math.max(90, Math.round((targetW * video.videoHeight) / video.videoWidth));
    const canvas = document.createElement("canvas");
    canvas.width = targetW;
    canvas.height = targetH;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) return null;
    ctx.drawImage(video, 0, 0, targetW, targetH);

    const pts: [number, number][] = [
      [Math.floor(targetW * 0.5), Math.floor(targetH * 0.5)],
      [Math.floor(targetW * 0.25), Math.floor(targetH * 0.25)],
      [Math.floor(targetW * 0.75), Math.floor(targetH * 0.25)],
      [Math.floor(targetW * 0.25), Math.floor(targetH * 0.75)],
      [Math.floor(targetW * 0.75), Math.floor(targetH * 0.75)],
    ];
    let maxLuma = 0;
    for (const [px, py] of pts) {
      const data = ctx.getImageData(px, py, 1, 1).data;
      const luma = data[0] + data[1] + data[2];
      if (luma > maxLuma) maxLuma = luma;
    }
    if (maxLuma < 12) return null;

    return canvas.toDataURL("image/jpeg", 0.78);
  } catch {
    return null;
  }
}

interface VideoPlayerViewProps {
  entry: FsEntry;
  hasPrev: boolean;
  hasNext: boolean;
  onPrev: () => void;
  onNext: () => void;
  onClose: () => void;
  onToast: (msg: string) => void;
}

interface WebAudioDspGraph {
  ctx: AudioContext;
  hp: BiquadFilterNode;
  bass: BiquadFilterNode;
  vocal: BiquadFilterNode;
  presence: BiquadFilterNode;
  air: BiquadFilterNode;
  ambientDelayL: DelayNode;
  ambientDelayR: DelayNode;
  ambientWetGain: GainNode;
  compressor: DynamicsCompressorNode;
  masterGain: GainNode;
}

interface HlsAudioTrackItem {
  id: number;
  name: string;
  lang: string;
}

type AvfTabKey = "quality" | "audio" | "filter";

function formatClock(sec: number): string {
  if (!Number.isFinite(sec) || sec < 0) return "00:00";
  const total = Math.floor(sec);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function isFfmpegCompatUrl(url: string): boolean {
  return Boolean(url && url.includes("/cg-media/ffmpeg-compat"));
}

function stripFfmpegStartParam(url: string): string {
  if (!url) return url;
  return url
    .replace(/([?&])start=[^&]*/g, (_m, sep) => (sep === "?" ? "?" : ""))
    .replace(/\?&/, "?")
    .replace(/[?&]$/, "");
}

function withFfmpegStartParam(url: string, startSec: number): string {
  const cleanBase = stripFfmpegStartParam(url);
  if (!cleanBase || !Number.isFinite(startSec) || startSec <= 0.5) {
    return cleanBase;
  }
  const sep = cleanBase.includes("?") ? "&" : "?";
  return `${cleanBase}${sep}start=${startSec.toFixed(2)}`;
}

function renderSoundEffectIcon(id: SoundEffectId) {
  switch (id) {
    case "clear_vocal":
      return <AudioWaveform className="h-[19px] w-[19px]" />;
    case "stereo_surround":
      return <Headphones className="h-[19px] w-[19px]" />;
    case "super_bass":
      return <Speaker className="h-[19px] w-[19px]" />;
    case "gentle_ear":
      return <Ear className="h-[19px] w-[19px]" />;
    case "ultra_texture":
      return <Activity className="h-[19px] w-[19px]" />;
    case "immersive_live":
      return <Mic2 className="h-[19px] w-[19px]" />;
    case "standard":
    default:
      return <Radio className="h-[19px] w-[19px]" />;
  }
}

/** 播放设置中的选中标记。 */
function CornerCheckBadge() {
  return (
    <span className="pointer-events-none absolute right-1.5 top-1.5 grid h-4 w-4 place-items-center rounded-full bg-[var(--cg-accent)] text-[var(--cg-on-accent)]">
      <Check className="h-2.5 w-2.5 stroke-[3.2]" />
    </span>
  );
}

export default function VideoPlayerView({
  entry,
  hasPrev,
  hasNext,
  onPrev,
  onNext,
  onClose,
  onToast,
}: VideoPlayerViewProps) {
  const reactUid = useId().replace(/:/g, "");
  const svgFilterId = `cg-cinema-filter-${reactUid}`;

  const stageRef = useRef<HTMLDivElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const hlsRef = useRef<Hls | null>(null);
  const dspRef = useRef<WebAudioDspGraph | null>(null);

  const drawerScrollRef = useRef<HTMLDivElement | null>(null);
  const qualitySecRef = useRef<HTMLDivElement | null>(null);
  const audioSecRef = useRef<HTMLDivElement | null>(null);
  const filterSecRef = useRef<HTMLDivElement | null>(null);
  const programmaticScrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const isProgrammaticScrollRef = useRef<boolean>(false);

  const hideUiTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const longPressTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const tapTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastTapRef = useRef<{ x: number; y: number } | null>(null);
  const longPressTriggeredRef = useRef(false);
  const blackScreenTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stallRecoveryTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const ffmpegSeekDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const seekHintTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const resumeSeekRef = useRef<number | null>(null);
  const streamOffsetRef = useRef<number>(0);
  const knownDurationRef = useRef<number>(0);
  const resolvedUrlRef = useRef<string>("");
  const tryFallbackRef = useRef<(reasonHint?: string) => boolean>(() => false);
  const wasPlayingBeforeSwitchRef = useRef<boolean>(true);
  const failedUrlsRef = useRef<Set<string>>(new Set());
  const playedPath = useRef("");
  const currentEntryRef = useRef<FsEntry>(entry);
  currentEntryRef.current = entry;
  const latestSnapshotRef = useRef<{ time: number; duration: number; frame: string | null }>({
    time: 0,
    duration: 0,
    frame: null,
  });
  const lastCaptureTsRef = useRef<number>(0);

  // 网盘播放器独立持久化偏好（与 View 播放器彻底隔离）
  const [prefs, setPrefs] = useState<VideoPlayerPrefs>(() => loadVideoPlayerPrefs(false));
  const prefsRef = useRef<VideoPlayerPrefs>(prefs);
  prefsRef.current = prefs;

  const updatePrefs = useCallback(
    (patch: Partial<VideoPlayerPrefs> | ((cur: VideoPlayerPrefs) => VideoPlayerPrefs)) => {
      setPrefs((prev) => {
        const rawNext = typeof patch === "function" ? patch(prev) : { ...prev, ...patch };
        return saveVideoPlayerPrefs(rawNext, false);
      });
    },
    []
  );

  const [playMeta, setPlayMeta] = useState<VideoPlaySourcesResponse | null>(null);
  const [activeSourceId, setActiveSourceId] = useState<string>("");
  const [resolvedUrl, setResolvedUrl] = useState<string>("");
  resolvedUrlRef.current = resolvedUrl;
  const [loadingSource, setLoadingSource] = useState<boolean>(true);
  const [fatalPlayError, setFatalPlayError] = useState<string | null>(null);
  const [silentReloadNonce, setSilentReloadNonce] = useState<number>(0);
  const silentReconnectCountRef = useRef<number>(0);
  const silentReconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [nativeAndroidActive, setNativeAndroidActive] = useState<boolean>(false);

  const onPrevRef = useRef(onPrev);
  onPrevRef.current = onPrev;
  const onNextRef = useRef(onNext);
  onNextRef.current = onNext;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const hasPrevRef = useRef(hasPrev);
  hasPrevRef.current = hasPrev;
  const hasNextRef = useRef(hasNext);
  hasNextRef.current = hasNext;

  const [playing, setPlaying] = useState<boolean>(false);
  const [buffering, setBuffering] = useState<boolean>(true);
  const [currentTime, setCurrentTime] = useState<number>(0);
  const {
    enabled: subtitlesEnabled,
    setEnabled: setSubtitlesEnabled,
    original: subtitleOriginal,
    translated: subtitleTranslation,
    status: subtitleStatus,
  } = useVideoSubtitles(entry.full_path, currentTime);

  useEffect(() => {
    if (!nativeAndroidActive) return;
    updateAndroidNativeSubtitles(JSON.stringify({
      fullPath: entry.full_path,
      original: subtitleOriginal,
      translated: subtitleTranslation,
      status: subtitleStatus,
    }));
  }, [nativeAndroidActive, entry.full_path, subtitleOriginal, subtitleTranslation, subtitleStatus]);
  const [bufferedTime, setBufferedTime] = useState<number>(0);
  const [duration, setDuration] = useState<number>(0);
  const [videoDims, setVideoDims] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [muted, setMuted] = useState<boolean>(false);
  const [boost2x, setBoost2x] = useState<boolean>(false);
  const [isFullscreen, setIsFullscreen] = useState<boolean>(false);
  const [compareOriginal, setCompareOriginal] = useState<boolean>(false);
  const [seekHint, setSeekHint] = useState<{ icon: "forward" | "rewind" | "play" | "pause"; label: string } | null>(null);

  // 进度条高定交互状态
  const progressBarRef = useRef<HTMLDivElement | null>(null);
  const [isScrubbing, setIsScrubbing] = useState<boolean>(false);
  const [hoverProgress, setHoverProgress] = useState<{ ratio: number; time: number } | null>(null);

  // 多音轨状态
  const [audioTracks, setAudioTracks] = useState<HlsAudioTrackItem[]>([]);
  const [activeAudioTrack, setActiveAudioTrack] = useState<number>(0);

  // 控制栏与「画质 | 音效 | 滤镜」三合一联动侧滑抽屉
  const [controlsVisible, setControlsVisible] = useState<boolean>(true);
  const [openPanel, setOpenPanel] = useState<"avf_drawer" | "speed" | null>(null);
  const [drawerTab, setDrawerTab] = useState<AvfTabKey>("quality");

  const activeSourceObj = useMemo(
    () => playMeta?.sources.find((s) => s.id === activeSourceId) ?? null,
    [playMeta, activeSourceId]
  );

  const activeSoundObj = useMemo(
    () =>
      SOUND_EFFECT_PRESETS.find((p) => p.id === prefs.soundEffect) ??
      SOUND_EFFECT_PRESETS[SOUND_EFFECT_PRESETS.length - 1],
    [prefs.soundEffect]
  );

  const activeFilterObj = useMemo(
    () =>
      VIDEO_FILTER_PRESETS.find((f) => f.id === prefs.filterId) ??
      VIDEO_FILTER_PRESETS[0],
    [prefs.filterId]
  );

  const displayQualitySources = useMemo(() => {
    const all = playMeta?.sources ?? [];
    const hasRaw = all.some((s) => s.is_raw_source);
    return all.filter((s) => {
      if (hasRaw && s.id === "openlist_raw" && !s.is_raw_source && s.id !== activeSourceId) {
        return false;
      }
      return true;
    });
  }, [playMeta, activeSourceId]);

  const featuredCloudSource = useMemo(
    () => displayQualitySources.find((s) => s.is_featured) ?? null,
    [displayQualitySources]
  );

  const gridSources = useMemo(
    () => displayQualitySources.filter((s) => !s.is_featured),
    [displayQualitySources]
  );

  // 计算实时 SVG 锐化卷积 + 动态微 HDR 曲线 + 4×5 电影滤镜矩阵
  const needsSvgFilter =
    !compareOriginal &&
    ((prefs.enhanceEnabled && prefs.enhanceStrength > 0) ||
      (prefs.filterId !== "original" && prefs.filterIntensity > 0));

  const sharpenKernel = useMemo(
    () => buildSharpenKernelMatrix(prefs.enhanceEnabled ? prefs.enhanceStrength : 0),
    [prefs.enhanceEnabled, prefs.enhanceStrength]
  );

  const toneTransfer = useMemo(
    () =>
      computeToneTransferParams(
        prefs.enhanceEnabled,
        prefs.enhanceStrength,
        activeFilterObj,
        prefs.filterIntensity
      ),
    [prefs.enhanceEnabled, prefs.enhanceStrength, activeFilterObj, prefs.filterIntensity]
  );

  const colorMatrixStr = useMemo(
    () =>
      interpolateColorMatrixString(
        activeFilterObj,
        prefs.filterId === "original" ? 0 : prefs.filterIntensity / 100
      ),
    [activeFilterObj, prefs.filterId, prefs.filterIntensity]
  );

  const flashSeekHint = useCallback(
    (icon: "forward" | "rewind" | "play" | "pause", label: string) => {
      if (seekHintTimerRef.current) clearTimeout(seekHintTimerRef.current);
      setSeekHint({ icon, label });
      seekHintTimerRef.current = setTimeout(() => {
        setSeekHint(null);
      }, 950);
    },
    []
  );

  const armAutoHide = useCallback(() => {
    setControlsVisible(true);
    if (hideUiTimerRef.current) {
      clearTimeout(hideUiTimerRef.current);
    }
    hideUiTimerRef.current = setTimeout(() => {
      setOpenPanel((curPanel) => {
        if (!curPanel && videoRef.current && !videoRef.current.paused) {
          setControlsVisible(false);
        }
        return curPanel;
      });
    }, 3400);
  }, []);

  const destroyHlsInstance = useCallback(() => {
    if (hlsRef.current) {
      try {
        hlsRef.current.destroy();
      } catch {
        // ignore
      }
      hlsRef.current = null;
    }
  }, []);

  const commitPlaybackSnapshot = useCallback((forceCapture: boolean, targetEntry?: FsEntry) => {
    const item = targetEntry || currentEntryRef.current;
    if (playedPath.current !== item.full_path) return;
    const v = videoRef.current;
    if (v) {
      const isFf = isFfmpegCompatUrl(resolvedUrlRef.current);
      const rawCur = Number.isFinite(v.currentTime) && v.currentTime >= 0 ? v.currentTime : 0;
      const globalCur = isFf ? streamOffsetRef.current + rawCur : rawCur;
      if (Number.isFinite(globalCur) && globalCur > 0) {
        latestSnapshotRef.current.time = globalCur;
      }
      const rawDur = Number.isFinite(v.duration) && v.duration > 0 ? v.duration : 0;
      const effectiveDur =
        knownDurationRef.current > 0
          ? Math.max(knownDurationRef.current, rawDur)
          : rawDur;
      if (effectiveDur > 0) {
        latestSnapshotRef.current.duration = effectiveDur;
      }
      const now = Date.now();
      if (forceCapture || now - lastCaptureTsRef.current >= 7000) {
        const captured = captureVideoFrameDataUrl(v);
        if (captured) {
          latestSnapshotRef.current.frame = captured;
          lastCaptureTsRef.current = now;
        }
      }
    }
    const { time, duration: dur, frame } = latestSnapshotRef.current;
    if (time > 0.2 || frame) {
      updateVideoPlaybackSnapshot(item, time, dur, frame);
    }
  }, []);

  useEffect(() => {
    const onVisChange = () => {
      if (document.visibilityState === "hidden") {
        commitPlaybackSnapshot(true);
      }
    };
    document.addEventListener("visibilitychange", onVisChange);
    return () => document.removeEventListener("visibilitychange", onVisChange);
  }, [commitPlaybackSnapshot]);

  // 卸载清理
  useEffect(() => {
    return () => {
      commitPlaybackSnapshot(true);
      if (hideUiTimerRef.current) clearTimeout(hideUiTimerRef.current);
      if (longPressTimerRef.current) clearTimeout(longPressTimerRef.current);
      if (tapTimerRef.current) clearTimeout(tapTimerRef.current);
      if (blackScreenTimerRef.current) clearTimeout(blackScreenTimerRef.current);
      if (stallRecoveryTimerRef.current) clearTimeout(stallRecoveryTimerRef.current);
      if (ffmpegSeekDebounceRef.current) clearTimeout(ffmpegSeekDebounceRef.current);
      if (seekHintTimerRef.current) clearTimeout(seekHintTimerRef.current);
      if (programmaticScrollTimerRef.current) clearTimeout(programmaticScrollTimerRef.current);
      if (silentReconnectTimerRef.current) clearTimeout(silentReconnectTimerRef.current);
      destroyHlsInstance();
      if (dspRef.current) {
        try {
          void dspRef.current.ctx.close();
        } catch {
          // ignore
        }
        dspRef.current = null;
      }
      try {
        window.CloudGlassAndroid?.setImmersiveFullscreen?.(false, false);
      } catch {
        // ignore
      }
      if (document.fullscreenElement) {
        void document.exitFullscreen().catch(() => {});
      }
    };
  }, [destroyHlsInstance, commitPlaybackSnapshot]);

  // 监听桌面全屏退出
  useEffect(() => {
    const onFsChange = () => {
      if (!document.fullscreenElement && !window.CloudGlassAndroid) {
        setIsFullscreen(false);
      }
    };
    document.addEventListener("fullscreenchange", onFsChange);
    return () => document.removeEventListener("fullscreenchange", onFsChange);
  }, []);

  // 按需懒加载并平滑更新 Web Audio 7 模式声学 DSP 参数
  const ensureAndApplyAudioDsp = useCallback(
    (effectId: SoundEffectId, boostVal: number) => {
      const preset =
        SOUND_EFFECT_PRESETS.find((p) => p.id === effectId) ??
        SOUND_EFFECT_PRESETS[SOUND_EFFECT_PRESETS.length - 1];

      if (effectId === "standard" && boostVal <= 1.01 && !dspRef.current) {
        return;
      }

      const v = videoRef.current;
      if (!v) return;

      let graph = dspRef.current;
      if (!graph) {
        try {
          const AudioCtxCtor =
            window.AudioContext ||
            (window as unknown as { webkitAudioContext?: typeof AudioContext })
              .webkitAudioContext;
          if (!AudioCtxCtor) return;
          const ctx = new AudioCtxCtor();
          const source = ctx.createMediaElementSource(v);

          const hp = ctx.createBiquadFilter();
          hp.type = "highpass";
          hp.frequency.value = 20;

          const bass = ctx.createBiquadFilter();
          bass.type = "lowshelf";
          bass.frequency.value = 85;

          const vocal = ctx.createBiquadFilter();
          vocal.type = "peaking";
          vocal.frequency.value = 2300;
          vocal.Q.value = 1.1;

          const presence = ctx.createBiquadFilter();
          presence.type = "peaking";
          presence.frequency.value = 4800;
          presence.Q.value = 1.2;

          const air = ctx.createBiquadFilter();
          air.type = "highshelf";
          air.frequency.value = 9500;

          const splitter = ctx.createChannelSplitter(2);
          const merger = ctx.createChannelMerger(2);
          const ambientDelayL = ctx.createDelay(0.1);
          const ambientDelayR = ctx.createDelay(0.1);
          const ambientLp = ctx.createBiquadFilter();
          ambientLp.type = "lowpass";
          ambientLp.frequency.value = 5200;
          const ambientWetGain = ctx.createGain();
          ambientWetGain.gain.value = 0;

          const compressor = ctx.createDynamicsCompressor();
          compressor.knee.value = 14;
          compressor.attack.value = 0.004;
          compressor.release.value = 0.18;

          const masterGain = ctx.createGain();
          masterGain.gain.value = 1.0;

          source.connect(hp);
          hp.connect(bass);
          bass.connect(vocal);
          vocal.connect(presence);
          presence.connect(air);
          air.connect(compressor);

          air.connect(ambientLp);
          ambientLp.connect(splitter);
          splitter.connect(ambientDelayL, 0);
          splitter.connect(ambientDelayR, 1);
          ambientDelayL.connect(merger, 0, 1);
          ambientDelayR.connect(merger, 0, 0);
          merger.connect(ambientWetGain);
          ambientWetGain.connect(compressor);

          compressor.connect(masterGain);
          masterGain.connect(ctx.destination);

          graph = {
            ctx,
            hp,
            bass,
            vocal,
            presence,
            air,
            ambientDelayL,
            ambientDelayR,
            ambientWetGain,
            compressor,
            masterGain,
          };
          dspRef.current = graph;
        } catch {
          return;
        }
      }

      if (graph.ctx.state === "suspended") {
        void graph.ctx.resume().catch(() => {});
      }

      const now = graph.ctx.currentTime;
      const tau = 0.035;
      graph.hp.frequency.setTargetAtTime(preset.hpFreq, now, tau);
      graph.bass.gain.setTargetAtTime(preset.bassGain, now, tau);
      graph.vocal.gain.setTargetAtTime(preset.vocalGain, now, tau);
      graph.presence.gain.setTargetAtTime(preset.presenceGain, now, tau);
      graph.air.gain.setTargetAtTime(preset.airGain, now, tau);
      graph.ambientDelayL.delayTime.setTargetAtTime(preset.ambientDelaySec, now, tau);
      graph.ambientDelayR.delayTime.setTargetAtTime(preset.ambientDelaySec * 1.38, now, tau);
      graph.ambientWetGain.gain.setTargetAtTime(preset.ambientWet, now, tau);
      graph.compressor.threshold.setTargetAtTime(preset.compThreshold, now, tau);
      graph.compressor.ratio.setTargetAtTime(preset.compRatio, now, tau);
      graph.masterGain.gain.setTargetAtTime(preset.makeupGain * boostVal, now, tau);
    },
    []
  );

  useEffect(() => {
    ensureAndApplyAudioDsp(prefs.soundEffect, prefs.volumeBoost);
  }, [prefs.soundEffect, prefs.volumeBoost, ensureAndApplyAudioDsp]);

  // Android 原生影院播放器事件回传监听（进度 / 偏好同步 / 切集 / 退出封面帧 / 异常降级）
  useEffect(() => {
    if (!isAndroidNativeVideoPlayerAvailable()) return;
    window.__onAndroidNativeVideoEvent = (payloadJson: string) => {
      try {
        const evt = JSON.parse(payloadJson) as {
          type?: string;
          played?: boolean;
          fullPath?: string;
          currentTime?: number;
          duration?: number;
          frameDataUrl?: string;
          error?: string;
          prefs?: Partial<VideoPlayerPrefs>;
          subtitlesEnabled?: boolean;
        };

        if (evt.fullPath && evt.fullPath !== currentEntryRef.current.full_path) return;
        if (evt.type === "subtitles") {
          if (evt.fullPath !== currentEntryRef.current.full_path) return;
          if (typeof evt.subtitlesEnabled === "boolean") {
            setSubtitlesEnabled(evt.fullPath, evt.subtitlesEnabled);
          }
          if (typeof evt.currentTime === "number" && Number.isFinite(evt.currentTime)) {
            setCurrentTime(evt.currentTime);
          }
          return;
        }

        if (evt.prefs) {
          const synced = saveVideoPlayerPrefs(sanitizeVideoPlayerPrefs(evt.prefs), false);
          setPrefs(synced);
        }

        const curEntry = currentEntryRef.current;
        const pos =
          typeof evt.currentTime === "number" && Number.isFinite(evt.currentTime)
            ? evt.currentTime
            : 0;
        const dur =
          typeof evt.duration === "number" && Number.isFinite(evt.duration)
            ? evt.duration
            : 0;
        const frame = evt.frameDataUrl || null;

        if (evt.played && pos > 0) {
          latestSnapshotRef.current = {
            time: pos > 0 ? pos : latestSnapshotRef.current.time,
            duration: dur > 0 ? dur : latestSnapshotRef.current.duration,
            frame: frame || latestSnapshotRef.current.frame,
          };
          updateVideoPlaybackSnapshot(curEntry, pos, dur, frame);
        }

        if (evt.type === "prev") {
          onPrevRef.current();
        } else if (evt.type === "next") {
          onNextRef.current();
        } else if (evt.type === "closed") {
          setNativeAndroidActive(false);
          onCloseRef.current();
        } else if (evt.type === "error") {
          setNativeAndroidActive(false);
          if (evt.error) {
            onToast(`原生播放器降级回退：${evt.error}`);
          }
        }
      } catch {
        // ignore malformed bridge event
      }
    };
    return () => {
      delete window.__onAndroidNativeVideoEvent;
      closeAndroidNativeVideoPlayer();
    };
  }, [onToast, setSubtitlesEnabled]);

  // 切换视频归零静默重连计数，并在网络恢复在线时自动静默重连
  useEffect(() => {
    silentReconnectCountRef.current = 0;
    if (silentReconnectTimerRef.current) {
      clearTimeout(silentReconnectTimerRef.current);
      silentReconnectTimerRef.current = null;
    }
  }, [entry.full_path]);

  useEffect(() => {
    const onOnline = () => {
      if (fatalPlayError) {
        silentReconnectCountRef.current = 0;
        setFatalPlayError(null);
        setSilentReloadNonce((n) => n + 1);
      }
    };
    window.addEventListener("online", onOnline);
    return () => window.removeEventListener("online", onOnline);
  }, [fatalPlayError]);

  // 1. 加载视频全档位清晰度与本地安全媒体网关直链，恢复断点与跨端画质/音效/滤镜偏好
  useEffect(() => {
    let cancelled = false;
    const activeEntrySnapshot = entry;
    playedPath.current = "";
    destroyHlsInstance();
    failedUrlsRef.current.clear();
    setLoadingSource(true);
    setBuffering(true);
    setFatalPlayError(null);
    setPlaying(false);
    setCurrentTime(0);
    setBufferedTime(0);
    setDuration(0);
    setVideoDims({ w: 0, h: 0 });
    setAudioTracks([]);
    setActiveAudioTrack(0);
    setOpenPanel(null);
    setResolvedUrl("");
    setActiveSourceId("");
    resumeSeekRef.current = null;
    streamOffsetRef.current = 0;
    knownDurationRef.current = 0;
    latestSnapshotRef.current = { time: 0, duration: 0, frame: null };
    lastCaptureTsRef.current = 0;

    const useNativeAndroid = isAndroidNativeVideoPlayerAvailable();
    const resumePromise = getVideoResumeInfo(entry.full_path).catch(() => null);

    (async () => {
      const extFallback = entry.name.split(".").pop()?.toLowerCase() || "mp4";
      // 阶段 1（0~2ms 极速快启动）：并行取本地网关快启地址与历史续播断点，零阻塞！
      const [fastStart, resumeInfo] = await Promise.all([
        invoke<VideoFastStartResponse>("fs_get_video_fast_start", {
          fullPath: entry.offlinePath ?? entry.full_path,
        }).catch(() => null),
        Promise.resolve(peekVideoResumeInfo(entry.full_path)).then(
          (instant) =>
            instant ??
            Promise.race([
              resumePromise,
              new Promise<null>((r) => setTimeout(() => r(null), 90)),
            ])
        ),
      ]);
      if (cancelled) return;

      const resumeSec =
        resumeInfo &&
        resumeInfo.playbackTime > 3 &&
        (resumeInfo.duration <= 0 || resumeInfo.playbackTime < resumeInfo.duration - 5)
          ? resumeInfo.playbackTime
          : 0;

      if (resumeInfo?.lastFrameDataUrl) {
        latestSnapshotRef.current.frame = resumeInfo.lastFrameDataUrl;
      }
      const initialKnownDur = Math.max(
        resumeInfo?.duration && Number.isFinite(resumeInfo.duration) ? resumeInfo.duration : 0,
        fastStart?.duration_sec && Number.isFinite(fastStart.duration_sec)
          ? fastStart.duration_sec
          : 0,
        fastStart?.cached_sources?.duration_sec &&
          Number.isFinite(fastStart.cached_sources.duration_sec)
          ? fastStart.cached_sources.duration_sec
          : 0
      );
      if (initialKnownDur > 0) {
        knownDurationRef.current = initialKnownDur;
        latestSnapshotRef.current.duration = initialKnownDur;
        setDuration(initialKnownDur);
      }

      const buildInstantSource = (url: string): VideoQualitySource => {
        const isFf = Boolean(fastStart?.is_ffmpeg_compat) || isFfmpegCompatUrl(url);
        return {
          id: fastStart?.instant_source_id || (isFf ? "local_ffmpeg_compat" : "openlist_raw"),
          label: fastStart?.instant_label || (isFf ? "原画极速" : "原画母片"),
          sub_label:
            fastStart?.instant_sub_label || `${extFallback.toUpperCase()} 原始无损直链`,
          badge: isFf
            ? "原画"
            : fastStart?.instant_source_id === "svip_raw"
              ? "SVIP"
              : "原画",
          url,
          is_hls: url.toLowerCase().includes(".m3u8"),
          is_featured: false,
          hdr_enhance: false,
          container_ext: isFf ? "mp4" : fastStart?.container_ext || extFallback,
          fps: 0,
          size_bytes: entry.size || 0,
          width: 0,
          height: 0,
          is_raw_source: !isFf,
          is_compat_transcode: isFf,
        };
      };

      const applyDesktopStartTarget = (
        srcId: string,
        rawUrl: string,
        seekSec: number
      ) => {
        if (isFfmpegCompatUrl(rawUrl)) {
          streamOffsetRef.current = seekSec > 3 ? seekSec : 0;
          resumeSeekRef.current = null;
          if (seekSec > 3) {
            setCurrentTime(seekSec);
            latestSnapshotRef.current.time = seekSec;
            onToast(`已为您续播至 ${formatClock(seekSec)}`);
          }
          setActiveSourceId(srcId);
          setResolvedUrl(withFfmpegStartParam(rawUrl, seekSec > 3 ? seekSec : 0));
        } else {
          streamOffsetRef.current = 0;
          if (seekSec > 3) {
            resumeSeekRef.current = seekSec;
            setCurrentTime(seekSec);
            latestSnapshotRef.current.time = seekSec;
            onToast(`已为您续播至 ${formatClock(seekSec)}`);
          }
          setActiveSourceId(srcId);
          setResolvedUrl(rawUrl);
        }
      };

      // Android 原生全能 ExoPlayer（硬解 MKV/MP4/HEVC + FFmpeg 全音频）：永远 0ms 立即起播，绝不阻塞等云端转码接口！
      if (useNativeAndroid) {
        let immediateSources: VideoQualitySource[] = [];
        let immediateDefaultId = "";
        let immediateAudioNote = "内置原生硬解 + 全音频解码内核 · 原画直通";

        if (fastStart?.cached_sources && fastStart.cached_sources.sources.length > 0) {
          immediateSources = fastStart.cached_sources.sources;
          immediateDefaultId =
            fastStart.cached_sources.default_source_id || immediateSources[0].id;
          immediateAudioNote = fastStart.cached_sources.audio_note || immediateAudioNote;
          setPlayMeta(fastStart.cached_sources);
        } else {
          const instantUrl =
            fastStart?.instant_url ||
            (await invoke<string>("fs_get_gateway_stream_url", {
              fullPath: entry.full_path,
            }).catch(() => entry.stream_url));
          if (cancelled) return;
          if (instantUrl) {
            const single = buildInstantSource(instantUrl);
            immediateSources = [single];
            immediateDefaultId = single.id;
          }
        }

        if (immediateSources.length > 0) {
          const payload = JSON.stringify({
            fullPath: entry.full_path,
            title: entry.name,
            driveKind: entry.drive_kind,
            playerMode: "cloud",
            viewMode: false,
            sizeLabel: formatBytes(entry.size),
            audioNote: immediateAudioNote,
            hasPrev: hasPrevRef.current,
            hasNext: hasNextRef.current,
            resumeSec,
            durationSec: initialKnownDur,
            defaultSourceId: immediateDefaultId,
            sources: immediateSources,
            prefs: prefsRef.current,
          });
          const launched = openAndroidNativeVideoPlayer(payload);
          if (launched) {
            setNativeAndroidActive(true);
            setLoadingSource(false);
            setBuffering(false);

            // 阶段 2（后台零打断异步补全多清晰度抽屉列表，如 4K / 2K / 超清 1080P / 至臻影音）
            if (!entry.offlinePath && !fastStart?.cached_sources) {
              void invoke<VideoPlaySourcesResponse>("fs_get_video_play_sources", {
                fullPath: entry.full_path,
              })
                .then((fullRes) => {
                  if (cancelled || !fullRes || fullRes.sources.length === 0) return;
                  setPlayMeta(fullRes);
                  updateAndroidNativeVideoSources(
                    JSON.stringify({
                      fullPath: entry.full_path,
                      audioNote: fullRes.audio_note || "",
                      durationSec: fullRes.duration_sec,
                      defaultSourceId: fullRes.default_source_id || fullRes.sources[0].id,
                      sources: fullRes.sources,
                    })
                  );
                })
                .catch(() => {});
            }
            return;
          }
        }
      }

      // 桌面 WebView2 端：
      setNativeAndroidActive(false);

      // 情形 A：已命中多画质缓存 -> 0ms 直接完整起播（带精确断点续播）
      if (fastStart?.cached_sources && fastStart.cached_sources.sources.length > 0) {
        const res = fastStart.cached_sources;
        setPlayMeta(res);
        const defSrc =
          res.sources.find((s) => s.id === res.default_source_id) || res.sources[0];
        if (defSrc) {
          applyDesktopStartTarget(defSrc.id, defSrc.url, resumeSec);
        }
        setLoadingSource(false);
        armAutoHide();
        return;
      }

      // 情形 B：原生 Web 友好容器 (MP4/M4V/WEBM/MOV) 或桌面端内置 FFmpeg 原画无损秒拖流 -> 0ms 立即起播，后台无感补全画质菜单与精确总时长！
      if (
        fastStart &&
        (fastStart.web_native_friendly || fastStart.is_ffmpeg_compat) &&
        fastStart.instant_url
      ) {
        const instantSrc = buildInstantSource(fastStart.instant_url);
        setPlayMeta({
          default_source_id: instantSrc.id,
          drive_kind: fastStart.drive_kind,
          quark_svip_unlocked: fastStart.drive_kind === "quark",
          audio_note: fastStart.is_ffmpeg_compat
            ? "内置原画极速无损解封装 · 秒开秒拖（正在后台载入更多清晰度...）"
            : "原画极速直通（正在后台载入更多清晰度...）",
          sources: [instantSrc],
          duration_sec: initialKnownDur > 0 ? initialKnownDur : null,
        });
        applyDesktopStartTarget(instantSrc.id, instantSrc.url, resumeSec);
        setLoadingSource(false);
        armAutoHide();

        if (entry.offlinePath) return;
        void invoke<VideoPlaySourcesResponse>("fs_get_video_play_sources", {
          fullPath: entry.full_path,
        })
          .then((fullRes) => {
            if (cancelled || !fullRes || fullRes.sources.length === 0) return;
            if (
              fullRes.duration_sec &&
              Number.isFinite(fullRes.duration_sec) &&
              fullRes.duration_sec > 0
            ) {
              knownDurationRef.current = Math.max(
                knownDurationRef.current,
                fullRes.duration_sec
              );
              latestSnapshotRef.current.duration = knownDurationRef.current;
              setDuration(knownDurationRef.current);
            }
            // 无感补全画质选项列表，绝不触发 <video> 重载中断播放！
            setPlayMeta((prev) => {
              const curCleanUrl = stripFfmpegStartParam(instantSrc.url);
              const hasCurrent = fullRes.sources.some(
                (s) =>
                  stripFfmpegStartParam(s.url) === curCleanUrl || s.id === instantSrc.id
              );
              return {
                ...fullRes,
                sources: hasCurrent
                  ? fullRes.sources
                  : [...fullRes.sources, ...(prev?.sources ?? [])],
              };
            });
          })
          .catch(() => {});
        return;
      }

      // 情形 C：无 FFmpeg 时的兜底完整解析
      let resolvedMeta: VideoPlaySourcesResponse | null = null;
      let fallbackDirectUrl = fastStart?.instant_url || "";
      try {
        const res = await invoke<VideoPlaySourcesResponse>("fs_get_video_play_sources", {
          fullPath: entry.full_path,
        });
        if (cancelled) return;
        resolvedMeta = res;
        if (res.duration_sec && Number.isFinite(res.duration_sec) && res.duration_sec > 0) {
          knownDurationRef.current = Math.max(knownDurationRef.current, res.duration_sec);
          latestSnapshotRef.current.duration = knownDurationRef.current;
          setDuration(knownDurationRef.current);
        }
        setPlayMeta(res);
      } catch {
        if (cancelled) return;
        if (!fallbackDirectUrl) {
          try {
            fallbackDirectUrl = await invoke<string>("fs_get_gateway_stream_url", {
              fullPath: entry.full_path,
            });
          } catch {
            fallbackDirectUrl = entry.stream_url;
          }
        }
      }

      if (cancelled) return;
      if (resolvedMeta) {
        const defSrc =
          resolvedMeta.sources.find((s) => s.id === resolvedMeta.default_source_id) ||
          resolvedMeta.sources[0];
        if (defSrc) {
          applyDesktopStartTarget(defSrc.id, defSrc.url, resumeSec);
        } else {
          applyDesktopStartTarget("openlist_raw", fallbackDirectUrl || entry.stream_url, resumeSec);
        }
      } else {
        setPlayMeta(null);
        applyDesktopStartTarget("openlist_raw", fallbackDirectUrl || entry.stream_url, resumeSec);
      }
      if (!cancelled) {
        setLoadingSource(false);
        armAutoHide();
      }
    })();

    return () => {
      cancelled = true;
      commitPlaybackSnapshot(true, activeEntrySnapshot);
      if (tapTimerRef.current) clearTimeout(tapTimerRef.current);
      if (ffmpegSeekDebounceRef.current) clearTimeout(ffmpegSeekDebounceRef.current);
      tapTimerRef.current = null;
      lastTapRef.current = null;
    };
  }, [entry, silentReloadNonce, armAutoHide, destroyHlsInstance, commitPlaybackSnapshot, onToast]);

  // 多源智能降级自愈链
  const tryFallbackToNextWorkingSource = useCallback(
    (reasonHint?: string) => {
      if (!resolvedUrl) return false;
      failedUrlsRef.current.add(stripFfmpegStartParam(resolvedUrl));

      if (playMeta && playMeta.sources.length > 0) {
        const candidates = playMeta.sources.filter(
          (s) => s.url && !failedUrlsRef.current.has(stripFfmpegStartParam(s.url))
        );
        const isCodecBlackScreen = Boolean(
          reasonHint && (reasonHint.includes("硬解") || reasonHint.includes("超时"))
        );
        const nextSrc =
          (isCodecBlackScreen
            ? candidates.find((s) => s.id === "local_ffmpeg_transcode") ||
              candidates.find((s) => s.id === "local_ffmpeg_compat") ||
              candidates.find(
                (s) =>
                  s.is_hls ||
                  s.id.startsWith("ol_preview_") ||
                  s.id.startsWith("quark_")
              )
            : candidates.find((s) => s.is_compat_transcode) ||
              candidates.find(
                (s) => s.container_ext === "mp4" || s.container_ext === "m3u8"
              )) || candidates[0];

        if (nextSrc) {
          const v = videoRef.current;
          const curGlobal = v
            ? isFfmpegCompatUrl(resolvedUrl)
              ? streamOffsetRef.current + (Number.isFinite(v.currentTime) ? v.currentTime : 0)
              : Number.isFinite(v.currentTime)
                ? v.currentTime
                : 0
            : latestSnapshotRef.current.time;
          const targetStart = curGlobal > 1 ? curGlobal : 0;

          setActiveSourceId(nextSrc.id);
          if (isFfmpegCompatUrl(nextSrc.url)) {
            streamOffsetRef.current = targetStart;
            resumeSeekRef.current = null;
            setResolvedUrl(withFfmpegStartParam(nextSrc.url, targetStart));
          } else {
            streamOffsetRef.current = 0;
            resumeSeekRef.current = targetStart > 1 ? targetStart : null;
            setResolvedUrl(nextSrc.url);
          }
          setBuffering(true);
          setFatalPlayError(null);
          return true;
        }
      }

      // 候选源全部中断时先在后台静默重新拉取最新直链续播（最多 2 次），零提示、零错误弹窗
      if (silentReconnectCountRef.current < 2) {
        const attempt = silentReconnectCountRef.current;
        silentReconnectCountRef.current += 1;
        commitPlaybackSnapshot(false);
        failedUrlsRef.current.clear();
        setBuffering(true);
        setFatalPlayError(null);
        if (silentReconnectTimerRef.current) {
          clearTimeout(silentReconnectTimerRef.current);
        }
        silentReconnectTimerRef.current = setTimeout(() => {
          setSilentReloadNonce((n) => n + 1);
        }, attempt === 0 ? 700 : 1600);
        return true;
      }

      setBuffering(false);
      setPlaying(false);
      setFatalPlayError(
        "当前视频流连接受限或编码暂无法渲染，可点击重试连接，或使用外部播放器打开"
      );
      return false;
    },
    [playMeta, resolvedUrl, commitPlaybackSnapshot]
  );
  tryFallbackRef.current = tryFallbackToNextWorkingSource;

  // 2. 挂载流地址到 <video> 或 hls.js MSE 引擎（严格仅在 resolvedUrl 或 isHlsStream 真实改变时执行，彻底杜绝后台补全画质列表打断起播！）
  const isCurrentSourceHls =
    Boolean(activeSourceObj?.is_hls) || resolvedUrl.toLowerCase().includes(".m3u8");

  useEffect(() => {
    const v = videoRef.current;
    if (!v || !resolvedUrl) return;

    destroyHlsInstance();
    setFatalPlayError(null);
    setBuffering(true);

    if (isCurrentSourceHls && Hls.isSupported()) {
      const hls = new Hls({
        enableWorker: true,
        lowLatencyMode: false,
        maxBufferLength: 45,
        maxMaxBufferLength: 90,
        startLevel: -1,
        manifestLoadingMaxRetry: 3,
        levelLoadingMaxRetry: 3,
        fragLoadingMaxRetry: 4,
      });
      hlsRef.current = hls;

      let mediaRecoveryTried = false;
      let networkRecoveryTried = false;

      hls.on(Hls.Events.MANIFEST_PARSED, () => {
        if (hls.audioTracks && hls.audioTracks.length > 1) {
          setAudioTracks(
            hls.audioTracks.map((t, idx) => ({
              id: idx,
              name: t.name || t.lang || `音轨 ${idx + 1}`,
              lang: t.lang || "",
            }))
          );
          setActiveAudioTrack(hls.audioTrack >= 0 ? hls.audioTrack : 0);
        } else {
          setAudioTracks([]);
        }

        v.playbackRate = boost2x ? 2.0 : prefsRef.current.playbackRate;
        if (resumeSeekRef.current !== null && resumeSeekRef.current > 0) {
          try {
            v.currentTime = resumeSeekRef.current;
          } catch {
            // ignore
          }
          resumeSeekRef.current = null;
        }
        if (wasPlayingBeforeSwitchRef.current) {
          if (dspRef.current?.ctx.state === "suspended") {
            void dspRef.current.ctx.resume().catch(() => {});
          }
          void v.play().catch((err: unknown) => {
            if (err && (err as { name?: string }).name === "NotAllowedError") {
              setPlaying(false);
              setBuffering(false);
              setControlsVisible(true);
            }
          });
        }
      });

      hls.on(Hls.Events.AUDIO_TRACK_SWITCHED, (_evt, data) => {
        setActiveAudioTrack(data.id);
      });

      hls.on(Hls.Events.ERROR, (_evt, data) => {
        if (!data.fatal) return;
        if (data.type === Hls.ErrorTypes.NETWORK_ERROR && !networkRecoveryTried) {
          networkRecoveryTried = true;
          hls.startLoad();
          return;
        }
        if (data.type === Hls.ErrorTypes.MEDIA_ERROR && !mediaRecoveryTried) {
          mediaRecoveryTried = true;
          hls.recoverMediaError();
          return;
        }
        destroyHlsInstance();
        tryFallbackRef.current("当前转码流连接受限");
      });

      hls.loadSource(resolvedUrl);
      hls.attachMedia(v);

      return () => destroyHlsInstance();
    }

    setAudioTracks([]);
    v.src = resolvedUrl;
    v.load();
    if (wasPlayingBeforeSwitchRef.current) {
      if (dspRef.current?.ctx.state === "suspended") {
        void dspRef.current.ctx.resume().catch(() => {});
      }
      void v.play().catch((err: unknown) => {
        if (err && (err as { name?: string }).name === "NotAllowedError") {
          setPlaying(false);
          setBuffering(false);
          setControlsVisible(true);
        }
      });
    }
  }, [resolvedUrl, isCurrentSourceHls, destroyHlsInstance]);

  // 3. 有声黑屏检测自愈
  useEffect(() => {
    if (blackScreenTimerRef.current) {
      clearTimeout(blackScreenTimerRef.current);
      blackScreenTimerRef.current = null;
    }
    if (!playing || !resolvedUrl) return;

    blackScreenTimerRef.current = setTimeout(() => {
      const v = videoRef.current;
      if (
        v &&
        !v.paused &&
        v.readyState >= 2 &&
        v.currentTime >= 0.8 &&
        v.videoWidth === 0 &&
        v.videoHeight === 0
      ) {
        tryFallbackRef.current("检测到母片视频轨需兼容硬解");
      }
    }, 1500);

    return () => {
      if (blackScreenTimerRef.current) {
        clearTimeout(blackScreenTimerRef.current);
        blackScreenTimerRef.current = null;
      }
    };
  }, [playing, resolvedUrl]);

  // 4. 首帧/缓冲卡死超时自愈（9 秒未推进则自动切至下一兼容流，彻底杜绝无限转圈）
  useEffect(() => {
    if (stallRecoveryTimerRef.current) {
      clearTimeout(stallRecoveryTimerRef.current);
      stallRecoveryTimerRef.current = null;
    }
    if (nativeAndroidActive || loadingSource || !buffering || fatalPlayError || !resolvedUrl) {
      return;
    }
    const startRawTime = videoRef.current?.currentTime ?? 0;
    stallRecoveryTimerRef.current = setTimeout(() => {
      const v = videoRef.current;
      if (!v || v.paused) return;
      const progressed = Math.abs((v.currentTime || 0) - startRawTime) > 0.08;
      if (!progressed && v.readyState < 3) {
        tryFallbackRef.current("当前视频流缓冲超时");
      }
    }, 9000);

    return () => {
      if (stallRecoveryTimerRef.current) {
        clearTimeout(stallRecoveryTimerRef.current);
        stallRecoveryTimerRef.current = null;
      }
    };
  }, [nativeAndroidActive, loadingSource, buffering, fatalPlayError, resolvedUrl]);

  // 同步播放倍速
  useEffect(() => {
    const v = videoRef.current;
    if (!v) return;
    v.playbackRate = boost2x ? 2.0 : prefs.playbackRate;
  }, [prefs.playbackRate, boost2x, resolvedUrl]);

  const togglePlay = useCallback(() => {
    const v = videoRef.current;
    if (!v) return;
    triggerHaptic("light");
    if (dspRef.current?.ctx.state === "suspended") {
      void dspRef.current.ctx.resume().catch(() => {});
    }
    if (v.paused) {
      wasPlayingBeforeSwitchRef.current = true;
      void v.play().catch(() => {});
      flashSeekHint("play", "继续播放");
    } else {
      wasPlayingBeforeSwitchRef.current = false;
      v.pause();
      flashSeekHint("pause", "已暂停");
    }
    armAutoHide();
  }, [armAutoHide, flashSeekHint]);

  const enterOrExitFullscreen = useCallback(
    async (next?: boolean) => {
      const target = typeof next === "boolean" ? next : !isFullscreen;
      const v = videoRef.current;
      const isLandscapeVideo =
        !v || !v.videoWidth || !v.videoHeight || v.videoWidth >= v.videoHeight;

      if (window.CloudGlassAndroid?.setImmersiveFullscreen) {
        window.CloudGlassAndroid.setImmersiveFullscreen(target, isLandscapeVideo);
        setIsFullscreen(target);
        armAutoHide();
        return;
      }

      try {
        if (target) {
          if (stageRef.current?.requestFullscreen) {
            await stageRef.current.requestFullscreen();
          }
          setIsFullscreen(true);
        } else {
          if (document.fullscreenElement) {
            await document.exitFullscreen();
          }
          setIsFullscreen(false);
        }
      } catch {
        setIsFullscreen(target);
      }
      armAutoHide();
    },
    [isFullscreen, armAutoHide]
  );

  // 全局时间轴精准 Seek（同时支持原生 MP4/HLS 与本地 FFmpeg 无损秒拖流）
  const seekToGlobalTime = useCallback(
    (targetSec: number, debounceFfmpeg = false) => {
      const v = videoRef.current;
      const totalDur = Math.max(
        duration,
        knownDurationRef.current,
        v && Number.isFinite(v.duration) ? v.duration : 0
      );
      const clamped =
        totalDur > 0 ? Math.max(0, Math.min(totalDur - 0.5, targetSec)) : Math.max(0, targetSec);
      setCurrentTime(clamped);
      latestSnapshotRef.current.time = clamped;

      const curUrl = resolvedUrlRef.current;
      if (!isFfmpegCompatUrl(curUrl)) {
        if (v) {
          try {
            v.currentTime = clamped;
          } catch {
            // ignore
          }
        }
        return;
      }

      // 本地 FFmpeg 流：若目标点已在当前流缓冲区内，直接 0ms 本地瞬跳；否则无缝重启 `-ss` 秒跳
      const localTarget = clamped - streamOffsetRef.current;
      if (v && localTarget >= 0 && v.buffered.length > 0) {
        for (let i = 0; i < v.buffered.length; i++) {
          if (localTarget >= v.buffered.start(i) && localTarget <= v.buffered.end(i) - 0.35) {
            try {
              v.currentTime = localTarget;
              return;
            } catch {
              // fallback to stream restart
            }
          }
        }
      }

      const commitRestart = () => {
        wasPlayingBeforeSwitchRef.current = true;
        streamOffsetRef.current = clamped;
        resumeSeekRef.current = null;
        setBuffering(true);
        setBufferedTime(clamped);
        const nextUrl = withFfmpegStartParam(curUrl, clamped);
        if (nextUrl === resolvedUrlRef.current) {
          // 相同时间点强制刷新微调 0.01s 以触发重载
          setResolvedUrl(withFfmpegStartParam(curUrl, clamped + 0.01));
        } else {
          setResolvedUrl(nextUrl);
        }
      };

      if (ffmpegSeekDebounceRef.current) {
        clearTimeout(ffmpegSeekDebounceRef.current);
        ffmpegSeekDebounceRef.current = null;
      }
      if (debounceFfmpeg) {
        ffmpegSeekDebounceRef.current = setTimeout(commitRestart, 160);
      } else {
        commitRestart();
      }
    },
    [duration]
  );

  // 桌面键盘专业快捷键（Space / ← / → / ↑ / ↓ / F / M）
  useEffect(() => {
    if (nativeAndroidActive) return;
    const onKeyDown = (e: KeyboardEvent) => {
      const tag = (e.target as HTMLElement | null)?.tagName?.toLowerCase();
      if (tag === "input" || tag === "textarea") return;
      const v = videoRef.current;
      if (!v) return;
      const curGlobal = isFfmpegCompatUrl(resolvedUrlRef.current)
        ? latestSnapshotRef.current.time || streamOffsetRef.current + (v.currentTime || 0)
        : v.currentTime || 0;
      const maxDur = Math.max(duration, knownDurationRef.current, Number.isFinite(v.duration) ? v.duration : 0);
      if (e.code === "Space") {
        e.preventDefault();
        togglePlay();
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        const t = Math.max(0, curGlobal - 5);
        seekToGlobalTime(t, true);
        flashSeekHint("rewind", `-5s · ${formatClock(t)}`);
        armAutoHide();
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        const t = maxDur > 0 ? Math.min(maxDur - 0.5, curGlobal + 5) : curGlobal + 5;
        seekToGlobalTime(t, true);
        flashSeekHint("forward", `+5s · ${formatClock(t)}`);
        armAutoHide();
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        v.volume = Math.min(1, +(v.volume + 0.1).toFixed(2));
        setMuted(false);
        onToast(`音量 ${Math.round(v.volume * 100)}%`);
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        v.volume = Math.max(0, +(v.volume - 0.1).toFixed(2));
        onToast(`音量 ${Math.round(v.volume * 100)}%`);
      } else if (e.key === "f" || e.key === "F") {
        e.preventDefault();
        void enterOrExitFullscreen();
      } else if (e.key === "m" || e.key === "M") {
        e.preventDefault();
        setMuted((m) => !m);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [nativeAndroidActive, duration, togglePlay, seekToGlobalTime, flashSeekHint, armAutoHide, enterOrExitFullscreen, onToast]);

  const handleVideoTap = (e: React.MouseEvent<HTMLVideoElement>) => {
    if (longPressTriggeredRef.current) {
      longPressTriggeredRef.current = false;
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    const ratioX = rect.width > 0 ? (e.clientX - rect.left) / rect.width : 0.5;

    const lastTap = lastTapRef.current;
    if (
      tapTimerRef.current &&
      lastTap &&
      Math.hypot(e.clientX - lastTap.x, e.clientY - lastTap.y) <= 36
    ) {
      clearTimeout(tapTimerRef.current);
      tapTimerRef.current = null;
      lastTapRef.current = null;
      setOpenPanel(null);
      const v = videoRef.current;
      const curGlobal = v
        ? isFfmpegCompatUrl(resolvedUrlRef.current)
          ? latestSnapshotRef.current.time || streamOffsetRef.current + (v.currentTime || 0)
          : v.currentTime || 0
        : 0;
      const maxDur = Math.max(
        duration,
        knownDurationRef.current,
        v && Number.isFinite(v.duration) ? v.duration : 0
      );
      if (v && ratioX < 0.28) {
        const nextT = Math.max(0, curGlobal - 10);
        seekToGlobalTime(nextT, true);
        flashSeekHint("rewind", `快退 10 秒 · ${formatClock(nextT)}`);
        armAutoHide();
      } else if (v && ratioX > 0.72) {
        const nextT = maxDur > 0 ? Math.min(maxDur - 0.5, curGlobal + 10) : curGlobal + 10;
        seekToGlobalTime(nextT, true);
        flashSeekHint("forward", `快进 10 秒 · ${formatClock(nextT)}`);
        armAutoHide();
      } else {
        togglePlay();
      }
      return;
    }
    if (tapTimerRef.current) clearTimeout(tapTimerRef.current);
    lastTapRef.current = { x: e.clientX, y: e.clientY };
    tapTimerRef.current = setTimeout(() => {
      tapTimerRef.current = null;
      lastTapRef.current = null;
      if (openPanel) {
        setOpenPanel(null);
        return;
      }
      if (controlsVisible) {
        if (hideUiTimerRef.current) clearTimeout(hideUiTimerRef.current);
        setControlsVisible(false);
      } else {
        armAutoHide();
      }
    }, 260);
  };

  // 三合一连续滚动抽屉：Tab 平滑锚点跳转 + 滚动联动
  const scrollDrawerToTab = useCallback((tab: AvfTabKey, behavior: ScrollBehavior = "smooth") => {
    setDrawerTab(tab);
    const scroller = drawerScrollRef.current;
    if (!scroller) return;
    const targetEl =
      tab === "quality"
        ? qualitySecRef.current
        : tab === "audio"
          ? audioSecRef.current
          : filterSecRef.current;
    if (!targetEl) return;
    isProgrammaticScrollRef.current = true;
    if (programmaticScrollTimerRef.current) {
      clearTimeout(programmaticScrollTimerRef.current);
    }
    scroller.scrollTo({
      top: Math.max(0, targetEl.offsetTop - 8),
      behavior,
    });
    programmaticScrollTimerRef.current = setTimeout(() => {
      isProgrammaticScrollRef.current = false;
    }, 340);
  }, []);

  const openAvfDrawer = useCallback(
    (tab: AvfTabKey) => {
      triggerHaptic("light");
      if (openPanel === "avf_drawer" && drawerTab === tab) {
        setOpenPanel(null);
        return;
      }
      setDrawerTab(tab);
      setOpenPanel("avf_drawer");
      if (hideUiTimerRef.current) clearTimeout(hideUiTimerRef.current);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          scrollDrawerToTab(tab, openPanel === "avf_drawer" ? "smooth" : "auto");
        });
      });
    },
    [openPanel, drawerTab, scrollDrawerToTab]
  );

  const handleDrawerScroll = () => {
    if (isProgrammaticScrollRef.current) return;
    const scroller = drawerScrollRef.current;
    if (!scroller) return;
    const y = scroller.scrollTop + 44;
    const audioTop = audioSecRef.current?.offsetTop ?? Number.MAX_SAFE_INTEGER;
    const filterTop = filterSecRef.current?.offsetTop ?? Number.MAX_SAFE_INTEGER;
    const next: AvfTabKey = y >= filterTop ? "filter" : y >= audioTop ? "audio" : "quality";
    if (next !== drawerTab) {
      setDrawerTab(next);
    }
  };

  const handleSwitchQuality = (src: VideoQualitySource) => {
    triggerHaptic("light");
    if (src.id === activeSourceId && !fatalPlayError) return;
    const v = videoRef.current;
    const sameUnderlyingUrl =
      stripFfmpegStartParam(src.url) === stripFfmpegStartParam(resolvedUrl) && !fatalPlayError;
    setActiveSourceId(src.id);
    setFatalPlayError(null);

    if (sameUnderlyingUrl) {
      onToast(`已切换画质：${src.label}`);
      return;
    }

    const curGlobal = v
      ? isFfmpegCompatUrl(resolvedUrl)
        ? streamOffsetRef.current + (Number.isFinite(v.currentTime) ? v.currentTime : 0)
        : Number.isFinite(v.currentTime)
          ? v.currentTime
          : 0
      : latestSnapshotRef.current.time;
    const keepPos = curGlobal > 0.5 ? curGlobal : 0;
    wasPlayingBeforeSwitchRef.current = v ? !v.paused || true : true;

    if (isFfmpegCompatUrl(src.url)) {
      streamOffsetRef.current = keepPos;
      resumeSeekRef.current = null;
      setResolvedUrl(withFfmpegStartParam(src.url, keepPos));
    } else {
      streamOffsetRef.current = 0;
      resumeSeekRef.current = keepPos > 0.5 ? keepPos : null;
      setResolvedUrl(src.url);
    }
    setBuffering(true);
    onToast(`正在切换画质：${src.label}`);
  };

  const handleSelectSoundEffect = (id: SoundEffectId) => {
    triggerHaptic("light");
    updatePrefs({ soundEffect: id });
    ensureAndApplyAudioDsp(id, prefs.volumeBoost);
    const preset = SOUND_EFFECT_PRESETS.find((p) => p.id === id);
    if (preset) {
      onToast(id === "standard" ? "音效：标准原声直通" : `已开启「${preset.label}」音效`);
    }
  };

  const handleSelectFilter = (id: VideoFilterId) => {
    triggerHaptic("light");
    updatePrefs({ filterId: id });
    const preset = VIDEO_FILTER_PRESETS.find((f) => f.id === id);
    if (preset) {
      onToast(id === "original" ? "滤镜：原片色彩" : `已应用「${preset.label}」影院滤镜`);
    }
  };

  const handleCycleFitMode = () => {
    triggerHaptic("light");
    const next: FitMode =
      prefs.fitMode === "contain"
        ? "cover"
        : prefs.fitMode === "cover"
          ? "fill"
          : "contain";
    updatePrefs({ fitMode: next });
    onToast(`画面比例：${FIT_LABELS[next]}`);
    armAutoHide();
  };

  const handleOpenExternalPlayer = async () => {
    const targetUrl =
      playMeta?.sources.find((s) => s.id === "svip_raw")?.url ||
      resolvedUrl ||
      entry.stream_url;
    if (window.CloudGlassAndroid?.openExternalVideoPlayer) {
      const ok = window.CloudGlassAndroid.openExternalVideoPlayer(targetUrl, entry.name);
      if (ok) return;
    }
    await openExternalBrowser(targetUrl);
  };

  const handleRetryCurrent = () => {
    silentReconnectCountRef.current = 0;
    failedUrlsRef.current.clear();
    setFatalPlayError(null);
    setBuffering(true);
    const def =
      playMeta?.sources.find((s) => s.id === playMeta.default_source_id) ||
      playMeta?.sources[0];
    if (def) {
      const keepPos = latestSnapshotRef.current.time > 1 ? latestSnapshotRef.current.time : 0;
      setActiveSourceId(def.id);
      setResolvedUrl("");
      setTimeout(() => {
        if (isFfmpegCompatUrl(def.url)) {
          streamOffsetRef.current = keepPos;
          resumeSeekRef.current = null;
          setResolvedUrl(withFfmpegStartParam(def.url, keepPos));
        } else {
          streamOffsetRef.current = 0;
          resumeSeekRef.current = keepPos > 1 ? keepPos : null;
          setResolvedUrl(def.url);
        }
      }, 30);
    }
  };

  // 自定义流光进度条拖拽与悬停预览计算（对 FFmpeg 流在松手瞬间一次性精确 `-ss` 跳转）
  const seekByClientX = useCallback(
    (clientX: number, mode: "hover" | "scrub" | "commit") => {
      const bar = progressBarRef.current;
      const totalDur = Math.max(duration, knownDurationRef.current);
      if (!bar || totalDur <= 0) return;
      const rect = bar.getBoundingClientRect();
      const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
      const targetTime = ratio * totalDur;
      setHoverProgress({ ratio, time: targetTime });
      if (mode === "hover") return;
      if (mode === "scrub") {
        setCurrentTime(targetTime);
        if (!isFfmpegCompatUrl(resolvedUrlRef.current) && videoRef.current) {
          videoRef.current.currentTime = targetTime;
        }
        return;
      }
      seekToGlobalTime(targetTime, false);
    },
    [duration, seekToGlobalTime]
  );

  const progressRatio = duration > 0 ? Math.min(1, Math.max(0, currentTime / duration)) : 0;
  const bufferedRatio = duration > 0 ? Math.min(1, Math.max(0, bufferedTime / duration)) : 0;

  if (nativeAndroidActive) {
    return (
      <div className="flex h-[56vh] w-full max-w-md flex-col items-center justify-center gap-3 rounded-[26px] bg-black/92 p-6 text-center text-white">
        <StreamFlowLoader variant="dotStream" size={24} />
        <div className="text-sm font-semibold">正在使用影院级原生高清播放器</div>
        <div className="max-w-full truncate text-xs text-white/65">{entry.name}</div>
        <button
          type="button"
          onClick={() => {
            closeAndroidNativeVideoPlayer();
            setNativeAndroidActive(false);
            onClose();
          }}
          className="cg-tap mt-2 rounded-full bg-white/15 px-4 py-1.5 text-xs font-medium text-white"
        >
          返回列表
        </button>
      </div>
    );
  }



  return (
    <div
      ref={stageRef}
      data-testid="cloud-video-player"
      data-player-mode="cloud"
      onPointerMove={(e) => {
        if (e.pointerType === "mouse" && !tapTimerRef.current) armAutoHide();
      }}
      className={
        isFullscreen
          ? "cg-video-fullscreen-stage flex flex-col justify-between overflow-hidden select-none"
          : "relative flex h-[76vh] w-full max-w-5xl flex-col justify-between overflow-hidden rounded-[24px] bg-black shadow-2xl select-none"
      }
    >
      {/* 隐形 SVG 实时像素级画质增强（卷积锐化 + 动态微 HDR 曲线）与 8 大电影滤镜矩阵管线 */}
      <svg className="pointer-events-none absolute h-0 w-0" aria-hidden="true">
        <defs>
          <filter id={svgFilterId} colorInterpolationFilters="sRGB">
            {prefs.enhanceEnabled && prefs.enhanceStrength > 0 && (
              <feConvolveMatrix
                order="3"
                preserveAlpha="true"
                edgeMode="duplicate"
                kernelMatrix={sharpenKernel}
              />
            )}
            <feComponentTransfer>
              <feFuncR
                type="linear"
                slope={toneTransfer.slope}
                intercept={toneTransfer.intercept}
              />
              <feFuncG
                type="linear"
                slope={toneTransfer.slope}
                intercept={toneTransfer.intercept}
              />
              <feFuncB
                type="linear"
                slope={toneTransfer.slope}
                intercept={toneTransfer.intercept}
              />
            </feComponentTransfer>
            {Math.abs(toneTransfer.exponent - 1) > 0.005 && (
              <feComponentTransfer>
                <feFuncR type="gamma" amplitude={1} exponent={toneTransfer.exponent} offset={0} />
                <feFuncG type="gamma" amplitude={1} exponent={toneTransfer.exponent} offset={0} />
                <feFuncB type="gamma" amplitude={1} exponent={toneTransfer.exponent} offset={0} />
              </feComponentTransfer>
            )}
            {prefs.filterId !== "original" && prefs.filterIntensity > 0 && (
              <feColorMatrix type="matrix" values={colorMatrixStr} />
            )}
          </filter>
        </defs>
      </svg>

      {subtitlesEnabled && (subtitleOriginal || subtitleStatus) && (
        <div className={`pointer-events-none absolute inset-x-4 z-20 flex flex-col items-center gap-1 text-center ${controlsVisible ? "bottom-28" : "bottom-2"}`}>
          {subtitleTranslation && (
            <div className="max-w-[90%] whitespace-pre-line rounded bg-black/80 px-2 py-1 text-[clamp(14px,2.6vw,25px)] leading-snug text-white">
              {subtitleTranslation}
            </div>
          )}
          {subtitleOriginal && (
            <div className="max-w-[90%] whitespace-pre-line rounded bg-black/80 px-2 py-1 text-[clamp(12px,2vw,18px)] leading-snug text-white">
              {subtitleOriginal}
            </div>
          )}
          {subtitleStatus && (
            <div role="status" className="rounded bg-black/80 px-2 py-1 text-xs text-white/90">{subtitleStatus}</div>
          )}
        </div>
      )}

      {/* 核心视频画布 */}
      <video
        ref={videoRef}
        crossOrigin={
          !resolvedUrl || resolvedUrl.includes("/cg-media/") ? "anonymous" : undefined
        }
        playsInline
        muted={muted}
        aria-label="视频画面：单击显隐控制栏，双击播放或暂停，双击两侧快退/快进"
        onClick={handleVideoTap}
        onPointerDown={(e) => {
          if (e.button !== 0 && e.pointerType === "mouse") return;
          longPressTriggeredRef.current = false;
          if (longPressTimerRef.current) clearTimeout(longPressTimerRef.current);
          longPressTimerRef.current = setTimeout(() => {
            if (videoRef.current && !videoRef.current.paused) {
              longPressTriggeredRef.current = true;
              if (tapTimerRef.current) clearTimeout(tapTimerRef.current);
              tapTimerRef.current = null;
              lastTapRef.current = null;
              triggerHaptic("heavy");
              setBoost2x(true);
            }
          }, 420);
        }}
        onPointerUp={() => {
          if (longPressTimerRef.current) clearTimeout(longPressTimerRef.current);
          setBoost2x(false);
        }}
        onPointerCancel={() => {
          if (longPressTimerRef.current) clearTimeout(longPressTimerRef.current);
          setBoost2x(false);
          if (tapTimerRef.current) clearTimeout(tapTimerRef.current);
          tapTimerRef.current = null;
          lastTapRef.current = null;
        }}
        onPlay={() => {
          if (dspRef.current?.ctx.state === "suspended") {
            void dspRef.current.ctx.resume().catch(() => {});
          }
          setPlaying(true);
          armAutoHide();
        }}
        onEnded={() => {
          commitPlaybackSnapshot(true);
        }}
        onPlaying={() => {
          playedPath.current = entry.full_path;
          if (dspRef.current?.ctx.state === "suspended") {
            void dspRef.current.ctx.resume().catch(() => {});
          }
          silentReconnectCountRef.current = 0;
          setPlaying(true);
          setBuffering(false);
          setFatalPlayError(null);
          if (!latestSnapshotRef.current.frame) {
            window.setTimeout(() => commitPlaybackSnapshot(true), 650);
          }
        }}
        onLoadedData={() => {
          setTimeout(() => commitPlaybackSnapshot(true), 220);
        }}
        onSeeked={() => commitPlaybackSnapshot(true)}
        onPause={() => {
          setPlaying(false);
          setControlsVisible(true);
          commitPlaybackSnapshot(true);
        }}
        onWaiting={() => setBuffering(true)}
        onCanPlay={() => setBuffering(false)}
        onLoadedMetadata={(e) => {
          const v = e.currentTarget;
          if (v.videoWidth > 0 && v.videoHeight > 0) {
            setVideoDims({ w: v.videoWidth, h: v.videoHeight });
          }
          const isFf = isFfmpegCompatUrl(resolvedUrlRef.current);
          if (!isFf && Number.isFinite(v.duration) && v.duration > 0) {
            knownDurationRef.current = Math.max(knownDurationRef.current, v.duration);
            setDuration(v.duration);
            latestSnapshotRef.current.duration = v.duration;
          } else if (knownDurationRef.current > 0) {
            setDuration(knownDurationRef.current);
            latestSnapshotRef.current.duration = knownDurationRef.current;
          }
          v.playbackRate = boost2x ? 2.0 : prefsRef.current.playbackRate;
          if (!isFf && resumeSeekRef.current !== null && resumeSeekRef.current > 0) {
            try {
              v.currentTime = resumeSeekRef.current;
            } catch {
              // ignore
            }
            resumeSeekRef.current = null;
          }
        }}
        onProgress={(e) => {
          const v = e.currentTarget;
          if (v.buffered.length > 0) {
            const rawEnd = v.buffered.end(v.buffered.length - 1);
            const isFf = isFfmpegCompatUrl(resolvedUrlRef.current);
            setBufferedTime(isFf ? streamOffsetRef.current + rawEnd : rawEnd);
          }
        }}
        onTimeUpdate={(e) => {
          const v = e.currentTarget;
          const isFf = isFfmpegCompatUrl(resolvedUrlRef.current);
          const rawT = Number.isFinite(v.currentTime) ? v.currentTime : 0;
          const globalT = isFf ? streamOffsetRef.current + rawT : rawT;
          if (!isScrubbing) setCurrentTime(globalT);
          if (v.buffered.length > 0) {
            const rawEnd = v.buffered.end(v.buffered.length - 1);
            setBufferedTime(isFf ? streamOffsetRef.current + rawEnd : rawEnd);
          }
          if (rawT > 0.08 && buffering && !v.paused) {
            setBuffering(false);
          }
          if (Number.isFinite(globalT) && globalT > 0) {
            latestSnapshotRef.current.time = globalT;
          }
          if (!isFf && Number.isFinite(v.duration) && v.duration > 0) {
            knownDurationRef.current = Math.max(knownDurationRef.current, v.duration);
            latestSnapshotRef.current.duration = v.duration;
          } else if (knownDurationRef.current > 0) {
            latestSnapshotRef.current.duration = knownDurationRef.current;
          }
          if (
            !v.paused &&
            ((!latestSnapshotRef.current.frame &&
              globalT > 0.5 &&
              Date.now() - lastCaptureTsRef.current >= 1200) ||
              Date.now() - lastCaptureTsRef.current >= 8000)
          ) {
            commitPlaybackSnapshot(!latestSnapshotRef.current.frame);
          }
        }}
        onError={() => {
          if (hlsRef.current) return;
          tryFallbackRef.current("当前视频流加载受限");
        }}
        style={{
          objectFit: prefs.fitMode,
          filter: needsSvgFilter ? `url(#${svgFilterId})` : "none",
        }}
        className="absolute inset-0 h-full w-full bg-black"
      />

      {/* 长按 2.0x 倍速快进流光浮标 */}
      <AnimatePresence>
        {boost2x && (
          <motion.div
            initial={{ opacity: 0, y: -6, scale: 0.94 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -4, scale: 0.96 }}
            transition={{ duration: 0.15 }}
            className="pointer-events-none absolute top-14 left-1/2 z-30 flex -translate-x-1/2 items-center gap-1.5 rounded-full bg-[#121317]/90 px-3.5 py-1.5 text-xs font-medium text-white ring-1 ring-white/20"
          >
            <FastForward className="h-3.5 w-3.5 text-white" />
            <span>2.0x 倍速快进中</span>
          </motion.div>
        )}
      </AnimatePresence>

      {/* 按住对比原画状态提示 */}
      <AnimatePresence>
        {compareOriginal && (
          <motion.div
            initial={{ opacity: 0, y: -6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.12 }}
            className="pointer-events-none absolute top-14 left-1/2 z-40 -translate-x-1/2 rounded-full bg-[#111216]/92 px-3.5 py-1.5 text-xs font-medium text-white ring-1 ring-white/25"
          >
            原画对比中 · 松手恢复画质增强与滤镜
          </motion.div>
        )}
      </AnimatePresence>

      {/* 中央双击快进/快退/播停轻量浮标 */}
      <AnimatePresence>
        {seekHint && (
          <motion.div
            initial={{ opacity: 0, scale: 0.88 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={{ opacity: 0, scale: 0.94 }}
            transition={{ duration: 0.14 }}
            className="pointer-events-none absolute top-1/2 left-1/2 z-30 flex -translate-x-1/2 -translate-y-1/2 items-center gap-2 rounded-2xl bg-[#111216]/88 px-4 py-2.5 text-xs font-medium text-white ring-1 ring-white/18"
          >
            {seekHint.icon === "forward" && <FastForward className="h-4 w-4 text-white" />}
            {seekHint.icon === "rewind" && <Rewind className="h-4 w-4 text-white" />}
            {seekHint.icon === "play" && <Play className="h-4 w-4 fill-current" />}
            {seekHint.icon === "pause" && <Pause className="h-4 w-4 fill-current" />}
            <span className="font-mono">{seekHint.label}</span>
          </motion.div>
        )}
      </AnimatePresence>

      {/* 缓冲加载指示器 */}
      {(buffering || loadingSource) && !fatalPlayError && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center">
          <div className="flex items-center gap-2 rounded-full bg-[#111216]/85 px-4 py-2 text-xs font-medium text-white ring-1 ring-white/15">
            <StreamFlowLoader variant="dotStream" size={20} />
            <span>
              {loadingSource
                ? "正在连接高速媒体网关并解锁全档画质..."
                : activeSourceObj
                  ? `正在缓冲 ${activeSourceObj.label}...`
                  : "正在缓冲高清音视频流..."}
            </span>
          </div>
        </div>
      )}

      {/* 异常重试与外部兜底 */}
      {fatalPlayError && (
        <div className="absolute inset-0 z-25 flex items-center justify-center bg-black/85 p-6">
          <div className="flex max-w-md flex-col items-center rounded-3xl bg-[#15161A] p-6 text-center text-white ring-1 ring-white/14">
            <p className="text-sm font-semibold">视频画面暂时无法连接</p>
            <p className="mt-1.5 text-xs leading-relaxed text-white/65">{fatalPlayError}</p>
            <div className="mt-4 flex flex-wrap items-center justify-center gap-2.5">
              <button
                type="button"
                onClick={handleRetryCurrent}
                className="cg-tap inline-flex items-center gap-1.5 rounded-full bg-white/14 px-4 py-2 text-xs font-medium text-white hover:bg-white/22"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                <span>重新连接</span>
              </button>
              <button
                type="button"
                onClick={() => void handleOpenExternalPlayer()}
                className="cg-tap inline-flex items-center gap-1.5 rounded-full bg-[var(--cg-accent)] px-4 py-2 text-xs font-semibold text-[var(--cg-on-accent)]"
              >
                <ExternalLink className="h-3.5 w-3.5" />
                <span>调用外部播放器</span>
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 顶部沉浸暗调信息栏（120Hz GPU 平滑淡入滑动，空白处支持拖拽移动窗口） */}
      <div
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        style={{
          opacity: controlsVisible ? 1 : 0,
          transform: controlsVisible ? "translate3d(0, 0, 0)" : "translate3d(0, -10px, 0)",
          pointerEvents: controlsVisible ? "auto" : "none",
          transition: "opacity 200ms cubic-bezier(0.22,1,0.36,1), transform 200ms cubic-bezier(0.22,1,0.36,1)",
        }}
        className="relative z-20 flex items-center justify-between gap-3 bg-gradient-to-b from-black/80 via-black/35 to-transparent px-5 pt-3.5 pb-7 text-white"
      >
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="truncate text-[14.5px] font-semibold tracking-[-0.01em]">
              {entry.name}
            </span>

          </div>
          <div className="mt-0.5 truncate text-[11px] text-white/65">
            {formatBytes(entry.size)}
            {activeSourceObj ? ` · ${activeSourceObj.label}` : ""}
            {videoDims.w > 0 && videoDims.h > 0 ? ` · ${videoDims.w}×${videoDims.h}` : ""}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            aria-label="中英双语字幕"
            aria-pressed={subtitlesEnabled}
            title="中英双语字幕 · 联网翻译「字幕」文件夹或视频旁的字幕"
            onClick={() => setSubtitlesEnabled(entry.full_path, !subtitlesEnabled)}
            className={`cg-tap flex h-8 items-center gap-1 rounded-full px-2.5 text-[11.5px] font-medium hover:bg-white/12 ${subtitlesEnabled ? "bg-white/15 text-white" : "text-white/85"}`}
          >
            <Captions className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">双语</span>
          </button>
          <button
            type="button"
            onClick={handleCycleFitMode}
            className="cg-tap flex h-8 items-center gap-1 rounded-full px-2.5 text-[11.5px] font-medium text-white/85 hover:bg-white/12 hover:text-white"
            title="切换画面比例（适应 / 铺满 / 拉伸）"
          >
            <Ratio className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">{FIT_LABELS[prefs.fitMode]}</span>
          </button>

          <button
            type="button"
            onClick={() => void handleOpenExternalPlayer()}
            className="cg-tap flex h-8 items-center gap-1 rounded-full px-2.5 text-[11.5px] font-medium text-white/85 hover:bg-white/12 hover:text-white"
            title="调用系统外部播放器打开原画流"
          >
            <ExternalLink className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">外部</span>
          </button>

          <button
            type="button"
            onClick={() => {
              triggerHaptic("light");
              commitPlaybackSnapshot(true);
              if (isFullscreen) {
                void enterOrExitFullscreen(false);
              } else {
                onClose();
              }
            }}
            className="cg-tap ml-1 flex h-8 w-8 items-center justify-center rounded-full bg-white/12 text-white hover:bg-white/22"
            title={isFullscreen ? "退出全屏" : "关闭播放器"}
          >
            {isFullscreen ? <Minimize className="h-4 w-4" /> : <X className="h-4 w-4" />}
          </button>
        </div>
      </div>

      {/* 画质、音效和滤镜面板 */}
      <AnimatePresence>
        {openPanel === "avf_drawer" && (
          <>
            <motion.div
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              transition={{ duration: 0.18 }}
              onClick={() => setOpenPanel(null)}
              className="absolute inset-0 z-28 bg-black/35"
            />
            <motion.div
              initial={{ x: 360, opacity: 0.85 }}
              animate={{ x: 0, opacity: 1 }}
              exit={{ x: 360, opacity: 0.6 }}
              transition={{ duration: 0.24, ease: [0.22, 1, 0.36, 1] }}
              onClick={(e) => e.stopPropagation()}
              className="cg-gpu-layer absolute inset-y-2 right-2 z-30 flex w-[min(380px,calc(100%_-_16px))] flex-col overflow-hidden rounded-[24px] bg-[var(--cg-surface-card-solid)] text-[var(--cg-text-primary)] shadow-2xl"
            >
              {/* 顶部三标签锚点导航头 + 按住对比原画 + 关闭 */}
              <div className="flex items-center justify-between border-b border-current/10 px-4.5 pt-3.5 pb-2.5">
                <div className="flex items-center gap-6">
                  {(
                    [
                      ["quality", "画质"],
                      ["audio", "音效"],
                      ["filter", "滤镜"],
                    ] as const
                  ).map(([key, label]) => {
                    const active = drawerTab === key;
                    return (
                      <button
                        key={key}
                        type="button"
                        onClick={() => scrollDrawerToTab(key, "smooth")}
                        className={`cg-tap relative pb-1.5 text-[14.5px] font-semibold transition-colors ${
                          active ? "text-[var(--cg-text-primary)]" : "cg-text-muted"
                        }`}
                      >
                        <span>{label}</span>
                        {active && (
                          <span className="absolute right-1 bottom-0 left-1 h-[2.5px] rounded-full bg-[var(--cg-accent)]" />
                        )}
                      </button>
                    );
                  })}
                </div>

                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onPointerDown={() => setCompareOriginal(true)}
                    onPointerUp={() => setCompareOriginal(false)}
                    onPointerLeave={() => setCompareOriginal(false)}
                    onPointerCancel={() => setCompareOriginal(false)}
                    className={`cg-tap inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium ring-1 ${
                      compareOriginal
                        ? "cg-icon-tray cg-accent-text ring-current/30"
                        : "bg-white/10 text-[var(--cg-text-primary)] ring-white/12 hover:bg-white/18"
                    }`}
                    title="按住实时对比原始未增强画面"
                  >
                    <Columns2 className="h-3 w-3" />
                    <span>对比</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setOpenPanel(null)}
                    className="cg-tap flex h-7 w-7 items-center justify-center rounded-full bg-white/8 text-[var(--cg-text-primary)] hover:bg-white/18 hover:text-[var(--cg-text-primary)]"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>

              {/* 单页连续滚动主体（画质 -> 音效 -> 滤镜，上下滑动自动同步高亮 Tab） */}
              <div
                ref={drawerScrollRef}
                onScroll={handleDrawerScroll}
                className="no-scrollbar flex-1 space-y-6 overflow-y-auto px-4 pt-3.5 pb-8"
              >
                {/* ==================== 1. 画质分区 ==================== */}
                <div ref={qualitySecRef} className="space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <strong className="text-sm">网盘画质</strong>
                    <span className="cg-text-muted text-xs">长按对比查看原片</span>
                  </div>
                  <div className="cg-icon-tray grid grid-cols-4 gap-1 rounded-full p-1">
                    {(["原片", "自然", "清晰", "细节"] as const).map((label, idx) => {
                      const strength = [0, 32, 60, 82][idx];
                      const active = strength ? prefs.enhanceEnabled && prefs.enhanceStrength === strength
                        : !prefs.enhanceEnabled && prefs.filterId === "original";
                      return (
                        <button key={label} type="button" aria-pressed={active}
                          className={`cg-tap rounded-full py-2 text-xs font-medium ${active ? "cg-pill-white cg-accent-text" : "cg-text-muted"}`}
                          onClick={() => updatePrefs(strength
                            ? { enhanceEnabled: true, enhanceStrength: strength }
                            : { enhanceEnabled: false, enhanceStrength: 0, filterId: "original" })}>
                          {label}
                        </button>
                      );
                    })}
                  </div>
                  {/* 锐化与通透度精细调节滑块 */}
                  {prefs.enhanceEnabled && (
                    <div className="cg-card rounded-2xl px-3 py-2.5">
                      <div className="mb-1.5 flex items-center justify-between text-[11.5px]">
                        <span className="text-[var(--cg-text-primary)]">锐化强度</span>
                        <span className="font-mono cg-accent-text">
                          {prefs.enhanceStrength}%
                        </span>
                      </div>
                      <input
                        type="range"
                        min={0}
                        max={100}
                        step={1}
                        value={prefs.enhanceStrength}
                        onChange={(e) =>
                          updatePrefs({ enhanceStrength: parseInt(e.target.value, 10) })
                        }
                        className="h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                      />
                    </div>
                  )}

                  {/* 若云端返回真实旗舰 HDR 流，并列展示 */}
                  {featuredCloudSource && (
                    <button
                      type="button"
                      onClick={() => handleSwitchQuality(featuredCloudSource)}
                      className={`cg-tap relative flex w-full items-center justify-between overflow-hidden rounded-xl px-3.5 py-2.5 text-left ${
                        activeSourceId === featuredCloudSource.id
                          ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                          : "cg-card hover:bg-[var(--cg-well-bg)]"
                      }`}
                    >
                      <div>
                        <div className="text-xs font-semibold cg-accent-text">
                          {featuredCloudSource.label}
                        </div>
                        <div className="text-[10.5px] cg-text-muted">
                          {featuredCloudSource.sub_label}
                        </div>
                      </div>
                      {activeSourceId === featuredCloudSource.id && <CornerCheckBadge />}
                    </button>
                  )}

                  {/* 3 列清晰度宫格矩阵（对齐图 3） */}
                  <div className="grid grid-cols-3 gap-2">
                    {gridSources.map((src) => {
                      const active = activeSourceId === src.id;
                      const compactSub = src.is_raw_source
                        ? `${formatBytes(entry.size)} · ${(src.container_ext || "RAW").toUpperCase()}`
                        : src.sub_label;
                      return (
                        <button
                          key={src.id}
                          type="button"
                          onClick={() => handleSwitchQuality(src)}
                          className={`cg-tap relative flex min-h-[64px] flex-col items-center justify-center overflow-hidden rounded-xl px-1.5 py-2 text-center ${
                            active
                              ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                              : "cg-card hover:bg-[var(--cg-well-bg)]"
                          }`}
                        >
                          <span className="mt-1.5 text-[12.5px] font-semibold">
                            {src.is_raw_source ? "原画母片" : src.label}
                          </span>
                          <span className="mt-0.5 line-clamp-1 text-[10px] cg-text-muted">
                            {compactSub}
                          </span>
                          {active && <CornerCheckBadge />}
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* ==================== 2. 音效分区 ==================== */}
                <div ref={audioSecRef} className="space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[13.5px] font-semibold text-[var(--cg-text-primary)]">音效</span>
                    <span className="truncate text-[10.5px] text-[var(--cg-text-primary)]">
                      {activeSoundObj.desc}
                    </span>
                  </div>

                  {/* 3 列 7 大音效宫格卡片（1:1 对齐图 4） */}
                  <div className="grid grid-cols-3 gap-2">
                    {SOUND_EFFECT_PRESETS.map((preset) => {
                      const active = prefs.soundEffect === preset.id;
                      return (
                        <button
                          key={preset.id}
                          type="button"
                          onClick={() => handleSelectSoundEffect(preset.id)}
                          className={`cg-tap relative flex min-h-[74px] flex-col items-center justify-center gap-1.5 overflow-hidden rounded-xl px-2 py-2.5 ${
                            active
                              ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                              : "cg-card hover:bg-[var(--cg-well-bg)]"
                          }`}
                        >
                          <div className="mt-1 text-[var(--cg-text-primary)]">
                            {renderSoundEffectIcon(preset.id)}
                          </div>
                          <span className="text-[11.5px] font-medium">{preset.label}</span>
                          {active && <CornerCheckBadge />}
                        </button>
                      );
                    })}
                  </div>

                  {/* 响度增益放大器（100% ~ 200%，防破音保护） */}
                  <div className="cg-card rounded-2xl px-3 py-2.5">
                    <div className="mb-1.5 flex items-center justify-between text-[11.5px]">
                      <span className="text-[var(--cg-text-primary)]">响度增益 (防破音)</span>
                      <span className="font-mono cg-accent-text">
                        {Math.round(prefs.volumeBoost * 100)}%
                      </span>
                    </div>
                    <input
                      type="range"
                      min={1.0}
                      max={2.0}
                      step={0.05}
                      value={prefs.volumeBoost}
                      onChange={(e) => {
                        const next = parseFloat(e.target.value);
                        updatePrefs({ volumeBoost: next });
                        ensureAndApplyAudioDsp(prefs.soundEffect, next);
                      }}
                      className="h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                    />
                  </div>

                  {/* 多语言音轨切换 */}
                  {audioTracks.length > 1 && (
                    <div className="space-y-1.5 pt-1">
                      <div className="text-xs font-semibold text-[var(--cg-text-primary)]">多语言音轨</div>
                      <div className="flex flex-wrap gap-1.5">
                        {audioTracks.map((trk) => (
                          <button
                            key={trk.id}
                            type="button"
                            onClick={() => {
                              if (hlsRef.current) {
                                hlsRef.current.audioTrack = trk.id;
                                setActiveAudioTrack(trk.id);
                                onToast(`已切换音轨：${trk.name}`);
                              }
                            }}
                            className={`cg-tap rounded-lg px-3 py-1.5 text-xs ${
                              activeAudioTrack === trk.id
                                ? "bg-white font-semibold text-black"
                                : "cg-card hover:bg-[var(--cg-well-bg)]"
                            }`}
                          >
                            {trk.name}
                          </button>
                        ))}
                      </div>
                    </div>
                  )}
                </div>

                {/* ==================== 3. 滤镜分区 ==================== */}
                <div ref={filterSecRef} className="space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[13.5px] font-semibold text-[var(--cg-text-primary)]">滤镜</span>
                    <span className="truncate text-[10.5px] text-[var(--cg-text-primary)]">
                      {activeFilterObj.desc}
                    </span>
                  </div>

                  {/* 2 列 8 大阿尔卑斯风景缩略图预览矩阵（1:1 对齐图 5） */}
                  <div className="grid grid-cols-2 gap-2.5">
                    {VIDEO_FILTER_PRESETS.map((preset) => {
                      const active = prefs.filterId === preset.id;
                      return (
                        <button
                          key={preset.id}
                          type="button"
                          onClick={() => handleSelectFilter(preset.id)}
                          className={`cg-tap relative h-[84px] overflow-hidden rounded-xl text-left ${
                            active
                              ? "ring-[1.5px] ring-[var(--cg-accent)]"
                              : "ring-1 ring-white/12 hover:ring-white/30"
                          }`}
                        >
                          <img
                            src={ALPINE_FILTER_PREVIEW_DATA_URI}
                            alt={preset.label}
                            draggable={false}
                            style={{ filter: preset.cssPreviewFilter }}
                            className="h-full w-full object-cover"
                          />
                          <div className="pointer-events-none absolute inset-x-0 bottom-0 h-11 bg-gradient-to-t from-black/80 via-black/30 to-transparent" />
                          <span className="absolute inset-x-0 bottom-1.5 text-center text-xs font-semibold text-white drop-shadow">
                            {preset.label}
                          </span>
                          {active && <CornerCheckBadge />}
                        </button>
                      );
                    })}
                  </div>

                  {/* 滤镜强度精调 */}
                  {prefs.filterId !== "original" && (
                    <div className="cg-card rounded-2xl px-3 py-2.5">
                      <div className="mb-1.5 flex items-center justify-between text-[11.5px]">
                        <span className="text-[var(--cg-text-primary)]">滤镜强度</span>
                        <span className="font-mono cg-accent-text">
                          {prefs.filterIntensity}%
                        </span>
                      </div>
                      <input
                        type="range"
                        min={0}
                        max={100}
                        step={1}
                        value={prefs.filterIntensity}
                        onChange={(e) =>
                          updatePrefs({ filterIntensity: parseInt(e.target.value, 10) })
                        }
                        className="h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                      />
                    </div>
                  )}
                </div>
              </div>
            </motion.div>
          </>
        )}
      </AnimatePresence>

      {/* 右侧轻量倍速抽屉 */}
      <AnimatePresence>
        {openPanel === "speed" && (
          <>
            <motion.div
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              transition={{ duration: 0.16 }}
              onClick={() => setOpenPanel(null)}
              className="absolute inset-0 z-28 bg-black/30"
            />
            <motion.div
              initial={{ x: 260, opacity: 0.85 }}
              animate={{ x: 0, opacity: 1 }}
              exit={{ x: 260, opacity: 0.6 }}
              transition={{ duration: 0.22, ease: [0.22, 1, 0.36, 1] }}
              onClick={(e) => e.stopPropagation()}
              className="cg-gpu-layer absolute inset-y-2 right-2 z-30 flex w-[240px] flex-col rounded-[24px] bg-[var(--cg-surface-card-solid)] p-4 text-[var(--cg-text-primary)] shadow-2xl"
            >
              <div className="mb-3 flex items-center justify-between">
                <span className="text-sm font-semibold">播放倍速</span>
                <button
                  type="button"
                  onClick={() => setOpenPanel(null)}
                  className="cg-tap flex h-7 w-7 items-center justify-center rounded-full bg-white/8 text-[var(--cg-text-primary)] hover:bg-white/18"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </div>
              <div className="grid grid-cols-2 gap-2">
                {SPEED_OPTIONS.map((spd) => {
                  const active = Math.abs(prefs.playbackRate - spd) < 0.01;
                  return (
                    <button
                      key={spd}
                      type="button"
                      onClick={() => {
                        triggerHaptic("light");
                        updatePrefs({ playbackRate: spd });
                        setOpenPanel(null);
                        armAutoHide();
                      }}
                      className={`cg-tap relative flex h-12 items-center justify-center overflow-hidden rounded-xl font-mono text-sm ${
                        active
                          ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                          : "cg-card hover:bg-[var(--cg-well-bg)]"
                      }`}
                    >
                      <span>{spd === 1 ? "1.0x 正常" : `${spd}x`}</span>
                      {active && <CornerCheckBadge />}
                    </button>
                  );
                })}
              </div>
            </motion.div>
          </>
        )}
      </AnimatePresence>

      {/* 底部高定影院控制栏（120Hz GPU 平滑显隐） */}
      <div
        style={{
          opacity: controlsVisible ? 1 : 0,
          transform: controlsVisible ? "translate3d(0, 0, 0)" : "translate3d(0, 12px, 0)",
          pointerEvents: controlsVisible ? "auto" : "none",
          transition: "opacity 200ms cubic-bezier(0.22,1,0.36,1), transform 200ms cubic-bezier(0.22,1,0.36,1)",
        }}
        className="relative z-20 space-y-2 bg-gradient-to-t from-black/88 via-black/48 to-transparent px-5 pt-8 pb-3.5 text-white"
      >
        {/* 高定纤细流光进度条（悬浮增粗 + 跟随时间气泡 + 缓冲轨） */}
        <div className="flex items-center gap-3">
          <span className="w-11 shrink-0 font-mono text-[11px] text-white/90">
            {formatClock(currentTime)}
          </span>

          <div
            ref={progressBarRef}
            onPointerDown={(e) => {
              e.currentTarget.setPointerCapture(e.pointerId);
              setIsScrubbing(true);
              seekByClientX(e.clientX, "scrub");
              if (hideUiTimerRef.current) clearTimeout(hideUiTimerRef.current);
            }}
            onPointerMove={(e) => {
              if (isScrubbing) {
                seekByClientX(e.clientX, "scrub");
              } else {
                seekByClientX(e.clientX, "hover");
              }
            }}
            onPointerUp={(e) => {
              if (isScrubbing) {
                seekByClientX(e.clientX, "commit");
                setIsScrubbing(false);
                armAutoHide();
              }
              try {
                e.currentTarget.releasePointerCapture(e.pointerId);
              } catch {
                // ignore
              }
            }}
            onPointerLeave={() => {
              if (!isScrubbing) setHoverProgress(null);
            }}
            className="group relative flex h-7 flex-1 cursor-pointer items-center"
          >
            {/* 悬浮时间气泡 */}
            {hoverProgress && duration > 0 && (
              <div
                style={{ left: `${hoverProgress.ratio * 100}%` }}
                className="pointer-events-none absolute -top-7 -translate-x-1/2 rounded-md bg-[#121317]/92 px-2 py-0.5 font-mono text-[10.5px] font-medium text-white ring-1 ring-white/15"
              >
                {formatClock(hoverProgress.time)}
              </div>
            )}

            {/* 底层纤细轨道 */}
            <div
              className={`relative w-full overflow-hidden rounded-full bg-white/24 transition-[height] duration-150 ${
                isScrubbing ? "h-[5.5px]" : "h-[3px] group-hover:h-[5px]"
              }`}
            >
              {/* 缓冲条 */}
              <div
                style={{ width: `${bufferedRatio * 100}%` }}
                className="absolute inset-y-0 left-0 rounded-full bg-white/38"
              />
              {/* 已播香槟流光进度 */}
              <div
                style={{
                  width: `${progressRatio * 100}%`,
                  background: "linear-gradient(90deg, color-mix(in srgb, var(--cg-accent), white 60%), white)",
                }}
                className="absolute inset-y-0 left-0 rounded-full"
              />
            </div>

            {/* 发光白点滑块 */}
            <div
              style={{ left: `${progressRatio * 100}%` }}
              className={`pointer-events-none absolute top-1/2 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white shadow-[0_0_10px_rgba(255,255,255,0.65)] transition-transform duration-150 ${
                isScrubbing ? "h-3.5 w-3.5 scale-110" : "h-2.5 w-2.5 group-hover:scale-125"
              }`}
            />
          </div>

          <span className="w-11 shrink-0 text-right font-mono text-[11px] text-white/75">
            {formatClock(duration)}
          </span>
        </div>

        {/* 底部极简影院工具行 */}
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1">
            {hasPrev && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  commitPlaybackSnapshot(true);
                  onPrev();
                }}
                className="cg-tap flex h-8 w-8 items-center justify-center rounded-full text-white/85 hover:bg-white/12 hover:text-white"
                title="上一集"
              >
                <SkipBack className="h-4 w-4 fill-current" />
              </button>
            )}

            <button
              type="button"
              onClick={togglePlay}
              className="cg-tap flex h-9 w-9 items-center justify-center rounded-full text-white hover:bg-white/14"
              title={playing ? "暂停 (Space)" : "播放 (Space)"}
            >
              {playing ? (
                <Pause className="h-5 w-5 fill-current" />
              ) : (
                <Play className="ml-0.5 h-5 w-5 fill-current" />
              )}
            </button>

            {hasNext && (
              <button
                type="button"
                onClick={() => {
                  triggerHaptic("light");
                  commitPlaybackSnapshot(true);
                  onNext();
                }}
                className="cg-tap flex h-8 w-8 items-center justify-center rounded-full text-white/85 hover:bg-white/12 hover:text-white"
                title="下一集"
              >
                <SkipForward className="h-4 w-4 fill-current" />
              </button>
            )}

            <button
              type="button"
              onClick={() => setMuted((m) => !m)}
              className="cg-tap ml-1 flex h-8 w-8 items-center justify-center rounded-full text-white/80 hover:bg-white/12 hover:text-white"
              title={muted ? "取消静音 (M)" : "静音 (M)"}
            >
              {muted ? <VolumeX className="h-4 w-4" /> : <Volume2 className="h-4 w-4" />}
            </button>
          </div>

          <div className="flex min-w-0 items-center gap-1 overflow-x-auto whitespace-nowrap rounded-full border border-white/15 bg-black/50 p-1 text-xs font-medium">
            <button
              type="button"
              onClick={() => openAvfDrawer("quality")}
              className={`cg-tap rounded-full px-2 py-1.5 hover:bg-white/10 ${
                prefs.enhanceEnabled ? "bg-white/15 text-white" : "text-white"
              }`}
              title="清晰度与画质增强"
            >
              画质
            </button>

            <button
              type="button"
              onClick={() => openAvfDrawer("audio")}
              className={`cg-tap rounded-full px-2 py-1.5 hover:bg-white/10 ${
                prefs.soundEffect !== "standard" || prefs.volumeBoost > 1.01
                  ? "bg-white/15 text-white"
                  : "text-white"
              }`}
              title="切换 7 大影院音效与响度增强"
            >
              音效
            </button>

            <button
              type="button"
              onClick={() => openAvfDrawer("filter")}
              className={`cg-tap rounded-full px-2 py-1.5 hover:bg-white/10 ${
                prefs.filterId !== "original" ? "bg-white/15 text-white" : "text-white"
              }`}
              title="切换 8 大实时电影滤镜"
            >
              滤镜
            </button>

            <button
              type="button"
              onClick={() =>
                setOpenPanel((p) => (p === "speed" ? null : "speed"))
              }
              className={`cg-tap rounded-full px-2 py-1.5 hover:bg-white/10 ${
                Math.abs(prefs.playbackRate - 1) > 0.01 ? "font-mono bg-white/15 text-white" : "text-white"
              }`}
              title="播放倍速（支持长按画面 2x 快进）"
            >
              {Math.abs(prefs.playbackRate - 1) < 0.01 ? "倍速" : `${prefs.playbackRate}x`}
            </button>

            <button
              type="button"
              onClick={() => void enterOrExitFullscreen()}
              className="cg-tap ml-1 flex h-8 w-8 items-center justify-center rounded-full text-white hover:bg-white/14"
              title={isFullscreen ? "退出全屏 (F)" : "沉浸全屏 (F)"}
            >
              {isFullscreen ? (
                <Minimize className="h-4 w-4" />
              ) : (
                <Maximize className="h-4 w-4" />
              )}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
