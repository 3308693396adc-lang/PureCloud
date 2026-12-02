use rand::{distributions::Alphanumeric, Rng};
use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CloudDriveKind {
    Aliyun,
    Quark,
    Gdrive,
    Local,
    Computer,
    Baidu,
    Pan123,
    Pan115,
    Onedrive,
    Tianyi,
    Pikpak,
    Webdav,
    Other,
}

impl CloudDriveKind {
    pub fn from_driver_or_path(driver: &str, mount_path: &str) -> Self {
        let d = driver.to_ascii_lowercase();
        let p = mount_path.to_ascii_lowercase();
        if p == "/local" || p.starts_with("/local/") || d == "local" {
            Self::Local
        } else if p == "/computer" || p.starts_with("/computer/") {
            Self::Computer
        } else if d.contains("aliyun") || p.starts_with("/aliyun") {
            Self::Aliyun
        } else if d.contains("quark") || p.starts_with("/quark") {
            Self::Quark
        } else if d.contains("google") || p.starts_with("/gdrive") {
            Self::Gdrive
        } else if d.contains("baidu") || p.starts_with("/baidu") {
            Self::Baidu
        } else if d.contains("123") || p.starts_with("/123") {
            Self::Pan123
        } else if d.contains("115") || p.starts_with("/115") {
            Self::Pan115
        } else if d.contains("onedrive") || p.starts_with("/onedrive") {
            Self::Onedrive
        } else if d.contains("189") || d.contains("tianyi") || p.starts_with("/189") || p.starts_with("/tianyi") {
            Self::Tianyi
        } else if d.contains("pikpak") || p.starts_with("/pikpak") {
            Self::Pikpak
        } else if d.contains("webdav") || p.starts_with("/webdav") {
            Self::Webdav
        } else {
            Self::Other
        }
    }
}

fn default_show_on_home() -> bool {
    true
}

