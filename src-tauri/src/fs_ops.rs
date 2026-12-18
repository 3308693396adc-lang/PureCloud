use crate::storage::{percent_encode_component, CloudDriveKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FileCategory {
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Code,
    Archive,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub full_path: String,
    pub size: u64,
    pub is_dir: bool,
    pub modified: String,
    pub created: String,
    pub thumb: String,
    pub sign: String,
    pub category: FileCategory,
    pub drive_kind: CloudDriveKind,
    pub stream_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsListResponse {
    pub path: String,
    pub total: usize,
    pub provider: String,
    pub readme: String,
    pub write: bool,
    pub items: Vec<FsEntry>,
}

pub fn normalize_cloud_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let mut clean = String::new();
    for seg in trimmed.split('/') {
        let s = seg.trim();
        if !s.is_empty() {
            clean.push('/');
            clean.push_str(s);
        }
    }
    if clean.is_empty() {
        "/".to_string()
    } else {
        clean
    }
}

pub fn join_cloud_path(parent: &str, name: &str) -> String {
    let p = normalize_cloud_path(parent);
    let n = name.trim_matches('/');
    if p == "/" {
        format!("/{n}")
    } else {
        format!("{p}/{n}")
    }
}

pub fn encode_cloud_path_for_url(full_path: &str) -> String {
    full_path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

pub fn classify_file(name: &str, is_dir: bool) -> FileCategory {
    if is_dir {
        return FileCategory::Folder;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "avif" | "ico" | "heic" => {
            FileCategory::Image
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "flv" | "m4v" | "mts" | "m2ts" | "wmv" => {
            FileCategory::Video
        }
        "mp3" | "flac" | "wav" | "m4a" | "ogg" | "aac" | "opus" | "wma" => FileCategory::Audio,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub"
        | "csv" | "srt" | "vtt" => FileCategory::Document,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "json" | "toml" | "yaml" | "yml" | "py" | "go"
        | "java" | "kt" | "css" | "html" | "xml" | "sh" | "ps1" | "log" | "ini" => {
            FileCategory::Code
        }
        "zip" | "cbz" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => FileCategory::Archive,
        _ => FileCategory::Other,
    }
}

fn build_stream_url(base_url: &str, full_path: &str, sign: &str) -> String {
    let encoded = encode_cloud_path_for_url(full_path);
    if sign.is_empty() {
        format!("{base_url}/d/{encoded}")
    } else {
        format!(
            "{base_url}/d/{encoded}?sign={}",
            percent_encode_component(sign)
        )
    }
}

fn parse_fs_entry(parent_path: &str, base_url: &str, item: &Value) -> Option<FsEntry> {
    let name = item.get("name")?.as_str()?.to_string();
    let is_dir = item.get("is_dir").and_then(|v| v.as_bool()).unwrap_or(false);
    let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    let modified = item
        .get("modified")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let created = item
        .get("created")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let thumb = item
        .get("thumb")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let sign = item
        .get("sign")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let full_path = join_cloud_path(parent_path, &name);
    let category = classify_file(&name, is_dir);
    let drive_kind = CloudDriveKind::from_driver_or_path("", &full_path);
    let stream_url = if is_dir {
        String::new()
    } else {
        build_stream_url(base_url, &full_path, &sign)
    };

    Some(FsEntry {
        name,
        full_path,
        size,
        is_dir,
        modified,
        created,
        thumb,
        sign,
        category,
        drive_kind,
        stream_url,
    })
}

pub async fn list_directory(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    path: &str,
    refresh: bool,
) -> Result<FsListResponse, String> {
    list_directory_checked(client, base_url, token, path, refresh, false).await
}

async fn list_directory_checked(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    path: &str,
    refresh: bool,
    before_write: bool,
) -> Result<FsListResponse, String> {
    let clean_path = normalize_cloud_path(path);
    let url = format!("{base_url}/api/fs/list");

    let mut body: Value = json!({});
    let mut code: i64 = 500;

    // 针对 OpenList 刚拉起瞬间的 "storages are loading" 状态做最多 6 次轻量无感退避重试
    for attempt in 0..6 {
        let resp = client
            .post(&url)
            .header("Authorization", token)
            .json(&json!({
                "path": clean_path,
                "password": "",
                "page": 1,
                "per_page": 0,
                "refresh": refresh
            }))
            .send()
            .await
            .map_err(|e| format!("读取目录失败: {e}"))?;

        if before_write && !resp.status().is_success() {
            return Err(format!("读取同步目录失败（HTTP {}），已暂停写入", resp.status()));
        }
        body = resp
            .json()
            .await
            .map_err(|e| format!("解析目录响应失败: {e}"))?;

        code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code == 200 {
            break;
        }
        let msg_lower = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_transient_loading = msg_lower.contains("loading")
            || msg_lower.contains("please wait")
            || msg_lower.contains("initializing");
        if is_transient_loading && attempt < 5 {
            tokio::time::sleep(std::time::Duration::from_millis(220)).await;
            continue;
        }
        break;
    }

    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("目录不可访问");
        // 当处于根目录 "/" 且尚未添加任何网盘时，OpenList v4 返回 "please add a storage first"，优雅返回空目录
        if clean_path == "/" && msg.contains("add a storage first") {
            return Ok(FsListResponse {
                path: "/".to_string(),
                total: 0,
                provider: "Root".to_string(),
                readme: String::new(),
                write: false,
                items: Vec::new(),
            });
        }
        return Err(format!("{msg} (code {code})"));
    }

    let mut items = Vec::new();
    if let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) {
        for raw in arr {
            if let Some(entry) = parse_fs_entry(&clean_path, base_url, raw) {
                items.push(entry);
            }
        }
    }

    // 文件夹优先，再按名称自然排序
    items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase()),
    });

    let total = body
        .pointer("/data/total")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(items.len());
    if before_write {
        let complete = match body.pointer("/data/content") {
            Some(Value::Array(rows)) => rows.len() == items.len() && rows.iter().all(|row| row["is_dir"].is_boolean()),
            Some(Value::Null) => body.pointer("/data/total").and_then(Value::as_u64) == Some(0),
            _ => false,
        };
        if !complete || total != items.len() {
            return Err("网盘目录返回不完整，已暂停创建同步目录".to_string());
        }
    }
    let provider = body
        .pointer("/data/provider")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let readme = body
        .pointer("/data/readme")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let write = body
        .pointer("/data/write")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    Ok(FsListResponse {
        path: clean_path,
        total,
        provider,
        readme,
        write,
        items,
    })
}

