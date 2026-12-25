use crate::cloud_export::{
    sanitize_cross_cloud_name, try_prepare_special_cloud_source, PreparedSpecialSource,
};
use crate::config::ConflictPolicy;
use crate::fs_ops::{
    encode_cloud_path_for_url, join_cloud_path, list_directory, make_directory,
    normalize_cloud_path, remove_entries, rename_entry,
};
use crate::openlist::OpenListManager;
use crate::storage::{percent_encode_component, CloudDriveKind};
use crate::transfer::{MemoryRingBuffer, TransferEngine, TransferOperation};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex};

/// Rust 流式桥接与本地文件流单次读取块大小：严格固定为 4 MB，杜绝全量读入内存
pub const STREAM_BRIDGE_CHUNK_BYTES: usize = 4 * 1024 * 1024;

const DESKTOP_CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPathStatDto {
    pub local_path: String,
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStagingEntryInput {
    pub id: String,
    pub provider: CloudDriveKind,
    pub src_dir: String,
    pub name: String,
    pub full_path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingItemOutcome {
    pub id: String,
    /// "completed" | "skipped" | "failed"
    pub state: String,
    pub dst_full_path: Option<String>,
    pub transferred_bytes: u64,
    pub used_rust_fallback: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingProgressEvent {
    pub item_id: String,
    /// "queued" | "running" | "verifying" | "completed" | "skipped" | "failed"
    pub state: String,
    pub progress_pct: f64,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub message: Option<String>,
    pub error: Option<String>,
    pub dst_full_path: Option<String>,
}

fn emit_item_progress(app: Option<&AppHandle>, ev: StagingProgressEvent) {
    if let Some(h) = app {
        let _ = h.emit("staging-item-progress", &ev);
    }
}

/// 校验云端目录必须包含合法的 OpenList 虚拟挂载前缀（如 `/quark`、`/aliyun`、`/gdrive`），严禁截断为 `/`
pub fn validate_mounted_cloud_dir(raw_dir: &str) -> Result<String, String> {
    let clean = normalize_cloud_path(raw_dir);
    if clean == "/" {
        return Err("路径缺少虚拟网盘挂载前缀（例如 /quark、/aliyun 或 /gdrive）".to_string());
    }
    let first_seg = clean
        .split('/')
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    if first_seg.is_empty() {
        return Err(format!("无效的云端挂载目录路径: {raw_dir}"));
    }
    Ok(clean)
}

/// 将底层报错格式化为用户可读的具体诊断（突出 Token 过期、403、空间不足、VPN 未开等关键原因）
pub fn format_diagnostic_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("token")
        && (lower.contains("expire")
            || lower.contains("invalid")
            || lower.contains("unauthorized")
            || lower.contains("refresh")
            || raw.contains("过期")
            || raw.contains("失效"))
        || lower.contains("401")
    {
        format!("登录凭证或 Token 已过期 (401)：请打开网盘管理重新扫码/刷新授权 · {raw}")
    } else if lower.contains("insufficient")
        || lower.contains("quota")
        || lower.contains("storage full")
        || lower.contains("space")
        || raw.contains("空间不足")
        || raw.contains("容量")
    {
        format!("目标网盘存储空间不足：{raw}")
    } else if lower.contains("403") || lower.contains("forbidden") {
        format!("网盘拒绝访问 (HTTP 403 · 权限受限或防盗链校验未通过)：{raw}")
    } else if lower.contains("callback admission") || lower.contains("temporary capacity unavailable")
    {
        format!("网盘并发通道繁忙，已触发限流保护（系统将自动降并发重试）：{raw}")
    } else if lower.contains("sha1") || raw.contains("sha1 非法") {
        format!("目标网盘拒绝了源端哈希格式（系统已切入安全流式重算通道）：{raw}")
    } else if (lower.contains("google") || lower.contains("googleapis"))
        && (lower.contains("timeout")
            || lower.contains("connect")
            || lower.contains("unreachable")
            || raw.contains("代理")
            || raw.contains("VPN"))
    {
        format!("Google Drive 代理连接中断：请确认系统 VPN 已开启且节点可用 · {raw}")
    } else {
        raw.to_string()
    }
}

pub(crate) fn is_hard_business_rejection(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("insufficient")
        || lower.contains("quota exceeded")
        || lower.contains("storage full")
        || err.contains("空间不足")
        || err.contains("容量不足")
}

/// 自动卸载清除作用域内创建的受控临时文件（严格落在 `F:\CloudGlass\data\temp`）
struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.path.exists() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 探测桌面端拖入的本地文件或文件夹元数据（0 内存拷贝，供前端生成 `kind: 'local'` 暂存项）
pub async fn stat_local_paths_for_staging(
    manager: &Arc<Mutex<OpenListManager>>,
    raw_paths: Vec<String>,
) -> Result<Vec<LocalPathStatDto>, String> {
    let data_dir = {
        let mgr = manager.lock().await;
        mgr.paths.data_dir.clone()
    };

    let mut out = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if !p.exists() {
            continue;
        }
        let meta = tokio::fs::metadata(&p)
            .await
            .map_err(|e| format!("读取本地文件信息失败 ({trimmed}): {e}"))?;
        let Some(fname) = p.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if meta.is_dir() {
            if let (Ok(c_src), Ok(c_data)) =
                (std::fs::canonicalize(&p), std::fs::canonicalize(&data_dir))
            {
                if c_src == c_data || c_data.starts_with(&c_src) {
                    return Err(format!(
                        "安全拦截：目录「{fname}」包含正在运行的本地数据沙箱，不能直接拖入上传"
                    ));
                }
            }
        }
        out.push(LocalPathStatDto {
            local_path: p.to_string_lossy().to_string(),
            name: fname,
            size: if meta.is_dir() { 0 } else { meta.len() },
            is_dir: meta.is_dir(),
        });
    }
    Ok(out)
}

pub(crate) async fn wake_gdrive_if_involved(
    manager: &Arc<Mutex<OpenListManager>>,
    app: Option<&AppHandle>,
    paths_to_check: &[&str],
) {
    let involves_gdrive = paths_to_check
        .iter()
        .any(|p| *p == "/gdrive" || p.starts_with("/gdrive/"));
    if !involves_gdrive {
        return;
    }

    let (client, base_url, token, data_dir) = {
        let mut mgr = manager.lock().await;
        let Ok((c, u, t)) = mgr.client_and_credentials().await else {
            return;
        };
        (c, u, t, mgr.paths.data_dir.clone())
    };

    if !crate::vpn_guard::read_standby_mounts(&data_dir).is_empty() {
        let woke = crate::vpn_guard::reconcile_runtime_gdrive_state(
            &client, &base_url, &token, &data_dir, true,
        )
        .await;
        if woke {
            let mut mgr = manager.lock().await;
            let _ = mgr.refresh_storage_summary().await;
            if let Some(h) = app {
                let _ = h.emit("drives-updated", ());
            }
        }
    }
}

async fn resolve_conflict_target_path(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    dst_dir: &str,
    desired_name: &str,
    existing_names_lower: &mut HashSet<String>,
    policy: ConflictPolicy,
) -> Result<Option<(String, bool)>, String> {
    let safe_name = sanitize_cross_cloud_name(desired_name);
    let lower = safe_name.to_ascii_lowercase();
    if !existing_names_lower.contains(&lower) {
        existing_names_lower.insert(lower);
        return Ok(Some((join_cloud_path(dst_dir, &safe_name), false)));
    }

    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => {
            let _ = remove_entries(client, base_url, token, dst_dir, vec![safe_name.clone()]).await;
            Ok(Some((join_cloud_path(dst_dir, &safe_name), false)))
        }
        ConflictPolicy::Rename => {
            let (stem, ext) = match safe_name.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
                _ => (safe_name.clone(), String::new()),
            };
            for idx in 1..=999 {
                let candidate = format!("{stem} ({idx}){ext}");
                let cand_lower = candidate.to_ascii_lowercase();
                if !existing_names_lower.contains(&cand_lower) {
                    existing_names_lower.insert(cand_lower);
                    return Ok(Some((join_cloud_path(dst_dir, &candidate), true)));
                }
            }
            Err("同名文件数量超过自动重命名上限".to_string())
        }
    }
}

// ============================================================================
// OpenList `/api/admin/task/copy/undone` & `/api/admin/task/copy/done` 真实状态解析
// ============================================================================

