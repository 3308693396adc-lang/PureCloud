# PureCloud

> **Pure —— 纯净的多网盘聚合与私有同步枢纽（Windows / Android）。**
>
> 属于 [Pure Series](https://github.com/3308693396adc-lang/Pure-Series) 纯净个人数字套件。

**PureCloud** 把你分散在各处的个人网盘收纳进一个克制、干净、无广告的统一工作台，同时作为 Pure Series 的轻量同步枢纽，在你的多台设备之间直接打通数据，不经过任何作者或第三方中转服务器。

---

## 为什么是 PureCloud？

- **纯粹连接，零官方云端**：没有官方账号体系，没有中转云服务，所有文件始终保存在你自己的设备与你自己的网盘中。
- **纯净界面，克制高效**：无广告、无推广弹窗、无臃肿营销入口；主页零常驻转圈与闪烁噪音。
- **干净部署，零系统污染**：Windows 端运行态数据与数据库独立存放在程序数据目录，不污染 `AppData`；子进程随主程序彻底退出，不留后台残留。
- **分流直连，不抢网络**：国内网盘（夸克、阿里云盘等）强制满速直连，海外网盘（Google Drive 等）自动适配代理；内置用户态 Tailscale（`tsnet`）跨设备组网，不与系统 VPN 冲突。

---

## 核心能力

- **多网盘统一聚合**：基于 Rust + OpenList，支持阿里云盘、夸克网盘、百度网盘、Google Drive、WebDAV 等个人网盘统一浏览、管理与检索。
- **跨盘与跨设备传输**：支持网盘间转存、分享链接转存、设备间直传与媒体抓取（内置 `yt-dlp` / `ffmpeg` 支持）。
- **Pure Series 私有同步枢纽（SyncHub）**：向 `PureNote`、`PureRead`、`PureView` 提供统一本地/局域网/用户态 Tailscale 桥接 API（`/v1/health`、`/v1/fs/*`、`/v1/sync/watch`），统一对齐 `Pure Series/` 目录。
- **独立安全凭据**：桥接令牌与管理密码在首次启动时本机随机生成，不同设备完全隔离。

---

## 下载安装

前往本仓库 **[Releases](https://github.com/3308693396adc-lang/PureCloud/releases)** 下载最新版本（Windows 安装包 / Android ARM64 APK），安装前可对照 `PureCloud-SHA256SUMS.txt` 核验校验和。

---

## 隐私与构建说明

- 本仓库与发行安装包经隐私与身份双门禁审计，不含任何预置账号、Cookie、Token 或数据库。
- 开发、分层验证与正式发布规范见 `AGENTS.md` 与 [Pure Series 总纲](https://github.com/3308693396adc-lang/Pure-Series)。
