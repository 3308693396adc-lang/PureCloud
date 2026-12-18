/**
 * PureCloud 光学环境底幕（严格对齐 PURE_SERIES_THEME_AND_APPEARANCE_SPEC.md §4.7）
 * - 三层极光光晕直接由 `:root` CSS 变量（--cg-aurora-a/b/c-bg）驱动，随 6 预设色与自定义色单帧瞬切
 * - 零高斯模糊、零 SVG 滤镜重绘、零帧动画、零 React 额外重渲染，120Hz~260Hz 零开销 GPU 合成
 */
export function AmbientBackground() {
  return (
    <div
      aria-hidden="true"
      data-testid="ambient-background"
      className="cg-canvas-bg pointer-events-none fixed inset-0 z-0 overflow-hidden"
    >
      {/* 层 A：左上主光晕（跟随主题主色相 H） */}
      <div
        data-aurora-layer="a"
        style={{ background: "var(--cg-aurora-a-bg)" }}
        className="absolute inset-0"
      />
      {/* 层 B：右上邻近副光晕（跟随 H + 26°） */}
      <div
        data-aurora-layer="b"
        style={{ background: "var(--cg-aurora-b-bg)" }}
        className="absolute inset-0"
      />
      {/* 层 C：中下水润环境光（跟随 H - 24°） */}
      <div
        data-aurora-layer="c"
        style={{ background: "var(--cg-aurora-c-bg)" }}
        className="absolute inset-0"
      />
    </div>
  );
}
