use crate::cloud_export::{
    build_google_http_client, escape_gdrive_query_literal, find_gdrive_mount_creds,
    obtain_gdrive_access_token, GoogleDriveMountCreds,
};
use crate::fs_ops::{classify_file, encode_cloud_path_for_url, normalize_cloud_path, FileCategory};
use crate::openlist::OpenListManager;
use crate::proxy::{is_domestic_direct_url, ResolvedProxy};
use crate::storage::{percent_encode_component, CloudDriveKind};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::StreamExt;
use rand::{distributions::Alphanumeric, Rng};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, RwLock, Semaphore};

const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 夸克官方桌面客户端专属 UA：解除普通浏览器 UA 对 >100MB 大体积视频原片的 `code=23018 (download file size limit)` 限制
const QUARK_CLIENT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoQualitySource {
    pub id: String,
    pub label: String,
    pub sub_label: String,
    pub badge: String,
    pub url: String,
    pub is_hls: bool,
    pub is_featured: bool,
    pub hdr_enhance: bool,
    pub container_ext: String,
    pub fps: f32,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub is_raw_source: bool,
    #[serde(default)]
    pub is_compat_transcode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoPlaySourcesResponse {
    pub default_source_id: String,
    pub drive_kind: CloudDriveKind,
    pub quark_svip_unlocked: bool,
    pub audio_note: String,
    pub sources: Vec<VideoQualitySource>,
    #[serde(default)]
    pub duration_sec: Option<f64>,
}

/// 视频 0ms 极速起播响应：点击瞬间即可拿到本地网关流地址开播，多清晰度列表由后台异步补全
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoFastStartResponse {
    pub instant_url: String,
    pub instant_source_id: String,
    pub instant_label: String,
    pub instant_sub_label: String,
    pub drive_kind: CloudDriveKind,
    pub container_ext: String,
    pub web_native_friendly: bool,
    #[serde(default)]
    pub is_ffmpeg_compat: bool,
    #[serde(default)]
    pub duration_sec: Option<f64>,
    pub cached_sources: Option<VideoPlaySourcesResponse>,
}

#[derive(Debug, Clone, Default)]
struct MediaProbeInfo {
    duration_sec: f64,
    width: u32,
    height: u32,
    video_codec: String,
    video_pix_fmt: String,
    audio_codec: String,
    audio_channels: u32,
}

const THUMB_CACHE_MAX_ENTRIES: usize = 240;
const THUMB_DISK_CACHE_MAX_FILES: usize = 600;
const THUMB_MAX_BYTES: usize = 3 * 1024 * 1024;
const THUMB_CACHE_TTL_SECS: u64 = 1200;
const DIRECT_URL_CACHE_TTL_SECS: u64 = 180;
const GDRIVE_FILE_ID_CACHE_TTL_SECS: u64 = 600;
const API_CTX_CACHE_TTL_SECS: u64 = 15;
const PROXY_SNAP_CACHE_TTL_SECS: u64 = 5;
const MOUNT_META_CACHE_TTL_SECS: u64 = 60;
const VIDEO_SOURCES_CACHE_TTL_SECS: u64 = 120;
const HEAD_CACHE_TTL_SECS: u64 = 180;
const HEAD_CACHE_PREFIX_SEAMLESS_TTL_SECS: u64 = 150;
const HEAD_CACHE_MAX_ENTRIES: usize = 6;
const HEAD_CACHE_MAX_BYTES_PER_VIDEO: usize = 1024 * 1024; // 1MB 首段高速内存缓冲
const TAIL_CACHE_BYTES: usize = 256 * 1024; // 256KB 尾段索引缓冲（瞬解 MKV Cues / MP4 尾部 moov）
const PREFETCH_HEAD_BYTES: usize = 512 * 1024; // 悬停/首页预热 512KB 足够瞬解容器头并出首帧
const PREFETCH_COOLDOWN_SECS: u64 = 30;
const DIR_INDEX_COOLDOWN_SECS: u64 = 45;
const STREAM_FIRST_BURST_BYTES: u64 = 256 * 1024; // 首个未命中块仅拉 256KB，最低 TTFB 立刻吐出首帧
const STREAM_WINDOW_BLOCK_BYTES: u64 = 1024 * 1024; // 1MB 并发滑窗分块
const STREAM_PARALLEL_MIN_FILE_BYTES: u64 = 2 * 1024 * 1024; // >= 2MB 自动开启并发滑窗流化加速
const BLOCK_CACHE_MAX_ENTRIES: usize = 16; // 最多缓存 16MB 热点分块，回拖/微调 0ms 瞬播
const BLOCK_CACHE_TTL_SECS: u64 = 120;
const MEDIA_PROBE_CACHE_TTL_SECS: u64 = 600;
const PERSISTED_FID_MAX_ENTRIES: usize = 4000;

#[derive(Clone)]
struct CachedHeadChunk {
    bytes: Vec<u8>,
    tail_offset: Option<u64>,
    tail_bytes: Vec<u8>,
    total_size: Option<u64>,
    content_type: String,
    cached_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedFidCache {
    #[serde(default)]
    quark_fids: HashMap<String, String>,
    #[serde(default)]
    gdrive_ids: HashMap<String, String>,
}

pub struct MediaGateway {
    port: u16,
    sandbox: bool,
    sandbox_listener: Mutex<Option<tokio::task::JoinHandle<()>>>,
    session_token: String,
    data_dir: PathBuf,
    ol_manager: Arc<Mutex<OpenListManager>>,
    /// 常驻国内/直连 HTTP 连接池（彻底消除每次 Range 请求重建 TCP + TLS 握手）
    direct_stream_client: reqwest::Client,
    /// 常驻本地 OpenList 127.0.0.1 无重定向连接池
    local_no_redirect_client: reqwest::Client,
    /// 常驻海外代理 HTTP 连接池缓存（按 effective_proxy 复用）
    proxied_stream_client_cache: Arc<RwLock<Option<(Option<String>, reqwest::Client)>>>,
    /// 常驻 Google Drive API/Stream 连接池缓存
    gdrive_client_cache: Arc<RwLock<Option<(Option<String>, reqwest::Client)>>>,
    /// 常驻夸克 API / CDN 流连接池缓存（按 Cookie 复用）
    quark_api_client_cache: Arc<RwLock<Option<(String, reqwest::Client)>>>,
    quark_stream_client_cache: Arc<RwLock<Option<(String, reqwest::Client)>>>,
    /// 防止多路并发同时刷新夸克 Cookie 或重复遍历同一目录
    quark_cookie_refresh_lock: Arc<Mutex<()>>,
    quark_fid_resolve_lock: Arc<Mutex<()>>,
    dir_index_cooldown: Arc<RwLock<HashMap<String, Instant>>>,
    /// 去锁化短时快照缓存：避免每个 Range 请求抢占 ol_manager 互斥锁及同步探代理端口
    api_ctx_cache: Arc<RwLock<Option<(reqwest::Client, String, String, Instant)>>>,
    proxy_snapshot_cache: Arc<RwLock<Option<(ResolvedProxy, Instant)>>>,
    quark_mount_cache: Arc<RwLock<HashMap<String, (String, String, String, Instant)>>>,
    gdrive_creds_cache: Arc<RwLock<HashMap<String, (GoogleDriveMountCreds, Instant)>>>,
    video_sources_cache: Arc<RwLock<HashMap<String, (VideoPlaySourcesResponse, Instant)>>>,
    head_cache: Arc<RwLock<HashMap<String, CachedHeadChunk>>>,
    /// 全局 16MB 热点分块 LRU 缓存：支撑并发滑窗预读与拖动回退 0ms 瞬播
    block_cache: Arc<RwLock<HashMap<(String, u64), (Bytes, Instant)>>>,
    tail_prefetch_inflight: Arc<RwLock<HashMap<String, Instant>>>,
    prefetch_inflight: Arc<RwLock<HashMap<String, Instant>>>,
    prefetch_sem: Arc<Semaphore>,
    quark_fid_cache: Arc<RwLock<HashMap<String, String>>>,
    quark_dl_cache: Arc<RwLock<HashMap<String, (String, Instant)>>>,
    direct_url_cache: Arc<RwLock<HashMap<String, (String, HeaderMap, Option<u64>, Instant)>>>,
    gdrive_file_id_cache: Arc<RwLock<HashMap<String, (String, Instant)>>>,
    fid_cache_save_scheduled: Arc<AtomicBool>,
    thumb_cache: Arc<RwLock<HashMap<String, (Vec<u8>, String, Instant)>>>,
    thumb_extract_sem: Arc<Semaphore>,
    thumb_inflight: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    media_probe_cache: Arc<RwLock<HashMap<String, (MediaProbeInfo, Instant)>>>,
}

fn format_compact_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const GB: f64 = 1_073_741_824.0;
    const MB: f64 = 1_048_576.0;
    if bytes as f64 >= GB {
        format!("{:.1} GB", bytes as f64 / GB)
    } else {
        format!("{:.0} MB", (bytes as f64 / MB).max(1.0))
    }
}

/// 桌面 WebView2 原生友好容器判定：
/// 仅 MP4/M4V/WEBM/MOV 具备完备的双轨随机 Seek 索引；
/// `.mkv` 在 Chromium FFmpegDemuxer 下按音频轨 Seek 时会找不到纯视频轨 Cues 从而退化为从 Byte 0 线性硬扫全文件导致续播/拖动卡死，
/// 因此桌面端 `.mkv` 交由本地 FFmpeg 零转码无损 Remux (`-c:v copy -ss`) 实现 1 秒秒开 + 1 秒任意秒拖。
fn is_web_native_friendly_container(ext: &str) -> bool {
    matches!(ext, "mp4" | "m4v" | "webm" | "mov")
}

fn looks_like_hevc_filename(name_or_path: &str) -> bool {
    let lower = name_or_path.to_ascii_lowercase();
    lower.contains("h265")
        || lower.contains("h.265")
        || lower.contains("x265")
        || lower.contains("hevc")
}

/// 识别桌面 Chromium/WebView2 无法原生解码的影院音频封装（如 AC3/DTS/TrueHD/EAC3），
/// 遇到这类文件名时桌面端直接走极速兼容流（Android 端自带 Jellyfin FFmpeg 软解全音频，不受影响）。
fn looks_like_web_incompatible_audio(name_or_path: &str) -> bool {
    let lower = name_or_path.to_ascii_lowercase();
    lower.contains(".ac3")
        || lower.contains(" ac3")
        || lower.contains("_ac3")
        || lower.contains("-ac3")
        || lower.contains("eac3")
        || lower.contains("e-ac-3")
        || lower.contains("ddp5")
        || lower.contains("dd5.1")
        || lower.contains(".dts")
        || lower.contains(" dts")
        || lower.contains("_dts")
        || lower.contains("-dts")
        || lower.contains("truehd")
        || lower.contains("atmos")
}

#[cfg(not(target_os = "android"))]
fn find_portable_binary(paths: &crate::paths::AppPaths, stem: &str) -> Option<std::path::PathBuf> {
    let bin_name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    };
    let local = paths.bin_dir.join(&bin_name);
    if local.is_file() {
        return Some(local);
    }
    let release_bin = paths.release_dir.join("data").join("bin").join(&bin_name);
    if release_bin.is_file() {
        return Some(release_bin);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for dir in path_var.split(sep) {
            let cand = std::path::Path::new(dir.trim()).join(&bin_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn find_portable_ffmpeg_binary(paths: &crate::paths::AppPaths) -> Option<std::path::PathBuf> {
    find_portable_binary(paths, "ffmpeg")
}

#[cfg(not(target_os = "android"))]
fn find_portable_ffprobe_binary(paths: &crate::paths::AppPaths) -> Option<std::path::PathBuf> {
    find_portable_binary(paths, "ffprobe")
}

impl MediaGateway {
    pub async fn start(ol_manager: Arc<Mutex<OpenListManager>>) -> Result<Arc<Self>, String> {
        let (policy, data_dir) = {
            let manager = ol_manager.lock().await;
            let policy = manager.sandbox_policy();
            policy.require_runtime_admission()?;
            policy.verify_paths(&manager.paths)?;
            (policy.clone(), manager.paths.data_dir.clone())
        };
        let sandbox = policy.is_enabled();
        let (listener, port) = if sandbox {
            policy.bind_tokio_loopback_listener("media gateway listener", 0)?
        } else {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|error| format!("绑定本地流媒体代理网关端口失败: {error}"))?;
            let port = listener
                .local_addr()
                .map_err(|error| error.to_string())?
                .port();
            (listener, port)
        };

        let session_token: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(28)
            .map(char::from)
            .collect();

        let direct_stream_client = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(8))
            .user_agent(DESKTOP_UA)
            .build()
            .map_err(|e| format!("初始化直连流媒体连接池失败: {e}"))?;

        let local_no_redirect_client = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(DESKTOP_UA)
            .build()
            .map_err(|e| format!("初始化本地 OpenList 连接池失败: {e}"))?;

        // 启动时 1ms 恢复历史夸克 fid 与 Google Drive fileId 持久化缓存（彻底消灭重开 App 后的逐层目录查询！）
        let mut initial_quark_fids = HashMap::new();
        let mut initial_gdrive_ids = HashMap::new();
        let fid_cache_file = data_dir.join("media_fid_cache.json");
        if !sandbox {
            if let Ok(raw) = std::fs::read_to_string(&fid_cache_file) {
                if let Ok(parsed) = serde_json::from_str::<PersistedFidCache>(&raw) {
                    initial_quark_fids = parsed.quark_fids;
                    let now = Instant::now();
                    for (k, v) in parsed.gdrive_ids {
                        initial_gdrive_ids.insert(k, (v, now));
                    }
                }
            }
        }

        let gw = Arc::new(Self {
            port,
            sandbox,
            sandbox_listener: Mutex::new(None),
            session_token,
            data_dir,
            ol_manager,
            direct_stream_client,
            local_no_redirect_client,
            proxied_stream_client_cache: Arc::new(RwLock::new(None)),
            gdrive_client_cache: Arc::new(RwLock::new(None)),
            quark_api_client_cache: Arc::new(RwLock::new(None)),
            quark_stream_client_cache: Arc::new(RwLock::new(None)),
            quark_cookie_refresh_lock: Arc::new(Mutex::new(())),
            quark_fid_resolve_lock: Arc::new(Mutex::new(())),
            dir_index_cooldown: Arc::new(RwLock::new(HashMap::new())),
            api_ctx_cache: Arc::new(RwLock::new(None)),
            proxy_snapshot_cache: Arc::new(RwLock::new(None)),
            quark_mount_cache: Arc::new(RwLock::new(HashMap::new())),
            gdrive_creds_cache: Arc::new(RwLock::new(HashMap::new())),
            video_sources_cache: Arc::new(RwLock::new(HashMap::new())),
            head_cache: Arc::new(RwLock::new(HashMap::new())),
            block_cache: Arc::new(RwLock::new(HashMap::new())),
            tail_prefetch_inflight: Arc::new(RwLock::new(HashMap::new())),
            prefetch_inflight: Arc::new(RwLock::new(HashMap::new())),
            prefetch_sem: Arc::new(Semaphore::new(3)),
            quark_fid_cache: Arc::new(RwLock::new(initial_quark_fids)),
            quark_dl_cache: Arc::new(RwLock::new(HashMap::new())),
            direct_url_cache: Arc::new(RwLock::new(HashMap::new())),
            gdrive_file_id_cache: Arc::new(RwLock::new(initial_gdrive_ids)),
            fid_cache_save_scheduled: Arc::new(AtomicBool::new(false)),
            thumb_cache: Arc::new(RwLock::new(HashMap::new())),
            thumb_extract_sem: Arc::new(Semaphore::new(2)),
            thumb_inflight: Arc::new(Mutex::new(HashMap::new())),
            media_probe_cache: Arc::new(RwLock::new(HashMap::new())),
        });

        let gw_loop = gw.clone();
        let accept = tokio::spawn(async move {
            let mut sandbox_connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = sandbox_connections.join_next(), if !sandbox_connections.is_empty() => {}
                    result = listener.accept() => {
                        let Ok((stream, _)) = result else { break; };
                        let gw_conn = gw_loop.clone();
                        let connection = async move {
                            let _ = handle_gateway_connection(gw_conn, stream).await;
                        };
                        if sandbox {
                            sandbox_connections.spawn(connection);
                        } else {
                            tokio::spawn(connection);
                        }
                    }
                }
            }
        });
        if sandbox {
            *gw.sandbox_listener.lock().await = Some(accept);
        }
        Ok(gw)
    }

    /// 生成供 PDF.js、视频播放器或文档加载器直接支持 HTTP Range 206 与 CORS 的内联流地址
    pub fn build_file_stream_url(&self, full_path: &str) -> String {
        let clean = normalize_cloud_path(full_path);
        format!(
            "http://127.0.0.1:{}/cg-media/file?token={}&path={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(&clean)
        )
    }

    /// 停止实验模式的媒体监听并等待任务退出。
    pub async fn stop_sandbox(&self) {
        if let Some(listener) = self.sandbox_listener.lock().await.take() {
            listener.abort();
            let _ = listener.await;
        }
    }

    /// 清除指定路径在网关中的直链、首尾缓冲、热点分块与网盘文件 ID 缓存（用于文档保存覆盖、重命名、删除后防脏读）
    pub async fn invalidate_path_cache(&self, full_path: &str) {
        let clean = normalize_cloud_path(full_path);
        self.direct_url_cache.write().await.remove(&clean);
        self.head_cache.write().await.remove(&clean);
        self.block_cache
            .write()
            .await
            .retain(|(k, _), _| k != &clean);
        self.gdrive_file_id_cache.write().await.remove(&clean);
        self.quark_fid_cache.write().await.remove(&clean);
        self.quark_dl_cache.write().await.remove(&clean);
        self.thumb_cache
            .write()
            .await
            .retain(|k, _| !k.contains(&clean));
        let disk_thumb = self.thumb_disk_cache_path(&clean);
        let _ = std::fs::remove_file(&disk_thumb);
    }

    pub fn thumb_disk_cache_path(&self, full_path: &str) -> PathBuf {
        let clean = normalize_cloud_path(full_path);
        let mut hasher = Sha256::new();
        hasher.update(clean.as_bytes());
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        self.data_dir.join("thumb_cache").join(format!("{hex}.img"))
    }

    fn read_disk_thumb_cache(&self, full_path: &str) -> Option<(Vec<u8>, &'static str)> {
        let clean = normalize_cloud_path(full_path);
        if clean == "/" {
            return None;
        }
        let path = self.thumb_disk_cache_path(&clean);
        let bytes = std::fs::read(&path).ok()?;
        let mime = detect_image_mime(&bytes, "")?;
        Some((bytes, mime))
    }

    fn write_disk_thumb_cache(&self, full_path: &str, bytes: &[u8]) {
        let clean = normalize_cloud_path(full_path);
        if clean == "/" || bytes.len() < 12 || bytes.len() > THUMB_MAX_BYTES {
            return;
        }
        let cache_dir = self.data_dir.join("thumb_cache");
        if std::fs::create_dir_all(&cache_dir).is_err() {
            return;
        }
        let target = self.thumb_disk_cache_path(&clean);
        let tmp = target.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::remove_file(&target);
            if std::fs::rename(&tmp, &target).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        // 容量守护：超过上限时淘汰最旧的 100 个磁盘缓存文件
        if let Ok(read_dir) = std::fs::read_dir(&cache_dir) {
            let mut files: Vec<(PathBuf, std::time::SystemTime)> = read_dir
                .flatten()
                .filter_map(|ent| {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) != Some("img") {
                        return None;
                    }
                    let mtime = ent
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    Some((p, mtime))
                })
                .collect();
            if files.len() > THUMB_DISK_CACHE_MAX_FILES {
                files.sort_by_key(|(_, ts)| *ts);
                for (old_path, _) in files.into_iter().take(100) {
                    let _ = std::fs::remove_file(old_path);
                }
            }
        }
    }

    /// 通过本地 127.0.0.1 MediaGateway 读取云端文件完整二进制字节（带体积上限保护）：
    /// 自动复用阿里云盘防盗链三重试、夸克 4 并发原画直链、Google Drive 代理直连与 Local/Computer 通道。
    pub async fn read_file_bytes_limited(
        &self,
        full_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        let stream_url = self.build_file_stream_url(full_path);
        let client = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("创建本地文档读取客户端失败: {e}"))?;

        let resp = client
            .get(&stream_url)
            .send()
            .await
            .map_err(|e| format!("通过本地网关读取文件失败: {e}"))?;

        let status = resp.status();
        if !status.is_success() && status.as_u16() != 206 {
            let err_snippet = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(180)
                .collect::<String>();
            return Err(format!(
                "读取云端文件失败 (HTTP {}){}",
                status.as_u16(),
                if err_snippet.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", err_snippet.trim())
                }
            ));
        }

        if let Some(cl) = resp.content_length() {
            if cl as usize > max_bytes {
                return Err(format!(
                    "文件大小 ({:.1} MB) 超出在线加载上限 ({:.1} MB)",
                    cl as f64 / 1_048_576.0,
                    max_bytes as f64 / 1_048_576.0
                ));
            }
        }

        let initial_cap = resp
            .content_length()
            .map(|c| (c as usize).min(max_bytes))
            .unwrap_or(64 * 1024);
        let mut out = Vec::with_capacity(initial_cap);
        let mut body = resp.bytes_stream();
        while let Some(chunk_res) = body.next().await {
            let chunk = chunk_res.map_err(|e| format!("接收文件字节流中断: {e}"))?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(format!(
                    "文件实际体积超出在线加载上限 ({:.1} MB)",
                    max_bytes as f64 / 1_048_576.0
                ));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// 探测 ZIP 随机访问能力，同时记录可用于后续分片的强 ETag。
    pub async fn probe_archive_ranges(
        &self,
        full_path: &str,
    ) -> Result<(u64, Option<reqwest::header::HeaderValue>), String> {
        let stream_url = self.build_file_stream_url(full_path);
        let client = crate::fast_transfer::pooled_local_loopback_client()?;
        let resp = tokio::time::timeout(
            Duration::from_secs(18),
            client
                .get(&stream_url)
                .header(reqwest::header::RANGE, "bytes=0-0")
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .send(),
        )
        .await
        .map_err(|_| "探测云端文件大小超时 (18s)".to_string())?
        .map_err(|e| format!("探测云端文件大小失败: {}", e.without_url()))?;

        let size = crate::fast_transfer::validated_range_size(&resp, 0, 0)?;
        Ok((size, crate::fast_transfer::strong_etag(&resp)))
    }

    /// 通过本地 MediaGateway 按字节区间拉取云端文件片段（支持 ZIP 零整包下载远程秒解析中央目录与单条目提取）
    pub async fn read_file_range(
        &self,
        full_path: &str,
        start: u64,
        end_inclusive: u64,
        total_size: u64,
        etag: Option<&reqwest::header::HeaderValue>,
        cancel: &AtomicBool,
    ) -> Result<Bytes, String> {
        if end_inclusive < start {
            return Ok(Bytes::new());
        }
        let stream_url = self.build_file_stream_url(full_path);
        let client = crate::fast_transfer::pooled_local_loopback_client()?;
        let mut request = client
            .get(&stream_url)
            .header(reqwest::header::RANGE, format!("bytes={start}-{end_inclusive}"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        if let Some(tag) = etag {
            request = request.header(reqwest::header::IF_RANGE, tag);
        }
        let resp = tokio::time::timeout(Duration::from_secs(25), request.send())
            .await
            .map_err(|_| "按区间读取云端文件超时 (25s)".to_string())?
            .map_err(|e| format!("按区间读取云端文件失败: {}", e.without_url()))?;
        crate::fast_transfer::read_response_range(resp, start, end_inclusive, total_size, etag, cancel).await
    }

    pub fn build_ffmpeg_compat_url(&self, full_path: &str, mode: &str) -> String {
        let clean = normalize_cloud_path(full_path);
        format!(
            "http://127.0.0.1:{}/cg-media/ffmpeg-compat?token={}&path={}&mode={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(&clean),
            percent_encode_component(mode)
        )
    }

    pub fn build_quark_raw_url(
        &self,
        fid: &str,
        mount_path: &str,
        ext_hint: &str,
        cloud_path: &str,
    ) -> String {
        let clean = normalize_cloud_path(cloud_path);
        format!(
            "http://127.0.0.1:{}/cg-media/quark-raw?token={}&fid={}&mount={}&ext={}&path={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(fid),
            percent_encode_component(mount_path),
            percent_encode_component(ext_hint),
            percent_encode_component(&clean)
        )
    }

    pub fn build_quark_hls_proxy_url(&self, raw_url: &str, mount_path: &str) -> String {
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw_url.as_bytes());
        format!(
            "http://127.0.0.1:{}/cg-media/quark-hls?token={}&u={}&mount={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(&b64),
            percent_encode_component(mount_path)
        )
    }

    pub fn build_ext_media_proxy_url(&self, raw_url: &str, referer: &str) -> String {
        let u_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw_url.as_bytes());
        let r_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(referer.as_bytes());
        format!(
            "http://127.0.0.1:{}/cg-media/ext-stream?token={}&u={}&r={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(&u_b64),
            percent_encode_component(&r_b64)
        )
    }

    pub fn build_thumb_proxy_url(
        &self,
        raw_url: &str,
        drive_kind: &CloudDriveKind,
        full_path: &str,
    ) -> String {
        let u_b64 = if raw_url.trim().is_empty() {
            String::new()
        } else {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw_url.trim().as_bytes())
        };
        let kind_str = match drive_kind {
            CloudDriveKind::Aliyun => "aliyun",
            CloudDriveKind::Quark => "quark",
            CloudDriveKind::Gdrive => "gdrive",
            CloudDriveKind::Local => "local",
            CloudDriveKind::Computer => "computer",
            CloudDriveKind::Baidu => "baidu",
            CloudDriveKind::Pan123 => "pan123",
            CloudDriveKind::Pan115 => "pan115",
            CloudDriveKind::Onedrive => "onedrive",
            CloudDriveKind::Tianyi => "tianyi",
            CloudDriveKind::Pikpak => "pikpak",
            CloudDriveKind::Webdav => "webdav",
            CloudDriveKind::Other => "other",
        };
        let clean_path = normalize_cloud_path(full_path);
        format!(
            "http://127.0.0.1:{}/cg-media/thumb?token={}&u={}&kind={}&path={}",
            self.port,
            percent_encode_component(&self.session_token),
            percent_encode_component(&u_b64),
            percent_encode_component(kind_str),
            percent_encode_component(&clean_path)
        )
    }

    /// 重签旧会话的 `/cg-media/thumb`（保留原上游 `u=` 并替换当前存活端口与令牌），
    /// 或为无缩略图 URL 的视频条目签发按路径自愈的封面地址（命中磁盘缓存 / OpenList 刷新 / FFmpeg 首帧兜底）。
    pub fn resign_or_build_thumb_proxy_url(
        &self,
        existing_thumb: &str,
        drive_kind: &CloudDriveKind,
        full_path: &str,
        category: &FileCategory,
    ) -> String {
        let trimmed = existing_thumb.trim();
        let clean_path = normalize_cloud_path(full_path);
        if clean_path == "/" {
            return String::new();
        }
        if trimmed.starts_with("data:image/") {
            return trimmed.to_string();
        }
        if trimmed.starts_with("http://127.0.0.1:") && trimmed.contains("/cg-media/thumb") {
            let extracted_raw = Url::parse(trimmed)
                .ok()
                .and_then(|parsed| {
                    parsed
                        .query_pairs()
                        .find(|(k, _)| k == "u")
                        .map(|(_, v)| v.into_owned())
                })
                .and_then(|b64| {
                    if b64.trim().is_empty() {
                        None
                    } else {
                        base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .decode(b64.trim())
                            .ok()
                    }
                })
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                .unwrap_or_default();
            return self.build_thumb_proxy_url(&extracted_raw, drive_kind, &clean_path);
        }
        if trimmed.starts_with("http://127.0.0.1:") && trimmed.contains("/cg-media/") {
            return if *category == FileCategory::Video {
                self.build_thumb_proxy_url("", drive_kind, &clean_path)
            } else {
                String::new()
            };
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return self.build_thumb_proxy_url(trimmed, drive_kind, &clean_path);
        }
        if *category == FileCategory::Video {
            return self.build_thumb_proxy_url("", drive_kind, &clean_path);
        }
        String::new()
    }

    /// 无锁优先获取 OpenList API 上下文（15s 内存缓存，避免每个 Range 请求锁 ol_manager）
    async fn get_cached_api_ctx(&self) -> Result<(reqwest::Client, String, String), String> {
        {
            let guard = self.api_ctx_cache.read().await;
            if let Some((c, u, t, ts)) = guard.as_ref() {
                if ts.elapsed() < Duration::from_secs(API_CTX_CACHE_TTL_SECS) {
                    return Ok((c.clone(), u.clone(), t.clone()));
                }
            }
        }
        let (c, u, t) = {
            let mut mgr = self.ol_manager.lock().await;
            mgr.client_and_credentials().await?
        };
        *self.api_ctx_cache.write().await = Some((c.clone(), u.clone(), t.clone(), Instant::now()));
        Ok((c, u, t))
    }

    /// 无阻塞获取当前有效代理快照（绝不在流热路径中执行同步 TcpStream::connect_timeout 探端口！）
    async fn get_cached_proxy_snapshot(&self) -> ResolvedProxy {
        {
            let guard = self.proxy_snapshot_cache.read().await;
            if let Some((px, ts)) = guard.as_ref() {
                if ts.elapsed() < Duration::from_secs(PROXY_SNAP_CACHE_TTL_SECS) {
                    return px.clone();
                }
            }
        }
        let px = {
            let mgr = self.ol_manager.lock().await;
            mgr.resolved_proxy.clone()
        };
        *self.proxy_snapshot_cache.write().await = Some((px.clone(), Instant::now()));
        px
    }

    /// 按目标 URL 自动复用常驻国内直连池或海外代理池（零重复 TLS 握手）
    async fn get_pooled_routed_client(
        &self,
        url_str: &str,
        resolved: &ResolvedProxy,
    ) -> Result<reqwest::Client, String> {
        if is_domestic_direct_url(url_str) || resolved.effective_proxy.is_none() {
            return Ok(self.direct_stream_client.clone());
        }
        let px_key = resolved.effective_proxy.clone();
        {
            let guard = self.proxied_stream_client_cache.read().await;
            if let Some((cached_key, client)) = guard.as_ref() {
                if *cached_key == px_key {
                    return Ok(client.clone());
                }
            }
        }
        let mut builder = reqwest::Client::builder()
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(DESKTOP_UA);
        if let Some(ref px_url) = px_key {
            let px = reqwest::Proxy::all(px_url)
                .map_err(|e| format!("代理配置无效 ({px_url}): {e}"))?;
            builder = builder.proxy(px);
        } else {
            builder = builder.no_proxy();
        }
        let built = builder
            .build()
            .map_err(|e| format!("创建代理流连接池失败: {e}"))?;
        *self.proxied_stream_client_cache.write().await = Some((px_key, built.clone()));
        Ok(built)
    }

    /// 复用 Google Drive HTTP/1.1 Keep-Alive 连接池
    async fn get_pooled_gdrive_client(
        &self,
        resolved: &ResolvedProxy,
    ) -> Result<reqwest::Client, String> {
        let px_key = resolved.effective_proxy.clone();
        {
            let guard = self.gdrive_client_cache.read().await;
            if let Some((cached_key, client)) = guard.as_ref() {
                if *cached_key == px_key {
                    return Ok(client.clone());
                }
            }
        }
        let built = build_google_http_client(px_key.as_deref())?;
        *self.gdrive_client_cache.write().await = Some((px_key, built.clone()));
        Ok(built)
    }

    /// 复用夸克 API 连接池（按 Cookie 键缓存）
    async fn get_pooled_quark_api_client(&self, cookie: &str) -> Result<reqwest::Client, String> {
        let ck_key = cookie.trim().to_string();
        {
            let guard = self.quark_api_client_cache.read().await;
            if let Some((cached_ck, client)) = guard.as_ref() {
                if *cached_ck == ck_key {
                    return Ok(client.clone());
                }
            }
        }
        let built = build_quark_api_client(&ck_key)?;
        *self.quark_api_client_cache.write().await = Some((ck_key, built.clone()));
        Ok(built)
    }

    /// 复用夸克 CDN 流连接池（无总时长限制，按 Cookie 键缓存）
    async fn get_pooled_quark_stream_client(&self, cookie: &str) -> Result<reqwest::Client, String> {
        let ck_key = cookie.trim().to_string();
        {
            let guard = self.quark_stream_client_cache.read().await;
            if let Some((cached_ck, client)) = guard.as_ref() {
                if *cached_ck == ck_key {
                    return Ok(client.clone());
                }
            }
        }
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static(QUARK_CLIENT_UA));
        headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
        headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
        if !ck_key.is_empty() {
            if let Ok(ck_val) = HeaderValue::from_str(&ck_key) {
                headers.insert("Cookie", ck_val);
            }
        }
        let built = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(8))
            .build()
            .map_err(|e| format!("创建夸克流连接池失败: {e}"))?;
        *self.quark_stream_client_cache.write().await = Some((ck_key, built.clone()));
        Ok(built)
    }

    /// 缓存读取 Google Drive 挂载凭证（TTL 120s），避免每个 Range 请求查 OpenList 存储列表
    async fn get_cached_gdrive_creds(
        &self,
        clean_path: &str,
        api_client: &reqwest::Client,
        base_url: &str,
        admin_token: &str,
    ) -> Option<GoogleDriveMountCreds> {
        let mount_key = clean_path
            .split('/')
            .filter(|s| !s.is_empty())
            .next()
            .map(|seg| format!("/{seg}"))
            .unwrap_or_else(|| "/gdrive".to_string());
        {
            let guard = self.gdrive_creds_cache.read().await;
            if let Some((creds, ts)) = guard.get(&mount_key) {
                if ts.elapsed() < Duration::from_secs(MOUNT_META_CACHE_TTL_SECS * 2) {
                    return Some(creds.clone());
                }
            }
        }
        let creds = find_gdrive_mount_creds(api_client, base_url, admin_token, clean_path)
            .await
            .ok()
            .flatten()?;
        self.gdrive_creds_cache
            .write()
            .await
            .insert(mount_key, (creds.clone(), Instant::now()));
        Some(creds)
    }

    /// 节流异步持久化夸克 fid 与 Google Drive fileId 缓存至便携 data_dir，重启软件即刻 0ms 命中
    fn schedule_persist_fid_cache(self: &Arc<Self>) {
        if self
            .fid_cache_save_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let gw = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            gw.fid_cache_save_scheduled.store(false, Ordering::SeqCst);
            let quark_fids: HashMap<String, String> = {
                let g = gw.quark_fid_cache.read().await;
                g.iter()
                    .take(PERSISTED_FID_MAX_ENTRIES)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            let gdrive_ids: HashMap<String, String> = {
                let g = gw.gdrive_file_id_cache.read().await;
                g.iter()
                    .take(PERSISTED_FID_MAX_ENTRIES)
                    .map(|(k, (id, _))| (k.clone(), id.clone()))
                    .collect()
            };
            let payload = PersistedFidCache {
                quark_fids,
                gdrive_ids,
            };
            if let Ok(text) = serde_json::to_string(&payload) {
                let path = gw.data_dir.join("media_fid_cache.json");
                let tmp = gw.data_dir.join("media_fid_cache.json.tmp");
                let _ = tokio::fs::create_dir_all(&gw.data_dir).await;
                if tokio::fs::write(&tmp, text).await.is_ok() {
                    let _ = tokio::fs::rename(&tmp, &path).await;
                }
            }
        });
    }

    /// 写入视频首段内存缓存（自动 LRU 裁剪，同时保留已有尾段索引，最多保留 6 个视频）
    async fn put_head_cache(
        &self,
        cache_key: &str,
        bytes: Vec<u8>,
        total_size: Option<u64>,
        content_type: String,
    ) {
        if bytes.is_empty() {
            return;
        }
        let capped = if bytes.len() > HEAD_CACHE_MAX_BYTES_PER_VIDEO {
            bytes[..HEAD_CACHE_MAX_BYTES_PER_VIDEO].to_vec()
        } else {
            bytes
        };
        let mut cache = self.head_cache.write().await;
        if let Some(existing) = cache.get_mut(cache_key) {
            if existing.cached_at.elapsed() < Duration::from_secs(HEAD_CACHE_TTL_SECS) {
                if capped.len() > existing.bytes.len() {
                    existing.bytes = capped;
                }
                if existing.total_size.is_none() && total_size.is_some() {
                    existing.total_size = total_size;
                }
                if !content_type.is_empty() {
                    existing.content_type = content_type;
                }
                existing.cached_at = Instant::now();
                return;
            }
        }
        if !cache.contains_key(cache_key) && cache.len() >= HEAD_CACHE_MAX_ENTRIES {
            if let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, v)| v.cached_at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(
            cache_key.to_string(),
            CachedHeadChunk {
                bytes: capped,
                tail_offset: None,
                tail_bytes: Vec::new(),
                total_size,
                content_type,
                cached_at: Instant::now(),
            },
        );
    }

    /// 写入视频尾段索引缓存（MKV Cues / MP4 尾部 moov，起播跳转文件尾 0ms 瞬回）
    async fn put_tail_cache(
        &self,
        cache_key: &str,
        tail_offset: u64,
        tail_bytes: Vec<u8>,
        total_size: u64,
        content_type: String,
    ) {
        if tail_bytes.is_empty() || total_size == 0 {
            return;
        }
        let mut cache = self.head_cache.write().await;
        if let Some(existing) = cache.get_mut(cache_key) {
            existing.tail_offset = Some(tail_offset);
            existing.tail_bytes = tail_bytes;
            if existing.total_size.is_none() {
                existing.total_size = Some(total_size);
            }
            if existing.content_type.is_empty() {
                existing.content_type = content_type;
            }
            existing.cached_at = Instant::now();
            return;
        }
        if cache.len() >= HEAD_CACHE_MAX_ENTRIES {
            if let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, v)| v.cached_at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(
            cache_key.to_string(),
            CachedHeadChunk {
                bytes: Vec::new(),
                tail_offset: Some(tail_offset),
                tail_bytes,
                total_size: Some(total_size),
                content_type,
                cached_at: Instant::now(),
            },
        );
    }

    async fn get_cached_block(&self, cache_key: &str, block_idx: u64) -> Option<Bytes> {
        let guard = self.block_cache.read().await;
        guard
            .get(&(cache_key.to_string(), block_idx))
            .and_then(|(b, ts)| {
                if ts.elapsed() < Duration::from_secs(BLOCK_CACHE_TTL_SECS) {
                    Some(b.clone())
                } else {
                    None
                }
            })
    }

    async fn put_cached_block(&self, cache_key: &str, block_idx: u64, data: Bytes) {
        if data.is_empty() {
            return;
        }
        let mut guard = self.block_cache.write().await;
        let key = (cache_key.to_string(), block_idx);
        if !guard.contains_key(&key) && guard.len() >= BLOCK_CACHE_MAX_ENTRIES {
            if let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(key, (data, Instant::now()));
    }

    async fn get_fresh_head_cache(&self, cache_key: &str) -> Option<CachedHeadChunk> {
        let guard = self.head_cache.read().await;
        guard.get(cache_key).and_then(|entry| {
            if entry.cached_at.elapsed() < Duration::from_secs(HEAD_CACHE_TTL_SECS) {
                Some(entry.clone())
            } else {
                None
            }
        })
    }

    /// 浏览夸克目录时零阻塞静默建立整文件夹 fid|size 索引（1 次请求缓存全目录 40~200 个视频）
    pub fn spawn_warm_quark_dir_index(self: &Arc<Self>, dir_path: String) {
        let clean = normalize_cloud_path(&dir_path);
        if CloudDriveKind::from_driver_or_path("", &clean) != CloudDriveKind::Quark {
            return;
        }
        let gw = self.clone();
        tokio::spawn(async move {
            {
                let mut cd = gw.dir_index_cooldown.write().await;
                if let Some(ts) = cd.get(&clean) {
                    if ts.elapsed() < Duration::from_secs(DIR_INDEX_COOLDOWN_SECS) {
                        return;
                    }
                }
                if cd.len() > 128 {
                    cd.retain(|_, ts| ts.elapsed() < Duration::from_secs(DIR_INDEX_COOLDOWN_SECS));
                }
                cd.insert(clean.clone(), Instant::now());
            }
            let Ok((mount_path, root_fid, cookie)) = gw.find_quark_mount_for_path(&clean).await
            else {
                return;
            };
            if clean == mount_path {
                let _ = gw
                    .list_and_cache_quark_children(&mount_path, &root_fid, &clean, &cookie)
                    .await;
                return;
            }
            if let Ok((dir_fid, _)) = gw
                .resolve_quark_file_fid(&mount_path, &root_fid, &cookie, &clean)
                .await
            {
                let fresh_cookie = gw
                    .find_quark_mount_for_path(&clean)
                    .await
                    .map(|(_, _, c)| c)
                    .unwrap_or(cookie);
                let _ = gw
                    .list_and_cache_quark_children(&mount_path, &dir_fid, &clean, &fresh_cookie)
                    .await;
            }
        });
    }

    async fn list_and_cache_quark_children(
        self: &Arc<Self>,
        mount_path: &str,
        parent_fid: &str,
        parent_prefix: &str,
        cookie: &str,
    ) -> Result<(), String> {
        let mut active_cookie = cookie.to_string();
        let mut q_client = self.get_pooled_quark_api_client(&active_cookie).await?;
        let url = format!(
            "https://drive-pc.quark.cn/1/clouddrive/file/sort?pr=ucpro&fr=pc&pdir_fid={}&_page=1&_size=200&_fetch_total=0",
            percent_encode_component(parent_fid)
        );
        let mut resp = q_client.get(&url).send().await.map_err(|e| e.to_string())?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some(fresh) = self.refresh_quark_cookie_via_openlist(mount_path).await {
                active_cookie = fresh;
                q_client = self.get_pooled_quark_api_client(&active_cookie).await?;
                resp = q_client.get(&url).send().await.map_err(|e| e.to_string())?;
            }
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let Some(list) = body.pointer("/data/list").and_then(|v| v.as_array()) else {
            return Ok(());
        };
        let mut batch = Vec::with_capacity(list.len());
        for item in list {
            let fname = item
                .get("file_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let Some(fid) = item.get("fid").and_then(|v| v.as_str()) else {
                continue;
            };
            let sz = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            if !fname.is_empty() {
                batch.push((format!("{parent_prefix}/{fname}"), format!("{fid}|{sz}")));
            }
        }
        if !batch.is_empty() {
            let mut w = self.quark_fid_cache.write().await;
            for (k, v) in batch {
                w.insert(k, v);
            }
            drop(w);
            self.schedule_persist_fid_cache();
        }
        Ok(())
    }

    /// 0ms 视频快启动接口：零外网阻塞，立即返回可起播的本地网关直链（若已预热则直接附带全部画质档位）
    async fn get_cached_media_probe(&self, clean_path: &str) -> Option<MediaProbeInfo> {
        let guard = self.media_probe_cache.read().await;
        guard.get(clean_path).and_then(|(info, ts)| {
            if ts.elapsed() < Duration::from_secs(MEDIA_PROBE_CACHE_TTL_SECS) {
                Some(info.clone())
            } else {
                None
            }
        })
    }

    #[cfg(not(target_os = "android"))]
    async fn probe_local_stream_meta(&self, clean_path: &str) -> Option<MediaProbeInfo> {
        if let Some(cached) = self.get_cached_media_probe(clean_path).await {
            return Some(cached);
        }
        let ffprobe_bin = {
            let mgr = self.ol_manager.lock().await;
            find_portable_ffprobe_binary(&mgr.paths)
        }?;
        let input_url = self.build_file_stream_url(clean_path);
        let mut cmd = tokio::process::Command::new(&ffprobe_bin);
        cmd.kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.args([
            "-v",
            "error",
            "-probesize",
            "524288",
            "-analyzeduration",
            "600000",
            "-show_entries",
            "format=duration:stream=codec_type,codec_name,pix_fmt,width,height,channels",
            "-of",
            "json",
            &input_url,
        ]);
        let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let body: Value = serde_json::from_slice(&output.stdout).ok()?;
        let mut info = MediaProbeInfo::default();
        if let Some(dur_s) = body.pointer("/format/duration").and_then(|v| v.as_str()) {
            if let Ok(d) = dur_s.parse::<f64>() {
                if d.is_finite() && d > 0.0 {
                    info.duration_sec = d;
                }
            }
        }
        if let Some(streams) = body.get("streams").and_then(|v| v.as_array()) {
            for s in streams {
                let ctype = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
                let cname = s
                    .get("codec_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ctype == "video" && info.video_codec.is_empty() {
                    info.video_codec = cname;
                    info.video_pix_fmt = s
                        .get("pix_fmt")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    info.width = s.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    info.height = s.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                } else if ctype == "audio" && info.audio_codec.is_empty() {
                    info.audio_codec = cname;
                    info.audio_channels =
                        s.get("channels").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                }
            }
        }
        if info.duration_sec > 0.0 || !info.video_codec.is_empty() {
            let mut cache = self.media_probe_cache.write().await;
            if cache.len() >= 128 {
                if let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, (_, ts))| *ts)
                    .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest);
                }
            }
            cache.insert(clean_path.to_string(), (info.clone(), Instant::now()));
            return Some(info);
        }
        None
    }

    #[cfg(target_os = "android")]
    async fn probe_local_stream_meta(&self, clean_path: &str) -> Option<MediaProbeInfo> {
        if let Some(cached) = self.get_cached_media_probe(clean_path).await {
            return Some(cached);
        }
        let dur = self.probe_lightweight_duration_sec(clean_path, None).await?;
        let info = MediaProbeInfo {
            duration_sec: dur,
            ..MediaProbeInfo::default()
        };
        Some(info)
    }

    /// PC-BUG-016：跨平台零依赖头尾字节轻量时长探测器（支持存量 `.ts`-in-`.mp4` 及标准/分片 MP4）：
    /// 优先 0ms 命中内存首尾预读缓存，未命中时向本地回环网关拉取前 256KB + 尾 256KB 算出精确时长并缓存。
    async fn probe_lightweight_duration_sec(
        &self,
        clean_path: &str,
        stream_url_override: Option<&str>,
    ) -> Option<f64> {
        if let Some(cached) = self.get_cached_media_probe(clean_path).await {
            if cached.duration_sec > 0.1 {
                return Some(cached.duration_sec);
            }
        }

        if let Some(cached_head) = self.get_fresh_head_cache(clean_path).await {
            if let Some(dur) = duration_from_cached_head(&cached_head) {
                self.cache_media_probe_duration(clean_path, dur).await;
                return Some(dur);
            }
        }

        let target_url = stream_url_override
            .map(str::to_string)
            .unwrap_or_else(|| self.build_file_stream_url(clean_path));
        let local_client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .build()
            .ok()?;
        let duration = probe_remote_media_duration(&local_client, &target_url).await?;
        self.cache_media_probe_duration(clean_path, duration).await;
        Some(duration)
    }

    async fn cache_media_probe_duration(&self, clean_path: &str, duration_sec: f64) {
        if !duration_sec.is_finite() || duration_sec <= 0.1 {
            return;
        }
        let mut cache = self.media_probe_cache.write().await;
        if let Some((existing, ts)) = cache.get_mut(clean_path) {
            if existing.duration_sec <= 0.1 {
                existing.duration_sec = duration_sec;
            }
            *ts = Instant::now();
            return;
        }
        if cache.len() >= 128 {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        let info = MediaProbeInfo {
            duration_sec,
            ..MediaProbeInfo::default()
        };
        cache.insert(clean_path.to_string(), (info, Instant::now()));
    }

    pub async fn build_video_fast_start(self: &Arc<Self>, full_path: &str) -> VideoFastStartResponse {
        let clean_path = normalize_cloud_path(full_path);
        let drive_kind = CloudDriveKind::from_driver_or_path("", &clean_path);
        let ext_hint = clean_path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_else(|| "mp4".to_string());
        let is_hevc = looks_like_hevc_filename(&clean_path);
        let web_native_friendly = is_web_native_friendly_container(&ext_hint)
            && !is_hevc
            && !looks_like_web_incompatible_audio(&clean_path);
        if clean_path.starts_with(crate::library_cache::PREFIX) {
            #[cfg(target_os = "android")]
            let compat = false;
            #[cfg(not(target_os = "android"))]
            let compat = !web_native_friendly &&
                find_portable_ffmpeg_binary(&self.ol_manager.lock().await.paths).is_some();
            return VideoFastStartResponse {
                instant_url: if compat { self.build_ffmpeg_compat_url(&clean_path, "auto") }
                    else { self.build_file_stream_url(&clean_path) },
                instant_source_id: if compat { "local_ffmpeg_compat" } else { "offline" }.into(),
                instant_label: "离线".into(),
                instant_sub_label: String::new(),
                drive_kind, container_ext: ext_hint, web_native_friendly: !compat,
                is_ffmpeg_compat: compat, duration_sec: None, cached_sources: None,
            };
        }
        let mut cached_probe_dur = self
            .get_cached_media_probe(&clean_path)
            .await
            .map(|p| p.duration_sec)
            .filter(|d| *d > 0.0);
        if cached_probe_dur.is_none() {
            if let Some(head_c) = self.get_fresh_head_cache(&clean_path).await {
                if let Some(d) = duration_from_cached_head(&head_c) {
                    cached_probe_dur = Some(d);
                    self.cache_media_probe_duration(&clean_path, d).await;
                }
            }
        }

        // 1. 若刚预热/打开过该视频，直接 0ms 返回完整缓存画质列表
        let cached_sources = {
            let guard = self.video_sources_cache.read().await;
            guard.get(&clean_path).and_then(|(resp, ts)| {
                if ts.elapsed() < Duration::from_secs(VIDEO_SOURCES_CACHE_TTL_SECS) {
                    Some(resp.clone())
                } else {
                    None
                }
            })
        };

        if let Some(ref cached) = cached_sources {
            if let Some(def) = cached
                .sources
                .iter()
                .find(|s| s.id == cached.default_source_id)
                .or_else(|| cached.sources.first())
            {
                let is_ff = def.id.starts_with("local_ffmpeg_")
                    || def.url.contains("/cg-media/ffmpeg-compat");
                return VideoFastStartResponse {
                    instant_url: def.url.clone(),
                    instant_source_id: def.id.clone(),
                    instant_label: def.label.clone(),
                    instant_sub_label: def.sub_label.clone(),
                    drive_kind,
                    container_ext: ext_hint,
                    web_native_friendly,
                    is_ffmpeg_compat: is_ff,
                    duration_sec: cached.duration_sec.or(cached_probe_dur),
                    cached_sources: Some(cached.clone()),
                };
            }
        }

        // 1.5 桌面端非原生容器（MKV / AVI / FLV / TS / HEVC / AC3）：
        // 0ms 直出内置 FFmpeg 零转码无损 Remux 通道（无需阻塞等待夸克/阿里外网慢接口，1s 内精确续播 & 任意秒拖！）
        #[cfg(not(target_os = "android"))]
        if !web_native_friendly {
            let has_ffmpeg = {
                let mgr = self.ol_manager.lock().await;
                find_portable_ffmpeg_binary(&mgr.paths).is_some()
            };
            if has_ffmpeg {
                let mode = if is_hevc { "transcode" } else { "auto" };
                let ff_url = self.build_ffmpeg_compat_url(&clean_path, mode);
                return VideoFastStartResponse {
                    instant_url: ff_url,
                    instant_source_id: "local_ffmpeg_compat".to_string(),
                    instant_label: if is_hevc {
                        "高清兼容".to_string()
                    } else {
                        "原画极速".to_string()
                    },
                    instant_sub_label: if is_hevc {
                        "内置 H.265 实时解码".to_string()
                    } else {
                        format!("{} 原画无损秒拖", ext_hint.to_ascii_uppercase())
                    },
                    drive_kind,
                    container_ext: ext_hint,
                    web_native_friendly: false,
                    is_ffmpeg_compat: true,
                    duration_sec: cached_probe_dur,
                    cached_sources: None,
                };
            }
        }

        // 2. 夸克盘若 fid 已命中内存缓存，0ms 直接给 SVIP 原画直链地址
        if drive_kind == CloudDriveKind::Quark {
            if let Some(cached_fid_sz) = self.quark_fid_cache.read().await.get(&clean_path).cloned() {
                if let Some((fid, sz_s)) = cached_fid_sz.split_once('|') {
                    let mount_path = clean_path
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .next()
                        .map(|seg| format!("/{seg}"))
                        .unwrap_or_else(|| "/quark".to_string());
                    let sz = sz_s.parse::<u64>().unwrap_or(0);
                    let size_tag = format_compact_bytes(sz);
                    let sub_label = if size_tag.is_empty() {
                        format!("{} 原画母片", ext_hint.to_ascii_uppercase())
                    } else {
                        format!("{size_tag} · {} 母片无损", ext_hint.to_ascii_uppercase())
                    };
                    let raw_url =
                        self.build_quark_raw_url(fid, &mount_path, &ext_hint, &clean_path);
                    return VideoFastStartResponse {
                        instant_url: raw_url,
                        instant_source_id: "svip_raw".to_string(),
                        instant_label: "原画母片".to_string(),
                        instant_sub_label: sub_label,
                        drive_kind,
                        container_ext: ext_hint,
                        web_native_friendly,
                        is_ffmpeg_compat: false,
                        duration_sec: cached_probe_dur,
                        cached_sources: None,
                    };
                }
            }
        }

        // 3. 通用 0ms 直通路径：立即返回 /cg-media/file，不等待任何外网慢接口！
        let instant_url = self.build_file_stream_url(&clean_path);
        VideoFastStartResponse {
            instant_url,
            instant_source_id: "openlist_raw".to_string(),
            instant_label: "原画母片".to_string(),
            instant_sub_label: format!("{} 原始无损直链", ext_hint.to_ascii_uppercase()),
            drive_kind,
            container_ext: ext_hint,
            web_native_friendly,
            is_ffmpeg_compat: false,
            duration_sec: cached_probe_dur,
            cached_sources: None,
        }
    }

    /// 异步零阻塞预热视频（悬停 / 触摸 / 首页前 3 个最近视频触发）：
    /// - 解析直链、烤热 TLS 连接池并微预读前 512KB 首段进内存缓存；
    /// - 严格 30s 去重冷却 + 最大 2 并发信号量，零带宽抢占。
    pub fn spawn_prefetch_video(self: &Arc<Self>, full_path: String) {
        let clean_path = normalize_cloud_path(&full_path);
        if clean_path == "/" {
            return;
        }
        let gw = self.clone();
        tokio::spawn(async move {
            {
                let mut inflight = gw.prefetch_inflight.write().await;
                if let Some(ts) = inflight.get(&clean_path) {
                    if ts.elapsed() < Duration::from_secs(PREFETCH_COOLDOWN_SECS) {
                        return;
                    }
                }
                if inflight.len() > 128 {
                    inflight.retain(|_, ts| ts.elapsed() < Duration::from_secs(PREFETCH_COOLDOWN_SECS));
                }
                inflight.insert(clean_path.clone(), Instant::now());
            }

            let Ok(_permit) = gw.prefetch_sem.clone().try_acquire_owned() else {
                return;
            };
            let _ = tokio::time::timeout(
                Duration::from_secs(7),
                gw.prefetch_video_inner(&clean_path),
            )
            .await;
        });
    }

    async fn prefetch_video_inner(self: &Arc<Self>, clean_path: &str) {
        let drive_kind = CloudDriveKind::from_driver_or_path("", clean_path);
        let fallback_ct = guess_content_type_by_ext(clean_path);
        let range_val = format!("bytes=0-{}", PREFETCH_HEAD_BYTES - 1);

        // 已有新鲜首+尾段缓存时无需重复拉取
        if let Some(cached) = self.get_fresh_head_cache(clean_path).await {
            if !cached.bytes.is_empty()
                && (!cached.tail_bytes.is_empty()
                    || cached.total_size.unwrap_or(0) <= TAIL_CACHE_BYTES as u64)
            {
                return;
            }
        }

        // 1. 夸克网盘：解析 fid + download_url 并并发预读前 512KB + 尾 256KB（瞬解 MKV Cues / MP4 moov）
        if drive_kind == CloudDriveKind::Quark {
            if let Ok((mount_path, root_fid, cookie)) = self.find_quark_mount_for_path(clean_path).await {
                if let Ok((fid, file_size)) = self
                    .resolve_quark_file_fid(&mount_path, &root_fid, &cookie, clean_path)
                    .await
                {
                    let fresh_ck_0 = self
                        .find_quark_mount_for_path(clean_path)
                        .await
                        .map(|(_, _, c)| c)
                        .unwrap_or(cookie);
                    if let Ok((dl_url, fresh_ck)) = self
                        .get_cached_or_fetch_quark_download_url(&mount_path, &fresh_ck_0, &fid, false)
                        .await
                    {
                        if let Ok(q_stream) = self.get_pooled_quark_stream_client(&fresh_ck).await {
                            let q_key = format!("quark:{fid}");
                            let head_fut = q_stream.get(&dl_url).header("Range", &range_val).send();
                            if file_size > (TAIL_CACHE_BYTES as u64 + PREFETCH_HEAD_BYTES as u64) {
                                let tail_start = file_size - TAIL_CACHE_BYTES as u64;
                                let tail_range = format!("bytes={tail_start}-{}", file_size - 1);
                                let tail_fut =
                                    q_stream.get(&dl_url).header("Range", &tail_range).send();
                                let (h_res, t_res) = tokio::join!(head_fut, tail_fut);
                                if let Ok(resp) = h_res {
                                    if resp.status().is_success() || resp.status().as_u16() == 206 {
                                        self.ingest_prefetch_response(
                                            &[clean_path, &q_key],
                                            resp,
                                            fallback_ct,
                                        )
                                        .await;
                                    }
                                }
                                if let Ok(tresp) = t_res {
                                    if tresp.status().is_success() || tresp.status().as_u16() == 206 {
                                        if let Ok(tb) = tresp.bytes().await {
                                            if !tb.is_empty() {
                                                self.put_tail_cache(
                                                    clean_path,
                                                    tail_start,
                                                    tb.to_vec(),
                                                    file_size,
                                                    fallback_ct.to_string(),
                                                )
                                                .await;
                                                self.put_tail_cache(
                                                    &q_key,
                                                    tail_start,
                                                    tb.to_vec(),
                                                    file_size,
                                                    fallback_ct.to_string(),
                                                )
                                                .await;
                                            }
                                        }
                                    }
                                }
                            } else if let Ok(resp) = head_fut.await {
                                if resp.status().is_success() || resp.status().as_u16() == 206 {
                                    self.ingest_prefetch_response(
                                        &[clean_path, &q_key],
                                        resp,
                                        fallback_ct,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }
            }
            return;
        }

        let Ok((api_client, base_url, admin_token)) = self.get_cached_api_ctx().await else {
            return;
        };
        let resolved_proxy = self.get_cached_proxy_snapshot().await;

        // 2. Google Drive：预解析 file_id + access_token + 烤热代理连接池并预读前 512KB + 尾 256KB
        if drive_kind == CloudDriveKind::Gdrive {
            let Some(creds) = self
                .get_cached_gdrive_creds(clean_path, &api_client, &base_url, &admin_token)
                .await
            else {
                return;
            };
            let Ok(g_client) = self.get_pooled_gdrive_client(&resolved_proxy).await else {
                return;
            };
            let Ok(access_token) = obtain_gdrive_access_token(&g_client, &creds).await else {
                return;
            };
            let Some(file_id) =
                resolve_or_fetch_gdrive_file_id(self, clean_path, &creds, &g_client, &access_token)
                    .await
            else {
                return;
            };
            let media_url = format!(
                "https://www.googleapis.com/drive/v3/files/{file_id}?alt=media&acknowledgeAbuse=true&supportsAllDrives=true"
            );
            if let Ok(resp) = g_client
                .get(&media_url)
                .bearer_auth(&access_token)
                .header("Range", &range_val)
                .send()
                .await
            {
                if resp.status().is_success() || resp.status().as_u16() == 206 {
                    let tot = self
                        .ingest_prefetch_response(&[clean_path], resp, fallback_ct)
                        .await;
                    if let Some(total_sz) = tot {
                        if total_sz > (TAIL_CACHE_BYTES as u64 + PREFETCH_HEAD_BYTES as u64) {
                            let tail_start = total_sz - TAIL_CACHE_BYTES as u64;
                            let tail_range = format!("bytes={tail_start}-{}", total_sz - 1);
                            if let Ok(tresp) = g_client
                                .get(&media_url)
                                .bearer_auth(&access_token)
                                .header("Range", &tail_range)
                                .send()
                                .await
                            {
                                if tresp.status().is_success() || tresp.status().as_u16() == 206 {
                                    if let Ok(tb) = tresp.bytes().await {
                                        self.put_tail_cache(
                                            clean_path,
                                            tail_start,
                                            tb.to_vec(),
                                            total_sz,
                                            fallback_ct.to_string(),
                                        )
                                        .await;
                                    }
                                }
                            }
                        }
                    }
                    #[cfg(not(target_os = "android"))]
                    {
                        let ext = clean_path
                            .rsplit_once('.')
                            .map(|(_, e)| e.to_ascii_lowercase())
                            .unwrap_or_default();
                        if !is_web_native_friendly_container(&ext) {
                            let _ = self.probe_local_stream_meta(clean_path).await;
                        }
                    }
                }
            }
            return;
        }

        // 3. 阿里云盘 / 其他网盘：调 /api/fs/get 拿 raw_url 进直链缓存，并并发预读前 512KB + 尾 256KB
        if drive_kind == CloudDriveKind::Local {
            return;
        }
        let Ok(get_resp) = api_client
            .post(format!("{base_url}/api/fs/get"))
            .header("Authorization", &admin_token)
            .json(&json!({ "path": clean_path, "password": "" }))
            .send()
            .await
        else {
            return;
        };
        let Ok(body) = get_resp.json::<Value>().await else {
            return;
        };
        let known_size = body
            .pointer("/data/size")
            .and_then(|v| v.as_u64())
            .filter(|s| *s > 0);
        let raw_url = body
            .pointer("/data/raw_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !raw_url.starts_with("http://") && !raw_url.starts_with("https://") {
            return;
        }
        let extra_headers = parse_openlist_extra_headers(&body);
        if !raw_url.starts_with(&base_url) && drive_kind != CloudDriveKind::Computer {
            self.direct_url_cache.write().await.insert(
                clean_path.to_string(),
                (
                    raw_url.clone(),
                    extra_headers.clone(),
                    known_size,
                    Instant::now(),
                ),
            );
            if let Ok(cdn_client) = self.get_pooled_routed_client(&raw_url, &resolved_proxy).await {
                let head_fut = send_cdn_stream_request(
                    &cdn_client,
                    &raw_url,
                    false,
                    &extra_headers,
                    Some(&range_val),
                );
                if let Some(total_sz) =
                    known_size.filter(|s| *s > (TAIL_CACHE_BYTES as u64 + PREFETCH_HEAD_BYTES as u64))
                {
                    let tail_start = total_sz - TAIL_CACHE_BYTES as u64;
                    let tail_range = format!("bytes={tail_start}-{}", total_sz - 1);
                    let tail_fut = send_cdn_stream_request(
                        &cdn_client,
                        &raw_url,
                        false,
                        &extra_headers,
                        Some(&tail_range),
                    );
                    let (h_res, t_res) = tokio::join!(head_fut, tail_fut);
                    if let Ok(resp) = h_res {
                        if resp.status().is_success() || resp.status().as_u16() == 206 {
                            let _ = self
                                .ingest_prefetch_response(&[clean_path], resp, fallback_ct)
                                .await;
                        }
                    }
                    if let Ok(tresp) = t_res {
                        if tresp.status().is_success() || tresp.status().as_u16() == 206 {
                            if let Ok(tb) = tresp.bytes().await {
                                self.put_tail_cache(
                                    clean_path,
                                    tail_start,
                                    tb.to_vec(),
                                    total_sz,
                                    fallback_ct.to_string(),
                                )
                                .await;
                            }
                        }
                    }
                } else if let Ok(resp) = head_fut.await {
                    if resp.status().is_success() || resp.status().as_u16() == 206 {
                        let _ = self
                            .ingest_prefetch_response(&[clean_path], resp, fallback_ct)
                            .await;
                    }
                }
            }
        }
    }

    async fn ingest_prefetch_response(
        &self,
        keys: &[&str],
        resp: reqwest::Response,
        fallback_ct: &str,
    ) -> Option<u64> {
        let headers = resp.headers();
        let total_size = headers
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_total_size_from_content_range)
            .or_else(|| {
                if resp.status().as_u16() == 200 {
                    headers
                        .get("content-length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                } else {
                    None
                }
            });
        let ct = select_effective_content_type(
            headers.get("content-type").and_then(|v| v.to_str().ok()),
            fallback_ct,
        )
        .to_string();

        let mut buf = Vec::with_capacity(PREFETCH_HEAD_BYTES.min(512 * 1024));
        let mut body_stream = resp.bytes_stream();
        while let Some(chunk_res) = body_stream.next().await {
            let Ok(chunk) = chunk_res else {
                break;
            };
            let remain = PREFETCH_HEAD_BYTES.saturating_sub(buf.len());
            if remain == 0 {
                break;
            }
            if chunk.len() <= remain {
                buf.extend_from_slice(&chunk);
            } else {
                buf.extend_from_slice(&chunk[..remain]);
                break;
            }
        }
        if !buf.is_empty() {
            for k in keys {
                self.put_head_cache(k, buf.clone(), total_size, ct.clone())
                    .await;
            }
        }
        total_size
    }

    /// 解析任意云端视频文件的多画质流列表：
    /// - 夸克网盘：完整保留「Z 至臻影音 超高清 60帧 HDR」、「SVIP 原画母片」、「4K / 2K / 超清 1080P / 高清 720P / 流畅 360P」与「智能 自动选择清晰度」，并并行预热原画直链；
    /// - 阿里云盘及其他网盘：保留「原画母片直链」并自动聚合 OpenList `video_preview` H.264 多清晰度流（兼容 4K H.265 软硬解回退）。
    pub async fn resolve_video_play_sources(
        self: &Arc<Self>,
        full_path: &str,
    ) -> Result<VideoPlaySourcesResponse, String> {
        let clean_path = normalize_cloud_path(full_path);

        if let Some((cached, ts)) = self.video_sources_cache.read().await.get(&clean_path).cloned() {
            if ts.elapsed() < Duration::from_secs(VIDEO_SOURCES_CACHE_TTL_SECS) {
                return Ok(cached);
            }
        }

        let drive_kind = CloudDriveKind::from_driver_or_path("", &clean_path);
        let fallback_url = self.build_file_stream_url(&clean_path);
        let ext_hint = clean_path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_else(|| "mp4".to_string());

        if drive_kind == CloudDriveKind::Quark {
            if let Ok((mount_path, root_fid, cookie)) =
                self.find_quark_mount_for_path(&clean_path).await
            {
                if let Ok((fid, file_size)) = self
                    .resolve_quark_file_fid(&mount_path, &root_fid, &cookie, &clean_path)
                    .await
                {
                    let raw_url = self.build_quark_raw_url(&fid, &mount_path, &ext_hint, &clean_path);
                    let is_hevc = looks_like_hevc_filename(&clean_path);
                    let quark_web_friendly = is_web_native_friendly_container(&ext_hint)
                        && !is_hevc
                        && !looks_like_web_incompatible_audio(&clean_path);
                    // 并行拉取多档位转码流 + 预热 SVIP 原画 download_url + 桌面端非原生容器极速探针，零额外串行耗时
                    let (transcode_res, _dl_warm, probe_meta) = tokio::join!(
                        self.fetch_quark_transcode_streams(&cookie, &fid, &mount_path),
                        self.get_cached_or_fetch_quark_download_url(&mount_path, &cookie, &fid, false),
                        async {
                            if !cfg!(target_os = "android") && !quark_web_friendly {
                                self.probe_local_stream_meta(&clean_path).await
                            } else {
                                self.get_cached_media_probe(&clean_path).await
                            }
                        }
                    );
                    let (transcode_list, quark_api_duration) =
                        transcode_res.unwrap_or_else(|_| (Vec::new(), None));
                    let mut probed_duration = probe_meta
                        .as_ref()
                        .map(|m| m.duration_sec)
                        .filter(|d| *d > 0.0)
                        .or(quark_api_duration);
                    if probed_duration.is_none() {
                        probed_duration = self
                            .probe_lightweight_duration_sec(&clean_path, Some(&raw_url))
                            .await;
                    }

                    let size_tag = format_compact_bytes(file_size);
                    let raw_sub = if size_tag.is_empty() {
                        format!("{} 原始无损母片", ext_hint.to_ascii_uppercase())
                    } else {
                        format!("{size_tag} · {} 母片无损", ext_hint.to_ascii_uppercase())
                    };

                    // 挑选兼容性最强且画质最高的云端转码流
                    let best_mp4_transcode = transcode_list
                        .iter()
                        .find(|s| !s.is_hls)
                        .cloned()
                        .or_else(|| transcode_list.first().cloned());

                    let mut sources = Vec::new();

                    // 1. 夸克接口真实返回的全部档位（仅当接口真的下发 HDR / 杜比视界档时才会出现「至臻影音」卡片，绝不伪造）
                    sources.extend(transcode_list);

                    // 2. 桌面端内置 FFmpeg 零转码无损 Remux + 精确 Seek（彻底解决 Chromium MKV 音频轨 Seek 卡死）
                    #[cfg(not(target_os = "android"))]
                    let mut desktop_ffmpeg_id: Option<String> = None;
                    #[cfg(not(target_os = "android"))]
                    {
                        let has_ffmpeg = {
                            let mgr = self.ol_manager.lock().await;
                            find_portable_ffmpeg_binary(&mgr.paths).is_some()
                        };
                        if has_ffmpeg {
                            let remux_mode = if is_hevc { "transcode" } else { "auto" };
                            let w = probe_meta.as_ref().map(|m| m.width).unwrap_or(0);
                            let h = probe_meta.as_ref().map(|m| m.height).unwrap_or(0);
                            let res_hint = if w > 0 && h > 0 {
                                format!("{w}×{h} · 无损秒拖")
                            } else if is_hevc {
                                "内置 H.265 实时解码".to_string()
                            } else {
                                format!("{} 原画无损秒拖", ext_hint.to_ascii_uppercase())
                            };
                            sources.push(VideoQualitySource {
                                id: "local_ffmpeg_compat".to_string(),
                                label: if is_hevc {
                                    "高清兼容".to_string()
                                } else {
                                    "原画极速".to_string()
                                },
                                sub_label: res_hint,
                                badge: if is_hevc {
                                    "解码".to_string()
                                } else {
                                    "原画".to_string()
                                },
                                url: self.build_ffmpeg_compat_url(&clean_path, remux_mode),
                                is_hls: false,
                                is_featured: false,
                                hdr_enhance: false,
                                container_ext: "mp4".to_string(),
                                fps: 0.0,
                                size_bytes: file_size,
                                width: w,
                                height: h,
                                is_raw_source: false,
                                is_compat_transcode: true,
                            });
                            if !is_hevc {
                                sources.push(VideoQualitySource {
                                    id: "local_ffmpeg_transcode".to_string(),
                                    label: "万能转码".to_string(),
                                    sub_label: "内置 H.264 极速软解".to_string(),
                                    badge: "兜底".to_string(),
                                    url: self.build_ffmpeg_compat_url(&clean_path, "transcode"),
                                    is_hls: false,
                                    is_featured: false,
                                    hdr_enhance: false,
                                    container_ext: "mp4".to_string(),
                                    fps: 0.0,
                                    size_bytes: 0,
                                    width: w,
                                    height: h,
                                    is_raw_source: false,
                                    is_compat_transcode: true,
                                });
                            }
                            desktop_ffmpeg_id = Some("local_ffmpeg_compat".to_string());
                        }
                    }

                    // 3. SVIP+ 原画母片直通（使用夸克桌面客户端 UA 解锁任意 GB 级原盘直链）
                    sources.push(VideoQualitySource {
                        id: "svip_raw".to_string(),
                        label: "原画母片".to_string(),
                        sub_label: raw_sub,
                        badge: "SVIP".to_string(),
                        url: raw_url.clone(),
                        is_hls: false,
                        is_featured: false,
                        hdr_enhance: false,
                        container_ext: ext_hint.clone(),
                        fps: 0.0,
                        size_bytes: file_size,
                        width: 0,
                        height: 0,
                        is_raw_source: true,
                        is_compat_transcode: false,
                    });

                    // 4. 智能 · 自动选择清晰度
                    let smart_target = if cfg!(target_os = "android") || quark_web_friendly {
                        (raw_url.clone(), false, ext_hint.clone())
                    } else {
                        #[cfg(not(target_os = "android"))]
                        {
                            if let Some(ref cid) = desktop_ffmpeg_id {
                                let u = sources
                                    .iter()
                                    .find(|s| s.id == *cid)
                                    .map(|s| s.url.clone())
                                    .unwrap_or_else(|| raw_url.clone());
                                (u, false, "mp4".to_string())
                            } else if let Some(ref b) = best_mp4_transcode {
                                (b.url.clone(), b.is_hls, b.container_ext.clone())
                            } else {
                                (raw_url.clone(), false, ext_hint.clone())
                            }
                        }
                        #[cfg(target_os = "android")]
                        {
                            let _ = &best_mp4_transcode;
                            (raw_url.clone(), false, ext_hint.clone())
                        }
                    };

                    sources.push(VideoQualitySource {
                        id: "smart_auto".to_string(),
                        label: "智能".to_string(),
                        sub_label: "自动选择清晰度".to_string(),
                        badge: String::new(),
                        url: smart_target.0,
                        is_hls: smart_target.1,
                        is_featured: false,
                        hdr_enhance: false,
                        container_ext: smart_target.2,
                        fps: 0.0,
                        size_bytes: 0,
                        width: 0,
                        height: 0,
                        is_raw_source: false,
                        is_compat_transcode: false,
                    });

                    // 5. 本地 OpenList 代理备用通道
                    sources.push(VideoQualitySource {
                        id: "openlist_raw".to_string(),
                        label: "兼容直通".to_string(),
                        sub_label: "本地网关备用源".to_string(),
                        badge: String::new(),
                        url: fallback_url.clone(),
                        is_hls: false,
                        is_featured: false,
                        hdr_enhance: false,
                        container_ext: ext_hint.clone(),
                        fps: 0.0,
                        size_bytes: file_size,
                        width: 0,
                        height: 0,
                        is_raw_source: false,
                        is_compat_transcode: false,
                    });

                    // 默认起播源：
                    // - Android 端内置原生 Media3+FFmpeg 内核直接优先原画母片；
                    // - 桌面 WebView2 对原生 MP4/WEBM/MOV 直接原画直通；对 MKV/HEVC/AC3 优先内置 FFmpeg 零转码无损原画秒拖通道！
                    let default_id = if cfg!(target_os = "android") || quark_web_friendly {
                        "svip_raw".to_string()
                    } else {
                        #[cfg(not(target_os = "android"))]
                        {
                            if let Some(cid) = desktop_ffmpeg_id {
                                cid
                            } else if let Some(ref b) = best_mp4_transcode {
                                b.id.clone()
                            } else {
                                "svip_raw".to_string()
                            }
                        }
                        #[cfg(target_os = "android")]
                        {
                            "svip_raw".to_string()
                        }
                    };

                    let audio_note = if cfg!(target_os = "android") {
                        "内置原生硬解 + 全音频解码内核 · 原画直通".to_string()
                    } else if quark_web_friendly {
                        "默认原画母片直通（原始音轨）".to_string()
                    } else {
                        format!(
                            "内置原画极速无损解封装（{} 秒开秒拖，可随时切换云端清晰度）",
                            ext_hint.to_ascii_uppercase()
                        )
                    };

                    let out = VideoPlaySourcesResponse {
                        default_source_id: default_id,
                        drive_kind,
                        quark_svip_unlocked: true,
                        audio_note,
                        sources,
                        duration_sec: probed_duration,
                    };
                    self.video_sources_cache
                        .write()
                        .await
                        .insert(clean_path.clone(), (out.clone(), Instant::now()));
                    return Ok(out);
                }
            }
        }

        // 阿里云盘 / Google Drive / 本地磁盘 / 其他网盘：聚合原画流 + OpenList video_preview 多清晰度转码流 + 桌面端 FFmpeg 本地兼容流
        let mut generic_sources = Vec::new();
        let is_hevc = looks_like_hevc_filename(&clean_path);
        let web_friendly = is_web_native_friendly_container(&ext_hint)
            && !is_hevc
            && !looks_like_web_incompatible_audio(&clean_path);

        let (preview_transcodes, probe_meta) = tokio::join!(
            async {
                if matches!(drive_kind, CloudDriveKind::Aliyun | CloudDriveKind::Baidu) {
                    self.fetch_openlist_video_preview_streams(&clean_path, drive_kind.clone())
                        .await
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            },
            async {
                if !cfg!(target_os = "android") && !web_friendly {
                    self.probe_local_stream_meta(&clean_path).await
                } else {
                    self.get_cached_media_probe(&clean_path).await
                }
            }
        );
        let mut probed_duration = probe_meta
            .as_ref()
            .map(|m| m.duration_sec)
            .filter(|d| *d > 0.0);
        if probed_duration.is_none() {
            probed_duration = self
                .probe_lightweight_duration_sec(&clean_path, Some(&fallback_url))
                .await;
        }

        let best_preview = preview_transcodes.first().cloned();

        generic_sources.push(VideoQualitySource {
            id: "openlist_raw".to_string(),
            label: "原画母片".to_string(),
            sub_label: format!("{} 原始无损直链", ext_hint.to_ascii_uppercase()),
            badge: "原画".to_string(),
            url: fallback_url.clone(),
            is_hls: ext_hint == "m3u8",
            is_featured: false,
            hdr_enhance: false,
            container_ext: ext_hint.clone(),
            fps: 0.0,
            size_bytes: 0,
            width: 0,
            height: 0,
            is_raw_source: true,
            is_compat_transcode: false,
        });

        generic_sources.extend(preview_transcodes);

        #[cfg(not(target_os = "android"))]
        let mut local_compat_id: Option<String> = None;
        #[cfg(not(target_os = "android"))]
        {
            let has_ffmpeg = {
                let mgr = self.ol_manager.lock().await;
                find_portable_ffmpeg_binary(&mgr.paths).is_some()
            };
            if has_ffmpeg {
                let remux_mode = if is_hevc { "transcode" } else { "auto" };
                let w = probe_meta.as_ref().map(|m| m.width).unwrap_or(0);
                let h = probe_meta.as_ref().map(|m| m.height).unwrap_or(0);
                generic_sources.push(VideoQualitySource {
                    id: "local_ffmpeg_compat".to_string(),
                    label: if is_hevc {
                        "高清兼容".to_string()
                    } else {
                        "原画极速".to_string()
                    },
                    sub_label: if w > 0 && h > 0 && !is_hevc {
                        format!("{w}×{h} · 无损秒拖")
                    } else if is_hevc {
                        "内置 H.265 实时解码".to_string()
                    } else {
                        format!("{} 原画无损秒拖", ext_hint.to_ascii_uppercase())
                    },
                    badge: if is_hevc {
                        "内置解码".to_string()
                    } else {
                        "原画".to_string()
                    },
                    url: self.build_ffmpeg_compat_url(&clean_path, remux_mode),
                    is_hls: false,
                    is_featured: false,
                    hdr_enhance: false,
                    container_ext: "mp4".to_string(),
                    fps: 0.0,
                    size_bytes: 0,
                    width: w,
                    height: h,
                    is_raw_source: false,
                    is_compat_transcode: true,
                });
                if !is_hevc {
                    generic_sources.push(VideoQualitySource {
                        id: "local_ffmpeg_transcode".to_string(),
                        label: "万能转码".to_string(),
                        sub_label: "内置 H.264 极速软解".to_string(),
                        badge: "兜底".to_string(),
                        url: self.build_ffmpeg_compat_url(&clean_path, "transcode"),
                        is_hls: false,
                        is_featured: false,
                        hdr_enhance: false,
                        container_ext: "mp4".to_string(),
                        fps: 0.0,
                        size_bytes: 0,
                        width: w,
                        height: h,
                        is_raw_source: false,
                        is_compat_transcode: true,
                    });
                }
                local_compat_id = Some("local_ffmpeg_compat".to_string());
            }
        }

        let default_generic = if cfg!(target_os = "android") {
            // Android 端由原生 Media3 + FFmpeg 全能内核驱动，直接原画母片硬解起播！
            "openlist_raw".to_string()
        } else if web_friendly {
            "openlist_raw".to_string()
        } else {
            #[cfg(not(target_os = "android"))]
            {
                // 桌面端对 MKV/H.265 优先本地 FFmpeg 1080P/原画无损秒拖流（画质远超阿里云 540P 免费转码）
                if let Some(cid) = local_compat_id {
                    cid
                } else if let Some(ref b) = best_preview {
                    b.id.clone()
                } else {
                    "openlist_raw".to_string()
                }
            }
            #[cfg(target_os = "android")]
            {
                let _ = &best_preview;
                "openlist_raw".to_string()
            }
        };

        let audio_note = if cfg!(target_os = "android") {
            "内置原生硬解 + 全音频解码内核 · 原画直通".to_string()
        } else if !web_friendly {
            "内置原画极速无损解封装 · 秒开秒拖".to_string()
        } else {
            "原画流式直通（原始音轨）".to_string()
        };

        let out = VideoPlaySourcesResponse {
            default_source_id: default_generic,
            drive_kind,
            quark_svip_unlocked: false,
            audio_note,
            sources: generic_sources,
            duration_sec: probed_duration,
        };
        self.video_sources_cache
            .write()
            .await
            .insert(clean_path, (out.clone(), Instant::now()));
        Ok(out)
    }

    async fn fetch_openlist_video_preview_streams(
        &self,
        clean_path: &str,
        drive_kind: CloudDriveKind,
    ) -> Result<Vec<VideoQualitySource>, String> {
        let (client, base_url, token) = self.get_cached_api_ctx().await?;
        let fut = client
            .post(format!("{base_url}/api/fs/other"))
            .header("Authorization", &token)
            .json(&json!({
                "path": clean_path,
                "password": "",
                "method": "video_preview"
            }))
            .send();

        let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_millis(4000), fut).await else {
            return Ok(Vec::new());
        };
        let Ok(body) = resp.json::<Value>().await else {
            return Ok(Vec::new());
        };
        if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
            return Ok(Vec::new());
        }
        let Some(tasks) = body
            .pointer("/data/video_preview_play_info/live_transcoding_task_list")
            .and_then(|v| v.as_array())
        else {
            return Ok(Vec::new());
        };

        let referer = match drive_kind {
            CloudDriveKind::Aliyun => "https://www.aliyundrive.com/",
            CloudDriveKind::Baidu => "https://pan.baidu.com/",
            _ => "",
        };

        let mut out = Vec::new();
        for task in tasks {
            let raw_url = task.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
            if raw_url.is_empty() {
                continue;
            }
            let tid = task
                .get("template_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_uppercase();
            let width = task
                .get("template_width")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let height = task
                .get("template_height")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;

            let (ord, label, sub_label, badge) = match tid.as_str() {
                "QHD" | "2K" | "4K" => (1, "超高清", "2K / 4K", "VIP"),
                "FHD" => (2, "超清", "1080P", "VIP"),
                "HD" => (3, "高清", "720P", ""),
                "SD" => (4, "标清", "540P", ""),
                "LD" => (5, "流畅", "360P", ""),
                other => (6, other, "云端转码", ""),
            };

            let lower_u = raw_url.to_ascii_lowercase();
            let is_hls = lower_u.contains(".m3u8") || lower_u.contains("m3u8") || !lower_u.contains(".mp4");
            let proxied = self.build_ext_media_proxy_url(raw_url, referer);

            out.push((
                ord,
                VideoQualitySource {
                    id: format!("ol_preview_{}", tid.to_ascii_lowercase()),
                    label: label.to_string(),
                    sub_label: if width > 0 && height > 0 {
                        format!("{sub_label} · {width}×{height}")
                    } else {
                        sub_label.to_string()
                    },
                    badge: badge.to_string(),
                    url: proxied,
                    is_hls,
                    is_featured: false,
                    hdr_enhance: false,
                    container_ext: if is_hls {
                        "m3u8".to_string()
                    } else {
                        "mp4".to_string()
                    },
                    fps: 0.0,
                    size_bytes: 0,
                    width,
                    height,
                    is_raw_source: false,
                    is_compat_transcode: false,
                },
            ));
        }

        out.sort_by_key(|(ord, _)| *ord);
        Ok(out.into_iter().map(|(_, s)| s).collect())
    }

    async fn find_quark_mount_for_path(
        &self,
        clean_path: &str,
    ) -> Result<(String, String, String), String> {
        let mount_key = clean_path
            .split('/')
            .filter(|s| !s.is_empty())
            .next()
            .map(|seg| format!("/{seg}"))
            .unwrap_or_else(|| "/quark".to_string());
        {
            let guard = self.quark_mount_cache.read().await;
            if let Some((mp, rfid, ck, ts)) = guard.get(&mount_key) {
                if ts.elapsed() < Duration::from_secs(MOUNT_META_CACHE_TTL_SECS) {
                    return Ok((mp.clone(), rfid.clone(), ck.clone()));
                }
            }
        }

        let (client, base_url, token) = self.get_cached_api_ctx().await?;
        let resp = client
            .get(format!("{base_url}/api/admin/storage/list"))
            .header("Authorization", &token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let arr = body
            .pointer("/data/content")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "无存储列表".to_string())?;

        for item in arr {
            let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
            if !driver.eq_ignore_ascii_case("Quark") {
                continue;
            }
            let mp = item
                .get("mount_path")
                .and_then(|v| v.as_str())
                .unwrap_or("/quark")
                .trim_end_matches('/')
                .to_string();
            if clean_path == mp || clean_path.starts_with(&format!("{mp}/")) {
                let addition: Value = item
                    .get("addition")
                    .and_then(|v| v.as_str())
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                let cookie = addition
                    .get("cookie")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let root_fid = addition
                    .get("root_folder_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("0")
                    .to_string();
                if !cookie.is_empty() {
                    self.quark_mount_cache.write().await.insert(
                        mp.clone(),
                        (mp.clone(), root_fid.clone(), cookie.clone(), Instant::now()),
                    );
                    return Ok((mp, root_fid, cookie));
                }
            }
        }
        Err("未找到匹配的夸克网盘挂载凭证".to_string())
    }

    /// 当夸克直连接口因 `__puus` 过期返回 401/403 时，单飞互斥触发 OpenList 刷新目录并回读自动续期后的最新 Cookie
    async fn refresh_quark_cookie_via_openlist(&self, mount_path: &str) -> Option<String> {
        let _guard = self.quark_cookie_refresh_lock.lock().await;
        // 双检：若上一个并发请求在 5 秒内刚刚刷新过挂载缓存，直接复用最新 Cookie
        {
            let mc = self.quark_mount_cache.read().await;
            if let Some((_, _, ck, ts)) = mc.get(mount_path) {
                if ts.elapsed() < Duration::from_secs(5) && !ck.trim().is_empty() {
                    return Some(ck.clone());
                }
            }
        }
        self.quark_mount_cache.write().await.remove(mount_path);
        *self.quark_api_client_cache.write().await = None;
        *self.quark_stream_client_cache.write().await = None;
        let (client, base_url, token) = self.get_cached_api_ctx().await.ok()?;
        let _ = crate::fs_ops::list_directory(&client, &base_url, &token, mount_path, true).await;
        self.find_quark_mount_for_path(mount_path)
            .await
            .ok()
            .map(|(_, _, c)| c)
            .filter(|c| !c.trim().is_empty())
    }

    /// 按文件名通过夸克 `file/search` 精准兜底定位真实 `fid`（自愈旧版平铺路径或文件移动后的路径失配）
    async fn search_quark_file_fid_by_name(
        &self,
        mount_path: &str,
        cookie: &str,
        file_name: &str,
    ) -> Result<(String, u64), String> {
        let target_name = file_name.trim();
        if target_name.is_empty() {
            return Err("搜索文件名为空".to_string());
        }
        let url = format!(
            "https://drive-pc.quark.cn/1/clouddrive/file/search?pr=ucpro&fr=pc&q={}&_page=1&_size=12&_fetch_total=0",
            percent_encode_component(target_name)
        );
        let mut active_cookie = cookie.to_string();
        for attempt in 0..2 {
            let q_client = self.get_pooled_quark_api_client(&active_cookie).await?;
            let resp = q_client.get(&url).send().await.map_err(|e| e.to_string())?;
            if matches!(resp.status().as_u16(), 401 | 403) && attempt == 0 {
                if let Some(fresh) = self.refresh_quark_cookie_via_openlist(mount_path).await {
                    active_cookie = fresh;
                    continue;
                }
            }
            if !resp.status().is_success() {
                return Err(format!("夸克文件名搜索返回 HTTP {}", resp.status().as_u16()));
            }
            let body: Value = resp.json().await.map_err(|e| e.to_string())?;
            if let Some(list) = body.pointer("/data/list").and_then(|v| v.as_array()) {
                let exact = list.iter().find(|item| {
                    let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
                        || item.get("file_type").and_then(|v| v.as_i64()) == Some(0);
                    if is_dir {
                        return false;
                    }
                    item.get("file_name")
                        .and_then(|v| v.as_str())
                        .map(|n| n.trim() == target_name)
                        .unwrap_or(false)
                });
                let fallback = exact.or_else(|| {
                    list.iter().find(|item| {
                        let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
                            || item.get("file_type").and_then(|v| v.as_i64()) == Some(0);
                        if is_dir {
                            return false;
                        }
                        item.get("file_name")
                            .and_then(|v| v.as_str())
                            .map(|n| n.trim().eq_ignore_ascii_case(target_name))
                            .unwrap_or(false)
                    })
                });
                if let Some(hit) = fallback {
                    if let Some(fid) = hit.get("fid").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        let sz = hit.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                        return Ok((fid.to_string(), sz));
                    }
                }
            }
            break;
        }
        Err(format!("未在夸克全盘搜索到文件: {target_name}"))
    }

    async fn resolve_quark_file_fid(
        self: &Arc<Self>,
        mount_path: &str,
        root_fid: &str,
        cookie: &str,
        clean_path: &str,
    ) -> Result<(String, u64), String> {
        if let Some(cached) = self.quark_fid_cache.read().await.get(clean_path).cloned() {
            if let Some((fid, sz_s)) = cached.split_once('|') {
                return Ok((fid.to_string(), sz_s.parse::<u64>().unwrap_or(0)));
            }
        }
        // 单飞互斥锁：播放器并发发 HEAD + GET 时，仅执行 1 次夸克目录解析，后续请求立刻共享缓存
        let _resolve_guard = self.quark_fid_resolve_lock.lock().await;
        if let Some(cached) = self.quark_fid_cache.read().await.get(clean_path).cloned() {
            if let Some((fid, sz_s)) = cached.split_once('|') {
                return Ok((fid.to_string(), sz_s.parse::<u64>().unwrap_or(0)));
            }
        }

        let rel = clean_path
            .strip_prefix(mount_path)
            .unwrap_or("")
            .trim_matches('/');
        let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            return Err("目标夸克路径为空".to_string());
        }

        let mut active_cookie = cookie.to_string();
        let mut q_client = self.get_pooled_quark_api_client(&active_cookie).await?;
        let mut cur_fid = root_fid.to_string();
        let mut cur_prefix = mount_path.to_string();
        let mut final_size = 0u64;
        let mut cookie_refreshed = false;
        let mut walk_failed = false;

        for seg in segs.iter() {
            let parent_prefix = cur_prefix.clone();
            cur_prefix = format!("{cur_prefix}/{seg}");

            if let Some(cached_entry) = self.quark_fid_cache.read().await.get(&cur_prefix).cloned()
            {
                if let Some((cfid, csz)) = cached_entry.split_once('|') {
                    cur_fid = cfid.to_string();
                    final_size = csz.parse::<u64>().unwrap_or(0);
                    continue;
                }
            }

            let mut found: Option<(String, u64)> = None;
            let mut batch_to_cache = Vec::<(String, String)>::new();

            for page in 1..=15 {
                let url = format!(
                    "https://drive-pc.quark.cn/1/clouddrive/file/sort?pr=ucpro&fr=pc&pdir_fid={}&_page={page}&_size=200&_fetch_total=0",
                    percent_encode_component(&cur_fid)
                );
                let mut resp = q_client.get(&url).send().await.map_err(|e| e.to_string())?;
                if matches!(resp.status().as_u16(), 401 | 403) && !cookie_refreshed {
                    cookie_refreshed = true;
                    if let Some(fresh) = self.refresh_quark_cookie_via_openlist(mount_path).await {
                        active_cookie = fresh;
                        q_client = self.get_pooled_quark_api_client(&active_cookie).await?;
                        resp = q_client.get(&url).send().await.map_err(|e| e.to_string())?;
                    }
                }
                let body: Value = resp.json().await.map_err(|e| e.to_string())?;
                let Some(list) = body.pointer("/data/list").and_then(|v| v.as_array()) else {
                    break;
                };
                let count = list.len();
                for item in list {
                    let fname = item
                        .get("file_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    let Some(fid) = item.get("fid").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let sz = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                    if !fname.is_empty() {
                        batch_to_cache.push((
                            format!("{parent_prefix}/{fname}"),
                            format!("{fid}|{sz}"),
                        ));
                    }
                    if found.is_none() && (fname == *seg || fname.eq_ignore_ascii_case(seg)) {
                        found = Some((fid.to_string(), sz));
                    }
                }
                if found.is_some() || count < 200 {
                    break;
                }
            }

            if !batch_to_cache.is_empty() {
                let mut w = self.quark_fid_cache.write().await;
                for (k, v) in batch_to_cache {
                    w.insert(k, v);
                }
                drop(w);
                self.schedule_persist_fid_cache();
            }

            let Some((next_fid, sz)) = found else {
                walk_failed = true;
                break;
            };
            self.quark_fid_cache
                .write()
                .await
                .insert(cur_prefix.clone(), format!("{next_fid}|{sz}"));
            self.schedule_persist_fid_cache();
            cur_fid = next_fid;
            final_size = sz;
        }

        if walk_failed {
            if let Some(target_file_name) = segs.last() {
                if let Ok((found_fid, found_sz)) = self
                    .search_quark_file_fid_by_name(mount_path, &active_cookie, target_file_name)
                    .await
                {
                    self.quark_fid_cache
                        .write()
                        .await
                        .insert(clean_path.to_string(), format!("{found_fid}|{found_sz}"));
                    self.schedule_persist_fid_cache();
                    return Ok((found_fid, found_sz));
                }
            }
            return Err(format!("未在夸克目录中找到项: {clean_path}"));
        }

        Ok((cur_fid, final_size))
    }

    async fn fetch_quark_transcode_streams(
        &self,
        cookie: &str,
        fid: &str,
        mount_path: &str,
    ) -> Result<(Vec<VideoQualitySource>, Option<f64>), String> {
        let mut active_cookie = cookie.to_string();
        let mut resp = self
            .get_pooled_quark_api_client(&active_cookie)
            .await?
            .post("https://drive-pc.quark.cn/1/clouddrive/file/v2/play?pr=ucpro&fr=pc")
            .json(&json!({
                "fid": fid,
                "resolutions": "dolby_vision,hdr,qd,4k,2k,super,high,normal,low",
                "supports": "fmp4,m3u8"
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some(fresh) = self.refresh_quark_cookie_via_openlist(mount_path).await {
                active_cookie = fresh;
                resp = self
                    .get_pooled_quark_api_client(&active_cookie)
                    .await?
                    .post("https://drive-pc.quark.cn/1/clouddrive/file/v2/play?pr=ucpro&fr=pc")
                    .json(&json!({
                        "fid": fid,
                        "resolutions": "dolby_vision,hdr,qd,4k,2k,super,high,normal,low",
                        "supports": "fmp4,m3u8"
                    }))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let api_duration_sec = extract_quark_api_duration_sec(&body);
        let Some(video_list) = body.pointer("/data/video_list").and_then(|v| v.as_array()) else {
            return Ok((Vec::new(), api_duration_sec));
        };

        let present_codes: HashSet<String> = video_list
            .iter()
            .filter_map(|it| {
                let u = it
                    .pointer("/video_info/url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if u.is_empty() {
                    return None;
                }
                it.get("resolution")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_ascii_lowercase())
            })
            .collect();

        let has_both_high_and_normal =
            present_codes.contains("high") && present_codes.contains("normal");

        let mut list = Vec::new();
        for item in video_list {
            let res_code = item
                .get("resolution")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let member_right = item
                .get("member_right")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let Some(vinfo) = item.get("video_info") else {
                continue;
            };
            let raw_url = vinfo
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_url.is_empty() {
                continue;
            }
            let width = vinfo.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let height = vinfo.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let size = vinfo.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let fps = vinfo
                .get("fps")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;

            let badge = if member_right.contains("svip")
                || matches!(
                    res_code.as_str(),
                    "dolby_vision" | "hdr" | "qd" | "4k" | "2k" | "super"
                ) {
                "SVIP".to_string()
            } else if member_right.contains("vip") {
                "VIP".to_string()
            } else {
                String::new()
            };

            let (order, label, mut sub_label, is_featured, hdr_enhance) =
                map_quark_resolution_meta(&res_code, width, height, fps, has_both_high_and_normal);
            if !is_featured && width > 0 && height > 0 {
                // 如实展示夸克接口返回的真实分辨率（例如 super 档实际为 1440×810）
                sub_label = format!("{width}×{height}");
            }

            let lower_url = raw_url.to_ascii_lowercase();
            let is_hls = lower_url.contains(".m3u8") || lower_url.contains("/media.m3u8");
            let proxied = self.build_quark_hls_proxy_url(raw_url, mount_path);

            list.push((
                order,
                VideoQualitySource {
                    id: format!("quark_{res_code}"),
                    label,
                    sub_label,
                    badge,
                    url: proxied,
                    is_hls,
                    is_featured,
                    hdr_enhance,
                    container_ext: if is_hls {
                        "m3u8".to_string()
                    } else {
                        "mp4".to_string()
                    },
                    fps,
                    size_bytes: size,
                    width,
                    height,
                    is_raw_source: false,
                    is_compat_transcode: false,
                },
            ));
        }

        list.sort_by_key(|(ord, _)| *ord);
        Ok((list.into_iter().map(|(_, s)| s).collect(), api_duration_sec))
    }

    async fn get_cached_or_fetch_quark_download_url(
        &self,
        mount_path: &str,
        cookie: &str,
        fid: &str,
        force_refresh: bool,
    ) -> Result<(String, String), String> {
        let key = fid.to_string();
        if !force_refresh {
            if let Some((url, ts)) = self.quark_dl_cache.read().await.get(&key).cloned() {
                if ts.elapsed() < Duration::from_secs(480) {
                    return Ok((url, cookie.to_string()));
                }
            }
        }
        let mut active_cookie = cookie.to_string();
        let mut resp = self
            .get_pooled_quark_api_client(&active_cookie)
            .await?
            .post("https://drive-pc.quark.cn/1/clouddrive/file/download?pr=ucpro&fr=pc")
            .json(&json!({ "fids": [fid] }))
            .send()
            .await
            .map_err(|e| format!("请求夸克 SVIP+ 原片直链失败: {e}"))?;
        if matches!(resp.status().as_u16(), 401 | 403) {
            if let Some(fresh) = self.refresh_quark_cookie_via_openlist(mount_path).await {
                active_cookie = fresh;
                resp = self
                    .get_pooled_quark_api_client(&active_cookie)
                    .await?
                    .post("https://drive-pc.quark.cn/1/clouddrive/file/download?pr=ucpro&fr=pc")
                    .json(&json!({ "fids": [fid] }))
                    .send()
                    .await
                    .map_err(|e| format!("刷新 Cookie 后请求夸克原片直链失败: {e}"))?;
            }
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let dl_url = body
            .pointer("/data/0/download_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let msg = body
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("夸克未返回 download_url");
                format!("夸克原片直链不可用: {msg}")
            })?
            .to_string();

        self.quark_dl_cache
            .write()
            .await
            .insert(key, (dl_url.clone(), std::time::Instant::now()));
        Ok((dl_url, active_cookie))
    }
}

fn duration_from_cached_head(entry: &CachedHeadChunk) -> Option<f64> {
    let complete_head = entry.total_size == Some(entry.bytes.len() as u64);
    let tail = if complete_head { &entry.bytes } else { &entry.tail_bytes };
    crate::ts_to_mp4::probe_media_duration_from_head_tail(&entry.bytes, tail)
}

async fn read_duration_window(
    client: &reqwest::Client,
    url: &str,
    start: u64,
    end: u64,
) -> Option<(Vec<u8>, Option<u64>)> {
    let mut response = client
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
        .send()
        .await
        .ok()?;
    let max_size = end.checked_sub(start)?.checked_add(1)?;
    let (expected_size, mut total_size) = match response.status() {
        reqwest::StatusCode::PARTIAL_CONTENT => {
            let content_range = response.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
            let (range, total) = content_range.strip_prefix("bytes ")?.split_once('/')?;
            let (first, last) = range.split_once('-')?;
            let first = first.parse::<u64>().ok()?;
            let last = last.parse::<u64>().ok()?;
            let total = total.parse::<u64>().ok();
            if first != start || last < first || last > end
                || total.is_some_and(|size| last >= size)
            {
                return None;
            }
            (Some(last - first + 1), total)
        }
        reqwest::StatusCode::OK if start == 0 => (response.content_length(), None),
        _ => return None,
    };
    if expected_size.is_some_and(|size| size > max_size) {
        return None;
    }
    let mut bytes = Vec::with_capacity(expected_size.unwrap_or(0) as usize);
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() as u64 + chunk.len() as u64 > max_size {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() || expected_size.is_some_and(|size| size != bytes.len() as u64) {
        return None;
    }
    if response.status() == reqwest::StatusCode::OK {
        total_size = Some(bytes.len() as u64);
    }
    Some((bytes, total_size))
}

pub(crate) async fn probe_remote_media_duration(client: &reqwest::Client, url: &str) -> Option<f64> {
    use crate::ts_to_mp4::probe_media_duration_from_head_tail;
    let window = TAIL_CACHE_BYTES as u64;
    let (head, total) = read_duration_window(client, url, 0, window - 1).await?;
    if let Some(duration) = probe_media_duration_from_head_tail(&head, &[]) {
        return Some(duration);
    }
    let total = total?;
    if total == head.len() as u64 {
        return probe_media_duration_from_head_tail(&head, &head);
    }
    let tail_start = total.saturating_sub(window);
    let (tail, confirmed_total) = read_duration_window(client, url, tail_start, total - 1).await?;
    if confirmed_total != Some(total) || tail.len() as u64 != total - tail_start {
        return None;
    }
    probe_media_duration_from_head_tail(&head, &tail)
}

/// 从夸克 `/1/clouddrive/file/v2/play` JSON 响应中提取视频总时长（自动兼容秒 / 毫秒表示）。
pub fn extract_quark_api_duration_sec(body: &Value) -> Option<f64> {
    let candidates = [
        body.pointer("/data/video_info/duration"),
        body.pointer("/data/duration"),
        body.pointer("/data/video_list/0/video_info/duration"),
        body.pointer("/data/video_list/0/duration"),
    ];
    for val in candidates.into_iter().flatten() {
        let raw = val
            .as_f64()
            .or_else(|| val.as_i64().map(|n| n as f64))
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<f64>().ok()));
        if let Some(v) = raw.filter(|x| x.is_finite() && *x > 0.0) {
            let secs = if v > 86_400.0 { v / 1000.0 } else { v };
            if (0.5..=604_800.0).contains(&secs) {
                return Some(secs);
            }
        }
    }
    None
}

pub fn map_quark_resolution_meta(
    res_code: &str,
    width: u32,
    height: u32,
    fps: f32,
    has_both_high_and_normal: bool,
) -> (u32, String, String, bool, bool) {
    match res_code {
        "dolby_vision" | "hdr" | "qd" => (
            0,
            "至臻影音".to_string(),
            if fps >= 50.0 {
                format!("超高清 {:.0}帧 HDR", fps)
            } else {
                "超高清 60帧 HDR".to_string()
            },
            true,
            true,
        ),
        "4k" => (1, "4K 超清".to_string(), "2160P".to_string(), false, false),
        "2k" => (2, "2K 超清".to_string(), "1440P".to_string(), false, false),
        "super" => {
            if has_both_high_and_normal {
                (3, "超清+".to_string(), "1080P 高码率".to_string(), false, false)
            } else {
                (3, "超清".to_string(), "1080P".to_string(), false, false)
            }
        }
        "high" => {
            if has_both_high_and_normal {
                (4, "超清".to_string(), "1080P".to_string(), false, false)
            } else {
                (4, "高清".to_string(), "720P".to_string(), false, false)
            }
        }
        "normal" => (5, "高清".to_string(), "720P".to_string(), false, false),
        "low" => (6, "流畅".to_string(), "360P".to_string(), false, false),
        other => {
            let short_edge = width.min(height);
            let sub = if short_edge > 0 {
                format!("{short_edge}P")
            } else {
                other.to_ascii_uppercase()
            };
            (7, "高清".to_string(), sub, false, false)
        }
    }
}

fn build_quark_api_client(cookie: &str) -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(QUARK_CLIENT_UA));
    headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
    let ck = HeaderValue::from_str(cookie.trim()).map_err(|_| "无效夸克 Cookie".to_string())?;
    headers.insert("Cookie", ck);

    reqwest::Client::builder()
        .no_proxy()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(12)
        .pool_idle_timeout(Duration::from_secs(90))
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

fn guess_content_type_by_ext(path_or_ext: &str) -> &'static str {
    let ext = path_or_ext
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or(path_or_ext)
        .to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "ts" | "mts" | "m2ts" => "video/mp2t",
        "m3u8" => "application/vnd.apple.mpegurl; charset=utf-8",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "doc" => "application/msword",
        "pptx" | "ppsx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "ppt" | "pps" => "application/vnd.ms-powerpoint",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xls" => "application/vnd.ms-excel",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "tar" => "application/x-tar",
        "gz" | "tgz" => "application/gzip",
        "csv" => "text/csv; charset=utf-8",
        "md" | "txt" => "text/plain; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn write_simple_response(
    stream: &mut TcpStream,
    status_line: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), std::io::Error> {
    let head = format!(
        "{status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    let _ = stream.shutdown().await;
    Ok(())
}

async fn handle_gateway_connection(gw: Arc<MediaGateway>, mut stream: TcpStream) -> Result<(), ()> {
    let _ = stream.set_nodelay(true);
    let mut buf = vec![0u8; 8192];
    let mut total_read = 0usize;
    loop {
        let n = match tokio::time::timeout(
            Duration::from_secs(8),
            stream.read(&mut buf[total_read..]),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => n,
            _ => return Err(()),
        };
        total_read += n;
        if buf[..total_read].windows(4).any(|w| w == b"\r\n\r\n") || total_read == buf.len() {
            break;
        }
    }

    let req_str = String::from_utf8_lossy(&buf[..total_read]);
    let mut lines = req_str.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_ascii_uppercase();
    let raw_target = parts.next().unwrap_or("/");

    if method == "OPTIONS" {
        let _ =
            write_simple_response(&mut stream, "HTTP/1.1 204 No Content", "text/plain", b"").await;
        return Ok(());
    }

    let mut range_header: Option<String> = None;
    let mut user_agent_header = String::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("range") {
                range_header = Some(v.trim().to_string());
            } else if key.eq_ignore_ascii_case("user-agent") {
                user_agent_header = v.trim().to_string();
            }
        }
    }
    let prefer_webm_for_mkv = !user_agent_header.contains("PureCloud-Android/Media3")
        && !user_agent_header.contains("CloudGlass-Android/Media3");

    let dummy_full = format!("http://127.0.0.1{raw_target}");
    let parsed_url = Url::parse(&dummy_full).map_err(|_| ())?;
    let route = parsed_url.path();
    let mut params = HashMap::new();
    for (k, v) in parsed_url.query_pairs() {
        params.insert(k.to_string(), v.to_string());
    }

    let token = params.get("token").map(|s| s.as_str()).unwrap_or("");
    if token != gw.session_token {
        let _ = write_simple_response(
            &mut stream,
            "HTTP/1.1 403 Forbidden",
            "text/plain",
            b"Forbidden",
        )
        .await;
        return Ok(());
    }

    if gw.sandbox {
        let _ = write_simple_response(
            &mut stream,
            "HTTP/1.1 403 Forbidden",
            "text/plain",
            b"WP-00A media forwarding disabled",
        )
        .await;
        return Ok(());
    }

    match route {
        "/cg-media/file" => {
            let cloud_path = params.get("path").cloned().unwrap_or_default();
            if cloud_path.is_empty() {
                let _ = write_simple_response(
                    &mut stream,
                    "HTTP/1.1 400 Bad Request",
                    "text/plain",
                    b"Missing path",
                )
                .await;
                return Ok(());
            }
            proxy_openlist_file(
                &gw,
                &mut stream,
                &method,
                &cloud_path,
                range_header,
                prefer_webm_for_mkv,
            )
            .await
        }
        "/cg-media/ffmpeg-compat" => {
            let cloud_path = params.get("path").cloned().unwrap_or_default();
            let mode = params
                .get("mode")
                .cloned()
                .unwrap_or_else(|| "auto".to_string());
            let start_sec = params
                .get("start")
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0);
            if cloud_path.is_empty() {
                let _ = write_simple_response(
                    &mut stream,
                    "HTTP/1.1 400 Bad Request",
                    "text/plain",
                    b"Missing path",
                )
                .await;
                return Ok(());
            }
            proxy_ffmpeg_compat_stream(&gw, &mut stream, &method, &cloud_path, &mode, start_sec)
                .await
        }
        "/cg-media/quark-raw" => {
            let fid = params.get("fid").cloned().unwrap_or_default();
            let mount = params
                .get("mount")
                .cloned()
                .unwrap_or_else(|| "/quark".to_string());
            let ext = params
                .get("ext")
                .cloned()
                .unwrap_or_else(|| "mp4".to_string());
            let cloud_path = params.get("path").cloned().unwrap_or_default();
            proxy_quark_raw_stream(
                &gw,
                &mut stream,
                &method,
                &fid,
                &mount,
                &ext,
                &cloud_path,
                range_header,
                prefer_webm_for_mkv,
            )
            .await
        }
        "/cg-media/quark-hls" => {
            let u_b64 = params.get("u").cloned().unwrap_or_default();
            let mount = params
                .get("mount")
                .cloned()
                .unwrap_or_else(|| "/quark".to_string());
            proxy_quark_hls_resource(&gw, &mut stream, &method, &u_b64, &mount, range_header).await
        }
        "/cg-media/ext-stream" => {
            let u_b64 = params.get("u").cloned().unwrap_or_default();
            let r_b64 = params.get("r").cloned().unwrap_or_default();
            proxy_external_media_resource(&gw, &mut stream, &method, &u_b64, &r_b64, range_header)
                .await
        }
        "/cg-media/thumb" => {
            let u_b64 = params.get("u").cloned().unwrap_or_default();
            let kind = params
                .get("kind")
                .cloned()
                .unwrap_or_else(|| "other".to_string());
            let cloud_path = params.get("path").cloned().unwrap_or_default();
            proxy_thumbnail_resource(&gw, &mut stream, &method, &u_b64, &kind, &cloud_path).await
        }
        _ => {
            let _ = write_simple_response(
                &mut stream,
                "HTTP/1.1 404 Not Found",
                "text/plain",
                b"Not Found",
            )
            .await;
            Ok(())
        }
    }
}

fn is_aliyun_cdn_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("aliyundrive")
        || lower.contains("alipan.")
        || lower.contains("alicloudccp")
        || lower.contains("aliyuncs.com")
}

fn parse_openlist_extra_headers(body: &Value) -> HeaderMap {
    let mut extra_headers = HeaderMap::new();
    if let Some(hdr_obj) = body.pointer("/data/header").and_then(|v| v.as_object()) {
        for (hk, hv) in hdr_obj {
            let Ok(hname) = HeaderName::from_bytes(hk.as_bytes()) else {
                continue;
            };
            let val_str = hv
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| {
                    hv.as_array()
                        .and_then(|arr| arr.first())
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            if !val_str.is_empty() {
                if let Ok(hval) = HeaderValue::from_str(&val_str) {
                    extra_headers.insert(hname, hval);
                }
            }
        }
    }
    extra_headers
}

/// 解析单个标准字节区间 Range 头（例如 `bytes=0-65535`、`bytes=0-`、`bytes=1024-2047`）；
/// 多区间或后缀区间返回 None 并直接走上游透传，保证 HTTP 语义 100% 准确。
pub fn parse_single_byte_range(range_header: Option<&str>) -> Option<(u64, Option<u64>)> {
    let raw = range_header?.trim();
    let rest = raw
        .strip_prefix("bytes=")
        .or_else(|| raw.strip_prefix("BYTES="))?
        .trim();
    if rest.is_empty() || rest.contains(',') || rest.starts_with('-') {
        return None;
    }
    let (start_s, end_s) = rest.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end_trimmed = end_s.trim();
    if end_trimmed.is_empty() {
        Some((start, None))
    } else {
        let end = end_trimmed.parse::<u64>().ok()?;
        if end < start {
            None
        } else {
            Some((start, Some(end)))
        }
    }
}

enum HeadServeOutcome {
    Miss,
    Served,
    StreamedPrefix,
}

fn guess_effective_playback_ct(path_or_ext: &str, prefer_webm_for_mkv: bool) -> &'static str {
    let base = guess_content_type_by_ext(path_or_ext);
    if prefer_webm_for_mkv && base == "video/x-matroska" {
        "video/webm"
    } else {
        base
    }
}

async fn try_serve_from_head_cache(
    gw: &Arc<MediaGateway>,
    cache_key: &str,
    stream: &mut TcpStream,
    is_head: bool,
    range_header: Option<&String>,
    allow_seamless_prefix: bool,
    ct_override: Option<&str>,
) -> Result<HeadServeOutcome, ()> {
    let Some(cached) = gw.get_fresh_head_cache(cache_key).await else {
        return Ok(HeadServeOutcome::Miss);
    };
    let effective_ct = ct_override.unwrap_or(cached.content_type.as_str());

    if is_head {
        let Some(total) = cached.total_size else {
            return Ok(HeadServeOutcome::Miss);
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {effective_ct}\r\nContent-Length: {total}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
        );
        stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
        let _ = stream.shutdown().await;
        return Ok(HeadServeOutcome::Served);
    }

    let cached_len = cached.bytes.len() as u64;
    match range_header {
        Some(rh) => {
            let Some((start, end_opt)) = parse_single_byte_range(Some(rh.as_str())) else {
                return Ok(HeadServeOutcome::Miss);
            };
            // 0. 尾段索引 0ms 瞬回（MKV Cues / MP4 尾部 moov 探测：既支持闭合区间也支持开放式 bytes=tail_start-）
            if let (Some(tail_off), Some(total)) = (cached.tail_offset, cached.total_size) {
                let tail_end_excl = tail_off.saturating_add(cached.tail_bytes.len() as u64);
                if !cached.tail_bytes.is_empty() && start >= tail_off && start < total && tail_end_excl >= total {
                    let req_end = end_opt.unwrap_or(total - 1).min(total - 1);
                    if req_end >= start && req_end < tail_end_excl {
                        let rel_s = (start - tail_off) as usize;
                        let rel_e = (req_end - tail_off) as usize;
                        let slice = &cached.tail_bytes[rel_s..=rel_e];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {effective_ct}\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{req_end}/{total}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
                            slice.len()
                        );
                        stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
                        stream.write_all(slice).await.map_err(|_| ())?;
                        let _ = stream.shutdown().await;
                        return Ok(HeadServeOutcome::Served);
                    }
                }
            }

            // 1. 子区间完全落在内存首段缓存中（最常见的 bytes=0-1 / bytes=0-65535 / bytes=0-262143 探测）
            if let Some(end) = end_opt {
                if end < cached_len {
                    let Some(total) = cached.total_size else {
                        return Ok(HeadServeOutcome::Miss);
                    };
                    if total == 0 || start >= total {
                        return Ok(HeadServeOutcome::Miss);
                    }
                    let actual_end = end.min(total - 1).min(cached_len - 1);
                    let slice = &cached.bytes[start as usize..=actual_end as usize];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: {effective_ct}\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{actual_end}/{total}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
                    stream.write_all(slice).await.map_err(|_| ())?;
                    let _ = stream.shutdown().await;
                    return Ok(HeadServeOutcome::Served);
                }
                return Ok(HeadServeOutcome::Miss);
            }

            // 2. 开放式起点 Range: bytes=0-（播放器正式起播流！）
            // 仅当缓存极新鲜且总大小已知时，0ms 先灌入内存首段让解码器秒出首帧，随后热连接池无缝续吐剩余字节
            if start < cached_len && allow_seamless_prefix {
                let Some(total) = cached.total_size else {
                    return Ok(HeadServeOutcome::Miss);
                };
                if total == 0
                    || start >= total
                    || cached.cached_at.elapsed()
                        >= Duration::from_secs(HEAD_CACHE_PREFIX_SEAMLESS_TTL_SECS)
                {
                    return Ok(HeadServeOutcome::Miss);
                }
                let avail_end = cached_len.min(total);
                let slice = &cached.bytes[start as usize..avail_end as usize];
                if slice.len() < 16 * 1024 && avail_end < total {
                    return Ok(HeadServeOutcome::Miss);
                }
                let total_remaining = total - start;
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {effective_ct}\r\nContent-Length: {total_remaining}\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
                    total - 1
                );
                stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
                stream.write_all(slice).await.map_err(|_| ())?;
                if avail_end >= total {
                    let _ = stream.shutdown().await;
                    return Ok(HeadServeOutcome::Served);
                }
                return Ok(HeadServeOutcome::StreamedPrefix);
            }
            Ok(HeadServeOutcome::Miss)
        }
        None => {
            if !allow_seamless_prefix {
                return Ok(HeadServeOutcome::Miss);
            }
            let Some(total) = cached.total_size else {
                return Ok(HeadServeOutcome::Miss);
            };
            if total == 0
                || cached.cached_at.elapsed()
                    >= Duration::from_secs(HEAD_CACHE_PREFIX_SEAMLESS_TTL_SECS)
            {
                return Ok(HeadServeOutcome::Miss);
            }
            let avail_end = cached_len.min(total);
            if avail_end < 16 * 1024 && avail_end < total {
                return Ok(HeadServeOutcome::Miss);
            }
            let slice = &cached.bytes[..avail_end as usize];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {effective_ct}\r\nContent-Length: {total}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n",
            );
            stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
            stream.write_all(slice).await.map_err(|_| ())?;
            if avail_end >= total {
                let _ = stream.shutdown().await;
                return Ok(HeadServeOutcome::Served);
            }
            Ok(HeadServeOutcome::StreamedPrefix)
        }
    }
}

