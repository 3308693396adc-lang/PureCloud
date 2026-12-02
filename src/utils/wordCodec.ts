import JSZip from "jszip";
import mammoth from "mammoth";
import {
  AlignmentType,
  BorderStyle,
  convertInchesToTwip,
  Document,
  ExternalHyperlink,
  HeadingLevel,
  ImageRun,
  LevelFormat,
  Packer,
  Paragraph,
  ShadingType,
  Table,
  TableCell,
  TableRow,
  TextRun,
  UnderlineType,
  WidthType,
  type ParagraphChild,
} from "docx";

export type WordContainerFormat =
  | "docx"
  | "html-doc"
  | "rtf-doc"
  | "binary-doc"
  | "text-doc";

export interface ParsedWordDocument {
  format: WordContainerFormat;
  html: string;
  warnings: string[];
  canDirectPreviewDocx: boolean;
}

/** 嗅探字节流实际容器格式（支持标准 .docx 与 HTML/RTF/OLE2 二进制 .doc） */
export async function detectWordContainerFormat(
  bytes: Uint8Array
): Promise<WordContainerFormat> {
  if (bytes.byteLength >= 4) {
    // ZIP Magic: PK\x03\x04
    if (
      bytes[0] === 0x50 &&
      bytes[1] === 0x4b &&
      bytes[2] === 0x03 &&
      bytes[3] === 0x04
    ) {
      try {
        const zip = await JSZip.loadAsync(bytes);
        if (zip.file("word/document.xml")) {
          return "docx";
        }
      } catch {
        // 非有效 OOXML ZIP，继续探测
      }
    }

    // OLE2 Compound Binary (.doc): D0 CF 11 E0 A1 B1 1A E1
    if (
      bytes.byteLength >= 8 &&
      bytes[0] === 0xd0 &&
      bytes[1] === 0xcf &&
      bytes[2] === 0x11 &&
      bytes[3] === 0xe0 &&
      bytes[4] === 0xa1 &&
      bytes[5] === 0xb1 &&
      bytes[6] === 0x1a &&
      bytes[7] === 0xe1
    ) {
      return "binary-doc";
    }
  }

  const headSample = new TextDecoder("utf-8", { fatal: false })
    .decode(bytes.subarray(0, Math.min(bytes.byteLength, 2048)))
    .trimStart();
  const lower = headSample.toLowerCase();

  if (lower.startsWith("{\\rtf")) {
    return "rtf-doc";
  }
  if (
    lower.startsWith("<!doctype html") ||
    lower.startsWith("<html") ||
    lower.includes("<html") ||
    lower.includes("<body") ||
    lower.includes("xmlns:w=") ||
    lower.includes("mime-version:")
  ) {
    return "html-doc";
  }
  return "text-doc";
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

/** 净化外部 HTML（用于 HTML 伪 .doc 兼容打开） */
function sanitizeHtmlDocument(rawHtml: string): string {
  const parser = new DOMParser();
  const doc = parser.parseFromString(rawHtml, "text/html");
  doc
    .querySelectorAll("script, style, link, meta, iframe, object, embed, form")
    .forEach((el) => el.remove());

  doc.body.querySelectorAll("*").forEach((el) => {
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if (name.startsWith("on") || name === "class" || name === "id") {
        el.removeAttribute(attr.name);
      } else if (
        (name === "href" || name === "src") &&
        /^\s*javascript:/i.test(attr.value)
      ) {
        el.removeAttribute(attr.name);
      }
    }
  });

  const inner = doc.body.innerHTML.trim();
  return inner || "<p></p>";
}

