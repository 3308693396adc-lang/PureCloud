use crate::cloud_export::{
    escape_gdrive_query_literal, find_gdrive_mount_creds, obtain_gdrive_access_token,
    sanitize_cross_cloud_name, GoogleDriveMountCreds,
};
use crate::fs_ops::{list_directory, normalize_cloud_path};
use crate::transfer::{
    ConflictPolicy, ControlSignal, TransferEngine, TransferTaskState,
};
use bytes::Bytes;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::watch;

/// Google Drive Resumable Upload 单次 HTTP/1.1 分块大小：64 MB（256 KB 整数倍，跨洋 308 同步停等次数减半）
const GDRIVE_RESUMABLE_CHUNK_BYTES: u64 = 64 * 1024 * 1024;
/// 流式发送步进块：1 MB（提升跨洋 TCP 管道吞吐同时保持快速暂停响应）
const STREAM_STEP_BYTES: usize = 1024 * 1024;

fn folder_id_cache() -> &'static StdMutex<HashMap<String, String>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn invalidate_gdrive_folder_cache_prefix(mount_path: &str) {
    let prefix_slash = format!("{}/", mount_path.trim_end_matches('/'));
    if let Ok(mut guard) = folder_id_cache().lock() {
        guard.retain(|k, _| k != mount_path && !k.starts_with(&prefix_slash));
    }
}