#[derive(Clone)]
struct UpstreamRangeTarget {
    client: reqwest::Client,
    url: String,
    extra_headers: HeaderMap,
    bearer_token: Option<String>,
}

async fn fetch_exact_upstream_range(
    target: &UpstreamRangeTarget,
    start: u64,
    end: u64,
) -> Result<Bytes, u16> {
    let range_str = format!("bytes={start}-{end}");
    let req_fut = async {
        let resp = if let Some(ref bearer) = target.bearer_token {
            target
                .client
                .get(&target.url)
                .bearer_auth(bearer)
                .header("Range", &range_str)
                .send()
                .await
                .map_err(|_| 502u16)?
        } else {
            send_cdn_stream_request(
                &target.client,
                &target.url,
                false,
                &target.extra_headers,
                Some(&range_str),
            )
            .await
            .map_err(|_| 502u16)?
        };
        let sc = resp.status().as_u16();
        if sc != 206 && sc != 200 {
            return Err(sc);
        }
        let data = resp.bytes().await.map_err(|_| 502u16)?;
        let expected = (end - start + 1) as usize;
        if sc == 200 && data.len() > expected && (start as usize) < data.len() {
            let s = start as usize;
            let e = (s + expected).min(data.len());
            return Ok(data.slice(s..e));
        }
        if data.len() < expected {
            return Err(502u16);
        }
        Ok(data)
    };
    tokio::time::timeout(Duration::from_secs(15), req_fut)
        .await
        .map_err(|_| 504u16)?
}

