use crate::config::{
    sanitize_hex_color, sanitize_hidden_mounts, sanitize_pref_cloud_path, sanitize_video_quality,
    CloudGlassConfig, ConflictPolicy, FileSortBy, FileSortOrder,
};
use crate::fs_ops::{make_directory, read_text_preview, upload_bytes_to_cloud};
use crate::storage::{list_mounted_drives, CloudDriveKind, MountedDriveSummary};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use chrono::Utc;
use rand::{distributions::Alphanumeric, Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::UdpSocket;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

const VAULT_PREFIX: &str = "CGVAULT1.";
const GDRIVE_BACKUP_DIR: &str = "/gdrive/CloudGlassBackup";
const GDRIVE_BACKUP_FILE: &str = "cloudglass_drives.cgvault";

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
    pub default_conflict_policy: ConflictPolicy,
    #[serde(default)]
    pub auto_clear_completed: bool,
    #[serde(default = "default_synced_concurrency")]
    pub transfer_concurrency: usize,
    #[serde(default)]
    pub file_sort_by: FileSortBy,
    #[serde(default)]
    pub file_sort_order: FileSortOrder,
    #[serde(default = "crate::config::default_video_quality")]
    pub default_video_quality: String,
    #[serde(default)]
    pub default_video_dir: String,
    #[serde(default)]
    pub default_save_companion_meta: bool,
    #[serde(default)]
    pub hidden_drive_mounts: Vec<String>,
}

fn default_synced_concurrency() -> usize {
    3
}

impl SyncedAppPreferences {
    pub fn from_config(cfg: &CloudGlassConfig) -> Self {
        Self {
            ink_color: sanitize_hex_color(&cfg.ink_color),
            default_conflict_policy: cfg.default_conflict_policy,
            auto_clear_completed: cfg.auto_clear_completed,
            transfer_concurrency: cfg.transfer_concurrency.clamp(1, 8),
            file_sort_by: cfg.file_sort_by,
            file_sort_order: cfg.file_sort_order,
            default_video_quality: sanitize_video_quality(&cfg.default_video_quality),
            default_video_dir: sanitize_pref_cloud_path(&cfg.default_video_dir, true),
            default_save_companion_meta: cfg.default_save_companion_meta,
            hidden_drive_mounts: sanitize_hidden_mounts(&cfg.hidden_drive_mounts),
        }
    }

    pub fn apply_to_config(&self, cfg: &mut CloudGlassConfig) {
        cfg.ink_color = sanitize_hex_color(&self.ink_color);
        cfg.default_conflict_policy = self.default_conflict_policy;
        cfg.auto_clear_completed = self.auto_clear_completed;
        cfg.transfer_concurrency = self.transfer_concurrency.clamp(1, 8);
        cfg.file_sort_by = self.file_sort_by;
        cfg.file_sort_order = self.file_sort_order;
        cfg.default_video_quality = sanitize_video_quality(&self.default_video_quality);
        cfg.default_video_dir = sanitize_pref_cloud_path(&self.default_video_dir, true);
        cfg.default_save_companion_meta = self.default_save_companion_meta;
        cfg.hidden_drive_mounts = sanitize_hidden_mounts(&self.hidden_drive_mounts);
    }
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanSyncSessionInfo {
    pub active: bool,
    pub qr_text: String,
    pub lan_url: String,
    pub lan_ip: String,
    pub port: u16,
    pub drives_count: usize,
    pub drive_names: Vec<String>,
    pub video_cookie_count: usize,
    pub video_cookie_sites: Vec<String>,
    pub includes_preferences: bool,
    pub expires_in_secs: u64,
    pub pulled_count: usize,
    /// 当不在同一 Wi-Fi 时可复制使用的离线加密串（含会话密钥后缀）
    pub offline_code: String,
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
}

#[derive(Default)]
pub struct SyncCoordinator {
    active_server: Option<ActiveLanServer>,
}

impl SyncCoordinator {
    pub fn new() -> Self {
        Self {
            active_server: None,
        }
    }

