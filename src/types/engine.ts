import type { ConflictPolicy } from "./cloud";

export type ProxyMode = "auto" | "manual" | "direct";

export type EngineRunState = "starting" | "running" | "stopped" | "error";

export type StartupBehavior = "last" | "home" | "custom";

export type FileSortBy = "name" | "size" | "modified";

export type FileSortOrder = "asc" | "desc";

export interface UserPreferences {
  default_conflict_policy: ConflictPolicy;
  auto_clear_completed: boolean;
  transfer_concurrency: number;
  startup_behavior: StartupBehavior;
  startup_custom_path: string;
  last_browsed_path: string;
  file_sort_by: FileSortBy;
  file_sort_order: FileSortOrder;
  default_video_quality: string;
  default_video_dir: string;
}

export const DEFAULT_USER_PREFERENCES: UserPreferences = {
  default_conflict_policy: "rename",
  auto_clear_completed: false,
  transfer_concurrency: 3,
  startup_behavior: "last",
  startup_custom_path: "/quark",
  last_browsed_path: "/",
  file_sort_by: "name",
  file_sort_order: "asc",
  default_video_quality: "1080",
  default_video_dir: "",
};

export interface SystemProxyInfo {
  enabled: boolean;
  raw_server: string;
  normalized_url: string | null;
  vpn_tun_active?: boolean;
}

export interface ResolvedProxy {
  mode: ProxyMode;
  effective_proxy: string | null;
  no_proxy: string;
  source_label: string;
  system_proxy: SystemProxyInfo;
}

export interface GoogleDriveProbeStatus {
  reachable: boolean;
  latency_ms: number | null;
  pill_text: string;
  detail: string;
  checked_at: string;
}

export interface EngineStatusSnapshot {
  state: EngineRunState;
  pid: number | null;
  port: number;
  base_url: string;
  app_version: string;
  version: string;
  binary_path: string;
  data_dir: string;
  bin_dir: string;
  temp_dir: string;
  webview_dir: string;
  job_object_bound: boolean;
  zero_appdata_compliant: boolean;
  admin_authenticated: boolean;
  mounted_storages_count: number;
  proxy: ResolvedProxy;
  google_drive: GoogleDriveProbeStatus;
  standby_drives: string[];
  hidden_drive_mounts?: string[];
  ink_color: string;
  theme_mode?: "light" | "dark" | string;
  frontend_sync_prefs?: Record<string, string>;
  close_to_tray: boolean;
  keep_alive_background: boolean;
  preferences: UserPreferences;
  last_error: string | null;
}