/// 零阻塞后台预热视频最后 256KB（MKV Cues / MP4 尾部 moov），让播放器跳文件尾探测直接 0ms 内存命中
fn spawn_background_tail_prefetch(
    gw: &Arc<MediaGateway>,
    cache_keys: Vec<String>,
    target: UpstreamRangeTarget,
    total_size: u64,
    content_type: String,
) {
    if total_size <= (TAIL_CACHE_BYTES as u64 + PREFETCH_HEAD_BYTES as u64) || cache_keys.is_empty()
    {
        return;
    }
    let primary_key = cache_keys[0].clone();
    let gw_bg = gw.clone();
    tokio::spawn(async move {
        if let Some(existing) = gw_bg.get_fresh_head_cache(&primary_key).await {
            if !existing.tail_bytes.is_empty() {
                return;
            }
        }
        {
            let mut inflight = gw_bg.tail_prefetch_inflight.write().await;
            if let Some(ts) = inflight.get(&primary_key) {
                if ts.elapsed() < Duration::from_secs(20) {
                    return;
                }
            }
            if inflight.len() > 64 {
                inflight.retain(|_, ts| ts.elapsed() < Duration::from_secs(20));
            }
            inflight.insert(primary_key.clone(), Instant::now());
        }
        let tail_start = total_size - TAIL_CACHE_BYTES as u64;
        if let Ok(bytes) = tokio::time::timeout(
            Duration::from_secs(6),
            fetch_exact_upstream_range(&target, tail_start, total_size - 1),
        )
        .await
        .unwrap_or(Err(504))
        {
            if !bytes.is_empty() {
                for k in cache_keys {
                    gw_bg
                        .put_tail_cache(&k, tail_start, bytes.to_vec(), total_size, content_type.clone())
                        .await;
                }
            }
        }
    });
}