/// 专用于本地 OpenList 控制面请求的 15 秒严格超时客户端（无代理回环直连，防止单次请求挂死或 6s 误超时）
pub(crate) fn build_openlist_control_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("初始化 OpenList 控制客户端失败: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenListCopyTaskDto {
    pub id: String,
    pub name: String,
    /// OpenList 原始数值状态码（明确 `state === 2` 才判定为 Copy 成功）
    pub state_num: Option<i64>,
    /// "queued" | "running" | "completed" | "failed"
    pub normalized_state: String,
    pub progress: f64,
    pub status_text: String,
    pub error: String,
    pub in_done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenListCopySubmittedItem {
    pub item_id: String,
    /// "queued" | "skipped" | "failed"
    pub state: String,
    pub task_id: Option<String>,
    pub copy_dst_dir: String,
    pub final_dst_dir: String,
    pub rename_to: Option<String>,
    pub temp_sub_dir: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenListCopySubmitResponse {
    pub before_task_ids: Vec<String>,
    pub items: Vec<OpenListCopySubmittedItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenListCopyPollResponse {
    pub tasks: Vec<OpenListCopyTaskDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingFinalizeResult {
    pub ok: bool,
    pub source_deleted: bool,
    pub final_dst_path: String,
    pub error: Option<String>,
}

/// 生成不冲突的顶层重命名候选（仅基于已提供的顶层文件名集合内存计算，零网络循环请求）
pub(crate) fn compute_non_conflicting_name(
    desired_name: &str,
    existing_names_lower: &mut HashSet<String>,
    is_dir: bool,
) -> Result<(String, bool), String> {
    let safe_name = sanitize_cross_cloud_name(desired_name);
    let lower = safe_name.to_ascii_lowercase();
    if !existing_names_lower.contains(&lower) {
        existing_names_lower.insert(lower);
        return Ok((safe_name, false));
    }

    let (stem, ext) = if is_dir {
        (safe_name.clone(), String::new())
    } else {
        match safe_name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (safe_name.clone(), String::new()),
        }
    };

    for idx in 1..=999 {
        let candidate = format!("{stem} ({idx}){ext}");
        let cand_lower = candidate.to_ascii_lowercase();
        if !existing_names_lower.contains(&cand_lower) {
            existing_names_lower.insert(cand_lower);
            return Ok((candidate, true));
        }
    }
    Err("同名文件数量超过自动重命名上限".to_string())
}

#[derive(Debug, Clone)]
pub(crate) struct OpenListCopyTaskSnapshot {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) state_num: Option<i64>,
    /// "queued" | "running" | "completed" | "failed"
    pub(crate) normalized_state: String,
    pub(crate) progress: f64,
    pub(crate) status_text: String,
    pub(crate) error: String,
    pub(crate) in_done: bool,
}

fn parse_openlist_task_state(raw_state: Option<&Value>, in_done_list: bool, err_str: &str) -> String {
    if !err_str.trim().is_empty() {
        return "failed".to_string();
    }
    if let Some(num) = raw_state.and_then(|v| v.as_i64()) {
        return match num {
            0 => "queued".to_string(),
            1 | 5 | 7 | 8 => "running".to_string(),
            2 => "completed".to_string(),
            3 | 4 | 6 => "failed".to_string(),
            _ => {
                if in_done_list {
                    "completed".to_string()
                } else {
                    "running".to_string()
                }
            }
        };
    }
    if let Some(s) = raw_state.and_then(|v| v.as_str()) {
        let lower = s.trim().to_ascii_lowercase();
        if lower.contains("succeed") || lower == "done" || lower == "completed" {
            return "completed".to_string();
        }
        if lower.contains("err") || lower.contains("fail") || lower.contains("cancel") {
            return "failed".to_string();
        }
        if lower.contains("pend") || lower.contains("wait") || lower.contains("queue") {
            return "queued".to_string();
        }
        return "running".to_string();
    }
    if in_done_list {
        "completed".to_string()
    } else {
        "running".to_string()
    }
}

pub(crate) async fn fetch_openlist_copy_tasks(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<(Vec<OpenListCopyTaskSnapshot>, Vec<OpenListCopyTaskSnapshot>), String> {
    let undone_url = format!("{base_url}/api/admin/task/copy/undone");
    let done_url = format!("{base_url}/api/admin/task/copy/done");

    let (undone_res, done_res) = tokio::join!(
        client.get(&undone_url).header("Authorization", token).send(),
        client.get(&done_url).header("Authorization", token).send()
    );

    let parse_list = |body: Value, in_done: bool| -> Vec<OpenListCopyTaskSnapshot> {
        let mut list = Vec::new();
        let arr_opt = body
            .get("data")
            .and_then(|v| v.as_array())
            .or_else(|| body.pointer("/data/content").and_then(|v| v.as_array()));
        if let Some(arr) = arr_opt {
            for t in arr {
                let id = t
                    .get("id")
                    .and_then(|v| {
                        v.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .unwrap_or_default();
                if id.is_empty() {
                    continue;
                }
                let name = t
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let progress = t
                    .get("progress")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(if in_done { 100.0 } else { 0.0 })
                    .clamp(0.0, 100.0);
                let status_text = t
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let error = t
                    .get("error")
                    .or_else(|| t.get("err"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let state_num = t.get("state").and_then(|v| v.as_i64());
                let normalized_state = parse_openlist_task_state(t.get("state"), in_done, &error);
                list.push(OpenListCopyTaskSnapshot {
                    id,
                    name,
                    state_num,
                    normalized_state,
                    progress,
                    status_text,
                    error,
                    in_done,
                });
            }
        }
        list
    };

    let undone_vec = match undone_res {
        Ok(r) => r
            .json::<Value>()
            .await
            .map(|v| parse_list(v, false))
            .unwrap_or_default(),
        Err(e) => return Err(format!("轮询 /api/admin/task/copy/undone 失败: {e}")),
    };
    let done_vec = match done_res {
        Ok(r) => r
            .json::<Value>()
            .await
            .map(|v| parse_list(v, true))
            .unwrap_or_default(),
        Err(e) => return Err(format!("轮询 /api/admin/task/copy/done 失败: {e}")),
    };

    Ok((undone_vec, done_vec))
}

/// 主动取消 OpenList 后台残留的跨盘复制任务，防止用户点取消或回退直连后僵尸任务继续抢占带宽
pub(crate) async fn cancel_openlist_copy_tasks(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    task_ids: &[String],
) {
    let ids: Vec<String> = task_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if ids.is_empty() {
        return;
    }
    let batch_url = format!("{base_url}/api/admin/task/copy/cancel_some");
    if let Ok(resp) = tokio::time::timeout(
        Duration::from_secs(3),
        client
            .post(&batch_url)
            .header("Authorization", token)
            .json(&ids)
            .send(),
    )
    .await
    {
        if resp.is_ok() {
            return;
        }
    }
    for tid in ids {
        let url = format!(
            "{base_url}/api/admin/task/copy/cancel?tid={}",
            percent_encode_component(&tid)
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            client.post(&url).header("Authorization", token).send(),
        )
        .await;
    }
}

pub(crate) fn task_name_matches_item(task_name: &str, src_dir: &str, item_name: &str, dst_dir: &str) -> bool {
    if !task_name.contains(item_name) {
        return false;
    }
    let src_mount = src_dir.split('/').find(|s| !s.is_empty()).unwrap_or("");
    let dst_mount = dst_dir.split('/').find(|s| !s.is_empty()).unwrap_or("");
    (src_mount.is_empty() || task_name.contains(src_mount))
        && (dst_mount.is_empty() || task_name.contains(dst_mount))
}

// ============================================================================
// 国内外智能分流源端客户端 + 4MB 分块流式桥接兜底（临时文件严格落在 F:\CloudGlass\data\temp）
// ============================================================================

pub(crate) async fn extract_quark_mount_cookie_pub(
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_path: &str,
) -> Option<String> {
    extract_quark_mount_cookie(local_client, base_url, token, src_path).await
}

async fn extract_quark_mount_cookie(
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_path: &str,
) -> Option<String> {
    let resp = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", token)
        .send()
        .await
        .ok()?;
    let body: Value = resp.json().await.ok()?;
    let arr = body.pointer("/data/content")?.as_array()?;
    let clean_src = normalize_cloud_path(src_path);
    for item in arr {
        let mp = item.get("mount_path").and_then(|v| v.as_str()).unwrap_or("");
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if (driver.eq_ignore_ascii_case("quark") || mp.starts_with("/quark"))
            && (clean_src == mp || clean_src.starts_with(&format!("{mp}/")))
        {
            if let Some(add_str) = item.get("addition").and_then(|v| v.as_str()) {
                if let Ok(add_json) = serde_json::from_str::<Value>(add_str) {
                    if let Some(ck) = add_json.get("cookie").and_then(|v| v.as_str()) {
                        let trimmed = ck.trim();
                        if !trimmed.is_empty() {
                            return Some(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn build_source_stream_client_for_drive(
    drive_kind: &CloudDriveKind,
    effective_proxy: Option<&str>,
    extra_headers: HeaderMap,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .tcp_nodelay(true)
        .user_agent(DESKTOP_CHROME_UA)
        .default_headers(extra_headers);

    match drive_kind {
        // 阿里云盘与夸克网盘及国内盘：强制直连，严禁经过本地海外代理
        CloudDriveKind::Aliyun
        | CloudDriveKind::Quark
        | CloudDriveKind::Baidu
        | CloudDriveKind::Pan123
        | CloudDriveKind::Pan115
        | CloudDriveKind::Tianyi => {
            builder = builder.no_proxy();
        }
        // Google Drive 及海外盘：严格走本地代理（若系统/设置开启了本地代理）
        CloudDriveKind::Gdrive | CloudDriveKind::Onedrive | CloudDriveKind::Pikpak => {
            if let Some(px_url) = effective_proxy.filter(|s| !s.trim().is_empty()) {
                let px = reqwest::Proxy::all(px_url.trim())
                    .map_err(|e| format!("配置源端代理失败 ({px_url}): {e}"))?;
                builder = builder.proxy(px);
            } else {
                builder = builder.no_proxy();
            }
        }
        _ => {
            builder = builder.no_proxy();
        }
    }

    builder
        .build()
        .map_err(|e| format!("构建源端分流客户端失败: {e}"))
}

pub(crate) async fn open_routed_cloud_source_response(
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    effective_proxy: Option<&str>,
    src_path: &str,
    drive_kind: &CloudDriveKind,
) -> Result<(reqwest::Response, u64), String> {
    let clean_src = normalize_cloud_path(src_path);
    let get_resp = local_client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": clean_src, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("查询源文件元数据失败 ({clean_src}): {e}"))?;

    let get_body: Value = get_resp
        .json()
        .await
        .map_err(|e| format!("解析源文件元数据失败: {e}"))?;
    let code = get_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = get_body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("源文件不可访问");
        return Err(format!("读取源文件信息失败 ({code}): {msg}"));
    }

    let size = get_body
        .pointer("/data/size")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let sign = get_body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let raw_url = get_body
        .pointer("/data/raw_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_CHROME_UA));

    // 注入各网盘必需的防盗链 Referer / Origin / 驱动下发 Header
    match drive_kind {
        CloudDriveKind::Aliyun => {
            headers.insert(
                REFERER,
                HeaderValue::from_static("https://www.aliyundrive.com/"),
            );
            headers.insert(
                ORIGIN,
                HeaderValue::from_static("https://www.aliyundrive.com"),
            );
        }
        CloudDriveKind::Quark => {
            headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
            headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
            if let Some(ck) =
                extract_quark_mount_cookie(local_client, base_url, token, &clean_src).await
            {
                if let Ok(hv) = HeaderValue::from_str(&ck) {
                    headers.insert(reqwest::header::COOKIE, hv);
                }
            }
        }
        CloudDriveKind::Baidu => {
            headers.insert(REFERER, HeaderValue::from_static("https://pan.baidu.com/"));
        }
        _ => {}
    }

    if let Some(hdr_obj) = get_body.pointer("/data/header").and_then(|v| v.as_object()) {
        for (k, v) in hdr_obj {
            if let Ok(hname) = HeaderName::from_bytes(k.as_bytes()) {
                if let Some(s) = v.as_str() {
                    if let Ok(hval) = HeaderValue::from_str(s) {
                        headers.insert(hname, hval);
                    }
                } else if let Some(arr) = v.as_array() {
                    if let Some(first_str) = arr.first().and_then(|x| x.as_str()) {
                        if let Ok(hval) = HeaderValue::from_str(first_str) {
                            headers.insert(hname, hval);
                        }
                    }
                }
            }
        }
    }

    // 0. 对于远程电脑 (`/computer`)，优先直接连接电脑端 OpenList 原生直链，彻底绕过手机端 OpenList `/d/computer` 二次代理拷贝
    if matches!(drive_kind, CloudDriveKind::Computer) {
        if let Ok(resolved) = crate::computer_pull::resolve_computer_or_local_source(
            local_client,
            base_url,
            token,
            &clean_src,
            size,
        )
        .await
        {
            let req_client_builder = reqwest::Client::builder()
                .no_proxy()
                .tcp_nodelay(true)
                .tcp_keepalive(Duration::from_secs(20))
                .connect_timeout(Duration::from_secs(12))
                .user_agent(DESKTOP_CHROME_UA);
            if let Ok(direct_client) = req_client_builder.build() {
                let mut req = direct_client.get(&resolved.download_url);
                if let Some(ref auth) = resolved.auth_header {
                    req = req.header(reqwest::header::AUTHORIZATION, auth);
                }
                if let Ok(Ok(resp)) =
                    tokio::time::timeout(Duration::from_secs(18), req.send()).await
                {
                    if resp.status().is_success() {
                        let final_sz = if resolved.exact_size > 0 {
                            resolved.exact_size
                        } else if size > 0 {
                            size
                        } else {
                            resp.content_length().unwrap_or(0)
                        };
                        return Ok((resp, final_sz));
                    }
                }
            }
        }
    }

    // 1. 全网盘优先直连 raw_url（覆盖阿里/夸克/百度/123/115/天翼/GDrive），彻底绕开 OpenList web_proxy 慢速中转
    if matches!(
        drive_kind,
        CloudDriveKind::Aliyun
            | CloudDriveKind::Quark
            | CloudDriveKind::Baidu
            | CloudDriveKind::Pan123
            | CloudDriveKind::Pan115
            | CloudDriveKind::Tianyi
            | CloudDriveKind::Gdrive
    ) && !raw_url.is_empty()
    {
        let direct_client =
            crate::fast_transfer::pooled_client_for_drive(drive_kind, effective_proxy)?;
        if let Ok(resp) = direct_client
            .get(raw_url)
            .headers(headers.clone())
            .send()
            .await
        {
            if resp.status().is_success() {
                let final_sz = if size > 0 {
                    size
                } else {
                    resp.content_length().unwrap_or(0)
                };
                return Ok((resp, final_sz));
            }
        }
    }

    // 2. 通过本地回环 `/d/...` 流地址读取（注意：302 跳转至阿里云/夸克/Google CDN 时依然携带正确分流代理与 Referer/UA）
    let encoded_src = encode_cloud_path_for_url(&clean_src);
    let local_dl_url = if sign.is_empty() {
        format!("{base_url}/d/{encoded_src}")
    } else {
        format!(
            "{base_url}/d/{encoded_src}?sign={}",
            percent_encode_component(sign)
        )
    };

    // 注意：请求 127.0.0.1 时不能让海外 HTTP 代理拦截 127.0.0.1，因此先不自动跟随重定向拿到 302 Location，再按目标域名分流！
    let no_redir_local = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .default_headers(headers.clone())
        .build()
        .map_err(|e| format!("初始化本地回环读取器失败: {e}"))?;

    let first_hop = no_redir_local
        .get(&local_dl_url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("连接本地 OpenList 流网关失败: {e}"))?;

    if first_hop.status().is_redirection() {
        if let Some(loc) = first_hop
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
        {
            let routed_client =
                build_source_stream_client_for_drive(drive_kind, effective_proxy, headers)?;
            let redirected_resp = routed_client
                .get(loc)
                .send()
                .await
                .map_err(|e| format!("连接源网盘数据流失败: {e}"))?;
            if redirected_resp.status().is_success() {
                let final_sz = if size > 0 {
                    size
                } else {
                    redirected_resp.content_length().unwrap_or(0)
                };
                return Ok((redirected_resp, final_sz));
            }
            return Err(format!(
                "源网盘拒绝读取数据流: HTTP {}",
                redirected_resp.status()
            ));
        }
    }

    if first_hop.status().is_success() {
        let final_sz = if size > 0 {
            size
        } else {
            first_hop.content_length().unwrap_or(0)
        };
        return Ok((first_hop, final_sz));
    }

    Err(format!("源端拒绝流读取: HTTP {}", first_hop.status()))
}

// ============================================================================
// 异步流式文件上传包装器（tokio::fs::File -> 4MB 步进 + 实时进度回调 -> PUT /api/fs/put）
// ============================================================================

struct ProgressFileStream {
    reader: tokio_util::io::ReaderStream<tokio::fs::File>,
    item_id: String,
    base_bytes: u64,
    sent_bytes: u64,
    total_bytes: u64,
    dst_full_path: String,
    app: Option<AppHandle>,
    speed_meter: Arc<StdMutex<crate::gdrive_direct::SlidingSpeedMeter>>,
    last_emit: Instant,
}

impl ProgressFileStream {
    fn new(
        file: tokio::fs::File,
        item_id: String,
        base_bytes: u64,
        total_bytes: u64,
        dst_full_path: String,
        app: Option<AppHandle>,
    ) -> Self {
        Self {
            reader: tokio_util::io::ReaderStream::with_capacity(file, 1024 * 1024),
            item_id,
            base_bytes,
            sent_bytes: 0,
            total_bytes,
            dst_full_path,
            app,
            speed_meter: Arc::new(StdMutex::new(crate::gdrive_direct::SlidingSpeedMeter::new())),
            last_emit: Instant::now() - Duration::from_millis(200),
        }
    }
}

impl futures_util::Stream for ProgressFileStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.reader).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                let len = chunk.len() as u64;
                self.sent_bytes = self.sent_bytes.saturating_add(len);
                let bps = self
                    .speed_meter
                    .lock()
                    .ok()
                    .map(|mut m| m.record_and_compute(len))
                    .unwrap_or(0);

                if self.last_emit.elapsed() >= Duration::from_millis(110) {
                    self.last_emit = Instant::now();
                    let cur = self.base_bytes.saturating_add(self.sent_bytes);
                    let pct = if self.total_bytes > 0 {
                        ((cur as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 99.5)
                    } else {
                        50.0
                    };
                    emit_item_progress(
                        self.app.as_ref(),
                        StagingProgressEvent {
                            item_id: self.item_id.clone(),
                            state: "running".to_string(),
                            progress_pct: pct,
                            transferred_bytes: cur,
                            total_bytes: self.total_bytes,
                            speed_bps: bps,
                            message: Some("正在流式写入目标网盘...".to_string()),
                            error: None,
                            dst_full_path: Some(self.dst_full_path.clone()),
                        },
                    );
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            other => other,
        }
    }
}

/// 使用 `tokio::fs::File` 异步文件流执行 `PUT /api/fs/put`（严格携带 `Authorization`、`File-Path: encodeURIComponent(dstFullPath)`、`Content-Type: application/octet-stream`）
async fn put_local_file_stream_to_openlist(
    transfer_engine: &Arc<TransferEngine>,
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    effective_proxy: Option<&str>,
    item_id: &str,
    local_file_path: &Path,
    final_dst_full_path: &str,
    base_bytes: u64,
    grand_total_bytes: u64,
    app: Option<&AppHandle>,
) -> Result<u64, String> {
    let meta = tokio::fs::metadata(local_file_path)
        .await
        .map_err(|e| format!("读取本地文件元数据失败: {e}"))?;
    let exact_size = meta.len();

    // 若目标位于任意 GoogleDrive 挂载（含 /gdrive、/gdrive-2 等多实例），优先走 Rust HTTP/1.1 Resumable 高速直传
    if CloudDriveKind::from_driver_or_path("", final_dst_full_path) == CloudDriveKind::Gdrive
        && exact_size > 0
    {
        let dst_parent = match final_dst_full_path.rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(idx) => final_dst_full_path[..idx].to_string(),
        };
        let desired_name = final_dst_full_path
            .rsplit_once('/')
            .map(|(_, n)| n)
            .unwrap_or(final_dst_full_path);
        let (_tx, mut dummy_rx) = watch::channel(crate::transfer::ControlSignal::Running);
        if let Ok(Some(Some((_p, sz)))) = crate::gdrive_direct::try_upload_local_file_to_gdrive_direct(
            transfer_engine,
            item_id,
            local_client,
            base_url,
            token,
            effective_proxy,
            local_file_path,
            &dst_parent,
            desired_name,
            ConflictPolicy::Overwrite,
            base_bytes,
            &mut dummy_rx,
        )
        .await
        {
            return Ok(sz);
        }
    }

    let upload_client = crate::fast_transfer::pooled_local_loopback_client()?;

    let encoded_file_path = percent_encode_component(final_dst_full_path);
    let put_url = format!("{base_url}/api/fs/put");

    if exact_size == 0 {
        let resp = upload_client
            .put(&put_url)
            .header("Authorization", token)
            .header("File-Path", encoded_file_path)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", 0)
            .header("As-Task", "false")
            .body(Vec::<u8>::new())
            .send()
            .await
            .map_err(|e| format!("上传空文件失败: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析上传响应失败: {e}"))?;
        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("上传被拒绝");
            return Err(format!("写入目标网盘失败 ({code}): {msg}"));
        }
        return Ok(0);
    }

    let file = tokio::fs::File::open(local_file_path)
        .await
        .map_err(|e| format!("打开本地文件流失败: {e}"))?;

    let total_for_ev = if grand_total_bytes > 0 {
        grand_total_bytes
    } else {
        exact_size
    };
    let stream = ProgressFileStream::new(
        file,
        item_id.to_string(),
        base_bytes,
        total_for_ev,
        final_dst_full_path.to_string(),
        app.cloned(),
    );

    let resp = upload_client
        .put(&put_url)
        .header("Authorization", token)
        .header("File-Path", encoded_file_path)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", exact_size)
        .header("As-Task", "false")
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .map_err(|e| format!("流式 PUT /api/fs/put 请求中断: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 PUT /api/fs/put 响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("上传被目标网盘拒绝");
        return Err(format!("目标网盘写入失败 ({code}): {msg}"));
    }

    // 穿透缓存校验目标端真实落盘大小
    let dst_parent = match final_dst_full_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => final_dst_full_path[..idx].to_string(),
    };
    let _ = list_directory(local_client, base_url, token, &dst_parent, true).await;
    let check_resp = local_client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": final_dst_full_path, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("校验目标端文件状态失败: {e}"))?;
    if let Ok(check_body) = check_resp.json::<Value>().await {
        if check_body.get("code").and_then(|v| v.as_i64()) == Some(200) {
            if let Some(remote_sz) = check_body.pointer("/data/size").and_then(|v| v.as_u64()) {
                if remote_sz != exact_size {
                    return Err(format!(
                        "目标端落盘字节数校验不一致：远端 {remote_sz} B != 预期 {exact_size} B"
                    ));
                }
            }
        }
    }

    Ok(exact_size)
}

/// 单文件 4MB 分块流式桥接兜底：源端按对应网盘代理分流以 4MB 块流式落入 `F:\CloudGlass\data\temp`，随后流式 `PUT /api/fs/put`
#[allow(clippy::too_many_arguments)]
async fn bridge_single_cloud_file_4mb(
    transfer_engine: &Arc<TransferEngine>,
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    effective_proxy: Option<&str>,
    temp_dir: &Path,
    item_id: &str,
    src_full_path: &str,
    src_drive: &CloudDriveKind,
    final_dst_full_path: &str,
    conflict_policy: ConflictPolicy,
    app: Option<&AppHandle>,
) -> Result<(String, u64), String> {
    tokio::fs::create_dir_all(temp_dir)
        .await
        .map_err(|e| format!("初始化受控临时目录失败 ({}): {e}", temp_dir.display()))?;

    // 先尝试按源网盘分流策略打开源流；若遇 Google Docs/Sheets 等非二进制文件自动转换导出
    let (dl_resp, expected_hint) = match open_routed_cloud_source_response(
        local_client,
        base_url,
        token,
        effective_proxy,
        src_full_path,
        src_drive,
    )
    .await
    {
        Ok(pair) => pair,
        Err(open_err) => {
            match try_prepare_special_cloud_source(
                local_client,
                base_url,
                token,
                effective_proxy,
                src_full_path,
            )
            .await
            {
                Ok(Some(PreparedSpecialSource::InMemoryConverted {
                    final_file_name,
                    bytes,
                })) => {
                    let dst_parent = match final_dst_full_path.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(idx) => final_dst_full_path[..idx].to_string(),
                    };
                    let mut existing = HashSet::new();
                    if let Ok(ls) =
                        list_directory(local_client, base_url, token, &dst_parent, true).await
                    {
                        for it in ls.items {
                            existing.insert(it.name.to_ascii_lowercase());
                        }
                    }
                    let Some((converted_dst, _)) = resolve_conflict_target_path(
                        local_client,
                        base_url,
                        token,
                        &dst_parent,
                        &final_file_name,
                        &mut existing,
                        conflict_policy,
                    )
                    .await?
                    else {
                        return Ok((final_dst_full_path.to_string(), 0));
                    };

                    let rand_tag: u64 = rand::random();
                    let tmp_file_path =
                        temp_dir.join(format!("bridge_conv_{item_id}_{rand_tag:08x}.part"));
                    let _guard = TempFileGuard::new(tmp_file_path.clone());
                    tokio::fs::write(&tmp_file_path, &bytes)
                        .await
                        .map_err(|e| format!("写入临时转换缓冲文件失败: {e}"))?;

                    let sz = put_local_file_stream_to_openlist(
                        transfer_engine,
                        local_client,
                        base_url,
                        token,
                        effective_proxy,
                        item_id,
                        &tmp_file_path,
                        &converted_dst,
                        0,
                        bytes.len() as u64,
                        app,
                    )
                    .await?;
                    return Ok((converted_dst, sz));
                }
                Ok(Some(PreparedSpecialSource::DirectBinaryStream {
                    response,
                    exact_size,
                    ..
                })) => (response, exact_size),
                _ => return Err(open_err),
            }
        }
    };

    let rand_tag: u64 = rand::random();
    let temp_part_path = temp_dir.join(format!("bridge_{item_id}_{rand_tag:08x}.part"));
    let _guard = TempFileGuard::new(temp_part_path.clone());

    let mut temp_file = tokio::fs::File::create(&temp_part_path)
        .await
        .map_err(|e| format!("创建临时流式缓冲文件失败 ({}): {e}", temp_part_path.display()))?;

    // 严格以 4MB 聚合缓冲块流式写入 F:\CloudGlass\data\temp，严禁全量加载进内存
    let mut chunk_buf: Vec<u8> = Vec::with_capacity(STREAM_BRIDGE_CHUNK_BYTES);
    let mut byte_stream = dl_resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();
    let mut last_emit = Instant::now() - Duration::from_millis(200);

    while let Some(next_res) = tokio::time::timeout(Duration::from_secs(45), byte_stream.next())
        .await
        .map_err(|_| "源端流式读取超时（45 秒无数据响应）".to_string())?
    {
        let piece = next_res.map_err(|e| format!("读取源网盘数据块中断: {e}"))?;
        let n = piece.len();
        downloaded = downloaded.saturating_add(n as u64);
        let bps = speed_meter.record_and_compute(n as u64);

        let mut offset = 0usize;
        while offset < n {
            let space = STREAM_BRIDGE_CHUNK_BYTES - chunk_buf.len();
            let take = space.min(n - offset);
            chunk_buf.extend_from_slice(&piece[offset..offset + take]);
            offset += take;

            if chunk_buf.len() >= STREAM_BRIDGE_CHUNK_BYTES {
                temp_file
                    .write_all(&chunk_buf)
                    .await
                    .map_err(|e| format!("写入 4MB 临时缓冲块失败: {e}"))?;
                chunk_buf.clear();
            }
        }

        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            // 下载阶段占总进度 0% ~ 50%，上传阶段占 50% ~ 100%
            let dl_pct = if expected_hint > 0 {
                ((downloaded as f64 / expected_hint as f64) * 50.0).clamp(0.0, 50.0)
            } else {
                25.0
            };
            emit_item_progress(
                app,
                StagingProgressEvent {
                    item_id: item_id.to_string(),
                    state: "running".to_string(),
                    progress_pct: dl_pct,
                    transferred_bytes: downloaded,
                    total_bytes: expected_hint,
                    speed_bps: bps,
                    message: Some("分流桥接：正在 4MB 分块拉取源端流...".to_string()),
                    error: None,
                    dst_full_path: Some(final_dst_full_path.to_string()),
                },
            );
        }
    }

    if !chunk_buf.is_empty() {
        temp_file
            .write_all(&chunk_buf)
            .await
            .map_err(|e| format!("刷入末尾缓冲块失败: {e}"))?;
        chunk_buf.clear();
    }
    temp_file
        .flush()
        .await
        .map_err(|e| format!("刷新临时缓冲文件失败: {e}"))?;
    drop(temp_file);

    if expected_hint > 0 && downloaded != expected_hint {
        return Err(format!(
            "源端流式读取字节不完整：已读 {downloaded} B != 预期 {expected_hint} B"
        ));
    }

    // 目标端流式 PUT /api/fs/put
    let uploaded_sz = put_local_file_stream_to_openlist(
        transfer_engine,
        local_client,
        base_url,
        token,
        effective_proxy,
        item_id,
        &temp_part_path,
        final_dst_full_path,
        0,
        downloaded,
        app,
    )
    .await?;

    Ok((final_dst_full_path.to_string(), uploaded_sz))
}

/// 递归桥接云端文件夹或单文件（包含 Move 模式在校验通过后的删源闭环）
#[allow(clippy::too_many_arguments)]
pub async fn bridge_cloud_entry_with_4mb_fallback(
    transfer_engine: &Arc<TransferEngine>,
    item: &CloudStagingEntryInput,
    dst_dir: &str,
    desired_dst_full_path: &str,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
    app: Option<&AppHandle>,
) -> Result<(String, u64), String> {
    let mgr_arc = transfer_engine.ol_manager_arc();
    wake_gdrive_if_involved(&mgr_arc, app, &[&item.full_path, dst_dir]).await;

    let (local_client, base_url, token, effective_proxy, temp_dir) = {
        let mut mgr = mgr_arc.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            mgr.resolved_proxy.effective_proxy.clone(),
            mgr.paths.temp_dir.clone(),
        )
    };

    transfer_engine.ensure_remote_dir_recursive(dst_dir).await?;

    if item.is_dir {
        // 严禁对 is_dir=true 的文件夹在前端或 Rust 层执行递归 list_directory + 流式下载上传兜底（防止主线程/大目录死锁）
        return Err(format!(
            "文件夹「{}」跨盘传输必须由 OpenList 服务端异步复制任务完成，已禁用本地递归流式兜底",
            item.name
        ));
    }

    let (actual_dst, sz) = bridge_single_cloud_file_4mb(
        transfer_engine,
        &local_client,
        &base_url,
        &token,
        effective_proxy.as_deref(),
        &temp_dir,
        &item.id,
        &item.full_path,
        &item.provider,
        desired_dst_full_path,
        conflict_policy,
        app,
    )
    .await?;

    if operation == TransferOperation::Move {
        let src_parent = validate_mounted_cloud_dir(&item.src_dir)?;
        let actual_dst_clean = normalize_cloud_path(&actual_dst);
        let (actual_dst_parent, actual_dst_name) = actual_dst_clean
            .rsplit_once('/')
            .map(|(p, n)| (if p.is_empty() { "/" } else { p }, n))
            .unwrap_or((dst_dir, item.name.as_str()));
        let (report, deleted) = crate::cloud_copy_guard::safe_remove_source_after_verify(
            &local_client,
            &base_url,
            &token,
            &src_parent,
            &item.name,
            actual_dst_parent,
            actual_dst_name,
            false,
            TransferOperation::Move,
            None,
        )
        .await?;
        if !report.matched || !deleted {
            return Err(report.summary_message);
        }
    }
    Ok((actual_dst, sz))
}

// ============================================================================
// 非阻塞跨盘 Copy/Move 原子控制面（严格 15s 单次超时 · 零文件夹递归拉流 · 零死锁）
// ============================================================================

/// 1. 非阻塞提交 OpenList `POST /api/fs/copy`（严禁递归扫描源文件夹、严禁在命令内循环阻塞等待）
pub async fn submit_openlist_copy_batch(
    transfer_engine: &Arc<TransferEngine>,
    src_dir: String,
    dst_dir: String,
    items: Vec<CloudStagingEntryInput>,
    conflict_policy: ConflictPolicy,
    existing_dst_names: Option<Vec<String>>,
    app: Option<AppHandle>,
) -> Result<OpenListCopySubmitResponse, String> {
    let clean_src_dir = validate_mounted_cloud_dir(&src_dir)?;
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;

    if clean_src_dir == clean_dst_dir {
        return Err(format!(
            "源目录与目标目录相同 ({clean_src_dir})，无需原地复制/移动"
        ));
    }
    if items.is_empty() {
        return Ok(OpenListCopySubmitResponse {
            before_task_ids: Vec::new(),
            items: Vec::new(),
        });
    }

    let mgr_arc = transfer_engine.ol_manager_arc();
    wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&clean_src_dir, &clean_dst_dir]).await;

    let (_short_client, base_url, token) = {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await?
    };
    let control_client = build_openlist_control_client()?;

    // 冲突检测严格只看目标目录顶层列表：优先直接复用前端当前目录缓存，连额外请求都不必发！
    let mut existing_names_lower: HashSet<String> = HashSet::new();
    match existing_dst_names {
        Some(cached_names) => {
            for n in cached_names {
                if !n.trim().is_empty() {
                    existing_names_lower.insert(n.trim().to_ascii_lowercase());
                }
            }
        }
        None => {
            if let Ok(Ok(dst_listing)) = tokio::time::timeout(
                Duration::from_secs(15),
                list_directory(&control_client, &base_url, &token, &clean_dst_dir, false),
            )
            .await
            {
                for entry in dst_listing.items {
                    existing_names_lower.insert(entry.name.to_ascii_lowercase());
                }
            }
        }
    }

    // 拍下提交前已存在的任务 ID 快照，便于前端精准匹配本次新创建的 OpenList Copy 任务
    let before_task_ids: Vec<String> = match tokio::time::timeout(
        Duration::from_secs(6),
        fetch_openlist_copy_tasks(&control_client, &base_url, &token),
    )
    .await
    {
        Ok(Ok((u, d))) => u.into_iter().chain(d.into_iter()).map(|t| t.id).collect(),
        _ => Vec::new(),
    };

    let mut submitted: Vec<OpenListCopySubmittedItem> = Vec::new();
    let mut direct_copy_items: Vec<CloudStagingEntryInput> = Vec::new();
    let mut renamed_copy_items: Vec<(CloudStagingEntryInput, String)> = Vec::new();

    for item in items {
        let item_src_dir = match validate_mounted_cloud_dir(&item.src_dir) {
            Ok(d) => d,
            Err(e) => {
                submitted.push(OpenListCopySubmittedItem {
                    item_id: item.id,
                    state: "failed".to_string(),
                    task_id: None,
                    copy_dst_dir: clean_dst_dir.clone(),
                    final_dst_dir: clean_dst_dir.clone(),
                    rename_to: None,
                    temp_sub_dir: None,
                    error: Some(e),
                });
                continue;
            }
        };

        if item_src_dir != clean_src_dir {
            submitted.push(OpenListCopySubmittedItem {
                item_id: item.id,
                state: "failed".to_string(),
                task_id: None,
                copy_dst_dir: clean_dst_dir.clone(),
                final_dst_dir: clean_dst_dir.clone(),
                rename_to: None,
                temp_sub_dir: None,
                error: Some(format!("分组源目录不一致: {item_src_dir} != {clean_src_dir}")),
            });
            continue;
        }

        // 防止将文件夹移入其自身或子目录
        let raw_src_full = normalize_cloud_path(&item.full_path);
        if item.is_dir
            && (clean_dst_dir == raw_src_full
                || clean_dst_dir.starts_with(&format!("{raw_src_full}/")))
        {
            submitted.push(OpenListCopySubmittedItem {
                item_id: item.id,
                state: "failed".to_string(),
                task_id: None,
                copy_dst_dir: clean_dst_dir.clone(),
                final_dst_dir: clean_dst_dir.clone(),
                rename_to: None,
                temp_sub_dir: None,
                error: Some(format!("不能将文件夹「{}」保存到其自身或子目录内", item.name)),
            });
            continue;
        }

        let item_lower = item.name.trim().to_ascii_lowercase();
        let has_top_conflict = existing_names_lower.contains(&item_lower);

        if has_top_conflict {
            match conflict_policy {
                ConflictPolicy::Skip => {
                    submitted.push(OpenListCopySubmittedItem {
                        item_id: item.id,
                        state: "skipped".to_string(),
                        task_id: None,
                        copy_dst_dir: clean_dst_dir.clone(),
                        final_dst_dir: clean_dst_dir.clone(),
                        rename_to: None,
                        temp_sub_dir: None,
                        error: None,
                    });
                    continue;
                }
                ConflictPolicy::Overwrite => {
                    let _ = remove_entries(
                        &control_client,
                        &base_url,
                        &token,
                        &clean_dst_dir,
                        vec![item.name.clone()],
                    )
                    .await;
                    direct_copy_items.push(item);
                    continue;
                }
                ConflictPolicy::Rename => {
                    match compute_non_conflicting_name(
                        &item.name,
                        &mut existing_names_lower,
                        item.is_dir,
                    ) {
                        Ok((new_name, true)) => {
                            renamed_copy_items.push((item, new_name));
                        }
                        Ok((_, false)) => {
                            direct_copy_items.push(item);
                        }
                        Err(err) => {
                            submitted.push(OpenListCopySubmittedItem {
                                item_id: item.id,
                                state: "failed".to_string(),
                                task_id: None,
                                copy_dst_dir: clean_dst_dir.clone(),
                                final_dst_dir: clean_dst_dir.clone(),
                                rename_to: None,
                                temp_sub_dir: None,
                                error: Some(err),
                            });
                        }
                    }
                    continue;
                }
            }
        }

        existing_names_lower.insert(item_lower);
        direct_copy_items.push(item);
    }

    // 批量提交常规直接 Copy 项：POST /api/fs/copy { src_dir, dst_dir, names }
    if !direct_copy_items.is_empty() {
        let names: Vec<String> = direct_copy_items.iter().map(|it| it.name.clone()).collect();
        let copy_res = control_client
            .post(format!("{base_url}/api/fs/copy"))
            .header("Authorization", &token)
            .json(&json!({
                "src_dir": clean_src_dir,
                "dst_dir": clean_dst_dir,
                "names": names,
            }))
            .send()
            .await;

        match copy_res {
            Ok(resp) => match resp.json::<Value>().await {
                Ok(body) => {
                    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                    if code == 200 {
                        let tasks_arr = body
                            .pointer("/data/tasks")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();

                        for (idx, it) in direct_copy_items.into_iter().enumerate() {
                            let tid = tasks_arr.get(idx).and_then(|t_val| {
                                t_val.get("id").and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                                })
                            });
                            submitted.push(OpenListCopySubmittedItem {
                                item_id: it.id,
                                state: "queued".to_string(),
                                task_id: tid.filter(|s| !s.is_empty()),
                                copy_dst_dir: clean_dst_dir.clone(),
                                final_dst_dir: clean_dst_dir.clone(),
                                rename_to: None,
                                temp_sub_dir: None,
                                error: None,
                            });
                        }
                    } else {
                        let msg = body
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("OpenList 拒绝创建跨盘复制任务");
                        let diag = format_diagnostic_error(msg);
                        for it in direct_copy_items {
                            submitted.push(OpenListCopySubmittedItem {
                                item_id: it.id,
                                state: "failed".to_string(),
                                task_id: None,
                                copy_dst_dir: clean_dst_dir.clone(),
                                final_dst_dir: clean_dst_dir.clone(),
                                rename_to: None,
                                temp_sub_dir: None,
                                error: Some(diag.clone()),
                            });
                        }
                    }
                }
                Err(e) => {
                    let diag = format_diagnostic_error(&format!("解析 /api/fs/copy 响应失败: {e}"));
                    for it in direct_copy_items {
                        submitted.push(OpenListCopySubmittedItem {
                            item_id: it.id,
                            state: "failed".to_string(),
                            task_id: None,
                            copy_dst_dir: clean_dst_dir.clone(),
                            final_dst_dir: clean_dst_dir.clone(),
                            rename_to: None,
                            temp_sub_dir: None,
                            error: Some(diag.clone()),
                        });
                    }
                }
            },
            Err(e) => {
                let diag = format_diagnostic_error(&format!("提交 /api/fs/copy 超时或失败: {e}"));
                for it in direct_copy_items {
                    submitted.push(OpenListCopySubmittedItem {
                        item_id: it.id,
                        state: "failed".to_string(),
                        task_id: None,
                        copy_dst_dir: clean_dst_dir.clone(),
                        final_dst_dir: clean_dst_dir.clone(),
                        rename_to: None,
                        temp_sub_dir: None,
                        error: Some(diag.clone()),
                    });
                }
            }
        }
    }

    // 顶层同名且策略为“自动重命名”的项：使用轻量同盘临时子目录 + OpenList 服务端 POST /api/fs/copy，
    // 复制成功后同盘 O(1) 改名并移回目标目录（绝不遍历源文件夹、绝不走本地拉流兜底）
    for (it, new_name) in renamed_copy_items {
        let rand_tag: u32 = rand::random();
        let temp_dir_name = format!(".cg_rn_{rand_tag:08x}");
        let temp_sub_dir = join_cloud_path(&clean_dst_dir, &temp_dir_name);

        if let Err(mk_err) = make_directory(&control_client, &base_url, &token, &temp_sub_dir).await
        {
            submitted.push(OpenListCopySubmittedItem {
                item_id: it.id,
                state: "failed".to_string(),
                task_id: None,
                copy_dst_dir: temp_sub_dir,
                final_dst_dir: clean_dst_dir.clone(),
                rename_to: Some(new_name),
                temp_sub_dir: None,
                error: Some(format_diagnostic_error(&format!(
                    "创建自动重命名临时目录失败: {mk_err}"
                ))),
            });
            continue;
        }

        let copy_res = control_client
            .post(format!("{base_url}/api/fs/copy"))
            .header("Authorization", &token)
            .json(&json!({
                "src_dir": clean_src_dir,
                "dst_dir": temp_sub_dir,
                "names": [it.name],
            }))
            .send()
            .await;

        match copy_res {
            Ok(resp) => match resp.json::<Value>().await {
                Ok(body) => {
                    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                    if code == 200 {
                        let tid = body
                            .pointer("/data/tasks/0/id")
                            .and_then(|v| {
                                v.as_str()
                                    .map(|s| s.to_string())
                                    .or_else(|| v.as_i64().map(|n| n.to_string()))
                            })
                            .filter(|s| !s.is_empty());
                        submitted.push(OpenListCopySubmittedItem {
                            item_id: it.id,
                            state: "queued".to_string(),
                            task_id: tid,
                            copy_dst_dir: temp_sub_dir.clone(),
                            final_dst_dir: clean_dst_dir.clone(),
                            rename_to: Some(new_name),
                            temp_sub_dir: Some(temp_sub_dir),
                            error: None,
                        });
                    } else {
                        let _ = remove_entries(
                            &control_client,
                            &base_url,
                            &token,
                            &clean_dst_dir,
                            vec![temp_dir_name],
                        )
                        .await;
                        let msg = body
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("OpenList 拒绝创建重命名复制任务");
                        submitted.push(OpenListCopySubmittedItem {
                            item_id: it.id,
                            state: "failed".to_string(),
                            task_id: None,
                            copy_dst_dir: clean_dst_dir.clone(),
                            final_dst_dir: clean_dst_dir.clone(),
                            rename_to: Some(new_name),
                            temp_sub_dir: None,
                            error: Some(format_diagnostic_error(msg)),
                        });
                    }
                }
                Err(e) => {
                    let _ = remove_entries(
                        &control_client,
                        &base_url,
                        &token,
                        &clean_dst_dir,
                        vec![temp_dir_name],
                    )
                    .await;
                    submitted.push(OpenListCopySubmittedItem {
                        item_id: it.id,
                        state: "failed".to_string(),
                        task_id: None,
                        copy_dst_dir: clean_dst_dir.clone(),
                        final_dst_dir: clean_dst_dir.clone(),
                        rename_to: Some(new_name),
                        temp_sub_dir: None,
                        error: Some(format_diagnostic_error(&format!(
                            "解析重命名 /api/fs/copy 响应失败: {e}"
                        ))),
                    });
                }
            },
            Err(e) => {
                let _ = remove_entries(
                    &control_client,
                    &base_url,
                    &token,
                    &clean_dst_dir,
                    vec![temp_dir_name],
                )
                .await;
                submitted.push(OpenListCopySubmittedItem {
                    item_id: it.id,
                    state: "failed".to_string(),
                    task_id: None,
                    copy_dst_dir: clean_dst_dir.clone(),
                    final_dst_dir: clean_dst_dir.clone(),
                    rename_to: Some(new_name),
                    temp_sub_dir: None,
                    error: Some(format_diagnostic_error(&format!(
                        "提交重命名 /api/fs/copy 超时或失败: {e}"
                    ))),
                });
            }
        }
    }

    Ok(OpenListCopySubmitResponse {
        before_task_ids,
        items: submitted,
    })
}

/// 2. 单次轻量查询 `/api/admin/task/copy/undone` 与 `/api/admin/task/copy/done`（严格 15s 超时，由前端 2000ms 单例 setTimeout 驱动）
pub async fn poll_openlist_copy_tasks_once(
    transfer_engine: &Arc<TransferEngine>,
) -> Result<OpenListCopyPollResponse, String> {
    let mgr_arc = transfer_engine.ol_manager_arc();
    let (_short_client, base_url, token) = {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await?
    };
    let control_client = build_openlist_control_client()?;

    let (undone, done) = fetch_openlist_copy_tasks(&control_client, &base_url, &token).await?;
    let tasks = undone
        .into_iter()
        .chain(done.into_iter())
        .map(|t| OpenListCopyTaskDto {
            id: t.id,
            name: t.name,
            state_num: t.state_num,
            normalized_state: t.normalized_state,
            progress: t.progress,
            status_text: t.status_text,
            error: t.error,
            in_done: t.in_done,
        })
        .collect();

    Ok(OpenListCopyPollResponse { tasks })
}

/// 3. Copy 明确进入 `state === 2` 成功态后的安全收尾（如有重命名临时子目录则同盘改名移回；若为 Move 则删除源盘文件）
pub async fn finalize_cloud_move_item(
    transfer_engine: &Arc<TransferEngine>,
    src_dir: String,
    dst_dir: String,
    item_name: String,
    operation: TransferOperation,
    temp_sub_dir: Option<String>,
    rename_to: Option<String>,
) -> Result<StagingFinalizeResult, String> {
    let clean_src_dir = validate_mounted_cloud_dir(&src_dir)?;
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;

    let mgr_arc = transfer_engine.ol_manager_arc();
    let (_short_client, base_url, token) = {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await?
    };
    let control_client = build_openlist_control_client()?;

    let final_name = rename_to
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&item_name)
        .to_string();

    // 若使用了自动重命名临时目录：先同盘改名 -> 同盘 move 回目标目录 -> 删除临时空目录
    if let Some(tmp_dir_raw) = temp_sub_dir.filter(|s| !s.trim().is_empty()) {
        let clean_tmp = validate_mounted_cloud_dir(&tmp_dir_raw)?;
        let copied_in_tmp = join_cloud_path(&clean_tmp, &item_name);

        if final_name != item_name {
            rename_entry(
                &control_client,
                &base_url,
                &token,
                &copied_in_tmp,
                &final_name,
            )
            .await
            .map_err(|e| format!("复制已完成，但重命名目标项失败（源盘文件已安全保留）: {e}"))?;
        }

        // 同存储驱动内 O(1) 移回目标目录
        let mv_resp = control_client
            .post(format!("{base_url}/api/fs/move"))
            .header("Authorization", &token)
            .json(&json!({
                "src_dir": clean_tmp,
                "dst_dir": clean_dst_dir,
                "names": [final_name],
            }))
            .send()
            .await
            .map_err(|e| format!("复制已完成，但移回目标目录请求失败（源盘文件已安全保留）: {e}"))?;

        let mv_body: Value = mv_resp
            .json()
            .await
            .map_err(|e| format!("解析同盘归位响应失败（源盘文件已安全保留）: {e}"))?;
        let mv_code = mv_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if mv_code != 200 {
            let msg = mv_body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("同盘归位失败");
            return Err(format!(
                "复制已完成，但移回目标目录失败（源盘文件已安全保留）: {msg}"
            ));
        }

        // 清理临时空目录（失败不影响业务完成）
        if let Some(tmp_leaf) = clean_tmp.rsplit('/').next().filter(|s| !s.is_empty()) {
            let _ = remove_entries(
                &control_client,
                &base_url,
                &token,
                &clean_dst_dir,
                vec![tmp_leaf.to_string()],
            )
            .await;
        }
    }

    let final_dst_path = join_cloud_path(&clean_dst_dir, &final_name);

    // 不可绕过的保命底线：删源前必须强制执行 refresh: true 双端对账（含空目录熔断与逐文件字节校验）！
    let src_parent_listing =
        list_directory(&control_client, &base_url, &token, &clean_src_dir, true).await?;
    let Some(src_entry) = src_parent_listing
        .items
        .iter()
        .find(|e| e.name == item_name)
    else {
        return Err(format!(
            "安全拦截：刷新源目录后未找到「{item_name}」，已中止删源以防误操作"
        ));
    };

    let (report, source_deleted) = crate::cloud_copy_guard::safe_remove_source_after_verify(
        &control_client,
        &base_url,
        &token,
        &clean_src_dir,
        &item_name,
        &clean_dst_dir,
        &final_name,
        src_entry.is_dir,
        operation,
        None,
    )
    .await?;

    if !report.matched || report.empty_dst_circuit_break || report.failed_files > 0 {
        return Err(report.summary_message);
    }

    Ok(StagingFinalizeResult {
        ok: true,
        source_deleted,
        final_dst_path,
        error: None,
    })
}

// ============================================================================
// 通道 A 主入口：按 `srcDir` 分组提交 `/api/fs/copy` + 异步队列真实状态轮询 + 自动流式兜底
// ============================================================================

pub async fn save_cloud_staging_group(
    transfer_engine: &Arc<TransferEngine>,
    src_dir: String,
    dst_dir: String,
    items: Vec<CloudStagingEntryInput>,
    operation: TransferOperation,
    conflict_policy: ConflictPolicy,
    app: Option<AppHandle>,
) -> Result<Vec<StagingItemOutcome>, String> {
    let clean_src_dir = validate_mounted_cloud_dir(&src_dir)?;
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;

    if clean_src_dir == clean_dst_dir {
        return Err(format!(
            "源目录与目标目录相同 ({clean_src_dir})，已拦截原地复制/移动"
        ));
    }
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mgr_arc = transfer_engine.ol_manager_arc();
    wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&clean_src_dir, &clean_dst_dir]).await;
    transfer_engine
        .ensure_remote_dir_recursive(&clean_dst_dir)
        .await?;

    let (local_client, base_url, token) = {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await?
    };

    let mut existing_names_lower = HashSet::new();
    if let Ok(dst_listing) =
        list_directory(&local_client, &base_url, &token, &clean_dst_dir, true).await
    {
        for entry in dst_listing.items {
            existing_names_lower.insert(entry.name.to_ascii_lowercase());
        }
    }

    let mut outcomes: HashMap<String, StagingItemOutcome> = HashMap::new();
    let mut copy_batch: Vec<(CloudStagingEntryInput, String)> = Vec::new();
    let mut direct_bridge_batch: Vec<(CloudStagingEntryInput, String)> = Vec::new();

    for item in items {
        let item_src_dir = validate_mounted_cloud_dir(&item.src_dir)?;
        if item_src_dir != clean_src_dir {
            return Err(format!(
                "分组目录不一致: {} != {}",
                item_src_dir, clean_src_dir
            ));
        }

        // 防止将文件夹移入其自身或子目录
        let raw_src_full = normalize_cloud_path(&item.full_path);
        if item.is_dir
            && (clean_dst_dir == raw_src_full
                || clean_dst_dir.starts_with(&format!("{raw_src_full}/")))
        {
            let err_msg = format!(
                "不能将文件夹「{}」保存到其自身或子目录内",
                item.name
            );
            emit_item_progress(
                app.as_ref(),
                StagingProgressEvent {
                    item_id: item.id.clone(),
                    state: "failed".to_string(),
                    progress_pct: 0.0,
                    transferred_bytes: 0,
                    total_bytes: item.size,
                    speed_bps: 0,
                    message: None,
                    error: Some(err_msg.clone()),
                    dst_full_path: None,
                },
            );
            outcomes.insert(
                item.id.clone(),
                StagingItemOutcome {
                    id: item.id,
                    state: "failed".to_string(),
                    dst_full_path: None,
                    transferred_bytes: 0,
                    used_rust_fallback: false,
                    error: Some(err_msg),
                },
            );
            continue;
        }

        match resolve_conflict_target_path(
            &local_client,
            &base_url,
            &token,
            &clean_dst_dir,
            &item.name,
            &mut existing_names_lower,
            conflict_policy,
        )
        .await?
        {
            None => {
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: item.id.clone(),
                        state: "skipped".to_string(),
                        progress_pct: 100.0,
                        transferred_bytes: 0,
                        total_bytes: item.size,
                        speed_bps: 0,
                        message: Some("同名冲突已按策略跳过".to_string()),
                        error: None,
                        dst_full_path: None,
                    },
                );
                outcomes.insert(
                    item.id.clone(),
                    StagingItemOutcome {
                        id: item.id,
                        state: "skipped".to_string(),
                        dst_full_path: None,
                        transferred_bytes: 0,
                        used_rust_fallback: false,
                        error: None,
                    },
                );
            }
            Some((planned_dst, renamed_or_sanitized)) => {
                let name_changed =
                    renamed_or_sanitized || sanitize_cross_cloud_name(&item.name) != item.name;
                if name_changed {
                    // OpenList `/api/fs/copy` 不支持复制同时改名，改名项直接走 4MB 分流桥接通道
                    direct_bridge_batch.push((item, planned_dst));
                } else {
                    copy_batch.push((item, planned_dst));
                }
            }
        }
    }

    // 1. 若存在可分组发起 OpenList `POST /api/fs/copy` 的条目：先提交并轮询真实任务队列
    if !copy_batch.is_empty() {
        for (it, dst_p) in &copy_batch {
            emit_item_progress(
                app.as_ref(),
                StagingProgressEvent {
                    item_id: it.id.clone(),
                    state: "queued".to_string(),
                    progress_pct: 0.0,
                    transferred_bytes: 0,
                    total_bytes: it.size,
                    speed_bps: 0,
                    message: Some("已提交跨盘队列，等待调度...".to_string()),
                    error: None,
                    dst_full_path: Some(dst_p.clone()),
                },
            );
        }

        let before_task_ids: HashSet<String> =
            match fetch_openlist_copy_tasks(&local_client, &base_url, &token).await {
                Ok((u, d)) => u.into_iter().chain(d.into_iter()).map(|t| t.id).collect(),
                Err(_) => HashSet::new(),
            };

        let names: Vec<String> = copy_batch.iter().map(|(it, _)| it.name.clone()).collect();
        let copy_resp = local_client
            .post(format!("{base_url}/api/fs/copy"))
            .header("Authorization", &token)
            .json(&json!({
                "src_dir": clean_src_dir,
                "dst_dir": clean_dst_dir,
                "names": names,
            }))
            .send()
            .await;

        let mut enqueue_ok = false;
        let mut enqueue_err_msg = String::new();
        let mut item_to_task_id: HashMap<String, String> = HashMap::new();

        match copy_resp {
            Ok(r) => match r.json::<Value>().await {
                Ok(body) => {
                    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                    if code == 200 {
                        enqueue_ok = true;
                        // 解析 OpenList v4 返回的 data.tasks 任务 ID 映射
                        if let Some(tasks_arr) =
                            body.pointer("/data/tasks").and_then(|v| v.as_array())
                        {
                            for (idx, t_val) in tasks_arr.iter().enumerate() {
                                let tid = t_val
                                    .get("id")
                                    .and_then(|v| {
                                        v.as_str()
                                            .map(|s| s.to_string())
                                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                                    })
                                    .unwrap_or_default();
                                if !tid.is_empty() {
                                    if idx < copy_batch.len() {
                                        item_to_task_id.insert(copy_batch[idx].0.id.clone(), tid);
                                    }
                                }
                            }
                        }
                    } else {
                        enqueue_err_msg = body
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("OpenList 拒绝入队")
                            .to_string();
                    }
                }
                Err(e) => enqueue_err_msg = format!("解析 /api/fs/copy 响应失败: {e}"),
            },
            Err(e) => enqueue_err_msg = format!("请求 /api/fs/copy 失败: {e}"),
        }

        if !enqueue_ok {
            // 若 `/api/fs/copy` 直接拒绝（例如同挂载驱动不支持或跨盘受阻），全组平滑转入 Rust 4MB 分流桥接兜底
            if is_hard_business_rejection(&enqueue_err_msg) {
                let diag = format_diagnostic_error(&enqueue_err_msg);
                for (it, _) in copy_batch {
                    emit_item_progress(
                        app.as_ref(),
                        StagingProgressEvent {
                            item_id: it.id.clone(),
                            state: "failed".to_string(),
                            progress_pct: 0.0,
                            transferred_bytes: 0,
                            total_bytes: it.size,
                            speed_bps: 0,
                            message: None,
                            error: Some(diag.clone()),
                            dst_full_path: None,
                        },
                    );
                    outcomes.insert(
                        it.id.clone(),
                        StagingItemOutcome {
                            id: it.id,
                            state: "failed".to_string(),
                            dst_full_path: None,
                            transferred_bytes: 0,
                            used_rust_fallback: false,
                            error: Some(diag.clone()),
                        },
                    );
                }
            } else {
                direct_bridge_batch.extend(copy_batch);
            }
        } else {
            // 2. 真实轮询 `/api/admin/task/copy/undone` 与 `/api/admin/task/copy/done` 追踪进度与最终状态
            let mut pending_map: HashMap<String, (CloudStagingEntryInput, String)> = copy_batch
                .into_iter()
                .map(|(it, dst)| (it.id.clone(), (it, dst)))
                .collect();
            let mut unmatched_polls = 0u32;
            let poll_started = Instant::now();

            while !pending_map.is_empty() {
                tokio::time::sleep(Duration::from_millis(2000)).await;
                let (undone_list, done_list) =
                    match fetch_openlist_copy_tasks(&local_client, &base_url, &token).await {
                        Ok(pair) => pair,
                        Err(poll_err) => {
                            if poll_started.elapsed() > Duration::from_secs(12) {
                                // 轮询接口异常，将其余未决项交由流式桥接确认
                                for (_, pair) in pending_map.drain() {
                                    direct_bridge_batch.push(pair);
                                }
                                let _ = poll_err;
                                break;
                            }
                            continue;
                        }
                    };

                let mut task_lookup: HashMap<String, OpenListCopyTaskSnapshot> = HashMap::new();
                for t in undone_list.iter().chain(done_list.iter()) {
                    task_lookup.insert(t.id.clone(), t.clone());
                }

                // 为尚未绑定 task_id 的条目匹配新增任务
                let used_tids: HashSet<String> = item_to_task_id.values().cloned().collect();
                for (item_id, (it, _)) in &pending_map {
                    if item_to_task_id.contains_key(item_id) {
                        continue;
                    }
                    if let Some(matched) = undone_list
                        .iter()
                        .chain(done_list.iter())
                        .find(|t| {
                            !before_task_ids.contains(&t.id)
                                && !used_tids.contains(&t.id)
                                && task_name_matches_item(
                                    &t.name,
                                    &clean_src_dir,
                                    &it.name,
                                    &clean_dst_dir,
                                )
                        })
                    {
                        item_to_task_id.insert(item_id.clone(), matched.id.clone());
                    }
                }

                let mut settled_item_ids: Vec<String> = Vec::new();
                let mut any_matched_this_round = false;

                for (item_id, (it, planned_dst)) in &pending_map {
                    let Some(tid) = item_to_task_id.get(item_id) else {
                        continue;
                    };
                    let Some(snap) = task_lookup.get(tid) else {
                        continue;
                    };
                    any_matched_this_round = true;

                    match snap.normalized_state.as_str() {
                        "queued" | "running" => {
                            let est_bytes =
                                ((it.size as f64) * (snap.progress / 100.0)).round() as u64;
                            emit_item_progress(
                                app.as_ref(),
                                StagingProgressEvent {
                                    item_id: item_id.clone(),
                                    state: snap.normalized_state.clone(),
                                    progress_pct: snap.progress,
                                    transferred_bytes: est_bytes,
                                    total_bytes: it.size,
                                    speed_bps: 0,
                                    message: if snap.status_text.is_empty() {
                                        None
                                    } else {
                                        Some(snap.status_text.clone())
                                    },
                                    error: None,
                                    dst_full_path: Some(planned_dst.clone()),
                                },
                            );
                        }
                        "completed" => {
                            // 不可绕过的删源前双端强制刷新对账（严禁仅凭 /api/fs/get 存在性放行空壳文件夹！）
                            let final_leaf = planned_dst
                                .rsplit('/')
                                .next()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&it.name);
                            match crate::cloud_copy_guard::safe_remove_source_after_verify(
                                &local_client,
                                &base_url,
                                &token,
                                &clean_src_dir,
                                &it.name,
                                &clean_dst_dir,
                                final_leaf,
                                it.is_dir,
                                operation,
                                None,
                            )
                            .await
                            {
                                Ok((report, _deleted))
                                    if report.matched
                                        && !report.empty_dst_circuit_break
                                        && report.failed_files == 0 =>
                                {
                                    emit_item_progress(
                                        app.as_ref(),
                                        StagingProgressEvent {
                                            item_id: item_id.clone(),
                                            state: "completed".to_string(),
                                            progress_pct: 100.0,
                                            transferred_bytes: it.size,
                                            total_bytes: it.size,
                                            speed_bps: 0,
                                            message: Some(report.summary_message),
                                            error: None,
                                            dst_full_path: Some(planned_dst.clone()),
                                        },
                                    );
                                    outcomes.insert(
                                        item_id.clone(),
                                        StagingItemOutcome {
                                            id: item_id.clone(),
                                            state: "completed".to_string(),
                                            dst_full_path: Some(planned_dst.clone()),
                                            transferred_bytes: it.size,
                                            used_rust_fallback: false,
                                            error: None,
                                        },
                                    );
                                    settled_item_ids.push(item_id.clone());
                                }
                                Ok((report, _)) => {
                                    // 对账未通过或空目录熔断：绝对禁止删源，直接报错保留源盘原文件！
                                    let diag = report.summary_message;
                                    emit_item_progress(
                                        app.as_ref(),
                                        StagingProgressEvent {
                                            item_id: item_id.clone(),
                                            state: "failed".to_string(),
                                            progress_pct: 0.0,
                                            transferred_bytes: 0,
                                            total_bytes: it.size,
                                            speed_bps: 0,
                                            message: None,
                                            error: Some(diag.clone()),
                                            dst_full_path: Some(planned_dst.clone()),
                                        },
                                    );
                                    outcomes.insert(
                                        item_id.clone(),
                                        StagingItemOutcome {
                                            id: item_id.clone(),
                                            state: "failed".to_string(),
                                            dst_full_path: Some(planned_dst.clone()),
                                            transferred_bytes: 0,
                                            used_rust_fallback: false,
                                            error: Some(diag),
                                        },
                                    );
                                    settled_item_ids.push(item_id.clone());
                                }
                                Err(ver_err) => {
                                    emit_item_progress(
                                        app.as_ref(),
                                        StagingProgressEvent {
                                            item_id: item_id.clone(),
                                            state: "failed".to_string(),
                                            progress_pct: 0.0,
                                            transferred_bytes: 0,
                                            total_bytes: it.size,
                                            speed_bps: 0,
                                            message: None,
                                            error: Some(ver_err.clone()),
                                            dst_full_path: Some(planned_dst.clone()),
                                        },
                                    );
                                    outcomes.insert(
                                        item_id.clone(),
                                        StagingItemOutcome {
                                            id: item_id.clone(),
                                            state: "failed".to_string(),
                                            dst_full_path: Some(planned_dst.clone()),
                                            transferred_bytes: 0,
                                            used_rust_fallback: false,
                                            error: Some(ver_err),
                                        },
                                    );
                                    settled_item_ids.push(item_id.clone());
                                }
                            }
                        }
                        _ => {
                            // 任务报错 errored：若非硬性空间不足，自动启动 Rust 4MB 分流桥接兜底；若兜底也失败则展示详细报错
                            let raw_err = if snap.error.is_empty() {
                                snap.status_text.clone()
                            } else {
                                snap.error.clone()
                            };
                            if is_hard_business_rejection(&raw_err) {
                                let diag = format_diagnostic_error(&raw_err);
                                emit_item_progress(
                                    app.as_ref(),
                                    StagingProgressEvent {
                                        item_id: item_id.clone(),
                                        state: "failed".to_string(),
                                        progress_pct: snap.progress,
                                        transferred_bytes: 0,
                                        total_bytes: it.size,
                                        speed_bps: 0,
                                        message: None,
                                        error: Some(diag.clone()),
                                        dst_full_path: None,
                                    },
                                );
                                outcomes.insert(
                                    item_id.clone(),
                                    StagingItemOutcome {
                                        id: item_id.clone(),
                                        state: "failed".to_string(),
                                        dst_full_path: None,
                                        transferred_bytes: 0,
                                        used_rust_fallback: false,
                                        error: Some(diag),
                                    },
                                );
                            } else {
                                direct_bridge_batch.push((it.clone(), planned_dst.clone()));
                            }
                            settled_item_ids.push(item_id.clone());
                        }
                    }
                }

                for id in settled_item_ids {
                    pending_map.remove(&id);
                }

                if !pending_map.is_empty() && !any_matched_this_round {
                    unmatched_polls += 1;
                    // 若同盘同驱动瞬间同步复制完成未进异步表，必须通过不可绕过的双端刷新对账校验才允许放行！
                    if unmatched_polls >= 4 {
                        for (item_id, (it, planned_dst)) in pending_map.drain() {
                            let final_leaf = planned_dst
                                .rsplit('/')
                                .next()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&it.name);
                            let verified_ok = match crate::cloud_copy_guard::safe_remove_source_after_verify(
                                &local_client,
                                &base_url,
                                &token,
                                &clean_src_dir,
                                &it.name,
                                &clean_dst_dir,
                                final_leaf,
                                it.is_dir,
                                operation,
                                None,
                            )
                            .await
                            {
                                Ok((report, _)) => {
                                    report.matched
                                        && !report.empty_dst_circuit_break
                                        && report.failed_files == 0
                                }
                                Err(_) => false,
                            };

                            if verified_ok {
                                emit_item_progress(
                                    app.as_ref(),
                                    StagingProgressEvent {
                                        item_id: item_id.clone(),
                                        state: "completed".to_string(),
                                        progress_pct: 100.0,
                                        transferred_bytes: it.size,
                                        total_bytes: it.size,
                                        speed_bps: 0,
                                        message: Some("双端刷新对账完成".to_string()),
                                        error: None,
                                        dst_full_path: Some(planned_dst.clone()),
                                    },
                                );
                                outcomes.insert(
                                    item_id.clone(),
                                    StagingItemOutcome {
                                        id: item_id,
                                        state: "completed".to_string(),
                                        dst_full_path: Some(planned_dst),
                                        transferred_bytes: it.size,
                                        used_rust_fallback: false,
                                        error: None,
                                    },
                                );
                            } else {
                                direct_bridge_batch.push((it, planned_dst));
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    // 3. 执行需要重命名或因 OpenList 跨盘代理冲突转入的 Rust 4MB 分块流式桥接兜底项
    for (it, planned_dst) in direct_bridge_batch {
        emit_item_progress(
            app.as_ref(),
            StagingProgressEvent {
                item_id: it.id.clone(),
                state: "running".to_string(),
                progress_pct: 2.0,
                transferred_bytes: 0,
                total_bytes: it.size,
                speed_bps: 0,
                message: Some("已启用分流流式桥接通道...".to_string()),
                error: None,
                dst_full_path: Some(planned_dst.clone()),
            },
        );

        match bridge_cloud_entry_with_4mb_fallback(
            transfer_engine,
            &it,
            &clean_dst_dir,
            &planned_dst,
            operation,
            conflict_policy,
            app.as_ref(),
        )
        .await
        {
            Ok((final_dst, bytes_done)) => {
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: it.id.clone(),
                        state: "completed".to_string(),
                        progress_pct: 100.0,
                        transferred_bytes: bytes_done,
                        total_bytes: bytes_done.max(it.size),
                        speed_bps: 0,
                        message: Some("流式桥接保存完成".to_string()),
                        error: None,
                        dst_full_path: Some(final_dst.clone()),
                    },
                );
                outcomes.insert(
                    it.id.clone(),
                    StagingItemOutcome {
                        id: it.id,
                        state: "completed".to_string(),
                        dst_full_path: Some(final_dst),
                        transferred_bytes: bytes_done,
                        used_rust_fallback: true,
                        error: None,
                    },
                );
            }
            Err(bridge_err) => {
                let diag = format_diagnostic_error(&bridge_err);
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: it.id.clone(),
                        state: "failed".to_string(),
                        progress_pct: 0.0,
                        transferred_bytes: 0,
                        total_bytes: it.size,
                        speed_bps: 0,
                        message: None,
                        error: Some(diag.clone()),
                        dst_full_path: None,
                    },
                );
                outcomes.insert(
                    it.id.clone(),
                    StagingItemOutcome {
                        id: it.id,
                        state: "failed".to_string(),
                        dst_full_path: None,
                        transferred_bytes: 0,
                        used_rust_fallback: true,
                        error: Some(diag),
                    },
                );
            }
        }
    }

    Ok(outcomes.into_values().collect())
}

