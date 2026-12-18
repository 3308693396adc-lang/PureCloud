import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import Hls from "hls.js";
import {
  ArrowLeft,
  Captions,
  Check,
  ExternalLink,
  FastForward,
  Film,
  HardDriveDownload,
  Layers,
  Lock,
  Maximize,
  Minimize,
  Moon,
  Pause,
  Play,
  Ratio,
  RefreshCw,
  Rewind,
  SkipBack,
  SkipForward,
  SlidersHorizontal,
  Unlock,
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
} from "../types/cloud";
import {
  closeAndroidNativeVideoPlayer,
  isAndroidNativeVideoPlayerAvailable,
  openAndroidNativeVideoPlayer,
  updateAndroidNativeSubtitles,
  updateAndroidNativeVideoSources,
} from "../utils/androidBridge";
import { openExternalBrowser } from "../utils/external";
import { triggerHaptic } from "../utils/haptics";
import {
  getVideoResumeInfo,
  peekVideoResumeInfo,
  updateVideoPlaybackSnapshot,
} from "../utils/recentActivity";
import {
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
  type VideoPlayerPrefs,
} from "../utils/videoPlayerPresets";
import { useVideoSubtitles } from "../components/Preview/useVideoSubtitles";
import { StreamFlowLoader } from "../components/Loaders/LdrsIndicators";
import {
  DesktopWindowControls,
  startDesktopWindowDragIfBlank,
  toggleDesktopWindowMaximizeIfBlank,
  useRegisterModalWindowOverlay,
} from "../components/Layout/DesktopWindowControls";
import { CgSwitch } from "../components/ui/Primitives";
import { useLibrary } from "./store";

interface ViewVideoPlayerProps {
  entry: FsEntry;
  episodes: FsEntry[];
  onSelectEpisode: (next: FsEntry) => void;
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
  compressor: DynamicsCompressorNode;
  masterGain: GainNode;
}

type ViewPanel = "none" | "tune" | "episodes" | "speed";

const VIEW_SCENE_PRESETS = [
  { id: "original", label: "原片", enhanceEnabled: false, enhanceStrength: 0, deband: 0, filterId: "original" as const },
  { id: "anime", label: "动漫", enhanceEnabled: true, enhanceStrength: 40, deband: 45, filterId: "original" as const },
  { id: "cinema", label: "电影", enhanceEnabled: true, enhanceStrength: 35, deband: 15, filterId: "cinema" as const },
  { id: "crisp", label: "清晰", enhanceEnabled: true, enhanceStrength: 65, deband: 20, filterId: "original" as const },
] as const;

const SKIP_INTRO_OPTIONS = [0, 30, 60, 90, 120] as const;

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

function captureFrame(video: HTMLVideoElement | null): string | null {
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
    const data = ctx.getImageData(Math.floor(targetW * 0.5), Math.floor(targetH * 0.5), 1, 1).data;
    if (data[0] + data[1] + data[2] < 10) return null;
    return canvas.toDataURL("image/jpeg", 0.78);
  } catch {
    return null;
  }
}

function isFfmpegCompatUrl(url: string): boolean {
  return Boolean(url && url.includes("/cg-media/ffmpeg-compat"));
}

function withFfmpegStartParam(url: string, startSec: number): string {
  const cleanBase = url
    .replace(/([?&])start=[^&]*/g, (_m, sep) => (sep === "?" ? "?" : ""))
    .replace(/\?&/, "?")
    .replace(/[?&]$/, "");
  if (!cleanBase || !Number.isFinite(startSec) || startSec <= 0.5) return cleanBase;
  const sep = cleanBase.includes("?") ? "&" : "?";
  return `${cleanBase}${sep}start=${startSec.toFixed(2)}`;
}

/**
 * PureCloud View 专属影院播放器（`playerMode="view"`）：
 * - 独立于网盘文件预览的 `VideoPlayerView`，专为已加入 View 书库整理的电影/剧集设计；
 * - 顶栏「View」标识 + 剧集序号 + 锁屏防误触 + 护眼柔暗调光 + 右侧选集抽屉 + View 观影调校工作台；
 * - 独立持久化 `cg_view_player_prefs_v1`（去色带、影院/动漫场景、片头跳过、自动连播下一集、7大音效与8大滤镜）；
 * - Android 端通过 `playerMode="view"` + `episodes` 直驱原生 `NativeVideoPlayerOverlay` View 影院模式。
 */
