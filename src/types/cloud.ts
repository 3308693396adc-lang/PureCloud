export type CloudDriveKind =
  | "aliyun"
  | "quark"
  | "gdrive"
  | "local"
  | "computer"
  | "baidu"
  | "pan123"
  | "pan115"
  | "onedrive"
  | "tianyi"
  | "pikpak"
  | "webdav"
  | "other";

export type CoreDriveBrand = "aliyun" | "quark" | "gdrive" | "baidu" | "pan123";

/** 一等公民核心网盘（导航菜单、网盘管理标签页、中转栏品牌徽章均按此顺序展示） */
export const CORE_DRIVE_BRANDS: readonly CoreDriveBrand[] = [
  "aliyun",
  "quark",
  "gdrive",
  "baidu",
  "pan123",
];

export function isCoreDriveBrand(value: unknown): value is CoreDriveBrand {
  return (
    typeof value === "string" &&
    (CORE_DRIVE_BRANDS as readonly string[]).includes(value)
  );
}

export type DriveTabFilter = "all" | CoreDriveBrand | "local" | "computer" | string;

export type FileCategory =
  | "folder"
  | "image"
  | "video"
  | "audio"
  | "document"
  | "code"
  | "archive"
  | "other";

export interface MountedDriveSummary {
  id: number;
  mount_path: string;
  driver: string;
  kind: CloudDriveKind;
  remark: string;
  status: string;
  disabled: boolean;
  order: number;
  modified: string;
  show_on_home?: boolean;
  auth_expired?: boolean;
  status_message?: string;
}

export interface BaiduAuthStatus {
  configured: boolean;
  nickname: string;
  vip_label: string;
  has_bduss: boolean;
  has_stoken: boolean;
  updated_at: string;
}

export interface OpenListDriverField {
  name: string;
  field_type: string;
  default_value: string;
  options: string;
  required: boolean;
  help: string;
}

export interface OpenListDriverTemplate {
  driver_name: string;
  default_mount_path: string;
  label: string;
  fields: OpenListDriverField[];
}

export interface MountGenericDriveInput {
  mount_path: string;
  driver: string;
  remark?: string | null;
  order?: number | null;
  web_proxy?: boolean | null;
  webdav_policy?: string | null;
  addition: Record<string, unknown>;
  show_on_home?: boolean | null;
}

export interface VideoQualitySource {
  id: string;
  label: string;
  sub_label: string;
  badge: string;
  url: string;
  is_hls: boolean;
  is_featured: boolean;
  hdr_enhance: boolean;
  container_ext: string;
  fps: number;
  size_bytes: number;
  width: number;
  height: number;
  is_raw_source?: boolean;
  is_compat_transcode?: boolean;
}

export interface VideoPlaySourcesResponse {
  default_source_id: string;
  drive_kind: CloudDriveKind;
  quark_svip_unlocked: boolean;
  audio_note: string;
  sources: VideoQualitySource[];
  duration_sec?: number | null;
}

export interface VideoFastStartResponse {
  instant_url: string;
  instant_source_id: string;
  instant_label: string;
  instant_sub_label: string;
  drive_kind: CloudDriveKind;
  container_ext: string;
  web_native_friendly: boolean;
  is_ffmpeg_compat?: boolean;
  duration_sec?: number | null;
  cached_sources: VideoPlaySourcesResponse | null;
}

export interface FsEntry {
  initialPage?: number;
  offlinePath?: string;
  libraryOpen?: boolean;
  name: string;
  full_path: string;
  size: number;
  is_dir: boolean;
  modified: string;
  created: string;
  thumb: string;
  sign: string;
  category: FileCategory;
  drive_kind: CloudDriveKind;
  stream_url: string;
}

export interface FsListResponse {
  path: string;
  total: number;
  provider: string;
  readme: string;
  write: boolean;
  items: FsEntry[];
}

export interface QuarkQrStartResult {
  qr_token: string;
  qr_url: string;
}

export interface QuarkQrPollResult {
  state: "pending" | "confirmed" | "expired" | string;
  cookie: string | null;
  nickname: string | null;
  message: string;
}

export interface GoogleLoopbackStartResult {
  session_id: string;
  auth_url: string;
  redirect_uri: string;
  port: number;
}

export interface GoogleLoopbackPollResult {
  state: "pending" | "exchanging" | "completed" | "failed" | "cancelled" | string;
  refresh_token: string | null;
  error: string | null;
  message: string;
}

