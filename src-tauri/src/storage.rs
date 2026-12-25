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

/// 识别 OpenList 存储 `status` 字符串是否代表底层网络/代理/TLS 传输瞬断（例如请求 `oauth2/v4/token` 时发生的 `dial tcp` / `i/o timeout` / `EOF`）
pub fn is_storage_network_transport_error(status: &str) -> bool {
    let lower = status.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "work" {
        return false;
    }
    // 若服务端已明确返回 OAuth/HTTP 鉴权拒绝错误，则属于凭证失效而非传输层瞬断
    if [
        "invalid_grant",
        "unauthorized",
        "unauthenticated",
        "revoked",
        "forbidden",
        "401",
        "403",
        "cookie",
        "__puus",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return false;
    }
    [
        "dial tcp",
        "i/o timeout",
        "context deadline exceeded",
        "tls handshake timeout",
        "client.timeout",
        "unexpected eof",
        ": eof",
        "connection refused",
        "connection reset",
        "connection aborted",
        "connection timed out",
        "connection closed",
        "broken pipe",
        "no such host",
        "proxyconnect",
        "network is unreachable",
        "host is unreachable",
        "connectex",
        "wsarecv",
        "wsasend",
        "socks",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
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
    // 先排除请求 oauth2/v4/token 时发生的底层 TCP/TLS/代理超时，避免因 URL 含 `oauth` / `token` 被误判为凭证失效
    if is_storage_network_transport_error(trimmed) {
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
    describe_storage_status_for_kind(&CloudDriveKind::Other, status, disabled)
}

/// 结合网盘类型生成更精准的状态诊断说明（重点解释 Google Drive 7 天 Testing `invalid_grant` 与网络波动自动重连）
pub fn describe_storage_status_for_kind(
    kind: &CloudDriveKind,
    status: &str,
    disabled: bool,
) -> String {
    if disabled {
        return "已暂停".to_string();
    }
    let trimmed = status.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("work") {
        return "已连接".to_string();
    }
    if *kind == CloudDriveKind::Gdrive {
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("invalid_grant")
            || lower.contains("revoked")
            || (lower.contains("token") && lower.contains("expired"))
        {
            return format!(
                "Google 授权令牌已过期（{trimmed}）：若 Google Cloud 项目的「OAuth 同意屏幕 / Audience」处于「测试 (Testing)」状态，Google 会强制每 7 天吊销令牌。将其发布为生产环境后点击「一键续签」即可长期挂载"
            );
        }
        if !is_storage_auth_expired_status(trimmed, false) {
            return format!("网络波动暂时断连，VPN/代理稳定后将自动重连恢复（{trimmed}）");
        }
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
pub struct RenameDriveInput {
    pub id: i64,
    pub remark: String,
    pub mount_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameDriveResult {
    pub drive: MountedDriveSummary,
    pub old_mount_path: String,
    pub new_mount_path: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleDriveReauthStartResult {
    pub drive_id: i64,
    pub mount_path: String,
    pub remark: String,
    /// "loopback" | "online_api"
    pub mode: String,
    pub session: Option<GoogleLoopbackStartResult>,
    pub online_token_url: Option<String>,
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
    let status_message = describe_storage_status_for_kind(&kind, &status, disabled);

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

/// 按用户自定义的网盘顺序列表 (`drive_order`, 规范化后的 `mount_path`) 稳定重排挂载列表：
/// - 在 `drive_order` 中出现的挂载点按指定索引排在前列；
/// - 未在 `drive_order` 中的新挂载点保持原有相对顺序接在后面；
/// - 同步写入连续 1-based `order` 供前端/下游一致展示，零改动 `MountedDriveSummary` 字段结构。
pub fn apply_custom_drive_order(drives: &mut [MountedDriveSummary], drive_order: &[String]) {
    if drive_order.is_empty() || drives.len() <= 1 {
        return;
    }
    let normalized_order: Vec<String> = drive_order
        .iter()
        .map(|p| crate::fs_ops::normalize_cloud_path(p).to_ascii_lowercase())
        .filter(|p| p != "/")
        .collect();
    if normalized_order.is_empty() {
        return;
    }

    drives.sort_by(|a, b| {
        let ka = crate::fs_ops::normalize_cloud_path(&a.mount_path).to_ascii_lowercase();
        let kb = crate::fs_ops::normalize_cloud_path(&b.mount_path).to_ascii_lowercase();
        let ia = normalized_order
            .iter()
            .position(|p| p == &ka)
            .unwrap_or(usize::MAX);
        let ib = normalized_order
            .iter()
            .position(|p| p == &kb)
            .unwrap_or(usize::MAX);
        ia.cmp(&ib)
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.id.cmp(&b.id))
    });

    for (idx, d) in drives.iter_mut().enumerate() {
        d.order = (idx as i64) + 1;
    }
}

/// 为指定挂载路径解析不破坏既有排序的 `order`：
/// - 若目标路径已存在则保留其既有 `order`；
/// - 若为新增多实例（如 `/gdrive-2`、`/gdrive-3`），按当前最大 `order + 1` 追加，若空则回退 `fallback_order`。
async fn resolve_stable_storage_order(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    mount_path: &str,
    fallback_order: i64,
) -> i64 {
    let Ok(existing) = list_mounted_drives(client, base_url, token).await else {
        return fallback_order;
    };
    if let Some(prev) = existing
        .iter()
        .find(|d| d.mount_path.eq_ignore_ascii_case(mount_path))
    {
        return prev.order;
    }
    existing
        .iter()
        .filter(|d| {
            d.kind != CloudDriveKind::Local
                && d.kind != CloudDriveKind::Computer
                && !d.mount_path.to_ascii_lowercase().starts_with("/pc_")
        })
        .map(|d| d.order)
        .max()
        .map(|m| m.saturating_add(1).max(fallback_order))
        .unwrap_or(fallback_order)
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

    let order = resolve_stable_storage_order(client, base_url, token, &mount_path, 1).await;
    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "AliyundriveOpen",
        order,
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
    let order = resolve_stable_storage_order(client, base_url, token, &mount_path, 2).await;
    upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "Quark",
        order,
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

    let order = resolve_stable_storage_order(client, base_url, token, &mount_path, 3).await;
    let mounted = upsert_storage_record(
        client,
        base_url,
        token,
        &mount_path,
        "GoogleDrive",
        order,
        &remark,
        true,
        "native_proxy",
        addition,
    )
    .await?;
    crate::cloud_export::invalidate_gdrive_token_cache(&mounted.mount_path);
    Ok(mounted)
}

/// 读取指定 Google Drive 挂载项既有配置并在 Rust 内核直接发起一键原地续签（复用已保存 Client ID/Secret，绝不向前端暴露明文 Secret）
pub async fn start_google_drive_reauth(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    drive_id: i64,
    effective_proxy: Option<String>,
) -> Result<GoogleDriveReauthStartResult, String> {
    let list_url = format!("{base_url}/api/admin/storage/list?page=1&per_page=100");
    let resp = client
        .get(&list_url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("读取已挂载网盘列表失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析已挂载网盘列表失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("读取网盘列表失败 ({code}): {msg}"));
    }

    let raw_items = body
        .pointer("/data/content")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let target_raw = raw_items
        .into_iter()
        .find(|item| item.get("id").and_then(|v| v.as_i64()) == Some(drive_id))
        .ok_or_else(|| format!("未找到编号为 {drive_id} 的 Google Drive 挂载记录"))?;

    let mount_path = target_raw
        .get("mount_path")
        .and_then(|v| v.as_str())
        .unwrap_or("/gdrive")
        .trim()
        .to_string();
    let driver = target_raw
        .get("driver")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kind = CloudDriveKind::from_driver_or_path(driver, &mount_path);
    if kind != CloudDriveKind::Gdrive {
        return Err(format!("挂载项 `{mount_path}` 不是 Google Drive，不支持此续签流程"));
    }
    let remark = target_raw
        .get("remark")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let addition_raw = target_raw
        .get("addition")
        .and_then(|v| v.as_str())
        .unwrap_or("{}");
    let addition: Value = serde_json::from_str(addition_raw).unwrap_or_else(|_| json!({}));

    let client_id = addition
        .get("client_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let client_secret = addition
        .get("client_secret")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let use_online_api = addition
        .get("use_online_api")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if !client_id.is_empty() && !client_secret.is_empty() {
        let session =
            start_google_loopback_session(&client_id, &client_secret, effective_proxy).await?;
        let display = if remark.is_empty() {
            mount_path.clone()
        } else {
            remark.clone()
        };
        return Ok(GoogleDriveReauthStartResult {
            drive_id,
            mount_path,
            remark,
            mode: "loopback".to_string(),
            session: Some(session),
            online_token_url: None,
            message: format!(
                "已复用「{display}」已保存的 OAuth 客户端凭据，请在浏览器确认授权以自动原地续签"
            ),
        });
    }

    if use_online_api {
        return Ok(GoogleDriveReauthStartResult {
            drive_id,
            mount_path,
            remark,
            mode: "online_api".to_string(),
            session: None,
            online_token_url: Some("https://api.oplist.org/".to_string()),
            message: "该挂载使用在线刷新模式，请在打开的页面获取新的 Google Drive 令牌后粘贴更新".to_string(),
        });
    }

    Err("该 Google Drive 挂载未保存 Client ID / Client Secret，请在下方「更新令牌」中补充凭据后重新挂载".to_string())
}

/// 将新获取的 Refresh Token 原地写回指定 Google Drive 挂载（100% 保留原有 mount_path / remark / client_id / client_secret / order 等配置）
pub async fn complete_google_drive_reauth(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    drive_id: i64,
    new_refresh_token: &str,
) -> Result<MountedDriveSummary, String> {
    let clean_rt = new_refresh_token.trim();
    if clean_rt.is_empty() {
        return Err("新的 Google Refresh Token 不能为空".to_string());
    }

    let list_url = format!("{base_url}/api/admin/storage/list?page=1&per_page=100");
    let resp = client
        .get(&list_url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("读取已挂载网盘列表失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析已挂载网盘列表失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("读取网盘列表失败 ({code}): {msg}"));
    }

    let raw_items = body
        .pointer("/data/content")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let target_raw = raw_items
        .into_iter()
        .find(|item| item.get("id").and_then(|v| v.as_i64()) == Some(drive_id))
        .ok_or_else(|| format!("未找到编号为 {drive_id} 的 Google Drive 挂载记录"))?;

    let mount_path = target_raw
        .get("mount_path")
        .and_then(|v| v.as_str())
        .unwrap_or("/gdrive")
        .trim()
        .to_string();
    let driver = target_raw
        .get("driver")
        .and_then(|v| v.as_str())
        .unwrap_or("GoogleDrive")
        .to_string();
    let kind = CloudDriveKind::from_driver_or_path(&driver, &mount_path);
    if kind != CloudDriveKind::Gdrive {
        return Err(format!("挂载项 `{mount_path}` 不是 Google Drive"));
    }

    let addition_raw = target_raw
        .get("addition")
        .and_then(|v| v.as_str())
        .unwrap_or("{}");
    let mut addition: Value = serde_json::from_str(addition_raw).unwrap_or_else(|_| json!({}));
    if let Some(obj) = addition.as_object_mut() {
        obj.insert("refresh_token".to_string(), json!(clean_rt));
    }
    let addition_str =
        serde_json::to_string(&addition).map_err(|e| format!("序列化驱动参数失败: {e}"))?;

    let mut payload_dis = target_raw.clone();
    if let Some(obj) = payload_dis.as_object_mut() {
        obj.insert("addition".to_string(), json!(addition_str));
        obj.insert("disabled".to_string(), json!(true));
        obj.remove("status");
        obj.remove("modified");
    }

    let update_endpoint = format!("{base_url}/api/admin/storage/update");
    let create_endpoint = format!("{base_url}/api/admin/storage/create");

    // 先以 disabled=true 写库落盘新令牌，再热启用触发 OpenList 使用新令牌重新初始化，规避 UpdateStorage 幽灵态陷阱
    let step_result: Result<(), String> =
        match post_storage_api(client, &update_endpoint, token, &payload_dis).await {
            Ok(()) => toggle_mounted_drive(client, base_url, token, drive_id, true).await,
            Err((code, msg)) => Err(format!("原地续签写盘失败 ({code}): {msg}")),
        };

    if let Err(first_err) = step_result {
        if is_openlist_missing_driver_error(&first_err) {
            let _ = delete_mounted_drive(client, base_url, token, drive_id).await;
            let mut payload_new = payload_dis.clone();
            if let Some(obj) = payload_new.as_object_mut() {
                obj.remove("id");
                obj.insert("disabled".to_string(), json!(false));
            }
            if let Err((code, msg)) =
                post_storage_api(client, &create_endpoint, token, &payload_new).await
            {
                return Err(format!("原地续签重建失败 ({code}): {msg}"));
            }
        } else {
            return Err(first_err);
        }
    }

    crate::cloud_export::invalidate_gdrive_token_cache(&mount_path);
    let refreshed = list_mounted_drives(client, base_url, token).await?;
    refreshed
        .into_iter()
        .find(|d| d.id == drive_id || d.mount_path.eq_ignore_ascii_case(&mount_path))
        .ok_or_else(|| "Google Drive 续签已提交，但刷新列表未检索到目标项".to_string())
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

/// 校验用户自定义的网盘挂载 ID（顶级单层挂载路径，例如 `/aliyun` -> `/mybox`）
pub fn validate_custom_mount_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_matches('/');
    if stripped.is_empty() {
        return Err("网盘 ID 不能为空".to_string());
    }
    if stripped.len() > 48 {
        return Err("网盘 ID 过长，请控制在 48 个字符以内".to_string());
    }
    if stripped.contains('/') || stripped.contains("..") {
        return Err("网盘 ID 仅支持单级路径（不能包含斜杠或 ..）".to_string());
    }
    if stripped
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '%' | ':' | '*' | '"' | '<' | '>' | '|'))
    {
        return Err("网盘 ID 不能包含空格或特殊符号（? # % : * \" < > |）".to_string());
    }
    let lower = stripped.to_ascii_lowercase();
    if lower == "local" || lower == "computer" {
        return Err("`/local` 与 `/computer` 为系统保留挂载点，请换一个 ID".to_string());
    }
    Ok(format!("/{stripped}"))
}

/// 直接修改已挂载网盘的显示名称（remark）及可选挂载路径 ID（mount_path），完整保留原始令牌与驱动参数
pub async fn rename_mounted_drive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    input: RenameDriveInput,
) -> Result<RenameDriveResult, String> {
    let new_remark = input.remark.trim().to_string();
    if new_remark.is_empty() {
        return Err("网盘名称不能为空".to_string());
    }
    if new_remark.chars().count() > 48 {
        return Err("网盘名称过长，请控制在 48 个字符以内".to_string());
    }

    let list_url = format!("{base_url}/api/admin/storage/list?page=1&per_page=100");
    let resp = client
        .get(&list_url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("读取已挂载网盘列表失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析已挂载网盘列表失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("读取已挂载网盘列表失败 ({code}): {msg}"));
    }

    let raw_items = body
        .pointer("/data/content")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let target_raw = raw_items
        .iter()
        .find(|item| item.get("id").and_then(|v| v.as_i64()) == Some(input.id))
        .cloned()
        .ok_or_else(|| format!("未找到编号为 {} 的已挂载网盘", input.id))?;

    let old_mount_path = target_raw
        .get("mount_path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let driver = target_raw
        .get("driver")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let was_disabled = target_raw
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let old_status = target_raw
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let is_system_internal = matches!(
        CloudDriveKind::from_driver_or_path(&driver, &old_mount_path),
        CloudDriveKind::Local | CloudDriveKind::Computer
    );

    let new_mount_path = match input.mount_path.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            let normalized = validate_custom_mount_path(raw)?;
            if !normalized.eq_ignore_ascii_case(&old_mount_path) {
                if is_system_internal {
                    return Err("本机磁盘与电脑连接不允许修改挂载 ID".to_string());
                }
                let conflict = raw_items.iter().any(|item| {
                    let other_id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(-1);
                    let other_mp = item
                        .get("mount_path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    other_id != input.id && other_mp.eq_ignore_ascii_case(&normalized)
                });
                if conflict {
                    return Err(format!("网盘 ID `{normalized}` 已被其他已挂载网盘占用"));
                }
            }
            normalized
        }
        _ => old_mount_path.clone(),
    };

    let path_changed = !new_mount_path.eq_ignore_ascii_case(&old_mount_path);
    let mut updated_payload = target_raw.clone();
    if let Some(obj) = updated_payload.as_object_mut() {
        obj.insert("remark".to_string(), json!(new_remark));
        obj.insert("mount_path".to_string(), json!(new_mount_path));
        obj.remove("status");
        obj.remove("modified");
    }

    let update_endpoint = format!("{base_url}/api/admin/storage/update");
    let create_endpoint = format!("{base_url}/api/admin/storage/create");
    let is_work = old_status.is_empty() || old_status.eq_ignore_ascii_case("work");

    if was_disabled {
        if let Some(obj) = updated_payload.as_object_mut() {
            obj.insert("disabled".to_string(), json!(true));
        }
        if let Err((code, msg)) =
            post_storage_api(client, &update_endpoint, token, &updated_payload).await
        {
            return Err(format!("修改网盘失败 ({code}): {msg}"));
        }
    } else if path_changed || !is_work {
        if path_changed {
            let _ = toggle_mounted_drive(client, base_url, token, input.id, false).await;
        }
        let mut payload_dis = updated_payload.clone();
        if let Some(obj) = payload_dis.as_object_mut() {
            obj.insert("disabled".to_string(), json!(true));
        }
        let step_result: Result<(), String> =
            match post_storage_api(client, &update_endpoint, token, &payload_dis).await {
                Ok(()) => toggle_mounted_drive(client, base_url, token, input.id, true).await,
                Err((code, msg)) => Err(format!("修改网盘失败 ({code}): {msg}")),
            };
        if let Err(first_err) = step_result {
            if is_openlist_missing_driver_error(&first_err) {
                let _ = delete_mounted_drive(client, base_url, token, input.id).await;
                let mut payload_new = updated_payload.clone();
                if let Some(obj) = payload_new.as_object_mut() {
                    obj.remove("id");
                    obj.insert("disabled".to_string(), json!(false));
                }
                if let Err((code, msg)) =
                    post_storage_api(client, &create_endpoint, token, &payload_new).await
                {
                    return Err(format!("修改网盘失败 ({code}): {msg}"));
                }
            } else {
                return Err(first_err);
            }
        }
    } else {
        if let Some(obj) = updated_payload.as_object_mut() {
            obj.insert("disabled".to_string(), json!(false));
        }
        match post_storage_api(client, &update_endpoint, token, &updated_payload).await {
            Ok(()) => {}
            Err((_, msg)) if is_openlist_missing_driver_error(&msg) => {
                let mut payload_dis = updated_payload.clone();
                if let Some(obj) = payload_dis.as_object_mut() {
                    obj.insert("disabled".to_string(), json!(true));
                }
                if let Err((code, msg2)) =
                    post_storage_api(client, &update_endpoint, token, &payload_dis).await
                {
                    return Err(format!("修改网盘失败 ({code}): {msg2}"));
                }
                toggle_mounted_drive(client, base_url, token, input.id, true).await?;
            }
            Err((code, msg)) => return Err(format!("修改网盘失败 ({code}): {msg}")),
        }
    }

    let refreshed = list_mounted_drives(client, base_url, token).await?;
    let drive = refreshed
        .into_iter()
        .find(|d| d.id == input.id || d.mount_path.eq_ignore_ascii_case(&new_mount_path))
        .ok_or_else(|| "网盘已修改，但刷新列表中未检索到目标项".to_string())?;

    Ok(RenameDriveResult {
        drive,
        old_mount_path,
        new_mount_path,
    })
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
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "启用网盘或连接电脑超时，请确认电脑端 PureCloud 已开启且两端登录同一 Tailscale 账号".to_string()
            } else {
                format!("切换网盘状态失败，本地服务暂不可达: {e}")
            }
        })?;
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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

    #[cfg(target_os = "linux")]
    {
        use std::process::{Command, Stdio};
        let launchers: &[(&str, &[&str])] = &[
            ("xdg-open", &[url]),
            ("gio", &["open", url]),
            ("sensible-browser", &[url]),
            ("x-www-browser", &[url]),
        ];
        for (prog, args) in launchers {
            if Command::new(prog)
                .args(*args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        return Err("唤起系统浏览器失败（请确认已安装 xdg-utils），您也可复制链接手动在浏览器打开".to_string());
    }

    #[cfg(all(not(windows), not(target_os = "linux")))]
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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
                    let fail_html = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'></head><body style='background:#F8F9FA;color:#09090B;font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:20px'><div style='max-width:360px;padding:28px;border-radius:24px;background:rgba(255,255,255,0.92);border:1px solid rgba(9,9,11,0.1);box-shadow:0 12px 32px rgba(0,0,0,0.06),inset 0 1px 0 #FFFFFF;text-align:center'><h3 style='margin:0 0 8px'>授权未完成</h3><p style='font-size:13px;color:rgba(9,9,11,0.62);margin:0'>请返回 PureCloud 重试。</p><a href='purecloud://oauth-done' style='display:inline-block;margin-top:18px;padding:10px 22px;border-radius:999px;background:#09090B;color:#FFFFFF;text-decoration:none;font-weight:600;font-size:13px'>返回 PureCloud</a></div></body></html>";
                    let _ = socket.write_all(fail_html.as_bytes()).await;
                    let _ = socket.shutdown().await;
                    return Err(format!("浏览器授权已取消或被拒绝 ({err_code})"));
                }

                let code = parsed_url
                    .query_pairs()
                    .find(|(k, _)| k == "code")
                    .map(|(_, v)| v.to_string());

                if let Some(auth_code) = code {
                    let ok_html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'><script>setTimeout(function(){window.location.href='purecloud://oauth-done';},400);</script></head><body style='background:#F8F9FA;color:#09090B;font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:20px'><div style='max-width:380px;padding:30px 28px;border-radius:26px;background:rgba(255,255,255,0.94);border:1px solid rgba(9,9,11,0.1);box-shadow:0 14px 36px rgba(0,0,0,0.06),inset 0 1px 0 #FFFFFF;text-align:center'><h2 style='margin:0 0 10px;font-size:19px'>Google Drive 已授权</h2><p style='margin:0;font-size:13px;line-height:1.6;color:rgba(9,9,11,0.62)'>正在返回 PureCloud 完成连接。</p><a href='purecloud://oauth-done' style='display:inline-block;margin-top:20px;padding:11px 26px;border-radius:999px;background:#09090B;color:#FFFFFF;text-decoration:none;font-weight:600;font-size:13px'>返回 PureCloud</a></div></body></html>";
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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
    let order = match input.order {
        Some(o) => o,
        None => resolve_stable_storage_order(client, base_url, token, &mount_path, 10).await,
    };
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
    crate::paths::require_regular_network("remote authentication or mount")?;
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
    async fn regular_oauth_callback_reports_local_cancellation() {
        let session = start_google_loopback_session("fixture-id", "fixture-secret", None)
            .await
            .unwrap();
        let redirect = Url::parse(&session.redirect_uri).unwrap();
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap();
        let response = client
            .get(redirect)
            .query(&[("error", "fixture_cancelled")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert!(response.text().await.unwrap().contains("授权未完成"));
        let failed = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state = poll_google_loopback_session(&session.session_id)
                    .await
                    .unwrap();
                if state.state == "failed" {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("callback failure state");
        assert!(failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("fixture_cancelled")));
        assert!(failed.refresh_token.is_none());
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

    #[test]
    fn test_apply_custom_drive_order_with_multiple_gdrive_instances() {
        let mk = |id: i64, mount_path: &str, kind: CloudDriveKind, order: i64| MountedDriveSummary {
            id,
            mount_path: mount_path.to_string(),
            driver: match kind {
                CloudDriveKind::Gdrive => "GoogleDrive".to_string(),
                CloudDriveKind::Quark => "Quark".to_string(),
                CloudDriveKind::Aliyun => "AliyundriveOpen".to_string(),
                _ => "Other".to_string(),
            },
            kind,
            status: "work".to_string(),
            status_message: String::new(),
            disabled: false,
            order,
            remark: mount_path.to_string(),
            show_on_home: true,
            auth_expired: false,
            modified: String::new(),
        };

        let mut list = vec![
            mk(1, "/aliyun", CloudDriveKind::Aliyun, 1),
            mk(2, "/quark", CloudDriveKind::Quark, 2),
            mk(3, "/gdrive", CloudDriveKind::Gdrive, 3),
            mk(4, "/gdrive-2", CloudDriveKind::Gdrive, 4),
            mk(5, "/gdrive-3", CloudDriveKind::Gdrive, 5),
        ];

        apply_custom_drive_order(
            &mut list,
            &[
                "/gdrive-3".to_string(),
                "/quark".to_string(),
                "/gdrive".to_string(),
            ],
        );

        let paths: Vec<&str> = list.iter().map(|d| d.mount_path.as_str()).collect();
        // 已指定顺序的 3 个排在最前，未指定的按原 order (/aliyun=1, /gdrive-2=4) 稳定接在后
        assert_eq!(
            paths,
            vec!["/gdrive-3", "/quark", "/gdrive", "/aliyun", "/gdrive-2"]
        );
    }

    #[tokio::test]
    async fn test_pc_bug_027_rename_mounted_drive_preserves_addition_and_updates_mount_id() {
        assert_eq!(validate_custom_mount_path("mybox").unwrap(), "/mybox");
        assert_eq!(validate_custom_mount_path("/学习盘").unwrap(), "/学习盘");
        assert!(validate_custom_mount_path("/").is_err());
        assert!(validate_custom_mount_path("/local").is_err());
        assert!(validate_custom_mount_path("/computer").is_err());
        assert!(validate_custom_mount_path("/a/b").is_err());
        assert!(validate_custom_mount_path("/bad path").is_err());

        struct RenameMockState {
            records: Vec<Value>,
            calls: Vec<(String, Value)>,
        }

        let state = Arc::new(Mutex::new(RenameMockState {
            records: vec![
                json!({
                    "id": 11,
                    "mount_path": "/aliyun",
                    "driver": "AliyundriveOpen",
                    "remark": "阿里云盘",
                    "status": "work",
                    "disabled": false,
                    "order": 1,
                    "web_proxy": false,
                    "webdav_policy": "302_redirect",
                    "addition": "{\"refresh_token\":\"rt_secret_keep_100\",\"drive_type\":\"resource\"}"
                }),
                json!({
                    "id": 12,
                    "mount_path": "/quark",
                    "driver": "Quark",
                    "remark": "夸克网盘",
                    "status": "work",
                    "disabled": false,
                    "order": 2,
                    "web_proxy": true,
                    "webdav_policy": "native_proxy",
                    "addition": "{\"cookie\":\"__puus=keep_quark\"}"
                }),
            ],
            calls: vec![],
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_state = state.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let st = srv_state.clone();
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
                        let mut g = st.lock().await;
                        if path.starts_with("/api/admin/storage/list") {
                            json!({ "code": 200, "message": "success", "data": { "content": g.records } })
                        } else if path.starts_with("/api/admin/storage/disable") {
                            g.calls.push(("disable".to_string(), json!({})));
                            if let Some(rec) = g.records.iter_mut().find(|r| r["id"] == 11) {
                                rec["disabled"] = json!(true);
                            }
                            json!({ "code": 200, "message": "success", "data": null })
                        } else if path.starts_with("/api/admin/storage/enable") {
                            g.calls.push(("enable".to_string(), json!({})));
                            if let Some(rec) = g.records.iter_mut().find(|r| r["id"] == 11) {
                                rec["disabled"] = json!(false);
                                rec["status"] = json!("work");
                            }
                            json!({ "code": 200, "message": "success", "data": null })
                        } else if path.starts_with("/api/admin/storage/update") {
                            g.calls.push(("update".to_string(), body_json.clone()));
                            let id = body_json["id"].as_i64().unwrap_or(-1);
                            if let Some(rec) = g.records.iter_mut().find(|r| r["id"] == id) {
                                rec["remark"] = body_json["remark"].clone();
                                rec["mount_path"] = body_json["mount_path"].clone();
                                rec["addition"] = body_json["addition"].clone();
                                rec["disabled"] = body_json["disabled"].clone();
                            }
                            json!({ "code": 200, "message": "success", "data": null })
                        } else {
                            json!({ "code": 404, "message": "not found" })
                        }
                    };
                    let bytes = serde_json::to_vec(&resp_json).unwrap();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&bytes).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_url = format!("http://{addr}");

        // 1. 仅改显示名：阿里云盘 -> 私人片库，保留全部 addition 令牌
        let r1 = rename_mounted_drive(
            &client,
            &base_url,
            "tk",
            RenameDriveInput {
                id: 11,
                remark: "私人片库".to_string(),
                mount_path: None,
            },
        )
        .await
        .expect("rename display name should succeed");
        assert_eq!(r1.drive.remark, "私人片库");
        assert_eq!(r1.old_mount_path, "/aliyun");
        assert_eq!(r1.new_mount_path, "/aliyun");

        // 2. 同时修改名称和挂载路径 ID：/aliyun -> /xxx
        let r2 = rename_mounted_drive(
            &client,
            &base_url,
            "tk",
            RenameDriveInput {
                id: 11,
                remark: "XXX".to_string(),
                mount_path: Some("xxx".to_string()),
            },
        )
        .await
        .expect("rename display name and mount path should succeed");
        assert_eq!(r2.drive.remark, "XXX");
        assert_eq!(r2.old_mount_path, "/aliyun");
        assert_eq!(r2.new_mount_path, "/xxx");
        assert_eq!(r2.drive.mount_path, "/xxx");
        assert!(!r2.drive.disabled);

        // 校验原始 refresh_token 100% 未丢失，且路径变更按安全顺序 disable -> update -> enable
        let g = state.lock().await;
        let saved_addition = g.records[0]["addition"].as_str().unwrap_or("");
        assert!(saved_addition.contains("rt_secret_keep_100"));
        let call_names: Vec<&str> = g.calls.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(call_names, vec!["update", "disable", "update", "enable"]);
        drop(g);

        // 3. 冲突的挂载 ID（/quark 已被占用）必须拒绝
        let conflict_err = rename_mounted_drive(
            &client,
            &base_url,
            "tk",
            RenameDriveInput {
                id: 11,
                remark: "冲突测试".to_string(),
                mount_path: Some("/quark".to_string()),
            },
        )
        .await
        .unwrap_err();
        assert!(conflict_err.contains("占用"));
    }

    #[tokio::test]
    async fn test_pc_bug_034_gdrive_status_diagnostics_and_inplace_reauth_preserves_creds() {
        let diag_expired =
            describe_storage_status_for_kind(&CloudDriveKind::Gdrive, "invalid_grant", false);
        assert!(diag_expired.contains("7 天"));
        assert!(diag_expired.contains("Testing"));
        assert!(diag_expired.contains("一键续签"));

        let diag_net = describe_storage_status_for_kind(
            &CloudDriveKind::Gdrive,
            "Post https://www.googleapis.com/oauth2/v4/token: dial tcp: i/o timeout",
            false,
        );
        assert!(diag_net.contains("自动重连"));

        struct ReauthMockState {
            records: Vec<Value>,
            calls: Vec<(String, Value)>,
        }

        let state = Arc::new(Mutex::new(ReauthMockState {
            records: vec![
                json!({
                    "id": 15,
                    "mount_path": "/gdrive166",
                    "driver": "GoogleDrive",
                    "remark": "主账号网盘",
                    "status": "invalid_grant",
                    "disabled": false,
                    "order": 3,
                    "web_proxy": true,
                    "webdav_policy": "native_proxy",
                    "addition": "{\"root_folder_id\":\"folder_abc\",\"refresh_token\":\"1//0old_expired\",\"client_id\":\"cid-166.apps.googleusercontent.com\",\"client_secret\":\"fixture-client-secret-166\",\"use_online_api\":false,\"chunk_size\":5}"
                }),
                json!({
                    "id": 16,
                    "mount_path": "/gdrive_online",
                    "driver": "GoogleDrive",
                    "remark": "免建项目盘",
                    "status": "invalid_grant",
                    "disabled": false,
                    "order": 4,
                    "web_proxy": true,
                    "webdav_policy": "native_proxy",
                    "addition": "{\"root_folder_id\":\"root\",\"refresh_token\":\"1//0old_online\",\"client_id\":\"\",\"client_secret\":\"\",\"use_online_api\":true,\"api_url_address\":\"https://api.oplist.org/googleui/renewapi\"}"
                }),
            ],
            calls: vec![],
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_state = state.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let st = srv_state.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 32768];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first = req.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let body_json: Value =
                        serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));

                    let resp_json = {
                        let mut g = st.lock().await;
                        if path.starts_with("/api/admin/storage/list") {
                            json!({
                                "code": 200,
                                "message": "success",
                                "data": { "content": g.records.clone() }
                            })
                        } else if path.starts_with("/api/admin/storage/update") {
                            g.calls.push(("update".to_string(), body_json.clone()));
                            let id = body_json.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                            if let Some(rec) = g
                                .records
                                .iter_mut()
                                .find(|r| r.get("id").and_then(|v| v.as_i64()) == Some(id))
                            {
                                *rec = body_json.clone();
                                if let Some(o) = rec.as_object_mut() {
                                    o.insert("status".to_string(), json!("disabled"));
                                }
                            }
                            json!({ "code": 200, "message": "success", "data": null })
                        } else if path.starts_with("/api/admin/storage/enable") {
                            let id: i64 = path
                                .split("id=")
                                .nth(1)
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            g.calls.push(("enable".to_string(), json!({ "id": id })));
                            if let Some(rec) = g
                                .records
                                .iter_mut()
                                .find(|r| r.get("id").and_then(|v| v.as_i64()) == Some(id))
                            {
                                if let Some(o) = rec.as_object_mut() {
                                    o.insert("disabled".to_string(), json!(false));
                                    o.insert("status".to_string(), json!("work"));
                                }
                            }
                            json!({ "code": 200, "message": "success", "data": null })
                        } else {
                            json!({ "code": 404, "message": "not found" })
                        }
                    };

                    let bytes = serde_json::to_vec(&resp_json).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&bytes).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_url = format!("http://{addr}");

        // 1. 自有客户端挂载发起一键续签：复用既有 Client ID/Secret，且绝不向前端暴露明文 Client Secret
        let start_res = start_google_drive_reauth(&client, &base_url, "tk", 15, None)
            .await
            .expect("loopback reauth start should succeed");
        assert_eq!(start_res.mode, "loopback");
        assert_eq!(start_res.mount_path, "/gdrive166");
        let sess = start_res.session.as_ref().expect("should return loopback session");
        assert!(sess.auth_url.contains("cid-166.apps.googleusercontent.com"));
        let serialized_start = serde_json::to_string(&start_res).unwrap();
        assert!(
            !serialized_start.contains("fixture-client-secret-166"),
            "返回给前端的续签对象绝不允许泄漏 client_secret"
        );
        let _ = cancel_google_loopback_session(&sess.session_id).await;

        // 2. 在线 API 模式发起续签应返回 online_api 指引
        let start_online = start_google_drive_reauth(&client, &base_url, "tk", 16, None)
            .await
            .expect("online api reauth start should succeed");
        assert_eq!(start_online.mode, "online_api");
        assert!(start_online.session.is_none());
        assert_eq!(
            start_online.online_token_url.as_deref(),
            Some("https://api.oplist.org/")
        );

        // 3. 完成原地续签：替换 refresh_token，100% 保留原有 client_id/client_secret/root_folder_id/remark/mount_path
        let updated = complete_google_drive_reauth(
            &client,
            &base_url,
            "tk",
            15,
            "1//0fresh_prod_token_permanent",
        )
        .await
        .expect("complete reauth should succeed");
        assert_eq!(updated.id, 15);
        assert_eq!(updated.mount_path, "/gdrive166");
        assert_eq!(updated.remark, "主账号网盘");
        assert_eq!(updated.status, "work");
        assert!(!updated.disabled);

        let g = state.lock().await;
        let call_names: Vec<&str> = g.calls.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(call_names, vec!["update", "enable"]);
        let add_str = g.records[0]["addition"].as_str().unwrap_or("{}");
        let add_val: Value = serde_json::from_str(add_str).unwrap();
        assert_eq!(
            add_val["refresh_token"].as_str(),
            Some("1//0fresh_prod_token_permanent")
        );
        assert_eq!(
            add_val["client_id"].as_str(),
            Some("cid-166.apps.googleusercontent.com")
        );
        assert_eq!(
            add_val["client_secret"].as_str(),
            Some("fixture-client-secret-166")
        );
        assert_eq!(add_val["root_folder_id"].as_str(), Some("folder_abc"));
    }
}