#[derive(Debug, Deserialize)]
struct GDriveFilesSearchResp {
    #[serde(default)]
    files: Vec<GDriveSimpleEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GDriveSimpleEntry {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GDriveDeleteCapabilities {
    #[serde(default)]
    pub(crate) can_delete: bool,
    #[serde(default)]
    pub(crate) can_trash: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GDriveDeletableEntry {
    pub(crate) id: String,
    #[allow(dead_code)]
    pub(crate) name: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) mime_type: String,
    #[serde(default)]
    pub(crate) modified_time: String,
    #[serde(default)]
    pub(crate) owned_by_me: bool,
    #[serde(default)]
    pub(crate) capabilities: GDriveDeleteCapabilities,
}

#[derive(Debug, Deserialize)]
struct GDriveDeletableSearchResp {
    #[serde(default)]
    files: Vec<GDriveDeletableEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GDriveDeleteAction {
    /// 优先移入回收站（或永久删除），始终作用于条目自身的 `entry.id`（避免误用快捷方式 `targetId`）
    TrashOrDelete { target_entry_id: String },
    /// 非本人 Owner 的共享文件/文件夹，无法删除，改为从当前父文件夹 `removeParents` 移出
    RemoveFromParent { target_entry_id: String },
}

pub(crate) fn decide_gdrive_delete_action(entry: &GDriveDeletableEntry) -> GDriveDeleteAction {
    if entry.owned_by_me || entry.capabilities.can_trash || entry.capabilities.can_delete {
        GDriveDeleteAction::TrashOrDelete {
            target_entry_id: entry.id.clone(),
        }
    } else {
        GDriveDeleteAction::RemoveFromParent {
            target_entry_id: entry.id.clone(),
        }
    }
}

fn build_gdrive_fast_http1_client(effective_proxy: Option<&str>) -> Result<reqwest::Client, String> {
    crate::fast_transfer::pooled_client_for_drive(&crate::storage::CloudDriveKind::Gdrive, effective_proxy)
}

/// 尝试通过 Rust 原生 HTTP/1.1 Resumable 直传引擎将本地文件高速写入 `/gdrive`（支持暂停秒断让位与原地字节级续传）。
/// 返回：
/// - `Ok(Some(Some((final_cloud_path, exact_size))))`：已通过原生高速通道上传并完成远端大小强校验；
/// - `Ok(Some(None))`：命中 `ConflictPolicy::Skip` 正常跳过；
/// - `Ok(None)`：目标路径不属于已启用的 GoogleDrive 挂载点（调用方应继续走通用通道）；
/// - `Err(msg)`：上传过程出错或收到 `"__PAUSED__"` / `"__CANCELLED__"` 控制信号。
#[allow(clippy::too_many_arguments)]
pub async fn try_upload_local_file_to_gdrive_direct(
    engine: &TransferEngine,
    task_id: &str,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    effective_proxy: Option<&str>,
    local_path: &Path,
    dst_dir: &str,
    raw_file_name: &str,
    conflict_policy: ConflictPolicy,
    base_progress_bytes: u64,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<Option<Option<(String, u64)>>, String> {
    let clean_dir = normalize_cloud_path(dst_dir);
    let Some(creds) = find_gdrive_mount_creds(local_client, base_url, admin_token, &clean_dir)
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };

    check_ctrl_immediate(ctrl_rx)?;

    let meta = tokio::fs::metadata(local_path)
        .await
        .map_err(|e| format!("读取待上传文件信息失败: {e}"))?;
    let exact_size = meta.len();
    let safe_desired_name = sanitize_cross_cloud_name(raw_file_name);

    let g_client = build_gdrive_fast_http1_client(effective_proxy)?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;

    check_ctrl_immediate(ctrl_rx)?;

    // 1. 解析或递归创建目标目录对应的 Google Drive Folder ID
    let mut target_folder_id =
        resolve_or_create_gdrive_folder(&g_client, &access_token, &creds, &clean_dir).await?;

    // 2. 检查是否存在上次暂停保留的 Resumable Session URI
    let saved_session = engine.get_gdrive_session_checkpoint(task_id).await;

    let (final_file_name, overwrite_cleanup_ids, mut session_uri, mut committed_offset) =
        if let Some((prev_uri, prev_name)) = saved_session {
            match probe_resumable_session_offset(&g_client, &prev_uri, exact_size).await {
                SessionProbeOutcome::ResumeAt(offset) => {
                    (prev_name, Vec::new(), prev_uri, offset.min(exact_size))
                }
                SessionProbeOutcome::AlreadyCompleted(remote_sz) => {
                    engine.clear_gdrive_session_checkpoint(task_id).await;
                    if let Some(sz) = remote_sz {
                        if sz != exact_size {
                            return Err(format!(
                                "Google Drive 远端文件大小校验不一致 ({prev_name}): {sz} B != {exact_size} B"
                            ));
                        }
                    }
                    let final_cloud_path = join_path(&clean_dir, &prev_name);
                    let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
                    return Ok(Some(Some((final_cloud_path, exact_size))));
                }
                SessionProbeOutcome::Expired => {
                    engine.clear_gdrive_session_checkpoint(task_id).await;
                    let Some((resolved_name, old_ids)) = resolve_gdrive_conflict_in_folder(
                        &g_client,
                        &access_token,
                        &target_folder_id,
                        &safe_desired_name,
                        conflict_policy,
                    )
                    .await?
                    else {
                        return Ok(Some(None));
                    };
                    let new_uri = create_resumable_upload_session_with_heal(
                        &g_client,
                        &access_token,
                        &creds,
                        &clean_dir,
                        &mut target_folder_id,
                        &resolved_name,
                        exact_size,
                    )
                    .await?;
                    engine
                        .set_gdrive_session_checkpoint(
                            task_id,
                            new_uri.clone(),
                            resolved_name.clone(),
                        )
                        .await;
                    (resolved_name, old_ids, new_uri, 0u64)
                }
            }
        } else {
            let Some((resolved_name, old_ids)) = resolve_gdrive_conflict_in_folder(
                &g_client,
                &access_token,
                &target_folder_id,
                &safe_desired_name,
                conflict_policy,
            )
            .await?
            else {
                return Ok(Some(None));
            };

            let new_uri = create_resumable_upload_session_with_heal(
                &g_client,
                &access_token,
                &creds,
                &clean_dir,
                &mut target_folder_id,
                &resolved_name,
                exact_size,
            )
            .await?;
            engine
                .set_gdrive_session_checkpoint(task_id, new_uri.clone(), resolved_name.clone())
                .await;
            (resolved_name, old_ids, new_uri, 0u64)
        };

    let final_cloud_path = join_path(&clean_dir, &final_file_name);

    // 0 字节文件快速完结
    if exact_size == 0 {
        let resp = g_client
            .put(&session_uri)
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .body(Vec::<u8>::new())
            .send()
            .await
            .map_err(|e| format!("上传空文件至 Google Drive 失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Google Drive 拒绝空文件写入: HTTP {}", resp.status()));
        }
        engine.clear_gdrive_session_checkpoint(task_id).await;
        cleanup_overwritten_files(&g_client, &access_token, &overwrite_cleanup_ids).await;
        let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
        return Ok(Some(Some((final_cloud_path, 0))));
    }

    // 3. 按 16MB HTTP/1.1 流式分片直传，实时反馈真实网络吞吐速率并毫秒级响应暂停信号
    let speed_tracker = Arc::new(StdMutex::new(SlidingSpeedMeter::new()));

    while committed_offset < exact_size {
        check_ctrl_immediate(ctrl_rx)?;

        let remaining = exact_size - committed_offset;
        let chunk_len = remaining.min(GDRIVE_RESUMABLE_CHUNK_BYTES);
        let range_end = committed_offset + chunk_len - 1;
        let content_range = format!("bytes {committed_offset}-{range_end}/{exact_size}");

        let mut file = tokio::fs::File::open(local_path)
            .await
            .map_err(|e| format!("打开本地临时文件失败: {e}"))?;
        file.seek(SeekFrom::Start(committed_offset))
            .await
            .map_err(|e| format!("定位断点续传偏移失败: {e}"))?;

        let abort_reason = Arc::new(StdMutex::new(None::<String>));
        let body_stream = GDriveFileChunkStream::new(
            file,
            chunk_len,
            committed_offset,
            base_progress_bytes,
            task_id.to_string(),
            engine.clone_for_progress(),
            ctrl_rx.clone(),
            speed_tracker.clone(),
            abort_reason.clone(),
        );

        let put_res = g_client
            .put(&session_uri)
            .header(reqwest::header::CONTENT_LENGTH, chunk_len)
            .header(reqwest::header::CONTENT_RANGE, content_range)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(reqwest::Body::wrap_stream(body_stream))
            .send()
            .await;

        // 若因用户点击暂停或取消主动中断了连接，立即返回对应信号以毫秒级释放并发槽位（保留 session_uri 供下次秒续）
        if let Some(ctrl_sig) = abort_reason.lock().ok().and_then(|mut g| g.take()) {
            return Err(ctrl_sig);
        }
        check_ctrl_immediate(ctrl_rx)?;

        let resp = match put_res {
            Ok(r) => r,
            Err(net_err) => {
                // 网络瞬断自愈：探测 Google 服务端实际已持久化的字节偏移并继续，无需重传整块
                match probe_resumable_session_offset(&g_client, &session_uri, exact_size).await {
                    SessionProbeOutcome::ResumeAt(new_off) if new_off > committed_offset => {
                        committed_offset = new_off.min(exact_size);
                        continue;
                    }
                    SessionProbeOutcome::AlreadyCompleted(_) => {
                        break;
                    }
                    _ => {
                        return Err(format!("上传分块至 Google Drive 网络中断: {net_err}"));
                    }
                }
            }
        };

        let status_code = resp.status().as_u16();
        if status_code == 308 {
            // Google 返回 `Range: bytes=0-<last_byte>` 确认已持久化位置
            let next_off = resp
                .headers()
                .get("Range")
                .or_else(|| resp.headers().get("range"))
                .and_then(|v| v.to_str().ok())
                .and_then(parse_google_308_range_next_offset)
                .unwrap_or(committed_offset + chunk_len);
            committed_offset = next_off.min(exact_size);
        } else if resp.status().is_success() {
            // 最后一块完成，Google 直接返回新建文件的 JSON 元数据（含精确 size）
            let meta_val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(sz_str) = meta_val.get("size").and_then(|v| v.as_str()) {
                if let Ok(remote_sz) = sz_str.parse::<u64>() {
                    if remote_sz != exact_size {
                        return Err(format!(
                            "Google Drive 远端文件大小强校验失败 ({final_file_name}): 远端 {remote_sz} B != 本地 {exact_size} B"
                        ));
                    }
                }
            }
            break;
        } else if status_code == 404 || status_code == 410 {
            // 会话过期，自动重建一次（若父目录在网页端被删导致 404 同步自愈重建目录）
            session_uri = create_resumable_upload_session_with_heal(
                &g_client,
                &access_token,
                &creds,
                &clean_dir,
                &mut target_folder_id,
                &final_file_name,
                exact_size,
            )
            .await?;
            engine
                .set_gdrive_session_checkpoint(
                    task_id,
                    session_uri.clone(),
                    final_file_name.clone(),
                )
                .await;
            committed_offset = 0;
        } else {
            let err_txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Google Drive 拒绝分块写入 (HTTP {status_code}): {}",
                err_txt.chars().take(240).collect::<String>()
            ));
        }
    }

