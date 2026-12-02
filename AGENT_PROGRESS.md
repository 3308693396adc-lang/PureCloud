# PureCloud 任务进度与接力清单 (AGENT_PROGRESS)

> 更新时间：2026-11-27 13:44
> 当前版本：**v0.5.15**（Windows + Android 双端均已发布归档，Android `versionCode=5015`）
> 当前状态：**全部待办已完成**

---

## 一、 本轮已完成任务（v0.5.15 桌面端设备入口分端精简 + 桌面视频秒开与拖拽彻底修复）

1. **按平台区分设备入口（桌面 `.exe` 仅保留「本地」，Android `.apk` 保留「本地」与「电脑」）**
   - [DesktopSidebar.tsx](file:///f:/Pure%20series/PureCloud/src/components/Layout/DesktopSidebar.tsx)、[RightNavDrawer.tsx](file:///f:/Pure%20series/PureCloud/src/components/Layout/RightNavDrawer.tsx)、[App.tsx](file:///f:/Pure%20series/PureCloud/src/App.tsx)：桌面端隐藏侧边栏及抽屉中的「电脑」入口，仅保留「本地」（桌面端使用磁盘图标，移动端保留手机图标）；桌面端路由兜底重定向 `/computer` 至 `/local`。
   - [DevicesSettingsSection.tsx](file:///f:/Pure%20series/PureCloud/src/components/Settings/DevicesSettingsSection.tsx)、[DriveMountDrawer.tsx](file:///f:/Pure%20series/PureCloud/src/components/Drives/DriveMountDrawer.tsx)：桌面端「设置 → 设备」隐藏「连接电脑（Tailscale 远程访问）」板块且不再请求内嵌 Tailscale 状态，保留「本地文件」与「共享此电脑给手机」。
2. **定位并根治桌面端视频（1.9GB 1080P MKV 等）黑屏一直缓冲打不开的 3 大真因**
   - **真因 1（Chromium MKV 音频轨 Seek 线性退化）**：实机 CDP 与 `Cues` 头分析实锤，大多数 `.mkv` 仅索引视频轨，Chromium 默认按音频轨执行 `av_seek_frame` 退化为从头线性扫几百 MB 导致断点续播黑屏转圈。重构 [media_gateway.rs](file:///f:/Pure%20series/PureCloud/src-tauri/src/media_gateway.rs)：桌面端非原生容器（`.mkv` 等）0ms 走本地无损转封流 `/cg-media/ffmpeg-compat`，结合 `ffprobe` 探测（~212ms + 600s 缓存）智能判定 H.264 8-bit 零转码 `-c:v copy`、AAC ≤ 2ch `-c:a copy`（AC3/DTS/HEVC 实时转码），按视频轨精准 `-ss` 输出 fragmented MP4（`frag_keyframe+empty_moov+default_base_moof`）。
   - **真因 2（前端二次 `v.load()` 打断起播）**：[VideoPlayerView.tsx](file:///f:/Pure%20series/PureCloud/src/components/Preview/VideoPlayerView.tsx) 将 `tryFallbackToNextWorkingSource` 收入 Ref，消除后台加载清晰度列表触发 `setPlayMeta` 后意外二次 `v.load()` 抛出 `AbortError` 的问题；新增本地转封流全局时间轴映射、缓冲区内 0ms 瞬跳 + 缓冲区外松手 `&start=` 秒拖、9 秒首帧卡死自愈。
   - **真因 3（立体环绕 `AudioContext` 挂起死锁）**：在 [lib.rs](file:///f:/Pure%20series/PureCloud/src-tauri/src/lib.rs) 为 Windows WebView2 注入 `--autoplay-policy=no-user-gesture-required`，并在前端播放时主动 `ctx.resume()`。
3. **验证、归档与桌面直接安装**
   - `pnpm typecheck`、`pnpm build`、73 项 Rust 单元测试 0 警告全部通过。
   - 已完成 Windows + Android 双端 `v0.5.15` 编译归档，并按用户要求导入 `F:\Pure series\Release\cloud\`：
     - Windows 便携版：`F:\Pure series\Release\cloud\PureCloud-v0.5.15-win64.exe`（同步归档至 `F:\Pure series\PureCloud\Release\versions\v0.5.15\`、`Release\PureCloud.exe` 及桌面 `C:\Users\33086\Desktop\PureCloud.exe`，27.49 MB / 28,829,184 B，`SHA256: 910FC9BDE107F4EE...`）
     - Android arm64 APK：`F:\Pure series\Release\cloud\PureCloud-v0.5.15-android-arm64.apk`（同步归档至 `F:\Pure series\PureCloud\Release\versions\v0.5.15\`、`Release\PureCloud-android-arm64.apk` 及挂载云盘 `G:\我的云端硬盘\`、`H:\我的云端硬盘\`，54.89 MB / 57,552,739 B，`SHA256: 7005B938AED94FFA...`）
   - 实机 CDP 端到端验收全部通过：侧边栏/设置无「电脑」仅保留「本地」；夸克 1.9GB 1080P MKV（带断点 + 至臻HDR + 立体环绕）**2.16 秒**出画（`loadCount=1`，1920×1080），拖动进度条至 25:33 仅 **1.74 秒**出画；阿里云盘 AC3 音轨 MKV **3.82 秒**出画。

---

## 二、 历史记录（v0.5.14）

- 底层媒体网关多路并发滑窗 + 首尾双缓存 + 夸克 100% 绕过慢代理 + Android ExoPlayer 优化，双端归档位于 `F:\Pure series\PureCloud\Release\versions\v0.5.14\`。

---

## 三、 待办任务

暂无待办。