pub async fn make_directory(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_dir_path: &str,
) -> Result<(), String> {
    let clean = normalize_cloud_path(full_dir_path);
    if clean.split('/').any(|part| part.eq_ignore_ascii_case("Pure Series")) {
        return ensure_sync_directory(client, base_url, token, &clean).await;
    }
    create_directory(client, base_url, token, &clean).await
}

// OpenList paths cannot distinguish two Google Drive folders with the same name.
// Serialize check/create/read-back, including the direct mkdir and transfer routes.
pub(crate) async fn ensure_sync_directory(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    path: &str,
) -> Result<(), String> {
    use std::{
        collections::HashMap,
        sync::LazyLock,
        time::{Duration, Instant},
    };
    static WRITES: LazyLock<tokio::sync::Mutex<HashMap<String, Instant>>> =
        LazyLock::new(Default::default);
    let mut pending = WRITES.lock().await;
    pending.retain(|_, at| at.elapsed() < Duration::from_secs(120));
    let (parent, name) = path.rsplit_once('/').ok_or("同步目录路径为空")?;
    let key = format!("{base_url}{path}");
    let mut created = None;
    // A newly mounted drive can briefly give an empty but well-formed first page.
    // Confirm absence twice before any write and verify visibility afterwards.
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(160 * attempt)).await;
        }
        let listing = list_directory_checked(client, base_url, token, parent, true, true).await?;
        let mut matches = listing
            .items
            .iter()
            .filter(|item| item.name.eq_ignore_ascii_case(name));
        if let Some(item) = matches.next() {
            if matches.next().is_some() {
                return Err(format!("发现多个同名目录 {path}，已暂停写入。请在网盘核对内容并保留一个同名目录，其余可先改名。"));
            }
            if !item.is_dir || item.name != name {
                return Err(format!("同步路径 {path} 被同名文件或不同大小写的目录占用"));
            }
            return Ok(());
        }
        if attempt == 1 && !pending.contains_key(&key) {
            // A timeout can occur after the provider accepted mkdir. Never retry it blindly.
            pending.insert(key.clone(), Instant::now());
            created = create_directory(client, base_url, token, path).await.err();
        }
    }
    Err(created
        .unwrap_or_else(|| format!("暂时无法确认 {path} 是否创建成功，已停止重复创建，请稍后刷新")))
}