export default function ViewVideoPlayer({
  entry,
  episodes,
  onSelectEpisode,
  onClose,
  onToast,
}: ViewVideoPlayerProps) {
  useRegisterModalWindowOverlay(true);
  const reactUid = useId().replace(/:/g, "");
  const svgFilterId = `cg-view-theater-filter-${reactUid}`;
  const library = useLibrary();

  const stageRef = useRef<HTMLDivElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const hlsRef = useRef<Hls | null>(null);
  const dspRef = useRef<WebAudioDspGraph | null>(null);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hudTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const longPressTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const silentReconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const silentReconnectCountRef = useRef<number>(0);
  const resumeSeekRef = useRef<number | null>(null);
  const streamOffsetRef = useRef<number>(0);
  const knownDurationRef = useRef<number>(0);
  const playedPathRef = useRef<string>("");
  const lastCaptureTsRef = useRef<number>(0);
  const latestSnapRef = useRef<{ time: number; duration: number; frame: string | null }>({
    time: 0,
    duration: 0,
    frame: null,
  });

  const episodeList = useMemo(
    () => (episodes.length > 0 ? episodes : [entry]),
    [episodes, entry]
  );
  const activeIdx = useMemo(
    () => Math.max(0, episodeList.findIndex((item) => item.full_path === entry.full_path)),
    [episodeList, entry.full_path]
  );
  const hasPrev = activeIdx > 0;
  const hasNext = activeIdx >= 0 && activeIdx < episodeList.length - 1;

  const entryRef = useRef(entry);
  entryRef.current = entry;
  const episodeListRef = useRef(episodeList);
  episodeListRef.current = episodeList;
  const activeIdxRef = useRef(activeIdx);
  activeIdxRef.current = activeIdx;
  const onSelectRef = useRef(onSelectEpisode);
  onSelectRef.current = onSelectEpisode;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const [prefs, setPrefs] = useState<VideoPlayerPrefs>(() => loadVideoPlayerPrefs(true));
  const prefsRef = useRef(prefs);
  prefsRef.current = prefs;

  const updatePrefs = useCallback((patch: Partial<VideoPlayerPrefs>) => {
    setPrefs((prev) => saveVideoPlayerPrefs({ ...prev, ...patch }, true));
  }, []);

  const [playMeta, setPlayMeta] = useState<VideoPlaySourcesResponse | null>(null);
  const [activeSourceId, setActiveSourceId] = useState<string>("");
  const [resolvedUrl, setResolvedUrl] = useState<string>("");
  const [loadingSource, setLoadingSource] = useState<boolean>(true);
  const [buffering, setBuffering] = useState<boolean>(false);
  const [fatalError, setFatalError] = useState<string | null>(null);
  const [nativeAndroidActive, setNativeAndroidActive] = useState<boolean>(false);

  const [playing, setPlaying] = useState<boolean>(false);
  const [muted, setMuted] = useState<boolean>(false);
  const [volume, setVolume] = useState<number>(1);
  const [currentTime, setCurrentTime] = useState<number>(0);
  const [duration, setDuration] = useState<number>(0);
  const [videoDims, setVideoDims] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [isFullscreen, setIsFullscreen] = useState<boolean>(false);
  const [controlsVisible, setControlsVisible] = useState<boolean>(true);
  const [locked, setLocked] = useState<boolean>(false);
  const [panel, setPanel] = useState<ViewPanel>("none");
  const [hudText, setHudText] = useState<string | null>(null);
  const [boost2x, setBoost2x] = useState<boolean>(false);
  const [reloadNonce, setReloadNonce] = useState<number>(0);

  const {
    enabled: subtitlesEnabled,
    setEnabled: setSubtitlesEnabled,
    original: subtitleOriginal,
    translated: subtitleTranslation,
    status: subtitleStatus,
  } = useVideoSubtitles(entry.full_path, currentTime);

  const showHud = useCallback((msg: string) => {
    setHudText(msg);
    if (hudTimerRef.current) clearTimeout(hudTimerRef.current);
    hudTimerRef.current = setTimeout(() => setHudText(null), 1500);
  }, []);

  const armAutoHide = useCallback(() => {
    setControlsVisible(true);
    if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
    hideTimerRef.current = setTimeout(() => {
      if (panel === "none" && videoRef.current && !videoRef.current.paused) {
        setControlsVisible(false);
      }
    }, 3200);
  }, [panel]);

  const activeSourceObj = useMemo<VideoQualitySource | null>(() => {
    if (!playMeta || playMeta.sources.length === 0) return null;
    return (
      playMeta.sources.find((s) => s.id === activeSourceId) ||
      playMeta.sources.find((s) => s.is_raw_source) ||
      playMeta.sources[0]
    );
  }, [playMeta, activeSourceId]);

  const activeFilterPreset = useMemo(
    () => VIDEO_FILTER_PRESETS.find((f) => f.id === prefs.filterId) || VIDEO_FILTER_PRESETS[0],
    [prefs.filterId]
  );

  const sharpenKernel = useMemo(
    () => buildSharpenKernelMatrix(prefs.enhanceStrength),
    [prefs.enhanceStrength]
  );
  const colorMatrixStr = useMemo(
    () => interpolateColorMatrixString(activeFilterPreset, prefs.filterIntensity / 100),
    [activeFilterPreset, prefs.filterIntensity]
  );
  const toneTransfer = useMemo(
    () =>
      computeToneTransferParams(
        prefs.enhanceEnabled,
        prefs.enhanceStrength,
        activeFilterPreset,
        prefs.filterIntensity
      ),
    [prefs.enhanceEnabled, prefs.enhanceStrength, activeFilterPreset, prefs.filterIntensity]
  );

  const videoFilterCss = useMemo(() => {
    const active =
      prefs.deband > 0 ||
      (prefs.enhanceEnabled && prefs.enhanceStrength > 0) ||
      (prefs.filterId !== "original" && prefs.filterIntensity > 0);
    return active ? `url(#${svgFilterId})` : "none";
  }, [prefs.deband, prefs.enhanceEnabled, prefs.enhanceStrength, prefs.filterId, prefs.filterIntensity, svgFilterId]);

  const commitSnapshot = useCallback((withFrame: boolean) => {
    const cur = entryRef.current;
    const v = videoRef.current;
    if (!v || playedPathRef.current !== cur.full_path) return;
    const rawPos = Number.isFinite(v.currentTime) ? v.currentTime : 0;
    const pos = Math.max(0, streamOffsetRef.current + rawPos);
    const dur =
      Number.isFinite(v.duration) && v.duration > 0
        ? Math.max(knownDurationRef.current, v.duration)
        : knownDurationRef.current;
    if (pos <= 0.2) return;
    let frame = latestSnapRef.current.frame;
    const now = Date.now();
    if (withFrame && now - lastCaptureTsRef.current > 2200) {
      const captured = captureFrame(v);
      if (captured) {
        frame = captured;
        lastCaptureTsRef.current = now;
      }
    }
    latestSnapRef.current = { time: pos, duration: dur, frame };
    updateVideoPlaybackSnapshot(cur, pos, dur, frame);
  }, []);

  // 应用 WebAudio DSP 音效（仅本机回环 /cg-media/ 避免跨域静音）
  const applyWebAudioDsp = useCallback(() => {
    const video = videoRef.current;
    if (!video || !resolvedUrl.includes("/cg-media/")) return;
    const preset =
      SOUND_EFFECT_PRESETS.find((s) => s.id === prefs.soundEffect) || SOUND_EFFECT_PRESETS[0];
    const needDsp = prefs.soundEffect !== "standard" || prefs.volumeBoost > 1.02;
    if (!needDsp && !dspRef.current) return;
    try {
      if (!dspRef.current) {
        const AudioCtx =
          window.AudioContext ||
          (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
        if (!AudioCtx) return;
        const ctx = new AudioCtx();
        const src = ctx.createMediaElementSource(video);
        const hp = ctx.createBiquadFilter();
        hp.type = "highpass";
        const bass = ctx.createBiquadFilter();
        bass.type = "lowshelf";
        bass.frequency.value = 120;
        const vocal = ctx.createBiquadFilter();
        vocal.type = "peaking";
        vocal.frequency.value = 1800;
        vocal.Q.value = 1.1;
        const presence = ctx.createBiquadFilter();
        presence.type = "peaking";
        presence.frequency.value = 4600;
        presence.Q.value = 1.2;
        const air = ctx.createBiquadFilter();
        air.type = "highshelf";
        air.frequency.value = 9500;
        const compressor = ctx.createDynamicsCompressor();
        const masterGain = ctx.createGain();
        src
          .connect(hp)
          .connect(bass)
          .connect(vocal)
          .connect(presence)
          .connect(air)
          .connect(compressor)
          .connect(masterGain)
          .connect(ctx.destination);
        dspRef.current = { ctx, hp, bass, vocal, presence, air, compressor, masterGain };
      }
      const g = dspRef.current;
      const t = g.ctx.currentTime;
      g.hp.frequency.setTargetAtTime(preset.hpFreq, t, 0.04);
      g.bass.gain.setTargetAtTime(preset.bassGain, t, 0.04);
      g.vocal.gain.setTargetAtTime(preset.vocalGain, t, 0.04);
      g.presence.gain.setTargetAtTime(preset.presenceGain, t, 0.04);
      g.air.gain.setTargetAtTime(preset.airGain, t, 0.04);
      g.compressor.threshold.setTargetAtTime(preset.compThreshold, t, 0.04);
      g.compressor.ratio.setTargetAtTime(preset.compRatio, t, 0.04);
      g.masterGain.gain.setTargetAtTime(preset.makeupGain * prefs.volumeBoost, t, 0.04);
    } catch {
      // 忽略 WebAudio 创建失败，保证原生音频正常播放
    }
  }, [prefs.soundEffect, prefs.volumeBoost, resolvedUrl]);

  useEffect(() => {
    applyWebAudioDsp();
  }, [applyWebAudioDsp]);

  useEffect(() => {
    if (videoRef.current) {
      videoRef.current.playbackRate = boost2x ? 2.0 : prefs.playbackRate;
    }
  }, [prefs.playbackRate, boost2x]);

  // Android 原生字幕同步
  useEffect(() => {
    if (!nativeAndroidActive) return;
    updateAndroidNativeSubtitles(
      JSON.stringify({
        fullPath: entry.full_path,
        enabled: subtitlesEnabled,
        original: subtitleOriginal,
        translation: subtitleTranslation,
        status: subtitleStatus,
      })
    );
  }, [nativeAndroidActive, entry.full_path, subtitlesEnabled, subtitleOriginal, subtitleTranslation, subtitleStatus]);

  // 监听 Android 原生 View 播放器事件（含选集切换 selectEpisode）
  useEffect(() => {
    if (!isAndroidNativeVideoPlayerAvailable()) return;
    window.__onAndroidNativeVideoEvent = (payloadJson: string) => {
      try {
        const evt = JSON.parse(payloadJson) as {
          type?: string;
          fullPath?: string;
          targetPath?: string;
          played?: boolean;
          currentTime?: number;
          duration?: number;
          frameDataUrl?: string;
          prefs?: Partial<VideoPlayerPrefs>;
          subtitlesEnabled?: boolean;
          error?: string;
        };
        if (evt.type === "subtitle") {
          if (typeof evt.subtitlesEnabled === "boolean") {
            setSubtitlesEnabled(evt.fullPath || entryRef.current.full_path, evt.subtitlesEnabled);
          }
          if (typeof evt.currentTime === "number" && Number.isFinite(evt.currentTime)) {
            setCurrentTime(evt.currentTime);
          }
          return;
        }
        if (evt.prefs) {
          const synced = saveVideoPlayerPrefs(sanitizeVideoPlayerPrefs(evt.prefs), true);
          setPrefs(synced);
        }
        const cur = entryRef.current;
        const pos = typeof evt.currentTime === "number" && Number.isFinite(evt.currentTime) ? evt.currentTime : 0;
        const dur = typeof evt.duration === "number" && Number.isFinite(evt.duration) ? evt.duration : 0;
        if (evt.played && pos > 0) {
          updateVideoPlaybackSnapshot(cur, pos, dur, evt.frameDataUrl || null);
        }
        if (evt.type === "selectEpisode" && evt.targetPath) {
          const target = episodeListRef.current.find((ep) => ep.full_path === evt.targetPath);
          if (target) onSelectRef.current(target);
        } else if (evt.type === "prev") {
          const prev = episodeListRef.current[activeIdxRef.current - 1];
          if (prev) onSelectRef.current(prev);
        } else if (evt.type === "next") {
          const next = episodeListRef.current[activeIdxRef.current + 1];
          if (next) onSelectRef.current(next);
        } else if (evt.type === "closed") {
          setNativeAndroidActive(false);
          onCloseRef.current();
        } else if (evt.type === "error") {
          setNativeAndroidActive(false);
          if (evt.error) onToast(`View 原生播放器回退：${evt.error}`);
        }
      } catch {
        // ignore
      }
    };
    return () => {
      delete window.__onAndroidNativeVideoEvent;
      closeAndroidNativeVideoPlayer();
    };
  }, [onToast, setSubtitlesEnabled]);

  // 切视频时归零静默重连计数，并监听网络恢复事件自动静默重连
  useEffect(() => {
    silentReconnectCountRef.current = 0;
    if (silentReconnectTimerRef.current) {
      clearTimeout(silentReconnectTimerRef.current);
      silentReconnectTimerRef.current = null;
    }
    return () => {
      if (silentReconnectTimerRef.current) {
        clearTimeout(silentReconnectTimerRef.current);
        silentReconnectTimerRef.current = null;
      }
    };
  }, [entry.full_path]);

  useEffect(() => {
    const onOnline = () => {
      if (fatalError) {
        silentReconnectCountRef.current = 0;
        setFatalError(null);
        setReloadNonce((n) => n + 1);
      }
    };
    window.addEventListener("online", onOnline);
    return () => window.removeEventListener("online", onOnline);
  }, [fatalError]);

  // 加载 View 视频片源（支持离线副本 + 秒开缓存 + Android View 原生模式）
  useEffect(() => {
    let cancelled = false;
    playedPathRef.current = "";
    streamOffsetRef.current = 0;
    if (hlsRef.current) {
      hlsRef.current.destroy();
      hlsRef.current = null;
    }
    setLoadingSource(true);
    setBuffering(true);
    setFatalError(null);
    setVideoDims({ w: 0, h: 0 });
    setCurrentTime(0);
    setDuration(0);

    const boot = async () => {
      try {
        const resumeInfo =
          peekVideoResumeInfo(entry.full_path) || (await getVideoResumeInfo(entry.full_path));
        if (cancelled) return;
        const rawResume = resumeInfo?.playbackTime && resumeInfo.playbackTime > 2 ? resumeInfo.playbackTime : 0;
        const initialDur = resumeInfo?.duration && resumeInfo.duration > 0 ? resumeInfo.duration : 0;
        knownDurationRef.current = initialDur;
        if (initialDur > 0) setDuration(initialDur);

        const skipIntro = prefsRef.current.skipIntroSec ?? 0;
        const effectiveStart =
          rawResume > 2 ? rawResume : skipIntro > 0 ? skipIntro : 0;
        resumeSeekRef.current = effectiveStart > 0 ? effectiveStart : null;

        let initialSources: VideoQualitySource[] = [];
        let defaultId = "";
        let audioNote = "";

        if (entry.offlinePath) {
          const single: VideoQualitySource = {
            id: "offline_local",
            label: "离线副本",
            sub_label: "本机无损",
            badge: "离线",
            url: entry.offlinePath,
            is_hls: false,
            is_featured: true,
            hdr_enhance: false,
            container_ext: entry.name.split(".").pop()?.toLowerCase() || "mp4",
            is_raw_source: true,
            width: 0,
            height: 0,
            fps: 0,
            size_bytes: entry.size,
          };
          initialSources = [single];
          defaultId = single.id;
          setPlayMeta({
            drive_kind: entry.drive_kind,
            default_source_id: single.id,
            sources: [single],
            quark_svip_unlocked: false,
            audio_note: "本机离线直通",
            duration_sec: initialDur || undefined,
          });
        } else {
          const fastStart = await invoke<VideoFastStartResponse>("fs_get_video_fast_start", {
            fullPath: entry.full_path,
          }).catch(() => null);
          if (cancelled) return;
          if (fastStart?.cached_sources && fastStart.cached_sources.sources.length > 0) {
            initialSources = fastStart.cached_sources.sources;
            defaultId =
              fastStart.cached_sources.default_source_id || fastStart.cached_sources.sources[0].id;
            audioNote = fastStart.cached_sources.audio_note || "";
            if (fastStart.cached_sources.duration_sec && fastStart.cached_sources.duration_sec > 0) {
              knownDurationRef.current = fastStart.cached_sources.duration_sec;
              setDuration(fastStart.cached_sources.duration_sec);
            }
            setPlayMeta(fastStart.cached_sources);
          } else {
            const instantUrl =
              fastStart?.instant_url ||
              (await invoke<string>("fs_get_gateway_stream_url", {
                fullPath: entry.full_path,
              }).catch(() => entry.stream_url));
            if (cancelled) return;
            if (instantUrl) {
              const single: VideoQualitySource = {
                id: "view_instant_raw",
                label: "原画",
                sub_label: "View 直通",
                badge: "原画",
                url: instantUrl,
                is_hls: /\.m3u8(\?|$)/i.test(instantUrl),
                is_featured: true,
                hdr_enhance: false,
                container_ext: entry.name.split(".").pop()?.toLowerCase() || "mp4",
                is_raw_source: true,
                width: 0,
                height: 0,
                fps: 0,
                size_bytes: entry.size,
              };
              initialSources = [single];
              defaultId = single.id;
              setPlayMeta({
                drive_kind: entry.drive_kind,
                default_source_id: single.id,
                sources: [single],
                quark_svip_unlocked: false,
                audio_note: "",
                duration_sec: initialDur || undefined,
              });
            }
          }
        }

        // Android 端直驱原生 View 影院模式（携带选集清单与 View 专属偏好）
        if (isAndroidNativeVideoPlayerAvailable() && initialSources.length > 0) {
          const payload = JSON.stringify({
            fullPath: entry.full_path,
            title: entry.name,
            driveKind: entry.drive_kind,
            playerMode: "view",
            viewMode: true,
            sizeLabel: formatBytes(entry.size),
            audioNote,
            hasPrev: activeIdxRef.current > 0,
            hasNext: activeIdxRef.current < episodeListRef.current.length - 1,
            resumeSec: rawResume,
            durationSec: knownDurationRef.current,
            defaultSourceId: defaultId,
            sources: initialSources,
            episodes: episodeListRef.current.map((ep, idx) => ({
              fullPath: ep.full_path,
              title: ep.name,
              episodeLabel: `第 ${idx + 1} 集`,
              active: ep.full_path === entry.full_path,
            })),
            prefs: prefsRef.current,
          });
          if (openAndroidNativeVideoPlayer(payload)) {
            setNativeAndroidActive(true);
            setLoadingSource(false);
            setBuffering(false);
            if (!entry.offlinePath) {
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

        // 桌面 WebView View 影院播放器
        const chosen =
          initialSources.find((s) => s.id === defaultId) ||
          initialSources.find((s) => s.is_raw_source) ||
          initialSources[0];
        if (!chosen) {
          setFatalError("无法解析当前 View 视频地址，请检查网盘连接");
          setLoadingSource(false);
          setBuffering(false);
          return;
        }
        setActiveSourceId(chosen.id);
        setResolvedUrl(chosen.url);
        setLoadingSource(false);

        if (!entry.offlinePath) {
          void invoke<VideoPlaySourcesResponse>("fs_get_video_play_sources", {
            fullPath: entry.full_path,
          })
            .then((fullRes) => {
              if (cancelled || !fullRes || fullRes.sources.length === 0) return;
              setPlayMeta(fullRes);
              if (fullRes.duration_sec && fullRes.duration_sec > 0) {
                knownDurationRef.current = Math.max(knownDurationRef.current, fullRes.duration_sec);
                setDuration((prev) => Math.max(prev, fullRes.duration_sec || 0));
              }
            })
            .catch(() => {});
        }
      } catch (err) {
        if (!cancelled) {
          setFatalError(err instanceof Error ? err.message : String(err));
          setLoadingSource(false);
          setBuffering(false);
        }
      }
    };

    void boot();
    return () => {
      cancelled = true;
      commitSnapshot(true);
    };
  }, [entry, reloadNonce, commitSnapshot]);

  // 挂载视频流到 <video>（支持原生 MP4 与 HLS）
  useEffect(() => {
    if (nativeAndroidActive || !resolvedUrl || !videoRef.current) return;
    const video = videoRef.current;
    if (hlsRef.current) {
      hlsRef.current.destroy();
      hlsRef.current = null;
    }

    const startSec = resumeSeekRef.current ?? 0;
    const isHls = Boolean(activeSourceObj?.is_hls || /\.m3u8(\?|$)/i.test(resolvedUrl));
    const finalUrl = isFfmpegCompatUrl(resolvedUrl) && startSec > 2
      ? withFfmpegStartParam(resolvedUrl, startSec)
      : resolvedUrl;
    if (isFfmpegCompatUrl(resolvedUrl) && startSec > 2) {
      streamOffsetRef.current = startSec;
      resumeSeekRef.current = null;
    } else {
      streamOffsetRef.current = 0;
    }

    const startPlay = () => {
      video.playbackRate = prefsRef.current.playbackRate;
      void video.play().catch(() => {});
    };

    if (isHls && Hls.isSupported()) {
      const hls = new Hls({ enableWorker: true, lowLatencyMode: false });
      hlsRef.current = hls;
      hls.loadSource(finalUrl);
      hls.attachMedia(video);
      hls.on(Hls.Events.MANIFEST_PARSED, () => {
        if (resumeSeekRef.current && resumeSeekRef.current > 2) {
          const target = resumeSeekRef.current;
          resumeSeekRef.current = null;
          try {
            video.currentTime = target;
            showHud(
              peekVideoResumeInfo(entryRef.current.full_path)?.playbackTime
                ? `续播至 ${formatClock(target)}`
                : `View 已跳过片头 ${Math.round(target)}s`
            );
          } catch {
            // ignore
          }
        }
        startPlay();
      });
      hls.on(Hls.Events.ERROR, (_evt, data) => {
        if (data.fatal) {
          setFatalError("视频流加载中断，请重试或切换清晰度");
          setBuffering(false);
        }
      });
    } else {
      video.src = finalUrl;
      video.load();
      startPlay();
    }
  }, [resolvedUrl, nativeAndroidActive, activeSourceObj?.is_hls, showHud]);

  const togglePlay = useCallback(() => {
    const v = videoRef.current;
    if (!v) return;
    triggerHaptic("light");
    if (v.paused) {
      void v.play().catch(() => {});
    } else {
      v.pause();
    }
    armAutoHide();
  }, [armAutoHide]);

  const seekTo = useCallback(
    (targetSec: number) => {
      const v = videoRef.current;
      if (!v) return;
      const maxDur = duration > 0 ? duration : v.duration || 0;
      const clamped = Math.max(0, maxDur > 0 ? Math.min(maxDur, targetSec) : targetSec);
      if (isFfmpegCompatUrl(resolvedUrl)) {
        streamOffsetRef.current = clamped;
        const nextUrl = withFfmpegStartParam(resolvedUrl, clamped);
        v.src = nextUrl;
        v.load();
        void v.play().catch(() => {});
      } else {
        v.currentTime = clamped;
      }
      setCurrentTime(clamped);
      armAutoHide();
    },
    [duration, resolvedUrl, armAutoHide]
  );

  const toggleFullscreen = useCallback(async () => {
    triggerHaptic("light");
    const next = !isFullscreen;
    setIsFullscreen(next);
    try {
      await getCurrentWindow().setFullscreen(next);
    } catch {
      if (next) {
        await stageRef.current?.requestFullscreen?.().catch(() => {});
      } else if (document.fullscreenElement) {
        await document.exitFullscreen?.().catch(() => {});
      }
    }
  }, [isFullscreen]);

  useEffect(() => {
    return () => {
      try {
        void getCurrentWindow().setFullscreen(false).catch(() => {});
      } catch {
        // 非 Tauri 窗口环境跳过原生全屏退出
      }
      if (document.fullscreenElement) {
        void document.exitFullscreen?.().catch(() => {});
      }
    };
  }, []);

  // 键盘快捷键（Space / 左右 ±10s / 上下音量 / F 全屏 / L 锁屏 / Esc 返回）
  useEffect(() => {
    if (nativeAndroidActive) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
      if (e.key === "Escape") {
        e.preventDefault();
        if (panel !== "none") {
          setPanel("none");
        } else if (isFullscreen) {
          void toggleFullscreen();
        } else {
          commitSnapshot(true);
          onClose();
        }
      } else if (locked) {
        return;
      } else if (e.key === " " || e.key === "k") {
        e.preventDefault();
        togglePlay();
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        seekTo(currentTime - 10);
        showHud("快退 10 秒");
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        seekTo(currentTime + 10);
        showHud("快进 10 秒");
      } else if (e.key === "f" || e.key === "F") {
        e.preventDefault();
        void toggleFullscreen();
      } else if (e.key === "l" || e.key === "L") {
        e.preventDefault();
        setLocked((prev) => !prev);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [nativeAndroidActive, panel, isFullscreen, locked, currentTime, togglePlay, seekTo, toggleFullscreen, showHud, commitSnapshot, onClose]);

  const cycleFitMode = () => {
    const order: FitMode[] = ["contain", "cover", "fill"];
    const next = order[(order.indexOf(prefs.fitMode) + 1) % order.length];
    updatePrefs({ fitMode: next });
    showHud(`画面比例：${FIT_LABELS[next]}`);
  };

  if (nativeAndroidActive) {
    return (
      <div
        data-testid="view-video-player"
        data-player-mode="view"
        className="fixed inset-0 z-[130] flex flex-col items-center justify-center gap-3 bg-black text-white"
      >
        <Film className="h-8 w-8 text-white/75" />
        <p className="text-sm font-semibold">View 原生影院播放器运行中</p>
        <button
          type="button"
          onClick={() => {
            closeAndroidNativeVideoPlayer();
            setNativeAndroidActive(false);
            onClose();
          }}
          className="cg-tap rounded-full bg-white/15 px-4 py-1.5 text-xs font-medium text-white"
        >
          返回 View
        </button>
      </div>
    );
  }

  const remainingSec = Math.max(0, duration - currentTime);
  const progressPct = duration > 0 ? Math.min(100, Math.max(0, (currentTime / duration) * 100)) : 0;

  return (
    <div
      ref={stageRef}
      data-testid="view-video-player"
      data-player-mode="view"
      onPointerMove={(e) => {
        if (e.pointerType === "mouse") armAutoHide();
      }}
      className="fixed inset-0 z-[130] flex flex-col justify-between overflow-hidden bg-[#050608] text-white select-none"
    >
      {/* View 影院 SVG 实时滤镜管线：去色带 (Deband) + 超清锐化 + 动态对比 + 8 大电影滤镜 */}
      <svg className="pointer-events-none absolute h-0 w-0" aria-hidden="true">
        <defs>
          <filter id={svgFilterId} colorInterpolationFilters="sRGB">
            {prefs.deband > 0 && (
              <>
                <feGaussianBlur in="SourceGraphic" stdDeviation="1.4" edgeMode="duplicate" result="smooth" />
                <feBlend in="SourceGraphic" in2="smooth" mode="difference" result="delta" />
                <feColorMatrix in="delta" type="matrix" values="0 0 0 0 0  0 0 0 0 0  0 0 0 0 0  -12 -12 -12 0 1" />
                <feComponentTransfer result="mask">
                  <feFuncA type="linear" slope={prefs.deband / 100} />
                </feComponentTransfer>
                <feComposite in="smooth" in2="mask" operator="in" />
                <feComposite in2="SourceGraphic" operator="over" />
              </>
            )}
            {prefs.enhanceEnabled && prefs.enhanceStrength > 0 && (
              <feConvolveMatrix
                order="3"
                preserveAlpha="true"
                edgeMode="duplicate"
                kernelMatrix={sharpenKernel}
              />
            )}
            <feComponentTransfer>
              <feFuncR type="linear" slope={toneTransfer.slope} intercept={toneTransfer.intercept} />
              <feFuncG type="linear" slope={toneTransfer.slope} intercept={toneTransfer.intercept} />
              <feFuncB type="linear" slope={toneTransfer.slope} intercept={toneTransfer.intercept} />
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

      {/* 核心影院视频画布 */}
      <video
        ref={videoRef}
        crossOrigin={!resolvedUrl || resolvedUrl.includes("/cg-media/") ? "anonymous" : undefined}
        playsInline
        muted={muted}
        style={{
          objectFit: prefs.fitMode,
          filter: videoFilterCss,
        }}
        onClick={() => {
          if (locked) {
            setControlsVisible((v) => !v);
            return;
          }
          if (panel !== "none") {
            setPanel("none");
            return;
          }
          setControlsVisible((v) => !v);
        }}
        onDoubleClick={() => {
          if (!locked) togglePlay();
        }}
        onPointerDown={(e) => {
          if (locked || (e.button !== 0 && e.pointerType === "mouse")) return;
          if (longPressTimerRef.current) clearTimeout(longPressTimerRef.current);
          longPressTimerRef.current = setTimeout(() => {
            if (videoRef.current && !videoRef.current.paused) {
              setBoost2x(true);
              showHud("2.0x 倍速快进中");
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
        }}
        onLoadedMetadata={(e) => {
          const v = e.currentTarget;
          if (v.videoWidth > 0 && v.videoHeight > 0) {
            setVideoDims({ w: v.videoWidth, h: v.videoHeight });
          }
          if (Number.isFinite(v.duration) && v.duration > 0) {
            knownDurationRef.current = Math.max(knownDurationRef.current, v.duration);
            setDuration(knownDurationRef.current);
          }
          if (resumeSeekRef.current && resumeSeekRef.current > 2 && !isFfmpegCompatUrl(resolvedUrl)) {
            const target = resumeSeekRef.current;
            resumeSeekRef.current = null;
            try {
              v.currentTime = target;
              showHud(
                peekVideoResumeInfo(entry.full_path)?.playbackTime
                  ? `续播至 ${formatClock(target)}`
                  : `View 已跳过片头 ${Math.round(target)}s`
              );
            } catch {
              // ignore
            }
          }
        }}
        onTimeUpdate={(e) => {
          const v = e.currentTarget;
          const pos = Math.max(0, streamOffsetRef.current + (v.currentTime || 0));
          setCurrentTime(pos);
          if (Number.isFinite(v.duration) && v.duration > 0 && v.duration > duration) {
            knownDurationRef.current = v.duration;
            setDuration(v.duration);
          }
        }}
        onPlay={() => {
          setPlaying(true);
          armAutoHide();
        }}
        onPlaying={() => {
          playedPathRef.current = entry.full_path;
          silentReconnectCountRef.current = 0;
          setPlaying(true);
          setBuffering(false);
          setFatalError(null);
          window.setTimeout(() => commitSnapshot(true), 600);
        }}
        onWaiting={() => setBuffering(true)}
        onPause={() => {
          setPlaying(false);
          setControlsVisible(true);
          commitSnapshot(true);
        }}
        onEnded={() => {
          commitSnapshot(true);
          if (prefs.autoNext !== false && hasNext) {
            const nextEp = episodeList[activeIdx + 1];
            if (nextEp) {
              showHud(`即将自动连播下一集：${nextEp.name}`);
              onSelectEpisode(nextEp);
            }
          }
        }}
        onError={() => {
          // 连接偶发中断时先静默自动拉取最新片源原地续播（最多 2 次），零提示、零弹窗打扰
          if (silentReconnectCountRef.current < 2) {
            const attempt = silentReconnectCountRef.current;
            silentReconnectCountRef.current += 1;
            commitSnapshot(false);
            const curPos = latestSnapRef.current.time;
            if (curPos > 1) {
              resumeSeekRef.current = curPos;
            }
            setBuffering(true);
            setFatalError(null);
            if (silentReconnectTimerRef.current) {
              clearTimeout(silentReconnectTimerRef.current);
            }
            silentReconnectTimerRef.current = setTimeout(() => {
              setReloadNonce((n) => n + 1);
            }, attempt === 0 ? 600 : 1500);
            return;
          }
          setBuffering(false);
          setFatalError("当前视频解码失败或连接中断，请点击重试或使用外部播放器");
        }}
        className="absolute inset-0 h-full w-full bg-black"
      />

      {/* View 专属夜间护眼调光遮罩 */}
      {(prefs.dimScreen ?? 0) > 0 && (
        <div
          aria-hidden="true"
          style={{ backgroundColor: `rgba(0, 0, 0, ${(prefs.dimScreen ?? 0) / 100})` }}
          className="pointer-events-none absolute inset-0 z-10"
        />
      )}

      {/* 双语字幕渲染层 */}
      {subtitlesEnabled && (subtitleOriginal || subtitleStatus) && (
        <div
          className={`pointer-events-none absolute inset-x-6 z-20 flex flex-col items-center gap-1 text-center transition-all ${
            controlsVisible && !locked ? "bottom-32" : "bottom-6"
          }`}
        >
          {subtitleTranslation && (
            <div className="max-w-[88%] whitespace-pre-line rounded-lg bg-black/75 px-3 py-1 text-[clamp(15px,2.4vw,24px)] font-medium text-white">
              {subtitleTranslation}
            </div>
          )}
          {subtitleOriginal && (
            <div className="max-w-[88%] whitespace-pre-line rounded-lg bg-black/75 px-3 py-1 text-[clamp(12px,1.8vw,17px)] text-white/90">
              {subtitleOriginal}
            </div>
          )}
          {subtitleStatus && (
            <div role="status" className="rounded-lg bg-black/75 px-2.5 py-1 text-xs text-white/85">
              {subtitleStatus}
            </div>
          )}
        </div>
      )}

      {/* 缓冲 / 错误 / HUD 浮层 */}
      {(loadingSource || buffering) && !fatalError && (
        <div className="pointer-events-none absolute inset-0 z-20 flex flex-col items-center justify-center gap-2.5">
          <div className="liquid-glass-elevated cg-text flex flex-col items-center gap-2 rounded-2xl px-5 py-3.5 shadow-xl">
            <StreamFlowLoader size={30} color="var(--cg-accent)" />
            <span className="text-xs font-medium">
              {loadingSource ? "View 正在准备片源…" : "缓冲中…"}
            </span>
          </div>
        </div>
      )}

      {hudText && (
        <div className="liquid-glass-elevated cg-text pointer-events-none absolute top-20 left-1/2 z-30 -translate-x-1/2 rounded-full px-4 py-1.5 text-xs font-medium shadow-lg">
          {hudText}
        </div>
      )}

      {fatalError && (
        <div className="cg-overlay absolute inset-0 z-30 flex items-center justify-center p-4">
          <div className="liquid-glass-elevated cg-text w-full max-w-sm space-y-3 rounded-[24px] p-5 text-center shadow-2xl">
            <div className="text-sm font-semibold">View 播放遇到问题</div>
            <p className="cg-text-muted text-xs leading-relaxed">{fatalError}</p>
            <div className="flex items-center justify-center gap-2 pt-1">
              <button
                type="button"
                onClick={() => {
                  silentReconnectCountRef.current = 0;
                  setReloadNonce((n) => n + 1);
                }}
                className="cg-btn-primary inline-flex items-center gap-1.5 rounded-full px-4 py-1.5 text-xs font-semibold"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                重试
              </button>
              {resolvedUrl && (
                <button
                  type="button"
                  onClick={() => void openExternalBrowser(resolvedUrl)}
                  className="cg-btn-secondary inline-flex items-center gap-1.5 rounded-full px-3.5 py-1.5 text-xs font-medium"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  外部播放
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* 锁屏浮钮 */}
      {locked && controlsVisible && (
        <button
          type="button"
          aria-label="解除锁屏"
          onClick={() => {
            setLocked(false);
            armAutoHide();
          }}
          className="liquid-glass-elevated cg-tap cg-text absolute top-1/2 left-5 z-30 flex h-11 w-11 -translate-y-1/2 items-center justify-center rounded-full shadow-lg"
        >
          <Lock className="h-4.5 w-4.5" />
        </button>
      )}

      {/* 顶部 View 液态主题顶栏（空白处支持直接拖拽移动窗口 / 双击最大化） */}
      <header
        data-testid="view-player-header"
        onMouseDown={startDesktopWindowDragIfBlank}
        onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
        style={{
          opacity: controlsVisible && !locked ? 1 : 0,
          transform: controlsVisible && !locked ? "translate3d(0,0,0)" : "translate3d(0,-12px,0)",
          pointerEvents: controlsVisible && !locked ? "auto" : "none",
          transition: "opacity 200ms ease, transform 200ms cubic-bezier(0.22,1,0.36,1)",
        }}
        className="relative z-30 px-3 pt-2.5 sm:px-5 sm:pt-3.5"
      >
        <div
          onMouseDown={startDesktopWindowDragIfBlank}
          onDoubleClick={toggleDesktopWindowMaximizeIfBlank}
          className="liquid-glass-elevated cg-text flex items-center justify-between gap-3 rounded-[20px] px-3 py-2 shadow-lg sm:px-3.5"
        >
          <div className="flex min-w-0 flex-1 items-center gap-2.5">
            <button
              type="button"
              aria-label="退出 View 播放"
              onClick={() => {
                commitSnapshot(true);
                onClose();
              }}
              className="cg-btn-secondary flex h-8.5 w-8.5 shrink-0 items-center justify-center rounded-full"
            >
              <ArrowLeft className="h-4 w-4" />
            </button>

            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2">
                <span
                  data-testid="view-player-badge"
                  className="cg-icon-tray cg-accent-text inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10.5px] font-bold tracking-wide"
                >
                  <Film className="h-3 w-3" />
                  View
                </span>
                <span className="cg-text truncate text-[13.5px] font-semibold">{entry.name}</span>
                {entry.offlinePath && (
                  <span className="hidden shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-600 dark:text-emerald-300 sm:inline-flex">
                    <HardDriveDownload className="h-2.5 w-2.5" />
                    离线
                  </span>
                )}
              </div>
              <div className="cg-text-muted mt-0.5 truncate text-[11px]">
                {episodeList.length > 1 ? `第 ${activeIdx + 1} / ${episodeList.length} 集` : "View 影院"}
                {activeSourceObj ? ` · ${activeSourceObj.label}` : ""}
                {videoDims.w > 0 && videoDims.h > 0 ? ` · ${videoDims.w}×${videoDims.h}` : ""}
                {prefs.deband > 0 ? ` · 去色带 ${prefs.deband}%` : ""}
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => setLocked(true)}
              title="锁屏防误触 (L)"
              className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
            >
              <Unlock className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                const nextDim = (prefs.dimScreen ?? 0) > 0 ? 0 : 24;
                updatePrefs({ dimScreen: nextDim });
                showHud(nextDim > 0 ? `夜间护眼暗光 ${nextDim}%` : "已恢复标准亮度");
              }}
              title="夜间护眼调光"
              className={`cg-tap flex h-8 w-8 items-center justify-center rounded-full ${
                (prefs.dimScreen ?? 0) > 0
                  ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                  : "cg-btn-secondary"
              }`}
            >
              <Moon className="h-3.5 w-3.5" />
            </button>
            {episodeList.length > 1 && (
              <button
                type="button"
                data-testid="view-episodes-btn"
                onClick={() => setPanel((p) => (p === "episodes" ? "none" : "episodes"))}
                className={`cg-tap inline-flex h-8 items-center gap-1 rounded-full px-3 text-xs font-medium ${
                  panel === "episodes"
                    ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                    : "cg-btn-secondary"
                }`}
              >
                <Layers className="h-3.5 w-3.5" />
                <span>选集</span>
              </button>
            )}
            {resolvedUrl && (
              <button
                type="button"
                onClick={() => void openExternalBrowser(resolvedUrl)}
                title="外部播放器打开"
                className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            )}
            <DesktopWindowControls compact ignoreModalSuppression />
          </div>
        </div>
      </header>

      {/* 底部 View 专属液态悬浮控制岛（右侧抽屉打开时智能左移避让，绝不遮挡） */}
      <footer
        style={{
          opacity: controlsVisible && !locked ? 1 : 0,
          transform: controlsVisible && !locked ? "translate3d(0,0,0)" : "translate3d(0,16px,0)",
          pointerEvents: controlsVisible && !locked ? "auto" : "none",
          transition: "opacity 200ms ease, transform 200ms cubic-bezier(0.22,1,0.36,1), padding-right 220ms cubic-bezier(0.22,1,0.36,1)",
        }}
        className={`relative z-20 px-3 pb-3.5 sm:px-5 sm:pb-5 ${
          panel !== "none" ? "md:pr-[396px]" : ""
        }`}
      >
        <div
          data-testid="view-floating-dock"
          className="liquid-glass-elevated cg-text mx-auto max-w-4xl rounded-[24px] px-4 py-3 shadow-2xl"
        >
          {/* 进度行 */}
          <div className="flex items-center gap-2.5">
            <span className="cg-text w-11 font-mono text-[11px] font-medium">{formatClock(currentTime)}</span>
            <div className="relative flex flex-1 items-center py-1.5">
              <div className="cg-well h-1.5 w-full overflow-hidden rounded-full">
                <div
                  style={{ width: `${progressPct}%` }}
                  className="h-full rounded-full bg-[var(--cg-accent)]"
                />
              </div>
              <input
                type="range"
                aria-label="View 播放进度"
                min={0}
                max={Math.max(1, duration)}
                step={0.5}
                value={Math.min(currentTime, Math.max(1, duration))}
                onChange={(e) => seekTo(Number(e.currentTarget.value))}
                className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
              />
            </div>
            <span className="cg-text-muted w-12 text-right font-mono text-[11px]">
              {duration > 0 ? `-${formatClock(remainingSec)}` : "--:--"}
            </span>
          </div>

          {/* 播控与 View 专属工具行 */}
          <div className="mt-2 flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              {hasPrev && (
                <button
                  type="button"
                  aria-label="上一集"
                  onClick={() => onSelectEpisode(episodeList[activeIdx - 1])}
                  className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
                >
                  <SkipBack className="h-4 w-4" />
                </button>
              )}
              <button
                type="button"
                aria-label="快退 10 秒"
                onClick={() => {
                  seekTo(currentTime - 10);
                  showHud("快退 10 秒");
                }}
                className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
              >
                <Rewind className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                aria-label={playing ? "暂停" : "播放"}
                onClick={togglePlay}
                className="cg-btn-primary flex h-9.5 w-9.5 items-center justify-center rounded-full shadow-sm"
              >
                {playing ? <Pause className="h-4.5 w-4.5" /> : <Play className="h-4.5 w-4.5 translate-x-[1px]" />}
              </button>
              <button
                type="button"
                aria-label="快进 10 秒"
                onClick={() => {
                  seekTo(currentTime + 10);
                  showHud("快进 10 秒");
                }}
                className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
              >
                <FastForward className="h-3.5 w-3.5" />
              </button>
              {hasNext && (
                <button
                  type="button"
                  aria-label="下一集"
                  onClick={() => onSelectEpisode(episodeList[activeIdx + 1])}
                  className="cg-btn-secondary flex h-8 w-8 items-center justify-center rounded-full"
                >
                  <SkipForward className="h-4 w-4" />
                </button>
              )}
              <button
                type="button"
                aria-label={muted ? "取消静音" : "静音"}
                onClick={() => {
                  const nextMuted = !muted;
                  setMuted(nextMuted);
                  if (videoRef.current) videoRef.current.muted = nextMuted;
                }}
                className="cg-tap cg-text-muted hover:cg-text ml-1 hidden h-8 w-8 items-center justify-center rounded-full hover:bg-[var(--cg-hover-fill)] sm:flex"
              >
                {muted || volume === 0 ? <VolumeX className="h-4 w-4" /> : <Volume2 className="h-4 w-4" />}
              </button>
              <input
                type="range"
                aria-label="音量"
                min={0}
                max={1}
                step={0.05}
                value={muted ? 0 : volume}
                onChange={(e) => {
                  const next = Number(e.currentTarget.value);
                  setVolume(next);
                  setMuted(next === 0);
                  if (videoRef.current) {
                    videoRef.current.volume = next;
                    videoRef.current.muted = next === 0;
                  }
                }}
                className="hidden h-1 w-16 cursor-pointer accent-[var(--cg-accent)] md:block"
              />
            </div>

            <div className="flex items-center gap-1">
              <button
                type="button"
                data-testid="view-tune-btn"
                onClick={() => setPanel((p) => (p === "tune" ? "none" : "tune"))}
                className={`cg-tap inline-flex h-8 items-center gap-1 rounded-full px-3 text-xs font-medium ${
                  panel === "tune"
                    ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                    : "cg-btn-secondary"
                }`}
              >
                <SlidersHorizontal className="h-3.5 w-3.5" />
                <span>观影调校</span>
              </button>
              <button
                type="button"
                onClick={() => setPanel((p) => (p === "speed" ? "none" : "speed"))}
                className={`cg-tap h-8 rounded-full px-2.5 font-mono text-xs font-medium ${
                  panel === "speed" || Math.abs(prefs.playbackRate - 1) > 0.01
                    ? "cg-icon-tray cg-accent-text"
                    : "cg-text-muted hover:cg-text hover:bg-[var(--cg-hover-fill)]"
                }`}
              >
                {prefs.playbackRate === 1 ? "倍速" : `${prefs.playbackRate}x`}
              </button>
              <button
                type="button"
                onClick={() => setSubtitlesEnabled(entry.full_path, !subtitlesEnabled)}
                className={`cg-tap inline-flex h-8 items-center gap-1 rounded-full px-2.5 text-xs font-medium ${
                  subtitlesEnabled
                    ? "cg-icon-tray cg-accent-text"
                    : "cg-text-muted hover:cg-text hover:bg-[var(--cg-hover-fill)]"
                }`}
              >
                <Captions className="h-3.5 w-3.5" />
                <span className="hidden sm:inline">双语</span>
              </button>
              <button
                type="button"
                onClick={cycleFitMode}
                title="画面比例"
                className="cg-tap cg-text-muted hover:cg-text inline-flex h-8 items-center gap-1 rounded-full px-2.5 text-xs font-medium hover:bg-[var(--cg-hover-fill)]"
              >
                <Ratio className="h-3.5 w-3.5" />
                <span className="hidden sm:inline">{FIT_LABELS[prefs.fitMode]}</span>
              </button>
              <button
                type="button"
                aria-label={isFullscreen ? "退出全屏" : "全屏播放"}
                onClick={() => void toggleFullscreen()}
                className="cg-tap cg-text-muted hover:cg-text flex h-8 w-8 items-center justify-center rounded-full hover:bg-[var(--cg-hover-fill)]"
              >
                {isFullscreen ? <Minimize className="h-4 w-4" /> : <Maximize className="h-4 w-4" />}
              </button>
            </div>
          </div>
        </div>
      </footer>

      {/* 右侧 View 专属液态主题浮空抽屉（对齐全局微晶视觉语言，位于顶栏下方绝不遮挡窗口三键） */}
      {panel !== "none" && (
        <aside
          data-testid={`view-drawer-${panel}`}
          onClick={(e) => e.stopPropagation()}
          className="cg-gpu-layer absolute top-[72px] right-3 bottom-3.5 z-30 flex w-[min(360px,calc(100%-24px))] flex-col overflow-hidden rounded-[24px] bg-[var(--cg-surface-card-solid)] text-[var(--cg-text-primary)] shadow-2xl ring-1 ring-[var(--cg-border-subtle)] sm:top-[78px] sm:right-5 sm:bottom-5"
        >
          <div className="cg-divider flex items-center justify-between border-b px-4 pt-3.5 pb-2.5">
            <h3 className="cg-text text-[14px] font-bold tracking-tight">
              {panel === "tune"
                ? "View 观影调校"
                : panel === "episodes"
                  ? `View 选集 (${episodeList.length})`
                  : "播放倍速"}
            </h3>
            <button
              type="button"
              aria-label="关闭面板"
              onClick={() => setPanel("none")}
              className="cg-btn-secondary flex h-7 w-7 items-center justify-center rounded-full"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>

          <div className="no-scrollbar flex-1 space-y-4 overflow-y-auto px-4 pt-3.5 pb-6 text-xs">
            {panel === "tune" && (
              <>
                {/* 1. 影院场景预设 */}
                <div className="space-y-2">
                  <div className="cg-text-muted text-[11px] font-semibold">影院场景</div>
                  <div className="cg-icon-tray grid grid-cols-4 gap-1 rounded-full p-1">
                    {VIEW_SCENE_PRESETS.map((scene) => {
                      const active =
                        prefs.enhanceEnabled === scene.enhanceEnabled &&
                        prefs.enhanceStrength === scene.enhanceStrength &&
                        prefs.deband === scene.deband &&
                        prefs.filterId === scene.filterId;
                      return (
                        <button
                          key={scene.id}
                          type="button"
                          onClick={() =>
                            updatePrefs({
                              enhanceEnabled: scene.enhanceEnabled,
                              enhanceStrength: scene.enhanceStrength,
                              deband: scene.deband,
                              filterId: scene.filterId,
                            })
                          }
                          className={`cg-tap rounded-full py-1.5 font-medium ${
                            active
                              ? "cg-pill-white cg-accent-text font-semibold"
                              : "cg-text-muted"
                          }`}
                        >
                          {scene.label}
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* 2. 去色带 + 锐化 + 护眼暗光 */}
                <div className="cg-card space-y-3 rounded-2xl p-3.5">
                  <label className="block">
                    <span className="flex justify-between text-[11.5px]">
                      <span className="cg-text font-medium">去色带 (Deband)</span>
                      <span className="cg-accent-text font-mono font-semibold">{prefs.deband}%</span>
                    </span>
                    <input
                      type="range"
                      min={0}
                      max={100}
                      value={prefs.deband}
                      onChange={(e) => updatePrefs({ deband: e.currentTarget.valueAsNumber })}
                      className="mt-1.5 h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                    />
                  </label>
                  <label className="block">
                    <span className="flex justify-between text-[11.5px]">
                      <span className="cg-text font-medium">超清锐化</span>
                      <span className="cg-accent-text font-mono font-semibold">
                        {prefs.enhanceEnabled ? `${prefs.enhanceStrength}%` : "关闭"}
                      </span>
                    </span>
                    <input
                      type="range"
                      min={0}
                      max={100}
                      value={prefs.enhanceEnabled ? prefs.enhanceStrength : 0}
                      onChange={(e) => {
                        const v = e.currentTarget.valueAsNumber;
                        updatePrefs({ enhanceEnabled: v > 0, enhanceStrength: v });
                      }}
                      className="mt-1.5 h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                    />
                  </label>
                  <label className="block">
                    <span className="flex justify-between text-[11.5px]">
                      <span className="cg-text font-medium">夜间护眼暗光</span>
                      <span className="cg-accent-text font-mono font-semibold">{prefs.dimScreen ?? 0}%</span>
                    </span>
                    <input
                      type="range"
                      min={0}
                      max={45}
                      value={prefs.dimScreen ?? 0}
                      onChange={(e) => updatePrefs({ dimScreen: e.currentTarget.valueAsNumber })}
                      className="mt-1.5 h-1 w-full cursor-pointer accent-[var(--cg-accent)]"
                    />
                  </label>
                </div>

                {/* 3. 连播与片头跳过 */}
                <div className="cg-card space-y-3 rounded-2xl p-3.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="cg-text font-medium">播完自动连播下一集</span>
                    <CgSwitch
                      checked={prefs.autoNext !== false}
                      onChange={(next) => updatePrefs({ autoNext: next })}
                      label="播完自动连播下一集"
                    />
                  </div>
                  <div className="space-y-1.5">
                    <div className="cg-text-muted text-[11px] font-medium">自动跳过片头</div>
                    <div className="cg-icon-tray grid grid-cols-5 gap-1 rounded-full p-1">
                      {SKIP_INTRO_OPTIONS.map((sec) => {
                        const active = (prefs.skipIntroSec ?? 0) === sec;
                        return (
                          <button
                            key={sec}
                            type="button"
                            onClick={() => updatePrefs({ skipIntroSec: sec })}
                            className={`cg-tap rounded-full py-1 text-[11px] font-medium ${
                              active
                                ? "cg-pill-white cg-accent-text font-semibold"
                                : "cg-text-muted"
                            }`}
                          >
                            {sec === 0 ? "关" : `${sec}s`}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </div>

                {/* 4. 清晰度与片源 */}
                {playMeta && playMeta.sources.length > 1 && (
                  <div className="space-y-2">
                    <div className="cg-text-muted text-[11px] font-semibold">清晰度</div>
                    <div className="grid grid-cols-2 gap-2">
                      {playMeta.sources.map((src) => {
                        const active = src.id === activeSourceObj?.id;
                        return (
                          <button
                            key={src.id}
                            type="button"
                            onClick={() => {
                              resumeSeekRef.current = currentTime;
                              setActiveSourceId(src.id);
                              setResolvedUrl(src.url);
                              showHud(`已切换至 ${src.label}`);
                            }}
                            className={`cg-tap flex items-center justify-between rounded-xl px-3 py-2 text-left ${
                              active
                                ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)] font-semibold"
                                : "cg-card cg-text hover:bg-[var(--cg-well-bg)]"
                            }`}
                          >
                            <span className="truncate">{src.label}</span>
                            {active && <Check className="h-3.5 w-3.5 shrink-0" />}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}

                {/* 5. 影院音效与滤镜 */}
                <div className="space-y-2">
                  <div className="cg-text-muted text-[11px] font-semibold">声学音效</div>
                  <div className="grid grid-cols-2 gap-2">
                    {SOUND_EFFECT_PRESETS.map((sfx) => {
                      const active = prefs.soundEffect === sfx.id;
                      return (
                        <button
                          key={sfx.id}
                          type="button"
                          onClick={() => updatePrefs({ soundEffect: sfx.id })}
                          className={`cg-tap flex items-center justify-between rounded-xl px-3 py-2 text-left ${
                            active
                              ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)] font-semibold"
                              : "cg-card cg-text hover:bg-[var(--cg-well-bg)]"
                          }`}
                        >
                          <span className="truncate">{sfx.label}</span>
                          {active && <Check className="h-3.5 w-3.5 shrink-0" />}
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="space-y-2">
                  <div className="cg-text-muted text-[11px] font-semibold">色彩滤镜</div>
                  <div className="grid grid-cols-4 gap-1.5">
                    {VIDEO_FILTER_PRESETS.map((flt) => {
                      const active = prefs.filterId === flt.id;
                      return (
                        <button
                          key={flt.id}
                          type="button"
                          onClick={() => updatePrefs({ filterId: flt.id })}
                          className={`cg-tap rounded-xl py-2 font-medium ${
                            active
                              ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)] font-semibold"
                              : "cg-card cg-text-muted hover:cg-text hover:bg-[var(--cg-well-bg)]"
                          }`}
                        >
                          {flt.label}
                        </button>
                      );
                    })}
                  </div>
                </div>
              </>
            )}

            {panel === "episodes" && (
              <div className="space-y-1.5">
                {episodeList.map((ep, idx) => {
                  const active = ep.full_path === entry.full_path;
                  const savedPos = library.get(ep.full_path)?.position.value ?? 0;
                  return (
                    <button
                      key={ep.full_path}
                      type="button"
                      onClick={() => {
                        setPanel("none");
                        if (!active) onSelectEpisode(ep);
                      }}
                      className={`cg-tap flex w-full items-center gap-2.5 rounded-2xl px-3 py-2.5 text-left ${
                        active
                          ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)] font-semibold"
                          : "cg-card cg-text hover:bg-[var(--cg-well-bg)]"
                      }`}
                    >
                      <span className="w-6 shrink-0 font-mono text-[11px] opacity-75">
                        {String(idx + 1).padStart(2, "0")}
                      </span>
                      <span className="min-w-0 flex-1 truncate">{ep.name}</span>
                      {savedPos > 0 && !active && (
                        <span className="cg-text-muted shrink-0 font-mono text-[10px]">
                          {formatClock(savedPos)}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            )}

            {panel === "speed" && (
              <div className="grid grid-cols-2 gap-2">
                {SPEED_OPTIONS.map((sp) => {
                  const active = Math.abs(prefs.playbackRate - sp) < 0.01;
                  return (
                    <button
                      key={sp}
                      type="button"
                      onClick={() => {
                        updatePrefs({ playbackRate: sp });
                        showHud(`播放倍速：${sp}x`);
                        setPanel("none");
                      }}
                      className={`cg-tap rounded-2xl py-3 font-mono text-sm font-semibold ${
                        active
                          ? "cg-icon-tray cg-accent-text ring-1 ring-[var(--cg-accent)]"
                          : "cg-card cg-text hover:bg-[var(--cg-well-bg)]"
                      }`}
                    >
                      {sp === 1 ? "1.0x 正常" : `${sp}x`}
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </aside>
      )}
    </div>
  );
}