// ============================================================================
// 通道 B1（桌面端本地路径）：`tokio::fs::File` 异步流 + `PUT /api/fs/put`
// ============================================================================

pub async fn upload_local_staging_item(
    transfer_engine: &Arc<TransferEngine>,
    item_id: String,
    local_path: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
    app: Option<AppHandle>,
) -> Result<StagingItemOutcome, String> {
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;
    let path_obj = PathBuf::from(local_path.trim());
    if !path_obj.exists() {
        let msg = format!("本地文件或文件夹不存在: {local_path}");
        return Ok(StagingItemOutcome {
            id: item_id,
            state: "failed".to_string(),
            dst_full_path: None,
            transferred_bytes: 0,
            used_rust_fallback: false,
            error: Some(msg),
        });
    }

    let mgr_arc = transfer_engine.ol_manager_arc();
    wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&clean_dst_dir]).await;
    transfer_engine
        .ensure_remote_dir_recursive(&clean_dst_dir)
        .await?;

    let (local_client, base_url, token, effective_proxy) = {
        let mut mgr = mgr_arc.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (c, u, t, mgr.resolved_proxy.effective_proxy.clone())
    };

    let meta = tokio::fs::metadata(&path_obj)
        .await
        .map_err(|e| format!("读取本地文件元数据失败: {e}"))?;
    let raw_name = path_obj
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| "无法识别本地文件名".to_string())?;

    let mut existing_names_lower = HashSet::new();
    if let Ok(ls) = list_directory(&local_client, &base_url, &token, &clean_dst_dir, true).await {
        for it in ls.items {
            existing_names_lower.insert(it.name.to_ascii_lowercase());
        }
    }

    let Some((final_dst_root, _)) = resolve_conflict_target_path(
        &local_client,
        &base_url,
        &token,
        &clean_dst_dir,
        &raw_name,
        &mut existing_names_lower,
        conflict_policy,
    )
    .await?
    else {
        emit_item_progress(
            app.as_ref(),
            StagingProgressEvent {
                item_id: item_id.clone(),
                state: "skipped".to_string(),
                progress_pct: 100.0,
                transferred_bytes: 0,
                total_bytes: meta.len(),
                speed_bps: 0,
                message: Some("同名冲突已跳过".to_string()),
                error: None,
                dst_full_path: None,
            },
        );
        return Ok(StagingItemOutcome {
            id: item_id,
            state: "skipped".to_string(),
            dst_full_path: None,
            transferred_bytes: 0,
            used_rust_fallback: false,
            error: None,
        });
    };

    if !meta.is_dir() {
        match put_local_file_stream_to_openlist(
            transfer_engine,
            &local_client,
            &base_url,
            &token,
            effective_proxy.as_deref(),
            &item_id,
            &path_obj,
            &final_dst_root,
            0,
            meta.len(),
            app.as_ref(),
        )
        .await
        {
            Ok(uploaded) => {
                // 若上传源文件来自扫描仪专属临时缓存目录（scan_cache），传完后自动安全删除以释放空间
                let norm_local = local_path.replace('\\', "/").to_ascii_lowercase();
                if norm_local.contains("/scan_cache/") {
                    let _ = tokio::fs::remove_file(&path_obj).await;
                }
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: item_id.clone(),
                        state: "completed".to_string(),
                        progress_pct: 100.0,
                        transferred_bytes: uploaded,
                        total_bytes: uploaded,
                        speed_bps: 0,
                        message: Some("本地文件上传完成".to_string()),
                        error: None,
                        dst_full_path: Some(final_dst_root.clone()),
                    },
                );
                return Ok(StagingItemOutcome {
                    id: item_id,
                    state: "completed".to_string(),
                    dst_full_path: Some(final_dst_root),
                    transferred_bytes: uploaded,
                    used_rust_fallback: false,
                    error: None,
                });
            }
            Err(err) => {
                let diag = format_diagnostic_error(&err);
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: item_id.clone(),
                        state: "failed".to_string(),
                        progress_pct: 0.0,
                        transferred_bytes: 0,
                        total_bytes: meta.len(),
                        speed_bps: 0,
                        message: None,
                        error: Some(diag.clone()),
                        dst_full_path: None,
                    },
                );
                return Ok(StagingItemOutcome {
                    id: item_id,
                    state: "failed".to_string(),
                    dst_full_path: None,
                    transferred_bytes: 0,
                    used_rust_fallback: false,
                    error: Some(diag),
                });
            }
        }
    }

    // 本地文件夹递归异步流上传
    let mut dirs_to_create = vec![final_dst_root.clone()];
    let mut files_plan: Vec<(PathBuf, String, u64)> = Vec::new();
    let mut bfs = VecDeque::new();
    bfs.push_back((path_obj.clone(), final_dst_root.clone()));

    while let Some((cur_local, cur_cloud)) = bfs.pop_front() {
        let mut rd = tokio::fs::read_dir(&cur_local)
            .await
            .map_err(|e| format!("读取本地目录失败 ({}): {e}", cur_local.display()))?;
        while let Some(ent) = rd
            .next_entry()
            .await
            .map_err(|e| format!("遍历本地目录项失败: {e}"))?
        {
            let cname = ent.file_name().to_string_lossy().to_string();
            let lower_n = cname.to_ascii_lowercase();
            if matches!(lower_n.as_str(), "desktop.ini" | "thumbs.db" | ".ds_store") {
                continue;
            }
            let cpath = ent.path();
            let Ok(ft) = tokio::fs::metadata(&cpath).await else {
                continue;
            };
            let safe_c = sanitize_cross_cloud_name(&cname);
            let next_cloud = join_cloud_path(&cur_cloud, &safe_c);
            if ft.is_dir() {
                dirs_to_create.push(next_cloud.clone());
                bfs.push_back((cpath, next_cloud));
            } else if ft.is_file() {
                files_plan.push((cpath, next_cloud, ft.len()));
            }
        }
    }

    for d in &dirs_to_create {
        transfer_engine.ensure_remote_dir_recursive(d).await?;
    }

    let grand_total: u64 = files_plan.iter().map(|(_, _, sz)| *sz).sum();
    let folder_conc = transfer_engine
        .snapshot()
        .await
        .concurrency_limit
        .clamp(2, 8)
        .min(files_plan.len().max(1));
    let completed_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));

    let upload_results: Vec<Result<u64, String>> = futures_util::stream::iter(files_plan)
        .map(|(f_local, f_cloud, _sz)| {
            let te_c = transfer_engine.clone();
            let cli_c = local_client.clone();
            let base_c = base_url.clone();
            let tok_c = token.clone();
            let px_c = effective_proxy.clone();
            let id_c = item_id.clone();
            let app_c = app.clone();
            let done_c = completed_bytes.clone();
            async move {
                let base_now = done_c.load(std::sync::atomic::Ordering::Relaxed);
                let sz = put_local_file_stream_to_openlist(
                    &te_c,
                    &cli_c,
                    &base_c,
                    &tok_c,
                    px_c.as_deref(),
                    &id_c,
                    &f_local,
                    &f_cloud,
                    base_now,
                    grand_total,
                    app_c.as_ref(),
                )
                .await?;
                done_c.fetch_add(sz, std::sync::atomic::Ordering::Relaxed);
                Ok(sz)
            }
        })
        .buffer_unordered(folder_conc)
        .collect()
        .await;

    let mut cumulative: u64 = 0;
    for res in upload_results {
        match res {
            Ok(done_sz) => {
                cumulative = cumulative.saturating_add(done_sz);
            }
            Err(err) => {
                let diag = format_diagnostic_error(&err);
                emit_item_progress(
                    app.as_ref(),
                    StagingProgressEvent {
                        item_id: item_id.clone(),
                        state: "failed".to_string(),
                        progress_pct: 0.0,
                        transferred_bytes: cumulative,
                        total_bytes: grand_total,
                        speed_bps: 0,
                        message: None,
                        error: Some(diag.clone()),
                        dst_full_path: None,
                    },
                );
                return Ok(StagingItemOutcome {
                    id: item_id,
                    state: "failed".to_string(),
                    dst_full_path: None,
                    transferred_bytes: cumulative,
                    used_rust_fallback: false,
                    error: Some(diag),
                });
            }
        }
    }

    emit_item_progress(
        app.as_ref(),
        StagingProgressEvent {
            item_id: item_id.clone(),
            state: "completed".to_string(),
            progress_pct: 100.0,
            transferred_bytes: cumulative,
            total_bytes: grand_total,
            speed_bps: 0,
            message: Some("本地文件夹上传完成".to_string()),
            error: None,
            dst_full_path: Some(final_dst_root.clone()),
        },
    );

    Ok(StagingItemOutcome {
        id: item_id,
        state: "completed".to_string(),
        dst_full_path: Some(final_dst_root),
        transferred_bytes: cumulative,
        used_rust_fallback: false,
        error: None,
    })
}

