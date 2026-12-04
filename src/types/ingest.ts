import type { ConflictPolicy, TransferQueueSnapshot } from "./cloud";

export interface CompanionBridgeConfig {
  enabled: boolean;
  port: number;
  allow_lan: boolean;
  bridge_token: string;
  sync_root: string;
  pureview_root: string;
  pureread_root: string;
  purenote_root: string;
  notes_root: string;
  media_root: string;
  active_port?: number | null;
  lan_ip?: string | null;
  tailscale_ip?: string | null;
  schema_version?: number;
}

export interface BridgeAppRevisions {
  pureview: number;
  pureread: number;
  purenote: number;
}

export interface CompanionBridgeStatus {
  config: CompanionBridgeConfig;
  running: boolean;
  active_port: number;
  local_endpoint: string;
  lan_endpoint: string | null;
  tailscale_endpoint: string | null;
  sync_root: string;
  pureview_root: string;
  pureread_root: string;
  purenote_root: string;
  revisions: BridgeAppRevisions;
  connection_uri: string;
  qr_pairing_uri: string;
  wakeup_scheme: string;
  config_file_path: string;
  last_error: string | null;
}

export interface UpdateBridgeConfigInput {
  enabled: boolean;
  port: number;
  allow_lan: boolean;
  sync_root?: string;
  pureview_root?: string;
  pureread_root?: string;
  purenote_root?: string;
  notes_root?: string;
  media_root?: string;
  regenerate_token?: boolean;
  create_sync_dir?: boolean;
}

export type IngestLinkKind =
  | "quark_share"
  | "aliyun_share"
  | "gdrive_share"
  | "baidu_share"
  | "video_url";

export interface ClassifiedIngestInput {
  kind: IngestLinkKind;
  clean_url: string;
  passcode: string;
  share_id: string;
  folder_id_hint: string | null;
  is_overseas: boolean;
}

export interface ShareFileNode {
  id: string;
  name: string;
  size: number;
  is_dir: boolean;
  updated_at: string;
  extra_token: string;
  mime_type: string;
}

export interface ShareResolveResponse {
  kind: IngestLinkKind;
  title: string;
  share_id: string;
  session_token: string;
  current_parent_id: string;
  items: ShareFileNode[];
}

export interface ShareSaveSubmitResult {
  mode: "native_instant" | "queued_stream" | string;
  message: string;
  saved_count: number;
  task_id: string | null;
  queue_snapshot: TransferQueueSnapshot | null;
}

export interface MediaToolchainStatus {
  platform: string;
  bin_dir: string;
  ytdlp_ready: boolean;
  ytdlp_path: string | null;
  ffmpeg_ready: boolean;
  ffmpeg_path: string | null;
  js_runtime?: string | null;
  direct_stream_supported: boolean;
}

export interface VideoAuthStatus {
  configured: boolean;
  cookie_count: number;
  authorized_sites: string[];
  storage_path: string;
}

export interface VideoChapterItem {
  title: string;
  start_time: number;
  end_time: number;
}

export interface VideoQualityOption {
  id: string;
  label: string;
  height: number;
  estimated_bytes: number | null;
}

export interface VideoSubtitleTrack {
  lang: string;
  label: string;
  is_auto_cc: boolean;
}

export interface VideoInspectResult {
  url: string;
  title: string;
  safe_base_name: string;
  uploader: string;
  extractor: string;
  duration_secs: number | null;
  thumbnail: string;
  is_direct_media: boolean;
  is_overseas: boolean;
  chapters: VideoChapterItem[];
  qualities: VideoQualityOption[];
  subtitles: VideoSubtitleTrack[];
  toolchain: MediaToolchainStatus;
}

export type VideoIngestSpec = "hd_video_mp4" | "audio_m4a" | "audio_mp3";

export interface SubmitVideoIngestInput {
  url: string;
  title_hint: string | null;
  target_dir: string;
  spec: VideoIngestSpec;
  quality_id: string;
  save_companion_metadata: boolean;
  preferred_subtitle_langs: string[];
  conflict_policy: ConflictPolicy;
}

export interface VideoIngestSubmitResult {
  task_id: string;
  queue_snapshot: TransferQueueSnapshot;
}