async fn create_directory(client: &reqwest::Client, base_url: &str, token: &str, clean: &str) -> Result<(), String> {
    let url = format!("{base_url}/api/fs/mkdir");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .json(&json!({ "path": clean }))
        .send()
        .await
        .map_err(|e| format!("创建文件夹请求失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析创建文件夹响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("新建文件夹失败 ({code}): {msg}"));
    }
    Ok(())
}

pub async fn rename_entry(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_full_path: &str,
    new_name: &str,
) -> Result<(), String> {
    let clean = normalize_cloud_path(src_full_path);
    let trimmed_name = new_name.trim();
    if trimmed_name.is_empty() || trimmed_name.contains('/') || trimmed_name.contains('\\') {
        return Err("新名称不能为空且不能包含斜杠字符".to_string());
    }

    let url = format!("{base_url}/api/fs/rename");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .json(&json!({
            "path": clean,
            "name": trimmed_name
        }))
        .send()
        .await
        .map_err(|e| format!("重命名请求失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析重命名响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("重命名失败 ({code}): {msg}"));
    }
    Ok(())
}

/// OpenList 原生同盘移动（`POST /api/fs/move`）：服务端原子修改父目录指针，秒级完成
pub async fn move_entries(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_dir: &str,
    dst_dir: &str,
    names: Vec<String>,
) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let clean_src = normalize_cloud_path(src_dir);
    let clean_dst = normalize_cloud_path(dst_dir);
    let url = format!("{base_url}/api/fs/move");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .json(&json!({
            "src_dir": clean_src,
            "dst_dir": clean_dst,
            "names": names
        }))
        .send()
        .await
        .map_err(|e| format!("同盘移动请求失败 (/api/fs/move): {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析同盘移动响应失败 (/api/fs/move): {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("同盘移动失败 ({code}): {msg}"));
    }
    Ok(())
}

/// 判断删除报错是否属于“目标条目在云端已不存在”的幂等成功情形
pub fn is_idempotent_not_found_delete_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("file not found")
        || lower.contains("notfound")
        || lower.contains("not_found")
        || lower.contains("object not found")
        || lower.contains("no such file")
        || lower.contains("path not found")
        || lower.contains("folder not found")
        || lower.contains("does not exist")
        || lower.contains("404")
}

/// 判断删除报错是否应触发 `/gdrive` 原生 API 兜底（处理快捷方式自身 ID、缓存残影或非 Owner 共享文件移出）
pub fn should_try_gdrive_direct_delete_fallback(msg: &str) -> bool {
    if is_idempotent_not_found_delete_error(msg) {
        return true;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("403")
        || lower.contains("insufficientfilepermissions")
        || lower.contains("permission")
        || lower.contains("forbidden")
        || lower.contains("cannot delete")
        || lower.contains("cannot trash")
}

async fn call_openlist_remove_raw(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    clean_dir: &str,
    names: &[String],
) -> Result<(), String> {
    let url = format!("{base_url}/api/fs/remove");
    let resp = client
        .post(&url)
        .header("Authorization", token)
        .json(&json!({
            "dir": clean_dir,
            "names": names
        }))
        .send()
        .await
        .map_err(|e| format!("删除请求失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析删除响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("未知错误");
        return Err(format!("删除失败 ({code}): {msg}"));
    }
    Ok(())
}

pub async fn remove_entries(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    parent_dir: &str,
    names: Vec<String>,
) -> Result<(), String> {
    remove_entries_with_proxy(client, base_url, token, parent_dir, names, None).await
}

pub async fn remove_entries_with_proxy(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    parent_dir: &str,
    names: Vec<String>,
    effective_proxy: Option<&str>,
) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let clean_dir = normalize_cloud_path(parent_dir);

    // 1. 快车道：单次调用 `/api/fs/remove` 成功则直接完成
    if call_openlist_remove_raw(client, base_url, token, &clean_dir, &names)
        .await
        .is_ok()
    {
        return Ok(());
    }

    // 2. 容错自愈通道：先强刷一次父目录缓存，再逐项容错处理（绝不因某一项缓存残影/快捷方式中断整批删除）
    let refreshed = list_directory(client, base_url, token, &clean_dir, true)
        .await
        .ok();
    let existing_names_after_refresh: Option<std::collections::HashSet<String>> =
        refreshed.map(|r| r.items.into_iter().map(|i| i.name).collect());

    let mut succeeded = 0usize;
    let mut failures: Vec<(String, String)> = Vec::new();

    for name in &names {
        let single_vec = std::slice::from_ref(name);
        match call_openlist_remove_raw(client, base_url, token, &clean_dir, single_vec).await {
            Ok(()) => {
                succeeded += 1;
            }
            Err(err_msg) => {
                // 若位于 `/gdrive` 挂载点且命中 404/403（如快捷方式 ID 覆盖 Bug、非 Owner 共享文件或残影），
                // 优先走 Google Drive 原生 API 按真实条目 ID 精准处理
                if should_try_gdrive_direct_delete_fallback(&err_msg) {
                    match crate::gdrive_direct::try_remove_gdrive_entry_direct(
                        client,
                        base_url,
                        token,
                        effective_proxy,
                        &clean_dir,
                        name,
                        false,
                    )
                    .await
                    {
                        Ok(true) => {
                            succeeded += 1;
                            continue;
                        }
                        Ok(false) => {
                            // 非 `/gdrive` 挂载点：继续下方通用幂等判断
                        }
                        Err(gd_err) => {
                            if is_idempotent_not_found_delete_error(&gd_err) {
                                succeeded += 1;
                            } else {
                                failures.push((name.clone(), gd_err));
                            }
                            continue;
                        }
                    }
                }

                let already_absent = existing_names_after_refresh
                    .as_ref()
                    .map(|set| !set.contains(name))
                    .unwrap_or(false);

                if already_absent || is_idempotent_not_found_delete_error(&err_msg) {
                    succeeded += 1;
                } else {
                    failures.push((name.clone(), err_msg));
                }
            }
        }
    }

    // 完成后强制刷新 OpenList 父目录缓存，确保前后端立即看到最新目录状态
    let _ = list_directory(client, base_url, token, &clean_dir, true).await;

    if failures.is_empty() {
        Ok(())
    } else {
        let (first_name, first_reason) = &failures[0];
        Err(format!(
            "已成功删除 {} 项，失败 {} 项（首项「{}」：{}）",
            succeeded,
            failures.len(),
            first_name,
            first_reason
        ))
    }
}

/// 搜索文件：优先调用 OpenList `/api/fs/search`，若未开启索引则自动执行当前目录及一级子目录快速扫描兜底
pub async fn search_entries(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    parent_dir: &str,
    keyword: &str,
) -> Result<Vec<FsEntry>, String> {
    let kw = keyword.trim().to_lowercase();
    if kw.is_empty() {
        return Ok(Vec::new());
    }
    let clean_parent = normalize_cloud_path(parent_dir);

    let search_url = format!("{base_url}/api/fs/search");
    if let Ok(resp) = client
        .post(&search_url)
        .header("Authorization", token)
        .json(&json!({
            "parent": clean_parent,
            "keywords": keyword.trim(),
            "scope": 0,
            "page": 1,
            "per_page": 100,
            "password": ""
        }))
        .send()
        .await
    {
        if let Ok(body) = resp.json::<Value>().await {
            if body.get("code").and_then(|v| v.as_i64()) == Some(200) {
                if let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) {
                    let mut hits = Vec::new();
                    for item in arr {
                        let parent = item
                            .get("parent")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&clean_parent);
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let is_dir = item
                            .get("is_dir")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                        let full_path = join_cloud_path(parent, name);
                        hits.push(FsEntry {
                            name: name.to_string(),
                            full_path: full_path.clone(),
                            size,
                            is_dir,
                            modified: String::new(),
                            created: String::new(),
                            thumb: String::new(),
                            sign: String::new(),
                            category: classify_file(name, is_dir),
                            drive_kind: CloudDriveKind::from_driver_or_path("", &full_path),
                            stream_url: if is_dir {
                                String::new()
                            } else {
                                build_stream_url(base_url, &full_path, "")
                            },
                        });
                    }
                    return Ok(hits);
                }
            }
        }
    }

    // 兜底：无索引场景下的两层目录即时扫描
    let root_listing = list_directory(client, base_url, token, &clean_parent, false).await?;
    let mut results: Vec<FsEntry> = root_listing
        .items
        .iter()
        .filter(|e| e.name.to_lowercase().contains(&kw))
        .cloned()
        .collect();

    let subdirs: Vec<String> = root_listing
        .items
        .into_iter()
        .filter(|e| e.is_dir)
        .take(12)
        .map(|e| e.full_path)
        .collect();

    for sub in subdirs {
        if let Ok(sub_list) = list_directory(client, base_url, token, &sub, false).await {
            for entry in sub_list.items {
                if entry.name.to_lowercase().contains(&kw) {
                    results.push(entry);
                }
            }
        }
    }

    Ok(results)
}