/// 识别 OpenList 存储 `status` 字符串是否代表 Cookie / RefreshToken 过期或鉴权失效
pub fn is_storage_auth_expired_status(status: &str, disabled: bool) -> bool {
    if disabled {
        return false;
    }
    let trimmed = status.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("work") {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "401",
        "403",
        "cookie",
        "__puus",
        "refresh_token",
        "token",
        "unauthorized",
        "unauthenticated",
        "invalid_grant",
        "expired",
        "login",
        "auth",
        "forbidden",
        "登录",
        "过期",
        "失效",
        "未授权",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// 生成面向用户的可读挂载状态说明，禁止吞掉底层真实报错
pub fn describe_storage_status(status: &str, disabled: bool) -> String {
    if disabled {
        return "已暂停".to_string();
    }
    let trimmed = status.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("work") {
        return "已连接".to_string();
    }
    if is_storage_auth_expired_status(trimmed, false) {
        return format!("登录凭证已失效或过期，请重新扫码或更新令牌（{trimmed}）");
    }
    format!("挂载异常：{trimmed}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountedDriveSummary {
    pub id: i64,
    pub mount_path: String,
    pub driver: String,
    pub kind: CloudDriveKind,
    pub remark: String,
    pub status: String,
    pub disabled: bool,
    pub order: i64,
    pub modified: String,
    #[serde(default = "default_show_on_home")]
    pub show_on_home: bool,
    #[serde(default)]
    pub auth_expired: bool,
    #[serde(default)]
    pub status_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountBaiduInput {
    pub mount_path: Option<String>,
    pub remark: Option<String>,
    pub refresh_token: Option<String>,
    pub cookie: Option<String>,
    pub root_folder_path: Option<String>,
    pub show_on_home: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountGenericDriveInput {
    pub mount_path: String,
    pub driver: String,
    pub remark: Option<String>,
    pub order: Option<i64>,
    pub web_proxy: Option<bool>,
    pub webdav_policy: Option<String>,
    pub addition: Value,
    pub show_on_home: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenListDriverField {
    pub name: String,
    pub field_type: String,
    pub default_value: String,
    pub options: String,
    pub required: bool,
    pub help: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenListDriverTemplate {
    pub driver_name: String,
    pub default_mount_path: String,
    pub label: String,
    pub fields: Vec<OpenListDriverField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountAliyunInput {
    pub mount_path: Option<String>,
    pub remark: Option<String>,
    pub refresh_token: String,
    pub drive_type: Option<String>,
    pub root_folder_id: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountQuarkInput {
    pub mount_path: Option<String>,
    pub remark: Option<String>,
    pub cookie: String,
    pub root_folder_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountGoogleDriveInput {
    pub mount_path: Option<String>,
    pub remark: Option<String>,
    pub refresh_token: String,
    pub root_folder_id: Option<String>,
    pub use_online_api: Option<bool>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarkQrStartResult {
    pub qr_token: String,
    pub qr_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarkQrPollResult {
    /// "pending" | "confirmed" | "expired"
    pub state: String,
    pub cookie: Option<String>,
    pub nickname: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleLoopbackStartResult {
    pub session_id: String,
    pub auth_url: String,
    pub redirect_uri: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleLoopbackPollResult {
    /// "pending" | "exchanging" | "completed" | "failed" | "cancelled"
    pub state: String,
    pub refresh_token: Option<String>,
    pub error: Option<String>,
    pub message: String,
}

struct GoogleLoopbackEntry {
    poll: GoogleLoopbackPollResult,
    cancel_tx: Option<oneshot::Sender<()>>,
}

fn google_loopback_store() -> &'static Mutex<HashMap<String, GoogleLoopbackEntry>> {
    static STORE: OnceLock<Mutex<HashMap<String, GoogleLoopbackEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn clean_mount_path(raw: Option<String>, default_path: &str) -> String {
    let s = raw.unwrap_or_default().trim().to_string();
    if s.is_empty() {
        return default_path.to_string();
    }
    if s.starts_with('/') {
        s
    } else {
        format!("/{s}")
    }
}

fn parse_storage_item(item: &Value) -> Option<MountedDriveSummary> {
    let id = item.get("id")?.as_i64()?;
    let mount_path = item
        .get("mount_path")
        .and_then(|v| v.as_str())
        .unwrap_or("/")
        .to_string();
    let driver = item
        .get("driver")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let remark = item
        .get("remark")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let status = item
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let disabled = item
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let order = item.get("order").and_then(|v| v.as_i64()).unwrap_or(0);
    let modified = item
        .get("modified")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let kind = CloudDriveKind::from_driver_or_path(&driver, &mount_path);

    let auth_expired = is_storage_auth_expired_status(&status, disabled);
    let status_message = describe_storage_status(&status, disabled);

    Some(MountedDriveSummary {
        id,
        mount_path,
        driver,
        kind,
        remark,
        status,
        disabled,
        order,
        modified,
        show_on_home: true,
        auth_expired,
        status_message,
    })
}

pub async fn list_mounted_drives(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<Vec<MountedDriveSummary>, String> {
    let url = format!("{base_url}/api/admin/storage/list");
    let resp = client
        .get(&url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("查询挂载列表失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析挂载列表失败: {e}"))?;

    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("读取网盘列表失败 ({code}): {msg}"));
    }

    let mut list = Vec::new();
    if let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(parsed) = parse_storage_item(item) {
                list.push(parsed);
            }
        }
    }
    list.sort_by_key(|d| d.order);
    update_cached_mount_paths(&list);
    Ok(list)
}

static CACHED_MOUNT_PATHS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();

fn mount_paths_cache() -> &'static RwLock<Vec<String>> {
    CACHED_MOUNT_PATHS.get_or_init(|| RwLock::new(Vec::new()))
}

/// 刷新进程内已缓存的 OpenList 挂载点根路径列表（规范化去重，按长度降序，供同盘最长前缀匹配使用）
pub fn update_cached_mount_paths(drives: &[MountedDriveSummary]) {
    let mut paths: Vec<String> = Vec::with_capacity(drives.len());
    for d in drives {
        let norm = crate::fs_ops::normalize_cloud_path(&d.mount_path);
        if norm != "/" && !paths.iter().any(|p| p == &norm) {
            paths.push(norm);
        }
    }
    paths.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    if let Ok(mut guard) = mount_paths_cache().write() {
        *guard = paths;
    }
}

/// 读取最近一次已缓存的 OpenList 挂载点根路径列表（非阻塞）
pub fn cached_mount_paths() -> Vec<String> {
    mount_paths_cache()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn is_openlist_missing_driver_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("no mount path for an storage is")
        || lower.contains("failed get storage driver")
}

async fn post_storage_api(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    payload: &Value,
) -> Result<(), (i64, String)> {
    let resp = client
        .post(endpoint)
        .header("Authorization", token)
        .json(payload)
        .send()
        .await
        .map_err(|e| (500, format!("调用 OpenList 存储挂载接口失败: {e}")))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| (500, format!("解析存储挂载响应失败: {e}")))?;

    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("挂载校验未通过")
            .to_string();
        return Err((code, msg));
    }
    Ok(())
}

async fn upsert_storage_record(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    mount_path: &str,
    driver: &str,
    order: i64,
    remark: &str,
    web_proxy: bool,
    webdav_policy: &str,
    addition: Value,
) -> Result<MountedDriveSummary, String> {
    upsert_storage_record_with_state(
        client,
        base_url,
        token,
        mount_path,
        driver,
        order,
        remark,
        web_proxy,
        webdav_policy,
        addition,
        true,
    )
    .await
}

/// 幂等创建或更新 OpenList 存储记录，并彻底规避 OpenList v4.x 的 `UpdateStorage` 状态机陷阱：
/// 当已存在的存储处于禁用态（如 `/computer` 冷启动待机、`/gdrive` 无 VPN 待机）或初始化失败的幽灵态时，
/// OpenList 内存 `storagesMap` 中不存在该驱动实例；若直接以 `disabled: false` 调用 `/api/admin/storage/update`，
/// OpenList 会尝试卸载不存在的内存驱动并返回 `500: failed get storage driver: no mount path for an storage is: ...`。
/// 正确安全路径为：先以 `disabled: true` 落库更新参数，再调用 `/api/admin/storage/enable` 热加载；
/// 若极端脏状态仍失败，则自动无损 `delete + create` 重建。
async fn upsert_storage_record_with_state(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    mount_path: &str,
    driver: &str,
    order: i64,
    remark: &str,
    web_proxy: bool,
    webdav_policy: &str,
    addition: Value,
    enable_after: bool,
) -> Result<MountedDriveSummary, String> {
    let existing = list_mounted_drives(client, base_url, token).await?;
    let existing_drive = existing
        .iter()
        .find(|d| d.mount_path.eq_ignore_ascii_case(mount_path))
        .cloned();

    let addition_str =
        serde_json::to_string(&addition).map_err(|e| format!("序列化驱动参数失败: {e}"))?;

    let build_payload = |id_opt: Option<i64>, disabled_flag: bool| -> Value {
        let mut payload = json!({
            "mount_path": mount_path,
            "order": order,
            "remark": remark,
            "cache_expiration": 30,
            "web_proxy": web_proxy,
            "webdav_policy": webdav_policy,
            "down_proxy_url": "",
            "disable_proxy_sign": false,
            "extract_folder": "front",
            "driver": driver,
            "addition": addition_str,
            "disabled": disabled_flag,
            "enable_sign": true,
            "disable_index": false,
            "seed_policy": "inherit"
        });
        if let Some(id) = id_opt {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("id".to_string(), json!(id));
            }
        }
        payload
    };

    let create_endpoint = format!("{base_url}/api/admin/storage/create");
    let update_endpoint = format!("{base_url}/api/admin/storage/update");

    if let Some(prev) = existing_drive {
        let id = prev.id;
        if !enable_after {
            if !prev.disabled {
                let _ = toggle_mounted_drive(client, base_url, token, id, false).await;
            }
            let payload_dis = build_payload(Some(id), true);
            if let Err((code, msg)) =
                post_storage_api(client, &update_endpoint, token, &payload_dis).await
            {
                return Err(format!("保存存储配置失败 ({code}): {msg}"));
            }
        } else {
            let needs_safe_reactivate =
                prev.disabled || !prev.status.eq_ignore_ascii_case("work");
            let mut run_safe_reactivate = needs_safe_reactivate;

            if !needs_safe_reactivate {
                let payload_active = build_payload(Some(id), false);
                match post_storage_api(client, &update_endpoint, token, &payload_active).await {
                    Ok(()) => {}
                    Err((_, msg)) if is_openlist_missing_driver_error(&msg) => {
                        run_safe_reactivate = true;
                    }
                    Err((code, msg)) => {
                        return Err(format!("挂载失败 ({code}): {msg}"));
                    }
                }
            }

            if run_safe_reactivate {
                // 步骤 1：先以 disabled=true 写回最新参数（OpenList 仅更新 DB，不查内存 storagesMap）
                let payload_dis = build_payload(Some(id), true);
                let step_result: Result<(), String> =
                    match post_storage_api(client, &update_endpoint, token, &payload_dis).await {
                        Ok(()) => {
                            // 步骤 2：调用 /api/admin/storage/enable 按最新配置热加载驱动
                            toggle_mounted_drive(client, base_url, token, id, true).await
                        }
                        Err((code, msg)) => Err(format!("挂载失败 ({code}): {msg}")),
                    };

                if let Err(first_err) = step_result {
                    if is_openlist_missing_driver_error(&first_err) {
                        // 步骤 3（极端脏记录兜底）：无损删除残留记录后重新 create
                        let _ = delete_mounted_drive(client, base_url, token, id).await;
                        let payload_new = build_payload(None, false);
                        if let Err((code, msg)) =
                            post_storage_api(client, &create_endpoint, token, &payload_new).await
                        {
                            return Err(format!("挂载失败 ({code}): {msg}"));
                        }
                    } else {
                        return Err(first_err);
                    }
                }
            }
        }
    } else {
        let payload_new = build_payload(None, !enable_after);
        if let Err((code, msg)) =
            post_storage_api(client, &create_endpoint, token, &payload_new).await
        {
            return Err(format!("挂载失败 ({code}): {msg}"));
        }
        if !enable_after {
            let created_list = list_mounted_drives(client, base_url, token).await?;
            if let Some(created) = created_list
                .iter()
                .find(|d| d.mount_path.eq_ignore_ascii_case(mount_path))
            {
                if !created.disabled {
                    let _ = toggle_mounted_drive(client, base_url, token, created.id, false).await;
                }
            }
        }
    }

    let refreshed = list_mounted_drives(client, base_url, token).await?;
    refreshed
        .into_iter()
        .find(|d| d.mount_path.eq_ignore_ascii_case(mount_path))
        .ok_or_else(|| "挂载已提交但未在存储列表中检索到目标项".to_string())
}

pub async fn mount_aliyun_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    input: MountAliyunInput,
) -> Result<MountedDriveSummary, String> {
    let rt = input.refresh_token.trim().to_string();
    if rt.is_empty() {
        return Err("阿里云盘刷新令牌 (Refresh Token) 不能为空".to_string());
    }
    let mount_path = clean_mount_path(input.mount_path, "/aliyun");
    let remark = input
        .remark
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "阿里云盘".to_string());
    let drive_type = input
        .drive_type
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "resource".to_string());
    let root_folder_id = input
        .root_folder_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "root".to_string());
    let cid = input.client_id.unwrap_or_default().trim().to_string();
    let csec = input.client_secret.unwrap_or_default().trim().to_string();
    let use_online = cid.is_empty() || csec.is_empty();

    let addition = json!({
        "drive_type": drive_type,
        "root_folder_id": root_folder_id,
        "refresh_token": rt,
        "order_by": "name",
        "order_direction": "ASC",
        "use_online_api": use_online,
        "alipan_type": "default",
        "api_url_address": "https://api.oplist.org/alicloud/renewapi",
        "client_id": cid,
        "client_secret": csec,
        "remove_way": "trash",
        "rapid_upload": false,
        "internal_upload": false,
        "livp_download_format": "jpeg",
        "callback_concurrency": 6
    });

    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "AliyundriveOpen",
        1,
        &remark,
        false,
        "302_redirect",
        addition,
    )
    .await
}

pub async fn mount_quark_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    input: MountQuarkInput,
) -> Result<MountedDriveSummary, String> {
    let clean_cookie = input
        .cookie
        .trim()
        .trim_start_matches("Cookie:")
        .trim_start_matches("cookie:")
        .replace(['\r', '\n'], "")
        .trim()
        .to_string();

    if clean_cookie.is_empty() {
        return Err("夸克网盘 Cookie 不能为空".to_string());
    }

    let mount_path = clean_mount_path(input.mount_path, "/quark");
    let remark = input
        .remark
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "夸克网盘".to_string());
    let root_folder_id = input
        .root_folder_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "0".to_string());

    let addition = json!({
        "cookie": clean_cookie,
        "root_folder_id": root_folder_id,
        "order_by": "none",
        "order_direction": "asc",
        "use_transcoding_address": false,
        "only_list_video_file": false
    });

    // 夸克下载需附带 Cookie/Referer，开启 web_proxy + native_proxy 让流媒体预览零 403 直通
    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "Quark",
        2,
        &remark,
        true,
        "native_proxy",
        addition,
    )
    .await
}

