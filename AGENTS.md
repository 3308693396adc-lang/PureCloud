# PureCloud Workspace Rules

## 1. Path & Portability Invariants (CRITICAL)
- Project root MUST remain in `F:\Pure series\PureCloud`.
- All build artifacts (portable Windows `.exe` and Android `.apk`) MUST be exported/copied to `F:\Pure series\PureCloud\Release` (`PureCloud.exe` and `PureCloud-android-arm64.apk`), AND the latest unversioned pair (`PureCloud-win64.exe` and `PureCloud-android-arm64.apk`) MUST be published to `F:\Pure series\Release\cloud`, moving any replaced older installers into `F:\Pure series\Release\cloud\旧版`.
- Embedded OpenList runtime data, SQLite DB, and temp transfer buffers MUST use `F:\Pure series\PureCloud\Release\data` on Windows (and app-private `filesDir/openlist` on Android). NEVER write app data or caches to `C:\Users\...\AppData`.
- Ensure the Windows Desktop contains the folder shortcut `Pure series.lnk` pointing to `F:\Pure series`.

## 2. Tech Stack & Engine Architecture
- Framework: **Tauri v2** (Rust 2021+) + **React 19 + TypeScript + Vite + Tailwind CSS + Framer Motion + Lucide Icons**.
- Storage Core: **Embedded OpenList (`v4.2.9` or latest lite release)** running locally on `127.0.0.1:5244` (with automatic fallback port selection if occupied).
  - **Windows**: Spawn `openlist.exe server --data <F:\Pure series\PureCloud\Release\data>` cleanly via Rust with Win32 Job Object binding so `openlist.exe` terminates immediately when the window closes (zero background orphan processes).
  - **Android**: Bundle `openlist-android-arm64` as `jniLibs/arm64-v8a/libopenlist.so` (`android:extractNativeLibs="true"`), start via Kotlin `ProcessBuilder` inside an Android Foreground Service during active use/transfers, and shut down cleanly on exit.

## 3. VPN & Split-Proxy Routing
- User manually enables VPN on Windows/Android when using Google Drive.
- On Windows, Rust MUST inspect Registry `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings` (`ProxyEnable` & `ProxyServer`) plus an optional manual proxy field in Settings.
- When a local proxy is detected, inject `HTTP_PROXY` and `HTTPS_PROXY` into the OpenList child process AND strictly enforce `NO_PROXY="localhost,127.0.0.1,.aliyundrive.com,.alipan.com,.quark.cn,.uc.cn"` so Aliyun Drive and Quark Drive always run direct at full domestic speed.
- Probe Google Drive reachability non-blockingly: if VPN is off, show a subtle glass status pill ("未检测到 VPN · 谷歌网盘待连接") while keeping Aliyun & Quark fully responsive.

