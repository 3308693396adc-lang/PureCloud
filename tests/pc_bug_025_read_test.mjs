import {test} from "node:test";
import assert from "node:assert/strict";
import {readingFraction, seekReading, transcript, trackReading} from "../src/library/read/text.ts";

test("PC-BUG-025 single chapter tracks scroll and seeks both ends",()=>{
  assert.equal(readingFraction(0,1,350,1000),.35);
  assert.deepEqual(seekReading(.35,1),{index:0,ratio:.35});
  assert.deepEqual(seekReading(1,1),{index:0,ratio:1});
  assert.equal(readingFraction(0,1,0,0),0);
});
test("PC-BUG-025 progress crosses chapters and clamps overscroll",()=>{
  assert.deepEqual(seekReading(.625,4),{index:2,ratio:.5});
  assert.equal(readingFraction(2,4,500,1000),.625);
  assert.equal(readingFraction(3,4,1500,1000),1);
  assert.deepEqual(seekReading(-1,2),{index:0,ratio:0});
});
test("PC-BUG-025 rolling captions retain corrected punctuation without echoes",()=>{
  const vtt="WEBVTT\n\n00:01.000 --> 00:02.000\nMy <00:01.500><c>colleagues wrote</c>\n\n00:02.000 --> 00:03.000\ncolleagues wrote.\nAnd today";
  assert.equal(transcript(vtt),"My colleagues wrote. And today");
});

test("PC-BUG-025 leave at 60%, reopen before layout, resume at 60% and save on background",()=>{
  const root=Object.assign(new EventTarget(),{scrollHeight:2100,clientHeight:100,scrollTop:0});
  const lifecycle=new EventTarget();
  let saved=0,shown=0;
  const watch=()=>trackReading(root,saved,x=>shown=x,x=>saved=x,lifecycle);
  const first=watch();
  root.scrollTop=1200;
  root.dispatchEvent(new Event("scroll"));
  first.dispose();
  assert.equal(saved,.6);
  root.scrollTop=0;
  root.scrollHeight=100;
  const next=watch();
  assert.equal(saved,.6);
  root.scrollHeight=1100;
  next.layout();
  assert.equal(root.scrollTop,600);
  assert.equal(shown,.6);
  root.scrollTop=430;
  root.dispatchEvent(new Event("scroll"));
  lifecycle.dispatchEvent(new Event("pagehide"));
  assert.equal(saved,.43);
  next.dispose();
});
test("PC-BUG-025 restoring a saved chapter does not stamp a newer zero into sync",()=>{
  const root=Object.assign(new EventTarget(),{scrollHeight:1000,clientHeight:100,scrollTop:0});
  const writes=[];
  const track=trackReading(root,.25,()=>{},x=>writes.push(x),new EventTarget());
  root.dispatchEvent(new Event("scroll"));
  track.dispose();
  assert.deepEqual(writes,[]);
});
