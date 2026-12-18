/**
 * PC-BUG-009 综合回归测试：
 * 1. 旧版 Word 二进制 `.doc`（OLE2/CFB Piece Table 精确解析混合 CP1252 + 奇数偏移 UTF-16LE 中文、域代码剥离、表格还原、加密识别）；
 * 2. 旧版 `.ppt`（OLE2 PowerPoint Document 分页解析）与新版 `.pptx`（OOXML 主题色/文本框/表格/图片/备注真实解析）；
 * 3. Android YouTube 离线 `solver.js` 严格 Blink WebIDL 接收者校验沙盒（根治 `TypeError: Illegal invocation`）；
 * 4. Android IME 键盘避让、原生剪贴板 `readTextSafe()` 全覆盖、PDF 防白页/缩放拖拽/真全屏、压缩包前端接入与零 `backdrop-filter` 红线。
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import vm from "node:vm";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

// 支持 Node 原生直接导入带无扩展名相对路径的 .ts 模块
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (
      (specifier.startsWith("./") || specifier.startsWith("../")) &&
      !path.extname(specifier) &&
      context.parentURL?.startsWith("file:")
    ) {
      const parentDir = path.dirname(fileURLToPath(context.parentURL));
      const tsCandidate = path.join(parentDir, `${specifier}.ts`);
      if (fs.existsSync(tsCandidate)) {
        return { url: pathToFileURL(tsCandidate).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const oleDocMod = await import(
  pathToFileURL(path.join(repoRoot, "src", "utils", "oleDocParser.ts")).href
);
const { parseOleWordDoc, parseOlePptDoc, isOle2Header, parseCfbContainer } = oleDocMod;

/**
 * 构造严格符合 MS-CFB v3 规范（512B 扇区）的最小合法 OLE2 二进制容器。
 */
function buildStandardCfbV3(streams) {
  const SECTOR = 512;
  const ENDOFCHAIN = 0xfffffffe;
  const FREESECT = 0xffffffff;
  const FATSECT = 0xfffffffd;

  const streamMeta = streams.map((s) => ({
    name: s.name,
    bytes: s.bytes,
    sectors: Math.max(1, Math.ceil(Math.max(s.bytes.length, 4096) / SECTOR)),
  }));

  const fatSectorIdx = 0;
  const dirSectorIdx = 1;
  let nextSec = 2;
  for (const m of streamMeta) {
    m.startSector = nextSec;
    nextSec += m.sectors;
  }
  const totalSectors = nextSec;
  const buf = new Uint8Array(SECTOR * (1 + totalSectors));
  const dv = new DataView(buf.buffer);

  // Header
  buf.set([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1], 0);
  dv.setUint16(24, 0x003e, true);
  dv.setUint16(26, 0x0003, true); // CFB v3
  dv.setUint16(28, 0xfffe, true);
  dv.setUint16(30, 9, true); // 2^9 = 512
  dv.setUint16(32, 6, true); // mini sector = 64
  dv.setUint32(44, 1, true); // num FAT sectors
  dv.setUint32(48, dirSectorIdx, true); // first Dir sector
  dv.setUint32(56, 4096, true); // mini stream cutoff
  dv.setUint32(60, ENDOFCHAIN, true);
  dv.setUint32(64, 0, true);
  dv.setUint32(68, ENDOFCHAIN, true);
  dv.setUint32(72, 0, true);
  for (let i = 0; i < 109; i++) {
    dv.setUint32(76 + i * 4, i === 0 ? fatSectorIdx : FREESECT, true);
  }

  // FAT sector
  const fatBase = SECTOR * (1 + fatSectorIdx);
  for (let i = 0; i < 128; i++) {
    dv.setUint32(fatBase + i * 4, FREESECT, true);
  }
  dv.setUint32(fatBase + fatSectorIdx * 4, FATSECT, true);
  dv.setUint32(fatBase + dirSectorIdx * 4, ENDOFCHAIN, true);
  for (const m of streamMeta) {
    for (let k = 0; k < m.sectors; k++) {
      const cur = m.startSector + k;
      const nxt = k + 1 < m.sectors ? cur + 1 : ENDOFCHAIN;
      dv.setUint32(fatBase + cur * 4, nxt, true);
    }
  }

  // Directory entries (Root + up to 3 streams in one 512B sector)
  const dirBase = SECTOR * (1 + dirSectorIdx);
  const writeDirEntry = (idx, name, objType, startSec, size, childSid, leftSid, rightSid) => {
    const off = dirBase + idx * 128;
    for (let i = 0; i < name.length; i++) {
      dv.setUint16(off + i * 2, name.charCodeAt(i), true);
    }
    dv.setUint16(off + name.length * 2, 0, true);
    dv.setUint16(off + 64, (name.length + 1) * 2, true);
    buf[off + 66] = objType;
    buf[off + 67] = 1; // black
    dv.setUint32(off + 68, leftSid, true);
    dv.setUint32(off + 72, rightSid, true);
    dv.setUint32(off + 76, childSid, true);
    dv.setUint32(off + 116, startSec, true);
    dv.setUint32(off + 120, size, true);
  };

  writeDirEntry(0, "Root Entry", 5, ENDOFCHAIN, 0, streamMeta.length > 0 ? 1 : 0xffffffff, 0xffffffff, 0xffffffff);
  streamMeta.forEach((m, i) => {
    const entryId = i + 1;
    const rightId = i + 1 < streamMeta.length ? entryId + 1 : 0xffffffff;
    writeDirEntry(entryId, m.name, 2, m.startSector, m.bytes.length, 0xffffffff, 0xffffffff, rightId);
    buf.set(m.bytes, SECTOR * (1 + m.startSector));
  });

  return buf;
}