/// 多路并发滑动窗口分块流化器（核心秒开 + Seek 加速器）：
/// - 首块仅拉 256KB（最低 TTFB 立刻吐出首帧，若命中首/尾/分块缓存则 0ms 直接吐出）；
/// - 后续自动保持 3~4 路并发 1MB 闭合分块滑窗预读，将单连接 2 MB/s 提升至 4.7~5.7 MB/s；
/// - 每个上游请求都是完整闭合区间，100% 完整归还 Keep-Alive 连接池，彻底消除掐断 2GB 开放流导致重复 TLS 握手；
/// - 播放器断连/快进瞬间立即 abort 在途预读任务，已完成分块留在 16MB 热点 LRU 缓存中支持 0ms 回拖！
#[allow(clippy::too_many_arguments)]
async fn stream_parallel_windowed(
    gw: &Arc<MediaGateway>,
    cache_keys: &[String],
    target: UpstreamRangeTarget,
    stream: &mut TcpStream,
    total_size: u64,
    range_header: Option<&String>,
    content_type: &str,
    concurrency: usize,
) -> Result<bool, ()> {
    if total_size < STREAM_PARALLEL_MIN_FILE_BYTES {
        return Ok(false);
    }

    let (req_start, req_end, is_partial) = match range_header {
        Some(rh) => {
            let Some((s, e_opt)) = parse_single_byte_range(Some(rh.as_str())) else {
                return Ok(false);
            };
            if s >= total_size {
                return Ok(false);
            }
            let e = e_opt.unwrap_or(total_size - 1).min(total_size - 1);
            if e < s {
                return Ok(false);
            }
            (s, e, true)
        }
        None => (0, total_size - 1, false),
    };

    let primary_key = cache_keys.first().map(|s| s.as_str()).unwrap_or("");
    let total_to_send = req_end - req_start + 1;
    let conc = concurrency.clamp(2, 4);

    // 顺手后台异步预热最后 256KB（MKV Cues / MP4 moov 索引），零阻塞
    if req_start == 0 {
        spawn_background_tail_prefetch(
            gw,
            cache_keys.to_vec(),
            target.clone(),
            total_size,
            content_type.to_string(),
        );
    }

    // Step 1: 尝试先拿到首批数据或缓存，避免直链已过期(401/403)时错发 206 响应头！
    let cached_head_opt = gw.get_fresh_head_cache(primary_key).await;
    let mut preloaded_first: Option<(u64, u64, Bytes)> = None;

    // 检查起点是否命中首段缓存 / 尾段缓存 / 16MB 热点分块缓存
    if let Some(ref ch) = cached_head_opt {
        if req_start < ch.bytes.len() as u64 {
            let avail_end = ((ch.bytes.len() as u64) - 1).min(req_end);
            let slice = Bytes::copy_from_slice(&ch.bytes[req_start as usize..=avail_end as usize]);
            preloaded_first = Some((req_start, avail_end, slice));
        } else if let Some(t_off) = ch.tail_offset {
            let t_end_excl = t_off.saturating_add(ch.tail_bytes.len() as u64);
            if !ch.tail_bytes.is_empty() && req_start >= t_off && req_start < t_end_excl {
                let avail_end = (t_end_excl - 1).min(req_end);
                let rel_s = (req_start - t_off) as usize;
                let rel_e = (avail_end - t_off) as usize;
                let slice = Bytes::copy_from_slice(&ch.tail_bytes[rel_s..=rel_e]);
                preloaded_first = Some((req_start, avail_end, slice));
            }
        }
    }

    if preloaded_first.is_none() {
        let blk_idx = req_start / STREAM_WINDOW_BLOCK_BYTES;
        if let Some(blk) = gw.get_cached_block(primary_key, blk_idx).await {
            let blk_start = blk_idx * STREAM_WINDOW_BLOCK_BYTES;
            let off_in_blk = (req_start - blk_start) as usize;
            if off_in_blk < blk.len() {
                let max_end_in_blk = blk_start + (blk.len() as u64) - 1;
                let avail_end = max_end_in_blk.min(req_end);
                let end_in_blk = (avail_end - blk_start) as usize;
                preloaded_first = Some((req_start, avail_end, blk.slice(off_in_blk..=end_in_blk)));
            }
        }
    }

    // 起点未命中缓存：先发一个极速 256KB 首块校验直链有效性并以最低 TTFB 拿到首帧！
    // 同时立刻并发启动第 2 块，做到首字节零空窗！
    let mut queued_tasks: VecDeque<(
        u64,
        u64,
        Option<u64>,
        tokio::task::JoinHandle<Result<Bytes, u16>>,
    )> = VecDeque::new();

    let mut next_plan_offset;
    let first_bytes_ready: Bytes;
    let first_end_inclusive: u64;

    if let Some((_fs, fe, fbytes)) = preloaded_first {
        first_bytes_ready = fbytes;
        first_end_inclusive = fe;
        next_plan_offset = fe + 1;
    } else {
        let burst_end = (req_start + STREAM_FIRST_BURST_BYTES - 1).min(req_end);
        // 与首块同步发射后续第 1 个滑窗块（仅当总范围 > 512KB 时）
        let mut early_next_offset = burst_end + 1;
        if total_to_send > STREAM_FIRST_BURST_BYTES * 2 && early_next_offset <= req_end {
            let next_blk_boundary =
                ((early_next_offset / STREAM_WINDOW_BLOCK_BYTES) + 1) * STREAM_WINDOW_BLOCK_BYTES
                    - 1;
            let e1 = next_blk_boundary.min(req_end);
            let aligned_idx = if early_next_offset % STREAM_WINDOW_BLOCK_BYTES == 0
                && (e1 - early_next_offset + 1 == STREAM_WINDOW_BLOCK_BYTES || e1 == total_size - 1)
            {
                Some(early_next_offset / STREAM_WINDOW_BLOCK_BYTES)
            } else {
                None
            };
            let t_clone = target.clone();
            let s1 = early_next_offset;
            let h1 = tokio::spawn(async move { fetch_exact_upstream_range(&t_clone, s1, e1).await });
            queued_tasks.push_back((s1, e1, aligned_idx, h1));
            early_next_offset = e1 + 1;
        }

        match fetch_exact_upstream_range(&target, req_start, burst_end).await {
            Ok(b) if !b.is_empty() => {
                first_end_inclusive = req_start + (b.len() as u64) - 1;
                first_bytes_ready = b;
                next_plan_offset = early_next_offset;
            }
            Err(_) | Ok(_) => {
                for (_, _, _, h) in queued_tasks {
                    h.abort();
                }
                return Ok(false);
            }
        }
    }

    // Step 2: 直链已确认 206 可用 -> 立即写入 HTTP 响应头 + 首块数据让解码器瞬间出画！
    let head = if is_partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nContent-Length: {total_to_send}\r\nContent-Range: bytes {req_start}-{req_end}/{total_size}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {total_to_send}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n\r\n"
        )
    };

    if stream.write_all(head.as_bytes()).await.is_err()
        || stream.write_all(&first_bytes_ready).await.is_err()
    {
        for (_, _, _, h) in queued_tasks {
            h.abort();
        }
        return Ok(true);
    }

    // 若从 0 开始播放，顺手把首段录制进 head_cache（最多 1MB）
    let mut head_rec: Option<Vec<u8>> = if req_start == 0
        && cached_head_opt
            .as_ref()
            .map(|c| c.bytes.len() < HEAD_CACHE_MAX_BYTES_PER_VIDEO)
            .unwrap_or(true)
    {
        let mut v = Vec::with_capacity(HEAD_CACHE_MAX_BYTES_PER_VIDEO.min(512 * 1024));
        let take = first_bytes_ready.len().min(HEAD_CACHE_MAX_BYTES_PER_VIDEO);
        v.extend_from_slice(&first_bytes_ready[..take]);
        Some(v)
    } else {
        None
    };

    let mut written_end = first_end_inclusive;
    let mut client_disconnected = false;

    // Step 3: 3~4 路并发有序滑动窗口主循环
    while written_end < req_end {
        // 补满并发窗口
        while queued_tasks.len() < conc && next_plan_offset <= req_end {
            let blk_idx = next_plan_offset / STREAM_WINDOW_BLOCK_BYTES;
            let blk_end = ((blk_idx + 1) * STREAM_WINDOW_BLOCK_BYTES - 1).min(req_end);
            let s = next_plan_offset;
            let e = blk_end;
            let is_aligned_full = s % STREAM_WINDOW_BLOCK_BYTES == 0
                && (e - s + 1 == STREAM_WINDOW_BLOCK_BYTES || e == total_size - 1);
            let cache_slot = if is_aligned_full { Some(blk_idx) } else { None };
            next_plan_offset = e + 1;

            // 先检查 16MB 热点分块 LRU 缓存，命中直接零网络请求！
            if let Some(cached_blk) = gw.get_cached_block(primary_key, blk_idx).await {
                let blk_base = blk_idx * STREAM_WINDOW_BLOCK_BYTES;
                let rel_s = (s - blk_base) as usize;
                let rel_e = (e - blk_base) as usize;
                if rel_e < cached_blk.len() {
                    let slice = cached_blk.slice(rel_s..=rel_e);
                    let h = tokio::spawn(async move { Ok(slice) });
                    queued_tasks.push_back((s, e, None, h));
                    continue;
                }
            }

            let t_clone = target.clone();
            let h = tokio::spawn(async move { fetch_exact_upstream_range(&t_clone, s, e).await });
            queued_tasks.push_back((s, e, cache_slot, h));
        }

        let Some((s, e, cache_slot, handle)) = queued_tasks.pop_front() else {
            break;
        };

        let chunk_res = match handle.await {
            Ok(Ok(b)) if !b.is_empty() => Ok(b),
            _ => {
                // 单块偶发超时/波动时自动原地重试 1 次
                fetch_exact_upstream_range(&target, s, e).await
            }
        };

        let Ok(chunk) = chunk_res else {
            break;
        };

        // 写入热点分块 LRU 缓存
        if let Some(slot_idx) = cache_slot {
            gw.put_cached_block(primary_key, slot_idx, chunk.clone()).await;
        }
        // 续录首段 1MB 缓存
        if let Some(ref mut rec) = head_rec {
            if rec.len() < HEAD_CACHE_MAX_BYTES_PER_VIDEO {
                let remain = HEAD_CACHE_MAX_BYTES_PER_VIDEO - rec.len();
                let take = chunk.len().min(remain);
                rec.extend_from_slice(&chunk[..take]);
                if rec.len() >= HEAD_CACHE_MAX_BYTES_PER_VIDEO {
                    let captured = std::mem::take(rec);
                    for k in cache_keys {
                        gw.put_head_cache(k, captured.clone(), Some(total_size), content_type.to_string())
                            .await;
                    }
                    head_rec = None;
                }
            }
        }

        if stream.write_all(&chunk).await.is_err() {
            client_disconnected = true;
            break;
        }
        written_end = s + (chunk.len() as u64) - 1;
    }

    // 播放器断连（Seek / 关闭）：立刻中止未完成的滑窗任务，零带宽浪费！
    for (_, _, _, h) in queued_tasks {
        h.abort();
    }

    if let Some(rec) = head_rec {
        if !rec.is_empty() {
            for k in cache_keys {
                gw.put_head_cache(k, rec.clone(), Some(total_size), content_type.to_string())
                    .await;
            }
        }
    }

    if !client_disconnected {
        let _ = stream.shutdown().await;
    }
    Ok(true)
}