export interface GoogleDriveReauthStartResult {
  drive_id: number;
  mount_path: string;
  remark: string;
  mode: "loopback" | "online_api" | string;
  session: GoogleLoopbackStartResult | null;
  online_token_url: string | null;
  message: string;
}

declare global {
  interface Window {
    CloudGlassAndroid?: {
      openExternalUrl: (url: string) => boolean;
      copyToClipboard: (text: string) => boolean;
      readFromClipboard?: () => string | null;
      setThemeColor?: (hex: string) => boolean;
      syncThemePalette?: (mode: string, top: string, bottom: string, accent: string) => boolean;
      syncThemeMode?: (mode: string) => boolean;
      getSafeAreaInsetsJson?: () => string;
      notifyFirstPaintReady?: () => boolean;
      reassertMaxRefreshRate?: () => number;
      openVideoAuthLogin?: (url: string, siteKey: string, siteTitle: string) => boolean;
      openExternalVideoPlayer?: (url: string, title: string) => boolean;
      openNativeVideoPlayer?: (payloadJson: string) => boolean;
      updateNativeVideoSources?: (payloadJson: string) => boolean;
      updateNativeSubtitles?: (payloadJson: string) => boolean;
      closeNativeVideoPlayer?: () => boolean;
      setImmersiveFullscreen?: (enabled: boolean, landscape: boolean) => boolean;
      haptic?: (style: string) => boolean;
      check_local_storage_permission?: () => boolean;
      checkLocalStoragePermission?: () => boolean;
      request_local_storage_permission?: () => boolean;
      requestLocalStoragePermission?: () => boolean;
    };
    __onAndroidVideoCookiesCaptured?: (cookiesJson: string, siteKey: string) => void;
    __onAndroidBaiduCookiesCaptured?: (cookiesJson: string) => void;
    __onAndroidStoragePermissionChanged?: (granted: boolean) => void;
    __onAndroidNativeVideoEvent?: (payloadJson: string) => void;
  }
}

export interface ComputerRemoteConfigDto {
  host: string;
  port: number;
  protocol: "openlist" | "webdav" | string;
  username: string;
  password: string;
  token: string;
  root_folder_path: string;
  use_embedded_tailscale?: boolean;
  embedded_ts_hostname?: string;
}

export interface EmbeddedTailscalePeerDto {
  id: string;
  hostname: string;
  dns_name: string;
  ip: string;
  os: string;
  online: boolean;
  same_account?: boolean;
  cur_addr: string;
  relay: string;
}

export interface UnifiedPeerSummary {
  ip: string;
  hostname: string;
  dns_name: string;
  os: string;
  online: boolean;
  same_account: boolean;
  is_desktop: boolean;
  relay: string;
}

export interface UnifiedConnectedPeer {
  ip: string;
  port: number;
  hostname: string;
  os: string;
  is_desktop: boolean;
  files_port: number;
  drives_count: number;
}

export interface UnifiedSyncStatusDto {
  tailscale_available: boolean;
  tailscale_logged_in: boolean;
  tailscale_running: boolean;
  tailscale_state: string;
  self_hostname: string;
  self_ip: string;
  tailnet_name: string;
  auth_url: string;
  mode: string;
  connected_peer: UnifiedConnectedPeer | null;
  same_account_peers: UnifiedPeerSummary[];
  computer_configured: boolean;
  computer_host: string;
  last_error: string;
}

export interface EmbeddedTailscaleStatusDto {
  available: boolean;
  state: string;
  backend_state: string;
  logged_in: boolean;
  running: boolean;
  self_ip: string;
  self_dns_name: string;
  hostname: string;
  tailnet_name: string;
  auth_url: string;
  control_port: number;
  proxy_port: number;
  target_host: string;
  target_port: number;
  peers: EmbeddedTailscalePeerDto[];
  last_error: string;
}

export interface DesktopSharedFolderDto {
  name: string;
  mount_path: string;
  local_path: string;
  enabled: boolean;
}

export interface DesktopTailscaleShareConfigDto {
  allow_remote_access: boolean;
  preferred_listen_ip: string;
  shared_folders: DesktopSharedFolderDto[];
}

export interface LocalMountEntryDto {
  name: string;
  mount_path: string;
  local_path: string;
  enabled: boolean;
}