/**
 * 构造符合 MS-DOC (Word 97-2003) 规范的真实 `.doc`（含 FIB + 1Table Clx/PlcPcd 混合压缩英文与奇数偏移 UTF-16LE 中文）。
 */
function buildSyntheticMsWordDoc({ encrypted = false } = {}) {
  const wd = new Uint8Array(6144);
  const wdv = new DataView(wd.buffer);

  // Piece 1：奇数长度（23 字节）CP1252 压缩文本，含 CP1252 0x96 (–)
  const p1Ascii = "Course Outline - Adult\r";
  const p1Offset = 0x800; // 2048
  const p1Bytes = new Uint8Array(p1Ascii.length);
  for (let i = 0; i < p1Ascii.length; i++) {
    p1Bytes[i] = p1Ascii[i] === "-" ? 0x96 : p1Ascii.charCodeAt(i);
  }
  wd.set(p1Bytes, p1Offset);

  // Piece 2：刻意放在奇数偏移 0x800 + 23 = 0x817（2071）处的 UTF-16LE 中文 + 域代码 + 表格
  const p2Text =
    "成人护理学教学大纲\r" +
    "\x13 HYPERLINK \"https://example.com\" \x14点此查看大纲\x15\r" +
    "第一章\x07呼吸系统护理\x07\x07" +
    "第二章\x07循环系统护理\x07\x07";
  const p2Offset = p1Offset + p1Bytes.length; // 2071 (odd!)
  for (let i = 0; i < p2Text.length; i++) {
    wdv.setUint16(p2Offset + i * 2, p2Text.charCodeAt(i), true);
  }

  const totalChars = p1Bytes.length + p2Text.length;

  // Build Clx in 1Table: [0x02][lcb:u32][cp0,cp1,cp2][pcd0(8B), pcd1(8B)]
  const plcSize = 3 * 4 + 2 * 8;
  const clx = new Uint8Array(1 + 4 + plcSize);
  const cdv = new DataView(clx.buffer);
  clx[0] = 0x02;
  cdv.setUint32(1, plcSize, true);
  cdv.setUint32(5, 0, true);
  cdv.setUint32(9, p1Bytes.length, true);
  cdv.setUint32(13, totalChars, true);

  // PCD 0: compressed (bit 30 = 1), fc = (p1Offset * 2) | 0x40000000
  const pcd0Base = 17;
  cdv.setUint32(pcd0Base + 2, ((p1Offset * 2) | 0x40000000) >>> 0, true);
  // PCD 1: UTF-16LE (bit 30 = 0), fc = p2Offset (odd byte offset!)
  const pcd1Base = 25;
  cdv.setUint32(pcd1Base + 2, p2Offset >>> 0, true);

  const table1 = new Uint8Array(4096);
  const fcClx = 128;
  table1.set(clx, fcClx);

  // FIB header
  wdv.setUint16(0, 0xa5ec, true); // wIdent
  wdv.setUint16(2, 0x00c1, true); // nFib (Word 97+)
  let flags = 0x0200; // fWhichTblStm = 1 -> "1Table"
  if (encrypted) flags |= 0x0100; // fEncrypted = 1
  wdv.setUint16(10, flags, true);
  wdv.setUint32(76, totalChars, true); // ccpText
  wdv.setUint32(418, fcClx, true); // fcClx
  wdv.setUint32(422, clx.length, true); // lcbClx

  return buildStandardCfbV3([
    { name: "WordDocument", bytes: wd },
    { name: "1Table", bytes: table1 },
  ]);
}

