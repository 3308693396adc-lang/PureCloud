use crate::paths::SandboxPolicy;
use crate::config::{
    sanitize_drive_order, sanitize_frontend_sync_prefs, sanitize_hex_color, sanitize_hidden_mounts,
    sanitize_pref_cloud_path, sanitize_theme_mode, sanitize_video_quality, CloudGlassConfig,
    ConflictPolicy, FileSortBy, FileSortOrder, StartupBehavior,
};
use crate::fs_ops::{make_directory, read_text_preview, upload_bytes_to_cloud};
use crate::storage::{list_mounted_drives, CloudDriveKind, MountedDriveSummary};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use chrono::Utc;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use rand::{distributions::Alphanumeric, Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::watch;

const VAULT_PREFIX_V1: &str = "CGVAULT1.";
const VAULT_PREFIX_V2: &str = "CGV2.";
const GDRIVE_BACKUP_DIR: &str = "/gdrive/PureCloudBackup";
const GDRIVE_BACKUP_FILE: &str = "purecloud_drives.cgvault";
const LEGACY_GDRIVE_BACKUP_FILE: &str = "cloudglass_drives.cgvault";
pub const DEFAULT_SYNC_DISCOVERY_PORT: u16 = 45244;
mod lan_pairing;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableDriveRecord {
    pub mount_path: String,
    pub driver: String,
    pub order: i64,
    pub remark: String,
    pub cache_expiration: i64,
    pub web_proxy: bool,
    pub webdav_policy: String,
    pub addition: String,
    pub disabled: bool,
    pub enable_sign: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedAppPreferences {
    #[serde(default = "crate::config::default_ink_color")]
    pub ink_color: String,
    #[serde(default)]
    pub theme_mode: String,
    #[serde(default)]
    pub default_conflict_policy: ConflictPolicy,
    #[serde(default)]
    pub auto_clear_completed: bool,
    #[serde(default = "default_synced_concurrency")]
    pub transfer_concurrency: usize,
    #[serde(default)]
    pub startup_behavior: Option<StartupBehavior>,
    #[serde(default)]
    pub startup_custom_path: String,
    #[serde(default)]
    pub file_sort_by: FileSortBy,
    #[serde(default)]
    pub file_sort_order: FileSortOrder,
    #[serde(default = "crate::config::default_video_quality")]
    pub default_video_quality: String,
    #[serde(default)]
    pub default_video_dir: String,
    #[serde(default)]
    pub hidden_drive_mounts: Vec<String>,
    #[serde(default)]
    pub drive_order: Vec<String>,
    #[serde(default)]
    pub frontend_prefs: BTreeMap<String, String>,
}

fn default_synced_concurrency() -> usize {
    3
}

impl SyncedAppPreferences {
    pub fn from_config(cfg: &CloudGlassConfig) -> Self {
        Self {
            ink_color: sanitize_hex_color(&cfg.ink_color),
            theme_mode: sanitize_theme_mode(&cfg.theme_mode).unwrap_or_default(),
            default_conflict_policy: cfg.default_conflict_policy,
            auto_clear_completed: cfg.auto_clear_completed,
            transfer_concurrency: cfg.transfer_concurrency.clamp(1, 16),
            startup_behavior: Some(cfg.startup_behavior),
            startup_custom_path: sanitize_pref_cloud_path(&cfg.startup_custom_path, true),
            file_sort_by: cfg.file_sort_by,
            file_sort_order: cfg.file_sort_order,
            default_video_quality: sanitize_video_quality(&cfg.default_video_quality),
            default_video_dir: sanitize_pref_cloud_path(&cfg.default_video_dir, true),
            hidden_drive_mounts: sanitize_hidden_mounts(&cfg.hidden_drive_mounts),
            drive_order: sanitize_drive_order(&cfg.drive_order),
            frontend_prefs: sanitize_frontend_sync_prefs(&cfg.frontend_sync_prefs),
        }
    }

    pub fn apply_to_config(&self, cfg: &mut CloudGlassConfig) {
        cfg.ink_color = sanitize_hex_color(&self.ink_color);
        if let Some(mode) = sanitize_theme_mode(&self.theme_mode) {
            cfg.theme_mode = mode;
        }
        cfg.default_conflict_policy = self.default_conflict_policy;
        cfg.auto_clear_completed = self.auto_clear_completed;
        cfg.transfer_concurrency = self.transfer_concurrency.clamp(1, 16);
        if let Some(sb) = self.startup_behavior {
            cfg.startup_behavior = sb;
        }
        let clean_startup_path = sanitize_pref_cloud_path(&self.startup_custom_path, true);
        if !clean_startup_path.is_empty() {
            cfg.startup_custom_path = clean_startup_path;
        }
        cfg.file_sort_by = self.file_sort_by;
        cfg.file_sort_order = self.file_sort_order;
        cfg.default_video_quality = sanitize_video_quality(&self.default_video_quality);
        cfg.default_video_dir = sanitize_pref_cloud_path(&self.default_video_dir, true);
        cfg.hidden_drive_mounts = sanitize_hidden_mounts(&self.hidden_drive_mounts);
        let clean_order = sanitize_drive_order(&self.drive_order);
        if !clean_order.is_empty() {
            cfg.drive_order = clean_order;
        }
        let clean_fe = sanitize_frontend_sync_prefs(&self.frontend_prefs);
        for (k, v) in clean_fe {
            let merged = crate::config::merge_frontend_sync_pref_value(
                &k,
                cfg.frontend_sync_prefs.get(&k).map(String::as_str),
                &v,
            );
            cfg.frontend_sync_prefs.insert(k, merged);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedComputerAccess {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(default = "default_synced_computer_root")]
    pub root_folder_path: String,
}

fn default_synced_computer_root() -> String {
    "/local".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncVaultPayload {
    pub version: u32,
    pub exported_at: String,
    pub source_os: String,
    #[serde(default)]
    pub drives: Vec<PortableDriveRecord>,
    /// 可选：全量同步视频站点登录凭证（Netscape HTTP Cookie 格式，AES-256-GCM 端到端加密）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_cookies_raw: Option<String>,
    /// 可选：同步百度网盘后台解析转存授权凭证
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baidu_cookie_raw: Option<String>,
    /// 可选：跨端外观、传输并发、排序与视频入盘偏好
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_preferences: Option<SyncedAppPreferences>,
    /// 可选：PureNote 同步网盘根路径（如 `/quark/Pure Series`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_root: Option<String>,
    /// 可选：仅用于同 Tailscale 账号实时加密同步，供手机一键直连电脑文件（绝不写入离线码或云端备份）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_access: Option<SyncedComputerAccess>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanSyncSessionInfo {
    pub active: bool,
    /// 6 位极短数字局域网同步码（如 `"482916"`），同局域网设备输入即可自动发现并解密同步
    #[serde(default)]
    pub short_code: String,
    pub qr_text: String,
    pub lan_url: String,
    pub lan_ip: String,
    /// 本机全部真实可达局域网 / Tailscale 候选 IPv4（已排除 TUN Fake-IP 与虚拟网卡）
    #[serde(default)]
    pub lan_candidates: Vec<String>,
    #[serde(default)]
    pub discovery_available: bool,
    pub port: u16,
    pub drives_count: usize,
    pub drive_names: Vec<String>,
    pub video_cookie_count: usize,
    pub video_cookie_sites: Vec<String>,
    pub includes_preferences: bool,
    pub expires_in_secs: u64,
    pub pulled_count: usize,
    /// 超短压缩离线码（默认仅含网盘与偏好，跨网复制不易截断）
    pub offline_code: String,
    /// 含视频站点 Cookie 的完整压缩离线码
    #[serde(default)]
    pub offline_code_full: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncImportReport {
    pub imported_count: usize,
    pub created_count: usize,
    pub updated_count: usize,
    pub drive_paths: Vec<String>,
    pub synced_cookie_count: usize,
    pub synced_cookie_sites: Vec<String>,
    pub preferences_synced: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub applied_preferences: Option<SyncedAppPreferences>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub applied_sync_root: Option<String>,
    #[serde(default)]
    pub computer_connected: bool,
    pub source_os: String,
    pub exported_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultExportResult {
    pub encrypted_blob: String,
    pub saved_path: String,
    pub drives_count: usize,
    pub video_cookie_count: usize,
    pub video_cookie_sites: Vec<String>,
}

pub struct ActiveLanServer {
    stop_tx: watch::Sender<bool>,
    started_at: Instant,
    ttl: Duration,
    pulled_count: Arc<AtomicUsize>,
    base_info: LanSyncSessionInfo,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

pub struct SyncCoordinator {
    active_server: Option<ActiveLanServer>,
    sandbox_policy: SandboxPolicy,
}

impl Default for SyncCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Default)]
pub struct LanSyncStartOptions<'a> {
    pub override_host: Option<&'a str>,
    pub data_dir: Option<&'a Path>,
    pub synced_preferences: Option<SyncedAppPreferences>,
    pub discovery_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct SyncImportOptions<'a> {
    pub host_hint: Option<&'a str>,
    pub discovery_port: u16,
    pub local_sender_port: Option<u16>,
    pub data_dir: &'a Path,
    pub gdrive_reachable: bool,
}

impl SyncCoordinator {
    pub fn new() -> Self {
        Self::new_with_policy(SandboxPolicy::current_or_disabled())
    }

    pub fn new_with_policy(sandbox_policy: SandboxPolicy) -> Self {
        Self {
            active_server: None,
            sandbox_policy,
        }
    }

    /// 绑定局域网配对监听器：
    /// - 沙盒模式：强制仅绑定 `127.0.0.1`（严禁 `0.0.0.0`），严禁使用默认发现端口 `45244` 或任何 `< 15000` / 生产保留端口。
    /// - 非沙盒模式：保持原有 `0.0.0.0:0` 绑定行为不变。
    pub async fn bind_lan_sync_listener_for_policy(
        policy: &SandboxPolicy,
        preferred_port: Option<u16>,
    ) -> Result<(TcpListener, u16), String> {
        if let Some(sb) = policy.config() {
            return policy.bind_tokio_loopback_listener(
                "PURECLOUD_SANDBOX_SYNC_VAULT_PORT",
                preferred_port.unwrap_or(sb.sync_vault_port),
            );
        }

        let listener = TcpListener::bind("0.0.0.0:0")
            .await
            .map_err(|e| format!("绑定局域网同步端口失败: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("读取监听端口失败: {e}"))?
            .port();
        Ok((listener, port))
    }

    pub(crate) async fn stop_session_and_wait(&mut self) {
        for task in self.stop_listeners() {
            let _ = task.await;
        }
    }

    fn stop_listeners(&mut self) -> Vec<tokio::task::JoinHandle<()>> {
        if let Some(srv) = self.active_server.take() {
            let _ = srv.stop_tx.send(true);
            srv.tasks
        } else {
            Vec::new()
        }
    }

    pub fn stop_session(&mut self) {
        self.stop_listeners();
    }

    pub fn current_status(&mut self) -> Option<LanSyncSessionInfo> {
        let Some(ref srv) = self.active_server else {
            return None;
        };
        let elapsed = srv.started_at.elapsed();
        if elapsed >= srv.ttl {
            self.stop_session();
            return None;
        }
        let remain = srv.ttl.saturating_sub(elapsed).as_secs();
        let mut info = srv.base_info.clone();
        info.expires_in_secs = remain;
        info.pulled_count = srv.pulled_count.load(Ordering::Relaxed);
        Some(info)
    }

    /// 启动局域网限时 AES-256-GCM 同步服务（默认有效期 300 秒，同时支持 6 位短码自动发现 + 二维码 + 压缩短离线码）
    pub async fn start_lan_qr_session(
        &mut self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        override_host: Option<&str>,
    ) -> Result<LanSyncSessionInfo, String> {
        self.start_lan_qr_session_with_options(
            client,
            base_url,
            token,
            LanSyncStartOptions {
                override_host,
                data_dir: None,
                synced_preferences: None,
                discovery_port: Some(DEFAULT_SYNC_DISCOVERY_PORT),
            },
        )
        .await
    }

    pub async fn start_lan_qr_session_full(
        &mut self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        override_host: Option<&str>,
        data_dir: Option<&Path>,
        synced_preferences: Option<SyncedAppPreferences>,
    ) -> Result<LanSyncSessionInfo, String> {
        self.start_lan_qr_session_with_options(
            client,
            base_url,
            token,
            LanSyncStartOptions {
                override_host,
                data_dir,
                synced_preferences,
                discovery_port: Some(DEFAULT_SYNC_DISCOVERY_PORT),
            },
        )
        .await
    }

    pub async fn start_lan_qr_session_with_options(
        &mut self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        options: LanSyncStartOptions<'_>,
    ) -> Result<LanSyncSessionInfo, String> {
        let LanSyncStartOptions {
            override_host,
            data_dir,
            synced_preferences,
            discovery_port,
        } = options;
        self.sandbox_policy.require_runtime_admission()?;
        if self.sandbox_policy.is_enabled() {
            return Err("SANDBOX_VIOLATION: LAN pairing is disabled".into());
        }
        self.stop_session_and_wait().await;

        let drives = collect_portable_drives(client, base_url, token).await?;
        let (video_cookies_raw, video_cookie_count, video_cookie_sites) = match data_dir {
            Some(dir) => match crate::video_ingest::read_video_cookies_for_sync(dir) {
                Some((raw, cnt, sites)) => (Some(raw), cnt, sites),
                None => (None, 0, Vec::new()),
            },
            None => (None, 0, Vec::new()),
        };

        let baidu_cookie_raw = data_dir.and_then(crate::baidu_transfer::export_baidu_cookie_for_sync);

        if drives.is_empty() && video_cookies_raw.is_none() && baidu_cookie_raw.is_none() {
            return Err(
                "当前尚未挂载任何网盘且未绑定站点账号，请先接入至少一个网盘或账号后再生成同步码"
                    .to_string(),
            );
        }

        let drive_names: Vec<String> = drives
            .iter()
            .map(|d| {
                if d.remark.trim().is_empty() {
                    format!("{} ({})", d.mount_path, d.driver)
                } else {
                    format!("{} ({})", d.remark, d.mount_path)
                }
            })
            .collect();

        let includes_preferences = synced_preferences.is_some();
        let exported_at = Utc::now().to_rfc3339();
        let source_os = std::env::consts::OS.to_string();

        let full_payload = SyncVaultPayload {
            version: 2,
            exported_at: exported_at.clone(),
            source_os: source_os.clone(),
            drives: drives.clone(),
            video_cookies_raw: video_cookies_raw.clone(),
            baidu_cookie_raw: baidu_cookie_raw.clone(),
            synced_preferences: synced_preferences.clone(),
            sync_root: None,
            computer_access: None,
        };

        // 轻量化离线载荷：去掉动辄 15KB+ 的视频站点全量 Cookie，使跨网离线码缩短 80%+（若无网盘则保留原完整载荷）
        let compact_payload = if !drives.is_empty() || baidu_cookie_raw.is_some() {
            SyncVaultPayload {
                version: 2,
                exported_at,
                source_os,
                drives,
                video_cookies_raw: None,
                baidu_cookie_raw,
                synced_preferences,
                sync_root: None,
                computer_access: None,
            }
        } else {
            full_payload.clone()
        };

        // 1. 为二维码与离线码生成一次性 256-bit 会话密钥（使用 Deflate 压缩的 CGV2 格式）
        let mut session_key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut session_key);
        let key_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(session_key);

        let compressed_vault = compress_vault(&full_payload)?;
        let full_encrypted_blob =
            encrypt_bytes_with_prefix(VAULT_PREFIX_V2, &compressed_vault, &session_key)?;
        let compact_encrypted_blob = encrypt_vault_v2_with_raw_key(&compact_payload, &session_key)?;

        let short_code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000));
        let ticket: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(24)
            .map(char::from)
            .collect();

        let preferred_port = discovery_port.unwrap_or(0);
        let listener = match TcpListener::bind(("0.0.0.0", preferred_port)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind("0.0.0.0:0")
                .await
                .map_err(|e| format!("绑定局域网同步端口失败: {e}"))?,
        };
        let port = listener
            .local_addr()
            .map_err(|e| format!("读取监听端口失败: {e}"))?
            .port();

        let lan_candidates = if let Some(ov) = override_host.filter(|s| !s.trim().is_empty()) {
            vec![ov.trim().to_string()]
        } else {
            let detected = detect_lan_ipv4_candidates();
            if detected.is_empty() {
                vec!["127.0.0.1".to_string()]
            } else {
                detected
            }
        };
        let lan_ip = lan_candidates
            .first()
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string());

        let req_path = format!("/cg-sync/{ticket}");
        let lan_url = format!("http://{lan_ip}:{port}{req_path}");
        let alt_csv = lan_candidates.join(",");
        let qr_text = format!(
            "purecloud://sync?u={}&a={}&k={}",
            url_encode(&lan_url),
            url_encode(&alt_csv),
            key_b64
        );
        let offline_code = format!("{compact_encrypted_blob}#k={key_b64}");
        let offline_code_full = format!("{full_encrypted_blob}#k={key_b64}");

        let ttl = Duration::from_secs(300);
        let deadline = tokio::time::Instant::now() + ttl;
        let (stop_tx, stop_rx) = watch::channel(false);
        let pulled_count = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        if let Some(udp_port) = discovery_port {
            match tokio::net::UdpSocket::bind(("0.0.0.0", udp_port)).await {
                Ok(socket) => {
                    tasks.push(lan_pairing::serve_discovery(socket, port, stop_rx.clone(), deadline));
                }
                Err(err) => log::warn!("[sync_vault] 局域网发现端口 {udp_port} 不可用: {err}"),
            }
        }
        let discovery_available = !tasks.is_empty();
        tasks.push(
            lan_pairing::Sender::new(
                short_code.clone(),
                req_path,
                full_encrypted_blob,
                compressed_vault,
                pulled_count.clone(),
            )
            .serve(listener, stop_rx, deadline),
        );

        let info = LanSyncSessionInfo {
            active: true,
            short_code,
            qr_text,
            lan_url,
            lan_ip,
            lan_candidates,
            discovery_available,
            port,
            drives_count: full_payload.drives.len(),
            drive_names,
            video_cookie_count,
            video_cookie_sites,
            includes_preferences,
            expires_in_secs: ttl.as_secs(),
            pulled_count: 0,
            offline_code,
            offline_code_full,
        };

        self.active_server = Some(ActiveLanServer {
            stop_tx,
            started_at: Instant::now(),
            ttl,
            pulled_count,
            base_info: info.clone(),
            tasks,
        });

        Ok(info)
    }
}

// ============================================================================
// 加密导出、6 位短码 / 扫码 / 压缩离线码解密与批量幂等导入实现
// ============================================================================

/// 收集当前 OpenList 中所有用户网盘完整配置（自动过滤内部冒烟测试路径 `/smoke_*`）
pub async fn collect_portable_drives(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<Vec<PortableDriveRecord>, String> {
    let resp = client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("查询 OpenList 存储配置失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析存储配置响应失败: {e}"))?;

    if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
        return Err(format!("读取存储配置返回异常: {body}"));
    }

    let mut records = Vec::new();
    if let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) {
        for item in arr {
            let mount_path = item
                .get("mount_path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if mount_path.is_empty() || mount_path.starts_with("/smoke_") {
                continue;
            }
            let driver = item
                .get("driver")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if driver.is_empty() {
                continue;
            }

            let status_str = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let raw_disabled = item
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let logical_disabled = if status_str.contains("待机保护") {
                false
            } else {
                raw_disabled
            };

            records.push(PortableDriveRecord {
                mount_path,
                driver,
                order: item.get("order").and_then(|v| v.as_i64()).unwrap_or(10),
                remark: item
                    .get("remark")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                cache_expiration: item
                    .get("cache_expiration")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(30),
                web_proxy: item
                    .get("web_proxy")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                webdav_policy: item
                    .get("webdav_policy")
                    .and_then(|v| v.as_str())
                    .unwrap_or("302_redirect")
                    .to_string(),
                addition: item
                    .get("addition")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}")
                    .to_string(),
                disabled: logical_disabled,
                enable_sign: item
                    .get("enable_sign")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            });
        }
    }

    records.sort_by_key(|r| r.order);
    Ok(records)
}

