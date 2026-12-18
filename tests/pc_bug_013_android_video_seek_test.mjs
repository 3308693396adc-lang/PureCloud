import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const kotlinDir = "../src-tauri/gen/android/app/src/main/java/com/cloudglass/app/";
const player = read(`${kotlinDir}NativeVideoPlayerOverlay.kt`);
const seekBar = read(`${kotlinDir}CinemaPlayerWidgets.kt`);
const webPlayer = read("../src/components/Preview/VideoPlayerView.tsx");
const basket = read("../src/components/Transfer/TransferBasket.tsx");

test("Captions follow the bottom bar and reach the screen edge in immersive playback", () => {
  assert.match(player, /dp\(8f\) \+ if \(controlsVisible\) barHeight else 0/);
  assert.match(player, /controlsVisible = visible\s+updateCaptionBottomMargin\(\)/);
  assert.match(player, /bottom\.addOnLayoutChangeListener .*updateCaptionBottomMargin/);
  assert.match(webPlayer, /controlsVisible \? "bottom-28" : "bottom-2"/);
});

test("Unknown MP4 duration cannot move a fake slider, and legacy playback has a real source fallback", () => {
  assert.match(player, /seekBar\?\.isEnabled = canSeek/);
  assert.match(seekBar, /if \(!isEnabled && !isDragging\) return false/);
  assert.match(player, /override fun onSeekStop[^]*?val durMs = seekableDurationMs\(\)[^]*?seekTo\(targetMs\)/);
  assert.match(player, /maybeSwitchToSeekableSource\(p, posMs\)/);
  assert.match(player, /isOriginal = current\.isRawSource \|\| current\.id == "openlist_raw"/);
  assert.match(player, /loadSourceAt\(fallback, positionMs, player\.playWhenReady\)/);
  assert.match(webPlayer, /durationSec: initialKnownDur/);
  assert.match(webPlayer, /durationSec: fullRes\.duration_sec/);
});

test("Video ingest reports download, upload, cloud acknowledgement and subtitle saving", () => {
  assert.match(basket, /case "downloading":\s+return "正在下载视频"/);
  assert.match(basket, /case "uploading":\s+return task\.state === "verifying" \? "等待网盘确认" : "正在上传网盘"/);
  assert.match(basket, /case "saving_subtitles":\s+return "正在保存字幕"/);
});