pub async fn mount_google_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    input: MountGoogleDriveInput,
) -> Result<MountedDriveSummary, String> {
    let rt = input.refresh_token.trim().to_string();
    if rt.is_empty() {
        return Err("请先完成浏览器授权获取令牌，或手动粘贴 Refresh Token".to_string());
    }

    let mount_path = clean_mount_path(input.mount_path, "/gdrive");
    let remark = input
        .remark
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Google Drive".to_string());
    let root_folder_id = input
        .root_folder_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "root".to_string());
    let cid = input.client_id.unwrap_or_default().trim().to_string();
    let csec = input.client_secret.unwrap_or_default().trim().to_string();
    let use_online = input.use_online_api.unwrap_or(false);

    if !use_online && (cid.is_empty() || csec.is_empty()) {
        return Err(
            "请同时填写 Google OAuth Client ID 与 Client Secret（用于刷新访问令牌）".to_string(),
        );
    }

    let addition = json!({
        "root_folder_id": root_folder_id,
        "refresh_token": rt,
        "order_by": "folder,name",
        "order_direction": "asc",
        "use_online_api": use_online,
        "api_url_address": "https://api.oplist.org/googleui/renewapi",
        "client_id": cid,
        "client_secret": csec,
        "chunk_size": 5,
        "disable_disk_usage": false
    });

    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "GoogleDrive",
        3,
        &remark,
        true,
        "native_proxy",
        addition,
    )
    .await
}

pub async fn delete_mounted_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    id: i64,
) -> Result<(), String> {
    let url = format!("{base_url}/api/admin/storage/delete?id={id}");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("卸载网盘请求失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析卸载响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("卸载网盘失败 ({code}): {msg}"));
    }
    Ok(())
}

pub async fn toggle_mounted_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    id: i64,
    enable: bool,
) -> Result<(), String> {
    let action = if enable { "enable" } else { "disable" };
    let url = format!("{base_url}/api/admin/storage/{action}?id={id}");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("切换网盘状态失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析状态切换响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("切换网盘状态未通过 ({code}): {msg}"));
    }
    Ok(())
}