    // 上传与大小强校验全部通过，清理断点记录与被覆盖的旧同名文件，并刷新本地目录列表
    engine.clear_gdrive_session_checkpoint(task_id).await;
    engine
        .update_external_progress(
            task_id,
            None,
            Some(base_progress_bytes + exact_size),
            Some(0),
            Some(TransferTaskState::Verifying),
            None,
            None,
            Some(final_cloud_path.clone()),
            None,
            true,
        )
        .await;

    cleanup_overwritten_files(&g_client, &access_token, &overwrite_cleanup_ids).await;
    let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;

    Ok(Some(Some((final_cloud_path, exact_size))))
}

fn check_ctrl_immediate(ctrl_rx: &watch::Receiver<ControlSignal>) -> Result<(), String> {
    match *ctrl_rx.borrow() {
        ControlSignal::Running => Ok(()),
        ControlSignal::Paused => Err("__PAUSED__".to_string()),
        ControlSignal::Cancelled => Err("__CANCELLED__".to_string()),
    }
}

fn join_path(dir: &str, name: &str) -> String {
    let d = normalize_cloud_path(dir);
    if d == "/" {
        format!("/{name}")
    } else {
        format!("{d}/{name}")
    }
}

enum SessionProbeOutcome {
    ResumeAt(u64),
    AlreadyCompleted(Option<u64>),
    Expired,
}

async fn probe_resumable_session_offset(
    g_client: &reqwest::Client,
    session_uri: &str,
    exact_size: u64,
) -> SessionProbeOutcome {
    let Ok(resp) = g_client
        .put(session_uri)
        .header(reqwest::header::CONTENT_LENGTH, 0)
        .header(
            reqwest::header::CONTENT_RANGE,
            format!("bytes */{exact_size}"),
        )
        .send()
        .await
    else {
        return SessionProbeOutcome::ResumeAt(0);
    };

    let code = resp.status().as_u16();
    if code == 308 {
        let off = resp
            .headers()
            .get("Range")
            .or_else(|| resp.headers().get("range"))
            .and_then(|v| v.to_str().ok())
            .and_then(parse_google_308_range_next_offset)
            .unwrap_or(0);
        SessionProbeOutcome::ResumeAt(off)
    } else if resp.status().is_success() {
        let remote_sz = resp
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| {
                v.get("size")
                    .and_then(|s| s.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
            });
        SessionProbeOutcome::AlreadyCompleted(remote_sz)
    } else {
        SessionProbeOutcome::Expired
    }
}

pub(crate) fn parse_google_308_range_next_offset(range_hdr: &str) -> Option<u64> {
    // 格式示例: "bytes=0-524287" -> 下一个待发字节偏移为 524288
    let trimmed = range_hdr.trim();
    let after_dash = trimmed.rsplit_once('-')?.1.trim();
    let last_inclusive = after_dash.parse::<u64>().ok()?;
    Some(last_inclusive.saturating_add(1))
}

async fn resolve_or_create_gdrive_folder(
    g_client: &reqwest::Client,
    access_token: &str,
    creds: &GoogleDriveMountCreds,
    dst_dir: &str,
) -> Result<String, String> {
    let rel = dst_dir
        .strip_prefix(&creds.mount_path)
        .unwrap_or("")
        .trim_matches('/');
    if rel.is_empty() {
        return Ok(creds.root_folder_id.clone());
    }

    let mut current_id = creds.root_folder_id.clone();
    let mut current_path = creds.mount_path.clone();

    for raw_seg in rel.split('/').filter(|s| !s.is_empty()) {
        let seg = sanitize_cross_cloud_name(raw_seg);
        current_path = format!("{current_path}/{seg}");

        if let Some(cached_id) = folder_id_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(&current_path).cloned())
        {
            current_id = cached_id;
            continue;
        }

        let q = format!(
            "'{}' in parents and name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
            escape_gdrive_query_literal(&current_id),
            escape_gdrive_query_literal(&seg)
        );
        let mut search_url = Url::parse("https://www.googleapis.com/drive/v3/files")
            .map_err(|e| e.to_string())?;
        search_url
            .query_pairs_mut()
            .append_pair("q", &q)
            .append_pair("fields", "files(id,name)")
            .append_pair("pageSize", "5")
            .append_pair("includeItemsFromAllDrives", "true")
            .append_pair("supportsAllDrives", "true");

        let resp = g_client
            .get(search_url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("查询 Google Drive 目录 ({seg}) 失败: {e}"))?;

        let found_id = if resp.status().is_success() {
            resp.json::<GDriveFilesSearchResp>()
                .await
                .ok()
                .and_then(|r| r.files.into_iter().next().map(|f| f.id))
        } else {
            None
        };

        let next_id = if let Some(fid) = found_id {
            fid
        } else {
            // 自动创建缺失的子目录
            let create_resp = g_client
                .post("https://www.googleapis.com/drive/v3/files?supportsAllDrives=true")
                .bearer_auth(access_token)
                .json(&json!({
                    "name": seg,
                    "mimeType": "application/vnd.google-apps.folder",
                    "parents": [current_id],
                }))
                .send()
                .await
                .map_err(|e| format!("创建 Google Drive 子目录 ({seg}) 失败: {e}"))?;

            if !create_resp.status().is_success() {
                let txt = create_resp.text().await.unwrap_or_default();
                return Err(format!("创建 Google Drive 目录 ({seg}) 被拒绝: {txt}"));
            }
            let body: Value = create_resp
                .json()
                .await
                .map_err(|e| format!("解析新建目录响应失败: {e}"))?;
            body.get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .ok_or_else(|| "新建 Google Drive 目录未返回 ID".to_string())?
        };

        if let Ok(mut guard) = folder_id_cache().lock() {
            guard.insert(current_path.clone(), next_id.clone());
        }
        current_id = next_id;
    }

    Ok(current_id)
}

