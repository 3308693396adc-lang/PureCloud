import JSZip from "jszip";
import { isOle2Header, parseOlePptDoc } from "./oleDocParser";

/**
 * PureCloud 演示文稿 (.pptx / .ppt) 在线高保真解析器
 * - `.pptx` (OOXML)：精准解析幻灯片画布 EMU 坐标、主题色表、背景、文本框与富文本段落、
 *   形状填充/边框/旋转、组合形状递归坐标映射、内嵌图片 (ppt/media/*)、表格 (含合并单元格) 与演讲者备注；
 * - `.ppt` (OLE2 97-2003)：复用标准 CFB 解析器提取各页正文与内嵌图片并自动排布为幻灯片。
 */

export interface PptTextRun {
  text: string;
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  strike?: boolean;
  fontSizePt?: number;
  color?: string;
  fontFamily?: string;
}

export interface PptParagraph {
  align?: "left" | "center" | "right" | "justify";
  bullet?: string;
  level?: number;
  runs: PptTextRun[];
}

export interface PptTableCell {
  paragraphs: PptParagraph[];
  colSpan: number;
  rowSpan: number;
  bgColor?: string;
  hidden?: boolean;
}

export interface PptTableData {
  colWidthsPct: number[];
  rows: PptTableCell[][];
}

export interface PptSlideElement {
  id: string;
  kind: "shape" | "image" | "table";
  /** 相对于幻灯片画布的百分比坐标 (0..100) */
  xPct: number;
  yPct: number;
  wPct: number;
  hPct: number;
  rotationDeg?: number;
  fillColor?: string;
  borderColor?: string;
  borderWidthPx?: number;
  borderRadiusPx?: number;
  paragraphs?: PptParagraph[];
  verticalAlign?: "top" | "middle" | "bottom";
  imageUrl?: string;
  table?: PptTableData;
}

export interface PptSlide {
  index: number;
  title: string;
  backgroundColor: string;
  backgroundImageUrl?: string;
  elements: PptSlideElement[];
  notes: string;
  /** 用于旧版 .ppt 语义卡片渲染或降级阅读视图 */
  fallbackParagraphs?: string[];
}

export interface ParsedPresentation {
  format: "pptx" | "legacy-ppt";
  /** 幻灯片原始逻辑宽高（pt，用于等比换算字号与宽高比，默认 16:9 960x540pt） */
  slideWidthPt: number;
  slideHeightPt: number;
  slides: PptSlide[];
  warnings: string[];
  revokeObjectUrls: () => void;
}

interface EmuBox {
  x: number;
  y: number;
  cx: number;
  cy: number;
}

const DEFAULT_SLIDE_W_EMU = 12_192_000; // 13.333 in (16:9 Widescreen)
const DEFAULT_SLIDE_H_EMU = 6_858_000; // 7.5 in
const EMU_PER_PT = 12_700;

const DEFAULT_THEME_COLORS: Record<string, string> = {
  dk1: "#111827",
  tx1: "#111827",
  lt1: "#FFFFFF",
  bg1: "#FFFFFF",
  dk2: "#1F2937",
  tx2: "#374151",
  lt2: "#F3F4F6",
  bg2: "#F3F4F6",
  accent1: "#2563EB",
  accent2: "#EA580C",
  accent3: "#64748B",
  accent4: "#D97706",
  accent5: "#0284C7",
  accent6: "#16A34A",
  hlink: "#2563EB",
  folHlink: "#7C3AED",
};

function resolveZipRelativePath(baseFilePath: string, relTarget: string): string {
  const cleanTarget = relTarget.replace(/\\/g, "/");
  if (cleanTarget.startsWith("/")) {
    return cleanTarget.replace(/^\/+/, "");
  }
  const baseDir = baseFilePath.includes("/")
    ? baseFilePath.slice(0, baseFilePath.lastIndexOf("/") + 1)
    : "";
  const combined = `${baseDir}${cleanTarget}`;
  const parts = combined.split("/");
  const resolved: string[] = [];
  for (const seg of parts) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      resolved.pop();
    } else {
      resolved.push(seg);
    }
  }
  return resolved.join("/");
}

function getDirectChildrenByLocalName(parent: Element, localName: string): Element[] {
  const out: Element[] = [];
  for (let i = 0; i < parent.childNodes.length; i++) {
    const node = parent.childNodes[i];
    if (node.nodeType === 1 && (node as Element).localName === localName) {
      out.push(node as Element);
    }
  }
  return out;
}

function getFirstDirectChild(parent: Element, localName: string): Element | null {
  for (let i = 0; i < parent.childNodes.length; i++) {
    const node = parent.childNodes[i];
    if (node.nodeType === 1 && (node as Element).localName === localName) {
      return node as Element;
    }
  }
  return null;
}

function getFirstDescendant(parent: Element, localName: string): Element | null {
  const list = parent.getElementsByTagNameNS("*", localName);
  return list.length > 0 ? list[0] : null;
}

