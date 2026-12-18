/**
 * 纯 TypeScript 标准 OLE2 / CFB (Compound File Binary, MS-CFB v3/v4) 与 MS-DOC / MS-PPT 解析器
 *
 * 彻底根治旧版二进制 `.doc` 暴力按 2 字节扫盘导致的中文满屏乱码问题：
 * 1. 严格按 FAT / DIFAT / MiniFAT / Directory Tree 重组 `WordDocument` 与 `0Table`/`1Table` 逻辑流；
 * 2. 解析 FIB (File Information Block) -> 校验 `fEncrypted`、`fWhichTblStm`、`ccpText` 与 `fcClx`/`lcbClx`；
 * 3. 按 MS-DOC `Clx -> Pcdt -> PlcPcd` Piece Table 逐片依据 `fCompressed` (bit 30) 精准还原
 *    CP1252 单字节压缩文本与 UTF-16LE 双字节中文文本（杜绝奇偶错位与假汉字乱码）；
 * 4. 剥离 Word 域代码 (`0x13..0x14..0x15`) 保留可见结果，按 `0x07` 还原表格、`0x0D` 还原段落；
 * 5. 同时复用同一 CFB 解析器提取旧版 `.ppt` (`PowerPoint Document` + `Pictures`) 幻灯片文本与图片。
 */

const ENDOFCHAIN = 0xfffffffe;
const FREESECT = 0xffffffff;
const FATSECT = 0xfffffffd;
const DIFSECT = 0xfffffffc;
const MAXREGSECT = 0xfffffffa;

/** Windows-1252 (CP1252) 0x80..0x9F 映射表（Word 8-bit 压缩文本使用 CP1252 而非 ISO-8859-1） */
const CP1252_HIGH: Record<number, number> = {
  0x80: 0x20ac,
  0x82: 0x201a,
  0x83: 0x0192,
  0x84: 0x201e,
  0x85: 0x2026,
  0x86: 0x2020,
  0x87: 0x2021,
  0x88: 0x02c6,
  0x89: 0x2030,
  0x8a: 0x0160,
  0x8b: 0x2039,
  0x8c: 0x0152,
  0x8e: 0x017d,
  0x91: 0x2018,
  0x92: 0x2019,
  0x93: 0x201c,
  0x94: 0x201d,
  0x95: 0x2022,
  0x96: 0x2013,
  0x97: 0x2014,
  0x98: 0x02dc,
  0x99: 0x2122,
  0x9a: 0x0161,
  0x9b: 0x203a,
  0x9c: 0x0153,
  0x9e: 0x017e,
  0x9f: 0x0178,
};

export interface CfbArchive {
  streams: Map<string, Uint8Array>;
  getStream(name: string): Uint8Array | null;
}

export interface OleWordParseResult {
  html: string;
  plainText: string;
  encrypted: boolean;
  warnings: string[];
  method: "piece-table" | "legacy-fib-range" | "encrypted" | "fallback";
}

export interface OlePptSlideExtract {
  index: number;
  title: string;
  paragraphs: string[];
  images: { mime: string; bytes: Uint8Array }[];
}

export interface OlePptParseResult {
  slides: OlePptSlideExtract[];
  warnings: string[];
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

export function isOle2Header(bytes: Uint8Array): boolean {
  return (
    bytes.byteLength >= 512 &&
    bytes[0] === 0xd0 &&
    bytes[1] === 0xcf &&
    bytes[2] === 0x11 &&
    bytes[3] === 0xe0 &&
    bytes[4] === 0xa1 &&
    bytes[5] === 0xb1 &&
    bytes[6] === 0x1a &&
    bytes[7] === 0xe1
  );
}

/**
 * 解析 OLE2 / CFB 复合二进制文件容器，按扇区链准确重组所有命名的流。
 */
export function parseCfbContainer(bytes: Uint8Array): CfbArchive | null {
  if (!isOle2Header(bytes)) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);

  const majorVer = view.getUint16(0x1a, true);
  const sectorShift = view.getUint16(0x1e, true);
  const miniSectorShift = view.getUint16(0x20, true);
  const sectorSize =
    sectorShift >= 9 && sectorShift <= 16 ? 1 << sectorShift : majorVer >= 4 ? 4096 : 512;
  const miniSectorSize =
    miniSectorShift >= 4 && miniSectorShift <= sectorShift ? 1 << miniSectorShift : 64;

  const numFatSectors = view.getUint32(0x2c, true);
  const firstDirSector = view.getUint32(0x30, true);
  const miniStreamCutoff = view.getUint32(0x38, true) || 4096;
  const firstMiniFatSector = view.getUint32(0x3c, true);
  const numMiniFatSectors = view.getUint32(0x40, true);
  const firstDifatSector = view.getUint32(0x44, true);
  const numDifatSectors = view.getUint32(0x48, true);

  const sectorOffset = (sec: number): number => (sec + 1) * sectorSize;
  const maxSectors = Math.max(0, Math.floor((bytes.byteLength - sectorSize) / sectorSize) + 2);

  // 1. 收集所有 FAT 扇区编号（Header 中 109 个 DIFAT 项 + 额外 DIFAT 链）
  const fatSectorIds: number[] = [];
  for (let i = 0; i < 109; i++) {
    const sid = view.getUint32(0x4c + i * 4, true);
    if (sid <= MAXREGSECT) {
      fatSectorIds.push(sid);
    }
  }