fn should_skip_cross_platform_local_record(rec: &PortableDriveRecord) -> bool {
    if !rec.driver.eq_ignore_ascii_case("Local") {
        return false;
    }
    #[cfg(target_os = "android")]
    {
        if rec.addition.contains(":\\")
            || rec.addition.contains(":/")
            || rec.mount_path.to_ascii_lowercase().starts_with("/local/")
        {
            return true;
        }
    }
    #[cfg(windows)]
    {
        let lower_add = rec.addition.to_ascii_lowercase();
        if lower_add.contains("/storage/emulated")
            || lower_add.contains("/sdcard")
            || lower_add.contains("/data/user/")
        {
            return true;
        }
    }
    #[cfg(target_os = "linux")]
    {
        let lower_add = rec.addition.to_ascii_lowercase();
        if rec.addition.contains(":\\")
            || rec.addition.contains(":/")
            || lower_add.contains("/storage/emulated")
            || lower_add.contains("/sdcard")
            || lower_add.contains("/data/user/")
        {
            return true;
        }
    }
    false
}

/// 构建用于同 Tailscale 账号实时统一同步的完整载荷（包含网盘、视频/百度登录凭证、外观偏好、PureNote 路径及可选电脑直连信息）
pub async fn build_live_sync_vault(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    data_dir: &Path,
    synced_preferences: Option<SyncedAppPreferences>,
    sync_root: Option<String>,
    computer_access: Option<SyncedComputerAccess>,
) -> Result<SyncVaultPayload, String> {
    let drives = collect_portable_drives(client, base_url, token)
        .await
        .unwrap_or_default();
    let video_cookies_raw =
        crate::video_ingest::read_video_cookies_for_sync(data_dir).map(|(raw, _, _)| raw);
    let baidu_cookie_raw = crate::baidu_transfer::export_baidu_cookie_for_sync(data_dir);
    Ok(SyncVaultPayload {
        version: 3,
        exported_at: Utc::now().to_rfc3339(),
        source_os: std::env::consts::OS.to_string(),
        drives,
        video_cookies_raw,
        baidu_cookie_raw,
        synced_preferences,
        sync_root: sync_root
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        computer_access,
    })
}