    pub fn stop_session(&mut self) {
        if let Some(srv) = self.active_server.take() {
            let _ = srv.stop_tx.send(true);
        }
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

    /// 启动局域网限时 AES-256-GCM 扫码同步服务（默认有效期 300 秒，全量涵盖三大网盘 + 视频登录 Cookie + 跨端偏好）
    pub async fn start_lan_qr_session(
        &mut self,
        client: &reqwest::Client,
        base_url: &str,
        token: &str,
        override_host: Option<&str>,
    ) -> Result<LanSyncSessionInfo, String> {
        self.start_lan_qr_session_full(client, base_url, token, override_host, None, None)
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
        self.stop_session();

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
        let payload = SyncVaultPayload {
            version: 2,
            exported_at: Utc::now().to_rfc3339(),
            source_os: std::env::consts::OS.to_string(),
            drives,
            video_cookies_raw,
            baidu_cookie_raw,
            synced_preferences,
        };

        // 生成一次性 256-bit 随机密钥
        let mut session_key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut session_key);
        let key_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(session_key);

        let encrypted_blob = encrypt_vault_with_raw_key(&payload, &session_key)?;

        let ticket: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(20)
            .map(char::from)
            .collect();

        let listener = TcpListener::bind("0.0.0.0:0")
            .await
            .map_err(|e| format!("绑定局域网同步端口失败: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("读取监听端口失败: {e}"))?
            .port();

        let lan_ip = override_host
            .map(|s| s.to_string())
            .unwrap_or_else(detect_primary_lan_ip);
        let req_path = format!("/cg-sync/{ticket}");
        let lan_url = format!("http://{lan_ip}:{port}{req_path}");
        let qr_text = format!("cloudglass://sync?u={}&k={}", url_encode(&lan_url), key_b64);
        let offline_code = format!("{encrypted_blob}#k={key_b64}");

        let ttl = Duration::from_secs(300);
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let pulled_count = Arc::new(AtomicUsize::new(0));
        let pulled_clone = pulled_count.clone();
        let blob_for_srv = Arc::new(encrypted_blob);

        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + ttl;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        break;
                    }
                    accept_res = listener.accept() => {
                        let Ok((mut stream, _peer)) = accept_res else {
                            continue;
                        };
                        let expected_path = req_path.clone();
                        let cipher_body = blob_for_srv.clone();
                        let counter = pulled_clone.clone();

                        tokio::spawn(async move {
                            let mut buf = [0u8; 2048];
                            let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
                                Ok(Ok(n)) if n > 0 => n,
                                _ => return,
                            };
                            let req_head = String::from_utf8_lossy(&buf[..n]);
                            let first_line = req_head.lines().next().unwrap_or("");
                            let matched = first_line.starts_with(&format!("GET {expected_path} "))
                                || first_line.starts_with(&format!("GET {expected_path}?"));

                            if matched {
                                counter.fetch_add(1, Ordering::Relaxed);
                                let body_bytes = cipher_body.as_bytes();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body_bytes.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                                let _ = stream.write_all(body_bytes).await;
                            } else {
                                let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found";
                                let _ = stream.write_all(not_found).await;
                            }
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });

        let info = LanSyncSessionInfo {
            active: true,
            qr_text,
            lan_url,
            lan_ip,
            port,
            drives_count: payload.drives.len(),
            drive_names,
            video_cookie_count,
            video_cookie_sites,
            includes_preferences,
            expires_in_secs: ttl.as_secs(),
            pulled_count: 0,
            offline_code,
        };

        self.active_server = Some(ActiveLanServer {
            stop_tx,
            started_at: Instant::now(),
            ttl,
            pulled_count,
            base_info: info.clone(),
        });

        Ok(info)
    }
}

// ============================================================================
// 加密导出、扫码/口令解密与批量幂等导入实现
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
        // Android 端安全防护：若导入记录包含 PC 本地磁盘 Local 驱动路径（如 Windows 盘符），在安卓端自动跳过以免报错
        #[cfg(target_os = "android")]
        if rec.driver.eq_ignore_ascii_case("Local") && rec.addition.contains(":\\") {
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
        // 注：即使 Google Drive 当前在未开 VPN 时连接超时，OpenList 仍会将配置写入数据库并返回状态提示，200 或已创建即成功
        if code != 200 {
            // 检查是否其实已经入库（例如挂载探测超时返回 500 但记录已保存）
            let after = list_mounted_drives(client, base_url, token).await.unwrap_or_default();
            let saved = after
                .iter()
                .any(|d| d.mount_path.eq_ignore_ascii_case(&rec.mount_path));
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
        source_os: vault.source_os,
        exported_at: vault.exported_at,
    })
}

/// 从扫码文本（`cloudglass://sync?u=...&k=...`）或离线同步串（`CGVAULT1....#k=...`）一键解密并恢复网盘
pub async fn import_from_sync_code(
    openlist_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    raw_code: &str,
) -> Result<SyncImportReport, String> {
    let trimmed = raw_code.trim();
    if trimmed.is_empty() {
        return Err("同步码不能为空".to_string());
    }

    let (encrypted_blob, key_b64) = if trimmed.starts_with("cloudglass://sync?") {
        let query = &trimmed["cloudglass://sync?".len()..];
        let mut target_url = String::new();
        let mut k = String::new();
        for pair in query.split('&') {
            if let Some((name, val)) = pair.split_once('=') {
                match name {
                    "u" => target_url = url_decode(val),
                    "k" => k = url_decode(val),
                    _ => {}
                }
            }
        }
        if target_url.is_empty() || k.is_empty() {
            return Err("同步二维码缺少局域网地址或会话密钥参数".to_string());
        }

        let lan_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|e| format!("初始化局域网客户端失败: {e}"))?;

        let resp = lan_http
            .get(&target_url)
            .send()
            .await
            .map_err(|e| format!("连接电脑端局域网同步地址 ({target_url}) 失败，请确认手机与电脑处于同一 Wi-Fi 或改用复制离线同步串: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!(
                "电脑端同步会话已过期或无效 (HTTP {})，请重新生成二维码",
                resp.status()
            ));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| format!("读取加密同步载荷失败: {e}"))?;
        (body.trim().to_string(), k)
    } else if let Some((cipher_part, key_part)) = trimmed.split_once("#k=") {
        (cipher_part.trim().to_string(), key_part.trim().to_string())
    } else {
        return Err("无法识别的同步码格式（需为 cloudglass://sync?... 二维码或带 #k= 的离线同步串；若为口令备份请使用下方口令恢复）".to_string());
    };

    let raw_key_vec = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(key_b64.trim())
        .map_err(|e| format!("解码会话密钥失败: {e}"))?;
    let raw_key: [u8; 32] = raw_key_vec
        .try_into()
        .map_err(|_| "会话密钥长度非法（必须为 256-bit）".to_string())?;

    let vault = decrypt_vault_with_raw_key(&encrypted_blob, &raw_key)?;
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
    let trimmed = raw_code.trim();
    if trimmed.is_empty() {
        return Err("同步码不能为空".to_string());
    }

    let (encrypted_blob, key_b64) = if trimmed.starts_with("cloudglass://sync?") {
        let query = &trimmed["cloudglass://sync?".len()..];
        let mut target_url = String::new();
        let mut k = String::new();
        for pair in query.split('&') {
            if let Some((name, val)) = pair.split_once('=') {
                match name {
                    "u" => target_url = url_decode(val),
                    "k" => k = url_decode(val),
                    _ => {}
                }
            }
        }
        if target_url.is_empty() || k.is_empty() {
            return Err("同步二维码缺少局域网地址或会话密钥参数".to_string());
        }

        let lan_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|e| format!("初始化局域网客户端失败: {e}"))?;

        let resp = lan_http
            .get(&target_url)
            .send()
            .await
            .map_err(|e| format!("连接电脑端局域网同步地址 ({target_url}) 失败，请确认手机与电脑处于同一 Wi-Fi 或改用复制离线同步串: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!(
                "电脑端同步会话已过期或无效 (HTTP {})，请重新生成二维码",
                resp.status()
            ));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| format!("读取加密同步载荷失败: {e}"))?;
        (body.trim().to_string(), k)
    } else if let Some((cipher_part, key_part)) = trimmed.split_once("#k=") {
        (cipher_part.trim().to_string(), key_part.trim().to_string())
    } else {
        return Err("无法识别的同步码格式（需为 cloudglass://sync?... 二维码或带 #k= 的离线同步串；若为口令备份请使用下方口令恢复）".to_string());
    };

    let raw_key_vec = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(key_b64.trim())
        .map_err(|e| format!("解码会话密钥失败: {e}"))?;
    let raw_key: [u8; 32] = raw_key_vec
        .try_into()
        .map_err(|_| "会话密钥长度非法（必须为 256-bit）".to_string())?;

    let vault = decrypt_vault_with_raw_key(&encrypted_blob, &raw_key)?;
    apply_vault_to_openlist_adaptive(
        openlist_client,
        base_url,
        token,
        vault,
        Some(data_dir),
        gdrive_reachable,
    )
    .await
}

