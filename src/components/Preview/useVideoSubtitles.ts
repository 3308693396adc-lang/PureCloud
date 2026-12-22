import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  atTime, displayLines, nextIndex, prepareSubtitles, translationTarget,
  type SubtitleCue, type SubtitleMode,
} from "./subtitleTracks";

interface SubtitleSession {
  path: string;
  tracks: ReturnType<typeof prepareSubtitles>;
  translations: Map<string, string>;
  retryAt: number;
  status: string;
}

export function useVideoSubtitles(fullPath: string, time: number) {
  const [request, setRequest] = useState<{ path: string; mode: SubtitleMode } | null>(null);
  const [loaded, setLoaded] = useState<SubtitleSession | null>(null);
  const active = useRef<SubtitleSession | null>(null);
  const translating = useRef<SubtitleSession | null>(null);
  const mode = request?.path === fullPath ? request.mode : "off";
  const enabled = mode !== "off";

  const setMode = useCallback((path: string, mode: SubtitleMode) => {
    setRequest(mode === "off" ? null : { path, mode });
  }, []);

  useEffect(() => {
    setRequest(current => current?.path === fullPath ? current : null);
  }, [fullPath]);

  useEffect(() => {
    if (!enabled) return;
    const session: SubtitleSession = {
      path: fullPath,
      tracks: prepareSubtitles([]),
      translations: new Map(),
      retryAt: 0,
      status: "正在读取字幕…",
    };
    active.current = session;
    setLoaded(session);
    void invoke<SubtitleCue[][]>("fs_get_video_subtitles", { fullPath })
      .then(files => {
        if (active.current !== session) return;
        session.tracks = prepareSubtitles(files);
        session.status = files.length ? "" : "「字幕」文件夹和视频目录中未找到同名字幕";
        setLoaded({ ...session });
      })
      .catch((error: unknown) => {
        if (active.current !== session) return;
        session.status = String(error).includes("没有有效时间轴")
          ? "字幕文件没有有效时间轴" : "字幕读取失败，关闭后可重试";
        setLoaded({ ...session });
      });
    return () => {
      if (active.current === session) active.current = null;
    };
  }, [fullPath, enabled]);

  const track = enabled && loaded?.path === fullPath ? loaded : null;
  const target = track && translationTarget(track.tracks, mode);
  useEffect(() => {
    const session = active.current;
    if (!target || !session || !track || session.retryAt > Date.now() ||
        session.tracks !== track.tracks || translating.current === session) return;
    const cues = session.tracks.phrases;
    const current = atTime(cues, time);
    const from = nextIndex(cues, time);
    const texts = new Set<string>();
    let totalChars = 0;
    for (const item of [current, ...cues.slice(from, from + 23)]) {
      if (!item || session.translations.has(item.text) || texts.has(item.text)) continue;
      if (item.start > time + 35) break;
      const chars = [...item.text].length;
      if (chars > 4500) continue;
      if (totalChars + chars > 4500) break;
      totalChars += chars;
      texts.add(item.text);
    }
    if (!texts.size) return;
    translating.current = session;
    const batch = [...texts];
    void invoke<string[]>("translate_video_subtitles", { texts: batch, target: target === "zh" ? "zh-CN" : "en" })
      .then(translated => {
        if (active.current !== session) return;
        batch.forEach((text, index) => session.translations.set(text, translated[index]));
        session.retryAt = 0;
      })
      .catch(() => { session.retryAt = Date.now() + 15000; })
      .finally(() => {
        if (translating.current === session) translating.current = null;
        if (active.current === session) setLoaded({ ...session });
      });
  }, [target, track, time]);

  const [original, translated] = track
    ? displayLines(track.tracks, time, mode, track.translations) : ["", ""];
  const failed = target && track?.retryAt && (mode === "both" ? !translated : !original);
  return {
    enabled, mode, setMode, original, translated,
    status: !enabled ? "" : failed ? "翻译暂不可用，将自动重试" : track?.status ?? "正在读取字幕…",
  };
}