  let difatSec = firstDifatSector;
  const visitedDifat = new Set<number>();
  let difatCount = 0;
  const entriesPerSector = sectorSize >>> 2;
  while (
    difatSec <= MAXREGSECT &&
    difatCount < Math.max(numDifatSectors, 256) &&
    !visitedDifat.has(difatSec)
  ) {
    visitedDifat.add(difatSec);
    difatCount++;
    const off = sectorOffset(difatSec);
    if (off < 0 || off + sectorSize > bytes.byteLength) break;
    for (let i = 0; i < entriesPerSector - 1; i++) {
      const sid = view.getUint32(off + i * 4, true);
      if (sid <= MAXREGSECT) {
        fatSectorIds.push(sid);
      }
    }
    difatSec = view.getUint32(off + (entriesPerSector - 1) * 4, true);
  }

  if (numFatSectors > 0 && fatSectorIds.length > numFatSectors) {
    fatSectorIds.length = numFatSectors;
  }

  // 2. 构建完整 FAT 表
  const fat = new Uint32Array(fatSectorIds.length * entriesPerSector);
  let fatPos = 0;
  for (const sid of fatSectorIds) {
    const off = sectorOffset(sid);
    if (off < 0 || off + sectorSize > bytes.byteLength) {
      fatPos += entriesPerSector;
      continue;
    }
    for (let i = 0; i < entriesPerSector; i++) {
      fat[fatPos++] = view.getUint32(off + i * 4, true);
    }
  }

  const readRegularChain = (startSector: number, expectedLen?: number): Uint8Array => {
    if (startSector > MAXREGSECT) return new Uint8Array(0);
    const chunks: Uint8Array[] = [];
    const visited = new Set<number>();
    let cur = startSector;
    let total = 0;
    const hardLimit =
      expectedLen !== undefined && expectedLen > 0
        ? expectedLen + sectorSize
        : bytes.byteLength;
    while (cur <= MAXREGSECT && !visited.has(cur) && visited.size <= maxSectors + 4) {
      visited.add(cur);
      const off = sectorOffset(cur);
      if (off < 0 || off >= bytes.byteLength) break;
      const end = Math.min(off + sectorSize, bytes.byteLength);
      chunks.push(bytes.subarray(off, end));
      total += end - off;
      if (total >= hardLimit) break;
      if (cur >= fat.length) break;
      const next = fat[cur];
      if (next === ENDOFCHAIN || next === FREESECT || next === FATSECT || next === DIFSECT) {
        break;
      }
      cur = next;
    }
    const finalLen =
      expectedLen !== undefined && expectedLen >= 0 ? Math.min(total, expectedLen) : total;
    const out = new Uint8Array(finalLen);
    let cursor = 0;
    for (const c of chunks) {
      if (cursor >= finalLen) break;
      const take = Math.min(c.byteLength, finalLen - cursor);
      out.set(c.subarray(0, take), cursor);
      cursor += take;
    }
    return out;
  };

  // 3. 构建 MiniFAT 表
  let miniFat = new Uint32Array(0);
  if (firstMiniFatSector <= MAXREGSECT && numMiniFatSectors > 0) {
    const miniFatBytes = readRegularChain(firstMiniFatSector, numMiniFatSectors * sectorSize);
    const mv = new DataView(
      miniFatBytes.buffer,
      miniFatBytes.byteOffset,
      miniFatBytes.byteLength
    );
    const count = miniFatBytes.byteLength >>> 2;
    miniFat = new Uint32Array(count);
    for (let i = 0; i < count; i++) {
      miniFat[i] = mv.getUint32(i * 4, true);
    }
  }

  // 4. 解析目录流（每个目录项固定 128 字节）
  const dirBytes = readRegularChain(firstDirSector);
  const dirView = new DataView(dirBytes.buffer, dirBytes.byteOffset, dirBytes.byteLength);
  const dirCount = Math.floor(dirBytes.byteLength / 128);

  interface RawDirEntry {
    name: string;
    objType: number;
    startSector: number;
    streamSize: number;
  }

  const entries: RawDirEntry[] = [];
  for (let i = 0; i < dirCount; i++) {
    const base = i * 128;
    const nameLenBytes = dirView.getUint16(base + 0x40, true);
    const objType = dirBytes[base + 0x42];
    if (objType === 0) continue;
    const charLen = Math.min(32, Math.max(0, (nameLenBytes >>> 1) - 1));
    let name = "";
    for (let c = 0; c < charLen; c++) {
      const code = dirView.getUint16(base + c * 2, true);
      if (code === 0) break;
      name += String.fromCharCode(code);
    }
    const startSector = dirView.getUint32(base + 0x74, true);
    const sizeLow = dirView.getUint32(base + 0x78, true);
    const sizeHigh = majorVer >= 4 ? dirView.getUint32(base + 0x7c, true) : 0;
    const streamSize = sizeHigh * 0x100000000 + sizeLow;
    entries.push({ name, objType, startSector, streamSize });
  }