function getAttr(el: Element | null | undefined, name: string): string | null {
  if (!el) return null;
  const direct = el.getAttribute(name);
  if (direct !== null) return direct;
  const colonIdx = name.indexOf(":");
  if (colonIdx > 0) {
    const local = name.slice(colonIdx + 1);
    for (let i = 0; i < el.attributes.length; i++) {
      const attr = el.attributes[i];
      if (attr.localName === local || attr.name === name) {
        return attr.value;
      }
    }
  }
  return null;
}

function parseXml(xmlText: string): Document | null {
  try {
    const parser = new DOMParser();
    const doc = parser.parseFromString(xmlText, "application/xml");
    if (doc.getElementsByTagName("parsererror").length > 0) {
      return null;
    }
    return doc;
  } catch {
    return null;
  }
}

function applyColorModifiers(hex: string, colorEl: Element): string {
  const clean = hex.replace(/^#/, "");
  if (clean.length !== 6) return hex;
  let r = parseInt(clean.slice(0, 2), 16);
  let g = parseInt(clean.slice(2, 4), 16);
  let b = parseInt(clean.slice(4, 6), 16);

  const tintEl = getFirstDirectChild(colorEl, "tint");
  if (tintEl) {
    const val = parseInt(tintEl.getAttribute("val") || "100000", 10) / 100000;
    if (Number.isFinite(val)) {
      r = Math.round(r * val + 255 * (1 - val));
      g = Math.round(g * val + 255 * (1 - val));
      b = Math.round(b * val + 255 * (1 - val));
    }
  }

  const shadeEl = getFirstDirectChild(colorEl, "shade");
  if (shadeEl) {
    const val = parseInt(shadeEl.getAttribute("val") || "100000", 10) / 100000;
    if (Number.isFinite(val)) {
      r = Math.round(r * val);
      g = Math.round(g * val);
      b = Math.round(b * val);
    }
  }

  const lumModEl = getFirstDirectChild(colorEl, "lumMod");
  const lumOffEl = getFirstDirectChild(colorEl, "lumOff");
  if (lumModEl || lumOffEl) {
    const mod = lumModEl
      ? parseInt(lumModEl.getAttribute("val") || "100000", 10) / 100000
      : 1;
    const off = lumOffEl
      ? parseInt(lumOffEl.getAttribute("val") || "0", 10) / 100000
      : 0;
    r = Math.round(r * mod + 255 * off);
    g = Math.round(g * mod + 255 * off);
    b = Math.round(b * mod + 255 * off);
  }

  const alphaEl = getFirstDirectChild(colorEl, "alpha");
  const clamp = (n: number) => Math.max(0, Math.min(255, n));
  r = clamp(r);
  g = clamp(g);
  b = clamp(b);
  if (alphaEl) {
    const a = parseInt(alphaEl.getAttribute("val") || "100000", 10) / 100000;
    if (Number.isFinite(a) && a < 0.99) {
      return `rgba(${r}, ${g}, ${b}, ${Math.max(0, Math.min(1, a)).toFixed(2)})`;
    }
  }
  return `#${r.toString(16).padStart(2, "0")}${g.toString(16).padStart(2, "0")}${b.toString(16).padStart(2, "0")}`;
}

function extractColorFromContainer(
  container: Element | null,
  themeColors: Record<string, string>
): string | undefined {
  if (!container) return undefined;
  const srgb = getFirstDirectChild(container, "srgbClr");
  if (srgb) {
    const val = srgb.getAttribute("val");
    if (val && /^[0-9a-fA-F]{6}$/.test(val)) {
      return applyColorModifiers(`#${val}`, srgb);
    }
  }
  const scheme = getFirstDirectChild(container, "schemeClr");
  if (scheme) {
    const key = scheme.getAttribute("val") || "";
    const base = themeColors[key] || DEFAULT_THEME_COLORS[key];
    if (base) {
      return applyColorModifiers(base, scheme);
    }
  }
  const sys = getFirstDirectChild(container, "sysClr");
  if (sys) {
    const last = sys.getAttribute("lastClr");
    if (last && /^[0-9a-fA-F]{6}$/.test(last)) {
      return `#${last}`;
    }
  }
  return undefined;
}

function extractFillColor(
  spPr: Element | null,
  themeColors: Record<string, string>
): string | undefined {
  if (!spPr) return undefined;
  if (getFirstDirectChild(spPr, "noFill")) return undefined;
  const solidFill = getFirstDirectChild(spPr, "solidFill");
  if (solidFill) {
    return extractColorFromContainer(solidFill, themeColors);
  }
  const gradFill = getFirstDirectChild(spPr, "gradFill");
  if (gradFill) {
    const gs = getFirstDescendant(gradFill, "gs");
    if (gs) {
      return extractColorFromContainer(gs, themeColors);
    }
  }
  return undefined;
}

async function loadRelationships(
  zip: JSZip,
  partPath: string
): Promise<Map<string, { target: string; type: string }>> {
  const map = new Map<string, { target: string; type: string }>();
  const slashIdx = partPath.lastIndexOf("/");
  const dir = slashIdx >= 0 ? partPath.slice(0, slashIdx + 1) : "";
  const fileName = slashIdx >= 0 ? partPath.slice(slashIdx + 1) : partPath;
  const relsPath = `${dir}_rels/${fileName}.rels`;
  const file = zip.file(relsPath);
  if (!file) return map;
  const xmlText = await file.async("string");
  const doc = parseXml(xmlText);
  if (!doc) return map;
  const relNodes = doc.getElementsByTagNameNS("*", "Relationship");
  for (let i = 0; i < relNodes.length; i++) {
    const node = relNodes[i];
    const id = node.getAttribute("Id") || "";
    const target = node.getAttribute("Target") || "";
    const type = node.getAttribute("Type") || "";
    if (id && target) {
      map.set(id, {
        target: resolveZipRelativePath(partPath, target),
        type,
      });
    }
  }
  return map;
}

async function loadThemeColors(zip: JSZip): Promise<Record<string, string>> {
  const colors: Record<string, string> = { ...DEFAULT_THEME_COLORS };
  const themeEntry = zip.file(/^ppt\/theme\/theme\d*\.xml$/i)[0];
  if (!themeEntry) return colors;
  const xmlText = await themeEntry.async("string");
  const doc = parseXml(xmlText);
  if (!doc) return colors;
  const clrScheme = doc.getElementsByTagNameNS("*", "clrScheme")[0];
  if (!clrScheme) return colors;
  for (let i = 0; i < clrScheme.childNodes.length; i++) {
    const node = clrScheme.childNodes[i];
    if (node.nodeType !== 1) continue;
    const el = node as Element;
    const name = el.localName;
    const c = extractColorFromContainer(el, colors);
    if (name && c) {
      colors[name] = c;
    }
  }
  // 常见别名同步
  colors.tx1 = colors.dk1;
  colors.tx2 = colors.dk2;
  colors.bg1 = colors.lt1;
  colors.bg2 = colors.lt2;
  return colors;
}

function guessMediaMime(filePath: string): string {
  const lower = filePath.toLowerCase();
  if (lower.endsWith(".png")) return "image/png";
  if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
  if (lower.endsWith(".webp")) return "image/webp";
  if (lower.endsWith(".gif")) return "image/gif";
  if (lower.endsWith(".svg")) return "image/svg+xml";
  if (lower.endsWith(".bmp")) return "image/bmp";
  return "application/octet-stream";
}

function parseTextBodyParagraphs(
  txBody: Element | null,
  themeColors: Record<string, string>,
  defaultFontSizePt = 16
): PptParagraph[] {
  if (!txBody) return [];
  const pNodes = getDirectChildrenByLocalName(txBody, "p");
  const out: PptParagraph[] = [];

  for (const pNode of pNodes) {
    const pPr = getFirstDirectChild(pNode, "pPr");
    const algnRaw = pPr?.getAttribute("algn");
    let align: PptParagraph["align"];
    if (algnRaw === "ctr") align = "center";
    else if (algnRaw === "r") align = "right";
    else if (algnRaw === "just" || algnRaw === "dist") align = "justify";
    else if (algnRaw === "l") align = "left";

    const lvlRaw = pPr?.getAttribute("lvl");
    const level = lvlRaw ? Math.max(0, Math.min(5, parseInt(lvlRaw, 10) || 0)) : 0;

    let bullet: string | undefined;
    if (pPr && !getFirstDirectChild(pPr, "buNone")) {
      const buChar = getFirstDirectChild(pPr, "buChar");
      const buAutoNum = getFirstDirectChild(pPr, "buAutoNum");
      if (buChar) {
        bullet = buChar.getAttribute("char") || "•";
      } else if (buAutoNum) {
        bullet = "•";
      }
    }

    const runs: PptTextRun[] = [];
    for (let i = 0; i < pNode.childNodes.length; i++) {
      const child = pNode.childNodes[i];
      if (child.nodeType !== 1) continue;
      const el = child as Element;
      const local = el.localName;
      if (local === "br") {
        runs.push({ text: "\n" });
        continue;
      }
      if (local !== "r" && local !== "fld") continue;
      const tNode = getFirstDirectChild(el, "t");
      const text = tNode?.textContent ?? "";
      if (!text) continue;
      const rPr = getFirstDirectChild(el, "rPr");
      const szAttr = rPr?.getAttribute("sz");
      const szNum = szAttr ? parseInt(szAttr, 10) : NaN;
      const fontSizePt = Number.isFinite(szNum) && szNum > 0 ? szNum / 100 : defaultFontSizePt;
      const solidFill = rPr ? getFirstDirectChild(rPr, "solidFill") : null;
      const color = extractColorFromContainer(solidFill, themeColors);
      const latin = rPr ? getFirstDirectChild(rPr, "latin") : null;
      const ea = rPr ? getFirstDirectChild(rPr, "ea") : null;
      const fontFamily = ea?.getAttribute("typeface") || latin?.getAttribute("typeface") || undefined;

      runs.push({
        text,
        bold: rPr?.getAttribute("b") === "1" || rPr?.getAttribute("b") === "true",
        italic: rPr?.getAttribute("i") === "1" || rPr?.getAttribute("i") === "true",
        underline: Boolean(
          rPr?.getAttribute("u") && rPr.getAttribute("u") !== "none"
        ),
        strike: Boolean(
          rPr?.getAttribute("strike") && rPr.getAttribute("strike") !== "noStrike"
        ),
        fontSizePt,
        color,
        fontFamily,
      });
    }

    if (runs.length > 0) {
      out.push({ align, bullet, level, runs });
    }
  }
  return out;
}

function readXfrmBox(xfrm: Element | null): { box: EmuBox | null; rotDeg?: number } {
  if (!xfrm) return { box: null };
  const off = getFirstDirectChild(xfrm, "off");
  const ext = getFirstDirectChild(xfrm, "ext");
  if (!off || !ext) return { box: null };
  const x = parseInt(off.getAttribute("x") || "", 10);
  const y = parseInt(off.getAttribute("y") || "", 10);
  const cx = parseInt(ext.getAttribute("cx") || "", 10);
  const cy = parseInt(ext.getAttribute("cy") || "", 10);
  if (![x, y, cx, cy].every(Number.isFinite) || cx <= 0 || cy <= 0) {
    return { box: null };
  }
  const rotRaw = parseInt(xfrm.getAttribute("rot") || "", 10);
  const rotDeg = Number.isFinite(rotRaw) && rotRaw !== 0 ? rotRaw / 60000 : undefined;
  return { box: { x, y, cx, cy }, rotDeg };
}

function mapBoxThroughGroup(
  child: EmuBox,
  groupTarget: EmuBox,
  groupChildSpace: EmuBox
): EmuBox {
  const scaleX = groupChildSpace.cx > 0 ? groupTarget.cx / groupChildSpace.cx : 1;
  const scaleY = groupChildSpace.cy > 0 ? groupTarget.cy / groupChildSpace.cy : 1;
  return {
    x: groupTarget.x + (child.x - groupChildSpace.x) * scaleX,
    y: groupTarget.y + (child.y - groupChildSpace.y) * scaleY,
    cx: child.cx * scaleX,
    cy: child.cy * scaleY,
  };
}

function extractPlaceholderBoxesFromXml(
  doc: Document | null
): Map<string, EmuBox> {
  const map = new Map<string, EmuBox>();
  if (!doc) return map;
  const spNodes = doc.getElementsByTagNameNS("*", "sp");
  for (let i = 0; i < spNodes.length; i++) {
    const sp = spNodes[i];
    const ph = getFirstDescendant(sp, "ph");
    if (!ph) continue;
    const phType = ph.getAttribute("type") || "body";
    const phIdx = ph.getAttribute("idx") || "";
    const spPr = getFirstDirectChild(sp, "spPr");
    const { box } = readXfrmBox(spPr ? getFirstDirectChild(spPr, "xfrm") : null);
    if (!box) continue;
    if (phIdx) map.set(`idx:${phIdx}`, box);
    if (!map.has(`type:${phType}`)) map.set(`type:${phType}`, box);
  }
  return map;
}

/**
 * 解析 `.pptx` (OOXML) 或旧版 `.ppt` (OLE2) 二进制为统一的在线预览演示文稿模型。
 */
export async function parsePresentationBytes(
  bytes: Uint8Array,
  fileName: string
): Promise<ParsedPresentation> {
  const createdUrls: string[] = [];
  const revokeObjectUrls = () => {
    for (const u of createdUrls) {
      try {
        URL.revokeObjectURL(u);
      } catch {
        // ignore
      }
    }
    createdUrls.length = 0;
  };

  // 1. 检测旧版二进制 OLE2 `.ppt`
  if (isOle2Header(bytes)) {
    const legacy = parseOlePptDoc(bytes);
    const slides: PptSlide[] = legacy.slides.map((s, idx) => {
      const elements: PptSlideElement[] = [];
      elements.push({
        id: `legacy-title-${idx}`,
        kind: "shape",
        xPct: 6,
        yPct: 8,
        wPct: 88,
        hPct: 16,
        verticalAlign: "middle",
        paragraphs: [
          {
            align: "left",
            runs: [{ text: s.title, bold: true, fontSizePt: 26, color: "#0F172A" }],
          },
        ],
      });

      const hasImages = s.images.length > 0;
      if (s.paragraphs.length > 0) {
        elements.push({
          id: `legacy-body-${idx}`,
          kind: "shape",
          xPct: 6,
          yPct: 26,
          wPct: hasImages ? 52 : 88,
          hPct: 66,
          verticalAlign: "top",
          paragraphs: s.paragraphs.slice(0, 18).map((line) => ({
            align: "left",
            bullet: "•",
            runs: [{ text: line, fontSizePt: 15, color: "#334155" }],
          })),
        });
      }

      if (hasImages) {
        const img = s.images[0];
        const copy = new Uint8Array(img.bytes.byteLength);
        copy.set(img.bytes);
        const blobUrl = URL.createObjectURL(new Blob([copy], { type: img.mime }));
        createdUrls.push(blobUrl);
        elements.push({
          id: `legacy-img-${idx}`,
          kind: "image",
          xPct: s.paragraphs.length > 0 ? 60 : 14,
          yPct: 26,
          wPct: s.paragraphs.length > 0 ? 34 : 72,
          hPct: 64,
          imageUrl: blobUrl,
        });
      }

      return {
        index: idx + 1,
        title: s.title,
        backgroundColor: "#FFFFFF",
        elements,
        notes: "",
        fallbackParagraphs: [s.title, ...s.paragraphs],
      };
    });

    if (slides.length === 0) {
      throw new Error(
        `未能从旧版演示文稿 ${fileName} 中提取到有效幻灯片内容，可能受加密保护或仅含矢量对象`
      );
    }

    return {
      format: "legacy-ppt",
      slideWidthPt: 960,
      slideHeightPt: 540,
      slides,
      warnings: legacy.warnings,
      revokeObjectUrls,
    };
  }

  // 2. 标准 OOXML `.pptx` 解析
  let zip: JSZip;
  try {
    zip = await JSZip.loadAsync(bytes);
  } catch (err) {
    throw new Error(`无法解包演示文稿容器：${String(err)}`);
  }

  const presFile = zip.file("ppt/presentation.xml");
  if (!presFile) {
    throw new Error("未检测到 ppt/presentation.xml，文件可能损坏或并非标准 PPTX 演示文稿");
  }

  const presXmlText = await presFile.async("string");
  const presDoc = parseXml(presXmlText);
  if (!presDoc) {
    throw new Error("解析 ppt/presentation.xml 失败");
  }

  // 画布尺寸 (EMU)
  const sldSz = presDoc.getElementsByTagNameNS("*", "sldSz")[0];
  const slideW =
    parseInt(sldSz?.getAttribute("cx") || "", 10) || DEFAULT_SLIDE_W_EMU;
  const slideH =
    parseInt(sldSz?.getAttribute("cy") || "", 10) || DEFAULT_SLIDE_H_EMU;
  const slideWidthPt = Math.max(320, Math.round(slideW / EMU_PER_PT));
  const slideHeightPt = Math.max(200, Math.round(slideH / EMU_PER_PT));

  const themeColors = await loadThemeColors(zip);
  const presRels = await loadRelationships(zip, "ppt/presentation.xml");

  // 按 presentation.xml 中 sldIdLst 严格排序幻灯片路径
  const slidePaths: string[] = [];
  const sldIdNodes = presDoc.getElementsByTagNameNS("*", "sldId");
  for (let i = 0; i < sldIdNodes.length; i++) {
    const rid = getAttr(sldIdNodes[i], "r:id");
    if (rid && presRels.has(rid)) {
      slidePaths.push(presRels.get(rid)!.target);
    }
  }
  if (slidePaths.length === 0) {
    // 兜底按编号排序 ppt/slides/slideN.xml
    const fallbackFiles = zip
      .file(/^ppt\/slides\/slide\d+\.xml$/i)
      .map((f) => f.name)
      .sort((a, b) => {
        const na = parseInt(a.match(/slide(\d+)\.xml/i)?.[1] || "0", 10);
        const nb = parseInt(b.match(/slide(\d+)\.xml/i)?.[1] || "0", 10);
        return na - nb;
      });
    slidePaths.push(...fallbackFiles);
  }

  // 媒体 Blob URL 缓存（同图多页复用，节省内存）
  const mediaUrlCache = new Map<string, string>();
  const getMediaUrl = async (mediaPath: string): Promise<string | undefined> => {
    if (mediaUrlCache.has(mediaPath)) return mediaUrlCache.get(mediaPath);
    const mf = zip.file(mediaPath);
    if (!mf) return undefined;
    // 跳过浏览器无法原生渲染的 EMF/WMF 矢量图，避免破图框
    if (/\.(emf|wmf)$/i.test(mediaPath)) return undefined;
    const raw = await mf.async("uint8array");
    const copy = new Uint8Array(raw.byteLength);
    copy.set(raw);
    const url = URL.createObjectURL(
      new Blob([copy], { type: guessMediaMime(mediaPath) })
    );
    createdUrls.push(url);
    mediaUrlCache.set(mediaPath, url);
    return url;
  };

  // Layout / Master 占位符坐标与背景缓存
  const layoutCache = new Map<
    string,
    {
      phBoxes: Map<string, EmuBox>;
      bgColor?: string;
      bgImageUrl?: string;
    }
  >();

  const loadBgFromDoc = async (
    doc: Document,
    rels: Map<string, { target: string; type: string }>
  ): Promise<{ bgColor?: string; bgImageUrl?: string }> => {
    const bgEl = doc.getElementsByTagNameNS("*", "bg")[0];
    if (!bgEl) return {};
    const bgPr = getFirstDirectChild(bgEl, "bgPr");
    if (bgPr) {
      const solidColor = extractFillColor(bgPr, themeColors);
      const blipFill = getFirstDirectChild(bgPr, "blipFill");
      const blip = blipFill ? getFirstDescendant(blipFill, "blip") : null;
      const embedId = getAttr(blip, "r:embed");
      let bgImageUrl: string | undefined;
      if (embedId && rels.has(embedId)) {
        bgImageUrl = await getMediaUrl(rels.get(embedId)!.target);
      }
      return { bgColor: solidColor, bgImageUrl };
    }
    const bgRef = getFirstDirectChild(bgEl, "bgRef");
    if (bgRef) {
      return { bgColor: extractColorFromContainer(bgRef, themeColors) };
    }
    return {};
  };

  const getLayoutMeta = async (layoutPath: string) => {
    if (layoutCache.has(layoutPath)) return layoutCache.get(layoutPath)!;
    const empty = { phBoxes: new Map<string, EmuBox>() };
    const lf = zip.file(layoutPath);
    if (!lf) {
      layoutCache.set(layoutPath, empty);
      return empty;
    }
    const lDoc = parseXml(await lf.async("string"));
    if (!lDoc) {
      layoutCache.set(layoutPath, empty);
      return empty;
    }
    const lRels = await loadRelationships(zip, layoutPath);
    const phBoxes = extractPlaceholderBoxesFromXml(lDoc);
    let { bgColor, bgImageUrl } = await loadBgFromDoc(lDoc, lRels);

    // 若 layout 无背景，继续向 slideMaster 继承
    if (!bgColor && !bgImageUrl) {
      for (const rel of lRels.values()) {
        if (rel.type.includes("slideMaster")) {
          const mf = zip.file(rel.target);
          if (mf) {
            const mDoc = parseXml(await mf.async("string"));
            if (mDoc) {
              const mRels = await loadRelationships(zip, rel.target);
              const mBg = await loadBgFromDoc(mDoc, mRels);
              bgColor = mBg.bgColor;
              bgImageUrl = mBg.bgImageUrl;
              const masterPh = extractPlaceholderBoxesFromXml(mDoc);
              for (const [k, v] of masterPh.entries()) {
                if (!phBoxes.has(k)) phBoxes.set(k, v);
              }
            }
          }
          break;
        }
      }
    }

    const meta = { phBoxes, bgColor, bgImageUrl };
    layoutCache.set(layoutPath, meta);
    return meta;
  };

  const slides: PptSlide[] = [];
  const warnings: string[] = [];

  for (let sIdx = 0; sIdx < slidePaths.length; sIdx++) {
    const slidePath = slidePaths[sIdx];
    const sf = zip.file(slidePath);
    if (!sf) continue;
    const sDoc = parseXml(await sf.async("string"));
    if (!sDoc) continue;
    const sRels = await loadRelationships(zip, slidePath);

    let layoutMeta: {
      phBoxes: Map<string, EmuBox>;
      bgColor?: string;
      bgImageUrl?: string;
    } = { phBoxes: new Map() };
    let notesText = "";

    for (const rel of sRels.values()) {
      if (rel.type.includes("slideLayout")) {
        layoutMeta = await getLayoutMeta(rel.target);
      } else if (rel.type.includes("notesSlide")) {
        const nf = zip.file(rel.target);
        if (nf) {
          const nDoc = parseXml(await nf.async("string"));
          if (nDoc) {
            const texts: string[] = [];
            const tNodes = nDoc.getElementsByTagNameNS("*", "t");
            for (let t = 0; t < tNodes.length; t++) {
              const val = (tNodes[t].textContent || "").trim();
              if (val && !/^\d+$/.test(val)) texts.push(val);
            }
            notesText = texts.join(" ").trim();
          }
        }
      }
    }

    const ownBg = await loadBgFromDoc(sDoc, sRels);
    const backgroundColor =
      ownBg.bgColor || layoutMeta.bgColor || "#FFFFFF";
    const backgroundImageUrl =
      ownBg.bgImageUrl || layoutMeta.bgImageUrl;

    const elements: PptSlideElement[] = [];
    let elSeq = 0;
    let detectedTitle = "";

    const toPctBox = (b: EmuBox) => ({
      xPct: (b.x / slideW) * 100,
      yPct: (b.y / slideH) * 100,
      wPct: (b.cx / slideW) * 100,
      hPct: (b.cy / slideH) * 100,
    });

    const parseTableElement = (
      tblEl: Element,
      box: EmuBox
    ): PptSlideElement | null => {
      const gridCols = tblEl.getElementsByTagNameNS("*", "gridCol");
      const rawWidths: number[] = [];
      for (let i = 0; i < gridCols.length; i++) {
        rawWidths.push(parseInt(gridCols[i].getAttribute("w") || "1", 10) || 1);
      }
      const totalW = rawWidths.reduce((a, b) => a + b, 0) || 1;
      const colWidthsPct = rawWidths.map((w) => (w / totalW) * 100);

      const trNodes = getDirectChildrenByLocalName(tblEl, "tr");
      const rows: PptTableCell[][] = [];
      for (const tr of trNodes) {
        const tcNodes = getDirectChildrenByLocalName(tr, "tc");
        const rowCells: PptTableCell[] = [];
        for (const tc of tcNodes) {
          const hidden =
            tc.getAttribute("hMerge") === "1" || tc.getAttribute("vMerge") === "1";
          const colSpan = Math.max(
            1,
            parseInt(tc.getAttribute("gridSpan") || "1", 10) || 1
          );
          const rowSpan = Math.max(
            1,
            parseInt(tc.getAttribute("rowSpan") || "1", 10) || 1
          );
          const tcPr = getFirstDirectChild(tc, "tcPr");
          const bgColor = extractFillColor(tcPr, themeColors);
          const txBody = getFirstDirectChild(tc, "txBody");
          const paragraphs = parseTextBodyParagraphs(txBody, themeColors, 12);
          rowCells.push({ paragraphs, colSpan, rowSpan, bgColor, hidden });
        }
        if (rowCells.length > 0) rows.push(rowCells);
      }
      if (rows.length === 0) return null;
      return {
        id: `s${sIdx}-tbl-${elSeq++}`,
        kind: "table",
        ...toPctBox(box),
        table: { colWidthsPct, rows },
      };
    };

    const walkShapeTree = async (
      container: Element,
      groupTransform?: { target: EmuBox; childSpace: EmuBox }
    ) => {
      for (let i = 0; i < container.childNodes.length; i++) {
        const node = container.childNodes[i];
        if (node.nodeType !== 1) continue;
        const el = node as Element;
        const local = el.localName;

        const transformBox = (raw: EmuBox): EmuBox =>
          groupTransform
            ? mapBoxThroughGroup(raw, groupTransform.target, groupTransform.childSpace)
            : raw;

        if (local === "sp") {
          const nvSpPr = getFirstDirectChild(el, "nvSpPr");
          const ph = nvSpPr ? getFirstDescendant(nvSpPr, "ph") : null;
          const phType = ph?.getAttribute("type") || "";
          const phIdx = ph?.getAttribute("idx") || "";
          const spPr = getFirstDirectChild(el, "spPr");
          const xfrmRes = readXfrmBox(
            spPr ? getFirstDirectChild(spPr, "xfrm") : null
          );
          let box = xfrmRes.box;
          if (!box && ph) {
            box =
              (phIdx ? layoutMeta.phBoxes.get(`idx:${phIdx}`) : undefined) ||
              layoutMeta.phBoxes.get(`type:${phType || "body"}`) ||
              null;
          }
          // 仍无坐标但有文本内容时给默认占位符框，确保标题/正文绝不丢失
          const txBody = getFirstDirectChild(el, "txBody");
          const defaultPt =
            phType === "title" || phType === "ctrTitle"
              ? 28
              : phType === "subTitle"
              ? 18
              : 15;
          const paragraphs = parseTextBodyParagraphs(
            txBody,
            themeColors,
            defaultPt
          );

          // 忽略页脚页码占位符且无填充的纯空框
          const fillColor = extractFillColor(spPr, themeColors);
          const ln = spPr ? getFirstDirectChild(spPr, "ln") : null;
          const borderColor = ln ? extractFillColor(ln, themeColors) : undefined;
          const borderWRaw = parseInt(ln?.getAttribute("w") || "", 10);
          const borderWidthPx =
            borderColor && Number.isFinite(borderWRaw)
              ? Math.max(1, Math.min(4, Math.round(borderWRaw / EMU_PER_PT)))
              : borderColor
              ? 1
              : undefined;
          const prstGeom = spPr ? getFirstDirectChild(spPr, "prstGeom") : null;
          const prst = prstGeom?.getAttribute("prst") || "";
          const borderRadiusPx =
            prst === "roundRect" ? 10 : prst === "ellipse" ? 9999 : undefined;

          if (!box && paragraphs.length > 0) {
            if (phType === "title" || phType === "ctrTitle") {
              box = {
                x: Math.round(slideW * 0.06),
                y: Math.round(slideH * 0.06),
                cx: Math.round(slideW * 0.88),
                cy: Math.round(slideH * 0.16),
              };
            } else if (phType !== "sldNum" && phType !== "ftr" && phType !== "dt") {
              box = {
                x: Math.round(slideW * 0.06),
                y: Math.round(slideH * 0.24),
                cx: Math.round(slideW * 0.88),
                cy: Math.round(slideH * 0.66),
              };
            }
          }

          if (!box) continue;
          if (paragraphs.length === 0 && !fillColor && !borderColor) continue;

          if (
            !detectedTitle &&
            paragraphs.length > 0 &&
            (phType === "title" || phType === "ctrTitle" || sIdx >= 0)
          ) {
            const firstLine = paragraphs[0].runs
              .map((r) => r.text)
              .join("")
              .trim();
            if (firstLine && (phType === "title" || phType === "ctrTitle")) {
              detectedTitle = firstLine;
            }
          }

          const bodyPr = txBody ? getFirstDirectChild(txBody, "bodyPr") : null;
          const anchor = bodyPr?.getAttribute("anchor");
          const verticalAlign: PptSlideElement["verticalAlign"] =
            anchor === "ctr" ? "middle" : anchor === "b" ? "bottom" : "top";

          const mapped = transformBox(box);
          elements.push({
            id: `s${sIdx}-sp-${elSeq++}`,
            kind: "shape",
            ...toPctBox(mapped),
            rotationDeg: xfrmRes.rotDeg,
            fillColor,
            borderColor,
            borderWidthPx,
            borderRadiusPx,
            paragraphs: paragraphs.length > 0 ? paragraphs : undefined,
            verticalAlign,
          });
        } else if (local === "pic") {
          const spPr = getFirstDirectChild(el, "spPr");
          const xfrmRes = readXfrmBox(
            spPr ? getFirstDirectChild(spPr, "xfrm") : null
          );
          if (!xfrmRes.box) continue;
          const blipFill = getFirstDirectChild(el, "blipFill");
          const blip = blipFill ? getFirstDescendant(blipFill, "blip") : null;
          const embedId = getAttr(blip, "r:embed");
          if (!embedId || !sRels.has(embedId)) continue;
          const imgUrl = await getMediaUrl(sRels.get(embedId)!.target);
          if (!imgUrl) continue;
          const mapped = transformBox(xfrmRes.box);
          elements.push({
            id: `s${sIdx}-pic-${elSeq++}`,
            kind: "image",
            ...toPctBox(mapped),
            rotationDeg: xfrmRes.rotDeg,
            imageUrl: imgUrl,
          });
        } else if (local === "graphicFrame") {
          const xfrm = getFirstDirectChild(el, "xfrm");
          const xfrmRes = readXfrmBox(xfrm);
          const tblEl = getFirstDescendant(el, "tbl");
          if (xfrmRes.box && tblEl) {
            const mapped = transformBox(xfrmRes.box);
            const tblItem = parseTableElement(tblEl, mapped);
            if (tblItem) elements.push(tblItem);
          }
        } else if (local === "grpSp") {
          const grpSpPr = getFirstDirectChild(el, "grpSpPr");
          const xfrm = grpSpPr ? getFirstDirectChild(grpSpPr, "xfrm") : null;
          const targetRes = readXfrmBox(xfrm);
          const chOff = xfrm ? getFirstDirectChild(xfrm, "chOff") : null;
          const chExt = xfrm ? getFirstDirectChild(xfrm, "chExt") : null;
          let nextGroup = groupTransform;
          if (targetRes.box && chOff && chExt) {
            const chBox: EmuBox = {
              x: parseInt(chOff.getAttribute("x") || "0", 10) || 0,
              y: parseInt(chOff.getAttribute("y") || "0", 10) || 0,
              cx: parseInt(chExt.getAttribute("cx") || "1", 10) || 1,
              cy: parseInt(chExt.getAttribute("cy") || "1", 10) || 1,
            };
            const mappedTarget = transformBox(targetRes.box);
            nextGroup = { target: mappedTarget, childSpace: chBox };
          }
          await walkShapeTree(el, nextGroup);
        }
      }
    };

    const spTree = sDoc.getElementsByTagNameNS("*", "spTree")[0];
    if (spTree) {
      await walkShapeTree(spTree);
    }

    if (!detectedTitle) {
      for (const el of elements) {
        if (el.paragraphs && el.paragraphs.length > 0) {
          const t = el.paragraphs[0].runs.map((r) => r.text).join("").trim();
          if (t) {
            detectedTitle = t.slice(0, 48);
            break;
          }
        }
      }
    }

    slides.push({
      index: sIdx + 1,
      title: detectedTitle || `第 ${sIdx + 1} 页`,
      backgroundColor,
      backgroundImageUrl,
      elements,
      notes: notesText,
    });
  }

  if (slides.length === 0) {
    revokeObjectUrls();
    throw new Error("演示文稿中未包含可渲染的幻灯片页面");
  }

  return {
    format: "pptx",
    slideWidthPt,
    slideHeightPt,
    slides,
    warnings,
    revokeObjectUrls,
  };
}
