import { test } from "node:test";
import assert from "node:assert/strict";
import { kindOf, makeItem, parseItem, exportable } from "../src/library/model.ts";
import { transcript } from "../src/library/read/text.ts";

test("PC-BUG-024 rolling WebVTT retains speech once without markup", () => {
  const raw = "WEBVTT\nKind: captions\n\n00:00:01.000 --> 00:00:02.000 align:start position:0%\n&gt;&gt; Hello<00:00:01.200><c> there</c>\n\n00:00:02.000 --> 00:00:03.000\nHello there\nA &amp; B.\n";
  assert.equal(kindOf("a.VTT"), "novel");
  assert.equal(transcript(raw), "Hello there A & B.");
  assert.ok(raw.includes("<c>"));
});
test("PC-BUG-024 SRT keeps numeric speech and repeated dialogue", () => {
  assert.equal(kindOf("a.srt"), "novel");
  assert.equal(transcript("1\r\n00:00:01,000 --> 00:00:02,000\r\n42\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n42"), "42 42");
});
test("PC-BUG-024 local subtitle notes survive restore and stay private", () => {
  const item = makeItem({full_path:"/local/Read/1/test.vtt",name:"test.vtt",drive_kind:"local",category:"document",modified:"1",size:10});
  item.notes.a = {at:1,page:1,quote:"Hello",text:"你好",color:"gold",rects:[]};
  assert.deepEqual(parseItem(item).notes.a,item.notes.a);
  assert.equal(exportable(item),false);
});

test("PC-BUG-024 distinct WebVTT cues may repeat the same sentence", () => {
  assert.equal(transcript("WEBVTT\n\n00:01.000 --> 00:02.000\nGo now!\n\n00:05.000 --> 00:06.000\nGo now!"),"Go now! Go now!");
});