/** 解码 RTF 内容（支持 Unicode \uXXXX 与 GBK/ANSI 十六进制转义） */
function parseRtfToHtml(bytes: Uint8Array): string {
  const raw = new TextDecoder("latin1").decode(bytes);
  // 去掉 fonttbl / colortbl / stylesheet / info 等头部元信息组
  let cleaned = raw
    .replace(/\{\\\*?[a-z]+[^}]*\}/gi, (match) => {
      if (/^\{(\\\*|\\fonttbl|\\colortbl|\\stylesheet|\\info|\\pict|\\header|\\footer)/i.test(match)) {
        return "";
      }
      return match;
    })
    .replace(/\r\n/g, "\n");

  // 解码 \uN? Unicode 字符（包含中文）
  cleaned = cleaned.replace(/\\u(-?\d+)\??/g, (_, numStr: string) => {
    let code = parseInt(numStr, 10);
    if (!Number.isFinite(code)) return "";
    if (code < 0) code += 65536;
    return String.fromCharCode(code);
  });

  // 解码连续 \'xx 字节序列（优先按 GB18030 解码中文，回退 UTF-8）
  cleaned = cleaned.replace(/(?:\\'[0-9a-fA-F]{2})+/g, (seq) => {
    const hexPairs = seq.match(/[0-9a-fA-F]{2}/g) || [];
    const buf = new Uint8Array(hexPairs.map((h) => parseInt(h, 16)));
    try {
      return new TextDecoder("gb18030", { fatal: false }).decode(buf);
    } catch {
      return new TextDecoder("utf-8", { fatal: false }).decode(buf);
    }
  });

  cleaned = cleaned
    .replace(/\\par\b\s*/gi, "\n")
    .replace(/\\line\b\s*/gi, "\n")
    .replace(/\\tab\b\s*/gi, "    ")
    .replace(/\\[a-z]+-?\d*\s?/gi, "")
    .replace(/[{}]/g, "");

  const paras = cleaned
    .split(/\n+/)
    .map((line) => line.trim())
    .filter(Boolean);

  if (paras.length === 0) {
    return "<p>（未能从该 RTF 文档提取到可读文本）</p>";
  }
  return paras.map((p) => `<p>${escapeHtml(p)}</p>`).join("");
}

/**
 * 兼容解析旧版 Word 97-2003 二进制 OLE2 (.doc)：
 * 从二进制数据中提取连续 UTF-16LE（中文/现代字符）与可打印 ASCII 段落，
 * 过滤 Word 内部结构噪声，还原可读正文供查阅与一键转 .docx 编辑。
 */
function extractBinaryDocToHtml(bytes: Uint8Array): string {
  const paragraphs: string[] = [];

  // 扫描 UTF-16LE 文本段（Word 97-2003 中文和多数现代字符以 UTF-16LE 存储）
  const isPrintableWordChar = (code: number): boolean => {
    if (code === 0x000d || code === 0x000a || code === 0x0009 || code === 0x0020) {
      return true;
    }
    if (code >= 0x0021 && code <= 0x007e) return true; // ASCII
    if (code >= 0x4e00 && code <= 0x9fff) return true; // CJK 统一汉字
    if (code >= 0x3000 && code <= 0x303f) return true; // 中文标点
    if (code >= 0xff01 && code <= 0xff5e) return true; // 全角字符
    if (code >= 0x2000 && code <= 0x206f) return true; // 通用标点
    if (code >= 0x00a0 && code <= 0x024f) return true; // Latin 扩展
    return false;
  };

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let cur = "";
  let cjkOrAlpha = 0;

  const flushRun = () => {
    const trimmed = cur.trim();
    if (trimmed.length >= 4 && cjkOrAlpha >= 2) {
      const lower = trimmed.toLowerCase();
      // 剔除典型 OLE2 元数据头和字库名噪声
      const isOleNoise =
        lower.includes("root entry") ||
        lower.includes("worddocument") ||
        lower.includes("summaryinformation") ||
        lower.includes("compobj") ||
        lower.includes("1table") ||
        lower.includes("0table") ||
        lower.includes("microsoft word") ||
        lower.includes("normal.dot") ||
        lower.includes("times new roman") ||
        /^[a-z0-9_.\-\\/:]{2,18}$/i.test(trimmed);

      if (!isOleNoise) {
        const lines = trimmed
          .split(/[\r\n\x07\x0b\x0c]+/)
          .map((s) => s.replace(/\s+/g, " ").trim())
          .filter((s) => s.length >= 2);
        for (const line of lines) {
          if (paragraphs[paragraphs.length - 1] !== line) {
            paragraphs.push(line);
          }
        }
      }
    }
    cur = "";
    cjkOrAlpha = 0;
  };

  for (let i = 0; i + 1 < bytes.byteLength; i += 2) {
    const code = view.getUint16(i, true);
    if (isPrintableWordChar(code)) {
      cur += String.fromCharCode(code);
      if (
        (code >= 0x4e00 && code <= 0x9fff) ||
        (code >= 0x41 && code <= 0x5a) ||
        (code >= 0x61 && code <= 0x7a)
      ) {
        cjkOrAlpha += 1;
      }
    } else {
      flushRun();
    }
  }
  flushRun();

  // 若 UTF-16LE 未提取到足够内容（例如纯英文单字节旧 .doc），回退扫描单字节可打印段
  if (paragraphs.length === 0) {
    let ascii = "";
    for (let i = 0; i < bytes.byteLength; i++) {
      const b = bytes[i];
      if ((b >= 32 && b <= 126) || b === 13 || b === 10 || b === 9) {
        ascii += String.fromCharCode(b);
      } else {
        const clean = ascii.trim();
        if (clean.length >= 16 && /[a-zA-Z]{4,}/.test(clean)) {
          paragraphs.push(clean);
        }
        ascii = "";
      }
    }
  }

  if (paragraphs.length === 0) {
    return "<p>该旧版 .doc 文件可能经过加密或仅包含矢量/图片内容，暂未能直接提取正文。建议下载后使用桌面 Office 另存为 .docx 再上传。</p>";
  }
  return paragraphs.slice(0, 1200).map((p) => `<p>${escapeHtml(p)}</p>`).join("");
}