/**
 * 构造符合 MS-PPT 二进制记录容器树结构的最小合法 `.ppt`（含 2 个 Slide 容器 0x03EE + TextCharsAtom 中文 + TextBytesAtom 英文）。
 */
function buildSyntheticMsPptDoc() {
  const concat = (arrs) => {
    const total = arrs.reduce((s, a) => s + a.length, 0);
    const out = new Uint8Array(total);
    let p = 0;
    for (const a of arrs) {
      out.set(a, p);
      p += a.length;
    }
    return out;
  };
  const makeRec = (recVerInst, recType, payload) => {
    const hdr = new Uint8Array(8);
    const dv = new DataView(hdr.buffer);
    dv.setUint16(0, recVerInst, true);
    dv.setUint16(2, recType, true);
    dv.setUint32(4, payload.length, true);
    return concat([hdr, payload]);
  };
  const utf16 = (str) => {
    const out = new Uint8Array(str.length * 2);
    const dv = new DataView(out.buffer);
    for (let i = 0; i < str.length; i++) dv.setUint16(i * 2, str.charCodeAt(i), true);
    return out;
  };
  const latin1 = (str) => Uint8Array.from([...str].map((c) => c.charCodeAt(0) & 0xff));

  const slide1Body = concat([
    makeRec(0x0000, 0x0fa0, utf16("成人护理学总论")),
    makeRec(0x0000, 0x0fa8, latin1("Chapter 1 Overview")),
  ]);
  const slide2Body = concat([
    makeRec(0x0000, 0x0fa0, utf16("循环系统常见疾病护理")),
  ]);
  const allSlides = concat([
    makeRec(0x000f, 0x03ee, slide1Body),
    makeRec(0x000f, 0x03ee, slide2Body),
  ]);

  const pptStream = new Uint8Array(Math.max(4096, allSlides.length));
  pptStream.set(allSlides, 0);
  return buildStandardCfbV3([{ name: "PowerPoint Document", bytes: pptStream }]);
}

/**
 * 轻量纯 JS XML DOMParser（覆盖 pptCodec.ts 使用的全部只读 DOM 接口，零外部依赖）。
 */