## 4. Apple Liquid Glass UI & 120Hz Performance Specification
- Implement **Pure White Base · Clear Optical Liquid Glass · Dynamic Ink Accent (纯净白底 · 清透无色光学液态玻璃 · 可替换主色黑字/黑图标)** aesthetics:
  - **Fixed Pure White Base & Dark System Icons**: Keep global page canvas fixed to crisp porcelain white (`#FFFFFF` to `#F8F9FA`) with dark Android status/navigation bar icons (`isAppearanceLightStatusBars = true`).
  - **Zero Frosted Blur**: Strictly NO `backdrop-filter: blur(...)`, `-webkit-backdrop-filter`, or Tailwind `backdrop-blur-*`, and NO colorful neon background blobs.
  - **Clear Colorless Crystal Lens Optics**: Rely on pure-white specular rim highlights, subtle water-droplet `inset` refraction shadows, soft ambient elevation shadows (`rgba(0,0,0,0.06)`), and lightweight `color-interpolation-filters="sRGB"` SVG edge refraction (`feTurbulence` + `feDisplacementMap`) strictly limited to persistent floating shells (top nav pill, floating Transfer Basket, drawers/modals — NEVER per file row).
  - **Dynamic Ink / Accent Color Engine**: Default all titles, file/drive names, line icons, active pill indicators, and primary actions to crisp Obsidian Black (`#09090B`), with secondary labels (`60%`) and dividers (`10%~12%`) derived via `--cg-ink` / `--cg-ink-rgb` alpha channels. Support instant live switching and persistent saving in **Settings -> Appearance (外观设置)** with 6 presets (`#09090B` 纯正曜石黑, `#3A3A3C` 深空钛灰, `#0047AB` 克莱因蓝, `#0F5132` 松石墨绿, `#721C24` 勃艮第酒红, `#4A148C` 皇家暗紫) plus custom Color Picker + HEX input with automatic white-background contrast protection.
  - **Native 120Hz Fluidity**: Animate ONLY `transform` and `opacity` (no `layout`/`layoutId` reflow or `height`/`box-shadow` frame animations), unlock Android 120Hz refresh rate + hardware layer WebView, enforce `touch-action: manipulation` with `<80ms` `scale(0.97)` tap feedback, virtualize file lists with LRU instant directory cache (Stale-While-Revalidate + prefetch), and throttle Rust transfer progress IPC to `100ms~150ms`.

## 5. Cross-Cloud Safe Move & Core Features
- Single-pane clean file browser with drive filter pills (全部 / 阿里云盘 / 夸克网盘 / Google Drive), breadcrumb bar, grid/list toggle, and instant media preview (image lightbox + streaming video/audio).
- **Transfer Basket**: Collect items across drives -> switch to target directory -> execute Rust-driven chunked streaming copy (stream download -> memory ring buffer -> stream upload) -> verify size/hash -> delete source on Move. Include pause/resume, concurrency cap (default 2), and conflict handling.
- **One-Scan Sync**: Export encrypted OpenList storage credentials on Windows via local LAN QR code / encrypted file so the Android app imports all 3 drives in one scan.

## 6. Auto-Build & Release Archiving Policy (CRITICAL — MANDATORY AFTER EVERY CODE CHANGE)
- **Auto-Build Both Platforms Without Asking**: After EVERY code or feature modification to PureCloud, ALWAYS automatically build BOTH the Windows portable `.exe` (`pnpm tauri build --no-bundle`) AND the Android arm64 `.apk` (`pnpm tauri android build --apk --target aarch64`, or Gradle `assembleArm64Release` / `assembleUniversalRelease` after `pnpm build` + Rust arm64 build) and run `scripts/archive-release.ps1` without waiting for the user to ask.
- **No Version Bumping Required**: Do NOT increment or stamp version numbers into installer filenames. Always output clean fixed filenames:
  - Windows: `PureCloud-win64.exe`
  - Android: `PureCloud-android-arm64.apk`
- **Publish & Archive Old Builds (`F:\Pure series\Release\cloud` + `旧版`)**:
  - Publish the latest `PureCloud-win64.exe` and `PureCloud-android-arm64.apk` directly into `F:\Pure series\Release\cloud`, replacing the previous version.
  - Before replacing, ALWAYS move any existing older PureCloud/CloudGlass `.exe` and `.apk` installers in `F:\Pure series\Release\cloud` into the sibling folder `F:\Pure series\Release\cloud\旧版` (creating `旧版` if missing, and appending a modification timestamp suffix if a file with the same name already exists in `旧版` so no historical installer is ever overwritten or lost).
  - Verify exact byte-size match (and embedded `assets/index-` production bundle check for Windows `.exe`) before finalizing the swap.
  - Also update the local convenience copies in `F:\Pure series\PureCloud\Release\PureCloud.exe` and `F:\Pure series\PureCloud\Release\PureCloud-android-arm64.apk`, and best-effort sync `PureCloud-android-arm64.apk` via `scripts/sync-apk-to-cloud.ps1` without failing the local release if offline.