/**
 * 从 OOXML `word/document.xml` 提取顶层段落文本对齐映射，弥补 mammoth 默认不保留 text-align 的不足
 */
async function enrichHtmlWithDocxParagraphAlignments(
  bytes: Uint8Array,
  html: string
): Promise<string> {
  try {
    const zip = await JSZip.loadAsync(bytes);
    const docXmlFile = zip.file("word/document.xml");
    if (!docXmlFile) return html;
    const xmlStr = await docXmlFile.async("string");
    const xmlDoc = new DOMParser().parseFromString(xmlStr, "application/xml");
    const body = xmlDoc.getElementsByTagNameNS("*", "body")[0];
    if (!body) return html;

    // 收集 body 下直接段落的对齐方式（按文本前缀签名对应）
    const alignByText = new Map<string, string>();
    const pNodes = body.getElementsByTagNameNS("*", "p");
    for (let i = 0; i < pNodes.length; i++) {
      const p = pNodes[i];
      const jc = p.getElementsByTagNameNS("*", "jc")[0];
      const val = jc?.getAttribute("w:val") || jc?.getAttribute("val");
      if (!val) continue;
      let align = "";
      if (val === "center") align = "center";
      else if (val === "right" || val === "end") align = "right";
      else if (val === "both" || val === "distribute") align = "justify";
      if (!align) continue;
      const textKey = (p.textContent || "").replace(/\s+/g, "").slice(0, 48);
      if (textKey) {
        alignByText.set(textKey, align);
      }
    }

    if (alignByText.size === 0) return html;

    const htmlDoc = new DOMParser().parseFromString(html, "text/html");
    htmlDoc.body.querySelectorAll("p, h1, h2, h3, h4, h5, h6").forEach((el) => {
      const key = (el.textContent || "").replace(/\s+/g, "").slice(0, 48);
      if (!key) return;
      const align = alignByText.get(key);
      if (align) {
        (el as HTMLElement).style.textAlign = align;
      }
    });
    return htmlDoc.body.innerHTML;
  } catch {
    return html;
  }
}

/**
 * 将 `.docx` / `.doc` 二进制解析为可在编辑器和阅读器中使用的富文本 HTML
 */