async fn resolve_or_fetch_gdrive_file_id(
    gw: &Arc<MediaGateway>,
    clean_path: &str,
    creds: &GoogleDriveMountCreds,
    g_client: &reqwest::Client,
    access_token: &str,
) -> Option<String> {
    let cached = gw
        .gdrive_file_id_cache
        .read()
        .await
        .get(clean_path)
        .and_then(|(id, ts)| {
            if ts.elapsed() < Duration::from_secs(GDRIVE_FILE_ID_CACHE_TTL_SECS) {
                Some(id.clone())
            } else {
                None
            }
        });
    if let Some(id) = cached {
        return Some(id);
    }

    let rel = clean_path
        .strip_prefix(&creds.mount_path)
        .unwrap_or("")
        .trim_matches('/');
    if rel.is_empty() {
        return None;
    }
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let mut cur_id = creds.root_folder_id.clone();
    let mut cur_prefix = creds.mount_path.clone();
    for (idx, seg) in segs.iter().enumerate() {
        cur_prefix = format!("{cur_prefix}/{seg}");
        if let Some((cid, ts)) = gw.gdrive_file_id_cache.read().await.get(&cur_prefix).cloned() {
            if ts.elapsed() < Duration::from_secs(GDRIVE_FILE_ID_CACHE_TTL_SECS) {
                cur_id = cid;
                continue;
            }
        }
        let is_last = idx + 1 == segs.len();
        let mime_clause = if is_last {
            "and mimeType != 'application/vnd.google-apps.folder'"
        } else {
            "and mimeType = 'application/vnd.google-apps.folder'"
        };
        let q = format!(
            "'{}' in parents and name = '{}' {} and trashed = false",
            escape_gdrive_query_literal(&cur_id),
            escape_gdrive_query_literal(seg),
            mime_clause
        );
        let mut url = Url::parse("https://www.googleapis.com/drive/v3/files").ok()?;
        url.query_pairs_mut()
            .append_pair("q", &q)
            .append_pair("fields", "files(id,name)")
            .append_pair("pageSize", "3")
            .append_pair("includeItemsFromAllDrives", "true")
            .append_pair("supportsAllDrives", "true");
        let resp = g_client
            .get(url)
            .bearer_auth(access_token)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = resp.json().await.ok()?;
        let next_id = body
            .pointer("/files/0/id")
            .and_then(|v| v.as_str())?
            .to_string();
        gw.gdrive_file_id_cache
            .write()
            .await
            .insert(cur_prefix.clone(), (next_id.clone(), Instant::now()));
        gw.schedule_persist_fid_cache();
        cur_id = next_id;
    }
    Some(cur_id)
}

