export function decodeText(bytes: Uint8Array) {
  if (bytes[0] === 0xff && bytes[1] === 0xfe)
    return new TextDecoder("utf-16le").decode(bytes);
  if (bytes[0] === 0xfe && bytes[1] === 0xff)
    return new TextDecoder("utf-16be").decode(bytes);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return new TextDecoder("gb18030").decode(bytes);
  }
}

export function chapters(text: string) {
  const pattern =
    /^(?:[ \t　]*)(?:第[0-9〇零一二三四五六七八九十百千万两廿壹贰叁]+[章节回卷部篇集]|Chapter\s+\d+|序章|楔子|后记|尾声)[^\n]{0,68}$/gim;
  const parts: { title: string; text: string }[] = [];
  let last = 0,
    title = "正文";
  const append = (end: number) => {
    const part = text.slice(last, end).trim();
    if (!part) return;
    for (let i = 0; i < part.length; i += 24000) {
      parts.push({
        title: i === 0 ? title : title + " · " + (1 + i / 24000),
        text: part.slice(i, i + 24000),
      });
    }
  };
  for (const match of text.matchAll(pattern)) {
    if (parts.length > 15000) break;
    append(match.index!);
    title = match[0].trim();
    last = match.index!;
  }
  append(text.length);
  return parts;
}

export function rankPassages(
  question: string,
  pages: { page: number; text: string }[],
  limit = 4,
) {
  const q = question.trim().toLowerCase();
  const terms = [
    ...new Set(q.match(/[a-z0-9]{2,}|[\u3400-\u9fff]/g) ?? []),
  ].slice(0, 64);
  const pairs = [
    ...new Set([...q.matchAll(/(?=([\u3400-\u9fff]{2}))/g)].map((m) => m[1])),
  ].slice(0, 64);
  return pages
    .flatMap(({ page, text }) => {
      const blocks = [];
      for (let i = 0; i < text.length; i += 800) {
        const excerpt = text.slice(i, i + 920);
        const lower = excerpt.toLowerCase();
        const score =
          (lower.includes(q) ? 50 : 0) +
          pairs.reduce((s, t) => s + (lower.includes(t) ? 5 : 0), 0) +
          terms.reduce((s, t) => s + (lower.includes(t) ? 1 : 0), 0);
        if (score > 0) blocks.push({ page, text: excerpt, score });
      }
      return blocks;
    })
    .sort((a, b) => b.score - a.score)
    .slice(0, limit);
}

export const isSubtitle = (name: string) => /\.(srt|vtt)$/i.test(name);

export function transcript(raw: string) {
  const rolling = /<\d\d:\d\d[:.]/.test(raw);
  const entities: Record<string, string> = { amp:"&", lt:"<", gt:">", quot:'"', apos:"'", nbsp:" ", lrm:"", rlm:"" };
  const paragraphs: string[] = [];
  let previous: string[] = [], block = "";
  for (const cue of raw.replace(/\r\n?/g,"\n").split(/\n[ \t]*\n/)) {
    if (/^\s*(NOTE|STYLE|REGION)\b/.test(cue)) continue;
    const lines = cue.split("\n");
    const timing = lines.findIndex(line => /\d+:\d+[.,]\d+\s*-->/.test(line));
    if (timing < 0) continue;
    const words = lines.slice(timing+1).join(" ")
      .replace(/<(?:\/?(?:c|b|i|u|v|lang|ruby|rt|font)\b[^>]*|\d[\d:.]*)>/gi,"")
      .replace(/&(#x[\da-f]+|#\d+|\w+);/gi,(all,key:string) => {
        if (!key.startsWith("#")) return Object.hasOwn(entities,key) ? entities[key] : all;
        const n = Number(key.slice(1).replace(/^x/i,"0x"));
        return n <= 0x10ffff ? String.fromCodePoint(n) : all;
      }).replace(/^\s*>>\s*/,"").trim().split(/\s+/).filter(Boolean);
    let overlap = rolling || words.length > 1 && lines.length > timing+2 && /^\s*WEBVTT/i.test(raw) ? Math.min(previous.length,words.length,100) : 0;
    const normalize = (s:string) => s.replace(/[.,!?，。！？]+$/u,"").toLowerCase();
    while (overlap && normalize(previous.slice(-overlap).join(" ")) !== normalize(words.slice(0,overlap).join(" "))) overlap--;
    if (overlap && block) {
      const punctuation = words[overlap-1].match(/[.,!?，。！？]+$/u)?.[0];
      if (punctuation) block = block.replace(/[.,!?，。！？]*$/u, punctuation);
    }
    previous = words;
    const part = words.slice(overlap).join(" ");
    if (!part) continue;
    block += (block && !/[\u3400-\u9fff]$/.test(block) ? " " : "") + part;
    if (block.length >= 420 || (block.length >= 160 && /[.?!。？！]$/.test(block))) {
      paragraphs.push(block);
      block = "";
    }
  }
  return [...paragraphs,block].filter(Boolean).join("\n\n") || raw;
}

export function readingFraction(index:number,count:number,top:number,extent:number) {
  const ratio = extent>0 ? Math.max(0,Math.min(1,top/extent)) : 0;
  return count ? Math.min(1,(index+ratio)/count) : 0;
}

export function seekReading(fraction:number,count:number) {
  const position=Math.max(0,Math.min(1,fraction))*count;
  const index=Math.max(0,Math.min(count-1,Math.floor(position)));
  return {index,ratio:position-index};
}

// Keep the last measured position even if React detaches the scroller before cleanup.
export function trackReading(root: Pick<HTMLElement,"scrollTop"|"scrollHeight"|"clientHeight"|"addEventListener"|"removeEventListener">,
  start:number, display:(ratio:number)=>void, persist:(ratio:number)=>void, lifecycle: EventTarget) {
  let ratio=start;
  let waiting=start>0;
  let dirty=false;
  let timer:ReturnType<typeof setTimeout>|undefined;
  const extent=()=>Math.max(0,root.scrollHeight-root.clientHeight);
  function flush(){
    clearTimeout(timer);
    if (dirty) { dirty=false; persist(ratio); }
  }
  function layout(){
    if (waiting && extent()>0) {
      root.scrollTop=ratio*extent();
      waiting=false;
    }
    if (!waiting && extent()>0) ratio=readingFraction(0,1,root.scrollTop,extent());
    display(ratio);
  }
  function scroll(){
    if (waiting || !extent()) return;
    const next=readingFraction(0,1,root.scrollTop,extent());
    if (Math.abs(next-ratio)<1e-7) return;
    ratio=next;
    dirty=true;
    display(ratio);
    clearTimeout(timer);
    timer=setTimeout(flush,250);
  }
  if (!waiting) root.scrollTop=0;
  layout();
  root.addEventListener("scroll",scroll);
  lifecycle.addEventListener("pagehide",flush);
  lifecycle.addEventListener("visibilitychange",flush,true);
  return {layout,scroll,dispose(){
    flush();
    root.removeEventListener("scroll",scroll);
    lifecycle.removeEventListener("pagehide",flush);
    lifecycle.removeEventListener("visibilitychange",flush,true);
  }};
}