async fn resolve_gdrive_conflict_in_folder(
    g_client: &reqwest::Client,
    access_token: &str,
    folder_id: &str,
    desired_name: &str,
    policy: ConflictPolicy,
) -> Result<Option<(String, Vec<String>)>, String> {
    let q = format!(
        "'{}' in parents and trashed = false",
        escape_gdrive_query_literal(folder_id)
    );
    let mut url = Url::parse("https://www.googleapis.com/drive/v3/files")
        .map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair("fields", "files(id,name,size)")
        .append_pair("pageSize", "1000")
        .append_pair("includeItemsFromAllDrives", "true")
        .append_pair("supportsAllDrives", "true");

    let existing: Vec<GDriveSimpleEntry> = match g_client
        .get(url)
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .json::<GDriveFilesSearchResp>()
            .await
            .map(|x| x.files)
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    let exact_matches: Vec<&GDriveSimpleEntry> = existing
        .iter()
        .filter(|f| f.name.eq_ignore_ascii_case(desired_name))
        .collect();

    if exact_matches.is_empty() {
        return Ok(Some((desired_name.to_string(), Vec::new())));
    }

    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => {
            let old_ids = exact_matches.into_iter().map(|e| e.id.clone()).collect();
            Ok(Some((desired_name.to_string(), old_ids)))
        }
        ConflictPolicy::Rename => {
            let (stem, ext) = match desired_name.rfind('.') {
                Some(idx) if idx > 0 => (&desired_name[..idx], &desired_name[idx..]),
                _ => (desired_name, ""),
            };
            for idx in 1..10_000 {
                let candidate = format!("{stem} ({idx}){ext}");
                let conflict = existing
                    .iter()
                    .any(|f| f.name.eq_ignore_ascii_case(&candidate));
                if !conflict {
                    return Ok(Some((candidate, Vec::new())));
                }
            }
            Ok(Some((format!("{stem}_copy{ext}"), Vec::new())))
        }
    }
}

/// 创建上传会话；若因远端文件夹在外部被删除导致缓存的 `parent_folder_id` 返回 404，自动清缓存重建目录并无缝重试一次
async fn create_resumable_upload_session_with_heal(
    g_client: &reqwest::Client,
    access_token: &str,
    creds: &GoogleDriveMountCreds,
    clean_dir: &str,
    target_folder_id: &mut String,
    file_name: &str,
    exact_size: u64,
) -> Result<String, String> {
    match create_resumable_upload_session(
        g_client,
        access_token,
        target_folder_id,
        file_name,
        exact_size,
    )
    .await
    {
        Ok(uri) => Ok(uri),
        Err(first_err) if first_err.contains("404") || first_err.contains("notFound") => {
            invalidate_gdrive_folder_cache_prefix(&creds.mount_path);
            let rebuilt_id =
                resolve_or_create_gdrive_folder(g_client, access_token, creds, clean_dir).await?;
            *target_folder_id = rebuilt_id;
            create_resumable_upload_session(
                g_client,
                access_token,
                target_folder_id,
                file_name,
                exact_size,
            )
            .await
        }
        Err(other_err) => Err(other_err),
    }
}