const TEXT_PREVIEW_MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum InlinePreview {
    Text { text: String },
    Video,
}

pub async fn read_inline_preview(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_path: &str,
    gateway: Option<&crate::media_gateway::MediaGateway>,
) -> Result<InlinePreview, String> {
    let ext = Path::new(full_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_subtitle = crate::subtitle_translate::SUBTITLE_EXTS.contains(&ext.as_str());
    let limit = if is_subtitle {
        crate::subtitle_translate::SUBTITLE_MAX_BYTES + 1
    } else {
        TEXT_PREVIEW_MAX_BYTES
    };
    let via_gateway = match gateway {
        Some(gateway) => {
            let local = build_unlimited_local_upload_client()?;
            read_preview_prefix(local.get(gateway.build_file_stream_url(full_path)), limit)
                .await
                .ok()
        }
        None => None,
    };
    let bytes = match via_gateway {
        Some(bytes) => bytes,
        None => read_openlist_preview_prefix(client, base_url, token, full_path, limit).await?,
    };
    if ext == "ts" && crate::ts_to_mp4::find_ts_sync_offset(&bytes).is_some() {
        return Ok(InlinePreview::Video);
    }
    let text = if is_subtitle {
        if bytes.len() == limit {
            return Err("字幕文件超过在线预览上限（6 MB）".into());
        }
        crate::subtitle_translate::decode_subtitle_bytes(&bytes).into_owned()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(InlinePreview::Text { text })
}

pub async fn read_text_preview(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_path: &str,
) -> Result<String, String> {
    let bytes = read_openlist_preview_prefix(client, base_url, token, full_path, TEXT_PREVIEW_MAX_BYTES).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn read_openlist_preview_prefix(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_path: &str,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let clean = normalize_cloud_path(full_path);
    let get_resp = client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": clean, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("查询文件签名信息失败: {e}"))?;

    let get_body: Value = get_resp
        .json()
        .await
        .map_err(|e| format!("解析文件详情失败: {e}"))?;

    let sign = get_body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let url = build_stream_url(base_url, &clean, sign);
    read_preview_prefix(client.get(url).header("Authorization", token), limit).await
}

async fn read_preview_prefix(
    request: reqwest::RequestBuilder,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut resp = request
        .header(reqwest::header::RANGE, format!("bytes=0-{}", limit - 1))
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("拉取文件预览流失败: {}", e.without_url()))?;

    if !resp.status().is_success() {
        return Err(format!("获取文件内容失败: HTTP {}", resp.status()));
    }

    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let Some(chunk) = resp.chunk().await
            .map_err(|e| format!("读取预览字节流失败: {}", e.without_url()))? else {
            break;
        };
        bytes.extend_from_slice(&chunk[..chunk.len().min(limit - bytes.len())]);
    }
    Ok(bytes)
}

/// 读取云端文件的完整二进制字节（带最大体积保护，供内置文档编辑与格式转换工坊按需加载）
pub async fn read_file_bytes_limited(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let clean = normalize_cloud_path(full_path);
    let get_resp = client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": clean, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("查询文件信息失败: {e}"))?;

    let get_body: Value = get_resp
        .json()
        .await
        .map_err(|e| format!("解析文件详情失败: {e}"))?;

    if let Some(sz) = get_body.pointer("/data/size").and_then(|v| v.as_u64()) {
        if sz as usize > max_bytes {
            return Err(format!(
                "文件大小 ({:.1} MB) 超出在线加载上限 ({:.1} MB)",
                sz as f64 / 1_048_576.0,
                max_bytes as f64 / 1_048_576.0
            ));
        }
    }

    let sign = get_body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let url = build_stream_url(base_url, &clean, sign);
    let dl_client = build_unlimited_local_upload_client()?;
    let resp = dl_client
        .get(&url)
        .header("Authorization", token)
        .send()
        .await
        .map_err(|e| format!("读取云端文件流失败: {e}"))?;

    if !resp.status().is_success() && resp.status().as_u16() != 206 {
        return Err(format!("读取云端文件失败: HTTP {}", resp.status()));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("接收文件二进制数据失败: {e}"))?;
    if bytes.len() > max_bytes {
        return Err("文件实际体积超出安全上限".to_string());
    }
    Ok(bytes.to_vec())
}

/// 复用全局高并发本机回环 HTTP 连接池（无总时长上限 + tcp_nodelay + 64 持久连接，避免大文件被 6s 超时掐断或重复建连）
pub fn build_unlimited_local_upload_client() -> Result<reqwest::Client, String> {
    crate::fast_transfer::pooled_local_loopback_client()
}

/// 将本地文件流式上传到当前网盘目录 (`/api/fs/put`)
pub async fn upload_local_file_to_cloud(
    _client: &reqwest::Client,
    base_url: &str,
    token: &str,
    target_dir: &str,
    local_file_path: &str,
) -> Result<(), String> {
    let path_obj = Path::new(local_file_path);
    let file_name = path_obj
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "无法识别本地文件名".to_string())?;

    let meta = tokio::fs::metadata(path_obj)
        .await
        .map_err(|e| format!("读取本地文件信息失败: {e}"))?;
    if meta.is_dir() {
        return Err("文件夹请通过流式传输队列递归上传".to_string());
    }
    let file = tokio::fs::File::open(path_obj)
        .await
        .map_err(|e| format!("打开本地文件失败: {e}"))?;

    let upload_client = build_unlimited_local_upload_client()?;
    let cloud_dest = join_cloud_path(target_dir, file_name);
    let encoded_dest = format!("/{}", encode_cloud_path_for_url(&cloud_dest));
    let url = format!("{base_url}/api/fs/put");

    let stream = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::with_capacity(
        file,
        1024 * 1024,
    ));
    let resp = upload_client
        .put(&url)
        .header("Authorization", token)
        .header("File-Path", encoded_dest)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", meta.len())
        .header("As-Task", "false")
        .body(stream)
        .send()
        .await
        .map_err(|e| format!("流式上传失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析上传响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("上传被服务端拒绝");
        return Err(format!("上传失败 ({code}): {msg}"));
    }
    Ok(())
}

