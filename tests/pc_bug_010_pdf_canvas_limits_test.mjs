import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import ts from "typescript";

const source = fs.readFileSync(new URL("../src/utils/pdfCanvasLimits.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext } });
const { limitPdfCanvasPixelRatio } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

test("Android 平板放大 A4 PDF 时保持 650 万像素的画布上限", () => {
  const width = 3600;
  const height = width * Math.SQRT2;
  const dpr = limitPdfCanvasPixelRatio(width, height, 2, true);
  assert.ok(dpr > 0 && dpr < 0.75);
  assert.ok(Math.floor(width * dpr) * Math.floor(height * dpr) <= 6_500_000);
});

test("Windows 长页 PDF 限制画布边长，普通页面仍使用设备分辨率", () => {
  assert.equal(limitPdfCanvasPixelRatio(600, 848, 2, false), 2);
  const dpr = limitPdfCanvasPixelRatio(3600, 7200, 2, false);
  assert.ok(dpr > 0);
  assert.ok(Math.floor(7200 * dpr) <= 4096);
  assert.ok(Math.floor(3600 * dpr) * Math.floor(7200 * dpr) <= 16_000_000);
});