/// 尝试通过 Google Drive API v3 (`alt=media&acknowledgeAbuse=true`) 直接执行高速 HTTP/1.1 Range 流媒体拉取，
/// 复用常驻 Keep-Alive 连接池 + 凭证/fileId/首尾内存缓存 + 3路并发滑窗，让 Google Drive 视频起播与 Seek 拖动如本地般迅捷。
#[allow(clippy::too_many_arguments)]
async fn try_proxy_gdrive_direct_range(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    is_head: bool,
    clean_path: &str,
    range_header: Option<&String>,
    api_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    resolved_proxy: &ResolvedProxy,
    prefer_webm_for_mkv: bool,
) -> Option<Result<(), ()>> {
    let creds = gw
        .get_cached_gdrive_creds(clean_path, api_client, base_url, admin_token)
        .await?;
    let g_client = gw.get_pooled_gdrive_client(resolved_proxy).await.ok()?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await.ok()?;
    let file_id =
        resolve_or_fetch_gdrive_file_id(gw, clean_path, &creds, &g_client, &access_token).await?;

    let media_url = format!(
        "https://www.googleapis.com/drive/v3/files/{file_id}?alt=media&acknowledgeAbuse=true&supportsAllDrives=true"
    );
    let fallback_ct = guess_effective_playback_ct(clean_path, prefer_webm_for_mkv);

    // 1. 优先命中首/尾段内存缓存（HEAD / 子区间 / MKV 尾段 Cues 0ms 瞬回）
    match try_serve_from_head_cache(
        gw,
        clean_path,
        stream,
        is_head,
        range_header,
        false,
        Some(fallback_ct),
    )
    .await
    {
        Ok(HeadServeOutcome::Served) => return Some(Ok(())),
        Ok(HeadServeOutcome::StreamedPrefix) | Ok(HeadServeOutcome::Miss) => {}
        Err(()) => return Some(Err(())),
    }

    // 2. 已知文件总大小 >= 2MB 时，直接启用 3 路并发滑窗分块加速器！
    if !is_head {
        if let Some(known_total) = gw
            .get_fresh_head_cache(clean_path)
            .await
            .and_then(|c| c.total_size)
            .filter(|s| *s >= STREAM_PARALLEL_MIN_FILE_BYTES)
        {
            let target = UpstreamRangeTarget {
                client: g_client.clone(),
                url: media_url.clone(),
                extra_headers: HeaderMap::new(),
                bearer_token: Some(access_token.clone()),
            };
            if let Ok(true) = stream_parallel_windowed(
                gw,
                &[clean_path.to_string()],
                target,
                stream,
                known_total,
                range_header,
                fallback_ct,
                3,
            )
            .await
            {
                return Some(Ok(()));
            }
        }
    }

    if is_head {
        let probe_resp = g_client
            .get(&media_url)
            .bearer_auth(&access_token)
            .header("Range", "bytes=0-0")
            .send()
            .await
            .ok()?;
        if !probe_resp.status().is_success() && probe_resp.status().as_u16() != 206 {
            return None;
        }
        return Some(pipe_head_from_range_probe(probe_resp, stream, fallback_ct).await);
    }

    let mut req = g_client.get(&media_url).bearer_auth(&access_token);
    if let Some(r) = range_header {
        req = req.header("Range", r);
    }
    let upstream = req.send().await.ok()?;
    if upstream.status().as_u16() == 404 {
        gw.gdrive_file_id_cache.write().await.remove(clean_path);
        return None;
    }
    if !upstream.status().is_success() && upstream.status().as_u16() != 206 {
        return None;
    }
    let should_record_head = range_header
        .map(|r| parse_single_byte_range(Some(r.as_str())).map(|(s, _)| s == 0).unwrap_or(false))
        .unwrap_or(true);
    let cache_key = if should_record_head {
        Some(clean_path)
    } else {
        None
    };
    Some(pipe_upstream_to_socket_cached(gw, cache_key, upstream, stream, false, fallback_ct).await)
}

async fn send_cdn_stream_request(
    cdn_client: &reqwest::Client,
    url: &str,
    is_head: bool,
    extra_headers: &HeaderMap,
    range_header: Option<&String>,
) -> Result<reqwest::Response, reqwest::Error> {
    let build_req = |ref_override: Option<&str>, skip_default_ref: bool| {
        let mut req = if is_head {
            cdn_client.head(url)
        } else {
            cdn_client.get(url)
        };
        for (hk, hv) in extra_headers {
            if skip_default_ref && hk == REFERER {
                continue;
            }
            req = req.header(hk, hv);
        }
        if let Some(rval) = ref_override {
            req = req.header(REFERER, rval);
        } else if !skip_default_ref && !extra_headers.contains_key(REFERER) && is_aliyun_cdn_url(url)
        {
            req = req.header(REFERER, "https://www.aliyundrive.com/");
        }
        if let Some(r) = range_header {
            req = req.header("Range", r);
        }
        req
    };

    let first = build_req(None, false).send().await?;
    if first.status().as_u16() == 403 && is_aliyun_cdn_url(url) {
        // 阿里云盘新旧域名 CDN 防盗链策略不一：403 时自动重试 alipan.com 与无 Referer
        if let Ok(second) = build_req(Some("https://www.alipan.com/"), true).send().await {
            if second.status().is_success() || second.status().as_u16() == 206 {
                return Ok(second);
            }
        }
        if let Ok(third) = build_req(None, true).send().await {
            return Ok(third);
        }
    }
    Ok(first)
}

async fn proxy_openlist_file(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    cloud_path: &str,
    range_header: Option<String>,
    prefer_webm_for_mkv: bool,
) -> Result<(), ()> {
    let clean = normalize_cloud_path(cloud_path);
    let drive_kind = CloudDriveKind::from_driver_or_path("", &clean);
    let is_head = method == "HEAD";
    let fallback_ct = guess_effective_playback_ct(&clean, prefer_webm_for_mkv);
    if clean.starts_with(crate::library_cache::PREFIX) {
        return crate::library_cache::serve(&gw.data_dir, &clean, stream, is_head,
            range_header.as_deref(), fallback_ct).await;
    }
    let should_record_head = !is_head
        && range_header
            .as_deref()
            .map(|r| parse_single_byte_range(Some(r)).map(|(s, _)| s == 0).unwrap_or(false))
            .unwrap_or(true);
    let record_key = if should_record_head {
        Some(clean.as_str())
    } else {
        None
    };

    // 0. 夸克网盘 100% 强制绕过 OpenList 慢速代理（web_proxy=True 仅 0.48 MB/s），直接走 4 并发滑窗原画直链（5.67 MB/s）！
    if drive_kind == CloudDriveKind::Quark {
        let mount_path = clean
            .split('/')
            .filter(|s| !s.is_empty())
            .next()
            .map(|seg| format!("/{seg}"))
            .unwrap_or_else(|| "/quark".to_string());
        let ext_hint = clean
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_else(|| "mp4".to_string());

        // 0a. 优先命中内存/持久化 fid 缓存（0ms）
        let cached_fid = gw
            .quark_fid_cache
            .read()
            .await
            .get(&clean)
            .and_then(|s| s.split_once('|').map(|(f, _)| f.to_string()));
        if let Some(fid) = cached_fid {
            return Box::pin(proxy_quark_raw_stream(
                gw,
                stream,
                method,
                &fid,
                &mount_path,
                &ext_hint,
                "",
                range_header,
                prefer_webm_for_mkv,
            ))
            .await;
        }

        // 0b. 即使冷启动未命中，也立即单飞解析 fid 并直转 4 并发夸克直链，绝不掉进 481KB/s OpenList 慢代理！
        if let Ok((mp, rfid, ck)) = gw.find_quark_mount_for_path(&clean).await {
            if let Ok((fid, _)) = gw.resolve_quark_file_fid(&mp, &rfid, &ck, &clean).await {
                return Box::pin(proxy_quark_raw_stream(
                    gw,
                    stream,
                    method,
                    &fid,
                    &mp,
                    &ext_hint,
                    "",
                    range_header,
                    prefer_webm_for_mkv,
                ))
                .await;
            }
        }
    }

    let (api_client, base_url, admin_token) = gw.get_cached_api_ctx().await.map_err(|_| ())?;
    let resolved_proxy = gw.get_cached_proxy_snapshot().await;

    // 1. Google Drive 优先走高速直连 HTTP/1.1 Range 通道（缓存凭证 + fileId + 45min AccessToken + 3路并发滑窗）
    if drive_kind == CloudDriveKind::Gdrive {
        if let Some(res) = try_proxy_gdrive_direct_range(
            gw,
            stream,
            is_head,
            &clean,
            range_header.as_ref(),
            &api_client,
            &base_url,
            &admin_token,
            &resolved_proxy,
            prefer_webm_for_mkv,
        )
        .await
        {
            return res;
        }
    }

    // 2. 优先命中短时直链缓存（180s）+ 首/尾双缓存 + 3路并发滑窗流化器（阿里云盘实测 4.72 MB/s！）
    if let Some((cached_url, cached_hdrs, cached_total_opt, ts)) =
        gw.direct_url_cache.read().await.get(&clean).cloned()
    {
        if ts.elapsed() < Duration::from_secs(DIRECT_URL_CACHE_TTL_SECS) {
            if let Ok(cdn_client) = gw.get_pooled_routed_client(&cached_url, &resolved_proxy).await {
                match try_serve_from_head_cache(
                    gw,
                    &clean,
                    stream,
                    is_head,
                    range_header.as_ref(),
                    false,
                    Some(fallback_ct),
                )
                .await
                {
                    Ok(HeadServeOutcome::Served) => return Ok(()),
                    Ok(HeadServeOutcome::StreamedPrefix) | Ok(HeadServeOutcome::Miss) => {}
                    Err(()) => return Err(()),
                }

                // 已知文件大小 >= 2MB 时启用 3 并发滑窗流化器（首块 256KB 最低 TTFB + 后台预热尾索引 + 3 并发 1MB 块）
                let known_total = cached_total_opt.or_else(|| None);
                let resolved_total = match known_total {
                    Some(s) => Some(s),
                    None => gw.get_fresh_head_cache(&clean).await.and_then(|c| c.total_size),
                };
                if !is_head {
                    if let Some(tot) = resolved_total.filter(|s| *s >= STREAM_PARALLEL_MIN_FILE_BYTES)
                    {
                        let target = UpstreamRangeTarget {
                            client: cdn_client.clone(),
                            url: cached_url.clone(),
                            extra_headers: cached_hdrs.clone(),
                            bearer_token: None,
                        };
                        if let Ok(true) = stream_parallel_windowed(
                            gw,
                            &[clean.clone()],
                            target,
                            stream,
                            tot,
                            range_header.as_ref(),
                            fallback_ct,
                            3,
                        )
                        .await
                        {
                            return Ok(());
                        }
                    }
                }

                if let Ok(upstream) = send_cdn_stream_request(
                    &cdn_client,
                    &cached_url,
                    is_head,
                    &cached_hdrs,
                    range_header.as_ref(),
                )
                .await
                {
                    let sc = upstream.status().as_u16();
                    if is_head && matches!(sc, 403 | 405 | 501) {
                        if let Ok(probe_resp) = send_cdn_stream_request(
                            &cdn_client,
                            &cached_url,
                            false,
                            &cached_hdrs,
                            Some(&"bytes=0-0".to_string()),
                        )
                        .await
                        {
                            if probe_resp.status().is_success() || probe_resp.status().as_u16() == 206
                            {
                                return pipe_head_from_range_probe(probe_resp, stream, fallback_ct)
                                    .await;
                            }
                        }
                    } else if upstream.status().is_success() || sc == 206 {
                        return pipe_upstream_to_socket_cached(
                            gw,
                            record_key,
                            upstream,
                            stream,
                            is_head,
                            fallback_ct,
                        )
                        .await;
                    }
                }
            }
            // 缓存直链失效（401/403/过期），立即清除并走实时刷新
            gw.direct_url_cache.write().await.remove(&clean);
        }
    }

    // 即使直链未缓存，HEAD 或完全落在首/尾内存缓存内的探测请求也能直接 0ms 返回
    if matches!(
        try_serve_from_head_cache(
            gw,
            &clean,
            stream,
            is_head,
            range_header.as_ref(),
            false,
            Some(fallback_ct),
        )
        .await,
        Ok(HeadServeOutcome::Served)
    ) {
        return Ok(());
    }

    // 3. 实时查询最新签名、直链 raw_url、文件总大小与网盘附加 Header（如阿里云盘 / 115 防盗链头）
    let mut sign = String::new();
    let mut raw_url_direct = String::new();
    let mut known_size: Option<u64> = None;
    let mut extra_headers = HeaderMap::new();
    if let Ok(get_resp) = api_client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", &admin_token)
        .json(&json!({ "path": clean, "password": "" }))
        .send()
        .await
    {
        if let Ok(body) = get_resp.json::<Value>().await {
            if let Some(s) = body.pointer("/data/sign").and_then(|v| v.as_str()) {
                sign = s.to_string();
            }
            if let Some(sz) = body.pointer("/data/size").and_then(|v| v.as_u64()).filter(|v| *v > 0)
            {
                known_size = Some(sz);
            }
            if let Some(ru) = body.pointer("/data/raw_url").and_then(|v| v.as_str()) {
                let t = ru.trim();
                if t.starts_with("http://") || t.starts_with("https://") {
                    raw_url_direct = t.to_string();
                }
            }
            extra_headers = parse_openlist_extra_headers(&body);
        }
    }

    // 对于阿里云盘等 302 直链网盘，直接使用 /api/fs/get 返回的 raw_url 缓存 180s 并立刻启用 3 并发滑窗加速！
    if !raw_url_direct.is_empty()
        && !raw_url_direct.starts_with(&base_url)
        && drive_kind != CloudDriveKind::Quark
        && drive_kind != CloudDriveKind::Local
        && drive_kind != CloudDriveKind::Computer
    {
        if let Ok(cdn_client) = gw
            .get_pooled_routed_client(&raw_url_direct, &resolved_proxy)
            .await
        {
            if !is_head {
                if let Some(tot) = known_size.filter(|s| *s >= STREAM_PARALLEL_MIN_FILE_BYTES) {
                    let target = UpstreamRangeTarget {
                        client: cdn_client.clone(),
                        url: raw_url_direct.clone(),
                        extra_headers: extra_headers.clone(),
                        bearer_token: None,
                    };
                    if let Ok(true) = stream_parallel_windowed(
                        gw,
                        &[clean.clone()],
                        target,
                        stream,
                        tot,
                        range_header.as_ref(),
                        fallback_ct,
                        3,
                    )
                    .await
                    {
                        gw.direct_url_cache.write().await.insert(
                            clean.clone(),
                            (
                                raw_url_direct.clone(),
                                extra_headers.clone(),
                                known_size,
                                Instant::now(),
                            ),
                        );
                        return Ok(());
                    }
                }
            }

            if let Ok(upstream) = send_cdn_stream_request(
                &cdn_client,
                &raw_url_direct,
                is_head,
                &extra_headers,
                range_header.as_ref(),
            )
            .await
            {
                let sc = upstream.status().as_u16();
                if is_head && matches!(sc, 403 | 405 | 501) {
                    if let Ok(probe_resp) = send_cdn_stream_request(
                        &cdn_client,
                        &raw_url_direct,
                        false,
                        &extra_headers,
                        Some(&"bytes=0-0".to_string()),
                    )
                    .await
                    {
                        if probe_resp.status().is_success() || probe_resp.status().as_u16() == 206 {
                            gw.direct_url_cache.write().await.insert(
                                clean.clone(),
                                (
                                    raw_url_direct.clone(),
                                    extra_headers.clone(),
                                    known_size,
                                    Instant::now(),
                                ),
                            );
                            return pipe_head_from_range_probe(probe_resp, stream, fallback_ct)
                                .await;
                        }
                    }
                } else if upstream.status().is_success() || sc == 206 {
                    gw.direct_url_cache.write().await.insert(
                        clean.clone(),
                        (
                            raw_url_direct.clone(),
                            extra_headers.clone(),
                            known_size,
                            Instant::now(),
                        ),
                    );
                    return pipe_upstream_to_socket_cached(
                        gw,
                        record_key,
                        upstream,
                        stream,
                        is_head,
                        fallback_ct,
                    )
                    .await;
                }
            }
        }
    }

    let encoded = encode_cloud_path_for_url(&clean);
    let local_d_url = if sign.is_empty() {
        format!("{base_url}/d/{encoded}")
    } else {
        format!(
            "{base_url}/d/{encoded}?sign={}",
            percent_encode_component(&sign)
        )
    };

    // 第一跳访问本地 OpenList 127.0.0.1:5244（复用常驻无重定向连接池）
    let local_client = &gw.local_no_redirect_client;

    let mut local_req = if is_head {
        local_client.head(&local_d_url)
    } else {
        local_client.get(&local_d_url)
    };
    local_req = local_req.header("Authorization", &admin_token);
    if let Some(ref r) = range_header {
        local_req = local_req.header("Range", r);
    }

    let first_resp = match local_req.send().await {
        Ok(r) => r,
        Err(_) => {
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 502 Bad Gateway",
                "text/plain",
                b"Local OpenList stream unreachable",
            )
            .await;
            return Ok(());
        }
    };

    if first_resp.status().is_redirection() {
        if let Some(loc_str) = first_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
        {
            let resolved_loc = Url::parse(&local_d_url)
                .ok()
                .and_then(|b| b.join(loc_str).ok())
                .map(|u| u.to_string())
                .unwrap_or_else(|| loc_str.to_string());

            let cdn_client = gw
                .get_pooled_routed_client(&resolved_loc, &resolved_proxy)
                .await
                .map_err(|_| ())?;

            let upstream = match send_cdn_stream_request(
                &cdn_client,
                &resolved_loc,
                is_head,
                &extra_headers,
                range_header.as_ref(),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => {
                    let _ = write_simple_response(
                        stream,
                        "HTTP/1.1 502 Bad Gateway",
                        "text/plain",
                        b"Upstream CDN unreachable",
                    )
                    .await;
                    return Ok(());
                }
            };

            if upstream.status().is_success() || upstream.status().as_u16() == 206 {
                gw.direct_url_cache.write().await.insert(
                    clean.clone(),
                    (
                        resolved_loc.clone(),
                        extra_headers.clone(),
                        known_size,
                        Instant::now(),
                    ),
                );
            }

            // 兼容拒绝 HEAD 方法的对象存储预签名直链
            if is_head && matches!(upstream.status().as_u16(), 403 | 405 | 501) {
                if let Ok(probe_resp) = send_cdn_stream_request(
                    &cdn_client,
                    &resolved_loc,
                    false,
                    &extra_headers,
                    Some(&"bytes=0-0".to_string()),
                )
                .await
                {
                    return pipe_head_from_range_probe(probe_resp, stream, fallback_ct).await;
                }
            }

            return pipe_upstream_to_socket_cached(
                gw,
                record_key,
                upstream,
                stream,
                is_head,
                fallback_ct,
            )
            .await;
        }
    }

    // 若本地 OpenList 在 HEAD 时返回 405，自动用 Range 0-0 探测
    if is_head && matches!(first_resp.status().as_u16(), 403 | 405 | 501) {
        if let Ok(probe_resp) = local_client
            .get(&local_d_url)
            .header("Authorization", &admin_token)
            .header("Range", "bytes=0-0")
            .send()
            .await
        {
            return pipe_head_from_range_probe(probe_resp, stream, fallback_ct).await;
        }
    }

    // 若本地 OpenList 返回 404/500 且目标是夸克文件（例如历史平铺路径或文件移动），
    // 自动通过夸克文件名搜索定位真实 fid 并切换至原画直链吐流，彻底杜绝播放 404/500！
    if drive_kind == CloudDriveKind::Quark
        && !first_resp.status().is_success()
        && first_resp.status().as_u16() != 206
    {
        if let Ok((mp, rfid, ck)) = gw.find_quark_mount_for_path(&clean).await {
            if let Ok((fid, _)) = gw.resolve_quark_file_fid(&mp, &rfid, &ck, &clean).await {
                let ext_hint = clean
                    .rsplit_once('.')
                    .map(|(_, e)| e.to_ascii_lowercase())
                    .unwrap_or_else(|| "mp4".to_string());
                return proxy_quark_raw_stream(
                    gw,
                    stream,
                    method,
                    &fid,
                    &mp,
                    &ext_hint,
                    "",
                    range_header,
                    prefer_webm_for_mkv,
                )
                .await;
            }
        }
    }

    pipe_upstream_to_socket_cached(gw, record_key, first_resp, stream, is_head, fallback_ct).await
}

#[cfg(not(target_os = "android"))]
fn ffmpeg_compat_audio_args(path: &str, can_copy_audio: bool) -> &'static [&'static str] {
    match (can_copy_audio, guess_content_type_by_ext(path)) {
        // Explicitly turn TS AAC/ADTS headers into MP4 AudioSpecificConfig before muxing.
        (true, "video/mp2t") => &["-c:a", "copy", "-bsf:a", "aac_adtstoasc"],
        (true, _) => &["-c:a", "copy"],
        (false, _) => &["-c:a", "aac", "-ac", "2", "-b:a", "192k"],
    }
}

/// 桌面端（Windows）内置 FFmpeg 零残留实时兼容解码/转封装流：
/// - `mode = "auto"`：非 H.265 文件执行 `-c:v copy -c:a aac` 极速无损转封装为 fragmented MP4（几乎 0 CPU）；
/// - `mode = "transcode"` 或文件名含 H265/HEVC：实时 `libx264 veryfast + AAC` 转为浏览器 100% 原生可播 fMP4；
/// - 使用 `kill_on_drop(true)` 绑定当前连接，一旦前端关闭/切集/断开连接立即终结子进程，零残留！
#[cfg(not(target_os = "android"))]
async fn proxy_ffmpeg_compat_stream(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    cloud_path: &str,
    mode: &str,
    start_sec: f64,
) -> Result<(), ()> {
    let ffmpeg_bin = {
        let mgr = gw.ol_manager.lock().await;
        find_portable_ffmpeg_binary(&mgr.paths)
    };
    let Some(ffmpeg_path) = ffmpeg_bin else {
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 503 Service Unavailable",
            "text/plain",
            b"FFmpeg binary not available",
        )
        .await;
        return Ok(());
    };

    if method == "HEAD" {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Disposition: inline\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.shutdown().await;
        return Ok(());
    }

    let clean = normalize_cloud_path(cloud_path);
    let input_url = gw.build_file_stream_url(&clean);

    // 极速探测真实音视频编码与精确总时长（走本地 127.0.0.1 首尾缓存，命中仅 0ms、首次 ~200ms）：
    // - H.264 8-bit 零转码 `-c:v copy`（0% CPU，100% 原画母片）；HEVC / 10-bit H.264 / MPEG-2 等实时转 H.264；
    // - AAC 立体声零转码 `-c:a copy`；AC3 / DTS / EAC3 / FLAC / 多声道实时转 AAC 192k 立体声。
    let force_transcode = mode.eq_ignore_ascii_case("transcode");
    let probe = if force_transcode {
        gw.get_cached_media_probe(&clean).await
    } else {
        gw.probe_local_stream_meta(&clean).await
    };

    let need_video_transcode = if force_transcode || looks_like_hevc_filename(&clean) {
        true
    } else if let Some(ref info) = probe {
        if info.video_codec.is_empty() {
            false
        } else {
            let is_h264 = info.video_codec == "h264";
            let is_8bit = info.video_pix_fmt.is_empty()
                || matches!(
                    info.video_pix_fmt.as_str(),
                    "yuv420p" | "yuvj420p" | "nv12"
                );
            !(is_h264 && is_8bit)
        }
    } else {
        false
    };

    let can_copy_audio = if force_transcode || looks_like_web_incompatible_audio(&clean) {
        false
    } else if let Some(ref info) = probe {
        info.audio_codec == "aac" && (info.audio_channels == 0 || info.audio_channels <= 2)
    } else {
        false
    };

    let mut cmd = tokio::process::Command::new(&ffmpeg_path);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-probesize",
        "524288",
        "-analyzeduration",
        "800000",
        "-fflags",
        "+nobuffer+fastseek",
        "-reconnect",
        "1",
        "-reconnect_delay_max",
        "2",
    ]);
    if start_sec > 0.5 {
        cmd.args(["-ss", &format!("{start_sec:.2}")]);
    }
    cmd.args(["-i", &input_url, "-map", "0:v:0", "-map", "0:a:0?"]);

    if need_video_transcode {
        cmd.args([
            "-c:v", "libx264",
            "-preset", "veryfast",
            "-tune", "zerolatency",
            "-crf", "21",
            "-pix_fmt", "yuv420p",
            "-vf", "scale=min(1920\\,iw):-2",
        ]);
    } else {
        cmd.args(["-c:v", "copy"]);
    }

    cmd.args(ffmpeg_compat_audio_args(&clean, can_copy_audio));

    cmd.args([
        "-avoid_negative_ts",
        "make_zero",
        "-flush_packets",
        "1",
        "-movflags",
        "frag_keyframe+empty_moov+default_base_moof",
        "-f",
        "mp4",
        "pipe:1",
    ]);

    let Ok(mut child) = cmd.spawn() else {
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 500 Internal Server Error",
            "text/plain",
            b"Failed to spawn ffmpeg",
        )
        .await;
        return Ok(());
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return Ok(());
    };

    // 首包降为 8KB 即立刻下发 200 OK，极大压低浏览器首帧等待时间
    let mut first_buf = vec![0u8; 8 * 1024];
    let first_n = match tokio::time::timeout(Duration::from_secs(18), stdout.read(&mut first_buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => {
            let _ = child.kill().await;
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 502 Bad Gateway",
                "text/plain",
                b"FFmpeg compat stream produced no output",
            )
            .await;
            return Ok(());
        }
    };

    let dur_hdr = probe
        .as_ref()
        .filter(|p| p.duration_sec > 0.0)
        .map(|p| format!("X-PureCloud-Duration: {:.3}\r\n", p.duration_sec))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Disposition: inline\r\nCache-Control: no-store\r\n{dur_hdr}Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Expose-Headers: X-PureCloud-Duration\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(head.as_bytes()).await.is_err()
        || stream.write_all(&first_buf[..first_n]).await.is_err()
    {
        let _ = child.kill().await;
        return Ok(());
    }

    let mut chunk_buf = vec![0u8; 64 * 1024];
    loop {
        match stdout.read(&mut chunk_buf).await {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&chunk_buf[..n]).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let _ = child.kill().await;
    let _ = stream.shutdown().await;
    Ok(())
}