/// 将解密后的 `SyncVaultPayload` 批量幂等写入本地 OpenList（同 `mount_path` 自动更新，否则创建）
pub async fn apply_vault_to_openlist(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    vault: SyncVaultPayload,
) -> Result<SyncImportReport, String> {
    apply_vault_to_openlist_adaptive(client, base_url, token, vault, None, true).await
}

/// 支持无 VPN 自适应保护的网盘配置批量导入：
/// 若当前未开启 VPN (`!gdrive_reachable`)，遇到启用态 `GoogleDrive` 时自动以待机模式 (`disabled = true`) 秒级落库并登记至 `gdrive_vpn_standby.json`，
/// 避免导入时连接 Google 超时卡死 30s，并在开启 VPN 后自动唤醒。
pub async fn apply_vault_to_openlist_adaptive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    vault: SyncVaultPayload,
    data_dir: Option<&Path>,
    gdrive_reachable: bool,
) -> Result<SyncImportReport, String> {
    let existing: Vec<MountedDriveSummary> = list_mounted_drives(client, base_url, token).await?;

    let mut created_count = 0usize;
    let mut updated_count = 0usize;
    let mut drive_paths = Vec::new();

    for rec in &vault.drives {
        if should_skip_cross_platform_local_record(rec) {
            continue;
        }

        let is_gdrive =
            CloudDriveKind::from_driver_or_path(&rec.driver, &rec.mount_path) == CloudDriveKind::Gdrive;
        let auto_standby = is_gdrive && !rec.disabled && !gdrive_reachable;
        let effective_disabled = if auto_standby { true } else { rec.disabled };

        let existing_id = existing
            .iter()
            .find(|d| d.mount_path.eq_ignore_ascii_case(&rec.mount_path))
            .map(|d| d.id);

        let mut payload = json!({
            "mount_path": rec.mount_path,
            "order": rec.order,
            "remark": rec.remark,
            "cache_expiration": rec.cache_expiration,
            "web_proxy": rec.web_proxy,
            "webdav_policy": rec.webdav_policy,
            "down_proxy_url": "",
            "disable_proxy_sign": false,
            "extract_folder": "front",
            "driver": rec.driver,
            "addition": rec.addition,
            "disabled": effective_disabled,
            "enable_sign": true,
            "disable_index": false,
            "seed_policy": "inherit"
        });

        let endpoint = if let Some(id) = existing_id {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("id".to_string(), json!(id));
            }
            format!("{base_url}/api/admin/storage/update")
        } else {
            format!("{base_url}/api/admin/storage/create")
        };

        let resp = client
            .post(&endpoint)
            .header("Authorization", token)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("导入网盘 {} 请求失败: {e}", rec.mount_path))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析网盘 {} 导入结果失败: {e}", rec.mount_path))?;

        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            // OpenList 可能已保存配置，但加载驱动时返回错误。用实际写入的配置确认结果。
            let after = collect_portable_drives(client, base_url, token).await?;
            let saved = after.iter().any(|drive| {
                drive.mount_path.eq_ignore_ascii_case(&rec.mount_path)
                    && drive.driver.eq_ignore_ascii_case(&rec.driver)
                    && (drive.addition == rec.addition
                        || serde_json::from_str::<Value>(&drive.addition)
                            .is_ok_and(|data| serde_json::from_str::<Value>(&rec.addition)
                                .is_ok_and(|expected| data == expected)))
            });
            if !saved {
                let msg = body
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未知错误");
                return Err(format!("导入 {} 失败 ({code}): {msg}", rec.mount_path));
            }
        }

        if auto_standby {
            if let Some(dir) = data_dir {
                crate::vpn_guard::add_standby_mounts(dir, std::slice::from_ref(&rec.mount_path));
            }
        } else if is_gdrive && !rec.disabled {
            if let Some(dir) = data_dir {
                crate::vpn_guard::remove_standby_mounts(dir, std::slice::from_ref(&rec.mount_path));
            }
        }

        if existing_id.is_some() {
            updated_count += 1;
        } else {
            created_count += 1;
        }
        drive_paths.push(rec.mount_path.clone());
    }

    let mut synced_cookie_count = 0usize;
    let mut synced_cookie_sites = Vec::new();
    let mut preferences_synced = false;

    if let Some(dir) = data_dir {
        if let Some(ref raw_cookies) = vault.video_cookies_raw {
            if !raw_cookies.trim().is_empty() {
                if let Ok((cnt, sites)) =
                    crate::video_ingest::merge_synced_video_cookies_to_dir(dir, raw_cookies)
                {
                    synced_cookie_count = cnt;
                    synced_cookie_sites = sites;
                }
            }
        }
        if let Some(ref bd_ck) = vault.baidu_cookie_raw {
            if !bd_ck.trim().is_empty() {
                let paths_stub = crate::paths::AppPaths {
                    release_dir: dir.to_path_buf(),
                    bin_dir: dir.to_path_buf(),
                    data_dir: dir.to_path_buf(),
                    temp_dir: dir.join("temp"),
                    webview_dir: dir.join("webview2"),
                    config_file: dir.join("cloudglass_config.json"),
                    bridge_config_file: dir.join("bridge_config.json"),
                    video_cookies_file: dir.join("video_cookies.txt"),
                };
                let _ = crate::baidu_transfer::save_and_verify_baidu_cookie(&paths_stub, bd_ck).await;
            }
        }
        if let Some(ref sp) = vault.synced_preferences {
            let cfg_file = dir.join("cloudglass_config.json");
            let mut local_cfg = CloudGlassConfig::load_or_create(&cfg_file);
            sp.apply_to_config(&mut local_cfg);
            if local_cfg.save(&cfg_file).is_ok() {
                preferences_synced = true;
            }
        }
        if created_count + updated_count > 0 {
            let _ = crate::db_guard::backup_healthy_db(dir);
        }
    }

    Ok(SyncImportReport {
        imported_count: created_count + updated_count,
        created_count,
        updated_count,
        drive_paths,
        synced_cookie_count,
        synced_cookie_sites,
        preferences_synced,
        applied_preferences: vault.synced_preferences,
        applied_sync_root: vault.sync_root,
        computer_connected: false,
        source_os: vault.source_os,
        exported_at: vault.exported_at,
    })
}