/// 使用自定义口令导出加密备份文件（写入 `Release/data/cloudglass_drives.cgvault` 并返回密文串，含三大网盘 + 视频 Cookie + 偏好）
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
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let encrypted_blob = encrypt_vault_with_raw_key(&payload, &key)?;

    let out_path = data_dir.join(GDRIVE_BACKUP_FILE);
    std::fs::write(&out_path, &encrypted_blob)
        .map_err(|e| format!("保存本地加密备份文件失败: {e}"))?;

    Ok(VaultExportResult {
        encrypted_blob,
        saved_path: out_path.to_string_lossy().to_string(),
        drives_count: payload.drives.len(),
        video_cookie_count,
        video_cookie_sites,
    })
}

/// 使用自定义口令解密密文串（或读取本地 `cloudglass_drives.cgvault`）并恢复三大网盘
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
        let local_file = data_dir.join(GDRIVE_BACKUP_FILE);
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
        let local_file = data_dir.join(GDRIVE_BACKUP_FILE);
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

/// 一键将当前所有网盘凭证（及可选本地视频 Cookie、偏好）经 AES-256-GCM 加密后备份至云端（默认 `/gdrive/CloudGlassBackup/cloudglass_drives.cgvault`）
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

    let backup_dir = target_cloud_dir.unwrap_or(GDRIVE_BACKUP_DIR);
    if backup_dir.starts_with("/gdrive") {
        let drives = list_mounted_drives(client, base_url, token).await?;
        let has_gdrive = drives
            .iter()
            .any(|d| d.kind == CloudDriveKind::Gdrive && !d.disabled);
        if !has_gdrive {
            return Err("尚未挂载或启用 Google Drive (/gdrive)，请先开启 VPN 并挂载 Google Drive 后再执行云端备份".to_string());
        }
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
    };

    let key = derive_key_from_passphrase(passphrase.trim());
    let encrypted_blob = encrypt_vault_with_raw_key(&payload, &key)?;

    let _ = make_directory(client, base_url, token, backup_dir).await;
    upload_bytes_to_cloud(
        client,
        base_url,
        token,
        backup_dir,
        GDRIVE_BACKUP_FILE,
        encrypted_blob.into_bytes(),
    )
    .await?;

    Ok(format!("{backup_dir}/{GDRIVE_BACKUP_FILE}"))
}

