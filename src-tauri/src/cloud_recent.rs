use crate::cloud_export::{
    build_google_http_client, obtain_gdrive_access_token, GoogleDriveMountCreds,
};
use crate::fs_ops::{
    classify_file, join_cloud_path, list_directory, normalize_cloud_path, FileCategory,
};
use crate::media_gateway::MediaGateway;
use crate::openlist::OpenListManager;
use crate::proxy::{resolve_effective_proxy_with_data_dir, ResolvedProxy};
use crate::storage::{percent_encode_component, CloudDriveKind};
use futures_util::future::join_all;
use reqwest::header::{HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const QUARK_CLIENT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch";
const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 长期保留上限：保留 30 天内、最多 300 条记录，新条目插入前排、旧条目往后顺延
pub const RECENT_MAX_RECORDS: usize = 300;
pub const RECENT_RETENTION_MS: i64 = 30 * 24 * 3600 * 1000;
/// 最小合法时间戳（2001-01-01），严禁将 0 或畸形时间戳伪造为“刚刚”
const MIN_VALID_EPOCH_MS: i64 = 978_307_200_000;
/// 同一父目录下未观看过的纯云端同步条目保留上限，防止 40+ 集电视剧霸屏淹没首页
const MAX_UNWATCHED_SYNCED_PER_DIR: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRecentItem {
    pub full_path: String,
    pub name: String,
    #[serde(default)]
    pub size: u64,
    pub category: FileCategory,
    pub drive_kind: CloudDriveKind,
    #[serde(default)]
    pub thumb: String,
    #[serde(default)]
    pub stream_url: String,
    #[serde(default)]
    pub modified: String,
    /// "opened" | "uploaded" | "saved" | "converted" | "synced"
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub playback_time: Option<f64>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub last_frame_data_url: Option<String>,
    #[serde(default)]
    pub cover_data_url: Option<String>,
}

fn default_source() -> String {
    "opened".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRecentSyncReport {
    pub items: Vec<CloudRecentItem>,
    /// Fresh playback evidence only. The merged store may carry a newer file timestamp.
    #[serde(default)]
    pub watched: Vec<CloudRecentItem>,
    pub synced_drives: Vec<String>,
    #[serde(default)]
    pub drive_counts: HashMap<String, usize>,
    #[serde(default)]
    pub drive_notes: HashMap<String, String>,
    pub synced_at_ms: i64,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 解析常见 ISO 8601 时间戳（如 `2026-11-24T13:20:00.123Z` 或 `2026-11-24T21:20:00+08:00`）为毫秒级 Unix 时间戳
pub fn parse_rfc3339_to_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: i64 = s[5..7].parse().ok()?;
    let day: i64 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let minute: i64 = s[14..16].parse().ok()?;
    let second: i64 = s[17..19].parse().ok()?;
    if !(2000..=2150).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits: String = after_dot
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            let ms_str = match digits.len() {
                1 => format!("{digits}00"),
                2 => format!("{digits}0"),
                _ => digits[..3].to_string(),
            };
            millis = ms_str.parse().unwrap_or(0);
        }
        rest = &after_dot[digits.len()..];
    }

    let mut tz_offset_secs: i64 = 0;
    if let Some(sign_ch) = rest.chars().next() {
        if sign_ch == '+' || sign_ch == '-' {
            let sign = if sign_ch == '+' { 1 } else { -1 };
            let tz = &rest[1..];
            let (zh, zm) = if let Some((h, m)) = tz.split_once(':') {
                (h.parse::<i64>().unwrap_or(0), m.parse::<i64>().unwrap_or(0))
            } else if tz.len() >= 4 {
                (
                    tz[0..2].parse::<i64>().unwrap_or(0),
                    tz[2..4].parse::<i64>().unwrap_or(0),
                )
            } else {
                (0, 0)
            };
            tz_offset_secs = sign * (zh * 3600 + zm * 60);
        }
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - tz_offset_secs;
    Some(secs * 1000 + millis)
}

/// Howard Hinnant 公历日期转 Unix 天数算法（1970-01-01 为 0）
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn format_ms_to_iso_fallback(ms: i64) -> String {
    if ms < MIN_VALID_EPOCH_MS {
        return String::new();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if mo <= 2 { 1 } else { 0 };
    format!("{year:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// 标准化毫秒时间戳（兼容秒级 10 位时间戳与毫秒级 13 位时间戳，过滤 0 与无效小值）
fn normalize_timestamp_ms(raw: i64) -> i64 {
    if raw <= 0 {
        0
    } else if raw < 10_000_000_000 {
        let ms = raw * 1000;
        if ms >= MIN_VALID_EPOCH_MS {
            ms
        } else {
            0
        }
    } else if raw >= MIN_VALID_EPOCH_MS {
        raw
    } else {
        0
    }
}

/// 按优先级从 JSON 对象中提取第一个严格大于 0 的合法毫秒时间戳（避免 `l_updated_at: 0` 遮蔽真实 `updated_at`）
fn pick_first_valid_ts_ms(obj: &Value, keys: &[&str]) -> i64 {
    for &k in keys {
        if let Some(val) = obj.get(k) {
            if let Some(n) = val
                .as_i64()
                .or_else(|| val.as_u64().map(|u| u as i64))
                .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            {
                let ms = normalize_timestamp_ms(n);
                if ms >= MIN_VALID_EPOCH_MS {
                    return ms;
                }
            } else if let Some(s) = val.as_str() {
                if let Some(ms) = parse_rfc3339_to_ms(s) {
                    if ms >= MIN_VALID_EPOCH_MS {
                        return ms;
                    }
                }
            }
        }
    }
    0
}

fn is_stale_local_gateway_url(u: &str) -> bool {
    let trimmed = u.trim();
    trimmed.starts_with("http://127.0.0.1:") && trimmed.contains("/cg-media/")
}

fn parent_dir_of(full_path: &str) -> &str {
    match full_path.rfind('/') {
        Some(idx) if idx > 0 => &full_path[..idx],
        _ => "/",
    }
}

const INTERNAL_SYNC_EXACT_NAMES: &[&str] = &[
    "_recording_sync_manifest.json",
    "manifest.json",
    "workspace_state.json",
    "pureview_state.json",
    "pureread_state.json",
    "library_state.json",
    "sync_state.json",
    "categories.json",
    "tombstones.json",
    "recent_activity.json",
    "meta.json",
    ".pure_series_lock",
    ".ds_store",
    "thumbs.db",
    "desktop.ini",
];

const INTERNAL_SYNC_EXTS: &[&str] = &[
    ".blob",
    ".prpak",
    ".tmp",
    ".part",
    ".crdownload",
    ".staging",
    ".lock",
];

const PURE_SERIES_APP_PREFIXES: &[&str] = &[
    "/pure series/purenote/",
    "/pure series/pureread/",
    "/pure series/pureview/",
];

const PURE_SERIES_INTERNAL_DIRS: &[&str] = &[
    "state/",
    "objects/",
    "blobs/",
    "chunks/",
    "thumbs/",
    ".pure_sync/",
];

/// 判断是否为三端后台同步系统文件或系统临时垃圾文件（应在主页最近列表拦截）
pub fn is_internal_sync_system_file(full_path: &str, name: &str) -> bool {
    let norm_path = if full_path.trim().is_empty() {
        String::new()
    } else {
        normalize_cloud_path(full_path).to_ascii_lowercase()
    };

    let base_from_path = norm_path.rsplit('/').next().unwrap_or("");
    let lower_name = {
        let trimmed = name.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            base_from_path.to_string()
        } else {
            trimmed
        }
    };

    if !lower_name.is_empty() {
        if lower_name.starts_with("._") {
            return true;
        }
        if INTERNAL_SYNC_EXACT_NAMES.contains(&lower_name.as_str()) {
            return true;
        }
        if INTERNAL_SYNC_EXTS
            .iter()
            .any(|ext| lower_name.ends_with(ext))
        {
            return true;
        }
    }

    if norm_path.is_empty() {
        return false;
    }

    for prefix in PURE_SERIES_APP_PREFIXES {
        if let Some(pos) = norm_path.find(prefix) {
            let rel = &norm_path[pos + prefix.len()..];
            if PURE_SERIES_INTERNAL_DIRS
                .iter()
                .any(|dir| rel.starts_with(dir) || rel.contains(&format!("/{dir}")))
            {
                return true;
            }
            if let Some(after_books) = rel.strip_prefix("books/") {
                if let Some(book_rel) = after_books.strip_suffix("/knowledge.md") {
                    if !book_rel.is_empty() && !book_rel.contains('/') {
                        return true;
                    }
                }
            }
        }
    }

    false
}

/// 同一父目录下未观看过的纯云端同步 (`synced`) 文件限流（最多保留最新 3 条），
/// 但全部保留带播放进度或 `opened` 的记录，防止一整季 46 集电视剧挤爆首页。
pub fn cap_same_dir_synced_items(mut items: Vec<CloudRecentItem>) -> Vec<CloudRecentItem> {
    items.sort_by(|a, b| {
        let a_watched = a.playback_time.unwrap_or(0.0) > 0.5 || a.source == "opened";
        let b_watched = b.playback_time.unwrap_or(0.0) > 0.5 || b.source == "opened";
        b_watched
            .cmp(&a_watched)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
    });

    let mut per_dir_unwatched: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let is_watched_or_opened =
            item.playback_time.unwrap_or(0.0) > 0.5 || item.source == "opened";
        if is_watched_or_opened || item.source != "synced" {
            out.push(item);
            continue;
        }
        let dir_key = parent_dir_of(&item.full_path).to_string();
        let cnt = per_dir_unwatched.entry(dir_key).or_insert(0);
        if *cnt < MAX_UNWATCHED_SYNCED_PER_DIR {
            *cnt += 1;
            out.push(item);
        }
    }
    out.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    out
}

// ============================================================================
// 本地磁盘持久化（存放在 Release\data\recent_activity.json，严格零 AppData）
// ============================================================================

pub fn load_recent_activity_store(data_dir: &Path) -> Vec<CloudRecentItem> {
    let path = data_dir.join("recent_activity.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let items: Vec<CloudRecentItem> = serde_json::from_str(&raw).unwrap_or_default();
    let had_dirty_sync_files = items
        .iter()
        .any(|it| is_internal_sync_system_file(&it.full_path, &it.name));
    let cleaned = prune_and_sort_recent_items(items, now_epoch_ms());
    if had_dirty_sync_files {
        let tmp = data_dir.join("recent_activity.json.tmp");
        if let Ok(serialized) = serde_json::to_string(&cleaned) {
            if std::fs::write(&tmp, serialized).is_ok() {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
    cleaned
}

pub fn save_recent_activity_store(
    data_dir: &Path,
    incoming: Vec<CloudRecentItem>,
) -> Result<Vec<CloudRecentItem>, String> {
    let merged = prune_and_sort_recent_items(incoming, now_epoch_ms());
    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
    let target = data_dir.join("recent_activity.json");
    let tmp = data_dir.join("recent_activity.json.tmp");
    let serialized =
        serde_json::to_string(&merged).map_err(|e| format!("序列化最近记录失败: {e}"))?;
    std::fs::write(&tmp, serialized).map_err(|e| format!("写入临时最近记录失败: {e}"))?;
    let _ = std::fs::remove_file(&target);
    std::fs::rename(&tmp, &target).map_err(|e| format!("保存最近记录文件失败: {e}"))?;
    Ok(merged)
}

pub fn prune_and_sort_recent_items(
    items: Vec<CloudRecentItem>,
    now_ms: i64,
) -> Vec<CloudRecentItem> {
    let cutoff = now_ms - RECENT_RETENTION_MS;
    let mut by_path: HashMap<String, CloudRecentItem> = HashMap::new();

    for mut item in items {
        let clean_path = normalize_cloud_path(&item.full_path);
        if clean_path == "/" || item.name.trim().is_empty() {
            continue;
        }
        if is_internal_sync_system_file(&clean_path, &item.name) {
            continue;
        }
        item.full_path = clean_path.clone();

        // 严禁把缺失/为 0 的时间戳伪造成 now_ms（“刚刚”）！
        if item.updated_at_ms < MIN_VALID_EPOCH_MS {
            if let Some(parsed) = parse_rfc3339_to_ms(&item.modified) {
                item.updated_at_ms = parsed;
            } else {
                continue;
            }
        }
        if item.updated_at_ms > now_ms + 300_000 {
            item.updated_at_ms = now_ms;
        }
        if item.updated_at_ms < cutoff {
            continue;
        }

        if let Some(prev) = by_path.get_mut(&clean_path) {
            merge_two_recent_items(prev, item);
        } else {
            by_path.insert(clean_path, item);
        }
    }

    let mut list: Vec<CloudRecentItem> = by_path.into_values().collect();
    list.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    list.truncate(RECENT_MAX_RECORDS);
    list
}

pub fn merge_two_recent_items(existing: &mut CloudRecentItem, incoming: CloudRecentItem) {
    // 识别旧版 v0.5.4 同步误标产生的虚假 "uploaded" 且无本地观看进度/截图的脏条目，允许云端真实时间戳向下校准
    let existing_looks_stale_sync_pollution = existing.source == "uploaded"
        && existing.playback_time.unwrap_or(0.0) <= 0.5
        && existing.last_frame_data_url.is_none()
        && existing.cover_data_url.is_none()
        && incoming.source == "synced"
        && incoming.updated_at_ms >= MIN_VALID_EPOCH_MS
        && incoming.updated_at_ms < existing.updated_at_ms;

    if existing_looks_stale_sync_pollution {
        existing.updated_at_ms = incoming.updated_at_ms;
        existing.source = incoming.source.clone();
        if !incoming.modified.is_empty() {
            existing.modified = incoming.modified.clone();
        }
    }

    let incoming_newer = incoming.updated_at_ms >= existing.updated_at_ms;
    if incoming_newer {
        existing.updated_at_ms = incoming.updated_at_ms;
        if !incoming.modified.is_empty() {
            existing.modified = incoming.modified;
        }
        if !incoming.name.is_empty() {
            existing.name = incoming.name;
        }
    }
    if incoming.size > 0 && (existing.size == 0 || incoming_newer) {
        existing.size = incoming.size;
    }

    // source 优先级：真实 "opened"/带播放进度 > 用户主动操作("uploaded"/"saved"/"converted") > 云端同步("synced")
    if incoming.source == "opened"
        && (incoming_newer || incoming.playback_time.unwrap_or(0.0) > 0.5)
    {
        existing.source = "opened".to_string();
    } else if incoming_newer
        && (existing.source == "synced"
            || (existing.source != "opened" && incoming.source != "synced"))
    {
        existing.source = incoming.source;
    }

    // 缩略图与流地址：优先用当前新鲜有效的地址（过滤掉重启前旧端口的 127.0.0.1 地址）
    if !incoming.thumb.trim().is_empty() {
        if existing.thumb.trim().is_empty()
            || is_stale_local_gateway_url(&existing.thumb)
            || !is_stale_local_gateway_url(&incoming.thumb)
            || incoming_newer
        {
            existing.thumb = incoming.thumb;
        }
    }
    if !incoming.stream_url.trim().is_empty() {
        existing.stream_url = incoming.stream_url;
    }

    // 视频播放进度与时长：优先保留更大的有效时长与更新的观看进度
    if let Some(pt) = incoming.playback_time.filter(|&v| v > 0.5) {
        if incoming_newer || existing.playback_time.unwrap_or(0.0) <= 0.5 {
            existing.playback_time = Some(pt);
        }
    }
    if let Some(dur) = incoming.duration.filter(|&v| v > 0.5) {
        if existing.duration.unwrap_or(0.0) <= 0.5 || dur > existing.duration.unwrap_or(0.0) {
            existing.duration = Some(dur);
        }
    }

    // 持久化本地截图与封面 Data URI 永不丢弃
    if incoming.last_frame_data_url.is_some()
        && (existing.last_frame_data_url.is_none() || incoming_newer)
    {
        existing.last_frame_data_url = incoming.last_frame_data_url;
    }
    if incoming.cover_data_url.is_some()
        && (existing.cover_data_url.is_none() || incoming_newer)
    {
        existing.cover_data_url = incoming.cover_data_url;
    }
}

// ============================================================================
// 三大网盘（夸克 / 阿里云盘 / Google Drive）并发云端最近活动同步引擎
// ============================================================================

#[derive(Debug, Clone)]
struct MountedStorageRow {
    mount_path: String,
    driver: String,
    addition: Value,
}

async fn fetch_enabled_storages(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
) -> Vec<MountedStorageRow> {
    let Ok(resp) = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", admin_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in arr {
        if item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let mount_path = item
            .get("mount_path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        if mount_path.is_empty() {
            continue;
        }
        let driver = item
            .get("driver")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let addition_raw = item
            .get("addition")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let addition = serde_json::from_str::<Value>(addition_raw).unwrap_or(Value::Null);
        out.push(MountedStorageRow {
            mount_path,
            driver,
            addition,
        });
    }
    out
}

/// 并发拉取夸克、阿里云盘、Google Drive 云端最近打开/播放/更新记录，与本地 `recent_activity.json` 合并后返回
pub async fn sync_cloud_recent_activity(
    ol_manager: &Arc<Mutex<OpenListManager>>,
    gateway: &Arc<MediaGateway>,
    force: bool,
) -> Result<CloudRecentSyncReport, String> {
    let (local_client, base_url, admin_token, resolved_proxy, gdrive_ok, data_dir) = {
        let mut mgr = ol_manager.lock().await;
        let live_px =
            resolve_effective_proxy_with_data_dir(&mgr.config, Some(&mgr.paths.data_dir));
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            live_px,
            mgr.gdrive_status.reachable,
            mgr.paths.data_dir.clone(),
        )
    };

    let storages = fetch_enabled_storages(&local_client, &base_url, &admin_token).await;

    let quark_storages: Vec<MountedStorageRow> = storages
        .iter()
        .filter(|s| s.driver.to_ascii_lowercase().contains("quark"))
        .cloned()
        .collect();
    let quark_storages_for_repair = quark_storages.clone();
    let aliyun_storages: Vec<MountedStorageRow> = storages
        .iter()
        .filter(|s| {
            let d = s.driver.to_ascii_lowercase();
            d.contains("aliyun") || d.contains("alipan")
        })
        .cloned()
        .collect();
    let gdrive_storages: Vec<MountedStorageRow> = storages
        .iter()
        .filter(|s| s.driver.eq_ignore_ascii_case("GoogleDrive"))
        .cloned()
        .collect();
    let has_gdrive = !gdrive_storages.is_empty();

    let now_ms = now_epoch_ms();
    let cutoff_ms = now_ms - RECENT_RETENTION_MS;

    let gw_q = gateway.clone();
    let lc_q = local_client.clone();
    let bu_q = base_url.clone();
    let at_q = admin_token.clone();
    let q_fut = async move {
        if quark_storages.is_empty() {
            return (Vec::new(), Vec::new(), "未挂载".to_string());
        }
        let futs = quark_storages.into_iter().map(|st| {
            let lc = lc_q.clone();
            let bu = bu_q.clone();
            let at = at_q.clone();
            let gw = gw_q.clone();
            async move {
                match tokio::time::timeout(
                    Duration::from_secs(12),
                    fetch_quark_cloud_recent(&st, &lc, &bu, &at, &gw, cutoff_ms),
                )
                .await
                {
                    Ok(Ok(items)) => Ok(items),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("连接超时".to_string()),
                }
            }
        });
        let mut all_items = Vec::new();
        let mut watched = Vec::new();
        let mut any_ok = false;
        let mut first_err: Option<String> = None;
        for res in join_all(futs).await {
            match res {
                Ok((items, played)) => {
                    watched.extend(played);
                    any_ok = true;
                    all_items.extend(items);
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !any_ok {
            return (Vec::new(), Vec::new(), first_err.unwrap_or_else(|| "连接超时".to_string()));
        }
        let capped = cap_same_dir_synced_items(all_items);
        let note = if capped.is_empty() {
            "近30天无新记录".to_string()
        } else {
            format!("{} 条", capped.len())
        };
        (capped, watched, note)
    };

    let gw_a = gateway.clone();
    let lc_a = local_client.clone();
    let bu_a = base_url.clone();
    let at_a = admin_token.clone();
    let a_fut = async move {
        if aliyun_storages.is_empty() {
            return (Vec::new(), "未挂载".to_string());
        }
        let futs = aliyun_storages.into_iter().map(|st| {
            let lc = lc_a.clone();
            let bu = bu_a.clone();
            let at = at_a.clone();
            let gw = gw_a.clone();
            async move {
                match tokio::time::timeout(
                    Duration::from_secs(12),
                    fetch_aliyun_cloud_recent(&st, &lc, &bu, &at, &gw, cutoff_ms),
                )
                .await
                {
                    Ok(Ok(items)) => Ok(items),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("连接超时".to_string()),
                }
            }
        });
        let mut all_items = Vec::new();
        let mut any_ok = false;
        let mut first_err: Option<String> = None;
        for res in join_all(futs).await {
            match res {
                Ok(items) => {
                    any_ok = true;
                    all_items.extend(items);
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !any_ok {
            return (Vec::new(), first_err.unwrap_or_else(|| "连接超时".to_string()));
        }
        let capped = cap_same_dir_synced_items(all_items);
        let note = if capped.is_empty() {
            "近30天无新记录".to_string()
        } else {
            format!("{} 条", capped.len())
        };
        (capped, note)
    };

    let gw_g = gateway.clone();
    let px_g = resolved_proxy.clone();
    let should_try_gdrive =
        has_gdrive && (gdrive_ok || resolved_proxy.has_any_vpn_or_proxy() || force);
    let g_fut = async move {
        if !has_gdrive {
            return (Vec::new(), "未挂载".to_string());
        }
        if !should_try_gdrive {
            return (Vec::new(), "需开启 VPN".to_string());
        }
        let futs = gdrive_storages.into_iter().map(|st| {
            let px = px_g.clone();
            let gw = gw_g.clone();
            async move {
                let Some(creds) = gdrive_creds_from_storage(&st) else {
                    return Ok(Vec::new());
                };
                match tokio::time::timeout(
                    Duration::from_secs(11),
                    fetch_gdrive_cloud_recent(&creds, &px, &gw, cutoff_ms),
                )
                .await
                {
                    Ok(Ok(items)) => Ok(items),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("VPN 连接超时".to_string()),
                }
            }
        });
        let mut all_items = Vec::new();
        let mut any_ok = false;
        let mut first_err: Option<String> = None;
        for res in join_all(futs).await {
            match res {
                Ok(items) => {
                    any_ok = true;
                    all_items.extend(items);
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if !any_ok {
            return (Vec::new(), first_err.unwrap_or_else(|| "VPN 连接超时".to_string()));
        }
        let capped = cap_same_dir_synced_items(all_items);
        let note = if capped.is_empty() {
            "近30天无新记录".to_string()
        } else {
            format!("{} 条", capped.len())
        };
        (capped, note)
    };

    let ((quark_items, watched, q_note), (aliyun_items, a_note), (gdrive_items, g_note)) =
        tokio::join!(q_fut, a_fut, g_fut);

    let mut synced_drives = Vec::new();
    let mut drive_counts = HashMap::new();
    let mut drive_notes = HashMap::new();

    drive_counts.insert("quark".to_string(), quark_items.len());
    drive_notes.insert("quark".to_string(), q_note);
    if !quark_items.is_empty() {
        synced_drives.push("quark".to_string());
    }

    drive_counts.insert("aliyun".to_string(), aliyun_items.len());
    drive_notes.insert("aliyun".to_string(), a_note);
    if !aliyun_items.is_empty() {
        synced_drives.push("aliyun".to_string());
    }

    drive_counts.insert("gdrive".to_string(), gdrive_items.len());
    drive_notes.insert("gdrive".to_string(), g_note);
    if !gdrive_items.is_empty() {
        synced_drives.push("gdrive".to_string());
    }

    // 加载本地磁盘历史记录并与本次三大网盘云端记录融合（重签旧端口封面而非清空，保障封面永不丢失）
    let mut combined = load_recent_activity_store(&data_dir);
    for item in &mut combined {
        item.thumb = gateway.resign_or_build_thumb_proxy_url(
            &item.thumb,
            &item.drive_kind,
            &item.full_path,
            &item.category,
        );
        item.stream_url = gateway.build_file_stream_url(&item.full_path);
    }

    // 自动无损修复旧版本因夸克 get_path 404 产生的虚假平铺根路径（如 `/quark/某剧.mkv` -> `/quark/电视剧/.../某剧.mkv`），
    // 完整保留用户的观看进度（如已看 33:05）、时长与封面帧！
    for q_st in &quark_storages_for_repair {
        reconcile_flat_quark_paths(&mut combined, &quark_items, &q_st.mount_path, Some(gateway));
        let _ = tokio::time::timeout(
            Duration::from_secs(9),
            repair_remaining_flat_quark_items(
                &mut combined,
                q_st,
                &local_client,
                &base_url,
                &admin_token,
                gateway,
            ),
        )
        .await;
    }

    combined.extend(quark_items);
    combined.extend(aliyun_items);
    combined.extend(gdrive_items);

    let merged = save_recent_activity_store(&data_dir, combined)?;
    Ok(CloudRecentSyncReport {
        items: merged,
        watched,
        synced_drives,
        drive_counts,
        drive_notes,
        synced_at_ms: now_epoch_ms(),
    })
}

// ============================================================================
// 1. 夸克网盘云端近期活动同步（修复 l_updated_at=0 吞时间 + 解析 record_timestamp + 401 Cookie 自愈）
// ============================================================================

#[derive(Debug, Clone)]
struct RawQuarkEntry {
    fid: String,
    pdir_fid: String,
    name: String,
    size: u64,
    updated_at_ms: i64,
    source: String,
    thumb_raw: String,
    played_at_ms: i64,
    playback_time: Option<f64>,
    duration: Option<f64>,
}

fn build_quark_client(cookie: &str) -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(QUARK_CLIENT_UA));
    headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
    let ck_val = HeaderValue::from_str(cookie.trim()).map_err(|_| "无效夸克 Cookie".to_string())?;
    headers.insert("Cookie", ck_val);

    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(9))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_quark_cloud_recent(
    storage: &MountedStorageRow,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    gateway: &Arc<MediaGateway>,
    cutoff_ms: i64,
) -> Result<(Vec<CloudRecentItem>, Vec<CloudRecentItem>), String> {
    let mut cookie = storage
        .addition
        .get("cookie")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if cookie.is_empty() {
        return Err("缺少凭证".to_string());
    }
    let root_fid = storage
        .addition
        .get("root_folder_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .to_string();

    let mut client = build_quark_client(&cookie)?;

    let url_videos = "https://drive-pc.quark.cn/1/clouddrive/file/category?pr=ucpro&fr=pc&cat=video&_page=1&_size=45&_sort=updated_at:desc&_fetch_total=0";
    let url_docs = "https://drive-pc.quark.cn/1/clouddrive/file/category?pr=ucpro&fr=pc&cat=document&_page=1&_size=30&_sort=updated_at:desc&_fetch_total=0";
    let url_root = format!(
        "https://drive-pc.quark.cn/1/clouddrive/file/sort?pr=ucpro&fr=pc&pdir_fid={root_fid}&_page=1&_size=30&_sort=updated_at:desc&_fetch_total=0"
    );

    let (mut r_videos, mut r_docs, mut r_root) = tokio::join!(
        fetch_json_get_with_status(&client, url_videos),
        fetch_json_get_with_status(&client, url_docs),
        fetch_json_get_with_status(&client, &url_root),
    );

    // 若夸克 __puus Cookie 过期返回 401，立即触发 OpenList 刷新目录并回读最新 Cookie 重试一次
    let got_401 = matches!(r_videos, Err(401))
        || matches!(r_docs, Err(401))
        || matches!(r_root, Err(401));
    if got_401 {
        let _ = list_directory(local_client, base_url, admin_token, &storage.mount_path, true).await;
        let fresh_storages = fetch_enabled_storages(local_client, base_url, admin_token).await;
        if let Some(fresh_st) = fresh_storages
            .into_iter()
            .find(|s| s.mount_path == storage.mount_path)
        {
            if let Some(fresh_ck) = fresh_st.addition.get("cookie").and_then(|v| v.as_str()) {
                if !fresh_ck.trim().is_empty() && fresh_ck.trim() != cookie {
                    cookie = fresh_ck.trim().to_string();
                    if let Ok(fresh_client) = build_quark_client(&cookie) {
                        client = fresh_client;
                        let retried = tokio::join!(
                            fetch_json_get_with_status(&client, url_videos),
                            fetch_json_get_with_status(&client, url_docs),
                            fetch_json_get_with_status(&client, &url_root),
                        );
                        r_videos = retried.0;
                        r_docs = retried.1;
                        r_root = retried.2;
                    }
                }
            }
        }
    }

    if matches!(r_videos, Err(401)) && matches!(r_docs, Err(401)) && matches!(r_root, Err(401)) {
        return Err("夸克登录已过期".to_string());
    }

    let mut by_fid: HashMap<String, RawQuarkEntry> = HashMap::new();

    for res_opt in [r_videos.ok(), r_docs.ok(), r_root.ok()].into_iter().flatten() {
        for item in extract_quark_list_items(&res_opt) {
            if let Some(parsed) = parse_quark_raw_item(item, "synced") {
                if parsed.updated_at_ms >= cutoff_ms {
                    upsert_quark_raw(&mut by_fid, parsed);
                }
            }
        }
    }

    if by_fid.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut parent_fids: Vec<String> = by_fid
        .values()
        .map(|e| e.pdir_fid.clone())
        .filter(|fid| !fid.is_empty() && fid != "0" && fid != &root_fid)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    parent_fids.truncate(80);

    let dir_path_map = resolve_quark_parent_paths(&client, &parent_fids, &root_fid).await;

    let mut watched = Vec::new();
    let mut out = Vec::with_capacity(by_fid.len());
    for entry in by_fid.into_values() {
        let rel_dir =
            if entry.pdir_fid.is_empty() || entry.pdir_fid == "0" || entry.pdir_fid == root_fid {
                String::new()
            } else if let Some(rel) = dir_path_map.get(&entry.pdir_fid) {
                rel.clone()
            } else {
                // 严禁把子目录内的文件伪造成虚假根路径 `/quark/<文件名>`（否则会导致点击播放报 HTTP 404/500）
                continue;
            };

        let parent_cloud = if rel_dir.is_empty() {
            storage.mount_path.clone()
        } else {
            join_cloud_path(&storage.mount_path, &rel_dir)
        };
        let full_path = join_cloud_path(&parent_cloud, &entry.name);
        if is_internal_sync_system_file(&full_path, &entry.name) {
            continue;
        }
        let category = classify_file(&entry.name, false);
        let thumb =
            if entry.thumb_raw.starts_with("http://") || entry.thumb_raw.starts_with("https://") {
                gateway.build_thumb_proxy_url(&entry.thumb_raw, &CloudDriveKind::Quark, &full_path)
            } else if category == FileCategory::Video {
                gateway.build_thumb_proxy_url("", &CloudDriveKind::Quark, &full_path)
            } else {
                String::new()
            };

        let item = CloudRecentItem {
            stream_url: gateway.build_file_stream_url(&full_path),
            full_path,
            name: entry.name,
            size: entry.size,
            category,
            drive_kind: CloudDriveKind::Quark,
            thumb,
            modified: format_ms_to_iso_fallback(entry.updated_at_ms),
            source: entry.source,
            updated_at_ms: entry.updated_at_ms,
            playback_time: entry.playback_time,
            duration: entry.duration,
            last_frame_data_url: None,
            cover_data_url: None,
        };
        if item.category == FileCategory::Video && entry.played_at_ms >= cutoff_ms && item.playback_time.is_some() {
            watched.push(CloudRecentItem {
                updated_at_ms: entry.played_at_ms,
                stream_url: String::new(),
                thumb: String::new(),
                ..item.clone()
            });
        }
        out.push(item);
    }

    Ok((out, watched))
}

async fn fetch_json_get_with_status(client: &reqwest::Client, url: &str) -> Result<Value, u16> {
    let resp = client.get(url).send().await.map_err(|_| 0u16)?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err(status);
    }
    if !resp.status().is_success() {
        return Err(status);
    }
    resp.json::<Value>().await.map_err(|_| 500u16)
}

fn extract_quark_list_items(body: &Value) -> Vec<&Value> {
    body.pointer("/data/list")
        .or_else(|| body.get("data"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default()
}

fn parse_quark_raw_item(item: &Value, default_src: &str) -> Option<RawQuarkEntry> {
    let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
        || item.get("file_type").and_then(|v| v.as_i64()) == Some(0);
    if is_dir {
        return None;
    }
    let fid = item.get("fid").and_then(|v| v.as_str())?.trim().to_string();
    let name = item
        .get("file_name")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if fid.is_empty() || name.is_empty() {
        return None;
    }
    let pdir_fid = item
        .get("pdir_fid")
        .and_then(|v| v.as_str())
        .unwrap_or("0")
        .trim()
        .to_string();
    let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);

    // 解析官方夸克视频观看进度 last_play_info（实测真实时间戳字段为 record_timestamp！）
    let mut playback_time: Option<f64> = None;
    let mut play_ts_ms: i64 = 0;
    if let Some(lpi) = item.get("last_play_info") {
        let t = lpi
            .get("time")
            .and_then(|v| v.as_f64())
            .or_else(|| lpi.get("time").and_then(|v| v.as_i64()).map(|n| n as f64))
            .unwrap_or(0.0);
        if t > 0.5 {
            playback_time = Some(t);
        }
        play_ts_ms = pick_first_valid_ts_ms(
            lpi,
            &["record_timestamp", "play_time", "updated_at", "last_play_time"],
        );
    }

    let duration = item
        .get("video_duration")
        .or_else(|| item.pointer("/extra/duration"))
        .and_then(|v| v.as_f64())
        .map(|d| if d > 100_000.0 { d / 1000.0 } else { d })
        .filter(|&d| d > 0.5);

    // 修复关键 Bug：优先取正数 updated_at（防止 l_updated_at=0 吞掉真实时间导致被错标为“刚刚”）
    let file_ts_ms = pick_first_valid_ts_ms(
        item,
        &[
            "updated_at",
            "l_updated_at",
            "last_update_at",
            "created_at",
            "l_created_at",
        ],
    );
    let updated_at_ms = file_ts_ms.max(play_ts_ms);
    if updated_at_ms < MIN_VALID_EPOCH_MS {
        return None;
    }

    let thumb_raw = item
        .get("big_thumbnail")
        .or_else(|| item.get("thumbnail"))
        .or_else(|| item.get("preview_url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let source = if default_src == "opened" || playback_time.is_some() || play_ts_ms > 0 {
        "opened".to_string()
    } else {
        default_src.to_string()
    };

    Some(RawQuarkEntry {
        fid,
        pdir_fid,
        name,
        size,
        updated_at_ms,
        source,
        thumb_raw,
        played_at_ms: play_ts_ms,
        playback_time,
        duration,
    })
}

fn upsert_quark_raw(map: &mut HashMap<String, RawQuarkEntry>, incoming: RawQuarkEntry) {
    if is_internal_sync_system_file("", &incoming.name) {
        return;
    }
    if let Some(prev) = map.get_mut(&incoming.fid) {
        if incoming.updated_at_ms > prev.updated_at_ms {
            prev.updated_at_ms = incoming.updated_at_ms;
        }
        if incoming.source == "opened" {
            prev.source = "opened".to_string();
        }
        if prev.thumb_raw.is_empty() && !incoming.thumb_raw.is_empty() {
            prev.thumb_raw = incoming.thumb_raw;
        }
        if incoming.playback_time.is_some()
            && (prev.playback_time.is_none() || incoming.played_at_ms > prev.played_at_ms)
        {
            prev.played_at_ms = incoming.played_at_ms;
            prev.playback_time = incoming.playback_time;
        }
        if prev.duration.is_none() && incoming.duration.is_some() {
            prev.duration = incoming.duration;
        }
        if prev.size == 0 && incoming.size > 0 {
            prev.size = incoming.size;
        }
    } else {
        map.insert(incoming.fid.clone(), incoming);
    }
}

/// 判断某条夸克记录是否处于挂载点直接根目录（如 `/quark/foo.mkv`，仅 1 层相对路径）
pub fn is_flat_quark_mount_path(full_path: &str, mount_path: &str) -> bool {
    let norm = normalize_cloud_path(full_path);
    let mp = mount_path.trim_end_matches('/');
    let prefix = format!("{mp}/");
    if let Some(rel) = norm.strip_prefix(&prefix) {
        !rel.is_empty() && !rel.contains('/')
    } else {
        false
    }
}

/// 将历史平铺脏路径 `/quark/<文件名>` 无损迁移到本次同步得到的真实嵌套路径 `/quark/子目录/.../<文件名>`，
/// 使 `prune_and_sort_recent_items` 能把旧进度 (`playback_time`)、封面帧与 `opened` 状态合并进真实路径。
pub fn reconcile_flat_quark_paths(
    existing: &mut [CloudRecentItem],
    incoming: &[CloudRecentItem],
    mount_path: &str,
    gateway: Option<&Arc<MediaGateway>>,
) {
    let mut nested_by_name: HashMap<String, Vec<(&str, u64)>> = HashMap::new();
    let mut real_root_names: HashSet<String> = HashSet::new();

    for inc in incoming {
        if inc.drive_kind != CloudDriveKind::Quark {
            continue;
        }
        let key = inc.name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if is_flat_quark_mount_path(&inc.full_path, mount_path) {
            real_root_names.insert(key);
        } else {
            nested_by_name
                .entry(key)
                .or_default()
                .push((inc.full_path.as_str(), inc.size));
        }
    }

    for item in existing.iter_mut() {
        if item.drive_kind != CloudDriveKind::Quark
            || !is_flat_quark_mount_path(&item.full_path, mount_path)
        {
            continue;
        }
        let key = item.name.trim().to_ascii_lowercase();
        if real_root_names.contains(&key) {
            continue;
        }
        if let Some(candidates) = nested_by_name.get(&key) {
            let best = candidates
                .iter()
                .find(|(_, sz)| item.size > 0 && *sz == item.size)
                .or_else(|| candidates.first());
            if let Some(&(real_path, _)) = best {
                item.full_path = real_path.to_string();
                if let Some(gw) = gateway {
                    item.stream_url = gw.build_file_stream_url(real_path);
                }
            }
        }
    }
}

/// 对历史遗留在 `recent_activity.json` 中、且未出现在本次最近 45 条里的旧平铺夸克记录，
/// 通过夸克 `file/search` + `file/info` 反查真实目录并自动无损迁移（避免用户点击历史集数时 404）。
async fn repair_remaining_flat_quark_items(
    existing: &mut [CloudRecentItem],
    storage: &MountedStorageRow,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    gateway: &Arc<MediaGateway>,
) {
    let mut flat_indices: Vec<usize> = existing
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.drive_kind == CloudDriveKind::Quark
                && is_flat_quark_mount_path(&item.full_path, &storage.mount_path)
        })
        .map(|(idx, _)| idx)
        .collect();
    if flat_indices.is_empty() {
        return;
    }
    flat_indices.truncate(18);

    let mut cookie = storage
        .addition
        .get("cookie")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if cookie.is_empty() {
        return;
    }
    let root_fid = storage
        .addition
        .get("root_folder_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .to_string();

    // 先检查最新存储凭证（可能已被 OpenList 刷新）
    let fresh_storages = fetch_enabled_storages(local_client, base_url, admin_token).await;
    if let Some(fresh_st) = fresh_storages
        .into_iter()
        .find(|s| s.mount_path == storage.mount_path)
    {
        if let Some(fresh_ck) = fresh_st.addition.get("cookie").and_then(|v| v.as_str()) {
            if !fresh_ck.trim().is_empty() {
                cookie = fresh_ck.trim().to_string();
            }
        }
    }

    let Ok(client) = build_quark_client(&cookie) else {
        return;
    };

    let mut found_pdirs: Vec<(usize, String)> = Vec::new();
    for chunk in flat_indices.chunks(6) {
        let futs = chunk.iter().map(|&idx| {
            let cli = client.clone();
            let fname = existing[idx].name.clone();
            let fsize = existing[idx].size;
            async move {
                let url = format!(
                    "https://drive-pc.quark.cn/1/clouddrive/file/search?pr=ucpro&fr=pc&q={}&_page=1&_size=8&_fetch_total=0",
                    percent_encode_component(&fname)
                );
                let Ok(body) = fetch_json_get_with_status(&cli, &url).await else {
                    return (idx, None);
                };
                let items = extract_quark_list_items(&body);
                let matched = items
                    .iter()
                    .find(|it| {
                        let is_dir = it.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
                            || it.get("file_type").and_then(|v| v.as_i64()) == Some(0);
                        if is_dir {
                            return false;
                        }
                        let n = it.get("file_name").and_then(|v| v.as_str()).unwrap_or("").trim();
                        let sz = it.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                        n == fname && (fsize == 0 || sz == 0 || sz == fsize)
                    })
                    .or_else(|| {
                        items.iter().find(|it| {
                            let is_dir = it.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
                                || it.get("file_type").and_then(|v| v.as_i64()) == Some(0);
                            if is_dir {
                                return false;
                            }
                            let n = it.get("file_name").and_then(|v| v.as_str()).unwrap_or("").trim();
                            n.eq_ignore_ascii_case(&fname)
                        })
                    });
                let pdir = matched
                    .and_then(|it| it.get("pdir_fid").and_then(|v| v.as_str()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                (idx, pdir)
            }
        });
        for (idx, pdir_opt) in join_all(futs).await {
            if let Some(pdir) = pdir_opt {
                if pdir != "0" && pdir != root_fid {
                    found_pdirs.push((idx, pdir));
                }
            }
        }
    }

    if found_pdirs.is_empty() {
        return;
    }

    let unique_pdirs: Vec<String> = found_pdirs
        .iter()
        .map(|(_, p)| p.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let dir_map = resolve_quark_parent_paths(&client, &unique_pdirs, &root_fid).await;

    for (idx, pdir) in found_pdirs {
        if let Some(rel_dir) = dir_map.get(&pdir) {
            if !rel_dir.is_empty() {
                let parent_cloud = join_cloud_path(&storage.mount_path, rel_dir);
                let real_full = join_cloud_path(&parent_cloud, &existing[idx].name);
                existing[idx].full_path = real_full.clone();
                existing[idx].stream_url = gateway.build_file_stream_url(&real_full);
            }
        }
    }
}

/// 通过夸克真实在线接口 `GET /1/clouddrive/file/info?pr=ucpro&fr=pc&fid=...` 并发逐级上溯父目录，
/// 彻底替换已失效返回 404 的旧 `/1/clouddrive/file/get_path` 接口。
async fn resolve_quark_parent_paths(
    client: &reqwest::Client,
    parent_fids: &[String],
    root_fid: &str,
) -> HashMap<String, String> {
    let mut resolved_paths = HashMap::new();
    if parent_fids.is_empty() {
        return resolved_paths;
    }

    // 缓存：fid -> Some((folder_name, pdir_fid)) | None (查询失败)
    let mut node_cache: HashMap<String, Option<(String, String)>> = HashMap::new();
    let mut pending: Vec<String> = parent_fids
        .iter()
        .filter(|f| !f.is_empty() && f.as_str() != "0" && f.as_str() != root_fid)
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    // 逐层并发拉取未知父目录元信息（最多 12 层深度防死循环）
    for _depth in 0..12 {
        let to_fetch: Vec<String> = pending
            .drain(..)
            .filter(|f| !f.is_empty() && f != "0" && f != root_fid && !node_cache.contains_key(f))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if to_fetch.is_empty() {
            break;
        }

        let mut next_wave: Vec<String> = Vec::new();
        for chunk in to_fetch.chunks(8) {
            let futs = chunk.iter().map(|fid| {
                let cli = client.clone();
                let fid_owned = fid.clone();
                async move {
                    let url = format!(
                        "https://drive-pc.quark.cn/1/clouddrive/file/info?pr=ucpro&fr=pc&fid={}",
                        percent_encode_component(&fid_owned)
                    );
                    let Ok(body) = fetch_json_get_with_status(&cli, &url).await else {
                        return (fid_owned, None);
                    };
                    let data = body.get("data");
                    let name = data
                        .and_then(|d| d.get("file_name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let pdir = data
                        .and_then(|d| d.get("pdir_fid"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("0")
                        .trim()
                        .to_string();
                    if name.is_empty() {
                        (fid_owned, None)
                    } else {
                        (fid_owned, Some((name, pdir)))
                    }
                }
            });

            for (fid, info_opt) in join_all(futs).await {
                if let Some((_, ref pdir)) = info_opt {
                    if !pdir.is_empty()
                        && pdir != "0"
                        && pdir != root_fid
                        && !node_cache.contains_key(pdir)
                    {
                        next_wave.push(pdir.clone());
                    }
                }
                node_cache.insert(fid, info_opt);
            }
        }
        pending = next_wave;
    }

    // 根据缓存链还原每个目标 pdir_fid 的完整相对路径（如 `电视剧/朱元璋 (2006) 1080P`）
    for target_fid in parent_fids {
        if target_fid.is_empty() || target_fid == "0" || target_fid == root_fid {
            continue;
        }
        let mut rev_segs: Vec<String> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut cur = target_fid.clone();
        let mut reached_root = false;

        for _ in 0..14 {
            if cur == root_fid || (root_fid == "0" && (cur.is_empty() || cur == "0")) {
                reached_root = true;
                break;
            }
            if !visited.insert(cur.clone()) {
                break;
            }
            match node_cache.get(&cur) {
                Some(Some((name, pdir))) => {
                    rev_segs.push(name.clone());
                    cur = pdir.clone();
                }
                _ => break,
            }
        }

        if reached_root && !rev_segs.is_empty() {
            rev_segs.reverse();
            resolved_paths.insert(target_fid.clone(), rev_segs.join("/"));
        }
    }

    resolved_paths
}

// ============================================================================
// 2. 阿里云盘云端近期活动同步（优先官方 OpenAPI 全盘按时间直查 + play_cursor，失败回退 OpenList 目录树）
// ============================================================================

#[derive(Debug, Clone)]
struct RawAliyunFile {
    file_id: String,
    parent_file_id: String,
    name: String,
    size: u64,
    modified_str: String,
    updated_at_ms: i64,
    thumb_raw: String,
    playback_time: Option<f64>,
    duration: Option<f64>,
    source: String,
}

async fn fetch_aliyun_cloud_recent(
    storage: &MountedStorageRow,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    gateway: &Arc<MediaGateway>,
    cutoff_ms: i64,
) -> Result<Vec<CloudRecentItem>, String> {
    if let Ok(openapi_items) = fetch_aliyun_recent_via_openapi(
        storage,
        local_client,
        base_url,
        admin_token,
        gateway,
        cutoff_ms,
    )
    .await
    {
        return Ok(openapi_items);
    }

    // 降级兜底：通过 OpenList 遍历活跃目录树（严格过滤 30 天内、绝不伪造时间、来源标 synced）
    fetch_aliyun_recent_via_openlist_tree(
        storage,
        local_client,
        base_url,
        admin_token,
        gateway,
        cutoff_ms,
    )
    .await
}

async fn fetch_aliyun_recent_via_openapi(
    storage: &MountedStorageRow,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    gateway: &Arc<MediaGateway>,
    cutoff_ms: i64,
) -> Result<Vec<CloudRecentItem>, String> {
    let mut access_token = storage
        .addition
        .get("AccessToken")
        .or_else(|| storage.addition.get("access_token"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    if access_token.is_empty() {
        let _ = list_directory(local_client, base_url, admin_token, &storage.mount_path, false).await;
        if let Some(st) = fetch_enabled_storages(local_client, base_url, admin_token)
            .await
            .into_iter()
            .find(|s| s.mount_path == storage.mount_path)
        {
            access_token = st
                .addition
                .get("AccessToken")
                .or_else(|| st.addition.get("access_token"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
        }
    }

    if access_token.is_empty() {
        return Err("未获取到阿里云盘 AccessToken".to_string());
    }

    let drive_type = storage
        .addition
        .get("drive_type")
        .and_then(|v| v.as_str())
        .unwrap_or("resource")
        .to_ascii_lowercase();
    let root_folder_id = storage
        .addition
        .get("root_folder_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("root")
        .to_string();

    let client = reqwest::Client::builder()
        .no_proxy()
        .user_agent(DESKTOP_UA)
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(9))
        .build()
        .map_err(|e| e.to_string())?;

    let mut drive_info_resp = client
        .post("https://openapi.alipan.com/adrive/v1.0/user/getDriveInfo")
        .bearer_auth(&access_token)
        .json(&json!({}))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if drive_info_resp.status().as_u16() == 401 {
        let _ = list_directory(local_client, base_url, admin_token, &storage.mount_path, true).await;
        if let Some(st) = fetch_enabled_storages(local_client, base_url, admin_token)
            .await
            .into_iter()
            .find(|s| s.mount_path == storage.mount_path)
        {
            if let Some(tk) = st
                .addition
                .get("AccessToken")
                .or_else(|| st.addition.get("access_token"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                access_token = tk.trim().to_string();
                drive_info_resp = client
                    .post("https://openapi.alipan.com/adrive/v1.0/user/getDriveInfo")
                    .bearer_auth(&access_token)
                    .json(&json!({}))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
    }

    if !drive_info_resp.status().is_success() {
        return Err(format!("阿里云盘 OpenAPI HTTP {}", drive_info_resp.status()));
    }
    let drive_info: Value = drive_info_resp.json().await.map_err(|e| e.to_string())?;
    let drive_id = if drive_type.contains("backup") {
        drive_info
            .get("backup_drive_id")
            .or_else(|| drive_info.get("default_drive_id"))
            .and_then(|v| v.as_str())
    } else {
        drive_info
            .get("resource_drive_id")
            .or_else(|| drive_info.get("default_drive_id"))
            .and_then(|v| v.as_str())
    }
    .unwrap_or("")
    .trim()
    .to_string();
    if drive_id.is_empty() {
        return Err("未能获取阿里云盘 drive_id".to_string());
    }

    // 并发查询全盘最近更新文件与最近更新视频
    let (all_res, vid_res) = tokio::join!(
        query_aliyun_openapi_search(&client, &access_token, &drive_id, "type = 'file'", 45),
        query_aliyun_openapi_search(
            &client,
            &access_token,
            &drive_id,
            "type = 'file' and category = 'video'",
            35
        ),
    );

    let mut by_id: HashMap<String, RawAliyunFile> = HashMap::new();
    for item in all_res.into_iter().chain(vid_res.into_iter()) {
        if let Some(parsed) = parse_aliyun_openapi_item(&item) {
            if parsed.updated_at_ms >= cutoff_ms {
                by_id.entry(parsed.file_id.clone()).or_insert(parsed);
            }
        }
    }
    if by_id.is_empty() {
        return Ok(Vec::new());
    }

    // 向上回溯目录名链（最多 5 层）还原 `/aliyun/.../文件名`
    let mut folder_cache: HashMap<String, Option<(String, String)>> = HashMap::new();
    let mut frontier: Vec<String> = by_id
        .values()
        .map(|f| f.parent_file_id.clone())
        .filter(|p| !p.is_empty() && p != "root" && p != &root_folder_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .take(36)
        .collect();

    for _depth in 0..5 {
        let to_fetch: Vec<String> = frontier
            .into_iter()
            .filter(|id| !folder_cache.contains_key(id) && id != "root" && id != &root_folder_id)
            .collect();
        if to_fetch.is_empty() {
            break;
        }
        let futs = to_fetch.into_iter().map(|fid| {
            let c = client.clone();
            let tk = access_token.clone();
            let did = drive_id.clone();
            async move {
                let meta = fetch_aliyun_folder_meta(&c, &tk, &did, &fid).await;
                (fid, meta)
            }
        });
        let results = join_all(futs).await;
        let mut next_frontier = Vec::new();
        for (fid, meta_opt) in results {
            if let Some((_, ref next_p)) = meta_opt {
                if !next_p.is_empty()
                    && next_p != "root"
                    && next_p != &root_folder_id
                    && !folder_cache.contains_key(next_p)
                {
                    next_frontier.push(next_p.clone());
                }
            }
            folder_cache.insert(fid, meta_opt);
        }
        frontier = next_frontier;
    }

    let mut out = Vec::with_capacity(by_id.len());
    for f in by_id.into_values() {
        let mut segs = Vec::new();
        let mut cur = f.parent_file_id.clone();
        let mut reached_root = cur.is_empty() || cur == "root" || cur == root_folder_id;
        let mut guard = 0;
        while !reached_root && guard < 6 {
            guard += 1;
            if let Some(Some((fname, next_p))) = folder_cache.get(&cur) {
                segs.push(fname.clone());
                if next_p.is_empty() || next_p == "root" || next_p == &root_folder_id {
                    reached_root = true;
                } else {
                    cur = next_p.clone();
                }
            } else {
                break;
            }
        }
        if !reached_root && root_folder_id != "root" {
            continue;
        }
        segs.reverse();
        let parent_cloud = if segs.is_empty() {
            storage.mount_path.clone()
        } else {
            join_cloud_path(&storage.mount_path, &segs.join("/"))
        };
        let full_path = join_cloud_path(&parent_cloud, &f.name);
        if is_internal_sync_system_file(&full_path, &f.name) {
            continue;
        }
        let category = classify_file(&f.name, false);
        let thumb = if f.thumb_raw.starts_with("http://") || f.thumb_raw.starts_with("https://") {
            gateway.build_thumb_proxy_url(&f.thumb_raw, &CloudDriveKind::Aliyun, &full_path)
        } else if category == FileCategory::Video {
            gateway.build_thumb_proxy_url("", &CloudDriveKind::Aliyun, &full_path)
        } else {
            String::new()
        };

        out.push(CloudRecentItem {
            stream_url: gateway.build_file_stream_url(&full_path),
            full_path,
            name: f.name,
            size: f.size,
            category,
            drive_kind: CloudDriveKind::Aliyun,
            thumb,
            modified: f.modified_str,
            source: f.source,
            updated_at_ms: f.updated_at_ms,
            playback_time: f.playback_time,
            duration: f.duration,
            last_frame_data_url: None,
            cover_data_url: None,
        });
    }

    Ok(out)
}

async fn query_aliyun_openapi_search(
    client: &reqwest::Client,
    access_token: &str,
    drive_id: &str,
    query: &str,
    limit: usize,
) -> Vec<Value> {
    let Ok(resp) = client
        .post("https://openapi.alipan.com/adrive/v1.0/openFile/search")
        .bearer_auth(access_token)
        .json(&json!({
            "drive_id": drive_id,
            "limit": limit,
            "order_by": "updated_at DESC",
            "query": query
        }))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    body.get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

async fn fetch_aliyun_folder_meta(
    client: &reqwest::Client,
    access_token: &str,
    drive_id: &str,
    file_id: &str,
) -> Option<(String, String)> {
    let resp = client
        .post("https://openapi.alipan.com/adrive/v1.0/openFile/get")
        .bearer_auth(access_token)
        .json(&json!({
            "drive_id": drive_id,
            "file_id": file_id
        }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let name = body.get("name")?.as_str()?.trim().to_string();
    let parent = body
        .get("parent_file_id")
        .and_then(|v| v.as_str())
        .unwrap_or("root")
        .trim()
        .to_string();
    Some((name, parent))
}

fn parse_aliyun_openapi_item(item: &Value) -> Option<RawAliyunFile> {
    if item.get("type").and_then(|v| v.as_str()) == Some("folder") {
        return None;
    }
    let file_id = item.get("file_id")?.as_str()?.trim().to_string();
    let name = item.get("name")?.as_str()?.trim().to_string();
    if file_id.is_empty() || name.is_empty() || name.starts_with("._") {
        return None;
    }
    let parent_file_id = item
        .get("parent_file_id")
        .and_then(|v| v.as_str())
        .unwrap_or("root")
        .trim()
        .to_string();
    let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    let mod_str = item
        .get("updated_at")
        .or_else(|| item.get("created_at"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let updated_at_ms = parse_rfc3339_to_ms(&mod_str)?;
    if updated_at_ms < MIN_VALID_EPOCH_MS {
        return None;
    }

    let play_cursor = item
        .get("play_cursor")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
        .filter(|&v| v > 0.5);

    let duration = item
        .pointer("/video_media_metadata/duration")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
        .filter(|&v| v > 0.5);

    let thumb_raw = item
        .get("thumbnail")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let source = if play_cursor.is_some() {
        "opened".to_string()
    } else {
        "synced".to_string()
    };

    Some(RawAliyunFile {
        file_id,
        parent_file_id,
        name,
        size,
        modified_str: mod_str,
        updated_at_ms,
        thumb_raw,
        playback_time: play_cursor,
        duration,
        source,
    })
}

async fn fetch_aliyun_recent_via_openlist_tree(
    storage: &MountedStorageRow,
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    gateway: &Arc<MediaGateway>,
    cutoff_ms: i64,
) -> Result<Vec<CloudRecentItem>, String> {
    let root_listing =
        list_directory(local_client, base_url, admin_token, &storage.mount_path, false).await?;

    let mut all_files = Vec::new();
    let mut subdirs: Vec<(String, i64)> = Vec::new();

    for entry in root_listing.items {
        let ts = parse_rfc3339_to_ms(&entry.modified).unwrap_or(0);
        if entry.is_dir {
            subdirs.push((entry.full_path, ts));
        } else if ts >= cutoff_ms {
            all_files.push((entry, ts));
        }
    }

    subdirs.sort_by(|a, b| b.1.cmp(&a.1));
    let top_dirs: Vec<String> = subdirs.into_iter().take(8).map(|(p, _)| p).collect();

    let level1_futs = top_dirs.into_iter().map(|dir_path| {
        let c = local_client.clone();
        let u = base_url.to_string();
        let t = admin_token.to_string();
        async move { list_directory(&c, &u, &t, &dir_path, false).await.ok() }
    });
    let level1_results = join_all(level1_futs).await;

    let mut level2_dirs: Vec<(String, i64)> = Vec::new();
    for listing_opt in level1_results {
        if let Some(listing) = listing_opt {
            for entry in listing.items {
                let ts = parse_rfc3339_to_ms(&entry.modified).unwrap_or(0);
                if entry.is_dir {
                    level2_dirs.push((entry.full_path, ts));
                } else if ts >= cutoff_ms {
                    all_files.push((entry, ts));
                }
            }
        }
    }

    level2_dirs.sort_by(|a, b| b.1.cmp(&a.1));
    let top_l2: Vec<String> = level2_dirs.into_iter().take(4).map(|(p, _)| p).collect();
    let level2_futs = top_l2.into_iter().map(|dir_path| {
        let c = local_client.clone();
        let u = base_url.to_string();
        let t = admin_token.to_string();
        async move { list_directory(&c, &u, &t, &dir_path, false).await.ok() }
    });
    for listing_opt in join_all(level2_futs).await {
        if let Some(listing) = listing_opt {
            for entry in listing.items {
                if !entry.is_dir {
                    let ts = parse_rfc3339_to_ms(&entry.modified).unwrap_or(0);
                    if ts >= cutoff_ms {
                        all_files.push((entry, ts));
                    }
                }
            }
        }
    }

    all_files.sort_by(|a, b| b.1.cmp(&a.1));
    let mut out = Vec::new();
    for (entry, ts) in all_files.into_iter().take(45) {
        if is_internal_sync_system_file(&entry.full_path, &entry.name) {
            continue;
        }
        let thumb = if entry.thumb.starts_with("http://") || entry.thumb.starts_with("https://") {
            gateway.build_thumb_proxy_url(&entry.thumb, &CloudDriveKind::Aliyun, &entry.full_path)
        } else if entry.category == FileCategory::Video {
            gateway.build_thumb_proxy_url("", &CloudDriveKind::Aliyun, &entry.full_path)
        } else {
            String::new()
        };
        out.push(CloudRecentItem {
            stream_url: gateway.build_file_stream_url(&entry.full_path),
            full_path: entry.full_path,
            name: entry.name,
            size: entry.size,
            category: entry.category,
            drive_kind: CloudDriveKind::Aliyun,
            thumb,
            modified: entry.modified,
            source: "synced".to_string(),
            updated_at_ms: ts,
            playback_time: None,
            duration: None,
            last_frame_data_url: None,
            cover_data_url: None,
        });
    }

    Ok(out)
}

// ============================================================================
// 3. Google Drive 云端近期活动同步（viewedByMeTime 打开 + modifiedTime 同步 + 高清官方封面）
// ============================================================================

#[derive(Debug, Clone)]
struct RawGdriveRecentFile {
    id: String,
    name: String,
    size: u64,
    parent_id: String,
    modified_str: String,
    updated_at_ms: i64,
    source: String,
    thumb_raw: String,
    duration: Option<f64>,
}

fn gdrive_creds_from_storage(storage: &MountedStorageRow) -> Option<GoogleDriveMountCreds> {
    let refresh_token = storage
        .addition
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if refresh_token.is_empty() {
        return None;
    }
    Some(GoogleDriveMountCreds {
        mount_path: storage.mount_path.clone(),
        root_folder_id: storage
            .addition
            .get("root_folder_id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("root")
            .to_string(),
        refresh_token,
        client_id: storage
            .addition
            .get("client_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        client_secret: storage
            .addition
            .get("client_secret")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
        use_online_api: storage
            .addition
            .get("use_online_api")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        api_url_address: storage
            .addition
            .get("api_url_address")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
    })
}

async fn fetch_gdrive_cloud_recent(
    creds: &GoogleDriveMountCreds,
    resolved_proxy: &ResolvedProxy,
    gateway: &Arc<MediaGateway>,
    cutoff_ms: i64,
) -> Result<Vec<CloudRecentItem>, String> {
    let g_client = build_google_http_client(resolved_proxy.effective_proxy.as_deref())?;
    let access_token = obtain_gdrive_access_token(&g_client, creds).await?;

    let query = "trashed = false and mimeType != 'application/vnd.google-apps.folder'";
    let fields =
        "files(id,name,mimeType,size,createdTime,modifiedTime,viewedByMeTime,thumbnailLink,parents,videoMediaMetadata)";

    let (viewed_res, modified_res) = tokio::join!(
        query_gdrive_recent_list(&g_client, &access_token, query, "viewedByMeTime desc", fields, 35),
        query_gdrive_recent_list(&g_client, &access_token, query, "modifiedTime desc", fields, 35),
    );

    let mut by_id: HashMap<String, RawGdriveRecentFile> = HashMap::new();
    for item in viewed_res {
        if let Some(parsed) = parse_gdrive_recent_item(&item, true) {
            if parsed.updated_at_ms >= cutoff_ms {
                upsert_gdrive_raw(&mut by_id, parsed);
            }
        }
    }
    for item in modified_res {
        if let Some(parsed) = parse_gdrive_recent_item(&item, false) {
            if parsed.updated_at_ms >= cutoff_ms {
                upsert_gdrive_raw(&mut by_id, parsed);
            }
        }
    }
    if by_id.is_empty() {
        return Ok(Vec::new());
    }

    let mut folder_cache: HashMap<String, Option<(String, Option<String>)>> = HashMap::new();
    let mut unique_parents: Vec<String> = by_id
        .values()
        .map(|f| f.parent_id.clone())
        .filter(|p| !p.is_empty() && p != &creds.root_folder_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    unique_parents.truncate(40);

    let mut frontier = unique_parents;
    for _depth in 0..5 {
        let to_fetch: Vec<String> = frontier
            .into_iter()
            .filter(|id| !folder_cache.contains_key(id) && id != &creds.root_folder_id)
            .collect();
        if to_fetch.is_empty() {
            break;
        }
        let futs = to_fetch.into_iter().map(|fid| {
            let gc = g_client.clone();
            let tk = access_token.clone();
            async move {
                let meta = fetch_gdrive_folder_name_parent(&gc, &tk, &fid).await;
                (fid, meta)
            }
        });
        let results = join_all(futs).await;
        let mut next_frontier = Vec::new();
        for (fid, meta_opt) in results {
            if let Some((_, Some(ref next_p))) = meta_opt {
                if next_p != &creds.root_folder_id && !folder_cache.contains_key(next_p) {
                    next_frontier.push(next_p.clone());
                }
            }
            folder_cache.insert(fid, meta_opt);
        }
        frontier = next_frontier;
    }

    let mut out = Vec::with_capacity(by_id.len());
    for file in by_id.into_values() {
        let mut segs: Vec<String> = Vec::new();
        let mut cur_pid = file.parent_id.clone();
        let mut guard_steps = 0;
        let mut reached_root = cur_pid.is_empty() || cur_pid == creds.root_folder_id;

        while !reached_root && guard_steps < 6 {
            guard_steps += 1;
            if let Some(Some((fname, next_p))) = folder_cache.get(&cur_pid) {
                if next_p.is_none()
                    && (fname.eq_ignore_ascii_case("My Drive") || fname == "我的云端硬盘")
                {
                    reached_root = true;
                    break;
                }
                segs.push(fname.clone());
                match next_p {
                    Some(np) if np == &creds.root_folder_id => {
                        reached_root = true;
                    }
                    Some(np) => {
                        cur_pid = np.clone();
                    }
                    None => {
                        reached_root = true;
                    }
                }
            } else {
                break;
            }
        }

        if !reached_root && creds.root_folder_id != "root" {
            continue;
        }
        segs.reverse();
        let parent_cloud = if segs.is_empty() {
            creds.mount_path.clone()
        } else {
            join_cloud_path(&creds.mount_path, &segs.join("/"))
        };
        let full_path = join_cloud_path(&parent_cloud, &file.name);
        if is_internal_sync_system_file(&full_path, &file.name) {
            continue;
        }
        let category = classify_file(&file.name, false);

        let thumb =
            if file.thumb_raw.starts_with("http://") || file.thumb_raw.starts_with("https://") {
                let hi_thumb = if file.thumb_raw.contains("=s220") {
                    file.thumb_raw.replace("=s220", "=s400")
                } else {
                    file.thumb_raw.clone()
                };
                gateway.build_thumb_proxy_url(&hi_thumb, &CloudDriveKind::Gdrive, &full_path)
            } else if category == FileCategory::Video {
                gateway.build_thumb_proxy_url("", &CloudDriveKind::Gdrive, &full_path)
            } else {
                String::new()
            };

        out.push(CloudRecentItem {
            stream_url: gateway.build_file_stream_url(&full_path),
            full_path,
            name: file.name,
            size: file.size,
            category,
            drive_kind: CloudDriveKind::Gdrive,
            thumb,
            modified: file.modified_str,
            source: file.source,
            updated_at_ms: file.updated_at_ms,
            playback_time: None,
            duration: file.duration,
            last_frame_data_url: None,
            cover_data_url: None,
        });
    }

    Ok(out)
}

async fn query_gdrive_recent_list(
    g_client: &reqwest::Client,
    access_token: &str,
    q: &str,
    order_by: &str,
    fields: &str,
    page_size: usize,
) -> Vec<Value> {
    let Ok(mut url) = Url::parse("https://www.googleapis.com/drive/v3/files") else {
        return Vec::new();
    };
    url.query_pairs_mut()
        .append_pair("q", q)
        .append_pair("orderBy", order_by)
        .append_pair("fields", fields)
        .append_pair("includeItemsFromAllDrives", "true")
        .append_pair("supportsAllDrives", "true")
        .append_pair("pageSize", &page_size.to_string());

    let Ok(resp) = g_client
        .get(url)
        .bearer_auth(access_token)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    body.get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

async fn fetch_gdrive_folder_name_parent(
    g_client: &reqwest::Client,
    access_token: &str,
    folder_id: &str,
) -> Option<(String, Option<String>)> {
    let url = format!(
        "https://www.googleapis.com/drive/v3/files/{}?fields=id,name,parents&supportsAllDrives=true",
        folder_id
    );
    let resp = g_client
        .get(&url)
        .bearer_auth(access_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let name = body.get("name")?.as_str()?.trim().to_string();
    let parent = body
        .pointer("/parents/0")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some((name, parent))
}

fn parse_gdrive_recent_item(item: &Value, from_viewed: bool) -> Option<RawGdriveRecentFile> {
    let id = item.get("id")?.as_str()?.trim().to_string();
    let name = item.get("name")?.as_str()?.trim().to_string();
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let size = item
        .get("size")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let parent_id = item
        .pointer("/parents/0")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let created_str = item
        .get("createdTime")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mod_str = item
        .get("modifiedTime")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let view_str = item
        .get("viewedByMeTime")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let created_ms = parse_rfc3339_to_ms(&created_str).unwrap_or(0);
    let mod_ms = parse_rfc3339_to_ms(&mod_str).unwrap_or(0);
    let view_ms = parse_rfc3339_to_ms(&view_str).unwrap_or(0);
    let is_video = classify_file(&name, false) == FileCategory::Video;
    // Google Drive 上传/保存文件瞬间常会自动填充与 createdTime/modifiedTime 几乎一致的 viewedByMeTime，
    // 对视频须要求 viewedByMeTime 明确晚于写入时间 >5 秒，才认定为真实“事后打开观看过”。
    let genuinely_viewed_video =
        view_ms >= MIN_VALID_EPOCH_MS && view_ms > mod_ms.max(created_ms) + 5_000;
    let (updated_at_ms, source) = if is_video {
        if genuinely_viewed_video {
            (view_ms, "opened".to_string())
        } else {
            (mod_ms.max(view_ms).max(created_ms), "synced".to_string())
        }
    } else if from_viewed && view_ms >= MIN_VALID_EPOCH_MS {
        (view_ms.max(mod_ms), "opened".to_string())
    } else if view_ms >= MIN_VALID_EPOCH_MS && view_ms > mod_ms {
        (view_ms, "opened".to_string())
    } else {
        (mod_ms.max(view_ms), "synced".to_string())
    };
    if updated_at_ms < MIN_VALID_EPOCH_MS {
        return None;
    }

    let thumb_raw = item
        .get("thumbnailLink")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let duration = item
        .pointer("/videoMediaMetadata/durationMillis")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .map(|ms| ms / 1000.0)
        .filter(|&d| d > 0.5);

    Some(RawGdriveRecentFile {
        id,
        name,
        size,
        parent_id,
        modified_str: if !mod_str.is_empty() {
            mod_str
        } else {
            view_str
        },
        updated_at_ms,
        source,
        thumb_raw,
        duration,
    })
}

fn upsert_gdrive_raw(map: &mut HashMap<String, RawGdriveRecentFile>, incoming: RawGdriveRecentFile) {
    if is_internal_sync_system_file("", &incoming.name) {
        return;
    }
    if let Some(prev) = map.get_mut(&incoming.id) {
        if incoming.updated_at_ms > prev.updated_at_ms {
            prev.updated_at_ms = incoming.updated_at_ms;
        }
        if incoming.source == "opened" {
            prev.source = "opened".to_string();
        }
        if prev.thumb_raw.is_empty() && !incoming.thumb_raw.is_empty() {
            prev.thumb_raw = incoming.thumb_raw;
        }
        if prev.duration.is_none() && incoming.duration.is_some() {
            prev.duration = incoming.duration;
        }
    } else {
        map.insert(incoming.id.clone(), incoming);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pc_bug_021_cloud_playback_uses_watch_time_and_allows_rewind() {
        let mut map = HashMap::new();
        for (time, at) in [(280, 1800000000), (40, 1800000010), (500, 1799999999)] {
            let raw = serde_json::json!({
                "fid":"episode", "file_name":"洪武大案.mp4", "updated_at":1800000999_i64,
                "last_play_info":{"time":time, "record_timestamp":at}
            });
            upsert_quark_raw(&mut map, parse_quark_raw_item(&raw, "synced").unwrap());
        }
        let episode = &map["episode"];
        assert_eq!(episode.played_at_ms, 1800000010000);
        assert_eq!(episode.playback_time, Some(40.0));
        assert!(episode.updated_at_ms > episode.played_at_ms);
    }

    #[test]
    fn test_rfc3339_parsing_and_roundtrip() {
        let ms = parse_rfc3339_to_ms("2026-11-24T13:20:00.500Z").expect("should parse UTC");
        let ms_cn = parse_rfc3339_to_ms("2026-11-24T21:20:00.500+08:00").expect("should parse +08");
        assert_eq!(ms, ms_cn);
        assert_eq!(format_ms_to_iso_fallback(ms), "2026-11-24T13:20:00Z");
        assert_eq!(parse_rfc3339_to_ms("0001-01-01T00:00:00Z"), None);
    }

    #[test]
    fn test_quark_zero_l_updated_at_uses_real_updated_at_and_record_timestamp() {
        let raw = json!({
            "fid": "abc123",
            "pdir_fid": "dir1",
            "file_name": "Founding.Emperor.of.Ming.Dynasty.S01E46.mkv",
            "size": 2054668750u64,
            "file_type": 1,
            "l_updated_at": 0,
            "updated_at": 1793946696503i64,
            "last_play_info": {
                "time": 111,
                "record_timestamp": 1793979310232i64
            }
        });
        let parsed = parse_quark_raw_item(&raw, "synced").expect("must parse");
        assert_eq!(parsed.updated_at_ms, 1793979310232i64);
        assert_eq!(parsed.source, "opened");
        assert_eq!(parsed.playback_time, Some(111.0));

        let unwatched = json!({
            "fid": "abc124",
            "pdir_fid": "dir1",
            "file_name": "Founding.Emperor.of.Ming.Dynasty.S01E45.mkv",
            "size": 2042713121u64,
            "file_type": 1,
            "l_updated_at": 0,
            "updated_at": 1793946696189i64,
            "last_play_info": { "time": 0 }
        });
        let parsed2 = parse_quark_raw_item(&unwatched, "synced").expect("must parse");
        assert_eq!(parsed2.updated_at_ms, 1793946696189i64);
        assert_eq!(parsed2.source, "synced");
        assert_eq!(parsed2.playback_time, None);
    }

    #[test]
    fn test_zero_timestamp_never_faked_as_just_now() {
        let now = 1_800_000_000_000i64;
        let items = vec![CloudRecentItem {
            full_path: "/quark/bad.mkv".into(),
            name: "bad.mkv".into(),
            size: 100,
            category: FileCategory::Video,
            drive_kind: CloudDriveKind::Quark,
            thumb: String::new(),
            stream_url: String::new(),
            modified: String::new(),
            source: "synced".into(),
            updated_at_ms: 0,
            playback_time: None,
            duration: None,
            last_frame_data_url: None,
            cover_data_url: None,
        }];
        let out = prune_and_sort_recent_items(items, now);
        assert!(out.is_empty(), "缺失有效时间戳的条目绝不应伪造为刚刚");
    }

    #[test]
    fn test_cap_same_dir_synced_items_prevents_tv_series_flood() {
        let now = 1_800_000_000_000i64;
        let mut items = Vec::new();
        for ep in 1..=20 {
            items.push(CloudRecentItem {
                full_path: format!("/quark/电视剧/朱元璋/E{ep:02}.mkv"),
                name: format!("E{ep:02}.mkv"),
                size: 1_900_000_000,
                category: FileCategory::Video,
                drive_kind: CloudDriveKind::Quark,
                thumb: String::new(),
                stream_url: String::new(),
                modified: String::new(),
                source: if ep == 5 { "opened".into() } else { "synced".into() },
                updated_at_ms: now - (ep as i64) * 1000,
                playback_time: if ep == 5 { Some(320.0) } else { None },
                duration: None,
                last_frame_data_url: None,
                cover_data_url: None,
            });
        }
        let capped = cap_same_dir_synced_items(items);
        // 1 条已看 (E05) + 最多 3 条同目录未看 = 4 条
        assert_eq!(capped.len(), 4);
        assert!(capped.iter().any(|x| x.name == "E05.mkv"));
    }

    #[test]
    fn test_recent_retention_30_days_and_merge() {
        let now = 1_800_000_000_000i64;
        let twenty_days_ago = now - 20 * 24 * 3600 * 1000;
        let forty_days_ago = now - 40 * 24 * 3600 * 1000;

        let items = vec![
            CloudRecentItem {
                full_path: "/quark/Movies/demo.mp4".into(),
                name: "demo.mp4".into(),
                size: 1024,
                category: FileCategory::Video,
                drive_kind: CloudDriveKind::Quark,
                thumb: "http://127.0.0.1:50000/cg-media/thumb?old=1".into(),
                stream_url: String::new(),
                modified: String::new(),
                source: "synced".into(),
                updated_at_ms: twenty_days_ago,
                playback_time: None,
                duration: None,
                last_frame_data_url: Some("data:image/jpeg;base64,AAA".into()),
                cover_data_url: None,
            },
            CloudRecentItem {
                full_path: "/quark/Movies/demo.mp4".into(),
                name: "demo.mp4".into(),
                size: 1024,
                category: FileCategory::Video,
                drive_kind: CloudDriveKind::Quark,
                thumb: "http://127.0.0.1:61234/cg-media/thumb?fresh=1".into(),
                stream_url: String::new(),
                modified: String::new(),
                source: "opened".into(),
                updated_at_ms: now - 1000,
                playback_time: Some(125.0),
                duration: Some(3600.0),
                last_frame_data_url: None,
                cover_data_url: None,
            },
            CloudRecentItem {
                full_path: "/gdrive/old.pdf".into(),
                name: "old.pdf".into(),
                size: 500,
                category: FileCategory::Document,
                drive_kind: CloudDriveKind::Gdrive,
                thumb: String::new(),
                stream_url: String::new(),
                modified: String::new(),
                source: "opened".into(),
                updated_at_ms: forty_days_ago,
                playback_time: None,
                duration: None,
                last_frame_data_url: None,
                cover_data_url: None,
            },
        ];

        let out = prune_and_sort_recent_items(items, now);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, "opened");
        assert_eq!(out[0].playback_time, Some(125.0));
        assert_eq!(out[0].duration, Some(3600.0));
        assert!(out[0].thumb.contains("fresh=1"));
        assert_eq!(
            out[0].last_frame_data_url.as_deref(),
            Some("data:image/jpeg;base64,AAA")
        );
    }

    #[test]
    fn test_reconcile_flat_quark_paths_migrates_progress_losslessly() {
        let now = 1_800_000_000_000i64;
        let mut existing = vec![CloudRecentItem {
            full_path: "/quark/Founding.Emperor.S01E37.mkv".into(),
            name: "Founding.Emperor.S01E37.mkv".into(),
            size: 2_065_958_624,
            category: FileCategory::Video,
            drive_kind: CloudDriveKind::Quark,
            thumb: String::new(),
            stream_url: String::new(),
            modified: String::new(),
            source: "opened".into(),
            updated_at_ms: now - 5_000,
            playback_time: Some(1985.0),
            duration: Some(2767.0),
            last_frame_data_url: Some("data:image/jpeg;base64,FRAME".into()),
            cover_data_url: None,
        }];
        let incoming = vec![CloudRecentItem {
            full_path: "/quark/电视剧/朱元璋 (2006) 1080P/Founding.Emperor.S01E37.mkv".into(),
            name: "Founding.Emperor.S01E37.mkv".into(),
            size: 2_065_958_624,
            category: FileCategory::Video,
            drive_kind: CloudDriveKind::Quark,
            thumb: "http://127.0.0.1:50000/thumb".into(),
            stream_url: String::new(),
            modified: String::new(),
            source: "synced".into(),
            updated_at_ms: now - 10_000,
            playback_time: None,
            duration: Some(2767.0),
            last_frame_data_url: None,
            cover_data_url: None,
        }];

        reconcile_flat_quark_paths(&mut existing, &incoming, "/quark", None);
        existing.extend(incoming);
        let merged = prune_and_sort_recent_items(existing, now);

        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].full_path,
            "/quark/电视剧/朱元璋 (2006) 1080P/Founding.Emperor.S01E37.mkv"
        );
        assert_eq!(merged[0].playback_time, Some(1985.0));
        assert_eq!(merged[0].source, "opened");
        assert_eq!(
            merged[0].last_frame_data_url.as_deref(),
            Some("data:image/jpeg;base64,FRAME")
        );
    }

    #[test]
    fn test_gdrive_batch_saved_video_is_not_marked_opened() {
        // 批量保存/上传视频时 Google Drive 常自动填充与 createdTime/modifiedTime 几乎相等的 viewedByMeTime
        let batch_saved = json!({
            "id": "gd_ep02",
            "name": "02.mp4",
            "size": "928000000",
            "parents": ["folder_drama"],
            "createdTime": "2026-12-04T10:00:00.000Z",
            "modifiedTime": "2026-12-04T10:00:01.000Z",
            "viewedByMeTime": "2026-12-04T10:00:02.000Z",
            "thumbnailLink": "https://lh3.googleusercontent.com/demo=s220"
        });
        let parsed_saved =
            parse_gdrive_recent_item(&batch_saved, true).expect("should parse saved video");
        assert_eq!(
            parsed_saved.source, "synced",
            "video with viewedByMeTime within 5s of save/create must remain synced, not opened"
        );

        // 用户事后点开观看（viewedByMeTime 明显晚于修改/创建时间 > 5s）才应标记为 opened
        let genuinely_watched = json!({
            "id": "gd_ep01",
            "name": "01.mp4",
            "size": "922000000",
            "parents": ["folder_drama"],
            "createdTime": "2026-12-04T10:00:00.000Z",
            "modifiedTime": "2026-12-04T10:00:01.000Z",
            "viewedByMeTime": "2026-12-04T10:12:30.000Z",
            "thumbnailLink": "https://lh3.googleusercontent.com/ep01=s220"
        });
        let parsed_watched =
            parse_gdrive_recent_item(&genuinely_watched, true).expect("should parse watched video");
        assert_eq!(parsed_watched.source, "opened");
    }

    #[test]
    fn test_internal_sync_system_files_filtered_on_load_save_and_upsert() {
        // 1. 精确文件名与扩展名/前缀黑名单
        for (path, name) in [
            ("/gdrive/Pure Series/PureNote/_recording_sync_manifest.json", "_recording_sync_manifest.json"),
            ("/gdrive/Pure Series/PureRead/manifest.json", "manifest.json"),
            ("/aliyun/Pure Series/PureView/workspace_state.json", "workspace_state.json"),
            ("/quark/Pure Series/PureView/meta.json", "meta.json"),
            ("/gdrive/Pure Series/PureNote/tombstones.json", "tombstones.json"),
            ("/gdrive/Pure Series/PureRead/.pure_series_lock", ".pure_series_lock"),
            ("/gdrive/文档/.DS_Store", ".DS_Store"),
            ("/quark/照片/Thumbs.db", "Thumbs.db"),
            ("/aliyun/资料/desktop.ini", "desktop.ini"),
            ("/gdrive/Pure Series/PureNote/abc123.blob", "abc123.blob"),
            ("/gdrive/Pure Series/PureRead/pkg.prpak", "pkg.prpak"),
            ("/quark/test.tmp", "test.tmp"),
            ("/quark/download.part", "download.part"),
            ("/quark/file.crdownload", "file.crdownload"),
            ("/quark/item.staging", "item.staging"),
            ("/quark/repo.lock", "repo.lock"),
            ("/quark/._hidden_meta.pdf", "._hidden_meta.pdf"),
        ] {
            assert!(
                is_internal_sync_system_file(path, name),
                "应识别并过滤内部同步或系统垃圾文件: {path}"
            );
        }

        // 2. 限定前缀路径下的内部同步目录与 knowledge.md 应过滤
        for (path, name) in [
            ("/gdrive/Pure Series/PureNote/state/snapshot.json", "snapshot.json"),
            ("/gdrive/Pure Series/PureNote/objects/obj_01.json", "obj_01.json"),
            ("/gdrive/Pure Series/PureRead/blobs/data_01.bin", "data_01.bin"),
            ("/gdrive/Pure Series/PureView/chunks/chunk_01.dat", "chunk_01.dat"),
            ("/gdrive/Pure Series/PureView/thumbs/cover_01.jpg", "cover_01.jpg"),
            ("/gdrive/Pure Series/PureRead/.pure_sync/cursor.json", "cursor.json"),
            ("/gdrive/Pure Series/PureRead/books/book_42/knowledge.md", "knowledge.md"),
        ] {
            assert!(
                is_internal_sync_system_file(path, name),
                "Pure Series 内部同步子路径文件应被过滤: {path}"
            );
        }

        // 3. 用户正常业务文件及普通目录下的 thumbs/knowledge.md 不得被误伤
        for (path, name) in [
            ("/gdrive/Pure Series/PureRead/内科护理学.pdf", "内科护理学.pdf"),
            ("/gdrive/Pure Series/PureNote/12.3 临床情景模拟复盘与核对记录.md", "12.3 临床情景模拟复盘与核对记录.md"),
            ("/quark/旅行相册/thumbs/2026_01.jpg", "2026_01.jpg"),
            ("/aliyun/学习资料/knowledge.md", "knowledge.md"),
        ] {
            assert!(
                !is_internal_sync_system_file(path, name),
                "正常用户文档不得被误过滤: {path}"
            );
        }

        // 4. upsert_quark_raw / upsert_gdrive_raw 入口直接拦截
        let mut q_map = HashMap::new();
        upsert_quark_raw(
            &mut q_map,
            RawQuarkEntry {
                fid: "f1".into(),
                pdir_fid: "0".into(),
                name: "_recording_sync_manifest.json".into(),
                size: 120,
                updated_at_ms: 1_800_000_000_000,
                source: "synced".into(),
                thumb_raw: String::new(),
                played_at_ms: 0,
                playback_time: None,
                duration: None,
            },
        );
        upsert_quark_raw(
            &mut q_map,
            RawQuarkEntry {
                fid: "f2".into(),
                pdir_fid: "0".into(),
                name: "临床笔记.md".into(),
                size: 4096,
                updated_at_ms: 1_800_000_000_000,
                source: "synced".into(),
                thumb_raw: String::new(),
                played_at_ms: 0,
                playback_time: None,
                duration: None,
            },
        );
        assert_eq!(q_map.len(), 1);
        assert!(q_map.contains_key("f2"));

        let mut g_map = HashMap::new();
        upsert_gdrive_raw(
            &mut g_map,
            RawGdriveRecentFile {
                id: "g1".into(),
                name: "meta.json".into(),
                size: 64,
                parent_id: "root".into(),
                modified_str: String::new(),
                updated_at_ms: 1_800_000_000_000,
                source: "synced".into(),
                thumb_raw: String::new(),
                duration: None,
            },
        );
        assert!(g_map.is_empty());

        // 5. load_recent_activity_store 启动加载自清洗历史脏数据并回写磁盘
        let temp_dir = std::env::temp_dir().join(format!(
            "purecloud_recent_clean_{}",
            now_epoch_ms()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        let now = now_epoch_ms();
        let dirty_store = vec![
            CloudRecentItem {
                full_path: "/gdrive/Pure Series/PureNote/meta.json".into(),
                name: "meta.json".into(),
                size: 100,
                category: FileCategory::Code,
                drive_kind: CloudDriveKind::Gdrive,
                thumb: String::new(),
                stream_url: String::new(),
                modified: String::new(),
                source: "synced".into(),
                updated_at_ms: now - 1000,
                playback_time: None,
                duration: None,
                last_frame_data_url: None,
                cover_data_url: None,
            },
            CloudRecentItem {
                full_path: "/gdrive/Pure Series/PureRead/内科护理学.pdf".into(),
                name: "内科护理学.pdf".into(),
                size: 48_000_000,
                category: FileCategory::Document,
                drive_kind: CloudDriveKind::Gdrive,
                thumb: String::new(),
                stream_url: String::new(),
                modified: String::new(),
                source: "opened".into(),
                updated_at_ms: now - 500,
                playback_time: None,
                duration: None,
                last_frame_data_url: None,
                cover_data_url: None,
            },
        ];
        std::fs::write(
            temp_dir.join("recent_activity.json"),
            serde_json::to_string(&dirty_store).unwrap(),
        )
        .unwrap();

        let loaded = load_recent_activity_store(&temp_dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "内科护理学.pdf");

        let persisted_raw = std::fs::read_to_string(temp_dir.join("recent_activity.json")).unwrap();
        let persisted: Vec<CloudRecentItem> = serde_json::from_str(&persisted_raw).unwrap();
        assert_eq!(persisted.len(), 1);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