/// 解析 6 位短同步码（支持 `482916`、`482-916`、`482 916` 以及附带地址 `482916@192.168.1.5:51234`）。
pub fn parse_short_sync_input(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("purecloud://")
        || trimmed.starts_with("cloudglass://")
        || trimmed.contains("#k=")
        || trimmed.starts_with(VAULT_PREFIX_V1)
        || trimmed.starts_with(VAULT_PREFIX_V2)
    {
        return None;
    }
    let (code_part, host_part) = match trimmed.split_once('@') {
        Some((c, h)) => (c.trim(), Some(h.trim().to_string()).filter(|s| !s.is_empty())),
        None => (trimmed, None),
    };
    let mut digits = String::with_capacity(6);
    for ch in code_part.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if ch == '-' || ch == ' ' || ch == '\t' || ch == '\u{2013}' || ch == '\u{2014}' {
            continue;
        } else {
            return None;
        }
    }
    if digits.len() == 6 {
        Some((digits, host_part))
    } else {
        None
    }
}

fn sandbox_pairing_url(raw_url: &str) -> Result<reqwest::Url, String> {
    let url = crate::paths::sandbox_loopback_url(raw_url)?;
    if !url.path().starts_with("/cg-sync/") || url.query().is_some() || url.fragment().is_some() {
        return Err("SANDBOX_VIOLATION: invalid local pairing target".to_string());
    }
    Ok(url)
}

async fn resolve_vault_from_sync_input(
    raw_code: &str,
    host_hint: Option<&str>,
    discovery_port: u16,
    sender_on_this_device: Option<u16>,
) -> Result<SyncVaultPayload, String> {
    let policy = SandboxPolicy::resolve_current_process()?;
    policy.require_runtime_admission()?;
    let sandbox = policy.is_enabled();
    let trimmed = raw_code.trim();
    if trimmed.is_empty() {
        return Err("同步码不能为空".to_string());
    }

    // 1. 优先识别 6 位极短数字同步码（如 482916 / 482-916 / 482916@192.168.1.5:51234）
    if let Some((digits, inline_host)) = parse_short_sync_input(trimmed) {
        if sandbox {
            return Err("SANDBOX_VIOLATION: LAN discovery is disabled".into());
        }
        let effective_host = inline_host
            .as_deref()
            .or_else(|| host_hint.map(str::trim).filter(|s| !s.is_empty()));
        return lan_pairing::pull(&digits, effective_host, discovery_port, sender_on_this_device).await;
    }

    // 2. 二维码 / 局域网多候选地址直连（purecloud://sync?u=...&a=...&k=...，并兼容旧 cloudglass://sync?）
    if let Some(query) = trimmed
        .strip_prefix("purecloud://sync?")
        .or_else(|| trimmed.strip_prefix("cloudglass://sync?"))
    {
        let mut target_url = String::new();
        let mut alt_ips_csv = String::new();
        let mut k = String::new();
        for pair in query.split('&') {
            if let Some((name, val)) = pair.split_once('=') {
                match name {
                    "u" => target_url = url_decode(val),
                    "a" => alt_ips_csv = url_decode(val),
                    "k" => k = url_decode(val),
                    _ => {}
                }
            }
        }
        if target_url.is_empty() || k.is_empty() {
            return Err("同步二维码缺少局域网地址或会话密钥参数".to_string());
        }

        let candidate_urls = if sandbox {
            vec![sandbox_pairing_url(&target_url)?.to_string()]
        } else {
            expand_qr_candidate_urls(&target_url, &alt_ips_csv, host_hint)
        };
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8));
        if sandbox {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        let lan_http = builder
            .build()
            .map_err(|e| format!("初始化局域网客户端失败: {e}"))?;

        let mut encrypted_blob: Option<String> = None;
        let mut last_err = String::new();
        for cand_url in &candidate_urls {
            match lan_http.get(cand_url).send().await {
                Ok(resp) => {
                    if resp.status().is_success() {
                        match resp.text().await {
                            Ok(body) => {
                                encrypted_blob = Some(body.trim().to_string());
                                break;
                            }
                            Err(e) => last_err = format!("读取响应失败: {e}"),
                        }
                    } else if resp.status().as_u16() == 404 {
                        return Err(
                            "发送端同步会话已过期或已刷新 (HTTP 404)，请重新生成同步码"
                                .to_string(),
                        );
                    } else {
                        last_err = format!("HTTP {}", resp.status().as_u16());
                    }
                }
                Err(e) => last_err = format!("{cand_url}: {e}"),
            }
        }

        let blob = encrypted_blob.ok_or_else(|| {
            format!(
                "连接发送端局域网同步地址失败（已尝试 {} 个候选地址，最后错误: {last_err}）。请确认两台设备在同一 Wi-Fi，或改用 6 位同步码 / 超短离线码。",
                candidate_urls.len()
            )
        })?;
        let raw_key = decode_session_key_b64(&k)?;
        return decrypt_vault_with_raw_key(&blob, &raw_key);
    }

    // 3. 离线加密同步码（兼容新版压缩 CGV2....#k=... 与旧版 CGVAULT1....#k=...，自动清洗复制时混入的空白与换行）
    let compact_no_ws: String = trimmed.split_whitespace().collect();
    if let Some((cipher_part, key_part)) = compact_no_ws.split_once("#k=") {
        let raw_key = decode_session_key_b64(key_part)?;
        return decrypt_vault_with_raw_key(cipher_part, &raw_key);
    }

    Err("无法识别的同步码格式：请输入 6 位数字短码、扫描二维码，或粘贴完整离线同步码（CGV2. / CGVAULT1.）".to_string())
}

