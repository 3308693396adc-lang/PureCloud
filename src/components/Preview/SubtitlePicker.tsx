import { useId, useRef } from "react";
import { Captions, Check } from "lucide-react";
import type { SubtitleMode } from "./subtitleTracks";

const choices = [["off", "关闭字幕"], ["en", "英文"], ["zh", "中文"], ["both", "中英双语"]] as const;

export function SubtitlePicker({ mode, onChange }: { mode: SubtitleMode; onChange: (mode: SubtitleMode) => void }) {
  const id = useId();
  const menu = useRef<HTMLDivElement>(null);
  const label = choices.find(([key]) => key === mode)?.[1];
  return (
    <>
      <button type="button" aria-label={`字幕语言，当前${label}`} popoverTarget={id}
        title="优先使用原字幕，缺少所选语言时联网翻译"
        className={`cg-tap inline-flex h-8 shrink-0 items-center gap-1 rounded-full px-2 text-xs font-medium hover:bg-white/15 ${mode === "off" ? "opacity-85" : "bg-white/15"}`}
        onClick={event => {
          const rect = event.currentTarget.getBoundingClientRect();
          if (menu.current) {
            menu.current.style.left = Math.max(6, Math.min(rect.right - 128, window.innerWidth - 134)) + "px";
            menu.current.style.bottom = Math.max(6, window.innerHeight - rect.top + 6) + "px";
          }
        }}>
        <Captions className="h-3.5 w-3.5" />
        {mode === "off" ? "字幕" : mode === "both" ? "中英" : label}
      </button>
      <div id={id} ref={menu} popover="auto" aria-label="字幕语言" role="group"
        className="fixed inset-auto m-0 max-h-[60vh] w-32 overflow-auto rounded-xl border border-white/15 bg-zinc-900 p-1 text-white shadow-xl"
        onClick={event => event.stopPropagation()}>
        {choices.map(([key, name]) => (
          <button type="button" key={key} aria-pressed={mode === key}
            className="cg-tap flex h-9 w-full items-center justify-between rounded-lg px-3 text-xs hover:bg-white/15 aria-pressed:bg-white/10"
            onClick={() => { onChange(key); menu.current?.hidePopover(); }}>
            {name}{mode === key && <Check className="h-4 w-4" />}
          </button>
        ))}
      </div>
    </>
  );
}
