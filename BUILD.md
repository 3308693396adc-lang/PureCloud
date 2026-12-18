# 构建与隐私验收

PureCloud 原创部分采用 [GNU AGPL 第 3 版](LICENSE)（AGPL-3.0-only）。任何人均可按许可条款构建和分发。第三方材料另按各自许可处理。本地 1.0.0 候选已按此许可重新构建，公开分发前仍需完成验收。

## 准备

在全新的 Windows 构建环境中使用 Node.js、pnpm、Rust MSVC、Visual Studio C++ 工具、Go、Python 3.10 及以上、JDK 17、Android SDK 36 和 NDK 28。设置 ANDROID_HOME、NDK_HOME、JAVA_HOME，将 Go 加入 PATH，安装 Rust 的 aarch64-linux-android 目标。源码仓库不提供任何个人账号、证书或签名密码。

先运行以下检查。仓库内的 Git 钩子需在每个新克隆中显式启用。

```powershell
git config --local core.hooksPath .githooks
pnpm install --frozen-lockfile
python -B scripts/privacy_check.py
python -B scripts/test_privacy_check.py
pnpm build
cargo check --locked --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- public_profile vault_consent updates::tests contract_golden_test library_link::tests
node --test tests/pc_bug_026_unified_sync_and_folder_view_test.mjs
```

## 发布候选构建

以下步骤只在一次性构建环境中操作。使用新的工作目录，不复用其他版本的输出或个人运行目录。构建前检查 OpenList 上游源码版本和哈希以及 Go 依赖。为 Rust 编译配置路径映射，覆盖工作目录、工具链、依赖缓存与用户主目录。路径映射不能代替成品扫描。

- 按需将环境变量 `PURECLOUD_PUBLIC_REPO` 设为公开项目的 `owner/repo`，然后重新编译。禁止放入令牌和完整网址。留空即停用检查更新的网络请求。
- 在构建前设置 `PURECLOUD_PRIVATE_RULES`，指向仓库外的 UTF-8 私有规则文件，每行一个要排除的身份标识。包括开发机目录与主机名、私人邮箱、用户名、账号、设备编号等。不要把具体值放进仓库、测试或公开日志。
- Android 发布签名需在受保护环境内提供 `PURECLOUD_KEYSTORE_FILE` 的仓外绝对路径、`PURECLOUD_KEYSTORE_PASSWORD`、`PURECLOUD_KEY_ALIAS` 和需要时的 `PURECLOUD_KEY_PASSWORD`。指定可信的 `PURECLOUD_SIGNER_SHA256` 和递增的 `PURECLOUD_ANDROID_VERSION_CODE`。证书主题只接受 `CN=PureCloud` 或 `CN=PureCloud Release`，不要填写个人姓名、邮箱或地址。不要复用个人测试密钥。首次公开发布前，在仓外安全备份长期密钥及其恢复信息，后续版本使用同一发布身份。
- Windows ZIP 同时包含主程序与 OpenList。核准可公开的组织签名证书后，将证书 DER 字节的 SHA-256 设为 `PURECLOUD_WINDOWS_SIGNER_SHA256`。两个程序都要用该证书做嵌入式 Authenticode 签名。证书含私人身份信息时请勿使用。
- 两端都从事先审核的证书独立取得指纹，不要从待检包自动采信指纹。上面的指纹用于验证签名证书，和下载文件的 SHA-256 校验值不同。

```powershell
powershell -NoProfile -File scripts/build-openlist-slim.ps1 -Deploy
powershell -NoProfile -File scripts/build-tsbridge.ps1
pnpm tauri build --no-bundle
pnpm tauri android build --apk --target aarch64 --ci
```

完成构建后，先在受保护的签名环境中对 `src-tauri/target/release/cloudglass.exe` 和 `src-tauri/binaries/openlist.exe` 签名。移除当前进程中的密钥路径和密码变量，在 Windows 中运行下面的命令。打包只需要验证用的证书指纹、版本码和私有规则，检查不通过不会生成正式候选目录。

```powershell
python -B scripts/package_release.py
```

每步成功后再进行下一步。打包脚本检查 Git 工作区、源代码、Android 签名、包名、版本和两个归档的文件内容。输出到新的 `out/<版本号>`，不会覆盖已有候选，也不会上传。审核工具只做静态筛查，不能验证所有压缩或加密内容。对编译后的 Web 资源另行解压检查，并核对 Windows 版本和公开证书字段。

## 正式发布文件

首次公开之前就可以用已确定的公开仓库名构建。请先核实账号拼写，构建窗口中的 `PURECLOUD_PUBLIC_REPO` 必须从前端构建前一直保留到打包结束。仅在 Git 中添加远端不会修改已经编译的程序。品牌标志的使用条件见[许可核查记录](docs/license-review.md)。