#[cfg(target_os = "android")]
async fn proxy_ffmpeg_compat_stream(
    _gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    _method: &str,
    _cloud_path: &str,
    _mode: &str,
    _start_sec: f64,
) -> Result<(), ()> {
    let _ = write_simple_response(
        stream,
        "HTTP/1.1 501 Not Implemented",
        "text/plain",
        b"Android uses native Media3 + FFmpeg decoder",
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn proxy_quark_raw_stream(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    fid: &str,
    mount_path: &str,
    ext_hint: &str,
    fallback_cloud_path: &str,
    range_header: Option<String>,
    prefer_webm_for_mkv: bool,
) -> Result<(), ()> {
    let effective_ct = guess_effective_playback_ct(ext_hint, prefer_webm_for_mkv);
    let head_key = format!("quark:{fid}");
    let is_head = method == "HEAD";

    // 0. 即使还没拿 download_url，HEAD / 首段子区间 / MKV 尾段 Cues 探测先尝试 0ms 内存瞬回！
    if matches!(
        try_serve_from_head_cache(
            gw,
            &head_key,
            stream,
            is_head,
            range_header.as_ref(),
            false,
            Some(effective_ct),
        )
        .await,
        Ok(HeadServeOutcome::Served)
    ) {
        return Ok(());
    }

    let Ok((_mp, _rfid, mut cookie)) = gw.find_quark_mount_for_path(mount_path).await else {
        if !fallback_cloud_path.trim().is_empty() {
            return Box::pin(proxy_openlist_file(
                gw,
                stream,
                method,
                fallback_cloud_path,
                range_header,
                prefer_webm_for_mkv,
            ))
            .await;
        }
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 404 Not Found",
            "text/plain",
            b"Quark mount missing",
        )
        .await;
        return Ok(());
    };
    let dl_res = match gw
        .get_cached_or_fetch_quark_download_url(mount_path, &cookie, fid, false)
        .await
    {
        Ok(pair) => Ok(pair),
        Err(_) => {
            if let Some(fresh) = gw.refresh_quark_cookie_via_openlist(mount_path).await {
                cookie = fresh;
            }
            gw.get_cached_or_fetch_quark_download_url(mount_path, &cookie, fid, true)
                .await
        }
    };
    let Ok((mut dl_url, fresh_ck)) = dl_res else {
        if !fallback_cloud_path.trim().is_empty() {
            return Box::pin(proxy_openlist_file(
                gw,
                stream,
                method,
                fallback_cloud_path,
                range_header,
                prefer_webm_for_mkv,
            ))
            .await;
        }
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 502 Bad Gateway",
            "text/plain",
            b"Quark download url failed",
        )
        .await;
        return Ok(());
    };
    cookie = fresh_ck;

    let mut client = gw.get_pooled_quark_stream_client(&cookie).await.map_err(|_| ())?;
    let should_record_head = !is_head
        && range_header
            .as_deref()
            .map(|r| parse_single_byte_range(Some(r)).map(|(s, _)| s == 0).unwrap_or(false))
            .unwrap_or(true);

    // 从 fid 缓存或首段缓存直接获取精确文件总大小（0ms！零额外探测往返）
    let mut known_total = gw
        .get_fresh_head_cache(&head_key)
        .await
        .and_then(|c| c.total_size);
    if known_total.is_none() {
        let fid_prefix = format!("{fid}|");
        let fguard = gw.quark_fid_cache.read().await;
        known_total = fguard.values().find_map(|v| {
            v.strip_prefix(&fid_prefix)
                .and_then(|sz| sz.parse::<u64>().ok())
                .filter(|s| *s > 0)
        });
    }

    // 针对 >= 2MB 夸克视频：启动 4 路并发滑窗加速器（实测 5.67 MB/s，比 OpenList 代理快 12 倍！）
    if !is_head {
        if let Some(tot) = known_total.filter(|s| *s >= STREAM_PARALLEL_MIN_FILE_BYTES) {
            let mut cache_keys = vec![head_key.clone()];
            if !fallback_cloud_path.trim().is_empty() {
                cache_keys.push(normalize_cloud_path(fallback_cloud_path));
            }
            let target = UpstreamRangeTarget {
                client: client.clone(),
                url: dl_url.clone(),
                extra_headers: HeaderMap::new(),
                bearer_token: None,
            };
            if let Ok(true) = stream_parallel_windowed(
                gw,
                &cache_keys,
                target,
                stream,
                tot,
                range_header.as_ref(),
                effective_ct,
                4,
            )
            .await
            {
                return Ok(());
            }
            // 若直链或 Cookie 恰好过期导致首块失败，刷新一次后再走 4 并发滑窗！
            if let Some(renewed_ck) = gw.refresh_quark_cookie_via_openlist(mount_path).await {
                cookie = renewed_ck;
            }
            if let Ok((fresh_url, updated_ck)) = gw
                .get_cached_or_fetch_quark_download_url(mount_path, &cookie, fid, true)
                .await
            {
                dl_url = fresh_url;
                cookie = updated_ck;
                if let Ok(rebuilt) = gw.get_pooled_quark_stream_client(&cookie).await {
                    client = rebuilt;
                    let retry_target = UpstreamRangeTarget {
                        client: client.clone(),
                        url: dl_url.clone(),
                        extra_headers: HeaderMap::new(),
                        bearer_token: None,
                    };
                    if let Ok(true) = stream_parallel_windowed(
                        gw,
                        &cache_keys,
                        retry_target,
                        stream,
                        tot,
                        range_header.as_ref(),
                        effective_ct,
                        4,
                    )
                    .await
                    {
                        return Ok(());
                    }
                }
            }
        }
    }

    let mut req = if is_head {
        client.head(&dl_url)
    } else {
        client.get(&dl_url)
    };
    if let Some(ref r) = range_header {
        req = req.header("Range", r);
    }

    let mut upstream = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 502 Bad Gateway",
                "text/plain",
                b"Quark CDN error",
            )
            .await;
            return Ok(());
        }
    };

    // 若缓存直链或 Cookie 过期返回 401/403，刷新最新 Cookie 与 download_url 重试一次
    if matches!(upstream.status().as_u16(), 401 | 403) {
        if let Some(renewed_ck) = gw.refresh_quark_cookie_via_openlist(mount_path).await {
            cookie = renewed_ck;
        }
        if let Ok((fresh_url, updated_ck)) = gw
            .get_cached_or_fetch_quark_download_url(mount_path, &cookie, fid, true)
            .await
        {
            dl_url = fresh_url;
            cookie = updated_ck;
            if let Ok(rebuilt) = gw.get_pooled_quark_stream_client(&cookie).await {
                client = rebuilt;
                let mut retry_req = if is_head {
                    client.head(&dl_url)
                } else {
                    client.get(&dl_url)
                };
                if let Some(ref r) = range_header {
                    retry_req = retry_req.header("Range", r);
                }
                if let Ok(retry_resp) = retry_req.send().await {
                    upstream = retry_resp;
                }
            }
        }
    }

    if is_head && matches!(upstream.status().as_u16(), 403 | 405 | 501) {
        if let Ok(probe_resp) = client
            .get(&dl_url)
            .header("Range", "bytes=0-0")
            .send()
            .await
        {
            return pipe_head_from_range_probe(probe_resp, stream, effective_ct).await;
        }
    }

    pipe_upstream_to_socket_cached(
        gw,
        if should_record_head {
            Some(head_key.as_str())
        } else {
            None
        },
        upstream,
        stream,
        is_head,
        effective_ct,
    )
    .await
}

async fn proxy_quark_hls_resource(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    u_b64: &str,
    mount_path: &str,
    range_header: Option<String>,
) -> Result<(), ()> {
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(u_b64.trim())
        .map_err(|_| ())?;
    let target_url = String::from_utf8(decoded).map_err(|_| ())?;
    let base_parsed = Url::parse(&target_url).map_err(|_| ())?;

    let cookie = gw
        .find_quark_mount_for_path(mount_path)
        .await
        .map(|(_, _, c)| c)
        .unwrap_or_default();

    // 复用夸克流连接池，避免 HLS 每个 .ts 分片重新 TCP/TLS 握手！
    let client = gw.get_pooled_quark_stream_client(&cookie).await.map_err(|_| ())?;

    let is_head = method == "HEAD";
    let lower_path = base_parsed.path().to_ascii_lowercase();
    let looks_like_m3u8 = lower_path.ends_with(".m3u8");

    let mut req = if is_head && !looks_like_m3u8 {
        client.head(&target_url)
    } else {
        client.get(&target_url)
    };
    if let Some(ref r) = range_header {
        req = req.header("Range", r);
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 502 Bad Gateway",
                "text/plain",
                b"Quark stream upstream error",
            )
            .await;
            return Ok(());
        }
    };

    if is_head && !looks_like_m3u8 && matches!(upstream.status().as_u16(), 403 | 405 | 501) {
        if let Ok(probe_resp) = client
            .get(&target_url)
            .header("Range", "bytes=0-0")
            .send()
            .await
        {
            let fallback_ct = if lower_path.ends_with(".ts") {
                "video/mp2t"
            } else {
                "video/mp4"
            };
            return pipe_head_from_range_probe(probe_resp, stream, fallback_ct).await;
        }
    }

    let ctype = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_m3u8 = upstream.status().is_success()
        && (looks_like_m3u8 || ctype.contains("mpegurl") || ctype.contains("m3u8"));

    if is_m3u8 {
        let text = upstream.text().await.map_err(|_| ())?;
        if text.trim_start().starts_with("#EXTM3U") {
            let rewritten = rewrite_m3u8_manifest(gw, &base_parsed, mount_path, &text);
            let body_bytes = if is_head { &[][..] } else { rewritten.as_bytes() };
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 200 OK",
                "application/vnd.apple.mpegurl; charset=utf-8",
                body_bytes,
            )
            .await;
            return Ok(());
        }
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 502 Bad Gateway",
            "text/plain",
            b"Invalid HLS manifest payload",
        )
        .await;
        return Ok(());
    }

    let fallback_ct = if lower_path.ends_with(".ts") {
        "video/mp2t"
    } else {
        "video/mp4"
    };
    pipe_upstream_to_socket(upstream, stream, is_head, fallback_ct).await
}

async fn proxy_external_media_resource(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    u_b64: &str,
    r_b64: &str,
    range_header: Option<String>,
) -> Result<(), ()> {
    let target_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(u_b64.trim())
        .map_err(|_| ())?;
    let target_url = String::from_utf8(target_bytes).map_err(|_| ())?;
    let base_parsed = Url::parse(&target_url).map_err(|_| ())?;

    let referer = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(r_b64.trim())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();

    let resolved_proxy = gw.get_cached_proxy_snapshot().await;
    let client = gw
        .get_pooled_routed_client(&target_url, &resolved_proxy)
        .await
        .map_err(|_| ())?;
    let is_head = method == "HEAD";
    let lower_path = base_parsed.path().to_ascii_lowercase();
    let looks_like_m3u8 = lower_path.ends_with(".m3u8");

    let send_with_ref = |ref_opt: Option<&str>| {
        let mut req = if is_head && !looks_like_m3u8 {
            client.head(&target_url)
        } else {
            client.get(&target_url)
        };
        if let Some(r_val) = ref_opt.filter(|s| !s.is_empty()) {
            req = req.header(REFERER, r_val);
        }
        if let Some(ref r) = range_header {
            req = req.header("Range", r);
        }
        req.send()
    };

    let mut upstream = match send_with_ref(if referer.is_empty() { None } else { Some(referer.as_str()) }).await {
        Ok(r) => r,
        Err(_) => {
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 502 Bad Gateway",
                "text/plain",
                b"External media stream error",
            )
            .await;
            return Ok(());
        }
    };

    // 阿里云盘等外链遇 403 时自动重试 alipan.com 与无 Referer
    if upstream.status().as_u16() == 403 && is_aliyun_cdn_url(&target_url) {
        if let Ok(r2) = send_with_ref(Some("https://www.alipan.com/")).await {
            if r2.status().is_success() || r2.status().as_u16() == 206 {
                upstream = r2;
            } else if let Ok(r3) = send_with_ref(None).await {
                upstream = r3;
            }
        }
    }

    let ctype = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_m3u8 = upstream.status().is_success()
        && (looks_like_m3u8 || ctype.contains("mpegurl") || ctype.contains("m3u8"));

    if is_m3u8 {
        let text = upstream.text().await.map_err(|_| ())?;
        if text.trim_start().starts_with("#EXTM3U") {
            let rewritten = rewrite_ext_m3u8_manifest(gw, &base_parsed, &referer, &text);
            let body_bytes = if is_head { &[][..] } else { rewritten.as_bytes() };
            let _ = write_simple_response(
                stream,
                "HTTP/1.1 200 OK",
                "application/vnd.apple.mpegurl; charset=utf-8",
                body_bytes,
            )
            .await;
            return Ok(());
        }
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 502 Bad Gateway",
            "text/plain",
            b"Invalid external HLS manifest",
        )
        .await;
        return Ok(());
    }

    let fallback_ct = if lower_path.ends_with(".ts") {
        "video/mp2t"
    } else {
        "video/mp4"
    };
    pipe_upstream_to_socket(upstream, stream, is_head, fallback_ct).await
}

fn rewrite_m3u8_manifest_with<F>(base_url: &Url, manifest: &str, mut proxy_fn: F) -> String
where
    F: FnMut(&str) -> String,
{
    let mut out = String::with_capacity(manifest.len() + 1024);
    for raw_line in manifest.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some(uri_idx) = trimmed.find("URI=\"") {
                let prefix = &trimmed[..uri_idx + 5];
                let after = &trimmed[uri_idx + 5..];
                if let Some(end_q) = after.find('"') {
                    let inner_uri = &after[..end_q];
                    let suffix = &after[end_q..];
                    if let Ok(resolved) = base_url.join(inner_uri) {
                        let proxied = proxy_fn(resolved.as_str());
                        out.push_str(prefix);
                        out.push_str(&proxied);
                        out.push_str(suffix);
                        out.push('\n');
                        continue;
                    }
                }
            }
            out.push_str(trimmed);
            out.push('\n');
        } else if let Ok(resolved) = base_url.join(trimmed) {
            let proxied = proxy_fn(resolved.as_str());
            out.push_str(&proxied);
            out.push('\n');
        } else {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

fn rewrite_m3u8_manifest(
    gw: &MediaGateway,
    base_url: &Url,
    mount_path: &str,
    manifest: &str,
) -> String {
    rewrite_m3u8_manifest_with(base_url, manifest, |u| {
        gw.build_quark_hls_proxy_url(u, mount_path)
    })
}

fn rewrite_ext_m3u8_manifest(
    gw: &MediaGateway,
    base_url: &Url,
    referer: &str,
    manifest: &str,
) -> String {
    rewrite_m3u8_manifest_with(base_url, manifest, |u| {
        gw.build_ext_media_proxy_url(u, referer)
    })
}

fn parse_total_size_from_content_range(cr: &str) -> Option<u64> {
    let (_, total_part) = cr.rsplit_once('/')?;
    total_part.trim().parse::<u64>().ok()
}

/// 严格规范化响应 Content-Type：
/// 拦截阿里云盘 CDN 返回的拼写错误 `application/oct-stream` 以及通用的 `application/octet-stream` /
/// `binary/octet-stream` / `application/force-download`，确保播放器始终拿到精确的 `video/mp4`、`video/x-matroska` 等标准 MIME。
pub fn select_effective_content_type<'a>(
    upstream_ct: Option<&'a str>,
    fallback_ct: &'a str,
) -> &'a str {
    let Some(raw) = upstream_ct.map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return fallback_ct;
    };
    let lower = raw.to_ascii_lowercase();
    let is_generic_binary = lower.starts_with("application/octet-stream")
        || lower.starts_with("application/oct-stream")
        || lower.starts_with("binary/octet-stream")
        || lower.starts_with("application/force-download")
        || lower.starts_with("application/download")
        || lower.starts_with("application/x-download")
        || lower == "octet-stream";
    if is_generic_binary {
        return fallback_ct;
    }
    // 当目标为音视频流且上游返回 text/plain 或未知 application/*（非 mpegurl）时，强制修正为精确媒体 MIME
    if (fallback_ct.starts_with("video/") || fallback_ct.starts_with("audio/"))
        && !lower.starts_with("video/")
        && !lower.starts_with("audio/")
        && !lower.contains("mpegurl")
        && !lower.contains("m3u8")
    {
        return fallback_ct;
    }
    raw
}

async fn pipe_head_from_range_probe(
    probe_resp: reqwest::Response,
    stream: &mut TcpStream,
    fallback_content_type: &str,
) -> Result<(), ()> {
    let up_headers = probe_resp.headers();
    let upstream_ctype = up_headers.get("content-type").and_then(|v| v.to_str().ok());
    let final_ctype = select_effective_content_type(upstream_ctype, fallback_content_type);

    let total_len = up_headers
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_total_size_from_content_range)
        .or_else(|| {
            up_headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
        });

    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {final_ctype}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n"
    );
    if let Some(len) = total_len {
        head.push_str(&format!("Content-Length: {len}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn pipe_upstream_to_socket(
    upstream: reqwest::Response,
    stream: &mut TcpStream,
    head_only: bool,
    fallback_content_type: &str,
) -> Result<(), ()> {
    let status = upstream.status();
    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("OK");
    let up_headers = upstream.headers();

    let upstream_ctype = up_headers.get("content-type").and_then(|v| v.to_str().ok());
    let final_ctype = if status.is_success() || code == 206 {
        select_effective_content_type(upstream_ctype, fallback_content_type)
    } else {
        upstream_ctype.unwrap_or("text/plain")
    };

    let mut head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {final_ctype}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n"
    );

    if let Some(cl) = up_headers.get("content-length").and_then(|v| v.to_str().ok()) {
        head.push_str(&format!("Content-Length: {cl}\r\n"));
    }
    if let Some(cr) = up_headers.get("content-range").and_then(|v| v.to_str().ok()) {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    head.push_str("\r\n");

    stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
    if head_only {
        let _ = stream.shutdown().await;
        return Ok(());
    }

    let mut body_stream = upstream.bytes_stream();
    while let Some(chunk_res) = body_stream.next().await {
        let chunk = chunk_res.map_err(|_| ())?;
        if stream.write_all(&chunk).await.is_err() {
            break;
        }
    }
    let _ = stream.shutdown().await;
    Ok(())
}

/// 边向播放器流式吐数据边无阻塞旁路录制前 1MB 至首段内存缓存，让 MP4/MKV 紧随其后的探测请求 0ms 内存命中
async fn pipe_upstream_to_socket_cached(
    gw: &Arc<MediaGateway>,
    head_cache_key: Option<&str>,
    upstream: reqwest::Response,
    stream: &mut TcpStream,
    head_only: bool,
    fallback_content_type: &str,
) -> Result<(), ()> {
    let Some(cache_key) = head_cache_key.filter(|_| !head_only) else {
        return pipe_upstream_to_socket(upstream, stream, head_only, fallback_content_type).await;
    };

    let status = upstream.status();
    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("OK");
    let up_headers = upstream.headers();

    let upstream_ctype = up_headers.get("content-type").and_then(|v| v.to_str().ok());
    let final_ctype = if status.is_success() || code == 206 {
        select_effective_content_type(upstream_ctype, fallback_content_type)
    } else {
        upstream_ctype.unwrap_or("text/plain")
    };
    let final_ctype_owned = final_ctype.to_string();

    let cr_opt = up_headers.get("content-range").and_then(|v| v.to_str().ok());
    let cl_opt = up_headers.get("content-length").and_then(|v| v.to_str().ok());

    let starts_at_zero = if code == 200 {
        true
    } else if code == 206 {
        cr_opt.map(|cr| cr.trim().starts_with("bytes 0-")).unwrap_or(false)
    } else {
        false
    };
    let total_size = cr_opt
        .and_then(parse_total_size_from_content_range)
        .or_else(|| {
            if code == 200 {
                cl_opt.and_then(|s| s.parse::<u64>().ok())
            } else {
                None
            }
        });

    let mut head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {final_ctype}\r\nContent-Disposition: inline\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range, If-Range, Authorization, Content-Type, Cache-Control, Pragma\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Encoding, Content-Disposition, ETag\r\nConnection: close\r\n"
    );
    if let Some(cl) = cl_opt {
        head.push_str(&format!("Content-Length: {cl}\r\n"));
    }
    if let Some(cr) = cr_opt {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    head.push_str("\r\n");

    stream.write_all(head.as_bytes()).await.map_err(|_| ())?;

    let mut head_capture = if starts_at_zero && (status.is_success() || code == 206) {
        Some(Vec::<u8>::with_capacity(256 * 1024))
    } else {
        None
    };

    let mut body_stream = upstream.bytes_stream();
    while let Some(chunk_res) = body_stream.next().await {
        let chunk = chunk_res.map_err(|_| ())?;
        if let Some(ref mut cap) = head_capture {
            if cap.len() < HEAD_CACHE_MAX_BYTES_PER_VIDEO {
                let remain = HEAD_CACHE_MAX_BYTES_PER_VIDEO - cap.len();
                let take = chunk.len().min(remain);
                cap.extend_from_slice(&chunk[..take]);
                if cap.len() >= HEAD_CACHE_MAX_BYTES_PER_VIDEO {
                    let captured = std::mem::take(cap);
                    gw.put_head_cache(cache_key, captured, total_size, final_ctype_owned.clone())
                        .await;
                    head_capture = None;
                }
            }
        }
        if stream.write_all(&chunk).await.is_err() {
            break;
        }
    }

    if let Some(cap) = head_capture {
        if !cap.is_empty() {
            gw.put_head_cache(cache_key, cap, total_size, final_ctype_owned)
                .await;
        }
    }

    let _ = stream.shutdown().await;
    Ok(())
}

/// 严格校验图片响应魔数与 Content-Type，杜绝把防盗链 HTML/JSON 错误体当作图片返回导致前端碎图
fn detect_image_mime(bytes: &[u8], content_type_hdr: &str) -> Option<&'static str> {
    if bytes.len() < 12 || bytes.len() > THUMB_MAX_BYTES {
        return None;
    }
    let ct_lower = content_type_hdr.trim().to_ascii_lowercase();
    if ct_lower.contains("text/html")
        || ct_lower.contains("application/json")
        || ct_lower.contains("text/plain")
        || ct_lower.contains("application/xml")
    {
        return None;
    }

    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if ct_lower.starts_with("image/") {
        if &bytes[4..8] == b"ftyp" {
            return Some("image/avif");
        }
        if ct_lower.contains("svg") {
            let trimmed = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
            let lower_head = trimmed.trim_start().to_ascii_lowercase();
            if lower_head.starts_with("<svg") || lower_head.starts_with("<?xml") {
                return Some("image/svg+xml");
            }
        }
    }
    None
}

async fn write_cached_thumb_response(
    stream: &mut TcpStream,
    content_type: &str,
    head_only: bool,
    bytes: &[u8],
) -> Result<(), ()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: public, max-age={THUMB_CACHE_TTL_SECS}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
    if !head_only && !bytes.is_empty() {
        stream.write_all(bytes).await.map_err(|_| ())?;
    }
    let _ = stream.shutdown().await;
    Ok(())
}

async fn fetch_upstream_thumb_bytes(
    gw: &Arc<MediaGateway>,
    target_url: &str,
    kind_lower: &str,
    clean_path: &str,
) -> Option<(Vec<u8>, &'static str)> {
    if !target_url.starts_with("http://") && !target_url.starts_with("https://") {
        return None;
    }

    async fn read_valid_image(resp: reqwest::Response) -> Option<(Vec<u8>, &'static str)> {
        if !resp.status().is_success() {
            return None;
        }
        if let Some(cl) = resp.content_length() {
            if cl as usize > THUMB_MAX_BYTES {
                return None;
            }
        }
        let ctype_hdr = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp.bytes().await.ok()?;
        let valid_mime = detect_image_mime(&bytes, &ctype_hdr)?;
        Some((bytes.to_vec(), valid_mime))
    }

    match kind_lower {
        "aliyun" => {
            let client = reqwest::Client::builder()
                .no_proxy()
                .user_agent(DESKTOP_UA)
                .connect_timeout(Duration::from_secs(7))
                .timeout(Duration::from_secs(11))
                .build()
                .ok()?;
            if let Ok(r) = client
                .get(target_url)
                .header(REFERER, "https://www.aliyundrive.com/")
                .send()
                .await
            {
                if let Some(ok) = read_valid_image(r).await {
                    return Some(ok);
                }
            }
            let r2 = client.get(target_url).send().await.ok()?;
            read_valid_image(r2).await
        }
        "quark" => {
            let cookie = gw
                .find_quark_mount_for_path(clean_path)
                .await
                .map(|(_, _, c)| c)
                .unwrap_or_default();
            let client = reqwest::Client::builder()
                .no_proxy()
                .user_agent(QUARK_CLIENT_UA)
                .connect_timeout(Duration::from_secs(7))
                .timeout(Duration::from_secs(11))
                .build()
                .ok()?;
            // 尝试 1：完整 Referer + Origin + Cookie
            let mut req1 = client
                .get(target_url)
                .header(REFERER, "https://pan.quark.cn/")
                .header(ORIGIN, "https://pan.quark.cn");
            if !cookie.is_empty() {
                if let Ok(ck) = HeaderValue::from_str(cookie.trim()) {
                    req1 = req1.header("Cookie", ck);
                }
            }
            if let Ok(r1) = req1.send().await {
                if let Some(ok) = read_valid_image(r1).await {
                    return Some(ok);
                }
            }
            // 尝试 2：OSS 预签名缩略图有时会因多余 Cookie 返回 403，剥离 Cookie 仅带 Referer 重试
            if let Ok(r2) = client
                .get(target_url)
                .header(REFERER, "https://pan.quark.cn/")
                .send()
                .await
            {
                if let Some(ok) = read_valid_image(r2).await {
                    return Some(ok);
                }
            }
            // 尝试 3：裸请求兜底
            let r3 = client.get(target_url).send().await.ok()?;
            read_valid_image(r3).await
        }
        "baidu" => {
            let client = reqwest::Client::builder()
                .no_proxy()
                .user_agent(DESKTOP_UA)
                .connect_timeout(Duration::from_secs(7))
                .timeout(Duration::from_secs(11))
                .build()
                .ok()?;
            if let Ok(r1) = client
                .get(target_url)
                .header(REFERER, "https://pan.baidu.com/")
                .send()
                .await
            {
                if let Some(ok) = read_valid_image(r1).await {
                    return Some(ok);
                }
            }
            let r2 = client.get(target_url).send().await.ok()?;
            read_valid_image(r2).await
        }
        "gdrive" => {
            let resolved_proxy = gw.get_cached_proxy_snapshot().await;
            let client = gw
                .get_pooled_routed_client(target_url, &resolved_proxy)
                .await
                .ok()?;

            let mut candidate_urls = vec![target_url.to_string()];
            if target_url.contains("=s400") {
                candidate_urls.push(target_url.replace("=s400", "=s220"));
            }

            for cand in &candidate_urls {
                if let Ok(r) = client.get(cand).timeout(Duration::from_secs(11)).send().await {
                    if let Some(ok) = read_valid_image(r).await {
                        return Some(ok);
                    }
                }
            }

            // 失败时按当前云端路径精确匹配对应的 Google Drive 挂载账号令牌（支持多 Google Drive 实例）
            let api_ctx = gw.get_cached_api_ctx().await.ok()?;
            let (local_c, base_u, admin_t) = api_ctx;
            let creds = match find_gdrive_mount_creds(&local_c, &base_u, &admin_t, clean_path).await
            {
                Ok(Some(c)) => Some(c),
                _ => crate::cloud_export::find_any_gdrive_mount_creds(&local_c, &base_u, &admin_t)
                    .await
                    .ok()
                    .flatten(),
            }?;
            let g_client = gw.get_pooled_gdrive_client(&resolved_proxy).await.ok()?;
            let access_token = obtain_gdrive_access_token(&g_client, &creds).await.ok()?;
            for cand in &candidate_urls {
                if let Ok(r) = client
                    .get(cand)
                    .bearer_auth(&access_token)
                    .timeout(Duration::from_secs(11))
                    .send()
                    .await
                {
                    if let Some(ok) = read_valid_image(r).await {
                        return Some(ok);
                    }
                }
            }
            None
        }
        _ => {
            let resolved_proxy = gw.get_cached_proxy_snapshot().await;
            let client = gw
                .get_pooled_routed_client(target_url, &resolved_proxy)
                .await
                .ok()?;
            let r = client
                .get(target_url)
                .timeout(Duration::from_secs(11))
                .send()
                .await
                .ok()?;
            read_valid_image(r).await
        }
    }
}

/// 当上游缩略图 URL 签名过期 (403/404) 或初始为空时，通过 OpenList `/api/fs/get` 刷新最新缩略图地址
async fn refresh_openlist_thumb_url_for_path(
    gw: &Arc<MediaGateway>,
    clean_path: &str,
) -> Option<String> {
    if clean_path == "/" {
        return None;
    }
    let (client, base_url, token) = gw.get_cached_api_ctx().await.ok()?;
    let resp = client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", &token)
        .timeout(Duration::from_secs(6))
        .json(&json!({
            "path": clean_path,
            "password": ""
        }))
        .send()
        .await
        .ok()?;
    let body: Value = resp.json().await.ok()?;
    let thumb = body
        .pointer("/data/thumb")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if thumb.starts_with("http://") || thumb.starts_with("https://") {
        Some(thumb)
    } else {
        None
    }
}

/// 桌面端视频封面兜底抽帧：利用便携/系统 FFmpeg 从本地网关流极速抽取 1 帧 JPEG（受并发信号量与 WinJobObject 保护）
#[cfg(not(target_os = "android"))]
async fn extract_video_frame_via_ffmpeg(
    gw: &Arc<MediaGateway>,
    clean_path: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let ffmpeg_path = {
        let mgr = gw.ol_manager.lock().await;
        find_portable_ffmpeg_binary(&mgr.paths)
    }?;

    let _permit = gw.thumb_extract_sem.acquire().await.ok()?;
    let stream_url = gw.build_file_stream_url(clean_path);

    for seek_pos in ["2", "0"] {
        let mut cmd = tokio::process::Command::new(&ffmpeg_path);
        cmd.kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-probesize",
            "524288",
            "-analyzeduration",
            "800000",
            "-ss",
            seek_pos,
            "-i",
            &stream_url,
            "-frames:v",
            "1",
            "-vf",
            "scale=min(480\\,iw):-2",
            "-q:v",
            "4",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "pipe:1",
        ]);

        let Ok(mut child) = cmd.spawn() else {
            continue;
        };

        #[cfg(windows)]
        let _job_guard = {
            let job = crate::job_object::WinJobObject::new().ok();
            if let (Some(ref j), Some(raw_handle)) = (&job, child.raw_handle()) {
                // SAFETY: `child` is a newly spawned live Windows process handle.
                let _ = unsafe { j.assign_raw_handle(raw_handle as _) };
            }
            job
        };

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            continue;
        };

        let read_fut = async {
            let mut buf = Vec::with_capacity(64 * 1024);
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if buf.len().saturating_add(n) > THUMB_MAX_BYTES {
                            return None;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(_) => return None,
                }
            }
            Some(buf)
        };

        let out_opt = tokio::time::timeout(Duration::from_secs(9), read_fut)
            .await
            .ok()
            .flatten();
        let _ = child.kill().await;
        let _ = child.wait().await;

        if let Some(bytes) = out_opt {
            if let Some(valid_mime) = detect_image_mime(&bytes, "image/jpeg") {
                return Some((bytes, valid_mime));
            }
        }
    }

    None
}