export async function parseWordBytesToHtml(
  bytes: Uint8Array
): Promise<ParsedWordDocument> {
  const format = await detectWordContainerFormat(bytes);

  if (format === "docx") {
    const arrayBuffer = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength
    ) as ArrayBuffer;
    const result = await mammoth.convertToHtml(
      { arrayBuffer },
      {
        includeDefaultStyleMap: true,
        styleMap: [
          "p[style-name='Title'] => h1:fresh",
          "p[style-name='Subtitle'] => h2:fresh",
          "p[style-name='标题'] => h1:fresh",
          "p[style-name='副标题'] => h2:fresh",
          "p[style-name='标题 1'] => h1:fresh",
          "p[style-name='标题 2'] => h2:fresh",
          "p[style-name='标题 3'] => h3:fresh",
          "p[style-name='标题 4'] => h4:fresh",
          "p[style-name='Quote'] => blockquote:fresh",
          "p[style-name='Intense Quote'] => blockquote:fresh",
          "u => u",
          "strike => s",
        ],
      }
    );
    const enriched = await enrichHtmlWithDocxParagraphAlignments(
      bytes,
      result.value || "<p></p>"
    );
    const warnings = (result.messages || [])
      .filter((m) => m.type === "warning")
      .map((m) => m.message)
      .slice(0, 6);
    return {
      format: "docx",
      html: enriched || "<p></p>",
      warnings,
      canDirectPreviewDocx: true,
    };
  }

  if (format === "html-doc") {
    let decoded = new TextDecoder("utf-8", { fatal: false }).decode(bytes);
    // 若包含大量替换字符，尝试 GB18030
    if ((decoded.match(/\uFFFD/g)?.length || 0) > 8) {
      try {
        decoded = new TextDecoder("gb18030", { fatal: false }).decode(bytes);
      } catch {
        // 保持 UTF-8
      }
    }
    return {
      format: "html-doc",
      html: sanitizeHtmlDocument(decoded),
      warnings: ["检测到该 .doc 文件实际为 HTML 导出格式，已自动还原版式，可一键另存为标准 .docx 编辑"],
      canDirectPreviewDocx: false,
    };
  }

  if (format === "rtf-doc") {
    return {
      format: "rtf-doc",
      html: parseRtfToHtml(bytes),
      warnings: ["检测到该 .doc 文件为 RTF 富文本格式，已自动解析正文，可一键转为 .docx 编辑"],
      canDirectPreviewDocx: false,
    };
  }

  if (format === "binary-doc") {
    return {
      format: "binary-doc",
      html: extractBinaryDocToHtml(bytes),
      warnings: ["旧版 Word 97-2003 二进制 .doc 兼容阅读模式：点击上方「转为 .docx 编辑」即可完整编辑并保存"],
      canDirectPreviewDocx: false,
    };
  }

  const plainText = new TextDecoder("utf-8", { fatal: false }).decode(bytes);
  const html = plainText
    .split(/\r?\n/)
    .map((line) => `<p>${line ? escapeHtml(line) : "<br>"}</p>`)
    .join("");
  return {
    format: "text-doc",
    html: html || "<p></p>",
    warnings: [],
    canDirectPreviewDocx: false,
  };
}

// ============================================================================
// HTML (TipTap/ProseMirror) -> 标准 OOXML .docx 高保真编码器
// ============================================================================

interface InlineMarks {
  bold?: boolean;
  italics?: boolean;
  underline?: boolean;
  strike?: boolean;
  code?: boolean;
  color?: string;
  highlightBg?: string;
  fontSizeHalfPt?: number;
  linkHref?: string;
}

function normalizeCssColorToHex6(raw: string | null | undefined): string | undefined {
  if (!raw) return undefined;
  const s = raw.trim().toLowerCase();
  if (!s || s === "inherit" || s === "initial" || s === "transparent") {
    return undefined;
  }
  const hexMatch = s.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/i);
  if (hexMatch) {
    const h = hexMatch[1];
    if (h.length === 3) {
      return `${h[0]}${h[0]}${h[1]}${h[1]}${h[2]}${h[2]}`.toUpperCase();
    }
    return h.toUpperCase();
  }
  const rgbMatch = s.match(/rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i);
  if (rgbMatch) {
    const toHex = (n: string) =>
      Math.max(0, Math.min(255, parseInt(n, 10) || 0))
        .toString(16)
        .padStart(2, "0");
    return `${toHex(rgbMatch[1])}${toHex(rgbMatch[2])}${toHex(rgbMatch[3])}`.toUpperCase();
  }
  return undefined;
}

function parseFontSizeToHalfPt(raw: string | null | undefined): number | undefined {
  if (!raw) return undefined;
  const s = raw.trim().toLowerCase();
  const ptMatch = s.match(/^([\d.]+)pt$/);
  if (ptMatch) {
    const pt = parseFloat(ptMatch[1]);
    if (Number.isFinite(pt) && pt >= 6 && pt <= 96) return Math.round(pt * 2);
  }
  const pxMatch = s.match(/^([\d.]+)px$/);
  if (pxMatch) {
    const px = parseFloat(pxMatch[1]);
    if (Number.isFinite(px) && px >= 8 && px <= 128) {
      return Math.round(px * 0.75 * 2);
    }
  }
  return undefined;
}

function resolveAlignment(el: HTMLElement): (typeof AlignmentType)[keyof typeof AlignmentType] | undefined {
  const align = (
    el.style?.textAlign ||
    el.getAttribute("align") ||
    ""
  ).toLowerCase();
  switch (align) {
    case "center":
      return AlignmentType.CENTER;
    case "right":
    case "end":
      return AlignmentType.RIGHT;
    case "justify":
      return AlignmentType.JUSTIFIED;
    case "left":
    case "start":
      return AlignmentType.LEFT;
    default:
      return undefined;
  }
}

interface EncodedDocxImage {
  data: Uint8Array;
  type: "png" | "jpg";
  width: number;
  height: number;
}

