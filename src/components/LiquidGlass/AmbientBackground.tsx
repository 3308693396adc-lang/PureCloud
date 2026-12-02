/**
 * PureCloud 冰雾蓝紫微光光学环境底幕
 * - 严格遵守零 backdrop-filter 高斯模糊、零 SVG 滤镜重绘、零帧动画铁律
 * - 极清透的淡冰蓝 / 柔薰衣草紫 / 冰青雪白静态多层径向漫射光场，120Hz 零开销 GPU 合成
 * - 衬托前景高亮纯白圆角微晶卡片与深墨黑字体的通透层次感
 */
export function AmbientBackground() {
  return (
    <div
      aria-hidden="true"
      className="cg-canvas-bg pointer-events-none fixed inset-0 z-0 overflow-hidden"
    >
      {/* 左上至中上：极柔和淡薰衣草蓝紫漫射光晕 */}
      <div
        style={{
          background:
            "radial-gradient(68% 54% at 14% 12%, rgba(204, 206, 255, 0.48) 0%, rgba(214, 222, 255, 0.22) 44%, rgba(235, 241, 254, 0) 76%)",
        }}
        className="absolute inset-0"
      />
      {/* 右上与顶缘：清透冰川天蓝天光 */}
      <div
        style={{
          background:
            "radial-gradient(64% 48% at 88% 8%, rgba(186, 214, 255, 0.44) 0%, rgba(206, 226, 255, 0.18) 48%, rgba(235, 241, 254, 0) 78%)",
        }}
        className="absolute inset-0"
      />
      {/* 中下与右下：柔和冰青雪白柔光，保证底部阅读区明亮轻盈 */}
      <div
        style={{
          background:
            "radial-gradient(76% 58% at 72% 82%, rgba(204, 232, 255, 0.34) 0%, rgba(226, 238, 255, 0.14) 52%, rgba(244, 247, 253, 0) 80%)",
        }}
        className="absolute inset-0"
      />
      {/* 顶部中央极淡晨雾白，确保黑色状态栏图标与顶栏标题清晰通透 */}
      <div
        style={{
          background:
            "radial-gradient(62% 32% at 50% 0%, rgba(255, 255, 255, 0.56) 0%, rgba(255, 255, 255, 0) 100%)",
        }}
        className="absolute inset-x-0 top-0 h-[280px]"
      />
    </div>
  );
}