fn expand_qr_candidate_urls(
    primary_url: &str,
    alt_ips_csv: &str,
    host_hint: Option<&str>,
) -> Vec<String> {
    let mut urls = Vec::new();
    let parsed = reqwest::Url::parse(primary_url).ok();

    // 若用户显式提供了 host_hint，放到第一位优先直连
    if let (Some(hint), Some(ref base)) = (
        host_hint.map(str::trim).filter(|s| !s.is_empty()),
        &parsed,
    ) {
        let cleaned = hint
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/');
        let rebuilt = if cleaned.contains(':') {
            format!("http://{cleaned}{}", base.path())
        } else if let Some(p) = base.port() {
            format!("http://{cleaned}:{p}{}", base.path())
        } else {
            format!("http://{cleaned}{}", base.path())
        };
        urls.push(rebuilt);
    }

    let primary_is_fake_tun = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .and_then(|h| h.parse::<Ipv4Addr>().ok())
        .is_some_and(is_fake_tun_ipv4);

    if !primary_is_fake_tun && !urls.iter().any(|u| u == primary_url) {
        urls.push(primary_url.to_string());
    }

    if let Some(ref base) = parsed {
        if let Some(port) = base.port() {
            for raw_ip in alt_ips_csv.split(',') {
                let ip = raw_ip.trim();
                if ip.is_empty() {
                    continue;
                }
                if ip.parse::<Ipv4Addr>().is_ok_and(is_fake_tun_ipv4) {
                    continue;
                }
                let cand = format!("http://{ip}:{port}{}", base.path());
                if !urls.iter().any(|u| u == &cand) {
                    urls.push(cand);
                }
            }
        }
    }

    if urls.is_empty() {
        urls.push(primary_url.to_string());
    }
    urls
}

fn decode_session_key_b64(key_b64: &str) -> Result<[u8; 32], String> {
    let cleaned: String = key_b64.split_whitespace().collect();
    let raw_key_vec = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cleaned)
        .map_err(|e| format!("解码会话密钥失败（请确认同步码未被截断）: {e}"))?;
    raw_key_vec
        .try_into()
        .map_err(|_| "会话密钥长度非法（必须为 256-bit，可能复制不完整）".to_string())
}

/// 从 6 位短码、扫码文本（`cloudglass://sync?...`）或离线同步串一键解密并恢复网盘
pub async fn import_from_sync_code(
    openlist_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    raw_code: &str,
) -> Result<SyncImportReport, String> {
    let vault = resolve_vault_from_sync_input(raw_code, None, DEFAULT_SYNC_DISCOVERY_PORT, None).await?;
    apply_vault_to_openlist(openlist_client, base_url, token, vault).await
}

pub async fn import_from_sync_code_adaptive(
    openlist_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    raw_code: &str,
    data_dir: &Path,
    gdrive_reachable: bool,
) -> Result<SyncImportReport, String> {
    import_from_sync_code_with_options(
        openlist_client,
        base_url,
        token,
        raw_code,
        SyncImportOptions {
            host_hint: None,
            discovery_port: DEFAULT_SYNC_DISCOVERY_PORT,
            local_sender_port: None,
            data_dir,
            gdrive_reachable,
        },
    )
    .await
}

pub async fn import_from_sync_code_with_options(
    openlist_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    raw_code: &str,
    options: SyncImportOptions<'_>,
) -> Result<SyncImportReport, String> {
    let vault = resolve_vault_from_sync_input(
        raw_code,
        options.host_hint,
        options.discovery_port,
        options.local_sender_port,
    )
    .await?;
    apply_vault_to_openlist_adaptive(
        openlist_client,
        base_url,
        token,
        vault,
        Some(options.data_dir),
        options.gdrive_reachable,
    )
    .await
}