/** 将 HTML <img> src（DataURL 或可访问图片）转为 docx ImageRun 所需的二进制与合适 A4 版心宽高 */
async function loadImageForDocx(src: string): Promise<EncodedDocxImage | null> {
  if (!src) return null;
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.crossOrigin = "anonymous";
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error("image load error"));
      el.src = src;
    });
    const natW = Math.max(1, img.naturalWidth || img.width || 320);
    const natH = Math.max(1, img.naturalHeight || img.height || 240);
    // A4 版心宽度约 580px，超宽图片等比缩放
    const maxW = 560;
    const maxH = 680;
    const scale = Math.min(1, maxW / natW, maxH / natH);
    const targetW = Math.max(24, Math.round(natW * scale));
    const targetH = Math.max(24, Math.round(natH * scale));

    const canvas = document.createElement("canvas");
    canvas.width = natW > 1600 ? Math.round(natW * (1600 / natW)) : natW;
    canvas.height = natW > 1600 ? Math.round(natH * (1600 / natW)) : natH;
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);

    const isJpeg = /^data:image\/jpe?g/i.test(src);
    const mime = isJpeg ? "image/jpeg" : "image/png";
    const blob = await new Promise<Blob | null>((resolve) =>
      canvas.toBlob(resolve, mime, 0.9)
    );
    if (!blob) return null;
    const buf = await blob.arrayBuffer();
    return {
      data: new Uint8Array(buf),
      type: isJpeg ? "jpg" : "png",
      width: targetW,
      height: targetH,
    };
  } catch {
    return null;
  }
}

async function collectInlineChildren(
  node: Node,
  marks: InlineMarks
): Promise<ParagraphChild[]> {
  if (node.nodeType === Node.TEXT_NODE) {
    const text = node.textContent || "";
    if (!text) return [];
    const run = new TextRun({
      text,
      bold: marks.bold,
      italics: marks.italics,
      underline: marks.underline ? { type: UnderlineType.SINGLE } : undefined,
      strike: marks.strike,
      color: marks.linkHref ? marks.color || "2563EB" : marks.color,
      size: marks.fontSizeHalfPt,
      font: marks.code
        ? { name: "Consolas", eastAsia: "Microsoft YaHei" }
        : { name: "Calibri", eastAsia: "Microsoft YaHei" },
      shading: marks.highlightBg
        ? {
            type: ShadingType.CLEAR,
            color: "auto",
            fill: marks.highlightBg,
          }
        : marks.code
        ? {
            type: ShadingType.CLEAR,
            color: "auto",
            fill: "F1F5F9",
          }
        : undefined,
    });
    if (marks.linkHref) {
      return [
        new ExternalHyperlink({
          link: marks.linkHref,
          children: [run],
        }),
      ];
    }
    return [run];
  }

  if (node.nodeType !== Node.ELEMENT_NODE) return [];
  const el = node as HTMLElement;
  const tag = el.tagName.toUpperCase();

  if (tag === "BR") {
    return [new TextRun({ break: 1 })];
  }

  if (tag === "IMG") {
    const src = el.getAttribute("src") || "";
    const encoded = await loadImageForDocx(src);
    if (!encoded) return [];
    return [
      new ImageRun({
        type: encoded.type,
        data: encoded.data,
        transformation: {
          width: encoded.width,
          height: encoded.height,
        },
      }),
    ];
  }

  const nextMarks: InlineMarks = { ...marks };
  if (tag === "STRONG" || tag === "B") nextMarks.bold = true;
  if (tag === "EM" || tag === "I") nextMarks.italics = true;
  if (tag === "U") nextMarks.underline = true;
  if (tag === "S" || tag === "DEL" || tag === "STRIKE") nextMarks.strike = true;
  if (tag === "CODE") nextMarks.code = true;
  if (tag === "MARK") {
    nextMarks.highlightBg =
      normalizeCssColorToHex6(el.style?.backgroundColor || el.getAttribute("data-color")) ||
      "FEF08A";
  }
  if (tag === "A") {
    const href = el.getAttribute("href");
    if (href && /^https?:\/\//i.test(href)) {
      nextMarks.linkHref = href;
      nextMarks.underline = true;
    }
  }
  const styleColor = normalizeCssColorToHex6(el.style?.color);
  if (styleColor) nextMarks.color = styleColor;
  const styleBg = normalizeCssColorToHex6(el.style?.backgroundColor);
  if (styleBg && tag !== "MARK") nextMarks.highlightBg = styleBg;
  const styleSize = parseFontSizeToHalfPt(el.style?.fontSize);
  if (styleSize) nextMarks.fontSizeHalfPt = styleSize;

  const out: ParagraphChild[] = [];
  for (const child of Array.from(el.childNodes)) {
    const nested = await collectInlineChildren(child, nextMarks);
    out.push(...nested);
  }
  return out;
}