/// 从 Google Drive（或指定云端目录）拉取 `cloudglass_drives.cgvault` 并使用口令解密恢复全部网盘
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

    let backup_dir = source_cloud_dir.unwrap_or(GDRIVE_BACKUP_DIR);
    let full_cloud_file = format!("{backup_dir}/{GDRIVE_BACKUP_FILE}");

    let encrypted_blob = read_text_preview(client, base_url, token, &full_cloud_file)
        .await
        .map_err(|e| format!("读取云端加密备份 ({full_cloud_file}) 失败: {e}"))?;

    let key = derive_key_from_passphrase(passphrase.trim());
    let vault = decrypt_vault_with_raw_key(encrypted_blob.trim(), &key)?;
    apply_vault_to_openlist_adaptive(client, base_url, token, vault, data_dir, gdrive_reachable)
        .await
}

// ============================================================================
// 底层密码学与网络工具函数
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

pub fn encrypt_vault_with_raw_key(
    payload: &SyncVaultPayload,
    key_bytes: &[u8; 32],
) -> Result<String, String> {
    let plain_json =
        serde_json::to_vec(payload).map_err(|e| format!("序列化网盘配置失败: {e}"))?;

    let cipher = Aes256Gcm::new_from_slice(key_bytes)
        .map_err(|e| format!("初始化 AES-256-GCM 失败: {e}"))?;

    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plain_json.as_ref())
        .map_err(|_| "AES-256-GCM 加密网盘凭证失败".to_string())?;

    let mut combined = Vec::with_capacity(12 + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(combined);
    Ok(format!("{VAULT_PREFIX}{b64}"))
}