// ============================================================================
// 通道 B2（Android / Web `ReadableStream` 分块流式直推会话）：零 `file.arrayBuffer()` 全量驻留
// ============================================================================

struct ActiveWebStreamSession {
    item_id: String,
    final_dst_full_path: String,
    total_bytes: u64,
    pushed_bytes: u64,
    ring: MemoryRingBuffer,
    upload_join: tokio::task::JoinHandle<Result<(), String>>,
    speed_meter: crate::gdrive_direct::SlidingSpeedMeter,
    last_emit: Instant,
}

fn web_stream_sessions() -> &'static Mutex<HashMap<String, ActiveWebStreamSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, ActiveWebStreamSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStreamStartResult {
    /// None 表示因 `ConflictPolicy::Skip` 同名跳过，无需传输流块
    pub session_id: Option<String>,
    pub skipped: bool,
    pub dst_full_path: Option<String>,
}

pub async fn start_web_readable_stream_upload(
    transfer_engine: &Arc<TransferEngine>,
    item_id: String,
    file_name: String,
    file_size: u64,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
    app: Option<AppHandle>,
) -> Result<WebStreamStartResult, String> {
    let clean_dst_dir = validate_mounted_cloud_dir(&dst_dir)?;
    let mgr_arc = transfer_engine.ol_manager_arc();
    wake_gdrive_if_involved(&mgr_arc, app.as_ref(), &[&clean_dst_dir]).await;
    transfer_engine
        .ensure_remote_dir_recursive(&clean_dst_dir)
        .await?;

    let (local_client, base_url, token) = {
        let mut mgr = mgr_arc.lock().await;
        mgr.client_and_credentials().await?
    };

    let mut existing_names_lower = HashSet::new();
    if let Ok(ls) = list_directory(&local_client, &base_url, &token, &clean_dst_dir, true).await {
        for it in ls.items {
            existing_names_lower.insert(it.name.to_ascii_lowercase());
        }
    }

    let Some((final_dst_path, _)) = resolve_conflict_target_path(
        &local_client,
        &base_url,
        &token,
        &clean_dst_dir,
        &file_name,
        &mut existing_names_lower,
        conflict_policy,
    )
    .await?
    else {
        emit_item_progress(
            app.as_ref(),
            StagingProgressEvent {
                item_id,
                state: "skipped".to_string(),
                progress_pct: 100.0,
                transferred_bytes: 0,
                total_bytes: file_size,
                speed_bps: 0,
                message: Some("同名冲突已跳过".to_string()),
                error: None,
                dst_full_path: None,
            },
        );
        return Ok(WebStreamStartResult {
            session_id: None,
            skipped: true,
            dst_full_path: None,
        });
    };

    let ring = MemoryRingBuffer::new(8 * 1024 * 1024);
    let reader_ring = ring.clone();
    let err_ring = ring.clone();

    let encoded_file_path = percent_encode_component(&final_dst_path);
    let put_url = format!("{base_url}/api/fs/put");
    let up_token = token.clone();

    let upload_join = tokio::spawn(async move {
        let upload_client = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(12))
            .build()
            .map_err(|e| format!("初始化流式 PUT 客户端失败: {e}"))?;

        let stream_body = reqwest::Body::wrap_stream(reader_ring.into_reader_stream());
        let resp = match upload_client
            .put(&put_url)
            .header("Authorization", up_token)
            .header("File-Path", encoded_file_path)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", file_size)
            .header("As-Task", "false")
            .body(stream_body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("流式上传连接中断: {e}");
                err_ring.abort_sync(msg.clone());
                return Err(msg);
            }
        };

        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("解析 PUT /api/fs/put 响应失败: {e}");
                err_ring.abort_sync(msg.clone());
                return Err(msg);
            }
        };
        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("上传被目标网盘拒绝");
            let full_err = format!("目标网盘拒绝写入 ({code}): {msg}");
            err_ring.abort_sync(full_err.clone());
            return Err(full_err);
        }
        Ok(())
    });

    let rand_id: u64 = rand::random();
    let session_id = format!("ws_{rand_id:016x}");

    emit_item_progress(
        app.as_ref(),
        StagingProgressEvent {
            item_id: item_id.clone(),
            state: "running".to_string(),
            progress_pct: 0.0,
            transferred_bytes: 0,
            total_bytes: file_size,
            speed_bps: 0,
            message: Some("正在分块流式上传...".to_string()),
            error: None,
            dst_full_path: Some(final_dst_path.clone()),
        },
    );

    web_stream_sessions().lock().await.insert(
        session_id.clone(),
        ActiveWebStreamSession {
            item_id,
            final_dst_full_path: final_dst_path.clone(),
            total_bytes: file_size,
            pushed_bytes: 0,
            ring,
            upload_join,
            speed_meter: crate::gdrive_direct::SlidingSpeedMeter::new(),
            last_emit: Instant::now() - Duration::from_millis(200),
        },
    );

    Ok(WebStreamStartResult {
        session_id: Some(session_id),
        skipped: false,
        dst_full_path: Some(final_dst_path),
    })
}