  const rootEntry = entries.find((e) => e.objType === 5);
  const miniStreamData =
    rootEntry && rootEntry.startSector <= MAXREGSECT && rootEntry.streamSize > 0
      ? readRegularChain(rootEntry.startSector, rootEntry.streamSize)
      : new Uint8Array(0);

  const readMiniChain = (startSector: number, expectedLen: number): Uint8Array => {
    if (startSector > MAXREGSECT || miniStreamData.byteLength === 0 || expectedLen <= 0) {
      return new Uint8Array(0);
    }
    const out = new Uint8Array(expectedLen);
    const visited = new Set<number>();
    let cur = startSector;
    let cursor = 0;
    const maxMini = Math.ceil(miniStreamData.byteLength / miniSectorSize) + 4;
    while (cur <= MAXREGSECT && cursor < expectedLen && !visited.has(cur) && visited.size <= maxMini) {
      visited.add(cur);
      const off = cur * miniSectorSize;
      if (off < 0 || off >= miniStreamData.byteLength) break;
      const take = Math.min(miniSectorSize, expectedLen - cursor, miniStreamData.byteLength - off);
      out.set(miniStreamData.subarray(off, off + take), cursor);
      cursor += take;
      if (cur >= miniFat.length) break;
      const next = miniFat[cur];
      if (next === ENDOFCHAIN || next === FREESECT) break;
      cur = next;
    }
    return cursor === expectedLen ? out : out.subarray(0, cursor);
  };

  const streams = new Map<string, Uint8Array>();
  for (const entry of entries) {
    if (entry.objType !== 2 || !entry.name) continue;
    const safeLen = Math.min(entry.streamSize, bytes.byteLength * 2);
    const data =
      safeLen < miniStreamCutoff && miniStreamData.byteLength > 0
        ? readMiniChain(entry.startSector, safeLen)
        : readRegularChain(entry.startSector, safeLen);
    const key = entry.name.toLowerCase();
    // 同名流优先保留长度更长的主流
    const prev = streams.get(key);
    if (!prev || data.byteLength > prev.byteLength) {
      streams.set(key, data);
    }
  }

  return {
    streams,
    getStream(name: string): Uint8Array | null {
      return streams.get(name.toLowerCase()) ?? null;
    },
  };
}

function decodeCp1252Slice(bytes: Uint8Array, start: number, len: number): string {
  const end = Math.min(bytes.byteLength, start + len);
  if (start < 0 || start >= end) return "";
  let out = "";
  for (let i = start; i < end; i++) {
    const b = bytes[i];
    if (b >= 0x80 && b <= 0x9f && CP1252_HIGH[b] !== undefined) {
      out += String.fromCharCode(CP1252_HIGH[b]);
    } else {
      out += String.fromCharCode(b);
    }
  }
  return out;
}

function decodeUtf16LeSlice(bytes: Uint8Array, start: number, charCount: number): string {
  if (start < 0 || start >= bytes.byteLength || charCount <= 0) return "";
  const maxChars = Math.min(charCount, Math.floor((bytes.byteLength - start) / 2));
  if (maxChars <= 0) return "";
  // 直接使用 TextDecoder("utf-16le") 处理任意奇偶起始偏移的 subarray，零错位且高效！
  const slice = bytes.subarray(start, start + maxChars * 2);
  return new TextDecoder("utf-16le", { fatal: false }).decode(slice);
}

/**
 * 清洗 Word 正文中的域代码 (`0x13 ... 0x14 <display> 0x15`)，保留可见显示文本，
 * 过滤 HYPERLINK / TOC / PAGEREF / REF / STYLEREF 等域指令源码。
 */
function stripWordFieldCodes(raw: string): string {
  let out = "";
  // 每层栈帧状态："instruction" (0x13..0x14 之间，丢弃) | "result" (0x14..0x15 之间，保留)
  const stack: ("instruction" | "result")[] = [];

  for (let i = 0; i < raw.length; i++) {
    const code = raw.charCodeAt(i);
    if (code === 0x13) {
      stack.push("instruction");
      continue;
    }
    if (code === 0x14) {
      if (stack.length > 0) {
        stack[stack.length - 1] = "result";
      }
      continue;
    }
    if (code === 0x15) {
      if (stack.length > 0) {
        stack.pop();
      }
      continue;
    }
    // 如果任意外层仍处于 instruction 状态，则当前字符属于域指令源码，直接跳过
    let inInstruction = false;
    for (let s = 0; s < stack.length; s++) {
      if (stack[s] === "instruction") {
        inInstruction = true;
        break;
      }
    }
    if (inInstruction) continue;

    // 过滤图形对象锚点与特殊控制符
    if (
      code === 0x01 ||
      code === 0x08 ||
      code === 0x05 ||
      code === 0x02 ||
      code === 0x03 ||
      code === 0x04 ||
      code === 0x00
    ) {
      continue;
    }
    if (code === 0x1e) {
      out += "-";
      continue;
    }
    if (code === 0x1f) {
      continue; // 软连字符
    }
    out += raw[i];
  }
  return out;
}

/**
 * 将清洗后的 MS-DOC 逻辑文本（含 `\r` 段落、`\x0b` 换行、`\x07` 表格单元格/行标记）
 * 转换为干净、结构化的 HTML（支持真实 `<table>` 与 `<p>`）。
 */
