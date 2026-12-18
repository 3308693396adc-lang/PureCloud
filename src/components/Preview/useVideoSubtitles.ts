import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

interface SubtitleCue {
  start: number;
  end: number;
  text: string;
}

interface SubtitleSession {
  request: { path: string };
  cues: SubtitleCue[];
  latestEnd: number[];
  translations: Map<string, string>;
  status: string;
}

export function useVideoSubtitles(fullPath: string, time: number) {
  const [request, setRequest] = useState<{ path: string } | null>(null);
  const [loaded, setLoaded] = useState<SubtitleSession | null>(null);
  const active = useRef<SubtitleSession | null>(null);
  const translating = useRef<SubtitleSession | null>(null);
  const enabled = request?.path === fullPath;

  const setEnabled = useCallback((path: string, next: boolean) => {
    setRequest((current) => {
      if (next) return current?.path === path ? current : { path };
      return current?.path === path ? null : current;
    });
  }, []);

  useEffect(() => {
    setRequest((current) => current?.path === fullPath ? current : null);
  }, [fullPath]);

  useEffect(() => {
    if (!request || request.path !== fullPath) return;
    const session: SubtitleSession = {
      request,
      cues: [],
      latestEnd: [],
      translations: new Map(),
      status: "正在读取字幕…",
    };
    active.current = session;
    setLoaded(session);
    void invoke<SubtitleCue[]>("fs_get_video_subtitles", { fullPath })
      .then((cues) => {
        if (active.current !== session) return;
        session.cues = cues;
        let end = 0;
        session.latestEnd = cues.map((cue) => (end = Math.max(end, cue.end)));
        session.status = cues.length ? "" : "「字幕」文件夹及视频目录内未找到同名字幕";
        setLoaded({ ...session });
      })
      .catch(() => {
        if (active.current !== session) return;
        session.status = "字幕读取失败。关闭后可重试";
        setLoaded({ ...session });
      });
    return () => {
      if (active.current === session) active.current = null;
    };
  }, [fullPath, request]);

  const track = enabled && loaded?.request === request ? loaded : null;
  const cues = track?.cues ?? [];
  let first = 0;
  let last = cues.length;
  while (first < last) {
    const middle = (first + last) >>> 1;
    if (cues[middle].start <= time) first = middle + 1;
    else last = middle;
  }
  let current = first - 1;
  while (track && current >= 0 && track.latestEnd[current] > time && cues[current].end <= time) {
    current -= 1;
  }
  const cue = current >= 0 && cues[current].end > time ? cues[current] : null;
  const from = cue ? current : first;

  useEffect(() => {
    const session = active.current;
    if (!enabled || !session || !track || track.status || translating.current === session) return;
    const texts = new Set<string>();
    let totalChars = 0;
    for (const item of track.cues.slice(from, from + 24)) {
      if (item.start > time + 35) break;
      if (session.translations.has(item.text) || texts.has(item.text)) continue;
      const chars = [...item.text].length;
      if (chars > 4500) continue;
      if (totalChars + chars > 4500) break;
      totalChars += chars;
      texts.add(item.text);
    }
    if (texts.size === 0) return;

    translating.current = session;
    const batch = [...texts];
    void invoke<string[]>("translate_video_subtitles", { texts: batch })
      .then((translated) => {
        if (active.current !== session) return;
        batch.forEach((text, index) => session.translations.set(text, translated[index] ?? ""));
      })
      .catch(() => {
        if (active.current === session) session.status = "翻译暂不可用。关闭后可重试";
      })
      .finally(() => {
        if (translating.current === session) translating.current = null;
        if (active.current === session) setLoaded({ ...session });
      });
  }, [enabled, track, from, time]);

  const translated = cue ? track?.translations.get(cue.text) : "";
  return {
    enabled,
    setEnabled,
    original: cue?.text ?? "",
    translated: translated === cue?.text ? "" : translated ?? "",
    status: enabled ? track?.status ?? "正在读取字幕…" : "",
  };
}