#[cfg(target_os = "android")]
async fn extract_video_frame_via_ffmpeg(
    _gw: &Arc<MediaGateway>,
    _clean_path: &str,
) -> Option<(Vec<u8>, &'static str)> {
    None
}

async fn store_thumb_in_caches(
    gw: &Arc<MediaGateway>,
    clean_path: &str,
    url_cache_key: Option<&str>,
    bytes_vec: Vec<u8>,
    valid_mime: &'static str,
) {
    if clean_path != "/" {
        gw.write_disk_thumb_cache(clean_path, &bytes_vec);
    }
    let mut cache = gw.thumb_cache.write().await;
    if cache.len() >= THUMB_CACHE_MAX_ENTRIES {
        let mut entries: Vec<(String, std::time::Instant)> =
            cache.iter().map(|(k, (_, _, ts))| (k.clone(), *ts)).collect();
        entries.sort_by_key(|(_, ts)| *ts);
        for (old_key, _) in entries.into_iter().take(40) {
            cache.remove(&old_key);
        }
    }
    let now = std::time::Instant::now();
    if clean_path != "/" {
        cache.insert(
            format!("path:{clean_path}"),
            (bytes_vec.clone(), valid_mime.to_string(), now),
        );
    }
    if let Some(uk) = url_cache_key {
        cache.insert(uk.to_string(), (bytes_vec, valid_mime.to_string(), now));
    }
}

async fn proxy_thumbnail_resource(
    gw: &Arc<MediaGateway>,
    stream: &mut TcpStream,
    method: &str,
    u_b64: &str,
    kind: &str,
    cloud_path: &str,
) -> Result<(), ()> {
    let clean_path = normalize_cloud_path(cloud_path);
    let target_url = if u_b64.trim().is_empty() {
        String::new()
    } else {
        match base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(u_b64.trim())
            .ok()
            .and_then(|raw| String::from_utf8(raw).ok())
        {
            Some(s) if s.starts_with("http://") || s.starts_with("https://") => s,
            _ => String::new(),
        }
    };

    if target_url.is_empty() && clean_path == "/" {
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 400 Bad Request",
            "text/plain",
            b"Missing thumb url and path",
        )
        .await;
        return Ok(());
    }

    let is_head = method == "HEAD";
    let kind_lower = kind.trim().to_ascii_lowercase();
    let path_cache_key = format!("path:{clean_path}");
    let url_cache_key = if target_url.is_empty() {
        None
    } else {
        Some(format!("{kind_lower}|{target_url}"))
    };

    // L0-1：优先命中本地网关内存缩略图 LRU 缓存（20 分钟有效）
    {
        let cache = gw.thumb_cache.read().await;
        if clean_path != "/" {
            if let Some((cached_bytes, mime, ts)) = cache.get(&path_cache_key) {
                if ts.elapsed() < Duration::from_secs(THUMB_CACHE_TTL_SECS) {
                    return write_cached_thumb_response(stream, mime, is_head, cached_bytes).await;
                }
            }
        }
        if let Some(ref uk) = url_cache_key {
            if let Some((cached_bytes, mime, ts)) = cache.get(uk) {
                if ts.elapsed() < Duration::from_secs(THUMB_CACHE_TTL_SECS) {
                    return write_cached_thumb_response(stream, mime, is_head, cached_bytes).await;
                }
            }
        }
    }

    // L0-2：命中本地磁盘持久化封面缓存（data/thumb_cache/<sha256>.img，重启后 0ms 秒出，永不过期）
    if clean_path != "/" {
        if let Some((disk_bytes, disk_mime)) = gw.read_disk_thumb_cache(&clean_path) {
            store_thumb_in_caches(
                gw,
                &clean_path,
                url_cache_key.as_deref(),
                disk_bytes.clone(),
                disk_mime,
            )
            .await;
            return write_cached_thumb_response(stream, disk_mime, is_head, &disk_bytes).await;
        }
    }

    // 同一云端路径并发去重，避免同一视频缩略图在瞬间发起多路重复上游请求/FFmpeg 抽帧
    let path_lock = if clean_path != "/" {
        let mut inflight = gw.thumb_inflight.lock().await;
        if inflight.len() > 256 {
            inflight.retain(|_, v| Arc::strong_count(v) > 1);
        }
        Some(
            inflight
                .entry(clean_path.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone(),
        )
    } else {
        None
    };
    let _path_guard = match path_lock {
        Some(ref lock) => Some(lock.lock().await),
        None => None,
    };

    // 获取路径锁后二次检查缓存，等待期间若前序请求已成功写入则直接 0ms 复用
    if clean_path != "/" {
        let cache = gw.thumb_cache.read().await;
        if let Some((cached_bytes, mime, ts)) = cache.get(&path_cache_key) {
            if ts.elapsed() < Duration::from_secs(THUMB_CACHE_TTL_SECS) {
                return write_cached_thumb_response(stream, mime, is_head, cached_bytes).await;
            }
        }
    }

    // L1：尝试拉取传入的上游缩略图 URL（含夸克去 Cookie 回退、多 Google Drive 精准匹配、=s400 回退）
    let mut fetched = if !target_url.is_empty() {
        fetch_upstream_thumb_bytes(gw, &target_url, &kind_lower, &clean_path).await
    } else {
        None
    };

    // L2：上游签名过期或初始 URL 为空时，通过 OpenList /api/fs/get 刷新最新未过期 thumb 重试
    if fetched.is_none() && clean_path != "/" {
        if let Some(fresh_url) = refresh_openlist_thumb_url_for_path(gw, &clean_path).await {
            if fresh_url != target_url {
                fetched = fetch_upstream_thumb_bytes(gw, &fresh_url, &kind_lower, &clean_path).await;
            }
        }
    }

    // L3：视频终极兜底 —— 上游无缩略图或全部失效时，调用便携 FFmpeg 从本地流极速抽首帧 JPEG
    if fetched.is_none()
        && clean_path != "/"
        && classify_file(&clean_path, false) == FileCategory::Video
    {
        fetched = extract_video_frame_via_ffmpeg(gw, &clean_path).await;
    }

    let Some((bytes_vec, valid_mime)) = fetched else {
        let _ = write_simple_response(
            stream,
            "HTTP/1.1 404 Not Found",
            "text/plain",
            b"Thumb unavailable after multi-tier recovery",
        )
        .await;
        return Ok(());
    };

    store_thumb_in_caches(
        gw,
        &clean_path,
        url_cache_key.as_deref(),
        bytes_vec.clone(),
        valid_mime,
    )
    .await;

    write_cached_thumb_response(stream, valid_mime, is_head, &bytes_vec).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "android"))]
    #[test]
    fn test_pc_bug_018_windows_mp4_remux_preserves_aac_from_transport_stream() {
        let adts_copy = ["-c:a", "copy", "-bsf:a", "aac_adtstoasc"];
        assert_eq!(ffmpeg_compat_audio_args("/quark/clip.TS", true), adts_copy);
        assert_eq!(ffmpeg_compat_audio_args("/local/clip.m2ts", true), adts_copy);
        assert_eq!(ffmpeg_compat_audio_args("/quark/clip.mkv", true), ["-c:a", "copy"]);
        assert_eq!(
            ffmpeg_compat_audio_args("/quark/clip.ts", false),
            ["-c:a", "aac", "-ac", "2", "-b:a", "192k"]
        );
    }

    #[tokio::test]
    async fn test_m3u8_manifest_rewrite_preserves_tags_and_proxies_segments() {
        let tmp_dir = std::env::temp_dir().join("cg_media_gw_test");
        let paths = crate::paths::AppPaths {
            release_dir: tmp_dir.clone(),
            bin_dir: tmp_dir.clone(),
            data_dir: tmp_dir.clone(),
            temp_dir: tmp_dir.join("temp"),
            webview_dir: tmp_dir.join("wv"),
            config_file: tmp_dir.join("cfg.json"),
            bridge_config_file: tmp_dir.join("br.json"),
            video_cookies_file: tmp_dir.join("vc.txt"),
        };
        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths, cfg, px)));
        let gw = MediaGateway::start(mgr).await.expect("start gateway");

        let base = Url::parse("https://hls.quark.cn/play/12345/index.m3u8?auth=abc").unwrap();
        let raw_m3u8 =
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:4.0,\nseg_001.ts?sig=xyz\n";
        let out = rewrite_m3u8_manifest(&gw, &base, "/quark", raw_m3u8);
        assert!(out.contains("http://127.0.0.1:"));
        assert!(out.contains("/cg-media/quark-hls?token="));
        assert!(!out.contains("\nseg_001.ts"));
    }

    #[test]
    fn test_quark_resolution_mapping_matches_official_tiers() {
        let (_, lbl_super, sub_super, _, _) = map_quark_resolution_meta("super", 1440, 810, 29.0, false);
        assert_eq!(lbl_super, "超清");
        assert_eq!(sub_super, "1080P");

        let (_, lbl_high, sub_high, _, _) = map_quark_resolution_meta("high", 960, 540, 25.0, false);
        assert_eq!(lbl_high, "高清");
        assert_eq!(sub_high, "720P");

        let (_, lbl_low, sub_low, _, _) = map_quark_resolution_meta("low", 480, 270, 25.0, false);
        assert_eq!(lbl_low, "流畅");
        assert_eq!(sub_low, "360P");

        let (_, lbl_hdr, _, feat, hdr) = map_quark_resolution_meta("hdr", 3840, 2160, 60.0, true);
        assert_eq!(lbl_hdr, "至臻影音");
        assert!(feat && hdr);

        assert_eq!(
            parse_total_size_from_content_range("bytes 0-63/821075801"),
            Some(821_075_801)
        );
    }

    #[tokio::test]
    async fn test_thumb_proxy_url_and_image_magic_validation() {
        let tmp_dir = std::env::temp_dir().join("cg_media_gw_thumb_test");
        let paths = crate::paths::AppPaths {
            release_dir: tmp_dir.clone(),
            bin_dir: tmp_dir.clone(),
            data_dir: tmp_dir.clone(),
            temp_dir: tmp_dir.join("temp"),
            webview_dir: tmp_dir.join("wv"),
            config_file: tmp_dir.join("cfg.json"),
            bridge_config_file: tmp_dir.join("br.json"),
            video_cookies_file: tmp_dir.join("vc.txt"),
        };
        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths, cfg, px)));
        let gw = MediaGateway::start(mgr).await.expect("start gateway");

        let url = gw.build_thumb_proxy_url(
            "https://cn-beijing-data.aliyundrive.net/cover.jpg?x=1",
            &CloudDriveKind::Aliyun,
            "/aliyun/movie/01.mp4",
        );
        assert!(url.contains("/cg-media/thumb?token="));
        assert!(url.contains("kind=aliyun"));

        // 合法 JPEG / PNG / WEBP 魔数应当放行
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01];
        assert_eq!(detect_image_mime(&jpeg, "application/octet-stream"), Some("image/jpeg"));

        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D];
        assert_eq!(detect_image_mime(&png, ""), Some("image/png"));

        let webp = b"RIFF1234WEBPVP8 ";
        assert_eq!(detect_image_mime(webp, "image/webp"), Some("image/webp"));

        // 错误 JSON / HTML 响应即使服务器伪装返回也不应放行
        assert_eq!(detect_image_mime(b"{\"code\":403,\"msg\":\"denied\"}", "application/json"), None);
        assert_eq!(detect_image_mime(b"<html><body>403 Forbidden</body></html>", "text/html"), None);
    }

    #[test]
    fn test_select_effective_content_type_fixes_aliyun_oct_stream() {
        assert_eq!(
            select_effective_content_type(Some("application/oct-stream"), "video/mp4"),
            "video/mp4"
        );
        assert_eq!(
            select_effective_content_type(Some("application/octet-stream"), "video/x-matroska"),
            "video/x-matroska"
        );
        assert_eq!(
            select_effective_content_type(Some("text/plain; charset=utf-8"), "video/mp4"),
            "video/mp4"
        );
        assert_eq!(
            select_effective_content_type(Some("video/mp4"), "video/x-matroska"),
            "video/mp4"
        );
        assert_eq!(
            select_effective_content_type(
                Some("application/vnd.apple.mpegurl"),
                "video/mp4"
            ),
            "application/vnd.apple.mpegurl"
        );
    }

    #[test]
    fn test_parse_single_byte_range() {
        assert_eq!(parse_single_byte_range(Some("bytes=0-0")), Some((0, Some(0))));
        assert_eq!(parse_single_byte_range(Some("bytes=0-65535")), Some((0, Some(65535))));
        assert_eq!(parse_single_byte_range(Some("bytes=0-")), Some((0, None)));
        assert_eq!(parse_single_byte_range(Some("bytes=1024-")), Some((1024, None)));
        assert_eq!(parse_single_byte_range(Some("bytes=-500")), None);
        assert_eq!(parse_single_byte_range(Some("bytes=0-10, 20-30")), None);
        assert_eq!(parse_single_byte_range(Some("bytes=100-50")), None);
        assert_eq!(parse_single_byte_range(None), None);
    }

    #[tokio::test]
    async fn test_fast_start_is_instant_and_head_cache_eviction() {
        let tmp_dir = std::env::temp_dir().join("cg_media_gw_fast_start_test");
        let paths = crate::paths::AppPaths {
            release_dir: tmp_dir.clone(),
            bin_dir: tmp_dir.clone(),
            data_dir: tmp_dir.clone(),
            temp_dir: tmp_dir.join("temp"),
            webview_dir: tmp_dir.join("wv"),
            config_file: tmp_dir.join("cfg.json"),
            bridge_config_file: tmp_dir.join("br.json"),
            video_cookies_file: tmp_dir.join("vc.txt"),
        };
        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths, cfg, px)));
        let gw = MediaGateway::start(mgr).await.expect("start gateway");

        let fast = gw.build_video_fast_start("/aliyun/movies/demo.mp4").await;
        assert!(fast.instant_url.contains("/cg-media/file?token="));
        assert!(fast.web_native_friendly);
        assert_eq!(fast.container_ext, "mp4");

        // 写入 8 个视频首段，校验 LRU 上限维持在 HEAD_CACHE_MAX_ENTRIES (6)
        for i in 0..8 {
            gw.put_head_cache(
                &format!("/aliyun/v{i}.mp4"),
                vec![0xAA; 1024],
                Some(10240),
                "video/mp4".to_string(),
            )
            .await;
        }
        assert!(gw.head_cache.read().await.len() <= HEAD_CACHE_MAX_ENTRIES);

        // 验证 MKV / AC3 / HEVC 在桌面端自动识别为非原生容器（交由本地 FFmpeg 零转码无损 Remux 实现 1 秒秒拖），而 MP4 保持原生直通
        let mkv_h264 = gw
            .build_video_fast_start("/quark/电视剧/朱元璋.S01E42.1080p.H264.AAC.mkv")
            .await;
        assert!(!mkv_h264.web_native_friendly);
        let mkv_ac3 = gw
            .build_video_fast_start("/aliyun/乾隆王朝.E03.DVDRip.x264.AC3-CMCT.mkv")
            .await;
        assert!(!mkv_ac3.web_native_friendly);
        let mkv_hevc = gw
            .build_video_fast_start("/quark/movie.2160p.HEVC.AAC.mkv")
            .await;
        assert!(!mkv_hevc.web_native_friendly);

        // 验证尾段索引缓存写入与 16MB 热点分块缓存上限
        gw.put_tail_cache(
            "/quark/demo.mkv",
            1_000_000 - 256,
            vec![0xBB; 256],
            1_000_000,
            "video/webm".to_string(),
        )
        .await;
        let tail_hit = gw.get_fresh_head_cache("/quark/demo.mkv").await.unwrap();
        assert_eq!(tail_hit.tail_offset, Some(1_000_000 - 256));
        assert_eq!(tail_hit.tail_bytes.len(), 256);

        for b in 0..24u64 {
            gw.put_cached_block("/quark/demo.mkv", b, Bytes::from(vec![1u8; 64]))
                .await;
        }
        assert!(gw.block_cache.read().await.len() <= BLOCK_CACHE_MAX_ENTRIES);
    }

    #[tokio::test]
    async fn test_thumb_proxy_resign_l2_self_heal_and_disk_cache() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let tmp_dir = std::env::temp_dir().join(format!(
            "cg_pc_bug_002_thumb_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let paths = crate::paths::AppPaths {
            release_dir: tmp_dir.clone(),
            bin_dir: tmp_dir.clone(),
            data_dir: tmp_dir.clone(),
            temp_dir: tmp_dir.join("temp"),
            webview_dir: tmp_dir.join("wv"),
            config_file: tmp_dir.join("cfg.json"),
            bridge_config_file: tmp_dir.join("br.json"),
            video_cookies_file: tmp_dir.join("vc.txt"),
        };
        let cfg = crate::config::CloudGlassConfig::default();
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mgr = Arc::new(Mutex::new(OpenListManager::new(paths, cfg, px)));
        let gw = MediaGateway::start(mgr).await.expect("start gateway");

        // 1. 测试旧端口缩略图代理 URL 重签保留 Base64 u= 参数 & 无图视频按路径兜底
        let expected_u_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode("https://cdn.example.com/cover.jpg".as_bytes());
        let old_proxy = format!(
            "http://127.0.0.1:49111/cg-media/thumb?token=stale&u={expected_u_b64}&kind=aliyun&path=%2Faliyun%2Fep01.mp4"
        );
        let resigned = gw.resign_or_build_thumb_proxy_url(
            &old_proxy,
            &CloudDriveKind::Aliyun,
            "/aliyun/ep01.mp4",
            &crate::FileCategory::Video,
        );
        assert!(resigned.contains(&format!("127.0.0.1:{}", gw.port)));
        assert!(resigned.contains(&format!("token={}", gw.session_token)));
        assert!(resigned.contains(&format!("u={expected_u_b64}")));

        let empty_video_thumb = gw.resign_or_build_thumb_proxy_url(
            "",
            &CloudDriveKind::Gdrive,
            "/gdrive-2/Movies/01.mp4",
            &crate::FileCategory::Video,
        );
        assert!(empty_video_thumb.contains("/cg-media/thumb?token="));
        assert!(empty_video_thumb.contains("kind=gdrive"));

        // 2. 启动本地回环 TCP HTTP 服务器模拟：旧直链 403 -> /api/fs/get 刷新新直链 -> 200 返回真实 JPEG 头字节
        let fake_jpeg: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0xFF, 0xD9,
        ];
        let fail_fresh = Arc::new(AtomicBool::new(false));
        let fs_get_hits = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = listener.local_addr().unwrap().port();
        let mock_base = format!("http://127.0.0.1:{mock_port}");

        let fresh_url = format!("{mock_base}/fresh.jpg");
        let fs_get_hits_c = fs_get_hits.clone();
        let fresh_url_c = fresh_url.clone();
        let fail_fresh_c = fail_fresh.clone();
        let jpeg_c = fake_jpeg.clone();

        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let hits = fs_get_hits_c.clone();
                let thumb = fresh_url_c.clone();
                let fail = fail_fresh_c.clone();
                let body_jpeg = jpeg_c.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    if first_line.starts_with("GET /expired.jpg ") {
                        let resp = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 7\r\nConnection: close\r\n\r\nexpired";
                        let _ = sock.write_all(resp).await;
                    } else if first_line.starts_with("GET /fresh.jpg ") {
                        if fail.load(Ordering::SeqCst) {
                            let resp = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = sock.write_all(resp).await;
                        } else {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body_jpeg.len()
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&body_jpeg).await;
                        }
                    } else if first_line.starts_with("POST /api/fs/get ") {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let payload = json!({
                            "code": 200,
                            "message": "success",
                            "data": { "thumb": thumb, "raw_url": "" }
                        })
                        .to_string();
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(payload.as_bytes()).await;
                    } else {
                        let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = sock.write_all(resp).await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });

        // 注入回环 OpenList API 上下文
        let local_cli = reqwest::Client::builder().no_proxy().build().unwrap();
        *gw.api_ctx_cache.write().await = Some((
            local_cli.clone(),
            mock_base.clone(),
            "mock-admin-token".to_string(),
            Instant::now(),
        ));

        let expired_thumb_proxy = gw.build_thumb_proxy_url(
            &format!("{mock_base}/expired.jpg"),
            &CloudDriveKind::Aliyun,
            "/aliyun/movies/ep01.mp4",
        );

        // 首次请求：L1 403 -> 自动 L2 /api/fs/get 刷新 -> 200 返回真实 JPEG 并落盘
        let resp1 = local_cli.get(&expired_thumb_proxy).send().await.unwrap();
        assert_eq!(resp1.status(), reqwest::StatusCode::OK);
        let bytes1 = resp1.bytes().await.unwrap();
        assert_eq!(bytes1.as_ref(), fake_jpeg.as_slice());
        assert_eq!(fs_get_hits.load(Ordering::SeqCst), 1);

        let disk_file = gw.thumb_disk_cache_path("/aliyun/movies/ep01.mp4");
        assert!(disk_file.exists(), "thumb must persist under data_dir/thumb_cache");

        // 清空内存缓存并断开上游 /fresh.jpg -> 二次请求应从 L0 磁盘缓存 0ms 命中
        gw.thumb_cache.write().await.clear();
        fail_fresh.store(true, Ordering::SeqCst);

        let resp2 = local_cli.get(&expired_thumb_proxy).send().await.unwrap();
        assert_eq!(resp2.status(), reqwest::StatusCode::OK);
        let bytes2 = resp2.bytes().await.unwrap();
        assert_eq!(bytes2.as_ref(), fake_jpeg.as_slice());

        // 失效缓存后磁盘缓存同步移除
        gw.invalidate_path_cache("/aliyun/movies/ep01.mp4").await;
        assert!(!disk_file.exists(), "invalidate_path_cache must remove disk cache");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    #[ignore]
    async fn bench_live_media_gateway_real_playback() {
        let release_dir = PathBuf::from(r"F:\AI_Workspace\Projects\Pure series\PureCloud\Release");
        let data_dir = release_dir.join("data");
        let cfg_file = data_dir.join("cloudglass_config.json");
        let cfg = crate::config::CloudGlassConfig::load_or_create(&cfg_file);
        let paths = crate::paths::AppPaths {
            release_dir: release_dir.clone(),
            bin_dir: data_dir.join("bin"),
            data_dir: data_dir.clone(),
            temp_dir: data_dir.join("temp"),
            webview_dir: data_dir.join("webview2"),
            config_file: cfg_file,
            bridge_config_file: data_dir.join("companion_bridge.json"),
            video_cookies_file: data_dir.join("video_cookies.txt"),
        };
        let px = crate::proxy::resolve_effective_proxy(&cfg);
        let mut mgr = OpenListManager::new(paths, cfg, px);
        // Attach to already running OpenList on 5244
        let _ = mgr.client_and_credentials().await.expect("attach openlist");
        let gw = MediaGateway::start(Arc::new(Mutex::new(mgr))).await.expect("start gw");
        let cli = reqwest::Client::builder().no_proxy().build().unwrap();

        let quark_path = "/quark/电视剧/朱元璋 (2006) 1080P/Founding.Emperor.of.Ming.Dynasty.S01E42.2006.1080p.Hami.WEB-DL.H264.AAC-LelveTV.mkv";
        // 1. 预热一次（模拟首页打开即预热）
        let t_pre = Instant::now();
        gw.prefetch_video_inner(quark_path).await;
        println!("[BENCH] Quark prefetch (fid+dl+head512KB+tail256KB): {}ms", t_pre.elapsed().as_millis());

        let fast = gw.build_video_fast_start(quark_path).await;
        println!("[BENCH] FastStart: web_native_friendly={}, url_route={}", fast.web_native_friendly, if fast.instant_url.contains("quark-raw") { "quark-raw" } else { "file" });

        // 2. 模拟播放器读 MKV 头 (0-65535)
        let t1 = Instant::now();
        let r1 = cli.get(&fast.instant_url).header("Range", "bytes=0-65535").send().await.unwrap();
        let ct1 = r1.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let b1 = r1.bytes().await.unwrap();
        println!("[BENCH] Quark Step1 Head 64KB: {}ms (ct={}, bytes={})", t1.elapsed().as_millis(), ct1, b1.len());

        // 3. 模拟播放器跳文件最末尾读 MKV Cues (最后 128KB)
        let t2 = Instant::now();
        let r2 = cli.get(&fast.instant_url).header("Range", "bytes=2064758105-").send().await.unwrap();
        let b2 = r2.bytes().await.unwrap();
        println!("[BENCH] Quark Step2 Tail Cues: {}ms (bytes={})", t2.elapsed().as_millis(), b2.len());

        // 4. 模拟播放器 Seek 到 500MB 续播点连续拉取 4MB 帧数据（验证 4 并发滑窗速度！）
        let t3 = Instant::now();
        let r3 = cli.get(&fast.instant_url).header("Range", "bytes=500000000-504194303").send().await.unwrap();
        let ttfb3 = t3.elapsed().as_millis();
        let b3 = r3.bytes().await.unwrap();
        let total3 = t3.elapsed().as_millis().max(1);
        let speed3 = (b3.len() as f64 / 1_048_576.0) / (total3 as f64 / 1000.0);
        println!("[BENCH] Quark Step3 Seek 500MB (4MB burst): TTFB={}ms, total={}ms, bytes={}, speed={:.2} MB/s", ttfb3, total3, b3.len(), speed3);

        // 5. 测试阿里云盘 524MB MKV 预热 + 并发滑窗
        let ali_path = "/aliyun/电视剧 动漫/乾隆王朝/乾隆王朝.E03.2002.DVDRip.x264.AC3-CMCT.mkv";
        let t_apre = Instant::now();
        gw.prefetch_video_inner(ali_path).await;
        println!("[BENCH] Aliyun prefetch (get+head512KB+tail256KB): {}ms", t_apre.elapsed().as_millis());
        let af = gw.build_video_fast_start(ali_path).await;
        println!("[BENCH] Aliyun FastStart: web_native_friendly={}", af.web_native_friendly);
        let ta1 = Instant::now();
        let ra1 = cli.get(&af.instant_url).header("Range", "bytes=0-65535").send().await.unwrap();
        let st_a1 = ra1.status();
        let ba1 = ra1.bytes().await.unwrap();
        println!("[BENCH] Aliyun Head 64KB: {}ms (status={}, bytes={}, preview={:?})", ta1.elapsed().as_millis(), st_a1, ba1.len(), if ba1.len() < 1024 { String::from_utf8_lossy(&ba1).to_string() } else { "OK".to_string() });
        let ta2 = Instant::now();
        let ra2 = cli.get(&af.instant_url).header("Range", "bytes=200000000-204194303").send().await.unwrap();
        let ttfba2 = ta2.elapsed().as_millis();
        let ba2 = ra2.bytes().await.unwrap();
        let totala2 = ta2.elapsed().as_millis().max(1);
        let speeda2 = (ba2.len() as f64 / 1_048_576.0) / (totala2 as f64 / 1000.0);
        println!("[BENCH] Aliyun Seek 200MB (4MB burst): TTFB={}ms, total={}ms, bytes={}, speed={:.2} MB/s", ttfba2, totala2, ba2.len(), speeda2);
    }
}