function formatWordRawTextToHtml(cleaned: string): { html: string; plainText: string } {
  const htmlParts: string[] = [];
  const plainLines: string[] = [];

  // Word 表格单元格以 \x07 结束，表格行末尾以连续两个 \x07\x07 结束；普通段落以 \r (0x0D) 结束
  // 按 \r / \x0c (分页符) 切分逻辑单元，保留 \x07 以便识别表格结构
  let pendingTableRows: string[][] = [];
  let currentCells: string[] = [];

  const flushTable = () => {
    if (currentCells.length > 0) {
      pendingTableRows.push(currentCells);
      currentCells = [];
    }
    if (pendingTableRows.length === 0) return;
    const maxCols = Math.max(1, ...pendingTableRows.map((r) => r.length));
    const rowsHtml = pendingTableRows
      .map((row, rowIdx) => {
        const tag = rowIdx === 0 && pendingTableRows.length > 1 ? "th" : "td";
        const cells = Array.from({ length: maxCols }, (_, ci) => {
          const val = (row[ci] ?? "").trim();
          const cellHtml = escapeHtml(val).replace(/\n/g, "<br>");
          return `<${tag}>${cellHtml || "&nbsp;"}</${tag}>`;
        }).join("");
        return `<tr>${cells}</tr>`;
      })
      .join("");
    htmlParts.push(`<table><tbody>${rowsHtml}</tbody></table>`);
    for (const row of pendingTableRows) {
      const line = row.map((c) => c.trim()).filter(Boolean).join(" | ");
      if (line) plainLines.push(line);
    }
    pendingTableRows = [];
  };

  let buf = "";
  for (let i = 0; i < cleaned.length; i++) {
    const ch = cleaned[i];
    const code = ch.charCodeAt(0);

    if (code === 0x07) {
      // 连续 \x07 且 buf 为空表示表格行结束（row mark）
      const cellText = buf.replace(/\x0b/g, "\n").trim();
      if (cellText.length === 0 && currentCells.length > 0) {
        pendingTableRows.push(currentCells);
        currentCells = [];
      } else {
        currentCells.push(cellText);
      }
      buf = "";
      continue;
    }

    if (code === 0x0d || code === 0x0c) {
      // 如果前面正在收集表格且遇到非空普通段落，先结束表格
      const paraText = buf.replace(/\x0b/g, "\n").replace(/\t+/g, "    ");
      buf = "";
      if (currentCells.length > 0 || pendingTableRows.length > 0) {
        if (paraText.trim().length > 0) {
          // 某些嵌套单元格内部也会含 \r，先视作同一单元格内换行（若后续马上跟 \x07）
          const nextBell = cleaned.indexOf("\x07", i + 1);
          const nextCr = cleaned.indexOf("\r", i + 1);
          if (nextBell !== -1 && (nextCr === -1 || nextBell < nextCr) && nextBell - i < 400) {
            buf = `${paraText}\n`;
            continue;
          }
          flushTable();
        } else {
          continue;
        }
      }
      const trimmed = paraText.trim();
      if (trimmed.length > 0) {
        const inner = escapeHtml(trimmed).replace(/\n/g, "<br>");
        htmlParts.push(`<p>${inner}</p>`);
        plainLines.push(trimmed);
      }
      continue;
    }

    if (code === 0x0a) {
      continue;
    }
    if (code === 0x09) {
      buf += "\t";
      continue;
    }
    if (code === 0x0b) {
      buf += "\n";
      continue;
    }
    if (code < 0x20) {
      continue;
    }
    buf += ch;
  }

  flushTable();
  const tail = buf.replace(/\x0b/g, "\n").trim();
  if (tail.length > 0) {
    htmlParts.push(`<p>${escapeHtml(tail).replace(/\n/g, "<br>")}</p>`);
    plainLines.push(tail);
  }

  return {
    html: htmlParts.length > 0 ? htmlParts.join("") : "<p></p>",
    plainText: plainLines.join("\n"),
  };
}

/**
 * 在 Word 97-2003 FIB 中定位 `ccpText` 与 `fcClx` / `lcbClx`。
 * 兼容标准 FibBase (32B) + FibRgW + FibRgLw + FibRgFcLcb 变长结构与固定偏移回退。
 */