若 Windows 两个程序均未签名，使用 `python -B scripts/package_release.py --unsigned-windows`，同时在发布页注明未签名。发布检查只允许两个主程序各含最多两处与已配置的完整公开仓库名相同的值（检查更新、获取本版本源码）。独立的账号标识、个人路径、令牌、邮箱和源码仍按原规则检查。版本页使用 `v主版本.次版本.修订号` 标签，需随包提供主源码、对应第三方源码和覆盖四个附件的 SHA-256 清单。先完整上传全部附件，再将该版本发布为最新正式版。

将四个附件和清单放进独立目录，执行 `python -B scripts/verify_public_release.py ../release`。如果放错文件、缺少源码或校验不符，检查会失败。公开后保留 `PURECLOUD_PUBLIC_REPO`，加上 `--online` 再次运行。此模式从 GitHub 匿名读取最新正式版，并逐个下载和校验附件，不写入远端。发布时上传这五个文件即可，GitHub 自动生成的源码归档不计入附件数量。

## 未配置更新仓库的本地候选

不设置 `PURECLOUD_PUBLIC_REPO`，也不配置 GitHub 远端。完成上述构建后，在两份 Windows 程序均未签名、APK 使用已核准证书签名的情况下运行 `python -B scripts/package_release.py --offline-candidate --unsigned-windows`。输出位于 `out/1.0.0-offline`。这里的“离线”仅指停用版本查询，连接网盘与在线媒体仍然需要网络。

1.0.0 本地候选同时提供 `PureCloud-1.0.0-source.zip` 和 `PureCloud-1.0.0-third-party-source.zip`。后者附带修改版 OpenList、解码器构建项目和相关 FFmpeg、AndroidX Media 源文件以及 MPL Rust 包。两份源码、二进制和校验清单应成套保留。正式发布时按实际构建重新生成整个集合。用公开仓库地址重新构建两端才能启用更新检查。

## 公开前必须实测

- 使用没有开发者账号、同步盘、签名私钥和宿主机目录映射的隔离环境。Windows 分别以两个系统用户测试，Android 使用两台独立设备或干净的模拟器。
- 新装时离线启动，确认网盘、最近文件、设备关系、View 和 Read 均为空。确认生成的本机身份不同。联网后检查访问的域名与请求内容，确认没有私人服务地址。
- 使用合成账号测试同账号未授权设备、不同账号设备、授权过期、撤销、重启和同步后的状态。同步时检查传输范围、登录凭据和本机文件访问边界。
- 测试 Windows 相邻旧目录、Android 重装、备份恢复、换机和原地升级。新装隔离，正常升级保留使用者自己的数据。切勿用个人设备直接覆盖试装。
- 在公开仓库准备好后核对更新提醒。仅发布正式版本，标签格式为 v1.0.0，上传两个匹配名称的附件和 SHA-256 文件。两端分别核验手动检查、自动提醒、跳过、离线和错误处理。构建后不自动安装。
- 发布前清查所有代码、字体、图标与原生库的许可。使用 [OpenList v4.2.9](https://github.com/OpenListTeam/OpenList/blob/v4.2.9/LICENSE) 及其修改版，须核对许可证、保留声明并准备与分发版本对应的源码和构建说明。Android 解码器继续适用 GPLv3，详见[第三方许可说明](THIRD_PARTY_NOTICES.md)。

## 对应源码与随包许可

以下是项目通过 GitHub Releases 分发时的操作清单。具体义务以[许可原文](LICENSE)和各组件条款为准。

- 为每个发布标签保存与二进制匹配的完整对应源码、构建和安装脚本、依赖版本、必要的补丁、生成配置及说明。核查构建时下载和嵌入的组件。排除个人数据、服务凭据和私钥，另行评估第 6 条适用时需要的安装信息。
- OpenList 须覆盖实际修改版及其构建所需材料，注明修改和日期。Android 还要提供对应 Jellyfin 解码器及其受覆盖依赖的源码和构建选项。只链接未经修改的上游首页、只给依赖坐标或只放本仓库快照都不足以证明完整性。
- 在提供程序下载的页面显著列出对应版本的源码入口，确保用户无需另付费用即可取得。用无账号环境验证所有链接、源码内容及构建步骤。对适用第 13 条的修改版，在用户实际远程交互的位置显著提供免费获取对应源码的途径。
- 为实际分发物附上 AGPLv3、适用的 GPLv3 和其他所需许可、版权声明、NOTICE、修改记录以及受 MPL 保护文件的源码获取方式。逐项验证 ZIP 和 APK 的实际交付内容。当前测试样本与打包脚本不代表此项已通过。
