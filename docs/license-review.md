# PureCloud 1.0.0 许可兼容性审查

**主许可的兼容性问题已处理，分发验收尚未完成。** PureCloud 原创部分采用 [AGPL-3.0-only](../LICENSE)。它允许商业使用、修改和再分发，不再附加事先取得书面授权等限制。与 GPLv3 的组合已有明确许可依据。仍须核实权属、对应源码、修改说明和随包声明。以下是技术核查，不能替代针对实际发行地区及权属的法律意见。

## 先区分三种发布行为

| 对象 | 证据与判断 | 放行前需要的材料或决定 |
| --- | --- | --- |
| 公开源码 | [OpenList 构建脚本](../scripts/build-openlist-slim.ps1)内嵌多段替换代码并改写上游文件。源码树还含第三方脚本、字体、图标和构建工具。单纯声明一个外部依赖与复制其受保护代码是两种不同情形。 | 逐段确认补丁来源，标明受上游许可约束的部分及修改日期。五个服务商图标已改为文字标识。核对其他素材和贡献者授权。确认 [GitHub 平台条款](https://docs.github.com/en/site-policy/github-terms/github-terms-of-service#d-user-generated-content)可接受。 |
| Windows ZIP | 旧样本只有主程序和修改版 OpenList。未见独立的完整许可及对应源码交付材料。 | 对照最终 EXE 补齐许可、归属及对应源码。确认 OpenList 和嵌入式网络组件的准确版本、补丁及构建步骤。 |
| Android APK | 含修改版 OpenList、Go 网络组件和 GPLv3 解码器。[打包配置](../src-tauri/gen/android/app/build.gradle.kts)还排除了多种 META-INF 许可及通知文件。 | 保留各组件许可。检查最终 APK 的通知，核对解码器、OpenList、客户端等实际分发版本的源码和构建材料。 |

## 需要决定的风险

### 1. Jellyfin 解码器与客户端组合发行

[Gradle 依赖](../src-tauri/gen/android/app/build.gradle.kts#L219)为 org.jellyfin.media3:media3-ffmpeg-decoder:1.9.0+1。[Maven Central 的版本声明](https://central.sonatype.com/artifact/org.jellyfin.media3/media3-ffmpeg-decoder/1.9.0%2B1)标注 GPLv3。[播放器](../src-tauri/gen/android/app/src/main/java/com/cloudglass/app/NativeVideoPlayerOverlay.kt#L755)启用了 Media3 扩展。旧 APK 的 libffmpegJNI.so 与该版本 AAR 内 ARM64 库逐字节相同，DEX 也含对应库名。原生库 SHA-256 为 `358545f4c9aa9e2eb5fdf7694d089d2e1e61364096bdc52ff99cd1bc303a4632`。

[AGPLv3 第 13 条](https://opensource.org/license/agpl-3.0)与 [GPLv3 第 13 条](https://choosealicense.com/licenses/gpl-3.0/)允许这两个版本的作品链接、组合与分发。PureCloud 原创部分保留 AGPLv3，解码器的 GPLv3 条款继续有效。组合整体适用第 13 条有关网络交互的特别要求。适用时，对应源码还应覆盖组合中的 GPLv3 组件。须核对实际 FFmpeg 构建选项、内部依赖和适用的专利等独立问题，不能仅依据 Maven 声明判断所有权利已取得。

### 2. OpenList 修改版与网络使用

[上游 v4.2.9 原文](https://github.com/OpenListTeam/OpenList/blob/v4.2.9/LICENSE)为 GNU AGPL 第 3 版。脚本裁剪驱动、搜索、数据库、下载工具、启动和路由逻辑。Windows 有独立程序，Android 通过 [ProcessBuilder](../src-tauri/gen/android/app/src/main/java/com/cloudglass/app/OpenListForegroundService.kt#L241) 启动。客户端使用文件系统 HTTP API。分进程是判断独立性的证据，还需结合功能依赖、通信方式及数据结构审查，不能由进程边界直接推出整个客户端的授权结论。

至少要为受覆盖的修改版提供适用许可、原声明、显著的修改说明与日期、与实际发行物相符的完整对应源码及构建安装所需脚本。应检查是否有远程用户通过网络与修改版交互，若有，须按 [AGPLv3 第 13 条](https://choosealicense.com/licenses/agpl-3.0/)落实向这些用户显著提供获取相应源码的途径。仅链接上游原版不能说明已经提供修改后的对应源码。客户端现也采用 AGPLv3，分进程与否仍会影响对应源码范围及网络交互入口的判断。

### 3. 其他必须保留的权利与声明

- 普通 Rust 依赖图中，两端均有 option-ext，Android 另有 cssparser、dtoa-short 和 selectors。分发含 MPL 代码的可执行文件时，须按 [Mozilla 指引](https://www.mozilla.org/en-US/MPL/2.0/FAQ/)告知接收者如何获取对应的受覆盖源码，保留 MPL 权利。单独的原创文件可有不同授权，仍要核对是否拷入受覆盖代码。
- 两端普通依赖图中的 webpki-roots 所涉数据需核对 [CDLA 2.0 第 2.1 条](https://cdla.dev/permissive-2-0/)。[Apache 2.0 第 4 条](https://www.apache.org/licenses/LICENSE-2.0)要求随分发物提供许可，并在适用时保留 NOTICE 等。仅凭 Gradle 的排除项无法判断最终缺失哪些声明，须核实有无其他完整交付渠道。现有 ZIP 白名单和 [Windows 打包逻辑](../scripts/package_release.py)仅交付两个 EXE，现有样本未证明已满足这些义务。
- [第三方说明](../THIRD_PARTY_NOTICES.md)列明项目内已有的独立声明以及可选下载工具。PDF 字体、Adobe 字符映射、Distortion Waves、EJS 及其内嵌组件的原文应保留。上游版权姓名与项目开发者个人数据应分开处理，不能为匿名发布删去法定归属。
- 客户端已恢复五个服务商的原始 PNG 标志。当前未核实这些图片随项目源码及安装包再分发的授权条件。仍需确认应用自身图标及其他原创素材的权属。第三方服务条款、商标、编解码专利、AI 辅助生成内容的权属及地域性法律问题仍须单独审查。

## 审查范围及证据强度

[清单](dependency-licenses.csv)以生态、组件名和版本区分。记录数不能当作实际随包发行的软件数量。

| 来源 | 记录 | 核验方式 |
| --- | ---: | --- |
| npm | 330 | pnpm 锁文件，250 个本地包清单和 80 个其他平台或可选包的注册表版本元数据。含开发工具。 |
| Cargo | 534 | 排除 PureCloud 后的锁文件。两端目标图合计 398 个不同第三方版本，另 136 个仅见于锁文件。用 cargo tree 区分普通依赖和构建等其他路径。 |
| Gradle | 94 | universalReleaseRuntimeClasspath 的解析结果。按对应 POM 或父 POM 检查，93 项声明 Apache 2.0，一项声明 GPLv3。含 BOM 等元数据组件。 |
| Go | 379 | Windows 和 Android 的 OpenList、tsbridge 共四个程序。读取二进制构建信息并处理替换模块，得到 149 个外部模块版本，另计修改版 OpenList 一项。还有 229 个仅见于两个 go.mod 的版本。 |
| 总计 | 1,337 | 另外检查了仓库内字体、图片、脚本、Gradle Wrapper 和旧候选包。 |

Go 的 MIT-like、BSD-like 等为模块顶层许可文本特征推断。仅声明模块用指定版本的 Go 包索引、模块压缩包或上游仓库交叉核对。cloudsoda/sddl 的 LGPLv3、部分 HashiCorp 模块和 MySQL 驱动的 MPL 2.0 目前只在声明层出现，不能据此认定它们已随精简包发行。[go-localereader 的包索引](https://pkg.go.dev/github.com/mattn/go-localereader)未检测到许可证，[该版本 README](https://raw.githubusercontent.com/mattn/go-localereader/v0.0.1/README.md)注明 MIT。若将来引入实际发行物，需先取得适用的完整授权文本并核对归属。仅凭仓库根许可也不能排除内部子目录例外。

样本是许可改动前的 1.0.0 本地测试包，Windows ZIP 的 SHA-256 前缀为 `107796ebe840`，APK 为 `370d0a8007f2`。没有重新签名或生成新版原生安装包。清单不包含对每行代码、所有构建插件的传递依赖、运行时外部下载内容或每个静态嵌入对象的逐一权属证明。后续每次分发都应以确切发行物和源码重新核对。

## 仍需确认的边界

1. 保留匿名的项目版权标识，另行保管原创内容、素材和贡献者的权利证明。不得因匿名发布删除第三方要求的归属。公开前逐项核实五个网盘标志的使用和再分发条件，覆盖源码历史及二进制。
2. AGPLv3 允许他人修改、分发和收费。权利人也可以经营付费版本或服务，但不能借项目附加条款剥夺接收者的许可权利。另行授权须拥有相关权利，不能擅自改变第三方授权。已按本许可授予的权利不会因之后改变发布策略而自动撤回。
3. 第 13 条涉及修改版与用户的远程网络交互。应核实设备互传、服务接口等路径，不能仅因本地程序会联网就认定所有使用情形均需公开源码。纯本地私人修改且不分发、没有远程用户交互时，不因修改本身要求向全网公布。
4. 1.0.0 本地构建已改用 AGPL-3.0-only 并准备两份源码包。依照[发布检查清单](../BUILD.md)重新核实对应源码及许可交付，并完成隔离环境首装、签名和个人数据排查后，再判断官方版本是否可以发布。


## 1.0.0 的网盘标志与源码交付

五张 PNG 均来自项目原有客户端，随源码和两端程序复制。项目许可不会自动授予这些标志的使用权。

- [Google Drive 品牌指南](https://developers.google.com/workspace/drive/api/guides/branding)说明了在应用中指示文件来源、作为操作入口时的使用条件。应保留原样、明确标注操作及归属。指南中的应用展示规则不能单独证明项目可以重新许可图标素材。
- [阿里云盘协议](https://www.alipan.com/protocol/service)涉及名称和标识权属。另见[百度网盘开放平台](https://yun.baidu.com/union/main/protocol/duty)、[夸克网盘](https://www.quark.cn/documents/help/quark-drive)和[123云盘](https://www.123pan.com/)。当前没有核实这四个服务允许将原始 PNG 批量放入公开源码和可下载软件的具体条款。标明归属不能替代所需许可。
- 通过“关于与诊断”提供当前版本的发布页入口。核对链接中的版本、两份源码和构建脚本。远程交互若适用 [AGPLv3 第 13 条](https://opensource.org/license/agpl-3-0)，还要核实实际远程用户能在交互时找到源码获取途径。
