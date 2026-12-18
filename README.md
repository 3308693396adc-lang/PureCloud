# PureCloud

在 Windows 电脑和 Android 手机上，把不同网盘里的文件放到一个工作台上管理。

**开源许可 · [GNU AGPL 第 3 版](LICENSE)（AGPL-3.0-only）**　个人和企业均可使用、修改和再分发 PureCloud，包括收费分发。分发和提供修改版网络服务时须遵守相应许可条件。

## 下载与安装

在本项目的 **Releases** 页面打开最新正式版本，展开 **Assets**。1.0.0 对应以下文件。

| 平台 | 下载文件 | 安装方法 |
| --- | --- | --- |
| Windows x64 | `PureCloud-1.0.0-win64.zip` | 解压到独立目录，保持两个程序在一起，运行 `PureCloud.exe`。便携包未做 Windows 代码签名。 |
| Android ARM64 | `PureCloud-1.0.0-arm64.apk` | 在手机上打开已签名的 APK。安装时遇到签名冲突，请先保留现有应用和数据。 |

请从本项目的发布页下载。用 `SHA256SUMS.txt` 核对文件，Windows 可运行 `Get-FileHash .\PureCloud-1.0.0-win64.zip -Algorithm SHA256`。每个版本同时提供项目源码和第三方源码补充包，分别以 `-source.zip`、`-third-party-source.zip` 结尾。构建步骤见[构建与隐私验收](BUILD.md)。

## 它能做什么

- **挂载网盘**　集中浏览、搜索和管理多个账号的文件，支持阿里云盘、夸克网盘、百度网盘、123云盘、Google Drive™ 和 WebDAV 等。可用操作受服务商授权和接口限制。
- **跨盘与跨设备传输**　在网盘之间复制文件，或者让手机和电脑互传。首次使用先添加自己的存储。
- **View**　看视频、整理剧集，接着上次的进度播放。
- **Read**　阅读电子书、文档和 PDF，管理自己的阅读进度。
- **链接转存**　解析有权保存的分享内容。抖音图集可保存全部或单张图片，长标题会自动缩短，避免手机文件名超限。
- **个人设备同步**　通过设备码配对，或在登录同一 Tailscale 账号的设备之间进行授权同步。

## 第一次使用

1. 新安装不要复制别人的数据目录。Windows 在当前用户的本地应用数据目录中保存状态，Android 使用应用私有目录。
2. 选择要使用的网盘，按服务商要求登录。请妥善保护本机数据目录，里面可能包含登录 Cookie、访问令牌和设备配置。
3. 需要跨设备全量同步时，先在接收端选择发起设备并允许一次，再于 60 秒内从另一端确认同步。全量同步可能交换登录信息和电脑访问凭据。View 和 Read 的后续同步仅限已授权的会话，可以在同步页停止。停止同步不会清除已经同步到对端的数据。
4. 需要在线翻译字幕时再开启双语字幕。翻译会把字幕文本发送到 Google 翻译服务。网盘、网络媒体解析和设备连接功能各自会连接对应服务。

## 更新

正式版可通过“设置 → 关于与诊断”检查更新、关闭自动检查或跳过指定版本。配置发布仓库后，自动检查默认每天最多一次。检查向 GitHub 请求公开版本信息，GitHub 可以看到正常联网产生的 IP 地址等请求信息。未配置发布仓库的构建不会发出更新查询。新版本由用户确认下载和安装。

在“关于与诊断”中选择“获取本版本源码和第三方源码”，可以打开当前安装版本对应的发布页。软件运行时才会显示更新提醒，退出后不会在后台推送。

## 开发故事

PureCloud 是一个由个人主导的项目。最初的目标很简单，在电脑上整理网盘里的文件，出门后就能用手机接着看、接着读。为了把这些操作串起来，我花了一个多月，借助多个 ChatGPT Plus、Gemini Ultra 和 Gemini Pro 账号反复设计、实现和测试。

## 开发与发布

[构建与隐私验收](BUILD.md)介绍如何构建和测试。第三方组件及其分发条件见[第三方许可说明](THIRD_PARTY_NOTICES.md)。

## 版权与许可

Copyright © 2026 PureCloud 著作权人 / PureCloud copyright holder(s).

PureCloud 原创部分采用 [GNU Affero General Public License 第 3 版](LICENSE)，仅限该版本。以下是中文摘要，完整条款见英文许可原文。

- 可以运行、研究、修改、复制和再分发，也可以用于商业目的。许可不授予冒充官方或暗示权利人背书的权利。
- 分发时保留适用的版权、许可和免责信息，附上许可文本。分发修改版时，须显著说明修改和日期，并按许可要求授权受覆盖的作品。
- 分发二进制时，须按第 6 条提供完整的对应源码，包括构建和安装所需的脚本。涉及修改版网络交互时，依第 13 条向所有远程交互用户显著提供免费获取该版本对应源码的方式。
- 第三方材料按各自的许可使用。在适用法律允许的范围内，本软件不提供担保。

PureCloud is free software under the [GNU Affero General Public License, version 3 only](LICENSE) (SPDX `AGPL-3.0-only`). You may use, modify and redistribute it, including commercially, subject to its terms. Sections 6 and 13 cover corresponding source and remote network interaction. This software is provided without warranty to the extent allowed by law. Third-party materials remain under their respective licenses.

Google Drive 是 Google LLC 的商标。网盘名称和标志用于识别接入的服务，不表示厂商赞助或认可 PureCloud。

## 问题反馈与建议

遇到问题或有新功能建议，欢迎到 [GitHub Issues](https://github.com/3308693396adc-lang/PureCloud/issues) 搜索已有讨论或提交新问题。也可以直接给我写邮件。涉及安全漏洞或隐私的问题，请优先通过邮件私下联系。

**反馈邮箱**　<3266045293@qq.com>

报告故障时，请写明 PureCloud 版本、设备和系统版本、复现步骤，以及你预期和实际看到的结果。发截图、录屏或日志前，请遮住账号、文件名和私人路径。请勿发送密码、Cookie、访问令牌、配对码或完整数据目录。

## 开源致谢

从在电脑上整理网盘文件，到在手机上看视频、读文档，PureCloud 的许多功能都离不开开源社区的工作。感谢以下项目的作者、维护者和贡献者。

- [OpenList](https://github.com/OpenListTeam/OpenList) 让 PureCloud 能在同一个界面里管理不同网盘的文件。[Tailscale](https://github.com/tailscale/tailscale) 帮助电脑和手机跨网络连接。
- [AndroidX Media3](https://github.com/androidx/media)、[Jellyfin 的 Media3 FFmpeg 解码器](https://github.com/jellyfin/jellyfin-androidx-media) 和 [FFmpeg](https://ffmpeg.org/) 为 View 的播放和解码提供支持。[PDF.js](https://github.com/mozilla/pdf.js) 让 Read 能呈现 PDF 文档。
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) 和 [yt-dlp EJS](https://github.com/yt-dlp/ejs) 为部分在线媒体的解析与保存提供支持。
- [Tauri](https://github.com/tauri-apps/tauri)、[React](https://github.com/react/react) 和 [Lucide](https://github.com/lucide-icons/lucide) 为 Windows 和 Android 两端提供应用框架、界面组件和图标。

也感谢所有参与测试、报告问题和分享使用建议的朋友。更多项目及其许可信息见[第三方许可说明](THIRD_PARTY_NOTICES.md)和[随包版权声明](LICENSES/THIRD-PARTY.txt)。