async fn create_resumable_upload_session(
    g_client: &reqwest::Client,
    access_token: &str,
    parent_folder_id: &str,
    file_name: &str,
    exact_size: u64,
) -> Result<String, String> {
    let resp = g_client
        .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&supportsAllDrives=true&fields=id,name,size")
        .bearer_auth(access_token)
        .header("X-Upload-Content-Type", "application/octet-stream")
        .header("X-Upload-Content-Length", exact_size.to_string())
        .json(&json!({
            "name": file_name,
            "parents": [parent_folder_id],
        }))
        .send()
        .await
        .map_err(|e| format!("初始化 Google Drive 断点续传会话失败: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("创建 Google Drive 上传会话被拒绝 ({code}): {txt}"));
    }

    resp.headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .ok_or_else(|| "Google Drive 未返回 Resumable Upload Location".to_string())
}

async fn cleanup_overwritten_files(
    g_client: &reqwest::Client,
    access_token: &str,
    old_ids: &[String],
) {
    for id in old_ids {
        let _ = g_client
            .delete(format!(
                "https://www.googleapis.com/drive/v3/files/{id}?supportsAllDrives=true"
            ))
            .bearer_auth(access_token)
            .send()
            .await;
    }
}

/// 仅查找已存在的 Google Drive 目录 Folder ID（绝不在删除流程中意外创建缺失目录）。
/// 若路径中的任一层目录在云端已不存在，返回 `Ok(None)`。
async fn resolve_existing_gdrive_folder(
    g_client: &reqwest::Client,
    access_token: &str,
    creds: &GoogleDriveMountCreds,
    dir_path: &str,
) -> Result<Option<String>, String> {
    let rel = dir_path
        .strip_prefix(&creds.mount_path)
        .unwrap_or("")
        .trim_matches('/');
    if rel.is_empty() {
        return Ok(Some(creds.root_folder_id.clone()));
    }

    let mut current_id = creds.root_folder_id.clone();
    let mut current_path = creds.mount_path.clone();

    for raw_seg in rel.split('/').filter(|s| !s.is_empty()) {
        current_path = format!("{current_path}/{raw_seg}");

        if let Some(cached_id) = folder_id_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(&current_path).cloned())
        {
            current_id = cached_id;
            continue;
        }

        let mut candidate_names = vec![raw_seg.to_string()];
        let sanitized = sanitize_cross_cloud_name(raw_seg);
        if sanitized != raw_seg {
            candidate_names.push(sanitized);
        }

        let mut matched_id: Option<String> = None;
        for cand in candidate_names {
            let q = format!(
                "'{}' in parents and name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
                escape_gdrive_query_literal(&current_id),
                escape_gdrive_query_literal(&cand)
            );
            let mut search_url = Url::parse("https://www.googleapis.com/drive/v3/files")
                .map_err(|e| e.to_string())?;
            search_url
                .query_pairs_mut()
                .append_pair("q", &q)
                .append_pair("fields", "files(id,name)")
                .append_pair("pageSize", "5")
                .append_pair("includeItemsFromAllDrives", "true")
                .append_pair("supportsAllDrives", "true");

            let resp = g_client
                .get(search_url)
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|e| format!("查询 Google Drive 目录 ({cand}) 失败: {e}"))?;

            if resp.status().as_u16() == 404 {
                return Ok(None);
            }
            if !resp.status().is_success() {
                let code = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Err(format!("查询 Google Drive 目录 ({cand}) 被拒绝 ({code}): {txt}"));
            }

            if let Some(fid) = resp
                .json::<GDriveFilesSearchResp>()
                .await
                .ok()
                .and_then(|r| r.files.into_iter().next().map(|f| f.id))
            {
                matched_id = Some(fid);
                break;
            }
        }

        let Some(next_id) = matched_id else {
            return Ok(None);
        };

        if let Ok(mut guard) = folder_id_cache().lock() {
            guard.insert(current_path.clone(), next_id.clone());
        }
        current_id = next_id;
    }

    Ok(Some(current_id))
}

async fn query_gdrive_entries_by_name(
    g_client: &reqwest::Client,
    access_token: &str,
    parent_folder_id: &str,
    entry_name: &str,
) -> Result<Option<Vec<GDriveDeletableEntry>>, String> {
    let q = format!(
        "'{}' in parents and name = '{}' and trashed = false",
        escape_gdrive_query_literal(parent_folder_id),
        escape_gdrive_query_literal(entry_name)
    );
    let mut url =
        Url::parse("https://www.googleapis.com/drive/v3/files").map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair(
            "fields",
            "files(id,name,mimeType,modifiedTime,ownedByMe,capabilities(canDelete,canTrash))",
        )
        .append_pair("pageSize", "100")
        .append_pair("includeItemsFromAllDrives", "true")
        .append_pair("supportsAllDrives", "true");

    let resp = g_client
        .get(url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("查询 Google Drive 待删条目失败: {e}"))?;

    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        let code = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("查询 Google Drive 条目被拒绝 ({code}): {txt}"));
    }

    let parsed = resp
        .json::<GDriveDeletableSearchResp>()
        .await
        .map_err(|e| format!("解析 Google Drive 条目列表失败: {e}"))?;
    Ok(Some(parsed.files))
}

async fn remove_parent_from_gdrive_file(
    g_client: &reqwest::Client,
    access_token: &str,
    file_id: &str,
    parent_folder_id: &str,
) -> Result<(), String> {
    let mut url = Url::parse(&format!(
        "https://www.googleapis.com/drive/v3/files/{file_id}"
    ))
    .map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("removeParents", parent_folder_id)
        .append_pair("supportsAllDrives", "true");

    let resp = g_client
        .patch(url)
        .bearer_auth(access_token)
        .json(&json!({}))
        .send()
        .await
        .map_err(|e| format!("移出 Google Drive 共享条目失败: {e}"))?;

    if resp.status().is_success() || resp.status().as_u16() == 404 {
        Ok(())
    } else {
        let code = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        Err(format!("Google Drive 移出共享目录被拒绝 ({code}): {txt}"))
    }
}

