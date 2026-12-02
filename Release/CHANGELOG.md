# CloudGlass 历史版本集中归档台账 (CHANGELOG)

> **版本归档与留存规范**
> - 每一次代码/功能发布构建均通过 `scripts/bump-version.ps1` 同步递增 `package.json`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json` 与 Android `tauri.properties`（`versionName` + `versionCode`）。
> - 通过 `scripts/archive-release.ps1` 将每一次迭代的 Windows 64 位便携版 `.exe` 与 Android Arm64 签名版 `.apk` **永久集中归档于 `F:\CloudGlass\Release\versions\vX.Y.Z\`**（只增不删，随时可回滚对比）。
> - 外层 `F:\CloudGlass\Release\CloudGlass.exe` 与 `F:\CloudGlass\Release\CloudGlass-android-arm64.apk` 始终指向最新正式版，方便直接双击运行与安装。

---

## v0.2.5 (`versionCode = 2005`) — 2026-11-19

### 归档安装包与校验摘要
| 平台 | 归档路径 | 体积 | SHA-256 |
| :--- | :--- | :--- | :--- |
| Windows x64 | `versions\v0.2.5\CloudGlass-v0.2.5-win64.exe` | 24.75 MB (25,953,280 B) | `a9f227ade50bfe777a02b3fe82ea54fd1d3e9efca09c1cdd89d0089ed89a53f2` |
| Android Arm64 | `versions\v0.2.5\CloudGlass-v0.2.5-android-arm64.apk` | 45.05 MB (47,235,288 B) | `26703f84302973ccd9467d8de012d84d2d74b7d79ab5bb4c780fe1afc1bb4d6b` |

### 核心更新与安全修复
1. **彻底根治跨盘移动大文件夹“变空壳却误删源目录”高危缺陷（`cloud_copy_guard`）**：
   - 新增 Rust 后端目录树强对账与后台调度引擎 `src-tauri/src/cloud_copy_guard.rs`：不再轻信 OpenList 顶层目录任务秒级 `succeeded` 状态，改由显式逐层建目录 + 逐文件批次提交与追踪，实时推送 `已完成 X / 共 Y 个文件` 真实进度，并支持单任务「仅重试未完成项」与取消控制。
   - 确立不可绕过的 Move 删源唯一闸门 `safe_remove_source_after_verify` / `verify_before_remove`：删源前强制检查 `/api/admin/task/copy/undone` 无归属当前源/目标路径子树的残留派生任务，随后强制携带 `refresh: true` 直读云端双端目录做 1:1 全层级路径与字节数比对（含空目录红色熔断与 `0 B` 文件异常拦断；首次不一致时只读等待 `1500ms` 复核 1 次），任何不匹配绝不删源。
2. **中转悬浮舱恢复纯白清透亮色模式（Light Floating Dock）**：
   - 全面移除暗黑 `.cg-obsidian-*` 样式与 `#111318` 残留，替换为纯白清透液态玻璃悬浮舱（`.cg-light-dock` / `.cg-light-well` / `.cg-light-card`），严格遵守零 `backdrop-filter` 规范；支持红色空目录安全熔断告警卡片与可展开 `mismatchDetails` 差异明细。
   - `DistortionWave` 新增 `theme="light"` 亮色光学模式并在播放结束后释放 WebGL Canvas；白底 `ldrs` 加载指示器统一显式使用 `#111827`（黑底主按钮内使用 `#FFFFFF`）。
3. **路径与临时缓冲锁定核实**：
   - 确认 Windows 运行时持久数据锁定于 `F:\CloudGlass\Release\data`，OpenList 与流式传输临时目录锁定于 `F:\CloudGlass\data\temp`（零 C 盘 / AppData 写入）。

---

## v0.2.0 (`versionCode = 2000`) — 2026-11-15

