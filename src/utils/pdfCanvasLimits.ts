export function limitPdfCanvasPixelRatio(
  cssWidth: number,
  cssHeight: number,
  devicePixelRatio: number,
  mobile: boolean,
): number {
  const maxPixels = mobile ? 6_500_000 : 16_000_000;
  const sideLimitDpr = 4096 / Math.max(cssWidth, cssHeight, 1);
  const areaLimitDpr = Math.sqrt(maxPixels / Math.max(cssWidth * cssHeight, 1));
  return Math.min(devicePixelRatio, mobile ? 2 : 2.5, sideLimitDpr, areaLimitDpr);
}
