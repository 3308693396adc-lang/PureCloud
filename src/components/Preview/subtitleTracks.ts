export type SubtitleMode = "off" | "en" | "zh" | "both";
export interface SubtitleCue { start: number; end: number; text: string }
type Language = "en" | "zh";
type Tracks = Record<Language | "phrases", SubtitleCue[]>;
const han = /[\u3400-\u9fff]/u;

// Preserve the source timestamps. Only the translation input joins short
// fragments, so seeking to the middle of a sentence gives the same translation.
function joinFragments(cues: SubtitleCue[], language: Language) {
  const groups: SubtitleCue[] = [];
  for (const cue of cues) {
    const prev = groups.at(-1);
    const text = cue.text.replace(/\s+/g, " ").trim();
    if (prev && cue.start >= prev.end - .1 && cue.start <= prev.end + .45 &&
        cue.end - prev.start <= 7 && prev.text.length + text.length <= (language === "en" ? 140 : 60) &&
        !/[.!?。！？…:：]["'”’）)]*$/.test(prev.text) && !/^[-–—>【[(（]/.test(text)) {
      prev.text += (language === "en" ? " " : "") + text;
      prev.end = cue.end;
    } else {
      groups.push({ ...cue, text });
    }
  }
  return groups;
}

export function prepareSubtitles(files: SubtitleCue[][]): Tracks {
  const tracks: Tracks = { en: [], zh: [], phrases: [] };
  for (const file of files) {
    const parts: Record<Language, SubtitleCue[]> = { en: [], zh: [] };
    const primary = file.slice(0, 100).filter(c => han.test(c.text)).length > Math.min(file.length, 100) / 2 ? "zh" : "en";
    for (const cue of file) {
      for (const line of cue.text.split(/\n|\\N|\s+[|／/]\s+/).map(s => s.trim()).filter(Boolean)) {
        const lang = han.test(line) ? "zh" : /[a-z]/i.test(line) ? "en" : primary;
        const last = parts[lang].at(-1);
        if (last && last.start === cue.start && last.end === cue.end) {
          if (!last.text.split("\n").includes(line)) last.text += "\n" + line;
        } else {
          parts[lang].push({ ...cue, text: line });
        }
      }
    }
    for (const lang of ["en", "zh"] as const) {
      if (parts[lang].length > tracks[lang].length) tracks[lang] = parts[lang];
    }
  }
  if (!tracks.en.length) tracks.phrases = joinFragments(tracks.zh, "zh");
  else if (!tracks.zh.length) tracks.phrases = joinFragments(tracks.en, "en");
  return tracks;
}

export function translationTarget(tracks: Tracks, mode: SubtitleMode): Language | null {
  if (mode === "off" || !tracks.phrases.length) return null;
  if (!tracks.zh.length && mode !== "en") return "zh";
  if (!tracks.en.length && mode !== "zh") return "en";
  return null;
}

export function nextIndex(cues: SubtitleCue[], time: number) {
  let lo = 0, hi = cues.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (cues[mid].start <= time) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

const latestEnds = new WeakMap<SubtitleCue[], number[]>();
export function atTime(cues: SubtitleCue[], time: number) {
  let ends = latestEnds.get(cues);
  if (!ends) {
    let end = 0;
    ends = cues.map(cue => (end = Math.max(end, cue.end)));
    latestEnds.set(cues, ends);
  }
  for (let i = nextIndex(cues, time) - 1; i >= 0 && ends[i] > time; i--) {
    if (cues[i].end > time) return cues[i];
  }
}

export function displayLines(tracks: Tracks, time: number, mode: SubtitleMode, translations?: Map<string, string>) {
  const en = atTime(tracks.en, time)?.text ?? "";
  const zh = atTime(tracks.zh, time)?.text ?? "";
  if (mode === "off" || (!en && !zh)) return ["", ""];
  const target = translationTarget(tracks, mode);
  const phrase = target && atTime(tracks.phrases, time);
  const translated = phrase && translations?.get(phrase.text);
  const english = en || (target === "en" && translated) || "";
  const chinese = zh || (target === "zh" && translated) || "";
  if (mode === "en") return [english, ""];
  if (mode === "zh") return [chinese, ""];
  return [english || chinese, english && chinese !== english ? chinese : ""];
}