pub async fn push_web_readable_stream_chunk(
    session_id: String,
    chunk_base64: String,
    app: Option<AppHandle>,
) -> Result<u64, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(chunk_base64.trim())
        .map_err(|e| format!("解码 ReadableStream 分块失败: {e}"))?;

    let (ring, item_id, dst_path, total_bytes, new_pushed, bps, should_emit) = {
        let mut map = web_stream_sessions().lock().await;
        let sess = map
            .get_mut(&session_id)
            .ok_or_else(|| "上传流会话不存在或已结束".to_string())?;
        let n = raw.len() as u64;
        sess.pushed_bytes = sess.pushed_bytes.saturating_add(n);
        let bps = sess.speed_meter.record_and_compute(n);
        let emit_now = sess.last_emit.elapsed() >= Duration::from_millis(100);
        if emit_now {
            sess.last_emit = Instant::now();
        }
        (
            sess.ring.clone(),
            sess.item_id.clone(),
            sess.final_dst_full_path.clone(),
            sess.total_bytes,
            sess.pushed_bytes,
            bps,
            emit_now,
        )
    };

    if !raw.is_empty() {
        ring.push(Bytes::from(raw)).await?;
    }

    if should_emit {
        let pct = if total_bytes > 0 {
            ((new_pushed as f64 / total_bytes as f64) * 100.0).clamp(0.0, 99.5)
        } else {
            50.0
        };
        emit_item_progress(
            app.as_ref(),
            StagingProgressEvent {
                item_id,
                state: "running".to_string(),
                progress_pct: pct,
                transferred_bytes: new_pushed,
                total_bytes,
                speed_bps: bps,
                message: Some("正在分块流式上传...".to_string()),
                error: None,
                dst_full_path: Some(dst_path),
            },
        );
    }

    Ok(new_pushed)
}