function parseWordFibMetadata(wordDoc: Uint8Array): {
  validMagic: boolean;
  nFib: number;
  encrypted: boolean;
  use1Table: boolean;
  lid: number;
  fcMin: number;
  fcMac: number;
  ccpText: number;
  fcClx: number;
  lcbClx: number;
} {
  const view = new DataView(wordDoc.buffer, wordDoc.byteOffset, wordDoc.byteLength);
  if (wordDoc.byteLength < 64) {
    return {
      validMagic: false,
      nFib: 0,
      encrypted: false,
      use1Table: false,
      lid: 0,
      fcMin: 0,
      fcMac: 0,
      ccpText: 0,
      fcClx: 0,
      lcbClx: 0,
    };
  }
  const wIdent = view.getUint16(0x00, true);
  const nFib = view.getUint16(0x02, true);
  const lid = view.getUint16(0x06, true);
  const flags = view.getUint16(0x0a, true);
  const encrypted = (flags & 0x0100) !== 0;
  const use1Table = (flags & 0x0200) !== 0;
  const fcMin = view.getUint32(0x18, true);
  const fcMac = view.getUint32(0x1c, true);

  let ccpText = 0;
  let fcClx = 0;
  let lcbClx = 0;

  // Word 97+ (nFib >= 0x00C1) 使用动态分段 FIB 结构
  if (nFib >= 0x00c0 && wordDoc.byteLength >= 0x01aa) {
    let pos = 32; // FibBase 固定 32 字节
    const csw = view.getUint16(pos, true);
    pos += 2 + csw * 2;
    if (pos + 2 <= wordDoc.byteLength) {
      const cslw = view.getUint16(pos, true);
      pos += 2;
      if (cslw >= 4 && pos + 16 <= wordDoc.byteLength) {
        // FibRgLw97: cbMac(0), reserved1(4), reserved2(8), ccpText(12)
        ccpText = view.getUint32(pos + 12, true);
      }
      pos += cslw * 4;
      if (pos + 2 <= wordDoc.byteLength) {
        const cbRgFcLcb = view.getUint16(pos, true);
        pos += 2;
        // 在 FibRgFcLcb97 中，fcClx 位于第 33 对 (offset 33 * 8 = 264 = 0x108)
        // 标准 Word 97 FIB 中 pos 恰好为 0x9A，0x9A + 0x108 = 0x1A2
        if (cbRgFcLcb > 33 && pos + 33 * 8 + 8 <= wordDoc.byteLength) {
          fcClx = view.getUint32(pos + 33 * 8, true);
          lcbClx = view.getUint32(pos + 33 * 8 + 4, true);
        }
      }
    }
    // 兜底校验标准 Word 97 固定偏移 0x01A2
    if (lcbClx === 0 && wordDoc.byteLength >= 0x01aa) {
      const fixedFc = view.getUint32(0x01a2, true);
      const fixedLcb = view.getUint32(0x01a6, true);
      if (fixedLcb > 0) {
        fcClx = fixedFc;
        lcbClx = fixedLcb;
      }
    }
    if (ccpText === 0 && wordDoc.byteLength >= 0x0050) {
      ccpText = view.getUint32(0x004c, true);
    }
  } else if (wordDoc.byteLength >= 0x0168) {
    // Word 6.0 / 95 (nFib < 0x00C0)：ccpText 位于 0x0034，fcClx 位于 0x0160
    ccpText = view.getUint32(0x0034, true);
    fcClx = view.getUint32(0x0160, true);
    lcbClx = view.getUint32(0x0164, true);
  }

  return {
    validMagic: wIdent === 0xa5ec || wIdent === 0xa5dc,
    nFib,
    encrypted,
    use1Table,
    lid,
    fcMin,
    fcMac,
    ccpText,
    fcClx,
    lcbClx,
  };
}

/**
 * 从 Table 流中的 `Clx` 结构解析 `Pcdt -> PlcPcd` Piece Table，按 Piece 还原完整正文字符串。
 */
function extractTextFromPieceTable(
  wordDoc: Uint8Array,
  tableStream: Uint8Array,
  fcClx: number,
  lcbClx: number,
  ccpText: number,
  isLegacyWord95: boolean,
  lid: number
): string | null {
  if (lcbClx <= 0 || fcClx >= tableStream.byteLength) return null;
  const clxEnd = Math.min(tableStream.byteLength, fcClx + lcbClx);
  const view = new DataView(
    tableStream.buffer,
    tableStream.byteOffset,
    tableStream.byteLength
  );

  let pos = fcClx;
  // 跳过零个或多个 Prc 记录 (clxt == 0x01)
  let guard = 0;
  while (pos < clxEnd && tableStream[pos] === 0x01 && guard < 4096) {
    guard++;
    if (pos + 3 > clxEnd) return null;
    const cbGrpprl = view.getUint16(pos + 1, true);
    pos += 3 + cbGrpprl;
  }

  if (pos >= clxEnd || tableStream[pos] !== 0x02) {
    return null;
  }
  if (pos + 5 > clxEnd) return null;

  const pcdtLen = view.getUint32(pos + 1, true);
  const plcStart = pos + 5;
  const plcEnd = Math.min(tableStream.byteLength, plcStart + pcdtLen);
  const availableBytes = plcEnd - plcStart;
  if (availableBytes < 16) return null;

  // PlcPcd: (n + 1) 个 4 字节 CP + n 个 8 字节 Pcd => 4*(n+1) + 8*n = 12*n + 4
  const pieceCount = Math.floor((availableBytes - 4) / 12);
  if (pieceCount <= 0) return null;

  const pcdArrayStart = plcStart + (pieceCount + 1) * 4;
  const isChineseLegacy =
    isLegacyWord95 && (lid === 0x0804 || lid === 0x0404 || lid === 0x0c04 || lid === 0x1004);

  const pieces: string[] = [];
  let totalChars = 0;

  for (let i = 0; i < pieceCount; i++) {
    const cpStart = view.getUint32(plcStart + i * 4, true);
    const cpEnd = view.getUint32(plcStart + (i + 1) * 4, true);
    if (cpEnd <= cpStart) continue;
    // 若已覆盖完整主正文 ccpText（防止页眉/页脚/批注/宏尾噪混入正文）
    if (ccpText > 0 && cpStart >= ccpText) {
      break;
    }
    const effectiveCpEnd = ccpText > 0 ? Math.min(cpEnd, ccpText) : cpEnd;
    const charLen = effectiveCpEnd - cpStart;
    if (charLen <= 0 || charLen > 5_000_000) continue;

    const pcdBase = pcdArrayStart + i * 8;
    if (pcdBase + 8 > tableStream.byteLength) break;
    // Pcd 结构: flags(2B) + fc(4B) + prm(2B)
    const fcRaw = view.getUint32(pcdBase + 2, true);
    const isCompressed = !isLegacyWord95 && (fcRaw & 0x40000000) !== 0;

    if (isCompressed) {
      const byteOffset = (fcRaw & 0x3fffffff) >>> 1;
      if (byteOffset < wordDoc.byteLength) {
        pieces.push(decodeCp1252Slice(wordDoc, byteOffset, charLen));
        totalChars += charLen;
      }
    } else if (isLegacyWord95) {
      const byteOffset = fcRaw & 0x3fffffff;
      if (byteOffset < wordDoc.byteLength) {
        const end = Math.min(wordDoc.byteLength, byteOffset + charLen);
        const slice = wordDoc.subarray(byteOffset, end);
        if (isChineseLegacy) {
          try {
            pieces.push(new TextDecoder("gb18030", { fatal: false }).decode(slice));
          } catch {
            pieces.push(decodeCp1252Slice(wordDoc, byteOffset, charLen));
          }
        } else {
          pieces.push(decodeCp1252Slice(wordDoc, byteOffset, charLen));
        }
        totalChars += charLen;
      }
    } else {
      const byteOffset = fcRaw & 0x3fffffff;
      if (byteOffset < wordDoc.byteLength) {
        pieces.push(decodeUtf16LeSlice(wordDoc, byteOffset, charLen));
        totalChars += charLen;
      }
    }
  }

  if (totalChars === 0) return null;
  return pieces.join("");
}