function createMinimalXmlDomParser() {
  const decodeXml = (s) =>
    s
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, '"')
      .replace(/&apos;/g, "'")
      .replace(/&amp;/g, "&");

  class XmlEl {
    constructor(tagName, attrs) {
      this.nodeType = 1;
      this.tagName = tagName;
      this.localName = tagName.includes(":") ? tagName.split(":").pop() : tagName;
      this.attributes = attrs;
      this.childNodes = [];
    }
    get textContent() {
      return this.childNodes.map((c) => (c.nodeType === 3 ? c.data : c.textContent)).join("");
    }
    getAttribute(name) {
      const hit = this.attributes.find((a) => a.name === name);
      return hit ? hit.value : null;
    }
    getElementsByTagName(name) {
      const res = [];
      const walk = (el) => {
        for (const c of el.childNodes) {
          if (c.nodeType === 1) {
            if (c.tagName === name || name === "*") res.push(c);
            walk(c);
          }
        }
      };
      walk(this);
      return res;
    }
    getElementsByTagNameNS(_ns, localName) {
      const res = [];
      const walk = (el) => {
        for (const c of el.childNodes) {
          if (c.nodeType === 1) {
            if (c.localName === localName || localName === "*") res.push(c);
            walk(c);
          }
        }
      };
      walk(this);
      return res;
    }
  }

  return class MinimalDOMParser {
    parseFromString(xml) {
      const root = new XmlEl("#document", []);
      const stack = [root];
      const cleaned = xml.replace(/<\?[\s\S]*?\?>/g, "").replace(/<!--[\s\S]*?-->/g, "");
      const tokenRe = /<(\/)?([A-Za-z_][\w:.-]*)([^>]*?)(\/)?>|([^<]+)/g;
      let m;
      while ((m = tokenRe.exec(cleaned)) !== null) {
        if (m[5] !== undefined) {
          stack[stack.length - 1].childNodes.push({ nodeType: 3, data: decodeXml(m[5]) });
        } else if (m[1]) {
          if (stack.length > 1) stack.pop();
        } else {
          const tag = m[2];
          const attrStr = m[3] || "";
          const selfClose = Boolean(m[4]);
          const attrs = [];
          const attrRe = /([A-Za-z_][\w:.-]*)\s*=\s*"([^"]*)"/g;
          let am;
          while ((am = attrRe.exec(attrStr)) !== null) {
            const name = am[1];
            const localName = name.includes(":") ? name.split(":").pop() : name;
            attrs.push({ name, localName, value: decodeXml(am[2]) });
          }
          const el = new XmlEl(tag, attrs);
          stack[stack.length - 1].childNodes.push(el);
          if (!selfClose) stack.push(el);
        }
      }
      return {
        documentElement: root.childNodes.find((c) => c.nodeType === 1) || null,
        getElementsByTagName: (name) => root.getElementsByTagName(name),
        getElementsByTagNameNS: (ns, local) => root.getElementsByTagNameNS(ns, local),
      };
    }
  };
}

test("1. 旧版 Word 二进制 .doc：OLE2 Piece Table 精确还原中英文、域代码与表格且零乱码", () => {
  const docBytes = buildSyntheticMsWordDoc({ encrypted: false });
  assert.equal(isOle2Header(docBytes), true);

  const cfb = parseCfbContainer(docBytes);
  assert.ok(cfb, "CFB 容器应成功解析");
  assert.ok(cfb.getStream("WordDocument"), "应包含 WordDocument 流");
  assert.ok(cfb.getStream("1Table"), "应包含 1Table 流");

  const parsed = parseOleWordDoc(docBytes);
  assert.equal(parsed.encrypted, false);
  assert.equal(parsed.method, "piece-table", "应命中标准 Piece Table 解析路径");
  assert.ok(
    parsed.plainText.includes("Course Outline \u2013 Adult"),
    `CP1252 压缩英文与 0x96 短破折号应精准还原: ${parsed.plainText}`
  );
  assert.ok(
    parsed.plainText.includes("成人护理学教学大纲"),
    `奇数偏移 UTF-16LE 中文必须完整还原不乱码: ${parsed.plainText}`
  );
  assert.ok(
    parsed.plainText.includes("点此查看大纲"),
    "Word 域代码可见结果应保留"
  );
  assert.ok(
    !parsed.plainText.includes("HYPERLINK"),
    "Word 域代码指令头必须被剥离"
  );
  assert.ok(parsed.html.includes("<table>") && parsed.html.includes("<th>呼吸系统护理</th>"));
  assert.ok(parsed.html.includes("<td>循环系统护理</td>"));

  // 加密 .doc 识别
  const encBytes = buildSyntheticMsWordDoc({ encrypted: true });
  const encRes = parseOleWordDoc(encBytes);
  assert.equal(encRes.encrypted, true);
  assert.equal(encRes.method, "encrypted");
  assert.ok(encRes.html.includes("密码加密保护"));
});