/// 发起夸克网盘官方扫码登录（直连国内 uop.quark.cn，不经过海外代理）
pub async fn start_quark_qr_session() -> Result<QuarkQrStartResult, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36")
        .build()
        .map_err(|e| format!("初始化夸克扫码请求器失败: {e}"))?;

    let resp = client
        .get("https://uop.quark.cn/cas/ajax/getTokenForQrcodeLogin?client_id=532&v=1.2")
        .send()
        .await
        .map_err(|e| format!("连接夸克扫码服务失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析夸克二维码响应失败: {e}"))?;

    let qr_token = body
        .pointer("/data/members/token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("未获取到夸克扫码 token: {body}"))?
        .to_string();

    let qr_url = format!(
        "https://su.quark.cn/4_eMHBJ?token={qr_token}&client_id=532&ssb=weblogin&uc_param_str=&uc_biz_str=S%3Acustom%7CC%3Atitlebar_hover_2%7COPT%3AIMMERSIVE%401%7COPT%3ABACK_BTN_STYLE%400"
    );

    Ok(QuarkQrStartResult { qr_token, qr_url })
}

/// 轮询夸克扫码状态并在扫码成功后自动换取全套业务 Cookie
pub async fn poll_quark_qr_session(qr_token: &str) -> Result<QuarkQrPollResult, String> {
    let jar = Arc::new(Jar::default());
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36"),
    );
    headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));

    let client = reqwest::Client::builder()
        .no_proxy()
        .cookie_provider(jar.clone())
        .default_headers(headers)
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("构建夸克会话客户端失败: {e}"))?;

    let poll_url = format!(
        "https://uop.quark.cn/cas/ajax/getServiceTicketByQrcodeToken?client_id=532&v=1.2&token={qr_token}"
    );
    let resp = client
        .get(&poll_url)
        .send()
        .await
        .map_err(|e| format!("查询夸克扫码状态失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析夸克扫码状态失败: {e}"))?;

    let status = body.get("status").and_then(|v| v.as_i64()).unwrap_or(0);
    match status {
        2000000 => {
            let st = body
                .pointer("/data/members/service_ticket")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "扫码通过但缺少 service_ticket".to_string())?;

            let info_url = format!("https://pan.quark.cn/account/info?st={st}&lw=scan");
            let info_resp = client
                .get(&info_url)
                .send()
                .await
                .map_err(|e| format!("激活夸克账户会话失败: {e}"))?;
            let info_json: Value = info_resp.json().await.unwrap_or_else(|_| json!({}));
            let nickname = info_json
                .pointer("/data/nickname")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());

            // 触发 drive-pc 业务域下发 __puus 等完整网盘 Cookie
            let _ = client
                .get("https://drive-pc.quark.cn/1/clouddrive/config?pr=ucpro&fr=pc")
                .send()
                .await;

            let mut cookie_parts: Vec<String> = Vec::new();
            for domain in ["https://pan.quark.cn", "https://drive-pc.quark.cn"] {
                if let Ok(u) = Url::parse(domain) {
                    if let Some(hv) = jar.cookies(&u) {
                        if let Ok(s) = hv.to_str() {
                            for pair in s.split(';') {
                                let trimmed = pair.trim().to_string();
                                if !trimmed.is_empty() && !cookie_parts.contains(&trimmed) {
                                    cookie_parts.push(trimmed);
                                }
                            }
                        }
                    }
                }
            }

            if cookie_parts.is_empty() {
                return Err("已扫码但未能提取到夸克会话 Cookie，请尝试重新扫码或手动粘贴".to_string());
            }

            Ok(QuarkQrPollResult {
                state: "confirmed".to_string(),
                cookie: Some(cookie_parts.join("; ")),
                nickname,
                message: "扫码成功，已自动提取夸克网盘凭证".to_string(),
            })
        }
        50004002 => Ok(QuarkQrPollResult {
            state: "expired".to_string(),
            cookie: None,
            nickname: None,
            message: "二维码已过期，请点击刷新".to_string(),
        }),
        _ => Ok(QuarkQrPollResult {
            state: "pending".to_string(),
            cookie: None,
            nickname: None,
            message: "请使用手机夸克 App 扫码并确认登录".to_string(),
        }),
    }
}

/// 在系统默认浏览器中打开指定授权或说明链接
pub fn open_url_in_system_browser(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("仅允许打开 HTTP/HTTPS 协议地址".to_string());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("唤起系统浏览器失败: {e}"))?;
        return Ok(());
    }

    #[cfg(not(windows))]
    {
        Err("请在移动端手动复制链接至系统浏览器打开".to_string())
    }
}