/**
 * 极老 Word 6.0/95 或无标准 Piece Table 的 `.doc` 安全回退：
 * 仅在 `WordDocument` 流的 `fcMin..fcMac` 正文区间内解码（绝不扫描 FAT / 图片 / 样式区），
 * 并对比 UTF-16LE 与 GB18030 可读度打分，杜绝输出满屏假汉字乱码。
 */
function extractLegacyRangeFallback(
  wordDoc: Uint8Array,
  fcMin: number,
  fcMac: number
): string | null {
  const start = Math.min(Math.max(fcMin, 0), wordDoc.byteLength);
  const end =
    fcMac > start && fcMac <= wordDoc.byteLength
      ? fcMac
      : Math.min(wordDoc.byteLength, start + 2 * 1024 * 1024);
  if (end - start < 4) return null;
  const slice = wordDoc.subarray(start, end);

  const scoreText = (s: string): number => {
    let good = 0;
    let bad = 0;
    for (let i = 0; i < Math.min(s.length, 4000); i++) {
      const c = s.charCodeAt(i);
      if (
        (c >= 0x4e00 && c <= 0x9fa5) ||
        (c >= 0x20 && c <= 0x7e) ||
        (c >= 0x3000 && c <= 0x303f) ||
        (c >= 0xff01 && c <= 0xff5e) ||
        c === 0x0d ||
        c === 0x0a ||
        c === 0x09
      ) {
        good += 1;
      } else if (c === 0xfffd || c > 0xa000 || (c < 0x20 && c !== 0x07 && c !== 0x0b)) {
        bad += 3;
      }
    }
    return good - bad;
  };

  let gbkCandidate = "";
  try {
    gbkCandidate = new TextDecoder("gb18030", { fatal: false }).decode(slice);
  } catch {
    gbkCandidate = decodeCp1252Slice(slice, 0, slice.byteLength);
  }
  const utf16Candidate = decodeUtf16LeSlice(slice, 0, Math.floor(slice.byteLength / 2));

  // 检查零字节比例判断是否为 UTF-16LE（纯英文 UTF-16LE 含大量 0x00，而 GB18030 很少 0x00）
  let zeroCount = 0;
  const sampleLen = Math.min(slice.byteLength, 1024);
  for (let i = 0; i < sampleLen; i++) {
    if (slice[i] === 0) zeroCount++;
  }
  const preferUtf16 =
    zeroCount > sampleLen * 0.15 || scoreText(utf16Candidate) > scoreText(gbkCandidate) + 40;
  const chosen = preferUtf16 ? utf16Candidate : gbkCandidate;
  return chosen.trim().length >= 2 ? chosen : null;
}

/**
 * 解析旧版 Word 97-2003 二进制 OLE2 `.doc` 文档为高可读性 HTML。
 */