export interface DeviceBridgeConfigDto {
  local_root_path: string;
  local_mounts?: LocalMountEntryDto[];
  computer_remote: ComputerRemoteConfigDto;
  desktop_tailscale_share: DesktopTailscaleShareConfigDto;
  default_android_local_path: string;
  is_android: boolean;
  active_port: number;
  admin_token_preview: string;
  openlist_admin_password: string;
}

export interface ComputerConnectionTestResultDto {
  ok: boolean;
  latency_ms: number;
  resolved_url: string;
  driver_hint: string;
  message: string;
  detail: string;
}

export interface EnsureComputerMountResultDto {
  configured: boolean;
  mounted: boolean;
  drive: MountedDriveSummary | null;
  latency_ms: number;
  error: string | null;
}

export interface TailscaleInterfaceDto {
  name: string;
  ip: string;
  is_tailscale_cgnat: boolean;
  is_lan: boolean;
}

export interface WindowsDriveDto {
  letter: string;
  mount_path: string;
  root_path: string;
  label: string;
}

export type TransferOperation = "copy" | "move";

export type ConflictPolicy = "rename" | "skip" | "overwrite";

export type TransferTaskState =
  | "queued"
  | "transferring"
  | "verifying"
  | "paused"
  | "completed"
  | "skipped"
  | "failed"
  | "cancelled";

export interface BasketInputItem {
  name: string;
  full_path: string;
  size: number;
  is_dir: boolean;
  drive_kind: CloudDriveKind;
}

/** 中转栏 VFS 已挂载条目（覆盖阿里云盘 / 夸克 / Google Drive / Local / Computer，严格携带完整挂载前缀） */
export interface CloudStagingItem {
  id: string;
  kind: "vfs";
  provider: "aliyun" | "quark" | "gdrive" | "local" | "computer" | CloudDriveKind;
  srcDir: string;
  name: string;
  fullPath: string;
  size: number;
  isDir: boolean;
}

/** 中转栏外部未挂载导入项（系统拖拽、文件选择器 `File` 句柄或扫描临时 PDF，与 OpenList `/local` 严格隔离） */
export interface LocalStagingItem {
  id: string;
  kind: "external";
  localPath?: string;
  file?: File;
  name: string;
  size: number;
  isDir: boolean;
}

export type StagingItem = CloudStagingItem | LocalStagingItem;

export type StagingRunState =
  | "idle"
  | "queued"
  | "running"
  | "verifying"
  | "completed"
  | "skipped"
  | "failed";

export interface LocalPathStatDto {
  local_path: string;
  name: string;
  size: number;
  is_dir: boolean;
}

export interface StagingItemOutcome {
  id: string;
  state: "completed" | "skipped" | "failed" | string;
  dstFullPath: string | null;
  transferredBytes: number;
  usedRustFallback: boolean;
  error: string | null;
}

export interface StagingProgressEvent {
  itemId: string;
  state: StagingRunState;
  progressPct: number;
  transferredBytes: number;
  totalBytes: number;
  speedBps: number;
  message: string | null;
  error: string | null;
  dstFullPath: string | null;
}

export interface WebStreamStartResult {
  sessionId: string | null;
  skipped: boolean;
  dstFullPath: string | null;
}

export interface OpenListCopyTaskDto {
  id: string;
  name: string;
  /** OpenList 原始数值状态码（明确 stateNum === 2 才判定为 Copy 成功） */
  stateNum: number | null;
  normalizedState: "queued" | "running" | "completed" | "failed" | string;
  progress: number;
  statusText: string;
  error: string;
  inDone: boolean;
}

export interface OpenListCopySubmittedItem {
  itemId: string;
  state: "queued" | "skipped" | "failed" | string;
  taskId: string | null;
  copyDstDir: string;
  finalDstDir: string;
  renameTo: string | null;
  tempSubDir: string | null;
  error: string | null;
}

export interface OpenListCopySubmitResponse {
  beforeTaskIds: string[];
  items: OpenListCopySubmittedItem[];
}

export interface OpenListCopyPollResponse {
  tasks: OpenListCopyTaskDto[];
}

export interface StagingFinalizeResult {
  ok: boolean;
  sourceDeleted: boolean;
  finalDstPath: string;
  error: string | null;
}

export type CloudCopyJobState =
  | "scanning"
  | "queued"
  | "running"
  | "verifying"
  | "completed"
  | "skipped"
  | "failed"
  | "cancelled";