### 归档安装包与校验摘要
| 平台 | 归档路径 | 体积 | SHA-256 |
| :--- | :--- | :--- | :--- |
| Windows x64 | `versions\v0.2.0\CloudGlass-v0.2.0-win64.exe` | 22.99 MB (24,110,592 B) | `036367dc50ce33e9b9fba2b17cdba4e2b4f5f52923012f0c21d811bc77ddc046` |
| Android Arm64 | `versions\v0.2.0\CloudGlass-v0.2.0-android-arm64.apk` | 44.52 MB (46,685,020 B) | `4fa8ad7563feb23ef041323ad871bb162ac4db392a19aef59dcb62133a3f627e` |

### 核心更新与全仓优化内容
1. **无 VPN 秒开阿里/夸克 & 冷启动 0ms 打开即用（彻底修复误闪引导页与转圈重载）**：
   - 修复未开 VPN 时系统残留死代理阻塞国内网盘与 OpenList 启动探活问题：死代理自动回退直连，国内全部网盘域名强制走 `NO_PROXY` 满速直连；未开 VPN 时仅 Google Drive 自动进入无损待机保护，阿里云盘与夸克网盘 **0ms 直连秒开**。
   - 新增已挂载网盘快照与最近 18 个高频目录 `localStorage` 持久化预热，冷启动 App **第 0 毫秒直接渲染上次网盘与目录内容**，后台静默 SWR 校验刷新，彻底根治“每次打开重新加载”与“误卡连接云端存储引导页”；同时修复手机窄屏顶栏 `CloudGlass` 被截断为 `C..` 的问题并强化 120Hz 流畅度。
2. **百度网盘授权与分享转存 + 通用多网盘中心（自由开关「是否在主页显示」）**：
   - 支持百度网盘一键内嵌登录授权（自动提取 `BDUSS` / `STOKEN` 持久化至 `data/baidu_auth.json` 并纳入双端扫码加密同步），默认**不在主页显示（仅后台保活）**，可直接解析 `pan.baidu.com` 分享链接（含提取码与多层子目录）高速流式转存至阿里云盘、夸克网盘或 Google Drive。
   - 网盘中心升级为通用多网盘架构，支持按需挂载 **123云盘 / 115网盘 / OneDrive / 天翼云盘 / PikPak / WebDAV / 百度网盘** 及全部 OpenList 内置驱动，每个网盘均可一键切换 **「在主页显示 / 隐藏仅后台保活」**。
3. **夸克 SVIP+ 原画母片与无损高音质双链路 + 真全屏视频倍速播放器**：
   - 在线播放夸克视频默认直通 **SVIP+ 原画母片（100% 保留母片码率与无损原音轨）**，并支持一键无缝切换 **原画 / 4K / 2K / 1080P+ / 720P** 清晰度流（自动续播当前秒数）；分享转存与跨盘搬运 100% 走 SVIP+ 无损原片直链。
   - 重做视频播放器：联动 Android 原生沉浸式横竖屏与刘海挖孔区真全屏铺满，支持画面比例切换（适应 / 铺满无黑边 / 拉伸）、`0.5x ~ 3.0x` 多档倍速、长按画面 `2.0x` 倍速快进及自动隐藏控制栏，彻底消除圆角框束缚与切集箭头遮挡。
4. **高清 PDF 阅读器修复**：
   - 基于本地离线 `PDF.js` Worker + 双通道云端字节流（MediaGateway 优先 + Rust IPC 保底）+ `IntersectionObserver` 2x DPR 懒渲染，双端秒开高清预览 PDF，支持平滑缩放、跳页及一键转 Word。