export function parseOleWordDoc(bytes: Uint8Array): OleWordParseResult {
  const cfb = parseCfbContainer(bytes);
  if (!cfb) {
    return {
      html: "<p>该 .doc 文件不符合标准 OLE2 复合文档结构，无法直接解析。建议下载后使用 Office / WPS 打开或另存为 .docx。</p>",
      plainText: "",
      encrypted: false,
      warnings: ["未识别到有效的 OLE2 复合文档头"],
      method: "fallback",
    };
  }

  const wordDoc = cfb.getStream("WordDocument");
  if (!wordDoc || wordDoc.byteLength < 64) {
    return {
      html: "<p>该旧版 .doc 复合文档中缺少 WordDocument 主正文流，暂无法直接阅读。建议下载原文件查看。</p>",
      plainText: "",
      encrypted: false,
      warnings: ["缺少 WordDocument 流"],
      method: "fallback",
    };
  }

  const fib = parseWordFibMetadata(wordDoc);
  if (fib.encrypted) {
    return {
      html: "<p>该旧版 .doc 文档受密码加密保护，暂不支持直接在线解密阅读。请下载后使用 Office / WPS 解密或另存为 .docx 上传。</p>",
      plainText: "",
      encrypted: true,
      warnings: ["检测到 Word 97-2003 文档加密标志 (fEncrypted=1)"],
      method: "encrypted",
    };
  }

  const primaryTableName = fib.use1Table ? "1Table" : "0Table";
  const secondaryTableName = fib.use1Table ? "0Table" : "1Table";
  const tableStream = cfb.getStream(primaryTableName) ?? cfb.getStream(secondaryTableName);

  // 路径 1（标准主路径）：严格按 FIB + Clx/PlcPcd Piece Table 提取正文
  if (tableStream && fib.lcbClx > 0) {
    const rawText = extractTextFromPieceTable(
      wordDoc,
      tableStream,
      fib.fcClx,
      fib.lcbClx,
      fib.ccpText,
      fib.nFib < 0x00c0,
      fib.lid
    );
    if (rawText && rawText.trim().length > 0) {
      const cleaned = stripWordFieldCodes(rawText);
      const formatted = formatWordRawTextToHtml(cleaned);
      if (formatted.plainText.trim().length > 0) {
        return {
          html: formatted.html,
          plainText: formatted.plainText,
          encrypted: false,
          warnings: [
            "旧版 Word 97-2003 二进制 .doc 兼容阅读模式（已按 Piece Table 精准还原编码与表格）：点击上方「转为 .docx 编辑」即可完整编辑并保存",
          ],
          method: "piece-table",
        };
      }
    }
  }

  // 路径 2（极老 Word 6.0/95 安全区间回退）：仅读 WordDocument 流内 fcMin..fcMac
  const legacyRaw = extractLegacyRangeFallback(wordDoc, fib.fcMin, fib.fcMac);
  if (legacyRaw) {
    const cleaned = stripWordFieldCodes(legacyRaw);
    const formatted = formatWordRawTextToHtml(cleaned);
    if (formatted.plainText.trim().length > 0) {
      return {
        html: formatted.html,
        plainText: formatted.plainText,
        encrypted: false,
        warnings: [
          "旧版 Word 6.0/95 兼容模式：已从 WordDocument 正文区还原文本，点击上方「转为 .docx 编辑」可升级为现代格式",
        ],
        method: "legacy-fib-range",
      };
    }
  }

  return {
    html: "<p>该旧版 .doc 文件可能仅包含扫描图片或特殊嵌入对象，暂未提取到可读文本。建议下载原文件查看。</p>",
    plainText: "",
    encrypted: false,
    warnings: ["未能从 WordDocument 中提取到有效正文"],
    method: "fallback",
  };
}

/**
 * 从 OLE2 二进制 `.ppt` 提取幻灯片正文与内嵌图片（兼容 Word 97-2003 同期 PowerPoint 97-2003）。
 */
