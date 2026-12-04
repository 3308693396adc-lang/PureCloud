# PureCloud 开发、测试与发布规范 (AGENTS.md)

> 继承根级总纲 [../AGENTS.md](../AGENTS.md) 与统一同步契约 [../PURE_SERIES_SYNC_CONTRACT.md](../PURE_SERIES_SYNC_CONTRACT.md)。

## 0. 默认自主完成模式
- 严格执行根级 [../AGENTS.md](../AGENTS.md) 第 0 节：功能开发 / Bug 修复需求一次性完成「环境准备 → 开发 → Bug 记录复现与回归测试 → 登记锁 → 分层验证 → 自动 Release 打包 → 安装包/签名/版本号/完整性校验 → 交付安装包路径、SHA-256 与完整测试报告」，正常流程中**禁止询问是否继续测试、是否构建、是否打包**。
- 仅在需要用户提供 API Key/签名密钥（含 `%USERPROFILE%\.purecloud-release\` 凭据无法解密）、可能丢失用户数据（如 `Release\data` 下 SQLite/OpenList 数据）、破坏性或不可逆迁移、无法安全解决的签名/兼容性问题时暂停请求授权；普通构建失败须自行诊断修复并重试。

## 1. 不可变应用身份、签名与版本锁
- **Android `applicationId`**：`com.cloudglass.app`（禁止修改）。
- **Windows / Tauri `identifier`**：`com.cloudglass.app`（工程目录固定于 `F:\Pure series\PureCloud`）。
- **Android 正式签名证书 SHA-256 锁**：`89b222e42433eef2220abd28218d53b41380fef57e804cfd340e2a9b429820c1`（别名 `cloudglass`）。
  - 仓外工作目录：`%USERPROFILE%\.purecloud-release\`（凭据经 Windows DPAPI 或环境变量注入，严禁硬编码明文密码，严禁依赖 `.cache/`，严禁缺密钥静默产出未签名包）。
- **版本号政策**：对外文件名保持简洁固定（`PureCloud-win64.exe`、`PureCloud-android-arm64.apk`），内部 `versionCode` 由 `release/build_history.json` 单调递增分配（严格 `> 1000000`），确保 Android 原地无损覆盖升级。

## 2. 架构墙、同步契约与核心业务红线
- **零 AppData 污染**：Windows 运行态数据、SQLite DB、OpenList 缓存必须位于 `F:\Pure series\PureCloud\Release\data`（Android 位于 `filesDir/openlist`），严禁写入 `C:\Users\...\AppData` 或调用 `dirs::data_dir`。
- **进程与网络隔离**：Windows 子进程 `openlist.exe` / `ffmpeg` / `yt-dlp` 必须通过 `WinJobObject` 绑定销毁；国内网盘（夸克、阿里云盘）强制走 `NO_PROXY` 满速直连，外网 Google Drive 自动感知系统/手动代理。
- **SyncHub 跨端契约锁**：`/v1/health`、`MountedDriveSummary`（`kind`/`status`/`disabled`/`status_message`）、对象型 `auth_warnings`、`/v1/fs/list?refresh=1`、`/v1/sync/watch` 持久化单调 `revision` 及 `since_rev > current_rev` 立即自愈，受 `contracts/golden_fixtures/` 与 `contract_golden_test.rs` 双向锁保护。
- **UI 性能红线**：严禁引入 `backdrop-filter: blur(...)`、`-webkit-backdrop-filter` 或 Tailwind `backdrop-blur-*`；主页零常驻同步闪烁组件；仅对 `transform`/`opacity` 做高频动画。
- **Rust 编译质量门禁**：`src-tauri/Cargo.toml` 已将 `not_unsafe_ptr_arg_deref`、`unused_io_amount`、`if_same_then_else`、`regex_creation_in_loops` 设为 `deny`，禁止新增 `#[allow(...)]` 绕过。

## 3. 日常分层快测命令与 Bug 回归闭环（开发内环）
- **Bug 闭环要求**：遵循根级 [../AGENTS.md](../AGENTS.md) 第 2.5 节七步闭环（发现 → 记入 `../docs/bugs/PC-BUG-*.md` → 独立复现 → 回归测试 → 修复 → 严格区分 Mock / 真实 API / 真实桌面或真机三层验证 → 登记 `feature_map.json` 与 `test_integrity_lock.json`）。
- **自动分层校验（推荐）**：
  ```powershell
  powershell -ExecutionPolicy Bypass -File "..\scripts\verify.ps1" -Project cloud -Auto
  ```
- **单端快速检查命令**：
  - 前端类型检查：`pnpm exec tsc --noEmit`
  - Rust 严格静态分析：`cargo clippy --manifest-path src-tauri/Cargo.toml --lib --bins --tests --no-deps`
  - Rust 单测与契约对拍：`cargo test --manifest-path src-tauri/Cargo.toml --lib --bins`
  - Go 桥接测试：`cd tsbridge; go test ./...`
- 日常改码与调试迭代过程中**禁止**无脑反复触发双端 Release 全量打包；任务收尾的正式打包按第 4 节自动执行。

## 4. 正式发布门禁与归档命令（交付外环）
- 功能开发 / Bug 修复任务通过全部必要门禁后，**自动执行**统一发布门禁脚本（无需等待用户确认；内嵌全量静态检查、单测、递增 `versionCode`、`release_identity_guard.py` 验签校验、旧版归档至 `F:\Pure series\Release\cloud\旧版`）：
  ```powershell
  powershell -ExecutionPolicy Bypass -File "scripts\build-release.ps1" -SkipCloudSync
  ```
- 正式交付目录：`F:\Pure series\Release\cloud\`（含 `PureCloud-win64.exe`、`PureCloud-android-arm64.apk`）；校验失败时脚本物理中止，严禁覆盖既有正式包；Agent 须自行诊断修复后重跑，直至产出通过校验的安装包。
- 打包成功后须核验并报告：安装包完整路径、文件 SHA-256、Android 签名证书 SHA-256 与第 1 节锁一致、`versionCode` 单调递增、`release_identity_guard.py` 结果。