const HEADING_MAP: Record<
  string,
  (typeof HeadingLevel)[keyof typeof HeadingLevel]
> = {
  H1: HeadingLevel.HEADING_1,
  H2: HeadingLevel.HEADING_2,
  H3: HeadingLevel.HEADING_3,
  H4: HeadingLevel.HEADING_4,
  H5: HeadingLevel.HEADING_5,
  H6: HeadingLevel.HEADING_6,
};

async function convertListToParagraphs(
  listEl: HTMLElement,
  ordered: boolean,
  level: number
): Promise<Paragraph[]> {
  const out: Paragraph[] = [];
  const clampedLevel = Math.min(level, 3);

  for (const child of Array.from(listEl.children)) {
    if (child.tagName.toUpperCase() !== "LI") continue;
    const li = child as HTMLElement;
    const inlineParts: ParagraphChild[] = [];
    const nestedLists: { el: HTMLElement; ordered: boolean }[] = [];
    let align: (typeof AlignmentType)[keyof typeof AlignmentType] | undefined;

    for (const node of Array.from(li.childNodes)) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        const subEl = node as HTMLElement;
        const subTag = subEl.tagName.toUpperCase();
        if (subTag === "UL" || subTag === "OL") {
          nestedLists.push({ el: subEl, ordered: subTag === "OL" });
          continue;
        }
        if (subTag === "P") {
          if (!align) align = resolveAlignment(subEl);
          const pInlines = await collectInlineChildren(subEl, {});
          if (inlineParts.length > 0 && pInlines.length > 0) {
            inlineParts.push(new TextRun({ break: 1 }));
          }
          inlineParts.push(...pInlines);
          continue;
        }
      }
      inlineParts.push(...(await collectInlineChildren(node, {})));
    }

    out.push(
      new Paragraph({
        children: inlineParts.length > 0 ? inlineParts : [new TextRun("")],
        alignment: align,
        bullet: ordered ? undefined : { level: clampedLevel },
        numbering: ordered
          ? { reference: "purecloud-ordered-list", level: clampedLevel }
          : undefined,
        spacing: { after: 80, line: 300 },
      })
    );

    for (const sub of nestedLists) {
      const subParas = await convertListToParagraphs(
        sub.el,
        sub.ordered,
        clampedLevel + 1
      );
      out.push(...subParas);
    }
  }
  return out;
}

async function convertTableToDocx(tableEl: HTMLElement): Promise<Table | null> {
  const trNodes = Array.from(tableEl.querySelectorAll(":scope > tr, :scope > thead > tr, :scope > tbody > tr, :scope > tfoot > tr"));
  if (trNodes.length === 0) return null;

  const rows: TableRow[] = [];
  for (const tr of trNodes) {
    const cellNodes = Array.from(tr.children).filter((c) => {
      const t = c.tagName.toUpperCase();
      return t === "TD" || t === "TH";
    }) as HTMLElement[];
    if (cellNodes.length === 0) continue;

    const isHeaderRow = cellNodes.every((c) => c.tagName.toUpperCase() === "TH");
    const cells: TableCell[] = [];

    for (const cellEl of cellNodes) {
      const isTh = cellEl.tagName.toUpperCase() === "TH";
      const cellBlocks = await convertContainerNodesToBlocks(
        cellEl,
        isTh ? { bold: true } : {}
      );
      const cellParagraphs =
        cellBlocks.length > 0
          ? cellBlocks
          : [new Paragraph({ children: [new TextRun("")] })];

      const colSpan = Math.max(1, parseInt(cellEl.getAttribute("colspan") || "1", 10) || 1);
      const rowSpan = Math.max(1, parseInt(cellEl.getAttribute("rowspan") || "1", 10) || 1);

      cells.push(
        new TableCell({
          children: cellParagraphs,
          columnSpan: colSpan > 1 ? colSpan : undefined,
          rowSpan: rowSpan > 1 ? rowSpan : undefined,
          shading: isTh
            ? {
                type: ShadingType.CLEAR,
                color: "auto",
                fill: "F1F5F9",
              }
            : undefined,
          margins: {
            top: 90,
            bottom: 90,
            left: 130,
            right: 130,
          },
          borders: {
            top: { style: BorderStyle.SINGLE, size: 4, color: "CBD5E1" },
            bottom: { style: BorderStyle.SINGLE, size: 4, color: "CBD5E1" },
            left: { style: BorderStyle.SINGLE, size: 4, color: "CBD5E1" },
            right: { style: BorderStyle.SINGLE, size: 4, color: "CBD5E1" },
          },
        })
      );
    }

    rows.push(
      new TableRow({
        tableHeader: isHeaderRow,
        children: cells,
      })
    );
  }

  if (rows.length === 0) return null;

  return new Table({
    rows,
    width: {
      size: 100,
      type: WidthType.PERCENTAGE,
    },
  });
}