export function parseOlePptDoc(bytes: Uint8Array): OlePptParseResult {
  const cfb = parseCfbContainer(bytes);
  if (!cfb) {
    return { slides: [], warnings: ["非有效 OLE2 复合文档结构"] };
  }
  const pptStream = cfb.getStream("PowerPoint Document");
  if (!pptStream || pptStream.byteLength < 8) {
    return { slides: [], warnings: ["缺少 PowerPoint Document 数据流"] };
  }

  const view = new DataView(
    pptStream.buffer,
    pptStream.byteOffset,
    pptStream.byteLength
  );

  // 递归遍历 PowerPoint 记录树，按 Slide (0x03EE) 边界聚合文本原子
  const RT_SLIDE = 0x03ee;
  const RT_NOTES = 0x03f0;
  const RT_TEXT_CHARS_ATOM = 0x0fa0;
  const RT_TEXT_BYTES_ATOM = 0x0fa8;

  const slideTextsList: string[][] = [];
  let looseTexts: string[] = [];

  const collectTextInRange = (
    start: number,
    end: number,
    bucket: string[],
    depth: number
  ) => {
    if (depth > 16) return;
    let pos = start;
    while (pos + 8 <= end) {
      const verInst = view.getUint16(pos, true);
      const recVer = verInst & 0x000f;
      const recType = view.getUint16(pos + 2, true);
      const recLen = view.getUint32(pos + 4, true);
      const bodyStart = pos + 8;
      const bodyEnd = Math.min(end, bodyStart + recLen);

      if (recType === RT_NOTES) {
        pos = bodyEnd;
        continue;
      }

      if (recVer === 0x0f) {
        collectTextInRange(bodyStart, bodyEnd, bucket, depth + 1);
      } else if (recType === RT_TEXT_CHARS_ATOM && recLen >= 2) {
        const text = decodeUtf16LeSlice(pptStream, bodyStart, Math.floor((bodyEnd - bodyStart) / 2));
        for (const line of text.split(/[\r\n\x0b]+/)) {
          const t = line.trim();
          if (t) bucket.push(t);
        }
      } else if (recType === RT_TEXT_BYTES_ATOM && recLen >= 1) {
        const text = decodeCp1252Slice(pptStream, bodyStart, bodyEnd - bodyStart);
        for (const line of text.split(/[\r\n\x0b]+/)) {
          const t = line.trim();
          if (t) bucket.push(t);
        }
      }

      if (bodyEnd <= pos) break;
      pos = bodyEnd;
    }
  };

  const walkTop = (start: number, end: number, depth: number) => {
    if (depth > 12) return;
    let pos = start;
    while (pos + 8 <= end) {
      const verInst = view.getUint16(pos, true);
      const recVer = verInst & 0x000f;
      const recType = view.getUint16(pos + 2, true);
      const recLen = view.getUint32(pos + 4, true);
      const bodyStart = pos + 8;
      const bodyEnd = Math.min(end, bodyStart + recLen);

      if (recType === RT_SLIDE && recVer === 0x0f) {
        const bucket: string[] = [];
        collectTextInRange(bodyStart, bodyEnd, bucket, depth + 1);
        if (bucket.length > 0) {
          slideTextsList.push(bucket);
        }
      } else if (recType === RT_NOTES) {
        // 跳过备注容器，避免混入幻灯片正文
      } else if (recVer === 0x0f) {
        walkTop(bodyStart, bodyEnd, depth + 1);
      } else if (recType === RT_TEXT_CHARS_ATOM && recLen >= 2) {
        const text = decodeUtf16LeSlice(pptStream, bodyStart, Math.floor((bodyEnd - bodyStart) / 2));
        for (const line of text.split(/[\r\n\x0b]+/)) {
          const t = line.trim();
          if (t) looseTexts.push(t);
        }
      } else if (recType === RT_TEXT_BYTES_ATOM && recLen >= 1) {
        const text = decodeCp1252Slice(pptStream, bodyStart, bodyEnd - bodyStart);
        for (const line of text.split(/[\r\n\x0b]+/)) {
          const t = line.trim();
          if (t) looseTexts.push(t);
        }
      }

      if (bodyEnd <= pos) break;
      pos = bodyEnd;
    }
  };

  walkTop(0, pptStream.byteLength, 0);

  // 从 Pictures 流提取内嵌 PNG / JPEG 图片（按 OfficeArt BLIP 记录头）
  const extractedImages: { mime: string; bytes: Uint8Array }[] = [];
  const picStream = cfb.getStream("Pictures");
  if (picStream && picStream.byteLength > 25) {
    const pv = new DataView(picStream.buffer, picStream.byteOffset, picStream.byteLength);
    let pos = 0;
    while (pos + 8 <= picStream.byteLength && extractedImages.length < 48) {
      const verInst = pv.getUint16(pos, true);
      const recInst = verInst >>> 4;
      const recType = pv.getUint16(pos + 2, true);
      const recLen = pv.getUint32(pos + 4, true);
      const bodyStart = pos + 8;
      const bodyEnd = Math.min(picStream.byteLength, bodyStart + recLen);

      // OfficeArtBlipJPEG = 0xF01D / 0xF02A, OfficeArtBlipPNG = 0xF01E
      if (recType === 0xf01d || recType === 0xf02a || recType === 0xf01e) {
        const extraUid =
          recInst === 0x46b || recInst === 0x6e1 || recInst === 0x6e3 ? 33 : 17;
        const imgStart = bodyStart + extraUid;
        if (imgStart < bodyEnd) {
          const mime = recType === 0xf01e ? "image/png" : "image/jpeg";
          extractedImages.push({
            mime,
            bytes: picStream.slice(imgStart, bodyEnd),
          });
        }
      }
      if (bodyEnd <= pos) break;
      pos = bodyEnd;
    }
  }

  if (slideTextsList.length === 0 && looseTexts.length > 0) {
    // 若未划分 Slide 容器，按每 8 段分页展示
    for (let i = 0; i < looseTexts.length; i += 8) {
      slideTextsList.push(looseTexts.slice(i, i + 8));
    }
  }

  const slides: OlePptSlideExtract[] = slideTextsList.map((lines, idx) => ({
    index: idx + 1,
    title: lines[0] || `第 ${idx + 1} 页`,
    paragraphs: lines.slice(1),
    images: idx === 0 && extractedImages.length > 0 ? [] : [],
  }));

  // 将提取到的图片附加到末尾图库幻灯片（若有图片且未精准绑定坐标）
  if (extractedImages.length > 0) {
    if (slides.length === 0) {
      extractedImages.forEach((img, i) => {
        slides.push({
          index: i + 1,
          title: `幻灯片图片 ${i + 1}`,
          paragraphs: [],
          images: [img],
        });
      });
    } else {
      for (let i = 0; i < extractedImages.length; i++) {
        const target = slides[Math.min(i, slides.length - 1)];
        target.images.push(extractedImages[i]);
      }
    }
  }

  return {
    slides,
    warnings: [
      "旧版 PowerPoint 97-2003 (.ppt) 兼容预览模式：已提取各页正文与内嵌图片，完整排版可下载或转为 .pptx",
    ],
  };
}