pub async fn finish_web_readable_stream_upload(
    transfer_engine: &Arc<TransferEngine>,
    session_id: String,
    app: Option<AppHandle>,
) -> Result<StagingItemOutcome, String> {
    let Some(sess) = web_stream_sessions().lock().await.remove(&session_id) else {
        return Err("上传流会话不存在或已提前关闭".to_string());
    };

    sess.ring.finish().await;

    emit_item_progress(
        app.as_ref(),
        StagingProgressEvent {
            item_id: sess.item_id.clone(),
            state: "verifying".to_string(),
            progress_pct: 99.8,
            transferred_bytes: sess.pushed_bytes,
            total_bytes: sess.total_bytes,
            speed_bps: 0,
            message: Some("正在等待目标网盘落盘校验...".to_string()),
            error: None,
            dst_full_path: Some(sess.final_dst_full_path.clone()),
        },
    );

    match sess.upload_join.await {
        Ok(Ok(())) => {
            let mgr_arc = transfer_engine.ol_manager_arc();
            if let Ok((client, base_url, token)) = mgr_arc.lock().await.client_and_credentials().await
            {
                let dst_parent = match sess.final_dst_full_path.rfind('/') {
                    Some(0) | None => "/".to_string(),
                    Some(idx) => sess.final_dst_full_path[..idx].to_string(),
                };
                let _ = list_directory(&client, &base_url, &token, &dst_parent, true).await;
            }

            emit_item_progress(
                app.as_ref(),
                StagingProgressEvent {
                    item_id: sess.item_id.clone(),
                    state: "completed".to_string(),
                    progress_pct: 100.0,
                    transferred_bytes: sess.pushed_bytes,
                    total_bytes: sess.total_bytes,
                    speed_bps: 0,
                    message: Some("流式上传完成".to_string()),
                    error: None,
                    dst_full_path: Some(sess.final_dst_full_path.clone()),
                },
            );
            Ok(StagingItemOutcome {
                id: sess.item_id,
                state: "completed".to_string(),
                dst_full_path: Some(sess.final_dst_full_path),
                transferred_bytes: sess.pushed_bytes,
                used_rust_fallback: false,
                error: None,
            })
        }
        Ok(Err(err)) => {
            let diag = format_diagnostic_error(&err);
            emit_item_progress(
                app.as_ref(),
                StagingProgressEvent {
                    item_id: sess.item_id.clone(),
                    state: "failed".to_string(),
                    progress_pct: 0.0,
                    transferred_bytes: sess.pushed_bytes,
                    total_bytes: sess.total_bytes,
                    speed_bps: 0,
                    message: None,
                    error: Some(diag.clone()),
                    dst_full_path: None,
                },
            );
            Ok(StagingItemOutcome {
                id: sess.item_id,
                state: "failed".to_string(),
                dst_full_path: None,
                transferred_bytes: sess.pushed_bytes,
                used_rust_fallback: false,
                error: Some(diag),
            })
        }
        Err(join_err) => {
            let diag = format!("流式上传协程异常终止: {join_err}");
            Ok(StagingItemOutcome {
                id: sess.item_id,
                state: "failed".to_string(),
                dst_full_path: None,
                transferred_bytes: sess.pushed_bytes,
                used_rust_fallback: false,
                error: Some(diag),
            })
        }
    }
}