async function convertContainerNodesToBlocks(
  container: HTMLElement,
  defaultMarks: InlineMarks = {}
): Promise<(Paragraph | Table)[]> {
  const blocks: (Paragraph | Table)[] = [];
  let looseInlines: ParagraphChild[] = [];

  const flushLoose = () => {
    if (looseInlines.length > 0) {
      blocks.push(
        new Paragraph({
          children: looseInlines,
          spacing: { after: 120, line: 320 },
        })
      );
      looseInlines = [];
    }
  };

  for (const node of Array.from(container.childNodes)) {
    if (node.nodeType === Node.TEXT_NODE) {
      const txt = node.textContent || "";
      if (txt.trim()) {
        looseInlines.push(...(await collectInlineChildren(node, defaultMarks)));
      }
      continue;
    }

    if (node.nodeType !== Node.ELEMENT_NODE) continue;
    const el = node as HTMLElement;
    const tag = el.tagName.toUpperCase();

    if (HEADING_MAP[tag]) {
      flushLoose();
      const children = await collectInlineChildren(el, {
        ...defaultMarks,
        bold: true,
      });
      blocks.push(
        new Paragraph({
          heading: HEADING_MAP[tag],
          alignment: resolveAlignment(el),
          children: children.length > 0 ? children : [new TextRun("")],
          spacing: {
            before: tag === "H1" ? 240 : 180,
            after: 120,
            line: 300,
          },
        })
      );
      continue;
    }

    if (tag === "P" || tag === "DIV") {
      flushLoose();
      const children = await collectInlineChildren(el, defaultMarks);
      blocks.push(
        new Paragraph({
          alignment: resolveAlignment(el),
          children: children.length > 0 ? children : [new TextRun("")],
          spacing: { after: 120, line: 320 },
        })
      );
      continue;
    }

    if (tag === "IMG") {
      flushLoose();
      const imgRuns = await collectInlineChildren(el, defaultMarks);
      if (imgRuns.length > 0) {
        blocks.push(
          new Paragraph({
            alignment: AlignmentType.CENTER,
            children: imgRuns,
            spacing: { before: 120, after: 120 },
          })
        );
      }
      continue;
    }

    if (tag === "UL" || tag === "OL") {
      flushLoose();
      const listParas = await convertListToParagraphs(el, tag === "OL", 0);
      blocks.push(...listParas);
      continue;
    }

    if (tag === "BLOCKQUOTE") {
      flushLoose();
      const innerParas = el.querySelectorAll("p");
      if (innerParas.length > 0) {
        for (const p of Array.from(innerParas)) {
          const children = await collectInlineChildren(p, {
            ...defaultMarks,
            color: "475569",
          });
          blocks.push(
            new Paragraph({
              children: children.length > 0 ? children : [new TextRun("")],
              indent: { left: convertInchesToTwip(0.32) },
              border: {
                left: { style: BorderStyle.SINGLE, size: 16, color: "64748B", space: 10 },
              },
              shading: {
                type: ShadingType.CLEAR,
                color: "auto",
                fill: "F8FAFC",
              },
              spacing: { before: 80, after: 100, line: 320 },
            })
          );
        }
      } else {
        const children = await collectInlineChildren(el, {
          ...defaultMarks,
          color: "475569",
        });
        blocks.push(
          new Paragraph({
            children: children.length > 0 ? children : [new TextRun("")],
            indent: { left: convertInchesToTwip(0.32) },
            border: {
              left: { style: BorderStyle.SINGLE, size: 16, color: "64748B", space: 10 },
            },
            shading: {
              type: ShadingType.CLEAR,
              color: "auto",
              fill: "F8FAFC",
            },
            spacing: { before: 80, after: 100, line: 320 },
          })
        );
      }
      continue;
    }

    if (tag === "PRE") {
      flushLoose();
      const lines = (el.textContent || "").split(/\r?\n/);
      const runs: TextRun[] = [];
      lines.forEach((line, idx) => {
        if (idx > 0) runs.push(new TextRun({ break: 1 }));
        runs.push(
          new TextRun({
            text: line,
            font: { name: "Consolas", eastAsia: "Microsoft YaHei" },
            size: 19,
            color: "1E293B",
          })
        );
      });
      blocks.push(
        new Paragraph({
          children: runs.length > 0 ? runs : [new TextRun("")],
          shading: {
            type: ShadingType.CLEAR,
            color: "auto",
            fill: "F1F5F9",
          },
          spacing: { before: 100, after: 120, line: 276 },
          indent: { left: 160, right: 160 },
        })
      );
      continue;
    }

    if (tag === "HR") {
      flushLoose();
      blocks.push(
        new Paragraph({
          children: [new TextRun("")],
          border: {
            bottom: { style: BorderStyle.SINGLE, size: 6, color: "CBD5E1" },
          },
          spacing: { before: 140, after: 140 },
        })
      );
      continue;
    }

    if (tag === "TABLE") {
      flushLoose();
      const tbl = await convertTableToDocx(el);
      if (tbl) {
        blocks.push(tbl);
        blocks.push(
          new Paragraph({
            children: [new TextRun("")],
            spacing: { after: 80 },
          })
        );
      }
      continue;
    }

    // 其他内联元素合并到临时行内队列
    looseInlines.push(...(await collectInlineChildren(el, defaultMarks)));
  }

  flushLoose();
  return blocks;
}