/// 使用自定义口令导出加密备份文件（写入 `Release/data/cloudglass_drives.cgvault` 并返回压缩密文串，含网盘 + 视频 Cookie + 偏好）
pub async fn export_passphrase_vault(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    passphrase: &str,
    data_dir: &Path,
) -> Result<VaultExportResult, String> {
    if passphrase.trim().len() < 4 {
        return Err("加密保护口令至少需要 4 个字符".to_string());
    }
    let drives = collect_portable_drives(client, base_url, token).await?;
    let (video_cookies_raw, video_cookie_count, video_cookie_sites) =
        match crate::video_ingest::read_video_cookies_for_sync(data_dir) {
            Some((raw, cnt, sites)) => (Some(raw), cnt, sites),
            None => (None, 0, Vec::new()),
        };

    let baidu_cookie_raw = crate::baidu_transfer::export_baidu_cookie_for_sync(data_dir);

    if drives.is_empty() && video_cookies_raw.is_none() && baidu_cookie_raw.is_none() {
        return Err("当前没有已挂载的网盘或登录凭证可供导出".to_string());
    }

    let cfg_path = data_dir.join("cloudglass_config.json");
    let synced_preferences = if cfg_path.is_file() {
        let cfg = CloudGlassConfig::load_or_create(&cfg_path);
        Some(SyncedAppPreferences::from_config(&cfg))
    } else {
        None
    };

    let payload = SyncVaultPayload {
        version: 2,
        exported_at: Utc::now().to_rfc3339(),
        source_os: std::env::consts::OS.to_string(),
        drives,
        video_cookies_raw,
        baidu_cookie_raw,
        synced_preferences,
        sync_root: None,
        computer_access: None,
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let encrypted_blob = encrypt_vault_v2_with_raw_key(&payload, &key)?;

    let out_path = data_dir.join(GDRIVE_BACKUP_FILE);
    let tmp_path = data_dir.join(format!("{GDRIVE_BACKUP_FILE}.tmp"));
    std::fs::write(&tmp_path, &encrypted_blob)
        .map_err(|e| format!("写入本地加密备份临时文件失败: {e}"))?;
    if out_path.exists() {
        let _ = std::fs::remove_file(&out_path);
    }
    std::fs::rename(&tmp_path, &out_path)
        .map_err(|e| format!("保存本地加密备份文件失败: {e}"))?;

    Ok(VaultExportResult {
        encrypted_blob,
        saved_path: out_path.to_string_lossy().to_string(),
        drives_count: payload.drives.len(),
        video_cookie_count,
        video_cookie_sites,
    })
}

/// 使用自定义口令解密密文串（或读取本地 `cloudglass_drives.cgvault`）并恢复网盘
pub async fn import_passphrase_vault(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    encrypted_blob_or_empty: &str,
    passphrase: &str,
    data_dir: &Path,
) -> Result<SyncImportReport, String> {
    if passphrase.trim().is_empty() {
        return Err("请输入备份加密口令".to_string());
    }
    let blob = if encrypted_blob_or_empty.trim().is_empty() {
        let primary_file = data_dir.join(GDRIVE_BACKUP_FILE);
        let legacy_file = data_dir.join(LEGACY_GDRIVE_BACKUP_FILE);
        let local_file = if primary_file.is_file() {
            primary_file
        } else if legacy_file.is_file() {
            legacy_file
        } else {
            primary_file
        };
        std::fs::read_to_string(&local_file).map_err(|_| {
            format!(
                "未传入加密备份内容且本地不存在 {}",
                local_file.to_string_lossy()
            )
        })?
    } else {
        encrypted_blob_or_empty.trim().to_string()
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let vault = decrypt_vault_with_raw_key(&blob, &key)?;
    apply_vault_to_openlist(client, base_url, token, vault).await
}

pub async fn import_passphrase_vault_adaptive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    encrypted_blob_or_empty: &str,
    passphrase: &str,
    data_dir: &Path,
    gdrive_reachable: bool,
) -> Result<SyncImportReport, String> {
    if passphrase.trim().is_empty() {
        return Err("请输入备份加密口令".to_string());
    }
    let blob = if encrypted_blob_or_empty.trim().is_empty() {
        let primary_file = data_dir.join(GDRIVE_BACKUP_FILE);
        let legacy_file = data_dir.join(LEGACY_GDRIVE_BACKUP_FILE);
        let local_file = if primary_file.is_file() {
            primary_file
        } else if legacy_file.is_file() {
            legacy_file
        } else {
            primary_file
        };
        std::fs::read_to_string(&local_file).map_err(|_| {
            format!(
                "未传入加密备份内容且本地不存在 {}",
                local_file.to_string_lossy()
            )
        })?
    } else {
        encrypted_blob_or_empty.trim().to_string()
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let vault = decrypt_vault_with_raw_key(&blob, &key)?;
    apply_vault_to_openlist_adaptive(
        client,
        base_url,
        token,
        vault,
        Some(data_dir),
        gdrive_reachable,
    )
    .await
}

fn normalize_cloud_backup_dir(target_cloud_dir: Option<&str>) -> String {
    let raw = target_cloud_dir.unwrap_or(GDRIVE_BACKUP_DIR).trim();
    if raw.is_empty() {
        return GDRIVE_BACKUP_DIR.to_string();
    }
    let cleaned = crate::fs_ops::normalize_cloud_path(raw);
    if cleaned == "/" {
        return GDRIVE_BACKUP_DIR.to_string();
    }
    // 若用户只传了盘符根（如 `/aliyun` 或 `/quark`），自动落入其下 `PureCloudBackup` 目录
    let seg_count = cleaned.split('/').filter(|s| !s.is_empty()).count();
    if seg_count == 1 {
        format!("{cleaned}/PureCloudBackup")
    } else {
        cleaned
    }
}

/// 一键将当前所有网盘凭证（及可选本地视频 Cookie、偏好）经 AES-256-GCM 加密后备份至任意指定云盘目录
pub async fn backup_vault_to_cloud_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    passphrase: &str,
    target_cloud_dir: Option<&str>,
) -> Result<String, String> {
    backup_vault_to_cloud_drive_full(client, base_url, token, passphrase, target_cloud_dir, None)
        .await
}

pub async fn backup_vault_to_cloud_drive_full(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    passphrase: &str,
    target_cloud_dir: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<String, String> {
    if passphrase.trim().len() < 4 {
        return Err("云端备份加密口令至少需要 4 个字符".to_string());
    }

    let backup_dir = normalize_cloud_backup_dir(target_cloud_dir);
    let root_mount = backup_dir
        .split('/')
        .filter(|s| !s.is_empty())
        .next()
        .map(|seg| format!("/{seg}"))
        .unwrap_or_else(|| "/gdrive".to_string());

    let drives = list_mounted_drives(client, base_url, token).await?;
    let target_ready = drives
        .iter()
        .any(|d| d.mount_path.eq_ignore_ascii_case(&root_mount) && !d.disabled);
    if !target_ready {
        return Err(format!(
            "目标网盘 {root_mount} 尚未挂载或处于停用状态，请先挂载/启用后再执行云端备份"
        ));
    }

    let portable = collect_portable_drives(client, base_url, token).await?;
    let video_cookies_raw = data_dir
        .and_then(crate::video_ingest::read_video_cookies_for_sync)
        .map(|(raw, _, _)| raw);
    let baidu_cookie_raw = data_dir.and_then(crate::baidu_transfer::export_baidu_cookie_for_sync);
    let synced_preferences = data_dir.and_then(|dir| {
        let cfg_file = dir.join("cloudglass_config.json");
        if cfg_file.is_file() {
            let cfg = CloudGlassConfig::load_or_create(&cfg_file);
            Some(SyncedAppPreferences::from_config(&cfg))
        } else {
            None
        }
    });

    if portable.is_empty() && video_cookies_raw.is_none() && baidu_cookie_raw.is_none() {
        return Err("当前没有可备份的网盘配置或登录凭证".to_string());
    }

    let payload = SyncVaultPayload {
        version: 2,
        exported_at: Utc::now().to_rfc3339(),
        source_os: std::env::consts::OS.to_string(),
        drives: portable,
        video_cookies_raw,
        baidu_cookie_raw,
        synced_preferences,
        sync_root: None,
        computer_access: None,
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let encrypted_blob = encrypt_vault_v2_with_raw_key(&payload, &key)?;

    let _ = make_directory(client, base_url, token, &backup_dir).await;
    upload_bytes_to_cloud(
        client,
        base_url,
        token,
        &backup_dir,
        GDRIVE_BACKUP_FILE,
        encrypted_blob.into_bytes(),
    )
    .await?;

    Ok(format!("{backup_dir}/{GDRIVE_BACKUP_FILE}"))
}

/// 从任意指定云端目录拉取 `cloudglass_drives.cgvault` 并使用口令解密恢复全部网盘
pub async fn restore_vault_from_cloud_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    passphrase: &str,
    source_cloud_dir: Option<&str>,
) -> Result<SyncImportReport, String> {
    restore_vault_from_cloud_drive_adaptive(
        client,
        base_url,
        token,
        passphrase,
        source_cloud_dir,
        None,
        true,
    )
    .await
}

pub async fn restore_vault_from_cloud_drive_adaptive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    passphrase: &str,
    source_cloud_dir: Option<&str>,
    data_dir: Option<&Path>,
    gdrive_reachable: bool,
) -> Result<SyncImportReport, String> {
    if passphrase.trim().is_empty() {
        return Err("请输入云端备份的解密口令".to_string());
    }

    let backup_dir = normalize_cloud_backup_dir(source_cloud_dir);
    let mut candidate_files = vec![
        format!("{backup_dir}/{GDRIVE_BACKUP_FILE}"),
        format!("{backup_dir}/{LEGACY_GDRIVE_BACKUP_FILE}"),
    ];
    if let Some(prefix) = backup_dir.strip_suffix("/PureCloudBackup") {
        let legacy_dir = format!("{prefix}/CloudGlassBackup");
        candidate_files.push(format!("{legacy_dir}/{GDRIVE_BACKUP_FILE}"));
        candidate_files.push(format!("{legacy_dir}/{LEGACY_GDRIVE_BACKUP_FILE}"));
    }

    let mut encrypted_blob = None;
    let mut last_err = String::new();
    for candidate in &candidate_files {
        match read_text_preview(client, base_url, token, candidate).await {
            Ok(text) => {
                encrypted_blob = Some(text);
                break;
            }
            Err(err) => {
                if last_err.is_empty() {
                    last_err = format!("读取云端加密备份 ({candidate}) 失败: {err}");
                }
            }
        }
    }
    let encrypted_blob = encrypted_blob.ok_or(last_err)?;

    let key = derive_key_from_passphrase(passphrase.trim());
    let vault = decrypt_vault_with_raw_key(encrypted_blob.trim(), &key)?;
    apply_vault_to_openlist_adaptive(client, base_url, token, vault, data_dir, gdrive_reachable)
        .await
}

// ============================================================================
// 底层密码学与真实局域网 IP 探测工具函数
// ============================================================================

pub fn derive_key_from_passphrase(passphrase: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"CloudGlass-AES256GCM-Vault-v1:");
    hasher.update(passphrase.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// 旧版未压缩 `CGVAULT1.` 加密（保留兼容外部调用与回归测试）
pub fn encrypt_vault_with_raw_key(
    payload: &SyncVaultPayload,
    key_bytes: &[u8; 32],
) -> Result<String, String> {
    let plain_json =
        serde_json::to_vec(payload).map_err(|e| format!("序列化网盘配置失败: {e}"))?;
    encrypt_bytes_with_prefix(VAULT_PREFIX_V1, &plain_json, key_bytes)
}

/// 新版 Deflate 压缩 `CGV2.` 加密（相比 v1 显著缩短密文长度，更适合跨端粘贴）
pub fn encrypt_vault_v2_with_raw_key(
    payload: &SyncVaultPayload,
    key_bytes: &[u8; 32],
) -> Result<String, String> {
    encrypt_bytes_with_prefix(VAULT_PREFIX_V2, &compress_vault(payload)?, key_bytes)
}

fn compress_vault(payload: &SyncVaultPayload) -> Result<Vec<u8>, String> {
    let plain_json =
        serde_json::to_vec(payload).map_err(|e| format!("序列化网盘配置失败: {e}"))?;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(&plain_json)
        .map_err(|e| format!("压缩网盘配置失败: {e}"))?;
    encoder.finish().map_err(|e| format!("完成压缩失败: {e}"))
}

fn encrypt_bytes_with_prefix(
    prefix: &str,
    plaintext: &[u8],
    key_bytes: &[u8; 32],
) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key_bytes)
        .map_err(|e| format!("初始化 AES-256-GCM 失败: {e}"))?;

    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| "AES-256-GCM 加密网盘凭证失败".to_string())?;

    let mut combined = Vec::with_capacity(12 + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(combined);
    Ok(format!("{prefix}{b64}"))
}

