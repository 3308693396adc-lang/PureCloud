import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { FsEntry } from "../../types/cloud";
import { snapshot, useLibrary, writeNote } from "../store";
import type { Highlight } from "../model";

export function SubtitleArticle({entry,page,pages,size,line}:{
  entry:FsEntry;page:number;pages:{text?:string}[];size:number;line:string;
}) {
  const article = useRef<HTMLElement>(null);
  const [quote,select] = useState("");
  const [draft,edit] = useState("");
  const [message,report] = useState("");
  const [busy,setBusy] = useState(false);
  const notes = useLibrary().get(entry.full_path)?.notes ?? {};
  useEffect(()=>{
    function selection() {
      const s=window.getSelection();
      if (!s || s.isCollapsed || !article.current?.contains(s.anchorNode) || !article.current.contains(s.focusNode)) return;
      const selected=s.toString().trim();
      if (selected && !busy) { select(selected); edit(""); report(""); }
    }
    document.addEventListener("selectionchange",selection);
    return ()=>document.removeEventListener("selectionchange",selection);
  },[busy]);
  async function save() {
    if (quote.length>16000 || draft.length>16000) { report("选文或批注超过 16000 字"); return; }
    const note:Highlight={page,at:Date.now(),quote,text:draft.trim(),rects:[],color:"gold"};
    const all = [...Object.values(snapshot().get(entry.full_path)?.notes??{}),note];
    const text = [entry.name,...pages.map(p=>p.text),"批注",...all.flatMap(n=>n.deleted?[]:["第 "+n.page+" 节 · "+n.quote+"\n"+n.text])].join("\n\n");
    setBusy(true);
    try {
      await invoke("save_subtitle_notes",{path:entry.full_path,text});
      writeNote(entry,crypto.randomUUID(),note);
      window.getSelection()?.removeAllRanges();
      select(""); edit(""); report("已保存到本机「批注」文件夹");
    } catch(e) {report(String(e));}
    finally {setBusy(false);}
  }
  return <>
    <p className="pt-1 text-center text-xs opacity-70">长按选中文字，即可添加批注</p>
    <article ref={article} style={{fontSize:size,lineHeight:line}}>{pages[page-1]?.text?.split(/\n{2,}/).map((paragraph,i)=><p key={i}>{paragraph}</p>)}</article>
    <div className="mx-auto max-w-xl space-y-3 px-5 pb-6 text-sm" onClick={e=>e.stopPropagation()}>
      {Object.entries(notes).map(([id,n])=>n.deleted || n.page!==page ? null :
        <blockquote className="border-l-2 border-amber-400 pl-3" key={id}><b>{n.quote}</b><p>{n.text}</p></blockquote>)}
      {!quote && message}
    </div>
    {quote && <div onClick={e=>e.stopPropagation()} onTouchStart={e=>e.stopPropagation()}
      className="cg-card cg-text fixed inset-x-3 bottom-[12%] z-10 mx-auto max-h-[48vh] max-w-xl space-y-2 overflow-auto rounded-3xl p-4 text-sm">
      <p className="line-clamp-2">{quote}</p>
      <textarea className="cg-input w-full rounded-xl p-2" placeholder="写下你的批注" value={draft} disabled={busy} onChange={e=>edit(e.target.value)}/>
      <p role="status">{busy?"处理中…":message}</p>
      <div className="flex justify-end gap-4">
        <button disabled={busy} onClick={()=>{window.getSelection()?.removeAllRanges();select("");report("");}}>取消</button>
        <button className="cg-btn-primary rounded-full px-4 py-2" disabled={busy} onClick={save}>保存批注</button>
      </div>
    </div>}
  </>;
}