/// 针对 `/gdrive` 挂载路径的原生删除兜底增强：
/// - 修复 OpenList 将快捷方式 `id` 覆盖为 `targetId` 导致删除失效快捷方式或他人原文件时报 `404 File not found` 的缺陷（严格操作快捷方式自身 `f.id`）；
/// - 当云端条目已不存在时幂等视为删除成功；
/// - 若本人有权限（`ownedByMe` 或 `canTrash`）则移入回收站（或 `DELETE`）；
/// - 若为他人共享的非 Owner 文件无法删除，则调用 `removeParents` 从当前目录移出（与 Google Drive 网页版一致）。
/// 返回：
/// - `Ok(true)`：该路径属于已挂载的 Google Drive 且已全部处理成功；
/// - `Ok(false)`：该路径不属于 Google Drive 挂载点（调用方走通用容错逻辑）。
pub async fn try_remove_gdrive_entry_direct(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    effective_proxy: Option<&str>,
    parent_dir: &str,
    entry_name: &str,
    refresh_openlist_after: bool,
) -> Result<bool, String> {
    let clean_dir = normalize_cloud_path(parent_dir);
    let Some(creds) = find_gdrive_mount_creds(local_client, base_url, admin_token, &clean_dir)
        .await
        .ok()
        .flatten()
    else {
        return Ok(false);
    };

    let fallback_sys_proxy = if effective_proxy.is_none() {
        crate::proxy::read_windows_system_proxy()
            .normalized_url
            .filter(|u| crate::proxy::is_proxy_endpoint_reachable(u))
    } else {
        None
    };
    let resolved_px = effective_proxy.or(fallback_sys_proxy.as_deref());

    let g_client = build_gdrive_fast_http1_client(resolved_px)?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;

    let Some(mut parent_folder_id) =
        resolve_existing_gdrive_folder(&g_client, &access_token, &creds, &clean_dir).await?
    else {
        invalidate_gdrive_folder_cache_prefix(&clean_dir);
        if refresh_openlist_after {
            let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
        }
        return Ok(true);
    };

    let entries = match query_gdrive_entries_by_name(
        &g_client,
        &access_token,
        &parent_folder_id,
        entry_name,
    )
    .await?
    {
        Some(list) => list,
        None => {
            // 缓存的父目录 ID 已在外部失效，清缓存后重解析一次
            invalidate_gdrive_folder_cache_prefix(&creds.mount_path);
            let Some(rebuilt_parent_id) =
                resolve_existing_gdrive_folder(&g_client, &access_token, &creds, &clean_dir)
                    .await?
            else {
                if refresh_openlist_after {
                    let _ =
                        list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
                }
                return Ok(true);
            };
            parent_folder_id = rebuilt_parent_id;
            query_gdrive_entries_by_name(&g_client, &access_token, &parent_folder_id, entry_name)
                .await?
                .unwrap_or_default()
        }
    };

    let full_entry_path = join_path(&clean_dir, entry_name);
    invalidate_gdrive_folder_cache_prefix(&full_entry_path);

    if entries.is_empty() {
        if refresh_openlist_after {
            let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
        }
        return Ok(true);
    }

    for entry in &entries {
        match decide_gdrive_delete_action(entry) {
            GDriveDeleteAction::TrashOrDelete { target_entry_id } => {
                let trash_url = format!(
                    "https://www.googleapis.com/drive/v3/files/{target_entry_id}?supportsAllDrives=true"
                );
                let trash_resp = g_client
                    .patch(&trash_url)
                    .bearer_auth(&access_token)
                    .json(&json!({ "trashed": true }))
                    .send()
                    .await
                    .map_err(|e| format!("移入 Google Drive 回收站失败: {e}"))?;

                let status = trash_resp.status().as_u16();
                if trash_resp.status().is_success() || status == 404 {
                    continue;
                }

                // 若 PATCH trashed 未通过，尝试 DELETE；若仍因非 Owner 报 403 则降级为 removeParents 移出目录
                let del_resp = g_client
                    .delete(&trash_url)
                    .bearer_auth(&access_token)
                    .send()
                    .await
                    .map_err(|e| format!("删除 Google Drive 条目失败: {e}"))?;

                let del_status = del_resp.status().as_u16();
                if del_resp.status().is_success() || del_status == 404 {
                    continue;
                }

                if del_status == 403 || status == 403 {
                    remove_parent_from_gdrive_file(
                        &g_client,
                        &access_token,
                        &target_entry_id,
                        &parent_folder_id,
                    )
                    .await?;
                } else {
                    let err_txt = del_resp.text().await.unwrap_or_default();
                    return Err(format!(
                        "Google Drive 删除「{entry_name}」失败 (HTTP {del_status}): {err_txt}"
                    ));
                }
            }
            GDriveDeleteAction::RemoveFromParent { target_entry_id } => {
                remove_parent_from_gdrive_file(
                    &g_client,
                    &access_token,
                    &target_entry_id,
                    &parent_folder_id,
                )
                .await?;
            }
        }
    }

    if refresh_openlist_after {
        let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
    }
    Ok(true)
}

/// 从同目录多份同名同步清单候选中选出唯一权威版本：
/// 优先比较 JSON 中的 `revision`，其次 `updatedAtMs`，再次 Google Drive `modifiedTime`（RFC3339 字典序）。
pub(crate) fn select_latest_gdrive_manifest_index(
    candidates: &[(String, String, Vec<u8>)],
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    let mut best_idx: Option<usize> = None;
    let mut best_key: (i64, i64, &str) = (i64::MIN, i64::MIN, "");
    for (idx, (_, modified_time, bytes)) in candidates.iter().enumerate() {
        let (rev, updated_ms) = serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|v| {
                let obj = v.as_object()?;
                let r = obj.get("revision").and_then(|x| x.as_i64()).unwrap_or(0);
                let u = obj.get("updatedAtMs").and_then(|x| x.as_i64()).unwrap_or(0);
                Some((r, u))
            })
            .unwrap_or((-1, -1));
        let key = (rev, updated_ms, modified_time.as_str());
        if best_idx.is_none() || key > best_key {
            best_idx = Some(idx);
            best_key = key;
        }
    }
    best_idx
}