/// 启动非阻塞 Google OAuth 本地 127.0.0.1 空闲端口回调监听，立即返回拼装好的 `auth_url` 供前端唤起外部浏览器
pub async fn start_google_loopback_session(
    client_id: &str,
    client_secret: &str,
    effective_proxy: Option<String>,
) -> Result<GoogleLoopbackStartResult, String> {
    let cid = client_id.trim().to_string();
    let csec = client_secret.trim().to_string();
    if cid.is_empty() || csec.is_empty() {
        return Err("请先填写您的 Google OAuth Client ID 与 Client Secret".to_string());
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("绑定本地 127.0.0.1 回调端口失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取本地回调端口失败: {e}"))?
        .port();

    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive&access_type=offline&prompt=consent",
        percent_encode_component(&cid),
        percent_encode_component(&redirect_uri)
    );

    let session_id: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();

    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();

    {
        let mut store = google_loopback_store().lock().await;
        // 清理之前挂起的旧监听任务，防止占用多余本地套接字
        for (_, old) in store.iter_mut() {
            if let Some(tx) = old.cancel_tx.take() {
                let _ = tx.send(());
            }
            if old.poll.state == "pending" {
                old.poll.state = "cancelled".to_string();
                old.poll.message = "已被新授权会话替代".to_string();
            }
        }
        store.insert(
            session_id.clone(),
            GoogleLoopbackEntry {
                poll: GoogleLoopbackPollResult {
                    state: "pending".to_string(),
                    refresh_token: None,
                    error: None,
                    message: format!("正在监听 127.0.0.1:{port} 等待外部浏览器授权回调..."),
                },
                cancel_tx: Some(cancel_tx),
            },
        );
    }

    let sid_bg = session_id.clone();
    let redir_bg = redirect_uri.clone();
    tokio::spawn(async move {
        let wait_code = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
            loop {
                let accept_res = tokio::time::timeout_at(deadline, listener.accept()).await;
                let (mut socket, _) = match accept_res {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(e)) => return Err(format!("接收本地回调连接失败: {e}")),
                    Err(_) => return Err("等待外部浏览器授权超时（5 分钟），请重试".to_string()),
                };

                let mut buf = vec![0u8; 8192];
                let n = match tokio::time::timeout(Duration::from_secs(6), socket.read(&mut buf)).await {
                    Ok(Ok(n)) if n > 0 => n,
                    _ => continue,
                };

                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let path_part = first_line.split_whitespace().nth(1).unwrap_or("");

                // 忽略移动端浏览器附带的 /favicon.ico 或预检请求，继续等待真正的 /callback
                if path_part.starts_with("/favicon") || !path_part.contains('?') {
                    let _ = socket
                        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                        .await;
                    let _ = socket.shutdown().await;
                    continue;
                }

                let parsed_url = match Url::parse(&format!("http://127.0.0.1{path_part}")) {
                    Ok(u) => u,
                    Err(_) => continue,
                };

                let err_param = parsed_url
                    .query_pairs()
                    .find(|(k, _)| k == "error")
                    .map(|(_, v)| v.to_string());
                if let Some(err_code) = err_param {
                    let fail_html = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'></head><body style='background:#F8F9FA;color:#09090B;font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:20px'><div style='max-width:360px;padding:28px;border-radius:24px;background:rgba(255,255,255,0.92);border:1px solid rgba(9,9,11,0.1);box-shadow:0 12px 32px rgba(0,0,0,0.06),inset 0 1px 0 #FFFFFF;text-align:center'><h3 style='margin:0 0 8px'>授权未完成</h3><p style='font-size:13px;color:rgba(9,9,11,0.62);margin:0'>请返回 PureCloud 重试。</p><a href='cloudglass://oauth-done' style='display:inline-block;margin-top:18px;padding:10px 22px;border-radius:999px;background:#09090B;color:#FFFFFF;text-decoration:none;font-weight:600;font-size:13px'>返回 PureCloud</a></div></body></html>";
                    let _ = socket.write_all(fail_html.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    return Err(format!("浏览器授权已取消或被拒绝 ({err_code})"));
                }

                let code = parsed_url
                    .query_pairs()
                    .find(|(k, _)| k == "code")
                    .map(|(_, v)| v.to_string());

                if let Some(auth_code) = code {
                    let ok_html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'><script>setTimeout(function(){window.location.href='cloudglass://oauth-done';},400);</script></head><body style='background:#F8F9FA;color:#09090B;font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:20px'><div style='max-width:380px;padding:30px 28px;border-radius:26px;background:rgba(255,255,255,0.94);border:1px solid rgba(9,9,11,0.1);box-shadow:0 14px 36px rgba(0,0,0,0.06),inset 0 1px 0 #FFFFFF;text-align:center'><h2 style='margin:0 0 10px;font-size:19px'>Google Drive 已授权</h2><p style='margin:0;font-size:13px;line-height:1.6;color:rgba(9,9,11,0.62)'>正在返回 PureCloud 完成连接。</p><a href='cloudglass://oauth-done' style='display:inline-block;margin-top:20px;padding:11px 26px;border-radius:999px;background:#09090B;color:#FFFFFF;text-decoration:none;font-weight:600;font-size:13px'>返回 PureCloud</a></div></body></html>";
                    let _ = socket.write_all(ok_html.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    return Ok(auth_code);
                }
            }
        };

        let code_res = tokio::select! {
            _ = &mut cancel_rx => {
                let mut store = google_loopback_store().lock().await;
                if let Some(entry) = store.get_mut(&sid_bg) {
                    entry.poll.state = "cancelled".to_string();
                    entry.poll.message = "已取消等待授权".to_string();
                }
                return;
            }
            r = wait_code => r,
        };

        let auth_code = match code_res {
            Ok(c) => c,
            Err(err_msg) => {
                let mut store = google_loopback_store().lock().await;
                if let Some(entry) = store.get_mut(&sid_bg) {
                    entry.poll.state = "failed".to_string();
                    entry.poll.error = Some(err_msg.clone());
                    entry.poll.message = err_msg;
                }
                return;
            }
        };

        {
            let mut store = google_loopback_store().lock().await;
            if let Some(entry) = store.get_mut(&sid_bg) {
                entry.poll.state = "exchanging".to_string();
                entry.poll.message = "已收到授权回调，正在向 Google 换取 Refresh Token...".to_string();
            }
        }

        let token_res = exchange_google_code_for_refresh_token(
            &auth_code,
            &cid,
            &csec,
            &redir_bg,
            effective_proxy,
        )
        .await;

        let mut store = google_loopback_store().lock().await;
        if let Some(entry) = store.get_mut(&sid_bg) {
            match token_res {
                Ok(rt) => {
                    entry.poll.state = "completed".to_string();
                    entry.poll.refresh_token = Some(rt);
                    entry.poll.error = None;
                    entry.poll.message = "成功获取 Google Drive Refresh Token".to_string();
                }
                Err(err_msg) => {
                    entry.poll.state = "failed".to_string();
                    entry.poll.error = Some(err_msg.clone());
                    entry.poll.message = err_msg;
                }
            }
        }
    });

    Ok(GoogleLoopbackStartResult {
        session_id,
        auth_url,
        redirect_uri,
        port,
    })
}

pub async fn poll_google_loopback_session(session_id: &str) -> Result<GoogleLoopbackPollResult, String> {
    let store = google_loopback_store().lock().await;
    store
        .get(session_id)
        .map(|e| e.poll.clone())
        .ok_or_else(|| "授权会话不存在或已过期，请重新点击授权按钮".to_string())
}

pub async fn cancel_google_loopback_session(session_id: &str) -> Result<(), String> {
    let mut store = google_loopback_store().lock().await;
    if let Some(entry) = store.get_mut(session_id) {
        if let Some(tx) = entry.cancel_tx.take() {
            let _ = tx.send(());
        }
        entry.poll.state = "cancelled".to_string();
        entry.poll.message = "已取消等待授权".to_string();
    }
    Ok(())
}