pub async fn abort_web_readable_stream_upload(session_id: String) -> Result<(), String> {
    if let Some(sess) = web_stream_sessions().lock().await.remove(&session_id) {
        sess.ring.abort("上传已取消".to_string()).await;
        sess.upload_join.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_mounted_cloud_dir() {
        assert!(validate_mounted_cloud_dir("/").is_err());
        assert!(validate_mounted_cloud_dir("").is_err());
        assert_eq!(
            validate_mounted_cloud_dir("/quark/电影/").unwrap(),
            "/quark/电影"
        );
        assert_eq!(validate_mounted_cloud_dir("/aliyun").unwrap(), "/aliyun");
        assert_eq!(
            validate_mounted_cloud_dir("/gdrive/Docs").unwrap(),
            "/gdrive/Docs"
        );
    }

    #[test]
    fn test_parse_openlist_task_state_and_diagnostics() {
        assert_eq!(
            parse_openlist_task_state(Some(&json!(0)), false, ""),
            "queued"
        );
        assert_eq!(
            parse_openlist_task_state(Some(&json!(1)), false, ""),
            "running"
        );
        assert_eq!(
            parse_openlist_task_state(Some(&json!(2)), true, ""),
            "completed"
        );
        assert_eq!(
            parse_openlist_task_state(Some(&json!(4)), true, "403 Forbidden"),
            "failed"
        );
        assert_eq!(
            parse_openlist_task_state(Some(&json!("errored")), true, ""),
            "failed"
        );

        let diag_token = format_diagnostic_error("refresh token expired (401)");
        assert!(diag_token.contains("401"));
        let diag_quota = format_diagnostic_error("insufficient storage quota");
        assert!(diag_quota.contains("空间不足"));
    }
}