/** Rust 后台跨盘显式目录树拷贝/安全移动协程实时快照（对应 cloud_copy_guard::CloudCopyJobSnapshot） */
export interface CloudCopyJobSnapshot {
  jobId: string;
  stagingItemId: string;
  name: string;
  provider: CloudDriveKind;
  srcDir: string;
  fullPath: string;
  dstDir: string;
  targetRootPath: string;
  renameTo: string | null;
  size: number;
  isDir: boolean;
  operation: TransferOperation;
  conflictPolicy: ConflictPolicy;
  state: CloudCopyJobState | string;
  progress: number;
  speedBps?: number;
  statusText: string;
  error: string | null;
  filesDone: number;
  filesTotal: number;
  filesFailed: number;
  verifiedFiles: number;
  sourceDeleted: boolean;
  sameDriveFastMove?: boolean;
  circuitBroken: boolean;
  mismatchDetails: string[];
  createdAt: number;
}

/**
 * 规范化云端路径（统一 `/` 开头、合并多余斜杠、去除末尾多余 `/`）
 */
export function normalizeCloudPath(rawPath: string): string {
  const cleaned = (rawPath || "")
    .trim()
    .replace(/\\/g, "/")
    .replace(/\/+/g, "/")
    .replace(/\/+$/, "");
  if (!cleaned || cleaned === "/") return "/";
  return cleaned.startsWith("/") ? cleaned : `/${cleaned}`;
}

/**
 * 提取 OpenList 挂载点根路径：
 * - 优先按已缓存挂载点列表进行最长前缀匹配；
 * - 未提供或未命中时，回退提取第一段路径（如 `/aliyun/study` -> `/aliyun`，`/aliyun` -> `/aliyun`）；
 * - 根路径 `/` 或空路径返回 `null`。
 */
export function getMountRoot(
  rawPath: string,
  mountPaths?: string[]
): string | null {
  const norm = normalizeCloudPath(rawPath);
  if (norm === "/") return null;

  if (mountPaths && mountPaths.length > 0) {
    let bestMount: string | null = null;
    for (const rawMount of mountPaths) {
      const m = normalizeCloudPath(rawMount);
      if (m === "/") continue;
      if (norm === m || norm.startsWith(`${m}/`)) {
        if (!bestMount || m.length > bestMount.length) {
          bestMount = m;
        }
      }
    }
    if (bestMount) return bestMount;
  }

  const firstSeg = norm.split("/").filter(Boolean)[0];
  return firstSeg ? `/${firstSeg}` : null;
}

/**
 * 精准同盘判定函数：当且仅当 `getMountRoot(srcDir) === getMountRoot(dstDir)` 且非空时返回 `true`。
 */
export function isSameDrive(
  srcDir: string,
  dstDir: string,
  mountPaths?: string[]
): boolean {
  const srcRoot = getMountRoot(srcDir, mountPaths);
  const dstRoot = getMountRoot(dstDir, mountPaths);
  return srcRoot !== null && dstRoot !== null && srcRoot === dstRoot;
}

const KNOWN_CORE_MOUNTS: Record<
  "aliyun" | "quark" | "gdrive" | "local" | "computer",
  string
> = {
  aliyun: "/aliyun",
  quark: "/quark",
  gdrive: "/gdrive",
  local: "/local",
  computer: "/computer",
};

/**
 * 规范化并校验 OpenList VFS 条目路径，生成包含完整虚拟挂载前缀（如 `/quark/...`、`/local/...`、`/computer/...`）的 `CloudStagingItem`
 */