pub fn decrypt_vault_with_raw_key(
    blob: &str,
    key_bytes: &[u8; 32],
) -> Result<SyncVaultPayload, String> {
    let clean = blob.trim();
    let Some(b64_part) = clean.strip_prefix(VAULT_PREFIX) else {
        return Err("无效的加密保险箱格式（缺少 CGVAULT1. 头标识）".to_string());
    };

    let combined = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(b64_part.trim())
        .map_err(|e| format!("加密载荷 Base64 解码失败: {e}"))?;

    if combined.len() <= 12 + 16 {
        return Err("加密载荷长度残缺，无法通过完整性检验".to_string());
    }

    let (nonce_bytes, ciphertext) = combined.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(key_bytes)
        .map_err(|e| format!("初始化解密器失败: {e}"))?;

    let plaintext = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| "AES-256-GCM 认证解密失败：口令错误或密文已被篡改".to_string())?;

    serde_json::from_slice::<SyncVaultPayload>(&plaintext)
        .map_err(|e| format!("解析解密后的网盘配置失败: {e}"))
}

/// 零发包探测本机主局域网 IPv4 地址
pub fn detect_primary_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        // connect 对 UDP 仅执行路由表查询，不发送任何网络流量
        if sock.connect("223.5.5.5:80").is_ok() {
            if let Ok(local_addr) = sock.local_addr() {
                let ip = local_addr.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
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
                default_conflict_policy: ConflictPolicy::Overwrite,
                auto_clear_completed: true,
                transfer_concurrency: 8,
                file_sort_by: FileSortBy::Modified,
                file_sort_order: FileSortOrder::Desc,
                default_video_quality: "best".to_string(),
                default_video_dir: "/quark/Videos".to_string(),
                default_save_companion_meta: true,
                hidden_drive_mounts: vec!["/baidu".to_string()],
            }),
        };

        let key = derive_key_from_passphrase("MyStrongPass#2026");
        let encrypted = encrypt_vault_with_raw_key(&sample, &key).expect("encrypt ok");
        assert!(encrypted.starts_with(VAULT_PREFIX));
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

        // 验证旧版 v1 JSON（无 video_cookies_raw 与 synced_preferences 字段）依然 100% 向后兼容解析
        let legacy_json = r#"{"version":1,"exported_at":"2026-11-01T00:00:00Z","source_os":"windows","drives":[]}"#;
        let legacy_parsed: SyncVaultPayload =
            serde_json::from_str(legacy_json).expect("legacy v1 parse ok");
        assert!(legacy_parsed.video_cookies_raw.is_none());
        assert!(legacy_parsed.synced_preferences.is_none());

        let wrong_key = derive_key_from_passphrase("WrongPassword");
        assert!(decrypt_vault_with_raw_key(&encrypted, &wrong_key).is_err());
    }
}
