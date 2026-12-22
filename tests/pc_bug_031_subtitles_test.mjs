import test from "node:test";
import assert from "node:assert/strict";
import { prepareSubtitles, atTime, translationTarget, displayLines } from "../src/components/Preview/subtitleTracks.ts";

const cue = (start, end, text) => ({ start, end, text });
test("PC-031 separate originals follow independent timelines without translation", () => {
  const tracks = prepareSubtitles([[cue(0, 3, "Hello")], [cue(1, 4, "你好")]]);
  assert.equal(atTime(tracks.zh, .5), undefined);
  assert.equal(atTime(tracks.en, 3), undefined);
  assert.equal(translationTarget(tracks, "both"), null);
  assert.deepEqual(displayLines(tracks, 2, "both"), ["Hello", "你好"]);
  assert.deepEqual(displayLines(tracks, 2, "zh"), ["你好", ""]);
  assert.deepEqual(displayLines(tracks, 2, "en"), ["Hello", ""]);
});
test("PC-031 bilingual lines, same-time cues and Chinese with a product name", () => {
  const tracks = prepareSubtitles([[cue(0, 2, "打开 PureCloud\nOpen PureCloud"), cue(2, 4, "OK"), cue(2, 4, "好的")]]);
  assert.deepEqual(displayLines(tracks, 0, "both"), ["Open PureCloud", "打开 PureCloud"]);
  assert.deepEqual(displayLines(tracks, 2, "both"), ["OK", "好的"]);
  assert.equal(translationTarget(tracks, "en"), null);
});
test("PC-031 translate whole phrases without crossing a stop, silence or speaker", () => {
  const tracks = prepareSubtitles([[cue(0, 1, "We need to take"), cue(1, 3, "this into account."), cue(3, 5, "Right"), cue(7, 9, "Wait"), cue(9, 11, "- What?")]]);
  assert.equal(translationTarget(tracks, "en"), null);
  assert.equal(translationTarget(tracks, "zh"), "zh");
  assert.deepEqual(tracks.phrases.map(c => c.text), ["We need to take this into account.", "Right", "Wait", "- What?"]);
  const translated = new Map([[tracks.phrases[0].text, "我们需要考虑到这一点。"]]);
  assert.deepEqual(displayLines(tracks, 1.5, "both", translated), ["this into account.", "我们需要考虑到这一点。"]);
  assert.deepEqual(displayLines(tracks, 1.5, "zh", translated), ["我们需要考虑到这一点。", ""]);
  assert.deepEqual(displayLines(tracks, 6, "both", translated), ["", ""]);
});
test("PC-031 Chinese only can request English and keep the original during failure", () => {
  const tracks = prepareSubtitles([[cue(0, 2, "你好。")]]);
  assert.equal(translationTarget(tracks, "zh"), null);
  assert.equal(translationTarget(tracks, "both"), "en");
  assert.deepEqual(displayLines(tracks, 1, "both"), ["你好。", ""]);
  assert.deepEqual(displayLines(tracks, 1, "en", new Map([["你好。", "Hello."]])), ["Hello.", ""]);
});