async fn exchange_google_code_for_refresh_token(
    auth_code: &str,
    cid: &str,
    csec: &str,
    redirect_uri: &str,
    effective_proxy: Option<String>,
) -> Result<String, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(20));
    builder = if let Some(ref px) = effective_proxy {
        match reqwest::Proxy::all(px) {
            Ok(p) => builder.proxy(p),
            Err(e) => return Err(format!("代理配置无效 ({px}): {e}")),
        }
    } else {
        builder.no_proxy()
    };

    let http = builder
        .build()
        .map_err(|e| format!("创建 OAuth 令牌请求器失败: {e}"))?;

    let token_resp = http
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("code", auth_code),
            ("client_id", cid),
            ("client_secret", csec),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| format!("向 Google 换取令牌网络请求失败（请确认手机/电脑 VPN 已开启）: {e}"))?;

    let token_json: Value = token_resp
        .json()
        .await
        .map_err(|e| format!("解析 Google Token 响应失败: {e}"))?;

    if let Some(rt) = token_json.get("refresh_token").and_then(|v| v.as_str()) {
        if !rt.trim().is_empty() {
            return Ok(rt.trim().to_string());
        }
    }

    if let Some(err_code) = token_json.get("error").and_then(|v| v.as_str()) {
        let desc = token_json
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let friendly = match err_code {
            "invalid_client" | "deleted_client" => format!(
                "OAuth 客户端凭据无效或已删除 ({err_code})，请核对 Client ID 与 Client Secret 是否填写正确。{desc}"
            ),
            "redirect_uri_mismatch" => format!(
                "回调地址不匹配 ({err_code})：请在 Google Cloud Console 创建「桌面应用 (Desktop app)」类型的 OAuth 客户端以支持 127.0.0.1 动态端口回调。{desc}"
            ),
            _ => format!("Google OAuth 错误 ({err_code}): {desc}"),
        };
        return Err(friendly);
    }

    Err(format!(
        "Google 响应中未包含 refresh_token，请在 Google 账号第三方授权管理中移除旧授权后重试: {token_json}"
    ))
}

/// 桌面端兼容一步式调用（内部复用 start + 轮询等待）
pub async fn run_google_loopback_oauth(
    client_id: &str,
    client_secret: &str,
    effective_proxy: Option<String>,
) -> Result<String, String> {
    let start = start_google_loopback_session(client_id, client_secret, effective_proxy).await?;
    open_url_in_system_browser(&start.auth_url)?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        if tokio::time::Instant::now() > deadline {
            let _ = cancel_google_loopback_session(&start.session_id).await;
            return Err("等待浏览器完成 Google 授权超时".to_string());
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        let poll = poll_google_loopback_session(&start.session_id).await?;
        match poll.state.as_str() {
            "completed" => {
                return poll
                    .refresh_token
                    .ok_or_else(|| "未能获取 refresh_token".to_string())
            }
            "failed" => {
                return Err(poll.error.unwrap_or_else(|| poll.message));
            }
            "cancelled" => {
                return Err("授权已取消".to_string());
            }
            _ => {}
        }
    }
}

pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// 挂载通用 OpenList 驱动（123云盘 / 115网盘 / OneDrive / 天翼云盘 / PikPak / WebDAV / 百度网盘 / 任意自定义驱动）
pub async fn mount_generic_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    input: MountGenericDriveInput,
) -> Result<MountedDriveSummary, String> {
    let driver = input.driver.trim();
    if driver.is_empty() {
        return Err("驱动名称 (driver) 不能为空".to_string());
    }
    let mount_path = clean_mount_path(Some(input.mount_path), "/drive");
    if mount_path == "/" {
        return Err("挂载路径不能为根目录 '/'".to_string());
    }
    let remark = input
        .remark
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| driver.to_string());
    let order = input.order.unwrap_or(10);
    let kind = CloudDriveKind::from_driver_or_path(driver, &mount_path);
    let default_proxy = matches!(
        kind,
        CloudDriveKind::Quark | CloudDriveKind::Baidu | CloudDriveKind::Pan115
    );
    let web_proxy = input.web_proxy.unwrap_or(default_proxy);
    let webdav_policy = input
        .webdav_policy
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if web_proxy {
                "native_proxy".to_string()
            } else {
                "302_redirect".to_string()
            }
        });

    let addition = if input.addition.is_object() {
        input.addition
    } else {
        json!({})
    };

    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        driver,
        order,
        &remark,
        web_proxy,
        &webdav_policy,
        addition,
    )
    .await
}