/// 当 Google Drive 目录因历史直接覆盖遗留多份同名 `*_manifest.json` 时：
/// 1) 仅在 `entries.len() > 1` 时触发（单文件零额外开销，直接返回 `Ok(None)` 交由常规路径处理）；
/// 2) 拉取各份副本比较 `(revision, updatedAtMs, modifiedTime)` 选出唯一最新权威清单；
/// 3) 将其余过期重名副本移入回收站并刷新 OpenList 目录缓存，实现首次读取即自愈去重。
pub async fn try_read_latest_gdrive_manifest_if_duplicated(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    effective_proxy: Option<&str>,
    parent_dir: &str,
    entry_name: &str,
) -> Result<Option<Vec<u8>>, String> {
    const MAX_MANIFEST_DEDUPE_BYTES: usize = 16 * 1024 * 1024;
    let clean_dir = normalize_cloud_path(parent_dir);
    let Some(creds) = find_gdrive_mount_creds(local_client, base_url, admin_token, &clean_dir)
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };

    let fallback_sys_proxy = if effective_proxy.is_none() {
        crate::proxy::read_windows_system_proxy()
            .normalized_url
            .filter(|u| crate::proxy::is_proxy_endpoint_reachable(u))
    } else {
        None
    };
    let resolved_px = effective_proxy.or(fallback_sys_proxy.as_deref());

    let g_client = build_gdrive_fast_http1_client(resolved_px)?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;

    let Some(parent_folder_id) =
        resolve_existing_gdrive_folder(&g_client, &access_token, &creds, &clean_dir).await?
    else {
        return Ok(None);
    };

    let entries = query_gdrive_entries_by_name(&g_client, &access_token, &parent_folder_id, entry_name)
        .await?
        .unwrap_or_default();
    if entries.len() <= 1 {
        return Ok(None);
    }

    let mut downloaded: Vec<(String, String, Vec<u8>)> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let dl_url = format!(
            "https://www.googleapis.com/drive/v3/files/{}?alt=media&supportsAllDrives=true",
            entry.id
        );
        let Ok(resp) = g_client.get(&dl_url).bearer_auth(&access_token).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        if let Some(cl) = resp.content_length() {
            if cl as usize > MAX_MANIFEST_DEDUPE_BYTES {
                continue;
            }
        }
        if let Ok(bytes) = resp.bytes().await {
            if bytes.len() <= MAX_MANIFEST_DEDUPE_BYTES {
                downloaded.push((entry.id.clone(), entry.modified_time.clone(), bytes.to_vec()));
            }
        }
    }

    let Some(winner_idx) = select_latest_gdrive_manifest_index(&downloaded) else {
        return Ok(None);
    };
    let winner_id = downloaded[winner_idx].0.clone();
    let winner_bytes = downloaded[winner_idx].2.clone();

    // 将历史过期重名副本移入回收站，避免后续 OpenList `/api/fs/get` 继续命中旧文件
    for entry in &entries {
        if entry.id == winner_id {
            continue;
        }
        let trash_url = format!(
            "https://www.googleapis.com/drive/v3/files/{}?supportsAllDrives=true",
            entry.id
        );
        let _ = g_client
            .patch(&trash_url)
            .bearer_auth(&access_token)
            .json(&json!({ "trashed": true }))
            .send()
            .await;
    }
    let _ = list_directory(local_client, base_url, admin_token, &clean_dir, true).await;
    Ok(Some(winner_bytes))
}

/// 3 秒滑动时间窗速率计（彻底消除瞬时缓冲读写抖动导致的 `19.6 KB/s` 假低速与归零跳变）
pub struct SlidingSpeedMeter {
    samples: std::collections::VecDeque<(Instant, u64)>,
    ema_bps: f64,
}

impl SlidingSpeedMeter {
    pub fn new() -> Self {
        Self {
            samples: std::collections::VecDeque::with_capacity(64),
            ema_bps: 0.0,
        }
    }

