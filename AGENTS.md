# PureCloud 开发、测试与发布规范 (AGENTS.md)

> 继承根级总纲 [../AGENTS.md](../AGENTS.md) 与统一同步契约 [../PURE_SERIES_SYNC_CONTRACT.md](../PURE_SERIES_SYNC_CONTRACT.md)。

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

## 3. 日常分层快测命令（开发内环）
- **自动分层校验（推荐）**：
  ```powershell
  powershell -ExecutionPolicy Bypass -File "..\scripts\verify.ps1" -Project cloud -Auto
  ```
- **单端快速检查命令**：
  - 前端类型检查：`pnpm exec tsc --noEmit`
  - Rust 严格静态分析：`cargo clippy --manifest-path src-tauri/Cargo.toml --lib --bins --tests --no-deps`
  - Rust 单测与契约对拍：`cargo test --manifest-path src-tauri/Cargo.toml --lib --bins`
  - Go 桥接测试：`cd tsbridge; go test ./...`
- 日常改码与调试**禁止**无脑触发双端 Release 全量打包。

## 4. 正式发布门禁与归档命令（交付外环）
- 仅在阶段开发收口准备交付安装包时执行统一发布门禁脚本（内嵌全量静态检查、单测、递增 `versionCode`、`release_identity_guard.py` 验签校验、旧版归档至 `F:\Pure series\Release\cloud\旧版`）：
  ```powershell
  powershell -ExecutionPolicy Bypass -File "scripts\build-release.ps1" -SkipCloudSync
  ```
- 正式交付目录：`F:\Pure series\Release\cloud\`（含 `PureCloud-win64.exe`、`PureCloud-android-arm64.apk`）；校验失败时脚本物理中止，严禁覆盖既有正式包。