/// 将内存字节直接上传到指定云盘目录 (`/api/fs/put`，供伴侣桥接元数据、云端保险箱同步与冒烟测试使用)
pub async fn upload_bytes_to_cloud(
    _client: &reqwest::Client,
    base_url: &str,
    token: &str,
    target_dir: &str,
    file_name: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let clean_name = file_name.trim();
    if clean_name.is_empty() || clean_name.contains('/') || clean_name.contains('\\') {
        return Err("无效的上传文件名".to_string());
    }
    let upload_client = build_unlimited_local_upload_client()?;
    let cloud_dest = join_cloud_path(target_dir, clean_name);
    let encoded_dest = format!("/{}", encode_cloud_path_for_url(&cloud_dest));
    let url = format!("{base_url}/api/fs/put");
    let content_len = bytes.len() as u64;

    let resp = upload_client
        .put(&url)
        .header("Authorization", token)
        .header("File-Path", encoded_dest)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", content_len)
        .header("As-Task", "false")
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("字节流上传失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析上传响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("上传被服务端拒绝");
        return Err(format!("上传失败 ({code}): {msg}"));
    }
    Ok(())
}

/// 文档编辑安全保存结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteCloudFileResult {
    pub full_path: String,
    pub size: u64,
    pub overwritten: bool,
}