/// 查询当前 OpenList 内核支持的全部网盘驱动列表与配置字段 schema
pub async fn list_openlist_driver_templates(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<Vec<OpenListDriverTemplate>, String> {
    let url = format!("{base_url}/api/admin/driver/list");
    let resp = client
        .get(&url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("查询 OpenList 驱动模板失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析驱动模板 JSON 失败: {e}"))?;
    let Some(data_obj) = body.get("data").and_then(|v| v.as_object()) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for (driver_name, schema_val) in data_obj {
        let mut fields = Vec::new();
        if let Some(add_arr) = schema_val.get("additional").and_then(|v| v.as_array()) {
            for item in add_arr {
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                fields.push(OpenListDriverField {
                    name,
                    field_type: item
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("string")
                        .to_string(),
                    default_value: item
                        .get("default")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    options: item
                        .get("options")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    required: item
                        .get("required")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    help: item
                        .get("help")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
        let lower = driver_name.to_ascii_lowercase();
        let (label, default_mount_path) = if lower == "baidunetdisk" {
            ("百度网盘 (官方 OAuth)".to_string(), "/baidu".to_string())
        } else if lower.contains("baidu") {
            (format!("百度网盘 ({driver_name})"), "/baidu".to_string())
        } else if lower.contains("123") {
            (format!("123云盘 ({driver_name})"), "/123pan".to_string())
        } else if lower.contains("115") {
            (format!("115网盘 ({driver_name})"), "/115".to_string())
        } else if lower.contains("onedrive") {
            (format!("OneDrive ({driver_name})"), "/onedrive".to_string())
        } else if lower.contains("189") {
            (format!("天翼云盘 ({driver_name})"), "/189".to_string())
        } else if lower.contains("pikpak") {
            (format!("PikPak ({driver_name})"), "/pikpak".to_string())
        } else if lower == "webdav" {
            ("WebDAV 通用存储".to_string(), "/webdav".to_string())
        } else {
            (
                driver_name.clone(),
                format!(
                    "/{}",
                    lower
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect::<String>()
                ),
            )
        };
        out.push(OpenListDriverTemplate {
            driver_name: driver_name.clone(),
            default_mount_path,
            label,
            fields,
        });
    }
    out.sort_by(|a, b| a.driver_name.cmp(&b.driver_name));
    Ok(out)
}

/// 从 OpenList `/api/admin/driver/list` 动态匹配最合适的真实驱动名称（避免版本差异导致的名称不一致）
pub async fn resolve_openlist_driver_name(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    candidates: &[&str],
    fallback: &str,
) -> String {
    let url = format!("{base_url}/api/admin/driver/list");
    let Ok(resp) = client
        .get(&url)
        .header("Authorization", token)
        .send()
        .await
    else {
        return fallback.to_string();
    };
    let Ok(body) = resp.json::<Value>().await else {
        return fallback.to_string();
    };
    let Some(data_obj) = body.get("data").and_then(|v| v.as_object()) else {
        return fallback.to_string();
    };
    for wanted in candidates {
        if let Some((actual_key, _)) = data_obj
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(wanted))
        {
            return actual_key.clone();
        }
    }
    fallback.to_string()
}

/// 幂等创建或更新本地 Local 驱动（默认 `/local`）
pub async fn mount_local_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    root_folder_path: &str,
    custom_mount_path: Option<&str>,
    custom_remark: Option<&str>,
    order: Option<i64>,
) -> Result<MountedDriveSummary, String> {
    let clean_root = root_folder_path.trim();
    if clean_root.is_empty() {
        return Err("本地目录路径不能为空".to_string());
    }
    let mount_path = clean_mount_path(custom_mount_path.map(|s| s.to_string()), "/local");
    let remark = custom_remark
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Local 本机存储");

    let driver = resolve_openlist_driver_name(client, base_url, token, &["Local"], "Local").await;
    let addition = json!({
        "root_folder_path": clean_root,
        "thumbnail": false,
        "show_hidden": false,
        "mkdir_perm": "777",
        "recycle_bin_path": "delete permanently"
    });

    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        &driver,
        order.unwrap_or(4),
        remark,
        false,
        "native_proxy",
        addition,
    )
    .await
}

/// 规范化远程电脑访问地址：
/// - 若已包含 `http://` 或 `https://`，保留其协议与路径；
/// - 否则自动拼接 `http://{host}:{port}`（当 `protocol == "webdav"` 且未带路径时默认补 `/dav`）。
pub fn build_computer_endpoint_url(
    raw_host: &str,
    port: u16,
    protocol: &str,
) -> Result<String, String> {
    let host = raw_host.trim().trim_end_matches('/');
    if host.is_empty() {
        return Err("请先填写电脑的 Tailscale IP 或主机名（例如 100.x.x.x）".to_string());
    }
    let is_webdav = protocol.trim().eq_ignore_ascii_case("webdav");
    let effective_port = if port == 0 { 5244 } else { port };

    if host.starts_with("http://") || host.starts_with("https://") {
        if is_webdav {
            if let Ok(mut parsed) = reqwest::Url::parse(host) {
                if parsed.path() == "/" || parsed.path().is_empty() {
                    parsed.set_path("/dav");
                }
                return Ok(parsed.to_string().trim_end_matches('/').to_string());
            }
        }
        return Ok(host.to_string());
    }

    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let base = format!("http://{formatted_host}:{effective_port}");
    if is_webdav {
        Ok(format!("{base}/dav"))
    } else {
        Ok(base)
    }
}

/// 幂等挂载或更新远程电脑（Tailscale）驱动至 `/computer`
pub async fn mount_computer_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    cfg: &crate::config::ComputerRemoteConfig,
    enable_immediately: bool,
) -> Result<MountedDriveSummary, String> {
    let endpoint_url = build_computer_endpoint_url(&cfg.host, cfg.port, &cfg.protocol)?;
    let clean_root = {
        let trimmed = cfg.root_folder_path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            "/local".to_string()
        } else if trimmed.starts_with('/') {
            trimmed
        } else {
            format!("/{trimmed}")
        }
    };
    let is_webdav = cfg.protocol.trim().eq_ignore_ascii_case("webdav");

    let (driver, addition) = if is_webdav {
        let drv =
            resolve_openlist_driver_name(client, base_url, token, &["WebDav", "WebDAV"], "WebDav")
                .await;
        (
            drv,
            json!({
                "vendor": "other",
                "address": endpoint_url,
                "username": cfg.username.trim(),
                "password": cfg.password,
                "root_folder_path": clean_root,
                "tls_insecure_skip_verify": false
            }),
        )
    } else {
        // OpenList v4 内置远程驱动名称固定为 "OpenList"（缓存首查结果，省去每次连接电脑额外请求 /api/admin/driver/list）
        static CACHED_OL_REMOTE_DRIVER: OnceLock<RwLock<Option<String>>> = OnceLock::new();
        let cache = CACHED_OL_REMOTE_DRIVER.get_or_init(|| RwLock::new(None));
        let cached_drv = cache.read().ok().and_then(|g| g.clone());
        let drv = match cached_drv {
            Some(d) => d,
            None => {
                let resolved = resolve_openlist_driver_name(
                    client,
                    base_url,
                    token,
                    &["OpenList", "AList V3"],
                    "OpenList",
                )
                .await;
                if let Ok(mut w) = cache.write() {
                    *w = Some(resolved.clone());
                }
                resolved
            }
        };
        (
            drv,
            json!({
                "url": endpoint_url,
                "root_folder_path": clean_root,
                "username": cfg.username.trim(),
                "password": cfg.password,
                "token": cfg.token.trim(),
                "meta_password": "",
                "pass_ua_to_upsteam": true,
                "pass_ip_to_upsteam": false
            }),
        )
    };

    upsert_storage_record_with_state(
        client,
        base_url,
        token,
        "/computer",
        &driver,
        5,
        "Computer · 我的电脑 (Tailscale)",
        true,
        "native_proxy",
        addition,
        enable_immediately,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_missing_driver_error_matcher() {
        assert!(is_openlist_missing_driver_error(
            "failed get storage driver: no mount path for an storage is: /computer"
        ));
        assert!(is_openlist_missing_driver_error(
            "挂载失败 (500): failed get storage driver: no mount path for an storage is: /gdrive"
        ));
        assert!(!is_openlist_missing_driver_error(
            "Invalid username or password"
        ));
    }

    #[tokio::test]
    async fn test_upsert_storage_safe_reactivate_and_fallback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Clone)]
        struct MockState {
            id: i64,
            disabled: bool,
            status: String,
            fail_enable_missing_driver_once: bool,
            calls: Vec<String>,
        }

        async fn run_mock_server(state: Arc<Mutex<MockState>>) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let st = state.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16384];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                        let first_line = req_str.lines().next().unwrap_or("");
                        let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                        let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                        let body_json: Value =
                            serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));

                        let resp_json = {
                            let mut guard = st.lock().await;
                            if path.starts_with("/api/admin/storage/list") {
                                let content = if guard.id > 0 {
                                    vec![json!({
                                        "id": guard.id,
                                        "mount_path": "/computer",
                                        "driver": "OpenList",
                                        "remark": "Computer",
                                        "status": guard.status,
                                        "disabled": guard.disabled,
                                        "order": 5,
                                        "modified": ""
                                    })]
                                } else {
                                    vec![]
                                };
                                json!({ "code": 200, "message": "success", "data": { "content": content } })
                            } else if path.starts_with("/api/admin/storage/update") {
                                let req_disabled = body_json
                                    .get("disabled")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                guard.calls.push(format!("update(disabled={req_disabled})"));
                                if !req_disabled
                                    && (guard.disabled || guard.status != "work")
                                {
                                    // 精确模拟 OpenList v4.2.9 报错行为
                                    json!({
                                        "code": 500,
                                        "message": "failed get storage driver: no mount path for an storage is: /computer",
                                        "data": null
                                    })
                                } else {
                                    guard.disabled = req_disabled;
                                    if !req_disabled {
                                        guard.status = "work".to_string();
                                    }
                                    json!({ "code": 200, "message": "success", "data": null })
                                }
                            } else if path.starts_with("/api/admin/storage/enable") {
                                guard.calls.push("enable".to_string());
                                if guard.fail_enable_missing_driver_once {
                                    guard.fail_enable_missing_driver_once = false;
                                    json!({
                                        "code": 500,
                                        "message": "failed get storage driver: no mount path for an storage is: /computer",
                                        "data": null
                                    })
                                } else {
                                    guard.disabled = false;
                                    guard.status = "work".to_string();
                                    json!({ "code": 200, "message": "success", "data": null })
                                }
                            } else if path.starts_with("/api/admin/storage/delete") {
                                guard.calls.push("delete".to_string());
                                guard.id = 0;
                                json!({ "code": 200, "message": "success", "data": null })
                            } else if path.starts_with("/api/admin/storage/create") {
                                guard.calls.push("create".to_string());
                                guard.id = 99;
                                guard.disabled = false;
                                guard.status = "work".to_string();
                                json!({ "code": 200, "message": "success", "data": { "id": 99 } })
                            } else {
                                json!({ "code": 404, "message": "not found" })
                            }
                        };

                        let body_bytes = serde_json::to_vec(&resp_json).unwrap();
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body_bytes.len()
                        );
                        let _ = sock.write_all(http.as_bytes()).await;
                        let _ = sock.write_all(&body_bytes).await;
                    });
                }
            });
            format!("http://{}", addr)
        }

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 场景 1：冷启动待机 (disabled=true) -> 必须先 update(disabled=true) 再 enable
        let st1 = Arc::new(Mutex::new(MockState {
            id: 7,
            disabled: true,
            status: "懒加载待机 · 点击连接电脑".to_string(),
            fail_enable_missing_driver_once: false,
            calls: vec![],
        }));
        let base1 = run_mock_server(st1.clone()).await;
        let res1 = upsert_storage_record_with_state(
            &client,
            &base1,
            "tk",
            "/computer",
            "OpenList",
            5,
            "Computer",
            true,
            "native_proxy",
            json!({"url": "http://127.0.0.1:5247"}),
            true,
        )
        .await
        .expect("standby storage should reactivate cleanly");
        assert!(!res1.disabled);
        assert_eq!(res1.status, "work");
        assert_eq!(
            st1.lock().await.calls,
            vec!["update(disabled=true)", "enable"]
        );

        // 场景 2：失败幽灵态 (disabled=false, status=err) -> 同样必须先 update(disabled=true) 再 enable
        let st2 = Arc::new(Mutex::new(MockState {
            id: 8,
            disabled: false,
            status: "dial tcp refused".to_string(),
            fail_enable_missing_driver_once: false,
            calls: vec![],
        }));
        let base2 = run_mock_server(st2.clone()).await;
        let res2 = upsert_storage_record_with_state(
            &client,
            &base2,
            "tk",
            "/computer",
            "OpenList",
            5,
            "Computer",
            true,
            "native_proxy",
            json!({"url": "http://127.0.0.1:5247"}),
            true,
        )
        .await
        .expect("ghost storage should reactivate cleanly");
        assert!(!res2.disabled);
        assert_eq!(res2.status, "work");
        assert_eq!(
            st2.lock().await.calls,
            vec!["update(disabled=true)", "enable"]
        );

        // 场景 3：极端脏状态连 enable 都报 missing driver -> 自动 delete + create 无损重建
        let st3 = Arc::new(Mutex::new(MockState {
            id: 9,
            disabled: true,
            status: "broken".to_string(),
            fail_enable_missing_driver_once: true,
            calls: vec![],
        }));
        let base3 = run_mock_server(st3.clone()).await;
        let res3 = upsert_storage_record_with_state(
            &client,
            &base3,
            "tk",
            "/computer",
            "OpenList",
            5,
            "Computer",
            true,
            "native_proxy",
            json!({"url": "http://127.0.0.1:5247"}),
            true,
        )
        .await
        .expect("corrupted storage should rebuild cleanly");
        assert_eq!(res3.id, 99);
        assert!(!res3.disabled);
        assert_eq!(res3.status, "work");
        assert_eq!(
            st3.lock().await.calls,
            vec!["update(disabled=true)", "enable", "delete", "create"]
        );

        // 场景 4：仅保存模式 (enable_after=false) -> 仅调用 update(disabled=true)，不激活连接
        let st4 = Arc::new(Mutex::new(MockState {
            id: 10,
            disabled: true,
            status: "standby".to_string(),
            fail_enable_missing_driver_once: false,
            calls: vec![],
        }));
        let base4 = run_mock_server(st4.clone()).await;
        let res4 = upsert_storage_record_with_state(
            &client,
            &base4,
            "tk",
            "/computer",
            "OpenList",
            5,
            "Computer",
            true,
            "native_proxy",
            json!({"url": "http://127.0.0.1:5247"}),
            false,
        )
        .await
        .expect("save-only mode should update disabled record cleanly");
        assert!(res4.disabled);
        assert_eq!(st4.lock().await.calls, vec!["update(disabled=true)"]);
    }
}
