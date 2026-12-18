import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, "..");

const syncModal = fs.readFileSync(
  path.join(root, "src/components/Sync/SyncModal.tsx"),
  "utf8"
);
const cloudTypes = fs.readFileSync(
  path.join(root, "src/types/cloud.ts"),
  "utf8"
);
const appTsx = fs.readFileSync(path.join(root, "src/App.tsx"), "utf8");
const playerKt = fs.readFileSync(
  path.join(
    root,
    "src-tauri/gen/android/app/src/main/java/com/cloudglass/app/NativeVideoPlayerOverlay.kt"
  ),
  "utf8"
);

// 1. 6 位短同步码、候选地址、压缩离线码字段与会话复用校验
assert.match(cloudTypes, /short_code:\s*string;/, "LanSyncSessionInfo 必须暴露 short_code");
assert.match(
  cloudTypes,
  /offline_code_full\?:\s*string;/,
  "LanSyncSessionInfo 必须暴露 offline_code_full"
);
assert.match(
  syncModal,
  /sync_get_lan_status[\s\S]*existing\.expires_in_secs > 15/,
  "打开同步弹窗应复用未过期活跃会话，避免销毁刚复制的同步码"
);
assert.match(
  syncModal,
  /const sessionActive = Boolean\(session\?\.active\);[\s\S]*\[open,\s*tab,\s*sessionActive\]/,
  "轮询定时器依赖必须收敛为 sessionActive 布尔值，禁止依赖整个 session 对象反复重建定时器"
);
assert.match(
  syncModal,
  /formatShortCodeDisplay\(session\.short_code\)/,
  "生成页签必须醒目展示 6 位短同步码"
);
assert.match(
  syncModal,
  /includeVideoCookiesOffline/,
  "离线同步码必须提供是否包含视频站点 Cookie 的轻量化切换"
);
assert.match(
  syncModal,
  /hostHint:\s*hint\.length > 0 \? hint : null/,
  "导入页签必须支持可选跨子网 hostHint 透传"
);
assert.match(
  syncModal,
  /cloudBackupTargets[\s\S]*selectedBackupMount/,
  "云端备份必须支持选择任意已挂载云盘，不再写死 Google Drive"
);
assert.match(
  appTsx,
  /<SyncModal[\s\S]*drives=\{drives\}/,
  "App.tsx 必须将已挂载网盘列表 drives 传递给 SyncModal"
);
assert.doesNotMatch(
  syncModal,
  /backdrop-filter:\s*blur|backdrop-blur-/,
  "严禁引入高耗性能的 backdrop-filter: blur"
);

// 2. Android 原生播放器 MPEG-TS 尾部大窗口搜索与后台时长补全即时刷新校验
assert.match(
  playerKt,
  /DefaultExtractorsFactory\(\)[\s\S]*\.setConstantBitrateSeekingEnabled\(true\)[\s\S]*\.setConstantBitrateSeekingAlwaysEnabled\(true\)[\s\S]*\.setTsExtractorTimestampSearchBytes\(1024 \* 1024\)/,
  "ExoPlayer 必须启用 1MB TS 尾部时间戳搜索窗口与全时 CBR 寻址以兼容存量 .ts-in-.mp4 视频"
);
assert.match(
  playerKt,
  /fun mergeExtraSources[\s\S]*durationTimeText\?\.text = formatClock\(duration\)/,
  "后台补全时长到达后必须立即刷新播放器右下角总时长文案"
);
assert.match(
  playerKt,
  /fun mergeExtraSources[\s\S]*maybeSwitchToSeekableSource\(p,/,
  "后台多清晰度到达后若原画不可拖动或无时长必须立即触发可寻址源切换检查"
);

console.log("PC-BUG-016 frontend sync & Android player regression tests passed.");