5. **轻量按需加载「内置类 WPS 文档在线编辑器」与「文件格式转换工坊」（零首屏臃肿）**：
   - 内置 **Word (`.docx`)** + **Excel (`.xlsx` / `.xls` / `.csv`)** + **Markdown / TXT** 在线可视化编辑，支持保存覆盖原文件、另存副本、导出高清 A4 中文 PDF 回网盘，以及在任意网盘目录直接新建空白 Word / Excel / Markdown 文档。
   - 内置格式转换工坊：支持 **Word (`.docx`) ⇄ PDF (`.pdf`) 双向互转**（含扫描件高清图文还原）、**Word ⇄ Markdown / HTML / TXT**、**Excel ⇄ PDF / XLSX / CSV / JSON / Markdown / HTML**、**多张图片批量合并转单个 PDF**、**PDF 逐页转高清 PNG/JPG** 及 **图片格式互转 (`PNG ⇄ JPG ⇄ WebP`)**。
   - 全套 Office / PDF / 转换模块 100% 采用 Vite 异步分包按需懒加载，首屏主包仅 `68.4 kB` gzip，安装包体积几乎零增长。

---

## v0.1.10 (`versionCode = 1010`) — 2026-11-15

### 归档安装包与校验摘要
| 平台 | 归档路径 | 体积 | SHA-256 |
| :--- | :--- | :--- | :--- |
| Windows x64 | `versions\v0.1.10\CloudGlass-v0.1.10-win64.exe` | 21.30 MB (22,332,416 B) | `c5a02bd149763ad434e98dfc26f60ae566a00d2b8407d3b1de14c68fab0108ef` |
| Android Arm64 | `versions\v0.1.10\CloudGlass-v0.1.10-android-arm64.apk` | 43.54 MB (45,658,080 B) | `7a09b3eda828dd2ec0ccc03f5a62b393f1874b8b4b4bfb0c4294a13c5170ea12` |