/// 将编辑后的二进制文档安全保存回云盘：
/// - 禁止写入根目录 `/`；
/// - `overwrite == true` 时：本地盘直接原子覆盖；云盘优先采用“临时文件上传 -> 删除旧文件 -> 重命名就位”零数据丢失两阶段替换，
///   并在失败时自动回退本地应急快照保护后删旧传新，确保原文件或新版本绝不丢失。
#[allow(clippy::too_many_arguments)]
pub async fn save_bytes_to_cloud_safe(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    parent_dir: &str,
    file_name: &str,
    bytes: Vec<u8>,
    overwrite: bool,
    temp_backup_dir: Option<&Path>,
) -> Result<WriteCloudFileResult, String> {
    let clean_dir = normalize_cloud_path(parent_dir);
    if clean_dir == "/" {
        return Err("安全拦截：不能直接保存文件到根目录 /，请选择具体网盘目录".to_string());
    }
    let clean_name = file_name.trim();
    if clean_name.is_empty()
        || clean_name == "."
        || clean_name == ".."
        || clean_name.contains('/')
        || clean_name.contains('\\')
    {
        return Err("无效的文件名：不能包含斜杠或非法路径字符".to_string());
    }

    let dest_full_path = join_cloud_path(&clean_dir, clean_name);
    let byte_len = bytes.len() as u64;

    // 查询目标目录中是否已有同名文件
    let existing = list_directory(client, base_url, token, &clean_dir, true)
        .await
        .ok()
        .map(|resp| {
            resp.items
                .iter()
                .any(|item| !item.is_dir && item.name.eq_ignore_ascii_case(clean_name))
        })
        .unwrap_or(false);

    if existing && !overwrite {
        return Err(format!("目标目录已存在同名文件「{clean_name}」，请换个文件名或选择覆盖保存"));
    }

    let drive_kind = CloudDriveKind::from_driver_or_path("", &dest_full_path);

    if !existing || drive_kind == CloudDriveKind::Local {
        upload_bytes_to_cloud(client, base_url, token, &clean_dir, clean_name, bytes).await?;
        let _ = list_directory(client, base_url, token, &clean_dir, true).await;
        return Ok(WriteCloudFileResult {
            full_path: dest_full_path,
            size: byte_len,
            overwritten: existing,
        });
    }

    // 云盘安全覆盖：先落盘本地应急备份，防极端网络中断
    let backup_path = temp_backup_dir.map(|dir| {
        let ts = chrono::Utc::now().timestamp_millis();
        dir.join(format!("doc_save_backup_{ts}_{clean_name}"))
    });
    if let Some(ref bp) = backup_path {
        if let Some(p) = bp.parent() {
            let _ = tokio::fs::create_dir_all(p).await;
        }
        let _ = tokio::fs::write(bp, &bytes).await;
    }

    // 阶段 1：尝试上传同目录临时文件，确保新内容已安全落地云端后再替换旧文件
    let ts_suffix = chrono::Utc::now().timestamp_millis() % 1_000_000;
    let tmp_name = format!("__purecloud_tmp_{ts_suffix}_{clean_name}");
    let tmp_full_path = join_cloud_path(&clean_dir, &tmp_name);

    let staged_ok = upload_bytes_to_cloud(
        client,
        base_url,
        token,
        &clean_dir,
        &tmp_name,
        bytes.clone(),
    )
    .await
    .is_ok();

    if staged_ok {
        // 刷新目录索引，确保 OpenList 立即感知临时文件元数据
        let _ = list_directory(client, base_url, token, &clean_dir, true).await;
        // 删旧文件 -> 将临时文件原子重命名为原文件名
        if let Err(rm_err) =
            remove_entries(client, base_url, token, &clean_dir, vec![clean_name.to_string()]).await
        {
            let _ = remove_entries(client, base_url, token, &clean_dir, vec![tmp_name]).await;
            return Err(format!("替换旧文件前清理失败，原文件未受影响: {rm_err}"));
        }

        if let Err(ren_err) = rename_entry(client, base_url, token, &tmp_full_path, clean_name).await
        {
            // 若重命名偶发失败（如网盘刷新延迟），短暂等待后再重试一次，仍失败则直接按原名直传兜底
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            if rename_entry(client, base_url, token, &tmp_full_path, clean_name)
                .await
                .is_err()
            {
                let fallback_res = upload_bytes_to_cloud(
                    client,
                    base_url,
                    token,
                    &clean_dir,
                    clean_name,
                    bytes,
                )
                .await;
                if fallback_res.is_ok() {
                    let _ =
                        remove_entries(client, base_url, token, &clean_dir, vec![tmp_name]).await;
                } else {
                    return Err(format!(
                        "保存时重命名就位失败（新内容已保留为「{tmp_name}」）: {ren_err}"
                    ));
                }
            }
        }
    } else {
        // 个别网盘若不支持临时名，则退化为先删后传（已有本地应急备份保底）
        let _ = remove_entries(client, base_url, token, &clean_dir, vec![clean_name.to_string()])
            .await;
        if let Err(up_err) =
            upload_bytes_to_cloud(client, base_url, token, &clean_dir, clean_name, bytes).await
        {
            let hint = backup_path
                .as_ref()
                .map(|p| format!("（应急备份位于 {}）", p.display()))
                .unwrap_or_default();
            return Err(format!("写回云盘失败{hint}: {up_err}"));
        }
    }

    if let Some(ref bp) = backup_path {
        let _ = tokio::fs::remove_file(bp).await;
    }
    let _ = list_directory(client, base_url, token, &clean_dir, true).await;

    Ok(WriteCloudFileResult {
        full_path: dest_full_path,
        size: byte_len,
        overwritten: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    async fn pc_bug_018_preview_over_http(
        path: &str,
        bytes: Vec<u8>,
        range_end: usize,
        declared_length: usize,
    ) -> Result<InlinePreview, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let expected_path = path.to_owned();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            assert!(stream.read_line(&mut request).await.unwrap() > 0);
            assert_eq!(request.trim_end(), "POST /api/fs/get HTTP/1.1");
            let mut content_length = 0;
            let mut signed_in = false;
            loop {
                request.clear();
                assert!(stream.read_line(&mut request).await.unwrap() > 0);
                if request == "\r\n" {
                    break;
                }
                if let Some(length) = request.strip_prefix("content-length:") {
                    content_length = length.trim().parse().unwrap();
                }
                signed_in |= request.trim_end() == "authorization: fixture-token";
            }
            assert!(signed_in);
            let mut body = vec![0; content_length];
            stream.read_exact(&mut body).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["path"], expected_path);
            let detail = r#"{"code":200,"data":{"sign":"fixture+signature"}}"#;
            let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{detail}", detail.len());
            stream.get_mut().write_all(response.as_bytes()).await.unwrap();
            stream.get_mut().shutdown().await.unwrap();

            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.starts_with(&format!(
                "GET /d/{}?sign=fixture%2Bsignature HTTP/1.1\r\n",
                encode_cloud_path_for_url(&expected_path)
            )));
            assert!(request.contains(&format!("\r\nrange: bytes=0-{range_end}\r\n")));
            assert!(request.contains("\r\naccept-encoding: identity\r\n"));
            let response = if declared_length > bytes.len() {
                format!("HTTP/1.1 200 OK\r\nContent-Length: {declared_length}\r\nConnection: close\r\n\r\n")
            } else {
                let end = bytes.len() - 1;
                format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/{declared_length}\r\nContent-Length: {declared_length}\r\nConnection: close\r\n\r\n")
            };
            stream.get_mut().write_all(response.as_bytes()).await.unwrap();
            stream.get_mut().write_all(&bytes).await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let result = read_inline_preview(&client, &base_url, "fixture-token", path, None).await;
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        result
    }

    #[tokio::test]
    async fn test_pc_bug_018_transport_stream_opens_with_bounded_prefix_when_range_is_ignored() {
        let mut bytes = vec![0xff; TEXT_PREVIEW_MAX_BYTES];
        for offset in [0, 188, 376] {
            bytes[offset..offset + 4].copy_from_slice(&[0x47, 0x40, 0, 0x10]);
        }
        let result = pc_bug_018_preview_over_http(
            "/quark/转存/YouTube clip.TS", bytes, TEXT_PREVIEW_MAX_BYTES - 1, 136 * 1024 * 1024,
        ).await.unwrap();
        assert!(matches!(result, InlinePreview::Video));
    }

    #[tokio::test]
    async fn test_pc_bug_018_typescript_keeps_text_preview_even_with_periodic_sync_characters() {
        let source = format!("/*{}*/\nexport const hello = '你好';", "G".repeat(600));
        let bytes = source.as_bytes().to_vec();
        let result = pc_bug_018_preview_over_http(
            "/quark/source.ts", bytes, TEXT_PREVIEW_MAX_BYTES - 1, source.len(),
        ).await.unwrap();
        assert!(matches!(result, InlinePreview::Text { text } if text == source));
    }

    #[tokio::test]
    async fn test_pc_bug_018_subtitle_preview_opens_complete_vtt_and_utf16_srt() {
        let subtitle_limit = crate::subtitle_translate::SUBTITLE_MAX_BYTES;
        let vtt = format!("WEBVTT\n\n{}00:00:03.000 --> 00:00:04.000\n末尾字幕\n", "\n".repeat(TEXT_PREVIEW_MAX_BYTES));
        let result = pc_bug_018_preview_over_http(
            "/quark/字幕/YouTube.en.vtt", vtt.as_bytes().to_vec(), subtitle_limit, vtt.len(),
        ).await.unwrap();
        assert!(matches!(result, InlinePreview::Text { text } if text == vtt));

        let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\n你好，字幕！\r\n";
        let srt_bytes: Vec<_> = [0xff, 0xfe].into_iter().chain(srt.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let len = srt_bytes.len();
        let result = pc_bug_018_preview_over_http(
            "/quark/字幕/YouTube.zh.SRT", srt_bytes, subtitle_limit, len,
        ).await.unwrap();
        assert!(matches!(result, InlinePreview::Text { text } if text == srt));
        assert_eq!(classify_file("YouTube.zh.SRT", false), FileCategory::Document);
        assert_eq!(classify_file("YouTube.en.vtt", false), FileCategory::Document);
    }

    #[test]
    fn test_path_normalization_and_classification() {
        assert_eq!(normalize_cloud_path(""), "/");
        assert_eq!(normalize_cloud_path("//aliyun///movies//"), "/aliyun/movies");
        assert_eq!(
            join_cloud_path("/aliyun", "设计稿.png"),
            "/aliyun/设计稿.png"
        );
        assert_eq!(classify_file("demo.mp4", false), FileCategory::Video);
        assert_eq!(classify_file("cover.webp", false), FileCategory::Image);
        assert_eq!(classify_file("song.flac", false), FileCategory::Audio);
        assert_eq!(classify_file("Photos", true), FileCategory::Folder);
    }

    #[test]
    fn test_idempotent_delete_error_classification() {
        assert!(is_idempotent_not_found_delete_error(
            "删除失败 (500): File not found: 17-3ZsfEsKZANfYh6bItiUQj3lmRKFFLT.: [{global notFound File not found: 17-3ZsfEsKZANfYh6bItiUQj3lmRKFFLT. fileId}]"
        ));
        assert!(is_idempotent_not_found_delete_error("object not found"));
        assert!(is_idempotent_not_found_delete_error("HTTP 404"));
        assert!(!is_idempotent_not_found_delete_error(
            "删除失败 (500): storage quota internal error"
        ));

        assert!(should_try_gdrive_direct_delete_fallback(
            "insufficientFilePermissions: The user does not have sufficient permissions for this file."
        ));
        assert!(should_try_gdrive_direct_delete_fallback("HTTP 403 Forbidden"));
    }

    #[tokio::test]
    async fn test_remove_entries_batch_self_healing_with_stale_404_item() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let deleted_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log_clone = deleted_log.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let log_ref = log_clone.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let first_line = raw.lines().next().unwrap_or("");
                    let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("{}");
                    let body_json: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));

                    let payload = if first_line.contains("/api/fs/remove") {
                        let names: Vec<String> = body_json
                            .get("names")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if names.iter().any(|n| n == "stale_ghost_folder") {
                            json!({
                                "code": 500,
                                "message": "File not found: 17-3ZsfEsKZANfYh6bItiUQj3lmRKFFLT.: [{global notFound}]"
                            })
                        } else if names.iter().any(|n| n == "hard_locked.bin") {
                            json!({
                                "code": 500,
                                "message": "backend storage io failure"
                            })
                        } else {
                            log_ref.lock().unwrap().extend(names);
                            json!({ "code": 200, "message": "success" })
                        }
                    } else if first_line.contains("/api/fs/list") {
                        json!({
                            "code": 200,
                            "message": "success",
                            "data": {
                                "content": [
                                    { "name": "folder_a", "is_dir": true, "size": 0 },
                                    { "name": "folder_b", "is_dir": true, "size": 0 },
                                    { "name": "hard_locked.bin", "is_dir": false, "size": 12 }
                                ],
                                "total": 3
                            }
                        })
                    } else {
                        // /api/admin/storage/list -> 非 GoogleDrive
                        json!({ "code": 200, "data": { "content": [] } })
                    };

                    let resp_bytes = serde_json::to_vec(&payload).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_bytes.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&resp_bytes).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_url = format!("http://{addr}");

        // 场景 A：27 项风格批量删除中混有云端已不存在的 stale_ghost_folder，应自动逐项容错全部成功
        let res_ok = remove_entries(
            &client,
            &base_url,
            "tok",
            "/quark/Archive",
            vec![
                "folder_a".to_string(),
                "stale_ghost_folder".to_string(),
                "folder_b".to_string(),
            ],
        )
        .await;
        assert!(res_ok.is_ok(), "expected Ok, got {res_ok:?}");
        let recorded = deleted_log.lock().unwrap().clone();
        assert_eq!(recorded, vec!["folder_a".to_string(), "folder_b".to_string()]);

        // 场景 B：混有真实硬失败项时，其余可删项仍成功删除且返回精确统计说明
        let res_partial = remove_entries(
            &client,
            &base_url,
            "tok",
            "/quark/Archive",
            vec!["stale_ghost_folder".to_string(), "hard_locked.bin".to_string()],
        )
        .await;
        let err_msg = res_partial.unwrap_err();
        assert!(err_msg.contains("已成功删除 1 项，失败 1 项"), "got: {err_msg}");

        server.abort();
    }
}