export function buildCloudStagingItem(
  entry: FsEntry,
  drives?: MountedDriveSummary[]
): CloudStagingItem | null {
  const cleanRaw = entry.full_path
    .trim()
    .replace(/\\/g, "/")
    .replace(/\/+/g, "/")
    .replace(/\/$/, "");
  if (!cleanRaw || cleanRaw === "/") return null;

  let fullPath = cleanRaw.startsWith("/") ? cleanRaw : `/${cleanRaw}`;
  const provider = entry.drive_kind;

  // 校验首段是否包含有效挂载点前缀；若被意外截断则根据 provider 或已挂载列表补全
  const knownMounts = new Set<string>([
    "/aliyun",
    "/quark",
    "/gdrive",
    "/local",
    "/computer",
  ]);
  if (drives) {
    for (const d of drives) {
      if (d.mount_path) {
        knownMounts.add(d.mount_path.replace(/\/$/, ""));
      }
    }
  }

  const segs = fullPath.split("/").filter(Boolean);
  if (segs.length === 0) return null;
  const firstMountCandidate = `/${segs[0]}`;

  if (!knownMounts.has(firstMountCandidate)) {
    const fallbackMount =
      provider === "aliyun" ||
      provider === "quark" ||
      provider === "gdrive" ||
      provider === "local" ||
      provider === "computer"
        ? KNOWN_CORE_MOUNTS[provider]
        : drives?.find((d) => d.kind === provider)?.mount_path?.replace(/\/$/, "") ??
          null;
    if (fallbackMount) {
      fullPath = `${fallbackMount}${fullPath}`;
    }
  }

  // 拦截整块网盘挂载根目录自身被误加入中转栏
  if (knownMounts.has(fullPath)) {
    return null;
  }

  const lastSlash = fullPath.lastIndexOf("/");
  if (lastSlash <= 0) {
    // 缺失挂载前缀的孤立单段路径不合法
    return null;
  }

  const srcDir = fullPath.slice(0, lastSlash);
  const name = entry.name || fullPath.slice(lastSlash + 1);

  return {
    id: `vfs:${fullPath}`,
    kind: "vfs",
    provider,
    srcDir,
    name,
    fullPath,
    size: entry.size || 0,
    isDir: Boolean(entry.is_dir),
  };
}

export interface TransferTaskItem {
  id: string;
  name: string;
  src_path: string;
  dst_dir: string;
  dst_full_path: string;
  is_dir: boolean;
  src_drive: CloudDriveKind;
  operation: TransferOperation;
  conflict_policy: ConflictPolicy;
  state: TransferTaskState;
  video_ingest_stage?:
    | "downloading"
    | "processing"
    | "uploading"
    | "downloading_subtitles"
    | "saving_subtitles";
  video_subtitle_notice?: string;
  total_bytes: number;
  transferred_bytes: number;
  speed_bps: number;
  verified: boolean;
  source_deleted: boolean;
  sha256_hex: string | null;
  error: string | null;
  sub_files_done: number;
  sub_files_total: number;
}

export interface TransferQueueSnapshot {
  concurrency_limit: number;
  active_count: number;
  total_speed_bps: number;
  tasks: TransferTaskItem[];
}

export function formatSpeed(bps: number): string {
  if (!bps || bps <= 0) return "0 B/s";
  return `${formatBytes(bps)}/s`;
}

export interface LanSyncSessionInfo {
  active: boolean;
  short_code: string;
  qr_text: string;
  lan_url: string;
  lan_ip: string;
  lan_candidates?: string[];
  discovery_available?: boolean;
  port: number;
  drives_count: number;
  drive_names: string[];
  video_cookie_count: number;
  video_cookie_sites: string[];
  includes_preferences: boolean;
  expires_in_secs: number;
  pulled_count: number;
  offline_code: string;
  offline_code_full?: string;
}

export interface SyncedAppPreferences {
  ink_color: string;
  theme_mode?: "light" | "dark" | string;
  default_conflict_policy: string;
  auto_clear_completed: boolean;
  transfer_concurrency: number;
  file_sort_by: string;
  file_sort_order: string;
  default_video_quality: string;
  default_video_dir: string;
  hidden_drive_mounts: string[];
  startup_behavior?: string;
  startup_custom_path?: string;
  drive_order?: string[];
  frontend_prefs?: Record<string, string>;
}

export interface SyncImportReport {
  imported_count: number;
  created_count: number;
  updated_count: number;
  drive_paths: string[];
  synced_cookie_count: number;
  synced_cookie_sites: string[];
  preferences_synced: boolean;
  applied_preferences?: SyncedAppPreferences | null;
  applied_sync_root?: string;
  computer_connected?: boolean;
  source_os: string;
  exported_at: string;
}

export interface VaultExportResult {
  encrypted_blob: string;
  saved_path: string;
  drives_count: number;
  video_cookie_count: number;
  video_cookie_sites: string[];
}

/** 120Hz 临界阻尼原生丝滑动效曲线（仅驱动 GPU transform / opacity，零震荡抖动） */
export const SPRING_LIQUID = {
  type: "spring",
  stiffness: 420,
  damping: 36,
  mass: 0.78,
} as const;

export const SPRING_BOUNCY = {
  type: "spring",
  stiffness: 460,
  damping: 34,
  mass: 0.72,
} as const;