### 核心更新与全仓优化内容
1. **历史版本集中归档机制 (`Release/versions/`)**：
   - 新增 `scripts/archive-release.ps1`，按 `versions\vX.Y.Z\` 集中保存历次迭代双端安装包，并同步维护本台账与外层最新直达便携版。
   - 顶栏首页标题旁与「设置 -> 嵌入式内核守护」均实时展示当前运行应用版本号（`v0.1.10`）。
2. **双端扫码 / 保险箱「全量同步」升级 (`SyncVaultPayload v2`)**：
   - 局域网二维码、离线加密同步串、本地 `.cgvault` 保险箱及 Google Drive 云端备份全面升级为 AES-256-GCM 全量加密同步（完全向后兼容 v1）：除三大网盘凭证外，一键同步 **Pornhub / YouTube / 抖音 / TikTok / B站 登录 Cookie** 以及 **跨端外观墨色与全局偏好设置**，同步后即时热生效。
3. **桌面端「上传文件夹」原生多选按钮**：
   - 底层基于独立 STA 线程 Win32 COM `IFileOpenDialog`（`FOS_PICKFOLDERS | FOS_ALLOWMULTISELECT`）新增 `fs_pick_and_enqueue_local_folders`，在桌面端副栏「上传」旁提供一键弹窗多选本地文件夹递归高速流式上传。
4. **文件列表排序切换与持久化记忆**：
   - 支持按 **名称 / 时间 / 大小** 升序或降序一键切换（文件夹始终置顶 + 中文数字自然排序 `Intl.Collator("zh-CN", { numeric: true })`），自动持久化记忆至配置文件。
5. **文件多选批量操作模式**：
   - 列表视图与画廊网格视图均支持开启「多选」模式勾选多个文件/文件夹，吸顶清透水晶操作栏支持 **全选 / 取消全选**、**批量入篮** 与 **批量删除**（切换目录自动清空勾选防误删，深度搜索结果按父目录智能分组安全批删）。
6. **四大类全局偏好设置（设置中心第 0 栏）**：
   - **默认冲突策略 & 自动清理**：可配置全局默认同名冲突策略（自动编号重命名 / 跳过同名 / 覆盖同名）与传输完成后「自动清理已完成记录」开关（完成后保留 1.2s 视觉确认即自动清退）。
   - **解锁最高 8 路并发**：传输引擎与中转篮、设置中心双向同步解锁 `2 / 3 / 4 / 6 / 8` 并发档位并持久化。
   - **启动默认打开位置**：支持「记住上次浏览的目录」、「全部网盘首页 (`/`)」或「自定义常用目录」（目标盘未就绪或未开 VPN 时优雅回退 `/`）。
   - **视频流式入盘默认偏好**：支持预设默认视频清晰度（最佳超清 / 1080P / 720P / 480P）、默认视频保存目录及「默认同步保存伴随字幕与章节元数据」开关。
7. **全仓代码体检与深水区修复**：
   - 修复移动端/桌面端视频入盘任务取消分支的临时工作目录残留隐患（`TempWorkdirGuard` RAII 零残留守卫）；
   - 修复局域网 Companion Bridge 返回 `stream_url` 时硬编码 `127.0.0.1` 的问题，动态跟随客户端 `Host` 头；
   - 修复 Google Drive 直连引擎远端目录被外部删除后的缓存陈旧 404 问题，自动失效目录缓存并自愈重试。

---

## v0.1.9 (`versionCode = 1009`) — 2026-11-15

### 归档安装包与校验摘要
| 平台 | 归档路径 | 体积 | SHA-256 |
| :--- | :--- | :--- | :--- |
| Windows x64 | `versions\v0.1.9\CloudGlass-v0.1.9-win64.exe` | 20.90 MB (21,916,672 B) | `7ababca625b415ba01068c25e73e28e51782aada960d8b3ac1d7009c02b9f759` |
| Android Arm64 | `versions\v0.1.9\CloudGlass-v0.1.9-android-arm64.apk` | 43.49 MB (45,607,072 B) | `b37bb804f1680d241de5bafb426cdcb678d32f10b37bf4871d6f99ee1f26bf6f` |

### 主要更新
- 修复桌面文件拖拽/选择上传至 OpenList 时的流长度与本地高速流式队列调度问题，建立 `scripts/bump-version.ps1` 四端版本号同步机制与 ComCtl32 v6 清单修复。

---

## v0.1.8 (`versionCode = 1008`) — 2026-11-15

### 归档安装包与校验摘要
| 平台 | 归档路径 | 体积 | SHA-256 |
| :--- | :--- | :--- | :--- |
| Windows x64 | `versions\v0.1.8\CloudGlass-v0.1.8-win64.exe` | 21.04 MB (22,066,176 B) | `1cad5e49dd062a062c83bf767742c5d0f737b94f57da01408e6fe15a4555166c` |
| Android Arm64 | `versions\v0.1.8\CloudGlass-v0.1.8-android-arm64.apk` | 43.49 MB (45,602,944 B) | `e6751ea75c606b14b321b80bfa8425bd905cf5dd6b0149e5cff3a0146787753a` |

### 主要更新
- 落地 Google Drive 原生 Resumable API 高速直连上传/下载引擎、任务暂停 0ms 秒让位与断点续传、Android 零臃肿原生全平台视频解析流式入盘引擎（HLS 多并发分片预取 + 纯 Rust fMP4/TS 转封装）及 VPN 分流防假断连滞回保护。

---

## 早期演进里程碑摘要 (`v0.1.0` ~ `v0.1.7`)
- **v0.1.0 ~ v0.1.3**：搭建 Tauri v2 + React 19 + Embedded OpenList (`127.0.0.1:5244`) 双端架构、纯白亮底清透无色光学液态玻璃 UI（零磨砂模糊 + 动态墨色引擎 + 120Hz 虚拟滚动）、VPN 注册表分流（阿里/夸克强制 `NO_PROXY` 直连）与跨盘安全移动中转篮。
- **v0.1.4 ~ v0.1.7**：新增桌面托盘与 Android 前台服务常驻、Companion Bridge 本地接口、夸克/阿里/Google 分享链接解析转存、可视化网盘子文件夹选择器及双端视频站点内嵌登录提取 Cookie。
