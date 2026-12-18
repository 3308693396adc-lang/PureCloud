import type { FsEntry } from "../../types/cloud";
import { fetchCloudFileBytes } from "../../utils/cloudBinary";
import { chapters, decodeText } from "./text";

const maxText = 20 * 1024 * 1024;
function plain(html: string) {
  // Template content stays inert. Only text leaves the fragment.
  const template = document.createElement("template");
  template.innerHTML = html.replace(
    /<\/(?:p|div|h[1-6]|li)>|<br\s*\/?>/gi,
    "\n",
  );
  template.content
    .querySelectorAll("style,script,noscript,svg,iframe,object")
    .forEach((el) => el.remove());
  return (template.content.textContent ?? "")
    .replace(/\n\s*\n+/g, "\n\n")
    .trim();
}

async function epub(bytes: Uint8Array) {
  const { default: JSZip } = await import("jszip");
  const zip = await JSZip.loadAsync(bytes);
  let remaining = maxText;
  async function get(name: string) {
    const file = zip.file(name);
    if (!file) throw new Error("章节缺失");
    const parts: Uint8Array[] = [];
    const data = await new Promise<Uint8Array>((resolve, reject) => {
      let length = 0;
      const stream = (
        file as typeof file & {
          internalStream(
            type: "uint8array",
          ): import("jszip").JSZipStreamHelper<Uint8Array>;
        }
      ).internalStream("uint8array");
      stream
        .on("data", (chunk) => {
          remaining -= chunk.byteLength;
          if (remaining < 0) {
            stream.pause();
            reject(new Error("正文过大"));
            return;
          }
          length += chunk.byteLength;
          parts.push(chunk);
        })
        .on("error", reject)
        .on("end", () => {
          const result = new Uint8Array(length);
          let at = 0;
          for (const chunk of parts) {
            result.set(chunk, at);
            at += chunk.length;
          }
          resolve(result);
        })
        .resume();
    });
    return decodeText(data);
  }
  const parse = async (name: string) =>
    new DOMParser().parseFromString(await get(name), "application/xml");
  const index = (await parse("META-INF/container.xml"))
    .querySelector("rootfile")
    ?.getAttribute("full-path");
  if (!index) throw new Error("目录无效");
  const opf = await parse(index);
  const items = new Map(
    [...opf.querySelectorAll("manifest item")].map((el) => [
      el.id,
      el.getAttribute("href"),
    ]),
  );
  const result = [];
  for (const node of opf.querySelectorAll("spine itemref")) {
    const href = items.get(node.getAttribute("idref") ?? "");
    if (!href) continue;
    const url = new URL(href, new URL(index, "https://epub.invalid/"));
    if (url.origin !== "https://epub.invalid") continue;
    const text = plain(await get(decodeURIComponent(url.pathname.slice(1))));
    if (text) result.push({ title: text.split("\n")[0].slice(0, 54), text });
  }
  return result;
}

import { transcript, isSubtitle } from "./text";

export async function readBook(entry: FsEntry) {
  const bytes = await fetchCloudFileBytes(
    entry.offlinePath ?? entry.full_path,
    64,
  );
  if (/\.epub$/i.test(entry.name)) return epub(bytes);
  if (/\.(mobi|azw3?|prc)$/i.test(entry.name)) {
    const { initMobiFile, initKf8File } = await import(
      "@lingo-reader/mobi-parser"
    );
    const book = await (
      /\.azw3$/i.test(entry.name) ? initKf8File : initMobiFile
    )(bytes);
    try {
      let size = 0;
      return book.getSpine().flatMap((c) => {
        const text = plain(book.loadChapter(c.id)?.html ?? "");
        size += text.length;
        if (size > maxText) throw new Error("正文过大");
        return text ? [{ title: text.split("\n")[0].slice(0, 54), text }] : [];
      });
    } finally {
      book.destroy();
    }
  }
  const text = decodeText(bytes);
  if (isSubtitle(entry.name)) return chapters(transcript(text));
  return chapters(/\.html?$/i.test(entry.name) ? plain(text) : text);
}