    pub fn record_and_compute(&mut self, delta_bytes: u64) -> u64 {
        let now = Instant::now();
        self.samples.push_back((now, delta_bytes));
        let cutoff = now.checked_sub(Duration::from_millis(2800)).unwrap_or(now);
        while self.samples.len() > 2 {
            if let Some(&(front_t, _)) = self.samples.front() {
                if front_t < cutoff {
                    self.samples.pop_front();
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let Some(&(first_t, _)) = self.samples.front() else {
            return self.ema_bps as u64;
        };
        let span = now.duration_since(first_t).as_secs_f64();
        let sum_bytes: u64 = self.samples.iter().map(|(_, b)| *b).sum();
        let inst_bps = if span >= 0.12 {
            (sum_bytes as f64) / span
        } else {
            (sum_bytes as f64) / 0.12
        };

        if self.ema_bps <= 1.0 {
            self.ema_bps = inst_bps;
        } else {
            self.ema_bps = self.ema_bps * 0.65 + inst_bps * 0.35;
        }
        self.ema_bps as u64
    }
}

struct GDriveFileChunkStream {
    reader: tokio_util::io::ReaderStream<tokio::io::Take<tokio::fs::File>>,
    chunk_start_offset: u64,
    sent_in_chunk: u64,
    base_progress_bytes: u64,
    task_id: String,
    engine: Arc<TransferEngine>,
    ctrl_rx: watch::Receiver<ControlSignal>,
    speed_meter: Arc<StdMutex<SlidingSpeedMeter>>,
    abort_reason: Arc<StdMutex<Option<String>>>,
    last_emit: Instant,
}

impl GDriveFileChunkStream {
    #[allow(clippy::too_many_arguments)]
    fn new(
        file: tokio::fs::File,
        chunk_len: u64,
        chunk_start_offset: u64,
        base_progress_bytes: u64,
        task_id: String,
        engine: Arc<TransferEngine>,
        ctrl_rx: watch::Receiver<ControlSignal>,
        speed_meter: Arc<StdMutex<SlidingSpeedMeter>>,
        abort_reason: Arc<StdMutex<Option<String>>>,
    ) -> Self {
        let limited = file.take(chunk_len);
        let reader = tokio_util::io::ReaderStream::with_capacity(limited, STREAM_STEP_BYTES);
        Self {
            reader,
            chunk_start_offset,
            sent_in_chunk: 0,
            base_progress_bytes,
            task_id,
            engine,
            ctrl_rx,
            speed_meter,
            abort_reason,
            last_emit: Instant::now() - Duration::from_millis(200),
        }
    }
}

impl futures_util::Stream for GDriveFileChunkStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let sig = *self.ctrl_rx.borrow();
        if sig != ControlSignal::Running {
            let reason = if sig == ControlSignal::Paused {
                "__PAUSED__".to_string()
            } else {
                "__CANCELLED__".to_string()
            };
            if let Ok(mut g) = self.abort_reason.lock() {
                *g = Some(reason.clone());
            }
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                reason,
            ))));
        }

        match Pin::new(&mut self.reader).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(Some(Ok(bytes))) => {
                let n = bytes.len() as u64;
                self.sent_in_chunk += n;
                let spd = self
                    .speed_meter
                    .lock()
                    .map(|mut m| m.record_and_compute(n))
                    .unwrap_or(0);

                if self.last_emit.elapsed() >= Duration::from_millis(120) {
                    self.last_emit = Instant::now();
                    let current_done =
                        self.base_progress_bytes + self.chunk_start_offset + self.sent_in_chunk;
                    let eng = self.engine.clone();
                    let tid = self.task_id.clone();
                    tokio::spawn(async move {
                        eng.update_external_progress(
                            &tid,
                            None,
                            Some(current_done),
                            Some(spd),
                            None,
                            None,
                            None,
                            None,
                            None,
                            false,
                        )
                        .await;
                    });
                }
                Poll::Ready(Some(Ok(bytes)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_google_308_range_header() {
        assert_eq!(
            parse_google_308_range_next_offset("bytes=0-16777215"),
            Some(16_777_216)
        );
        assert_eq!(parse_google_308_range_next_offset("bytes=0-0"), Some(1));
        assert_eq!(parse_google_308_range_next_offset("invalid"), None);
    }

    #[test]
    fn test_sliding_speed_meter_smoothing() {
        let mut meter = SlidingSpeedMeter::new();
        let bps = meter.record_and_compute(512 * 1024);
        assert!(bps > 0);
    }

    #[test]
    fn test_gdrive_folder_cache_prefix_invalidation() {
        {
            let mut g = folder_id_cache().lock().unwrap();
            g.insert("/gdrive/Movies".to_string(), "fid_movies".to_string());
            g.insert("/gdrive/Movies/2026".to_string(), "fid_2026".to_string());
            g.insert("/gdrive2/Docs".to_string(), "fid_other".to_string());
        }
        invalidate_gdrive_folder_cache_prefix("/gdrive");
        let g = folder_id_cache().lock().unwrap();
        assert!(!g.contains_key("/gdrive/Movies"));
        assert!(!g.contains_key("/gdrive/Movies/2026"));
        assert_eq!(g.get("/gdrive2/Docs").map(|s| s.as_str()), Some("fid_other"));
    }

    #[test]
    fn test_decide_gdrive_delete_action_shortcut_and_shared_non_owner() {
        // 1. 快捷方式：必须操作快捷方式自身的 id（shortcut_self_id_123），绝不误删 targetId
        let shortcut_entry = GDriveDeletableEntry {
            id: "shortcut_self_id_123".to_string(),
            name: "SharedCourseShortcut".to_string(),
            mime_type: "application/vnd.google-apps.shortcut".to_string(),
            modified_time: "2026-12-14T00:00:00Z".to_string(),
            owned_by_me: true,
            capabilities: GDriveDeleteCapabilities {
                can_delete: true,
                can_trash: true,
            },
        };
        assert_eq!(
            decide_gdrive_delete_action(&shortcut_entry),
            GDriveDeleteAction::TrashOrDelete {
                target_entry_id: "shortcut_self_id_123".to_string()
            }
        );

        // 2. 他人分享的非 Owner 文件（无删除/回收站权限）：走 removeParents 从当前文件夹移出
        let shared_entry = GDriveDeletableEntry {
            id: "shared_foreign_file_999".to_string(),
            name: "TeamShared.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            modified_time: "2026-12-14T00:00:00Z".to_string(),
            owned_by_me: false,
            capabilities: GDriveDeleteCapabilities {
                can_delete: false,
                can_trash: false,
            },
        };
        assert_eq!(
            decide_gdrive_delete_action(&shared_entry),
            GDriveDeleteAction::RemoveFromParent {
                target_entry_id: "shared_foreign_file_999".to_string()
            }
        );
    }

    #[test]
    fn test_pc_bug_023_select_latest_duplicate_manifest_prefers_highest_revision() {
        let candidates = vec![
            (
                "old_dec8".to_string(),
                "2026-12-08T10:00:00Z".to_string(),
                br#"{"version":1,"revision":12,"updatedAtMs":1796724000000,"files":{}}"#.to_vec(),
            ),
            (
                "newest_dec14".to_string(),
                "2026-12-14T03:20:00Z".to_string(),
                br#"{"version":1,"revision":19,"updatedAtMs":1797218400000,"files":{}}"#.to_vec(),
            ),
            (
                "tie_older_ms".to_string(),
                "2026-12-14T03:10:00Z".to_string(),
                br#"{"version":1,"revision":19,"updatedAtMs":1797217800000,"files":{}}"#.to_vec(),
            ),
        ];
        assert_eq!(select_latest_gdrive_manifest_index(&candidates), Some(1));
    }

    #[test]
    fn test_pc_bug_029_gdrive_resumable_chunk_tuning() {
        assert_eq!(GDRIVE_RESUMABLE_CHUNK_BYTES, 64 * 1024 * 1024);
        assert_eq!(
            GDRIVE_RESUMABLE_CHUNK_BYTES % (256 * 1024),
            0,
            "Google Drive Resumable 分块必须是 256 KB 整数倍"
        );
        assert_eq!(STREAM_STEP_BYTES, 1024 * 1024);
        assert_eq!(GDRIVE_RESUMABLE_CHUNK_BYTES % (STREAM_STEP_BYTES as u64), 0);
    }
}