test("2. 旧版 .ppt 与新版 .pptx 在线解析（主题色、文本框、表格、内嵌 PNG 图片与备注）", async () => {
  // 2a. 旧版 OLE2 .ppt
  const legacyPptBytes = buildSyntheticMsPptDoc();
  const legacyRes = parseOlePptDoc(legacyPptBytes);
  assert.equal(legacyRes.slides.length, 2, "旧版 .ppt 应正确拆出 2 页幻灯片");
  assert.equal(legacyRes.slides[0].title, "成人护理学总论");
  assert.ok(legacyRes.slides[0].paragraphs.includes("Chapter 1 Overview"));
  assert.equal(legacyRes.slides[1].title, "循环系统常见疾病护理");

  // 2b. 新版 OOXML .pptx（注入纯 JS DOMParser + Blob URL 钩子测试真实 pptCodec.ts）
  const prevDomParser = globalThis.DOMParser;
  const prevCreateUrl = URL.createObjectURL;
  const prevRevokeUrl = URL.revokeObjectURL;
  const createdUrls = [];
  const revokedUrls = [];
  globalThis.DOMParser = createMinimalXmlDomParser();
  URL.createObjectURL = () => {
    const u = `blob:pc-bug-009-test-${createdUrls.length + 1}`;
    createdUrls.push(u);
    return u;
  };
  URL.revokeObjectURL = (u) => {
    revokedUrls.push(u);
  };

  try {
    const JSZip = (await import("jszip")).default;
    const pptCodec = await import(
      pathToFileURL(path.join(repoRoot, "src", "utils", "pptCodec.ts")).href
    );
    const zip = new JSZip();

    zip.file(
      "ppt/presentation.xml",
      `<?xml version="1.0" encoding="UTF-8"?>
      <p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                      xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
        <p:sldSz cx="12192000" cy="6858000"/>
      </p:presentation>`
    );
    zip.file(
      "ppt/_rels/presentation.xml.rels",
      `<?xml version="1.0" encoding="UTF-8"?>
      <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
      </Relationships>`
    );
    zip.file(
      "ppt/theme/theme1.xml",
      `<?xml version="1.0" encoding="UTF-8"?>
      <a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <a:themeElements><a:clrScheme name="Pure">
          <a:accent1><a:srgbClr val="1D4ED8"/></a:accent1>
          <a:lt1><a:srgbClr val="FFFBEB"/></a:lt1>
        </a:clrScheme></a:themeElements>
      </a:theme>`
    );
    zip.file(
      "ppt/slides/slide1.xml",
      `<?xml version="1.0" encoding="UTF-8"?>
      <p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
             xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
             xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <p:cSld>
          <p:bg><p:bgPr><a:solidFill><a:schemeClr val="lt1"/></a:solidFill></p:bgPr></p:bg>
          <p:spTree>
            <p:sp>
              <p:spPr><a:xfrm><a:off x="609600" y="342900"/><a:ext cx="10972800" cy="1200000"/></a:xfrm></p:spPr>
              <p:txBody>
                <a:p><a:r><a:rPr b="1" sz="3200"><a:solidFill><a:schemeClr val="accent1"/></a:solidFill></a:rPr><a:t>高丽-成人护理学总论</a:t></a:r></a:p>
              </p:txBody>
            </p:sp>
            <p:pic>
              <p:blipFill><a:blip r:embed="rIdImg1"/></p:blipFill>
              <p:spPr><a:xfrm><a:off x="609600" y="1800000"/><a:ext cx="3600000" cy="2400000"/></a:xfrm></p:spPr>
            </p:pic>
            <p:graphicFrame>
              <p:xfrm><a:off x="4600000" y="1800000"/><a:ext cx="6800000" cy="2400000"/></p:xfrm>
              <a:graphic><a:graphicData><a:tbl>
                <a:tblGrid><a:gridCol w="3400000"/><a:gridCol w="3400000"/></a:tblGrid>
                <a:tr h="1200000">
                  <a:tc><a:txBody><a:p><a:r><a:t>模块</a:t></a:r></a:p></a:txBody></a:tc>
                  <a:tc><a:txBody><a:p><a:r><a:t>学时</a:t></a:r></a:p></a:txBody></a:tc>
                </a:tr>
                <a:tr h="1200000">
                  <a:tc><a:txBody><a:p><a:r><a:t>临床实践</a:t></a:r></a:p></a:txBody></a:tc>
                  <a:tc><a:txBody><a:p><a:r><a:t>32学时</a:t></a:r></a:p></a:txBody></a:tc>
                </a:tr>
              </a:tbl></a:graphicData></a:graphic>
            </p:graphicFrame>
          </p:spTree>
        </p:cSld>
      </p:sld>`
    );
    zip.file(
      "ppt/slides/_rels/slide1.xml.rels",
      `<?xml version="1.0" encoding="UTF-8"?>
      <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/>
        <Relationship Id="rIdNote1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
      </Relationships>`
    );
    zip.file("ppt/media/image1.png", new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    zip.file(
      "ppt/notesSlides/notesSlide1.xml",
      `<?xml version="1.0" encoding="UTF-8"?>
      <p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
               xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>授课提示：重点讲解评估流程</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld>
      </p:notes>`
    );

    const pptxBytes = await zip.generateAsync({ type: "uint8array" });
    const pres = await pptCodec.parsePresentationBytes(pptxBytes, "高丽-成人护理学总论.pptx");

    assert.equal(pres.format, "pptx");
    assert.equal(pres.slides.length, 1);
    assert.equal(Math.round(pres.slideWidthPt), 960);
    assert.equal(Math.round(pres.slideHeightPt), 540);
    const s1 = pres.slides[0];
    assert.equal(s1.title, "高丽-成人护理学总论");
    assert.equal(s1.backgroundColor.toUpperCase(), "#FFFBEB");
    assert.ok(s1.notes.includes("重点讲解评估流程"));

    const shapeEl = s1.elements.find((e) => e.kind === "shape");
    const imgEl = s1.elements.find((e) => e.kind === "image");
    const tblEl = s1.elements.find((e) => e.kind === "table");
    assert.ok(shapeEl, "应解析出标题文本框");
    assert.equal(shapeEl.paragraphs?.[0]?.runs?.[0]?.color?.toUpperCase(), "#1D4ED8");
    assert.ok(imgEl && imgEl.imageUrl === createdUrls[0], "应解析出内嵌图片 Blob URL");
    assert.ok(tblEl && tblEl.table?.rows.length === 2, "应解析出 2 行表格");
    assert.equal(tblEl.table.rows[1][1].paragraphs[0].runs[0].text, "32学时");

    pres.revokeObjectUrls();
    assert.deepEqual(revokedUrls, createdUrls, "关闭预览必须释放全部图片 Blob URL");
  } finally {
    globalThis.DOMParser = prevDomParser;
    URL.createObjectURL = prevCreateUrl;
    URL.revokeObjectURL = prevRevokeUrl;
  }
});

test("3. Android YouTube solver.js 在严格 Blink WebIDL 接收者校验下零 Illegal invocation", () => {
  const assetsDir = path.join(
    repoRoot,
    "src-tauri",
    "gen",
    "android",
    "app",
    "src",
    "main",
    "assets",
    "yt_ejs"
  );
  const libCode = fs.readFileSync(path.join(assetsDir, "lib.min.js"), "utf8");
  const coreCode = fs.readFileSync(path.join(assetsDir, "core.min.js"), "utf8");
  const solverCode = fs.readFileSync(path.join(assetsDir, "solver.js"), "utf8");

  let navigated = false;
  const webviewEnv = {
    URL,
    URLSearchParams,
    console,
    document: {},
    navigator: { userAgent: "AndroidWebView-Blink-Strict" },
    XMLHttpRequest: function MockXhr() {},
  };
  webviewEnv.window = webviewEnv;
  webviewEnv.self = webviewEnv;
  webviewEnv.globalThis = webviewEnv;

  // 严格复现 Blink WebIDL 非真实 Window GlobalProxy receiver 必抛 TypeError: Illegal invocation
  let vmGlobal = null;
  webviewEnv.atob = function strictAtob(s) {
    if (this !== vmGlobal && this !== undefined) {
      throw new TypeError("Illegal invocation");
    }
    return Buffer.from(String(s), "base64").toString("binary");
  };
  webviewEnv.btoa = function strictBtoa(s) {
    if (this !== vmGlobal && this !== undefined) {
      throw new TypeError("Illegal invocation");
    }
    return Buffer.from(String(s), "binary").toString("base64");
  };
  webviewEnv.setTimeout = function strictSetTimeout(fn, ms) {
    if (this !== vmGlobal && this !== undefined) {
      throw new TypeError("Illegal invocation");
    }
    return setTimeout(fn, ms);
  };
  webviewEnv.clearTimeout = function strictClearTimeout(id) {
    if (this !== vmGlobal && this !== undefined) {
      throw new TypeError("Illegal invocation");
    }
    return clearTimeout(id);
  };
  Object.defineProperty(webviewEnv, "location", {
    get() {
      return { href: "http://127.0.0.1:45123/index.html" };
    },
    set(v) {
      navigated = true;
      throw new Error(`FORBIDDEN_NAV:${v}`);
    },
    configurable: false,
  });

  const ctx = vm.createContext(webviewEnv);
  vmGlobal = vm.runInContext("globalThis", ctx);
  // 反向验证：旧版 Object.create(globalThis) 方案在该严格 Blink 环境下确实会触发 TypeError: Illegal invocation
  assert.throws(
    () => vm.runInContext("Object.create(globalThis).btoa('ok')", ctx),
    /Illegal invocation/,
    "对照断言：Object.create(globalThis) 在严格 Blink WebIDL 下应必抛 Illegal invocation"
  );
  vm.runInContext(libCode, ctx);
  vm.runInContext(solverCode, ctx);

  // 严格模拟 yt-dlp-ejs core.min.js 通过 SandboxedFunction("_result", preprocessedCode) 执行 player_js 的全链路，
  // 直接覆盖 solver.js 中 Proxy WebIDL 自动绑定 (window.atob/self.btoa/globalThis.setTimeout) 与 fakeLoc 沙盒隔离
  const syntheticCore = `
    var jsc = {
      default: function(req) {
        var holder = {};
        var runner = new Function("_result", req.player);
        runner(holder);
        var res = [];
        if (req.requests) {
          req.requests.forEach(function(item) {
            var map = {};
            item.challenges.forEach(function(ch) {
              map[ch] = item.type === "n" ? holder.n(ch) : holder.sig(ch);
            });
            res.push({ type: "result", data: map });
          });
        }
        return { type: "result", responses: res };
      }
    };
  `;

  const playerCodeUsingStrictWebIdl = `
    var b64 = window.btoa("ok");
    var back = self.atob(b64);
    var tid = globalThis.setTimeout(function(){}, 10000);
    window.clearTimeout(tid);
    if (back !== "ok") throw new Error("window.atob/self.btoa mismatch");
    if (!String(location.href).includes("youtube.com")) {
      throw new Error("sandbox fake youtube location missing: " + location.href);
    }
    // 故意尝试劫持 location，确认只改沙盒 fakeLoc 而不触发真实 WebView 跳转
    location.href = "https://should-never-navigate.invalid/";
    _result.n = function(v) { return "SOLVED_N_" + v; };
    _result.sig = function(v) { return "SOLVED_SIG_" + v; };
  `;

  const solver = ctx.__cgCreateYoutubeSolver(ctx.lib, syntheticCore);
  const solved = solver.solve({
    player_id: "blink_strict_test_v1",
    player_js: playerCodeUsingStrictWebIdl,
    n: ["abc123"],
    sig: ["xyz789"],
  });

  assert.equal(navigated, false, "解算过程严禁触发真实 WebView 导航");
  assert.equal(solved.ok, true, `Blink 严格 WebIDL 校验下应解算成功: ${JSON.stringify(solved)}`);
  assert.equal(solved.n.abc123, "SOLVED_N_abc123");
  assert.equal(solved.sig.xyz789, "SOLVED_SIG_xyz789");

  // 同时确认生产 core.min.js 完整可实例化
  const prodSolver = ctx.__cgCreateYoutubeSolver(ctx.lib, coreCode);
  const miss = prodSolver.solve({ player_id: "cache_miss_check", n: ["n1"] });
  assert.equal(miss.need_player_js, true);
});

test("4. Android IME 避让、原生剪贴板全覆盖、双写目录、PDF/PPT/压缩包前端接入与零 backdrop-filter 红线", () => {
  const read = (...parts) => fs.readFileSync(path.join(repoRoot, ...parts), "utf8");

  // 4a. Android IME & 剪贴板原生桥接
  const manifest = read("src-tauri", "gen", "android", "app", "src", "main", "AndroidManifest.xml");
  assert.ok(manifest.includes('android:windowSoftInputMode="adjustResize"'));

  const mainKt = read(
    "src-tauri",
    "gen",
    "android",
    "app",
    "src",
    "main",
    "java",
    "com",
    "cloudglass",
    "app",
    "MainActivity.kt"
  );
  assert.ok(mainKt.includes("WindowInsetsCompat.Type.ime()"), "MainActivity 必须合并 IME WindowInsets");
  assert.ok(mainKt.includes("fun readFromClipboard(): String?"), "MainActivity 必须暴露原生剪贴板读取桥接");
  assert.ok(mainKt.includes("fun setImmersiveFullscreen("), "MainActivity 必须暴露原生沉浸全屏切换桥接");
  assert.ok(mainKt.includes("resolveSharedOpenListDirs"), "MainActivity 必须双写共享 OpenList 目录");

  const solverKt = read(
    "src-tauri",
    "gen",
    "android",
    "app",
    "src",
    "main",
    "java",
    "com",
    "cloudglass",
    "app",
    "YoutubeChallengeSolverServer.kt"
  );
  assert.ok(
    solverKt.includes("loadUrl(session.assets.pageUrl)") &&
    solverKt.includes("blockNetworkLoads = true"),
    "离屏 WebView 直接加载 APK 内置页面，启动过程独立于系统代理"
  );

  const indexHtml = read("index.html");
  assert.ok(indexHtml.includes("interactive-widget=resizes-content"));

  // 4b. 全仓 src/ 除 external.ts 外严禁直接调用 navigator.clipboard.readText（防止 Android WebView 粘贴失效）
  const externalTs = read("src", "utils", "external.ts");
  assert.ok(externalTs.includes("export async function readTextSafe("));
  const walkTs = (dir, out = []) => {
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, ent.name);
      if (ent.isDirectory()) walkTs(full, out);
      else if (/\.(ts|tsx)$/.test(ent.name)) out.push(full);
    }
    return out;
  };
  const srcFiles = walkTs(path.join(repoRoot, "src"));
  for (const file of srcFiles) {
    const rel = path.relative(repoRoot, file).replace(/\\/g, "/");
    const content = fs.readFileSync(file, "utf8");
    if (rel !== "src/utils/external.ts") {
      assert.ok(
        !content.includes("navigator.clipboard.readText"),
        `${rel} 不得直接调用 navigator.clipboard.readText，应统一走 readTextSafe()`
      );
    }
    assert.ok(
      !/backdrop-filter\s*:\s*blur|backdrop-blur-/i.test(content),
      `${rel} 严禁引入 backdrop-filter 模糊红线`
    );
  }

  // 4c. PDF 渲染防白页/缩放拖拽/全屏 + PPT + 压缩包入口完备
  const pdfViewer = read("src", "components", "Preview", "PdfPreviewViewer.tsx");
  const pdfCanvasLimits = read("src", "utils", "pdfCanvasLimits.ts");
  assert.ok(pdfViewer.includes("prevRender.cancel") && pdfViewer.includes("await prevRender.promise"));
  assert.ok(
    pdfViewer.includes("limitPdfCanvasPixelRatio(") &&
    pdfCanvasLimits.includes("maxPixels") && pdfCanvasLimits.includes("areaLimitDpr")
  );
  assert.ok(pdfViewer.includes("onToggleFullscreen"));

  const pptViewer = read("src", "components", "Preview", "PptPreviewViewer.tsx");
  assert.ok(pptViewer.includes("parsePresentationBytes"));
  assert.ok(pptViewer.includes("onToggleFullscreen"));

  const archiveViewer = read("src", "components", "Preview", "ArchivePreviewViewer.tsx");
  assert.ok(archiveViewer.includes("archive_inspect_entries"));
  assert.ok(archiveViewer.includes("archive_preview_entry"));
  assert.ok(archiveViewer.includes("archive_extract_to_cloud"));

  const modalTsx = read("src", "components", "Preview", "MediaPreviewModal.tsx");
  assert.ok(modalTsx.includes("PptPreviewViewer"));
  assert.ok(modalTsx.includes("ArchivePreviewViewer"));
  assert.ok(modalTsx.includes("setAndroidImmersiveFullscreen"));
});