/// 同时兼容解密新版压缩 `CGV2.` 与旧版 `CGVAULT1.`，自动剥离复制粘贴时混入的空白符和换行。
pub fn decrypt_vault_with_raw_key(
    blob: &str,
    key_bytes: &[u8; 32],
) -> Result<SyncVaultPayload, String> {
    if blob.len() > lan_pairing::MAX_VAULT_BYTES {
        return Err("同步载荷超过大小上限".into());
    }
    let clean: String = blob.split_whitespace().collect();
    let (is_v2, b64_part) = if let Some(rest) = clean.strip_prefix(VAULT_PREFIX_V2) {
        (true, rest)
    } else if let Some(rest) = clean.strip_prefix(VAULT_PREFIX_V1) {
        (false, rest)
    } else {
        return Err("无效的加密保险箱格式（缺少 CGV2. 或 CGVAULT1. 头标识）".to_string());
    };

    let combined = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(b64_part)
        .map_err(|e| format!("加密载荷 Base64 解码失败（可能同步码未复制完整）: {e}"))?;

    if combined.len() <= 12 + 16 {
        return Err("加密载荷长度残缺，无法通过完整性检验".to_string());
    }

    let (nonce_bytes, ciphertext) = combined.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(key_bytes)
        .map_err(|e| format!("初始化解密器失败: {e}"))?;

    let decrypted_bytes = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| "AES-256-GCM 认证解密失败：同步码/口令错误或密文已被篡改".to_string())?;

    let json_bytes = if is_v2 {
        let decoder = DeflateDecoder::new(decrypted_bytes.as_slice());
        let mut out = Vec::new();
        decoder
            .take(lan_pairing::MAX_VAULT_BYTES as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("解压同步载荷失败: {e}"))?;
        if out.len() > lan_pairing::MAX_VAULT_BYTES {
            return Err("解压后的同步载荷超过大小上限".into());
        }
        out
    } else {
        decrypted_bytes
    };

    serde_json::from_slice::<SyncVaultPayload>(&json_bytes)
        .map_err(|e| format!("解析解密后的网盘配置失败: {e}"))
}

/// 判断是否为 TUN/Fake-IP 代理虚拟地址（如 Clash/Mihomo/NexGen/Sing-box 使用的 `198.18.0.0/15`）。
pub fn is_fake_tun_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && (o[1] == 18 || o[1] == 19)
}

pub fn is_tailscale_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

/// 判断网卡名 + IPv4 是否属于不可达的虚拟/TUN/宿主机内部接口（显式保留 Tailscale）。
pub fn is_virtual_or_unusable_lan_iface(ip: Ipv4Addr, adapter_name: &str) -> bool {
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || is_fake_tun_ipv4(ip)
    {
        return true;
    }
    let lower = adapter_name.to_ascii_lowercase();
    if lower.contains("tailscale") || is_tailscale_cgnat_ipv4(ip) {
        return false;
    }
    let virtual_keywords = [
        "vethernet",
        "wsl",
        "hyper-v",
        "docker",
        "vmware",
        "virtualbox",
        "vbox",
        "loopback",
        "wintun",
        "utun",
        "tun0",
        "tun1",
        "clash",
        "mihomo",
        "sing-box",
        "nexgen",
        "meta",
        "wireguard",
        "tap-windows",
        "bluetooth",
        "蓝牙",
    ];
    virtual_keywords.iter().any(|kw| lower.contains(kw))
}

/// 从候选 `(网卡名, IPv4)` 列表中过滤虚拟/TUN 假地址并按真实局域网可达优先级排序。
pub fn rank_lan_ipv4_candidates(entries: Vec<(String, Ipv4Addr)>) -> Vec<String> {
    let mut scored: Vec<(u8, String)> = Vec::new();
    let mut seen: HashSet<Ipv4Addr> = HashSet::new();

    for (name, ip) in entries {
        if is_virtual_or_unusable_lan_iface(ip, &name) || !seen.insert(ip) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let is_physical_lan_name = lower.contains("wi-fi")
            || lower.contains("wifi")
            || lower.contains("wlan")
            || lower.contains("ethernet")
            || name.contains("无线局域网")
            || name.contains("以太网");
        let rank = if ip.is_private() && is_physical_lan_name {
            0
        } else if ip.is_private() {
            1
        } else if is_tailscale_cgnat_ipv4(ip) {
            2
        } else {
            3
        };
        scored.push((rank, ip.to_string()));
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, ip)| ip).collect()
}

/// 优先使用系统接口地址，Android 系统未返回接口列表时退回私网路由探针。
pub fn detect_lan_ipv4_candidates() -> Vec<String> {
    if crate::paths::require_regular_network("SyncVault LAN discovery").is_err() {
        return Vec::new();
    }
    let mut raw: Vec<_> = lan_pairing::ipv4_interfaces()
        .into_iter()
        .map(|(name, addr)| (name, addr.ip))
        .collect();
    if raw.is_empty() {
        for target in ["192.168.1.1:80", "172.20.10.1:80", "10.0.0.1:80"] {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
                if sock.connect(target).is_ok() {
                    if let Ok(IpAddr::V4(ip)) = sock.local_addr().map(|addr| addr.ip()) {
                        raw.push(("route".to_string(), ip));
                    }
                }
            }
        }
    }
    rank_lan_ipv4_candidates(raw)
}

