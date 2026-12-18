# PureCloud 1.0.0 第三方许可说明

PureCloud 原创部分采用 [GNU AGPL 第 3 版](LICENSE)（AGPL-3.0-only）。第三方代码、补丁中受上游条款约束的部分、字体、图标及二进制组件继续适用各自条款。随项目提供的 [GPLv3 文本](LICENSES/GPL-3.0.txt)供适用该许可的组件使用。

PureCloud's original code is licensed under GNU AGPL version 3 only. Third-party materials retain their own licenses and notices. The GNU GPL version 3 text included here applies to components distributed under that license.

**分发状态**　程序的“关于与诊断”可查看主许可及随包第三方声明。下载程序时请同时参阅相同版本的源码与构建材料。

## 需优先核实的组件

| 组件 | 当前使用情况 | 适用条款和分发要求 |
| --- | --- | --- |
| OpenList v4.2.9 修改版 | 两端均包含。构建脚本改动了驱动、搜索、数据库、启动和路由等部分。 | 适用 [OpenList 原许可](https://github.com/OpenListTeam/OpenList/blob/v4.2.9/LICENSE)。对受 AGPLv3 覆盖的部分，须保留许可、标注修改与日期、提供相应源码及必要构建材料。还须评估第 13 条的网络交互义务和与客户端的组合关系。 |
| Jellyfin Media3 FFmpeg decoder 1.9.0+1 | APK 内含原生解码库。播放器启用了 Media3 扩展。 | [具体发行版](https://central.sonatype.com/artifact/org.jellyfin.media3/media3-ffmpeg-decoder/1.9.0%2B1) 声明 GPLv3。[GPLv3 第 13 条](LICENSES/GPL-3.0.txt)与 [AGPLv3 第 13 条](LICENSE)允许组合。该组件继续适用 GPLv3，须按实际版本提供许可、对应源码及所需构建材料。 |
| Rust 中的 MPL 组件 | 包括 option-ext、cssparser、selectors、dtoa-short 等，须按平台区分普通依赖与构建依赖。 | 按 [MPL 2.0 及 Mozilla 指引](https://www.mozilla.org/en-US/MPL/2.0/FAQ/) 为实际分发的受覆盖文件提供相应源码获取方式和声明，保留接收者的相应权利。 |

## 仓库内的材料

- Distortion Waves 的原作者归属和 MIT 条款见[组件许可](src/lib/distortion-waves/LICENSE)。
- PDF.js 使用的 [Adobe CMaps](public/pdfjs/cmaps/LICENSE)、[Foxit 相关字体](public/pdfjs/standard_fonts/LICENSE_FOXIT)和 [Liberation 字体](public/pdfjs/standard_fonts/LICENSE_LIBERATION)分别保留各自的版权和许可。字体修改及命名另受相应条款约束。
- Android 的 [yt-dlp EJS](src-tauri/gen/android/app/src/main/assets/yt_ejs/LICENSE) 随附 Unlicense 文本。其打包脚本内的 astring 1.9.0 和 meriyah 7.4.2 分别带有 MIT 和 ISC 声明，须保留原文件头。
- Gradle Wrapper 的 JAR 内保留 Apache 2.0 文本。原发行物及相关脚本的权利声明继续适用。
- 网盘名称和图标用于标明可连接的服务。`src/assets/icons/` 中的阿里云盘、夸克网盘、百度网盘、123云盘和 Google Drive 标志归各自权利人所有。PureCloud 不对这些标志授予 AGPL 许可，使用标志不表示合作、认可或授权。

## 其他依赖和工具

React、Tauri、Tiptap、PDF.js、Lucide、Tailscale 及其依赖按各自条款使用。Lucide 包含来自 Feather 的部分，应同时保留相应声明。多重授权中的可选许可和须同时履行的许可应分别处理。受 Apache 2.0、MIT、BSD、ISC 等条款约束的材料须按实际条款提供版权、许可证、免责声明及适用的 NOTICE 等文件。

- webpki-roots 1.0.12 在两端的普通 Rust 依赖中出现。分发其中受许可保护的数据时，须一并提供 [CDLA-Permissive 2.0 文本](https://cdla.dev/permissive-2-0/)。
- JSZip 3.10.2 与 r-efi 各有多种许可可选，清单中的 OR 表示选择关系。若采用 MIT 路径，应保留相应版权和许可。pako 的 MIT 与 Zlib 条件要同时核对。
- Lightning CSS、caniuse-lite 等涉及构建工具或数据。若把工具或数据随包交付，还须分别核实 MPL、CC BY 等条件。

Windows 可选的 [yt-dlp](https://github.com/yt-dlp/yt-dlp#license) 和 [FFmpeg](https://www.ffmpeg.org/legal.html) 工具由用户主动触发下载。下载目标随上游更新。如改为预装、缓存分发或镜像，须按实际版本及构建选项重新审查。云盘、设备联网及媒体服务另受提供方条款约束。

详见[版本和许可清单](docs/dependency-licenses.csv)。清单包含构建及可选依赖，不代表每个条目都会随程序发行，也不能替代各组件所需的许可全文或对应源码。

[许可兼容性审查](docs/license-review.md)记录了核查范围、发行风险与待确认事项。
