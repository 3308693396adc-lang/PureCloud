import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const dialog = readFileSync(new URL("../src/components/Ingest/LinkIngestModal.tsx", import.meta.url), "utf8");
const queue = readFileSync(new URL("../src/components/Transfer/TransferBasket.tsx", import.meta.url), "utf8");

test("the MP4 save format offers an opt-out and submits it with the task", () => {
  assert.match(dialog, /const \[saveSubtitles, setSaveSubtitles\] = useState\(true\)/);
  assert.match(dialog, /const canSaveSubtitles = !isGallery && videoSpec === "hd_video_mp4" && videoInfo\?\.is_direct_media === false/);
  assert.match(dialog, /canSaveSubtitles && \(\s*<label[\s\S]*?<input\s+type="checkbox"\s+checked=\{saveSubtitles\}/);
  assert.match(dialog, /save_subtitles: canSaveSubtitles && saveSubtitles/);
});

test("confirmation and subtitle stages hide the video's byte percentage", () => {
  assert.match(queue, /case "downloading_subtitles":\s+return "正在获取字幕"/);
  assert.match(queue, /showPhaseOnly = Boolean\(ingestStageLabel\) && \(\s*t.state === "verifying"[\s\S]*?savingCaptions/);
  assert.match(queue, /!showPhaseOnly && \(\s*<div className="h-1\.5 w-full overflow-hidden/);
  assert.match(queue, /showPhaseOnly \? \(\s*<span role="status">\s*\{savingCaptions && "视频已入盘 · "\}\{ingestStageLabel\}/);
  assert.match(queue, /t\.video_subtitle_notice \? `视频已入盘 · \$\{t\.video_subtitle_notice\}`/);
});