/** 将编辑后的 HTML 高保真编码为标准 `.docx` (OOXML) 二进制字节 */
export async function htmlToDocxBytes(
  html: string,
  title = "PureCloud Document"
): Promise<Uint8Array> {
  const dom = new DOMParser().parseFromString(html || "<p></p>", "text/html");
  const children = await convertContainerNodesToBlocks(dom.body);

  const doc = new Document({
    title,
    creator: "PureCloud",
    styles: {
      default: {
        document: {
          run: {
            font: {
              ascii: "Calibri",
              hAnsi: "Calibri",
              eastAsia: "Microsoft YaHei",
              cs: "Calibri",
            },
            size: 22, // 11pt
            color: "18181B",
          },
          paragraph: {
            spacing: { line: 320, after: 120 },
          },
        },
      },
    },
    numbering: {
      config: [
        {
          reference: "purecloud-ordered-list",
          levels: [
            {
              level: 0,
              format: LevelFormat.DECIMAL,
              text: "%1.",
              alignment: AlignmentType.START,
              style: {
                paragraph: {
                  indent: {
                    left: convertInchesToTwip(0.35),
                    hanging: convertInchesToTwip(0.22),
                  },
                },
              },
            },
            {
              level: 1,
              format: LevelFormat.LOWER_LETTER,
              text: "%2.",
              alignment: AlignmentType.START,
              style: {
                paragraph: {
                  indent: {
                    left: convertInchesToTwip(0.7),
                    hanging: convertInchesToTwip(0.22),
                  },
                },
              },
            },
            {
              level: 2,
              format: LevelFormat.LOWER_ROMAN,
              text: "%3.",
              alignment: AlignmentType.START,
              style: {
                paragraph: {
                  indent: {
                    left: convertInchesToTwip(1.05),
                    hanging: convertInchesToTwip(0.22),
                  },
                },
              },
            },
            {
              level: 3,
              format: LevelFormat.DECIMAL,
              text: "%4)",
              alignment: AlignmentType.START,
              style: {
                paragraph: {
                  indent: {
                    left: convertInchesToTwip(1.4),
                    hanging: convertInchesToTwip(0.22),
                  },
                },
              },
            },
          ],
        },
      ],
    },
    sections: [
      {
        properties: {
          page: {
            size: {
              width: convertInchesToTwip(8.27), // A4 210mm
              height: convertInchesToTwip(11.69), // A4 297mm
            },
            margin: {
              top: convertInchesToTwip(0.95),
              right: convertInchesToTwip(0.95),
              bottom: convertInchesToTwip(0.95),
              left: convertInchesToTwip(0.95),
            },
          },
        },
        children:
          children.length > 0
            ? children
            : [new Paragraph({ children: [new TextRun("")] })],
      },
    ],
  });

  const blob = await Packer.toBlob(doc);
  const ab = await blob.arrayBuffer();
  return new Uint8Array(ab);
}