/// 探测本机首选真实局域网 IPv4 地址（已彻底排除 TUN Fake-IP `198.18.0.1` 与虚拟网卡）
pub fn detect_primary_lan_ip() -> String {
    detect_lan_ipv4_candidates()
        .into_iter()
        .next()
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for b in raw.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn url_decode(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aes256_gcm_vault_roundtrip_and_tamper_reject() {
        let sample = SyncVaultPayload {
            version: 2,
            exported_at: "2026-11-11T15:00:00Z".to_string(),
            source_os: "windows".to_string(),
            drives: vec![PortableDriveRecord {
                mount_path: "/aliyun".to_string(),
                driver: "AliyundriveOpen".to_string(),
                order: 1,
                remark: "阿里云盘主盘".to_string(),
                cache_expiration: 30,
                web_proxy: false,
                webdav_policy: "302_redirect".to_string(),
                addition: r#"{"refresh_token":"secret_rt_token_123"}"#.to_string(),
                disabled: false,
                enable_sign: true,
            }],
            video_cookies_raw: Some(
                ".pornhub.com\tTRUE\t/\tTRUE\t1999999999\til\tsecret_ph_session\n.youtube.com\tTRUE\t/\tTRUE\t1999999999\tSAPISID\tsecret_yt_auth\n"
                    .to_string(),
            ),
            baidu_cookie_raw: Some("BDUSS=demo_bduss_123".to_string()),
            synced_preferences: Some(SyncedAppPreferences {
                ink_color: "#0047AB".to_string(),
                theme_mode: "dark".to_string(),
                default_conflict_policy: ConflictPolicy::Overwrite,
                auto_clear_completed: true,
                transfer_concurrency: 8,
                startup_behavior: Some(StartupBehavior::Custom),
                startup_custom_path: "/quark".to_string(),
                file_sort_by: FileSortBy::Modified,
                file_sort_order: FileSortOrder::Desc,
                default_video_quality: "best".to_string(),
                default_video_dir: "/quark/Videos".to_string(),
                hidden_drive_mounts: vec!["/baidu".to_string()],
                drive_order: vec!["/quark".to_string(), "/aliyun".to_string()],
                frontend_prefs: BTreeMap::from([
                    ("pc.reader.paper".to_string(), "warm".to_string()),
                    ("pc.reader.font".to_string(), "18".to_string()),
                ]),
            }),
            sync_root: None,
            computer_access: None,
        };

        let key = derive_key_from_passphrase("MyStrongPass#2026");
        let encrypted = encrypt_vault_with_raw_key(&sample, &key).expect("encrypt ok");
        assert!(encrypted.starts_with(VAULT_PREFIX_V1));
        assert!(!encrypted.contains("secret_rt_token_123"));
        assert!(!encrypted.contains("secret_ph_session"));

        let decrypted = decrypt_vault_with_raw_key(&encrypted, &key).expect("decrypt ok");
        assert_eq!(decrypted.drives.len(), 1);
        assert_eq!(decrypted.drives[0].mount_path, "/aliyun");
        assert!(decrypted
            .video_cookies_raw
            .as_deref()
            .unwrap_or("")
            .contains("secret_ph_session"));
        let prefs = decrypted.synced_preferences.expect("synced prefs present");
        assert_eq!(prefs.transfer_concurrency, 8);
        assert_eq!(prefs.default_conflict_policy, ConflictPolicy::Overwrite);
        assert!(prefs.auto_clear_completed);

        // 验证新版 CGV2 压缩格式比 v1 更短、且自动清洗换行后可正确解密
        let encrypted_v2 = encrypt_vault_v2_with_raw_key(&sample, &key).expect("encrypt v2 ok");
        assert!(encrypted_v2.starts_with(VAULT_PREFIX_V2));
        assert!(encrypted_v2.len() < encrypted.len());
        let with_newlines = format!("{}\n  {}", &encrypted_v2[..24], &encrypted_v2[24..]);
        let decrypted_v2 = decrypt_vault_with_raw_key(&with_newlines, &key).expect("decrypt v2 ok");
        assert_eq!(decrypted_v2.drives.len(), 1);
        assert_eq!(decrypted_v2.drives[0].mount_path, "/aliyun");

        // 验证旧版 v1 JSON（无 video_cookies_raw 与 synced_preferences 字段）依然 100% 向后兼容解析
        let legacy_json = r#"{"version":1,"exported_at":"2026-11-01T00:00:00Z","source_os":"windows","drives":[]}"#;
        let legacy_parsed: SyncVaultPayload =
            serde_json::from_str(legacy_json).expect("legacy v1 parse ok");
        assert!(legacy_parsed.video_cookies_raw.is_none());
        assert!(legacy_parsed.synced_preferences.is_none());

        // 验证旧版含已移除 default_save_companion_meta 字段的同步偏好 JSON 同样安全向后兼容
        let legacy_prefs_json = r#"{"default_video_quality":"720","default_save_companion_meta":true}"#;
        let legacy_prefs: SyncedAppPreferences =
            serde_json::from_str(legacy_prefs_json).expect("legacy synced prefs parse ok");
        assert_eq!(legacy_prefs.default_video_quality, "720");

        let wrong_key = derive_key_from_passphrase("WrongPassword");
        assert!(decrypt_vault_with_raw_key(&encrypted, &wrong_key).is_err());
        assert!(decrypt_vault_with_raw_key(&encrypted_v2, &wrong_key).is_err());
    }

    #[test]
    fn test_ps_bug_002_full_preferences_sync_preserves_theme_order_and_allowlists_frontend_prefs() {
        let mut src = CloudGlassConfig::default();
        src.ink_color = "#6366F1".to_string();
        src.theme_mode = "dark".to_string();
        src.startup_behavior = StartupBehavior::Custom;
        src.startup_custom_path = "/gdrive".to_string();
        src.drive_order = vec!["/gdrive".to_string(), "/quark".to_string(), "/aliyun".to_string()];
        src.frontend_sync_prefs.insert("pc.reader.font".to_string(), "18".to_string());
        src.frontend_sync_prefs.insert("pc.reader.model".to_string(), "gpt-5.4".to_string());
        src.frontend_sync_prefs.insert("pc.reader.paper".to_string(), "warm".to_string());
        src.frontend_sync_prefs.insert("cg_video_player_prefs_v1".to_string(), r#"{"rate":1.25}"#.to_string());
        // Disallowed or secret-like key must never cross the sync boundary.
        src.frontend_sync_prefs.insert("secret_api_key".to_string(), "sk-never".to_string());

        let exported = SyncedAppPreferences::from_config(&src);
        assert_eq!(exported.theme_mode, "dark");
        assert_eq!(exported.drive_order, vec!["/gdrive", "/quark", "/aliyun"]);
        assert_eq!(exported.startup_behavior, Some(StartupBehavior::Custom));
        assert_eq!(exported.startup_custom_path, "/gdrive");
        assert_eq!(exported.frontend_prefs.get("pc.reader.font").map(String::as_str), Some("18"));
        assert!(!exported.frontend_prefs.contains_key("pc.reader.model"));
        assert!(!exported.frontend_prefs.contains_key("secret_api_key"));

        let mut dst = CloudGlassConfig::default();
        dst.drive_order = vec!["/aliyun".to_string()];
        exported.apply_to_config(&mut dst);
        assert_eq!(dst.ink_color, "#6366F1");
        assert_eq!(dst.theme_mode, "dark");
        assert_eq!(dst.drive_order, vec!["/gdrive", "/quark", "/aliyun"]);
        assert_eq!(dst.startup_behavior, StartupBehavior::Custom);
        assert_eq!(dst.startup_custom_path, "/gdrive");
        assert_eq!(dst.frontend_sync_prefs.get("pc.reader.paper").map(String::as_str), Some("warm"));
        assert!(!dst.frontend_sync_prefs.contains_key("secret_api_key"));
    }

    #[test]
    fn test_pc_bug_033_purecloud_brand_sync_and_legacy_backup_compat() {
        assert_eq!(GDRIVE_BACKUP_DIR, "/gdrive/PureCloudBackup");
        assert_eq!(GDRIVE_BACKUP_FILE, "purecloud_drives.cgvault");
        assert_eq!(normalize_cloud_backup_dir(None), "/gdrive/PureCloudBackup");
        assert_eq!(
            normalize_cloud_backup_dir(Some("/aliyun")),
            "/aliyun/PureCloudBackup"
        );
        assert_eq!(
            normalize_cloud_backup_dir(Some("/quark/CustomDir")),
            "/quark/CustomDir"
        );
        assert!(parse_short_sync_input("purecloud://sync?u=http://127.0.0.1:1/cg-sync/t&k=abc").is_none());
        assert!(parse_short_sync_input("cloudglass://sync?u=http://127.0.0.1:1/cg-sync/t&k=abc").is_none());
        assert_eq!(
            parse_short_sync_input("482-916"),
            Some(("482916".to_string(), None))
        );
    }
}

#[cfg(test)]
mod sandbox_pairing_tests {
    use super::sandbox_pairing_url;

    #[test]
    fn sandbox_qr_target_is_a_dedicated_nonreserved_ipv4_loopback_path() {
        let approved = "http://127.0.0.1:18245/cg-sync/fixture";
        assert_eq!(sandbox_pairing_url(approved).unwrap().as_str(), approved);
        for rejected in [
            "http://127.0.0.1:45244/cg-sync/fixture",
            "http://127.0.0.1:5246/cg-sync/fixture",
            "http://0.0.0.0:18245/cg-sync/fixture",
            "http://[::]:18245/cg-sync/fixture",
            "http://[::ffff:127.0.0.1]:18245/cg-sync/fixture",
            "http://localhost:18245/cg-sync/fixture",
            "http://127.0.0.1:18245/other",
            "http://127.0.0.1:18245/cg-sync/fixture?other=1",
            "http://127.0.0.1:18245/cg-sync/fixture#other",
        ] {
            assert!(sandbox_pairing_url(rejected).is_err(), "{rejected}");
        }
    }
}
