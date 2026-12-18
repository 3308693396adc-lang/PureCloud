import type { Rect } from "../model";

export function rotate(rect: Rect, angle: number): Rect {
  let [x, y, w, h] = rect;
  for (let turn = 0; turn < (((angle % 360) + 360) % 360) / 90; turn++) {
    [x, y, w, h] = [Math.max(0, 1 - y - h), x, h, w];
  }
  return [x, y, w, h];
}

export function clip(page: DOMRect, selection: DOMRect): Rect | null {
  const x = Math.max(selection.left, page.left);
  const y = Math.max(selection.top, page.top);
  const w = Math.min(selection.right, page.right) - x;
  const h = Math.min(selection.bottom, page.bottom) - y;
  if (w < 1 || h < 1 || !page.width || !page.height) return null;
  return [
    (x - page.left) / page.width,
    (y - page.top) / page.height,
    w / page.width,
    h / page.height,
  ];
}