/** 侧边导航抽屉与全屏浮层：原生临界过阻尼，跟手减速停稳、零回弹发涩 */
export const SPRING_DRAWER = {
  type: "spring",
  stiffness: 360,
  damping: 38,
  mass: 0.78,
} as const;

/** 弹窗 / 底部动作面板：干脆顺滑过渡，零卡顿震荡 */
export const SPRING_SHEET_ELASTIC = {
  type: "spring",
  stiffness: 390,
  damping: 36,
  mass: 0.76,
} as const;

/** 气泡菜单 / 搜索舱 / 工具切换：轻快干脆微交互 */
export const SPRING_POPOVER = {
  type: "spring",
  stiffness: 480,
  damping: 36,
  mass: 0.68,
} as const;

export const SPRING_PAGE = {
  duration: 0.18,
  ease: [0.22, 1, 0.36, 1],
} as const;

export const DRIVE_META: Record<
  CoreDriveBrand,
  {
    label: string;
    shortLabel: string;
    mountPath: string;
    tagline: string;
  }
> = {
  aliyun: {
    label: "阿里云盘",
    shortLabel: "阿里云盘",
    mountPath: "/aliyun",
    tagline: "国内高速直连",
  },
  quark: {
    label: "夸克网盘",
    shortLabel: "夸克网盘",
    mountPath: "/quark",
    tagline: "支持扫码快速登录",
  },
  gdrive: {
    label: "Google Drive",
    shortLabel: "Google Drive",
    mountPath: "/gdrive",
    tagline: "需开启 VPN 访问",
  },
  baidu: {
    label: "百度网盘",
    shortLabel: "百度网盘",
    mountPath: "/baidu",
    tagline: "国内高速直连 · 支持跨盘中转",
  },
  pan123: {
    label: "123云盘",
    shortLabel: "123云盘",
    mountPath: "/123pan",
    tagline: "国内高速直连 · 支持跨盘中转",
  },
};

/**
 * 解析核心网盘的实际挂载根路径：
 * - 阿里 / 夸克 / Google 固定为预设路径（与既有行为完全一致）；
 * - 百度 / 123 兼容用户曾在「通用驱动」里自定义的挂载路径（如 `/123`），优先取已挂载记录。
 */
export function resolveCoreMountPath(
  brand: CoreDriveBrand,
  drives?: MountedDriveSummary[]
): string {
  if (brand === "baidu" || brand === "pan123") {
    const matched = findPrimaryCoreDrive(brand, drives);
    const mp = matched?.mount_path?.trim().replace(/\/+$/, "");
    if (mp && mp !== "/") return mp;
  }
  return DRIVE_META[brand].mountPath;
}

/** 查找某核心网盘的主挂载记录（优先预设路径，其次首个同类型挂载） */
export function findPrimaryCoreDrive(
  brand: CoreDriveBrand,
  drives?: MountedDriveSummary[]
): MountedDriveSummary | undefined {
  if (!drives || drives.length === 0) return undefined;
  const preset = DRIVE_META[brand].mountPath.toLowerCase();
  return (
    drives.find(
      (d) => d.kind === brand && d.mount_path.toLowerCase() === preset
    ) ?? drives.find((d) => d.kind === brand)
  );
}

export function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const idx = Math.min(
    Math.floor(Math.log(bytes) / Math.log(1024)),
    units.length - 1
  );
  const val = bytes / Math.pow(1024, idx);
  return `${val >= 100 || idx === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`;
}

export function formatDateTime(iso: string): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 16);
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const mi = String(d.getMinutes()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd} ${hh}:${mi}`;
}

export interface ArchiveEntryDto {
  path: string;
  name: string;
  parent_dir: string;
  is_dir: boolean;
  size: number;
  compressed_size: number;
  encrypted: boolean;
  modified: string;
}

export interface ArchiveInspectResult {
  archive_path: string;
  archive_name: string;
  format: string;
  remote_range_browsed: boolean;
  archive_size: number;
  total_files: number;
  total_dirs: number;
  total_uncompressed_size: number;
  has_encrypted_entries: boolean;
  default_subfolder_name: string;
  entries: ArchiveEntryDto[];
}

export interface ArchiveEntryPreviewResult {
  entry_path: string;
  file_name: string;
  size: number;
  kind: "text" | "image" | "binary" | string;
  mime: string;
  text_content: string | null;
  data_uri: string | null;
  truncated: boolean;
}

export interface ArchiveExtractSubmitResult {
  task_id: string;
  target_dir: string;
  message: string;
}
