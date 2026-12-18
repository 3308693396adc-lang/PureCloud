use crate::fs_ops::{
    build_unlimited_local_upload_client, encode_cloud_path_for_url, join_cloud_path,
    list_directory, make_directory, normalize_cloud_path, remove_entries_with_proxy, rename_entry,
    search_entries,
};
use crate::media_gateway::MediaGateway;
use crate::openlist::{EngineRunState, OpenListManager};
use crate::paths::SandboxPolicy;
use crate::proxy::{build_routed_http_client, is_domestic_direct_url, ResolvedProxy};
use crate::storage::{list_mounted_drives, percent_encode_component};
use crate::vpn_guard;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use rand::{distributions::Alphanumeric, Rng};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex, OnceCell, RwLock};

/// JSON 控制请求体最大安全体积上限（8 MB）
const MAX_CONTROL_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;
/// 流式二进制文件上传最大支持体积上限（4 GB，全程流式转发，内存占用恒定 < 2 MB）
const MAX_STREAM_UPLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// 流式转发分块缓冲大小（256 KB）
const STREAM_UPLOAD_CHUNK_BYTES: usize = 256 * 1024;
/// HTTP 请求头最大缓冲字节数（32 KB）
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;

pub const PURE_SERIES_DIR_NAME: &str = "Pure Series";
pub const LEGACY_PURESERIES_DIR_NAME: &str = "PureSeries";
pub const PURE_SERIES_SUBDIRS: [&str; 3] = ["PureView", "PureRead", "PureNote"];

pub const DEFAULT_SYNC_ROOT: &str = "/gdrive/Pure Series";
pub const DEFAULT_PUREVIEW_ROOT: &str = "/gdrive/Pure Series/PureView";
pub const DEFAULT_PUREREAD_ROOT: &str = "/gdrive/Pure Series/PureRead";
pub const DEFAULT_PURENOTE_ROOT: &str = "/gdrive/Pure Series/PureNote";
const CURRENT_BRIDGE_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionBridgeConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_bridge_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub allow_lan: bool,
    #[serde(default = "generate_bridge_token")]
    pub bridge_token: String,
    #[serde(default)]
    pub sync_root: String,
    #[serde(default)]
    pub pureview_root: String,
    #[serde(default)]
    pub pureread_root: String,
    #[serde(default)]
    pub purenote_root: String,
    #[serde(default)]
    pub notes_root: String,
    #[serde(default)]
    pub media_root: String,
    #[serde(default)]
    pub active_port: Option<u16>,
    #[serde(default)]
    pub lan_ip: Option<String>,
    #[serde(default)]
    pub tailscale_ip: Option<String>,
    #[serde(default)]
    pub schema_version: u32,
}

fn default_true() -> bool {
    true
}

fn default_bridge_port() -> u16 {
    5245
}

fn default_pureview_root() -> String {
    DEFAULT_PUREVIEW_ROOT.to_string()
}

fn default_purenote_root() -> String {
    DEFAULT_PURENOTE_ROOT.to_string()
}

pub fn generate_bridge_token() -> String {
    let rand_part: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();
    format!("cgb_{rand_part}")
}

impl Default for CompanionBridgeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: default_bridge_port(),
            allow_lan: false,
            bridge_token: generate_bridge_token(),
            // 新安装默认不预设任何具体网盘，等待用户在「设置 → 联动」手动选择同步网盘，绝不自动建目录
            sync_root: String::new(),
            pureview_root: String::new(),
            pureread_root: String::new(),
            purenote_root: String::new(),
            notes_root: String::new(),
            media_root: String::new(),
            active_port: Some(default_bridge_port()),
            lan_ip: None,
            tailscale_ip: None,
            schema_version: CURRENT_BRIDGE_SCHEMA_VERSION,
        }
    }
}

/// 将旧版无空格 `/<mount>/PureSeries[/...]` 路径平滑升级为标准带空格 `/<mount>/Pure Series[/...]`
fn upgrade_unspaced_pureseries_path(raw: &str) -> Option<String> {
    let clean = normalize_cloud_path(raw);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 && segs[1].eq_ignore_ascii_case(LEGACY_PURESERIES_DIR_NAME) {
        let mut out = format!("/{}/{}", segs[0], PURE_SERIES_DIR_NAME);
        for tail in &segs[2..] {
            out.push('/');
            out.push_str(tail);
        }
        return Some(out);
    }
    None
}

impl CompanionBridgeConfig {
    pub fn sanitize(&mut self) -> bool {
        let mut changed = false;

        // 旧版配置平滑迁移：
        // - v1 -> 保留仅本机访问并迁移默认 RecordingVault 目录；
        // - v2 -> 将无空格 `/<mount>/PureSeries` 平滑迁移为带空格的标准 `/<mount>/Pure Series` 体系。
        if self.schema_version < CURRENT_BRIDGE_SCHEMA_VERSION {
            if self.schema_version < 2 {
                self.allow_lan = false;
                if self.sync_root.trim().is_empty() {
                    self.sync_root = DEFAULT_SYNC_ROOT.to_string();
                }
                if self.notes_root.trim().is_empty() || self.notes_root == "/quark/RecordingVault" {
                    self.notes_root = default_purenote_root();
                }
                if self.media_root.trim().is_empty() || self.media_root == "/quark/RecordingMedia" {
                    self.media_root = default_pureview_root();
                }
            }
            for field in [
                &mut self.sync_root,
                &mut self.pureview_root,
                &mut self.pureread_root,
                &mut self.purenote_root,
                &mut self.notes_root,
                &mut self.media_root,
            ] {
                if let Some(upgraded) = upgrade_unspaced_pureseries_path(field) {
                    *field = upgraded;
                }
            }
            self.schema_version = CURRENT_BRIDGE_SCHEMA_VERSION;
            changed = true;
        } else {
            // 即便 schema_version 已是最新，若发现默认无空格 `/gdrive/PureSeries` 仍自动对齐带空格标准路径
            for field in [
                &mut self.sync_root,
                &mut self.pureview_root,
                &mut self.pureread_root,
                &mut self.purenote_root,
                &mut self.notes_root,
                &mut self.media_root,
            ] {
                if field.starts_with("/gdrive/PureSeries") {
                    if let Some(upgraded) = upgrade_unspaced_pureseries_path(field) {
                        *field = upgraded;
                        changed = true;
                    }
                }
            }
        }

        if self.port < 1024 {
            self.port = default_bridge_port();
            changed = true;
        }
        if self.bridge_token.trim().len() < 16 {
            self.bridge_token = generate_bridge_token();
            changed = true;
        }

        let clean_sync = normalize_optional_bound_root(&self.sync_root);
        if clean_sync != self.sync_root {
            self.sync_root = clean_sync;
            changed = true;
        }

        if self.sync_root.is_empty() {
            // 未选择同步网盘时，允许各根保持为空（不强制回退到 Google Drive）
            for field in [
                &mut self.pureview_root,
                &mut self.pureread_root,
                &mut self.purenote_root,
                &mut self.notes_root,
                &mut self.media_root,
            ] {
                let norm = normalize_optional_bound_root(field);
                if norm != *field {
                    *field = norm;
                    changed = true;
                }
            }
        } else {
            let fallback_pv = format!("{}/PureView", self.sync_root.trim_end_matches('/'));
            let clean_pv = normalize_bound_root(&self.pureview_root, &fallback_pv);
            if clean_pv != self.pureview_root {
                self.pureview_root = clean_pv;
                changed = true;
            }

            let fallback_pr = format!("{}/PureRead", self.sync_root.trim_end_matches('/'));
            let clean_pr = normalize_bound_root(&self.pureread_root, &fallback_pr);
            if clean_pr != self.pureread_root {
                self.pureread_root = clean_pr;
                changed = true;
            }

            let fallback_pn = format!("{}/PureNote", self.sync_root.trim_end_matches('/'));
            let clean_pn = normalize_bound_root(&self.purenote_root, &fallback_pn);
            if clean_pn != self.purenote_root {
                self.purenote_root = clean_pn;
                changed = true;
            }

            let clean_notes = normalize_bound_root(&self.notes_root, &self.purenote_root);
            if clean_notes != self.notes_root {
                self.notes_root = clean_notes;
                changed = true;
            }

            let clean_media = normalize_bound_root(&self.media_root, &self.pureview_root);
            if clean_media != self.media_root {
                self.media_root = clean_media;
                changed = true;
            }
        }

        if self.active_port.is_none() {
            self.active_port = Some(self.port);
            changed = true;
        }

        changed
    }

    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) {
                if parsed.sanitize() {
                    let _ = parsed.save(path);
                }
                return parsed;
            }
        }
        let mut cfg = Self::default();
        cfg.sanitize();
        let _ = cfg.save(path);
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建桥接配置目录失败: {e}"))?;
        }
        let text =
            serde_json::to_string_pretty(self).map_err(|e| format!("序列化桥接配置失败: {e}"))?;
        std::fs::write(path, text).map_err(|e| format!("写入 companion_bridge.json 失败: {e}"))
    }
}

fn normalize_bound_root(raw: &str, fallback: &str) -> String {
    let norm = normalize_cloud_path(raw);
    if norm == "/" {
        fallback.to_string()
    } else {
        norm
    }
}

fn normalize_optional_bound_root(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let norm = normalize_cloud_path(raw);
    if norm == "/" {
        String::new()
    } else {
        norm
    }
}

/// 将用户输入的同步路径规范化为目标网盘根下的 `Pure Series`（例如 `/quark` -> `/quark/Pure Series`；已含 `/Pure Series` 或自定义子路径时原样保留规范路径）
fn normalize_sync_root_input(raw: &str) -> String {
    let clean = normalize_optional_bound_root(raw);
    if clean.is_empty() {
        return String::new();
    }
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() == 1 {
        format!("/{}/{}", segs[0], PURE_SERIES_DIR_NAME)
    } else {
        clean
    }
}

/// 校验只读浏览与流式读取路径：拦截空字节与 `..` 穿越，允许访问 `/`（全部已挂载网盘）及任意网盘目录
pub fn validate_readonly_bridge_path(
    raw_path: &str,
    allow_root: bool,
) -> Result<String, String> {
    if raw_path.contains('\0') {
        return Err("路径包含非法空字节".to_string());
    }
    let unified = raw_path.trim().replace('\\', "/");
    for seg in unified.split('/') {
        let s = seg.trim();
        if s == ".." || s == "." {
            return Err("拒绝相对路径穿越访问 (..)".to_string());
        }
    }
    let clean = normalize_cloud_path(&unified);
    if !allow_root && clean == "/" {
        return Err("不能将全局根目录作为文件流读取".to_string());
    }
    Ok(clean)
}

/// 判断规范化后的云端路径是否位于任意网盘挂载点的 `Pure Series`（或兼容无空格 `PureSeries`）目录树下
fn is_any_mount_pure_series_scope(clean_path: &str) -> bool {
    let segs: Vec<&str> = clean_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return false;
    }
    let mount_seg = segs[0];
    if mount_seg.is_empty() || mount_seg.starts_with('.') {
        return false;
    }
    segs[1].eq_ignore_ascii_case(PURE_SERIES_DIR_NAME)
        || segs[1].eq_ignore_ascii_case(LEGACY_PURESERIES_DIR_NAME)
}

/// 严格校验外部应用写入/修改/删除请求的路径是否位于沙箱目录内：
/// - 始终同时放行任意已挂载网盘下的 `/<mount>/Pure Series` 与兼容无空格 `/<mount>/PureSeries`（含 `/gdrive`、`/quark`、`/aliyun` 等）；
/// - 同时放行用户配置的 `sync_root`、`pureview_root`、`pureread_root`、`purenote_root`、`notes_root`、`media_root`。
pub fn validate_scoped_bridge_path(
    raw_path: &str,
    config: &CompanionBridgeConfig,
) -> Result<String, String> {
    if raw_path.contains('\0') {
        return Err("路径包含非法空字节".to_string());
    }
    let unified = raw_path.trim().replace('\\', "/");
    for seg in unified.split('/') {
        let s = seg.trim();
        if s == ".." || s == "." {
            return Err("拒绝相对路径穿越访问 (..)".to_string());
        }
    }

    let clean = normalize_cloud_path(&unified);
    if clean == "/" {
        return Err("不允许直接访问全局网盘根目录".to_string());
    }

    if is_any_mount_pure_series_scope(&clean) {
        return Ok(clean);
    }

    let in_scope = |bound: &str| -> bool {
        let b = normalize_cloud_path(bound);
        if b == "/" {
            return false;
        }
        clean == b || clean.starts_with(&format!("{b}/"))
    };

    let allowed_roots = [
        DEFAULT_SYNC_ROOT,
        config.sync_root.as_str(),
        config.pureview_root.as_str(),
        config.pureread_root.as_str(),
        config.purenote_root.as_str(),
        config.notes_root.as_str(),
        config.media_root.as_str(),
    ];

    if allowed_roots.iter().any(|r| in_scope(r)) {
        Ok(clean)
    } else {
        Err(format!(
            "路径越界拒绝访问：{clean} 不在已授权的 Pure Series 同步目录 ({}) 内",
            config.sync_root
        ))
    }
}

/// 校验用户通过 PureNote「三步同步」选择的自定义 PureCloud 网盘文件夹路径：
/// - 禁止空路径、控制字符、路径穿越 `..`、单点 `.` 与全局根 `/`；
/// - 禁止选择本机敏感挂载 `/local`、`/computer` 或 `/pc_*`；
/// - 要求至少二级路径（`/<mount>/<folder...>`），不允许把整个网盘根目录作为笔记库直接读写。
pub fn validate_selectable_purenote_root(raw_path: &str) -> Result<String, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err("同步目录路径无效".to_string());
    }
    let normalized = trimmed.replace('\\', "/");
    for seg in normalized.split('/') {
        if seg == ".." || seg == "." {
            return Err("同步目录路径包含非法穿越段".to_string());
        }
    }
    let unified = upgrade_unspaced_pureseries_path(&normalized).unwrap_or(normalized);
    let clean = normalize_cloud_path(&unified);
    if clean == "/" {
        return Err("不能将全局根目录作为同步文件夹".to_string());
    }
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return Err("请选择网盘内的具体文件夹（例如 /aliyun/Pure Series/PureNote）".to_string());
    }
    let mount_lower = segs[0].to_ascii_lowercase();
    if mount_lower == "local" || mount_lower == "computer" || mount_lower.starts_with("pc_") {
        return Err("不允许将电脑本地磁盘设为云端同步目录，请选择已挂载的云盘".to_string());
    }
    Ok(clean)
}

fn is_protected_bound_root(clean_path: &str, cfg: &CompanionBridgeConfig) -> bool {
    let segs: Vec<&str> = clean_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2
        && (segs[1].eq_ignore_ascii_case(PURE_SERIES_DIR_NAME)
            || segs[1].eq_ignore_ascii_case(LEGACY_PURESERIES_DIR_NAME))
    {
        if segs.len() == 2 {
            return true;
        }
        if segs.len() == 3
            && PURE_SERIES_SUBDIRS
                .iter()
                .any(|sub| segs[2].eq_ignore_ascii_case(sub))
        {
            return true;
        }
    }

    let protected = [
        DEFAULT_SYNC_ROOT,
        DEFAULT_PUREVIEW_ROOT,
        DEFAULT_PUREREAD_ROOT,
        DEFAULT_PURENOTE_ROOT,
        cfg.sync_root.as_str(),
        cfg.pureview_root.as_str(),
        cfg.pureread_root.as_str(),
        cfg.purenote_root.as_str(),
        cfg.notes_root.as_str(),
        cfg.media_root.as_str(),
    ];
    protected
        .iter()
        .any(|r| !r.trim().is_empty() && normalize_cloud_path(r) == clean_path)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeAppRevisions {
    pub pureview: u64,
    pub pureread: u64,
    pub purenote: u64,
}

impl Default for BridgeAppRevisions {
    fn default() -> Self {
        Self {
            pureview: 1,
            pureread: 1,
            purenote: 1,
        }
    }
}

struct AppSyncSlot {
    revision: AtomicU64,
    updated_at_ms: AtomicI64,
    watch_tx: watch::Sender<u64>,
}

impl AppSyncSlot {
    fn new_with_revision(initial_rev: u64, now_ms: i64) -> Self {
        let rev = initial_rev.max(1);
        let (watch_tx, _) = watch::channel(rev);
        Self {
            revision: AtomicU64::new(rev),
            updated_at_ms: AtomicI64::new(now_ms),
            watch_tx,
        }
    }

    fn bump(&self) -> (u64, i64) {
        let now_ms = Utc::now().timestamp_millis();
        let next_rev = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        self.updated_at_ms.store(now_ms, Ordering::SeqCst);
        let _ = self.watch_tx.send(next_rev);
        (next_rev, now_ms)
    }

    fn state(&self) -> (u64, i64) {
        (
            self.revision.load(Ordering::SeqCst),
            self.updated_at_ms.load(Ordering::SeqCst),
        )
    }
}

/// 跨设备亚秒级实时同步通知总线（`SyncHub`），支持落盘保持重启单调递增与客户端旧修订号倒退自愈
pub struct SyncHub {
    pureview: AppSyncSlot,
    pureread: AppSyncSlot,
    purenote: AppSyncSlot,
    persist_path: Option<PathBuf>,
}

impl Default for SyncHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncHub {
    pub fn new() -> Self {
        Self::with_persist_path(None)
    }

    pub fn with_persist_path(persist_path: Option<PathBuf>) -> Self {
        let now_ms = Utc::now().timestamp_millis();
        let loaded: BridgeAppRevisions = persist_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<BridgeAppRevisions>(&s).ok())
            .unwrap_or_default();

        Self {
            pureview: AppSyncSlot::new_with_revision(loaded.pureview.max(1), now_ms),
            pureread: AppSyncSlot::new_with_revision(loaded.pureread.max(1), now_ms),
            purenote: AppSyncSlot::new_with_revision(loaded.purenote.max(1), now_ms),
            persist_path,
        }
    }

    fn persist_revisions_best_effort(&self) {
        let Some(ref path) = self.persist_path else {
            return;
        };
        let snap = self.revisions_snapshot();
        if let Ok(json_str) = serde_json::to_string(&snap) {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json_str).is_ok() {
                let _ = std::fs::remove_file(path);
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    pub fn canonical_app_name(raw: &str) -> Option<&'static str> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pureview" | "view" => Some("pureview"),
            "pureread" | "read" => Some("pureread"),
            "purenote" | "note" | "recording" => Some("purenote"),
            _ => None,
        }
    }

    fn slot(&self, app: &str) -> Option<(&'static str, &AppSyncSlot)> {
        match Self::canonical_app_name(app)? {
            "pureview" => Some(("pureview", &self.pureview)),
            "pureread" => Some(("pureread", &self.pureread)),
            "purenote" => Some(("purenote", &self.purenote)),
            _ => None,
        }
    }

    pub fn bump(&self, app: &str) -> Option<(&'static str, u64, i64)> {
        let (canonical, slot) = self.slot(app)?;
        let (rev, ts) = slot.bump();
        self.persist_revisions_best_effort();
        Some((canonical, rev, ts))
    }

    pub fn current_state(&self, app: &str) -> Option<(&'static str, u64, i64)> {
        let (canonical, slot) = self.slot(app)?;
        let (rev, ts) = slot.state();
        Some((canonical, rev, ts))
    }

    pub fn revisions_snapshot(&self) -> BridgeAppRevisions {
        BridgeAppRevisions {
            pureview: self.pureview.revision.load(Ordering::SeqCst),
            pureread: self.pureread.revision.load(Ordering::SeqCst),
            purenote: self.purenote.revision.load(Ordering::SeqCst),
        }
    }

    /// 根据显式 `?app=` 参数或被修改的网盘路径自动识别所属子应用并递增修订号广播
    pub fn bump_for_path_or_app(
        &self,
        explicit_app: Option<&str>,
        cloud_path: &str,
        cfg: &CompanionBridgeConfig,
    ) {
        if let Some(app_param) = explicit_app {
            if self.bump(app_param).is_some() {
                return;
            }
        }
        if let Some(inferred) = infer_app_from_cloud_path(cloud_path, cfg) {
            let _ = self.bump(inferred);
        }
    }

    /// 长轮询监听指定应用的版本号变化：
    /// - 若当前 `rev > since_rev`：0ms 立即返回 `(true, rev, updated_at_ms)`；
    /// - 若客户端携带的 `since_rev > rev`（例如切换到了新主机或实例重置导致修订号回退）：
    ///   0ms 立即返回 `(true, rev, updated_at_ms)`，强制客户端立即执行一次对账同步并重新对齐 `revision`，杜绝永久挂起死锁！
    /// - 若 `rev == since_rev`：挂起监听 `watch::Receiver::changed()` 最多 `timeout_ms.clamp(1000, 30000)` 毫秒，
    ///   一旦变更立即在数毫秒内唤醒返回 `(true, new_rev, updated_at_ms)`，超时则返回 `(false, cur_rev, updated_at_ms)`。
    pub async fn watch(
        &self,
        app: &str,
        since_rev: u64,
        timeout_ms: u64,
    ) -> Result<(&'static str, bool, u64, i64), String> {
        let Some((canonical, slot)) = self.slot(app) else {
            return Err("无效的 app 参数，仅支持 pureview | pureread | purenote".to_string());
        };

        let (initial_rev, initial_ts) = slot.state();
        if initial_rev != since_rev {
            return Ok((canonical, true, initial_rev, initial_ts));
        }

        let mut rx = slot.watch_tx.subscribe();
        let observed = *rx.borrow_and_update();
        if observed != since_rev {
            let (_, ts) = slot.state();
            return Ok((canonical, true, observed, ts));
        }

        let clamped_ms = timeout_ms.clamp(1000, 30_000);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(clamped_ms);

        loop {
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {
                    let latest = *rx.borrow_and_update();
                    if latest != since_rev {
                        let (_, ts) = slot.state();
                        return Ok((canonical, true, latest, ts));
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    let (cur_rev, cur_ts) = slot.state();
                    return Ok((canonical, cur_rev != since_rev, cur_rev, cur_ts));
                }
            }
        }
    }
}

pub fn infer_app_from_cloud_path(
    cloud_path: &str,
    cfg: &CompanionBridgeConfig,
) -> Option<&'static str> {
    let clean = normalize_cloud_path(cloud_path);
    let lower = clean.to_ascii_lowercase();

    let matches_root = |root: &str| -> bool {
        let r = normalize_cloud_path(root).to_ascii_lowercase();
        r != "/" && (lower == r || lower.starts_with(&format!("{r}/")))
    };

    if matches_root(&cfg.pureview_root)
        || matches_root(DEFAULT_PUREVIEW_ROOT)
        || lower.contains("/pureview/")
        || lower.ends_with("/pureview")
    {
        return Some("pureview");
    }
    if matches_root(&cfg.pureread_root)
        || matches_root(DEFAULT_PUREREAD_ROOT)
        || lower.contains("/pureread/")
        || lower.ends_with("/pureread")
    {
        return Some("pureread");
    }
    if matches_root(&cfg.purenote_root)
        || matches_root(DEFAULT_PURENOTE_ROOT)
        || matches_root(&cfg.notes_root)
        || lower.contains("/purenote/")
        || lower.ends_with("/purenote")
    {
        return Some("purenote");
    }
    if matches_root(&cfg.media_root) {
        return Some("pureview");
    }
    None
}

/// 构造完整的统一多通道 `cgbridge://connect?...` 配对连接串
pub fn build_unified_cgbridge_uri(
    primary_endpoint: &str,
    local_endpoint: &str,
    lan_endpoint: Option<&str>,
    ts_endpoint: Option<&str>,
    openlist_url: &str,
    config: &CompanionBridgeConfig,
) -> String {
    let mut uri = format!(
        "cgbridge://connect?endpoint={}&token={}",
        percent_encode_component(primary_endpoint),
        percent_encode_component(&config.bridge_token),
    );
    if let Some(lan_ep) = lan_endpoint.filter(|s| !s.trim().is_empty()) {
        uri.push_str("&lan_endpoint=");
        uri.push_str(&percent_encode_component(lan_ep));
    }
    if let Some(ts_ep) = ts_endpoint.filter(|s| !s.trim().is_empty()) {
        uri.push_str("&ts_endpoint=");
        uri.push_str(&percent_encode_component(ts_ep));
    }
    if !local_endpoint.trim().is_empty() {
        uri.push_str("&local_endpoint=");
        uri.push_str(&percent_encode_component(local_endpoint));
    }
    uri.push_str(&format!(
        "&sync_root={}&pureview_root={}&pureread_root={}&purenote_root={}&notes_root={}&media_root={}&openlist={}&wakeup={}",
        percent_encode_component(&config.sync_root),
        percent_encode_component(&config.pureview_root),
        percent_encode_component(&config.pureread_root),
        percent_encode_component(&config.purenote_root),
        percent_encode_component(&config.notes_root),
        percent_encode_component(&config.media_root),
        percent_encode_component(openlist_url),
        percent_encode_component("cloudglass://bridge/start"),
    ));
    uri
}

/// 兼容旧签名的 `build_cgbridge_uri` 辅助函数
pub fn build_cgbridge_uri(
    endpoint: &str,
    openlist_url: &str,
    config: &CompanionBridgeConfig,
    local_fallback: Option<&str>,
) -> String {
    let local_ep = local_fallback.unwrap_or(endpoint);
    let lan_ep = if local_fallback.is_some() && endpoint != local_ep {
        Some(endpoint)
    } else {
        None
    };
    build_unified_cgbridge_uri(endpoint, local_ep, lan_ep, None, openlist_url, config)
}

/// 判断是否为典型 TUN 代理或容器/虚拟网桥地址（如 sing-box/Clash/v2rayN TUN 常用的 `172.19.0.1`、`172.18.0.1`、`172.17.0.1`）
fn is_likely_tun_or_virtual_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] == 172 && o[1] == 19 && o[2] == 0 && o[3] <= 2)
        || (o[0] == 172 && (o[1] == 17 || o[1] == 18) && o[2] == 0 && o[3] == 1)
}

/// 判断是否为同一局域网手机可直连的真实私网 IPv4：
/// 排除回环 / 链路本地 / Tailscale CGNAT `100.64.0.0/10`，
/// 排除 Clash、sing-box、NexGen 等 TUN 模式代理常用的 `198.18.0.0/15` 及 `172.19.0.1/30` 虚拟网卡地址。
fn is_usable_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_broadcast() {
        return false;
    }
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return false;
    }
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    if is_likely_tun_or_virtual_ipv4(ip) {
        return false;
    }
    ip.is_private()
}

fn is_virtual_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "vethernet",
        "hyper-v",
        "virtualbox",
        "vmware",
        "vmnet",
        "wsl",
        "docker",
        "tailscale",
        "zerotier",
        "wintun",
        "tap-windows",
        "clash",
        "mihomo",
        "meta",
        "sing-box",
        "sing-tun",
        "v2ray",
        "nekobox",
        "wireguard",
        "nordlynx",
        "nexgen",
        "utun",
        "tun",
        "loopback",
        "bluetooth",
        "蓝牙",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

/// 选择配对码中的局域网地址：默认路由出口为真实物理私网时优先；否则（被 TUN 代理或虚拟网卡接管）
/// 回退到物理网卡（WLAN / 以太网）上的私网地址，最后才考虑其它虚拟网卡的私网地址。
fn pick_lan_ipv4(
    default_route: Option<std::net::Ipv4Addr>,
    adapters: &[(String, std::net::Ipv4Addr)],
) -> Option<std::net::Ipv4Addr> {
    if let Some(ip) = default_route.filter(|ip| is_usable_lan_ipv4(*ip)) {
        let belongs_to_virtual = adapters
            .iter()
            .any(|(name, aip)| *aip == ip && is_virtual_adapter_name(name));
        if !belongs_to_virtual {
            return Some(ip);
        }
    }
    adapters
        .iter()
        .find(|(name, ip)| is_usable_lan_ipv4(*ip) && !is_virtual_adapter_name(name))
        .or_else(|| adapters.iter().find(|(_, ip)| is_usable_lan_ipv4(*ip)))
        .map(|(_, ip)| *ip)
}

fn detect_lan_ipv4() -> Option<String> {
    let default_route = UdpSocket::bind("0.0.0.0:0").ok().and_then(|sock| {
        sock.connect("223.5.5.5:53").ok()?;
        match sock.local_addr().ok()?.ip() {
            std::net::IpAddr::V4(v4) => Some(v4),
            _ => None,
        }
    });
    let adapters: Vec<(String, std::net::Ipv4Addr)> =
        crate::device_bridge::detect_local_tailscale_ips_impl()
            .into_iter()
            .filter_map(|iface| iface.ip.parse().ok().map(|ip| (iface.name, ip)))
            .collect();
    pick_lan_ipv4(default_route, &adapters).map(|ip| ip.to_string())
}

fn sanitize_cached_lan_ip(cached: Option<String>) -> Option<String> {
    cached.filter(|s| {
        s.parse::<std::net::Ipv4Addr>()
            .map(is_usable_lan_ipv4)
            .unwrap_or(false)
    })
}

fn detect_tailscale_ipv4() -> Option<String> {
    crate::device_bridge::detect_local_tailscale_ips_impl()
        .into_iter()
        .find(|iface| iface.is_tailscale_cgnat)
        .map(|iface| iface.ip)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionBridgeStatus {
    pub config: CompanionBridgeConfig,
    pub running: bool,
    pub active_port: u16,
    pub local_endpoint: String,
    pub lan_endpoint: Option<String>,
    pub tailscale_endpoint: Option<String>,
    pub sync_root: String,
    pub pureview_root: String,
    pub pureread_root: String,
    pub purenote_root: String,
    pub revisions: BridgeAppRevisions,
    pub connection_uri: String,
    pub qr_pairing_uri: String,
    pub wakeup_scheme: String,
    pub config_file_path: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateBridgeConfigInput {
    pub enabled: bool,
    pub port: u16,
    pub allow_lan: bool,
    #[serde(default)]
    pub sync_root: Option<String>,
    #[serde(default)]
    pub pureview_root: Option<String>,
    #[serde(default)]
    pub pureread_root: Option<String>,
    #[serde(default)]
    pub purenote_root: Option<String>,
    #[serde(default)]
    pub notes_root: Option<String>,
    #[serde(default)]
    pub media_root: Option<String>,
    #[serde(default)]
    pub regenerate_token: bool,
    /// 仅当用户在设置页主动勾选/点击“创建 Pure Series 目录”时为 true，才在选定网盘根下创建目录；默认绝不自动创建
    #[serde(default)]
    pub create_sync_dir: bool,
}

const API_CTX_SHORT_CACHE_MS: u64 = 4_000;

/// 桥接服务高性能共享运行时上下文：
/// 1) 复用 HTTP Keep-Alive 连接池（消除每次 HTTP Range 请求重复创建 `reqwest::Client` 与 TLS 握手风暴）；
/// 2) 4 秒短期缓存 OpenList API 凭证与代理快照（消除高频 Range / list 请求争抢 `ol_manager` 全局互斥锁）；
/// 3) 与 `MediaGateway` 缓存穿透联动，确保文件写入/覆盖/重命名/删除立刻失效直链与分块缓存。
pub(crate) struct BridgeRuntimeCtx {
    pub(crate) ol_manager: Arc<Mutex<OpenListManager>>,
    pub(crate) media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
    pub(crate) local_hop_client: reqwest::Client,
    pub(crate) upload_client: reqwest::Client,
    pub(crate) direct_upstream_client: reqwest::Client,
    proxied_upstream_cache: RwLock<Option<(String, reqwest::Client)>>,
    api_ctx_cache: RwLock<Option<(reqwest::Client, String, String, ResolvedProxy, Instant)>>,
    pub(crate) dynamic_purenote_root: RwLock<Option<String>>,
}

impl BridgeRuntimeCtx {
    #[cfg(test)]
    pub(crate) fn new(
        ol_manager: Arc<Mutex<OpenListManager>>,
        media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
    ) -> Self {
        Self::with_config_path(ol_manager, media_gateway, None)
    }

    pub(crate) fn with_config_path(
        ol_manager: Arc<Mutex<OpenListManager>>,
        media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
        _bridge_config_path: Option<PathBuf>,
    ) -> Self {
        let local_hop_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let upload_client = build_unlimited_local_upload_client()
            .unwrap_or_else(|_| reqwest::Client::new());

        let direct_upstream_client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            ol_manager,
            media_gateway,
            local_hop_client,
            upload_client,
            direct_upstream_client,
            proxied_upstream_cache: RwLock::new(None),
            api_ctx_cache: RwLock::new(None),
            dynamic_purenote_root: RwLock::new(None),
        }
    }

    pub(crate) async fn get_cached_api_ctx(
        &self,
    ) -> Result<(reqwest::Client, String, String, ResolvedProxy), String> {
        {
            let guard = self.api_ctx_cache.read().await;
            if let Some((ref c, ref u, ref t, ref px, ts)) = *guard {
                if ts.elapsed() < Duration::from_millis(API_CTX_SHORT_CACHE_MS)
                    && !u.is_empty()
                    && !t.is_empty()
                {
                    return Ok((c.clone(), u.clone(), t.clone(), px.clone()));
                }
            }
        }

        let (c, u, t, px) = {
            let mut mgr = self.ol_manager.lock().await;
            let px = mgr.resolved_proxy.clone();
            let (c, u, t) = mgr.client_and_credentials().await?;
            (c, u, t, px)
        };

        *self.api_ctx_cache.write().await =
            Some((c.clone(), u.clone(), t.clone(), px.clone(), Instant::now()));
        Ok((c, u, t, px))
    }

    pub(crate) async fn get_upstream_client_for_url(
        &self,
        target_url: &str,
        resolved_proxy: &ResolvedProxy,
    ) -> Result<reqwest::Client, String> {
        let Some(ref px_url) = resolved_proxy.effective_proxy else {
            return Ok(self.direct_upstream_client.clone());
        };
        if is_domestic_direct_url(target_url) {
            return Ok(self.direct_upstream_client.clone());
        }
        {
            let r = self.proxied_upstream_cache.read().await;
            if let Some((ref cached_px, ref client)) = *r {
                if cached_px == px_url {
                    return Ok(client.clone());
                }
            }
        }
        let fresh = build_routed_http_client(target_url, resolved_proxy, 15, None)?;
        *self.proxied_upstream_cache.write().await = Some((px_url.clone(), fresh.clone()));
        Ok(fresh)
    }

    pub(crate) async fn invalidate_gateway_path(&self, full_path: &str) {
        if let Some(gw) = self.media_gateway.get() {
            gw.invalidate_path_cache(full_path).await;
        }
    }
}

pub struct CompanionBridgeManager {
    pub(crate) library: Arc<crate::library_link::Link>,
    config_path: PathBuf,
    config: CompanionBridgeConfig,
    sandbox_policy: SandboxPolicy,
    ol_manager: Arc<Mutex<OpenListManager>>,
    media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
    sync_hub: Arc<SyncHub>,
    active_port: u16,
    running: bool,
    stop_tx: Option<watch::Sender<bool>>,
    sandbox_listener: Option<tokio::task::JoinHandle<()>>,
    last_error: Option<String>,
}

impl CompanionBridgeManager {
    pub fn new(config_path: PathBuf, ol_manager: Arc<Mutex<OpenListManager>>) -> Self {
        Self::with_media_gateway(config_path, ol_manager, Arc::new(OnceCell::new()))
    }

    pub fn with_media_gateway(
        config_path: PathBuf,
        ol_manager: Arc<Mutex<OpenListManager>>,
        media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
    ) -> Self {
        Self::with_media_gateway_and_policy(
            config_path,
            ol_manager,
            media_gateway,
            SandboxPolicy::current_or_disabled(),
        )
    }

    pub fn with_media_gateway_and_policy(
        config_path: PathBuf,
        ol_manager: Arc<Mutex<OpenListManager>>,
        media_gateway: Arc<OnceCell<Arc<MediaGateway>>>,
        sandbox_policy: SandboxPolicy,
    ) -> Self {
        let config = if sandbox_policy.is_enabled() {
            CompanionBridgeConfig {
                port: 0,
                active_port: None,
                allow_lan: false,
                ..CompanionBridgeConfig::default()
            }
        } else {
            CompanionBridgeConfig::load_or_create(&config_path)
        };
        let active_port = match &sandbox_policy {
            SandboxPolicy::Enabled(_) => 0,
            SandboxPolicy::Disabled => config.active_port.unwrap_or(config.port),
        };

        let rev_persist_path = if sandbox_policy.is_enabled() {
            None
        } else {
            config_path
                .parent()
                .map(|dir| dir.join("sync_hub_revisions.json"))
        };
        Self {
            config_path,
            config,
            sandbox_policy,
            ol_manager,
            media_gateway,
            library: Arc::default(),
            sync_hub: Arc::new(SyncHub::with_persist_path(rev_persist_path)),
            active_port,
            running: false,
            stop_tx: None,
            sandbox_listener: None,
            last_error: None,
        }
    }

    pub async fn start_or_restart(&mut self) -> Result<CompanionBridgeStatus, String> {
        self.sandbox_policy.require_runtime_admission()?;
        let sandbox = self.sandbox_policy.is_enabled();
        self.stop();
        if let Some(task) = self.sandbox_listener.take() {
            let _ = task.await;
        }
        if let Some(cfg) = self.sandbox_policy.config() {
            let data = cfg.root_dir.join("data");
            if self.config_path != data.join("companion_bridge.json") {
                return Err("SANDBOX_VIOLATION: unexpected bridge configuration file".to_string());
            }
            self.sandbox_policy.verify_runtime_directory(&data)?;
            self.config.allow_lan = false;
        }

        if !self.config.enabled {
            return Ok(self.status_snapshot().await);
        }

        let (listener, chosen_port) = if let Some(sb) = self.sandbox_policy.config() {
            // 沙盒模式下：强制仅监听 127.0.0.1（无视 allow_lan: true），彻底禁用 .chain(5245..=5289) 回退
            match self.sandbox_policy.bind_tokio_loopback_listener(
                "PURECLOUD_SANDBOX_BRIDGE_PORT",
                sb.bridge_port,
            ) {
                Ok(bound) => bound,
                Err(err) => {
                    self.last_error = Some(err.clone());
                    self.running = false;
                    return Err(err);
                }
            }
        } else {
            let bind_host = if self.config.allow_lan {
                "0.0.0.0"
            } else {
                "127.0.0.1"
            };

            let mut bound_listener: Option<(TcpListener, u16)> = None;
            let candidates = std::iter::once(self.config.port).chain(5245..=5289);
            for port in candidates {
                if let Ok(l) = TcpListener::bind((bind_host, port)).await {
                    bound_listener = Some((l, port));
                    break;
                }
            }

            let Some(bound) = bound_listener else {
                let err = format!("无法绑定本地桥接端口 ({}:{})", bind_host, self.config.port);
                self.last_error = Some(err.clone());
                self.running = false;
                return Err(err);
            };
            bound
        };

        self.active_port = chosen_port;
        self.running = true;
        self.last_error = None;

        // 写入实时生效端口、局域网 IP 与本机 Tailscale 100.x IP 到 companion_bridge.json，供同机 Windows 客户端零配置发现
        // 沙盒模式下不探测宿主机 LAN/Tailscale IP（避免 223.5.5.5 路由探针与泄露真实网卡地址）
        self.config.active_port = Some(chosen_port);
        if self.sandbox_policy.is_enabled() {
            self.config.lan_ip = None;
            self.config.tailscale_ip = None;
        } else {
            self.config.lan_ip = detect_lan_ipv4();
            self.config.tailscale_ip = detect_tailscale_ipv4();
            let _ = self.config.save(&self.config_path);
        }

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let mut poll_stop_rx = stop_tx.subscribe();
        self.stop_tx = Some(stop_tx);

        let cfg_snapshot = Arc::new(self.config.clone());
        let runtime_ctx = Arc::new(BridgeRuntimeCtx::with_config_path(
            self.ol_manager.clone(),
            self.media_gateway.clone(),
            if sandbox {
                None
            } else {
                Some(self.config_path.clone())
            },
        ));
        let library_for_server = self.library.clone();
        let ctx_for_server = runtime_ctx.clone();
        let hub_for_server = self.sync_hub.clone();

        let accept = tokio::spawn(async move {
            let mut sandbox_connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = sandbox_connections.join_next(), if !sandbox_connections.is_empty() => {}
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, _peer)) => {
                                let cfg = cfg_snapshot.clone();
                                let library = library_for_server.clone();
                                let ctx = ctx_for_server.clone();
                                let hub = hub_for_server.clone();
                                let connection = async move {
                                    let _ = handle_bridge_connection(stream, cfg, ctx, hub, chosen_port, sandbox, library).await;
                                };
                                if sandbox {
                                    sandbox_connections.spawn(connection);
                                } else {
                                    tokio::spawn(connection);
                                }
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });
        if sandbox {
            self.sandbox_listener = Some(accept);
        } else {
            let cfg_for_poll = Arc::new(self.config.clone());
            let ctx_for_poll = runtime_ctx;
            let hub_for_poll = self.sync_hub.clone();
            tokio::spawn(async move {
                run_periodic_cloud_manifest_poller(
                    cfg_for_poll,
                    ctx_for_poll,
                    hub_for_poll,
                    &mut poll_stop_rx,
                )
                .await;
            });
        }

        Ok(self.status_snapshot().await)
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = &self.sandbox_listener {
            task.abort();
            self.active_port = 0;
            self.config.active_port = None;
        }
        self.running = false;
    }

    pub async fn stop_sandbox(&mut self) {
        self.stop();
        if let Some(task) = self.sandbox_listener.take() {
            let _ = task.await;
        }
    }

    pub async fn update_config(
        &mut self,
        input: UpdateBridgeConfigInput,
    ) -> Result<CompanionBridgeStatus, String> {
        if self.sandbox_policy.is_enabled() {
            return Err("SANDBOX_VIOLATION: bridge configuration changes are disabled".to_string());
        }
        self.config.enabled = input.enabled;
        self.config.port = input.port;
        self.config.allow_lan = input.allow_lan;

        if let Some(ref sr) = input.sync_root {
            let norm_sr = normalize_sync_root_input(sr);
            if norm_sr.is_empty() {
                self.config.sync_root.clear();
                self.config.pureview_root.clear();
                self.config.pureread_root.clear();
                self.config.purenote_root.clear();
                self.config.notes_root.clear();
                self.config.media_root.clear();
            } else {
                self.config.sync_root = norm_sr.clone();
                let base = norm_sr.trim_end_matches('/');
                self.config.pureview_root = format!("{base}/PureView");
                self.config.pureread_root = format!("{base}/PureRead");
                self.config.purenote_root = format!("{base}/PureNote");
                self.config.notes_root = self.config.purenote_root.clone();
                self.config.media_root = self.config.pureview_root.clone();
            }
        }

        if let Some(ref pv) = input.pureview_root.filter(|s| !s.trim().is_empty()) {
            self.config.pureview_root = normalize_bound_root(pv, DEFAULT_PUREVIEW_ROOT);
        }
        if let Some(ref pr) = input.pureread_root.filter(|s| !s.trim().is_empty()) {
            self.config.pureread_root = normalize_bound_root(pr, DEFAULT_PUREREAD_ROOT);
        }
        if let Some(ref pn) = input.purenote_root.filter(|s| !s.trim().is_empty()) {
            self.config.purenote_root = normalize_bound_root(pn, DEFAULT_PURENOTE_ROOT);
        }
        if let Some(ref nr) = input.notes_root.filter(|s| !s.trim().is_empty()) {
            self.config.notes_root = normalize_bound_root(nr, &self.config.purenote_root);
        }
        if let Some(ref mr) = input.media_root.filter(|s| !s.trim().is_empty()) {
            self.config.media_root = normalize_bound_root(mr, &self.config.pureview_root);
        }

        if input.regenerate_token {
            self.config.bridge_token = generate_bridge_token();
        }
        self.config.schema_version = CURRENT_BRIDGE_SCHEMA_VERSION;
        self.config.sanitize();
        self.config.save(&self.config_path)?;
        let snapshot = self.start_or_restart().await?;

        if input.create_sync_dir && !self.config.sync_root.trim().is_empty() {
            let sync_root = self.config.sync_root.clone();
            let lower = sync_root.to_ascii_lowercase();
            let (client, base_url, token, gdrive_ok) = {
                let mut mgr = self.ol_manager.lock().await;
                let gdrive_ok = mgr.gdrive_status.reachable;
                let (c, u, t) = mgr.client_and_credentials().await?;
                (c, u, t, gdrive_ok)
            };
            if crate::storage::CloudDriveKind::from_driver_or_path("", &lower)
                == crate::storage::CloudDriveKind::Gdrive
                && !gdrive_ok
            {
                return Err(
                    "同步位置已保存，但当前未连通 Google Drive（请开启 VPN 后再次点击创建目录）"
                        .to_string(),
                );
            }
            // View and Read now travel between devices. Only Note needs a cloud folder here.
            ensure_cloud_dir_recursive(&client, &base_url, &token, &self.config.purenote_root).await?;
        }

        Ok(snapshot)
    }

    pub async fn status_snapshot(&self) -> CompanionBridgeStatus {
        self.status_snapshot_with_embedded_ts_ip(None).await
    }

    pub async fn status_snapshot_with_embedded_ts_ip(
        &self,
        embedded_ts_ip: Option<&str>,
    ) -> CompanionBridgeStatus {
        let openlist_url = {
            let mgr = self.ol_manager.lock().await;
            mgr.base_url()
        };
        let sandbox = self.sandbox_policy.is_enabled();
        let port = if self.running {
            self.active_port
        } else if sandbox {
            0
        } else {
            self.config.port
        };
        let local_endpoint = if port == 0 {
            String::new()
        } else {
            format!("http://127.0.0.1:{port}")
        };
        let embedded_clean = embedded_ts_ip
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (lan_ip, ts_ip) = if sandbox {
            (None, None)
        } else {
            (
                detect_lan_ipv4().or_else(|| sanitize_cached_lan_ip(self.config.lan_ip.clone())),
                embedded_clean
                    .or_else(detect_tailscale_ipv4)
                    .or_else(|| self.config.tailscale_ip.clone()),
            )
        };

        let lan_endpoint = if self.config.allow_lan {
            lan_ip.as_ref().map(|ip| format!("http://{ip}:{port}"))
        } else {
            None
        };
        let tailscale_endpoint = if self.config.allow_lan {
            ts_ip.as_ref().map(|ip| format!("http://{ip}:{port}"))
        } else {
            None
        };

        let primary_ep = if self.config.allow_lan {
            lan_endpoint
                .as_deref()
                .or(tailscale_endpoint.as_deref())
                .unwrap_or(&local_endpoint)
        } else {
            &local_endpoint
        };

        let ol_port = openlist_url
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(if sandbox { 0 } else { 5244 });
        let shared_ol_url = if self.config.allow_lan {
            lan_ip
                .as_ref()
                .or(ts_ip.as_ref())
                .map(|ip| format!("http://{ip}:{ol_port}"))
                .unwrap_or_else(|| openlist_url.clone())
        } else {
            openlist_url.clone()
        };

        let qr_pairing_uri = if sandbox {
            String::new()
        } else {
            build_unified_cgbridge_uri(
                primary_ep,
                &local_endpoint,
                lan_endpoint.as_deref(),
                tailscale_endpoint.as_deref(),
                &shared_ol_url,
                &self.config,
            )
        };
        let connection_uri = if sandbox {
            String::new()
        } else if self.config.allow_lan {
            qr_pairing_uri.clone()
        } else {
            build_unified_cgbridge_uri(
                &local_endpoint,
                &local_endpoint,
                None,
                None,
                &openlist_url,
                &self.config,
            )
        };

        CompanionBridgeStatus {
            config: self.config.clone(),
            running: self.running,
            active_port: port,
            local_endpoint,
            lan_endpoint,
            tailscale_endpoint,
            sync_root: self.config.sync_root.clone(),
            pureview_root: self.config.pureview_root.clone(),
            pureread_root: self.config.pureread_root.clone(),
            purenote_root: self.config.purenote_root.clone(),
            revisions: self.sync_hub.revisions_snapshot(),
            connection_uri,
            qr_pairing_uri,
            wakeup_scheme: if sandbox {
                String::new()
            } else {
                "cloudglass://bridge/start".to_string()
            },
            config_file_path: self.config_path.to_string_lossy().to_string(),
            last_error: self.last_error.clone(),
        }
    }
}

/// 在已挂载的网盘根目录下幂等创建标准目录树：`/<mount>/Pure Series/{PureView, PureRead, PureNote}`
pub async fn ensure_pure_series_tree_on_mount(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    mount_path: &str,
) -> Result<String, String> {
    let clean_mount = normalize_cloud_path(mount_path);
    if clean_mount == "/" {
        return Err("挂载根路径不能为 '/'".to_string());
    }
    let lower_mount = clean_mount.to_ascii_lowercase();
    if lower_mount == "/local"
        || lower_mount.starts_with("/local/")
        || lower_mount == "/computer"
        || lower_mount.starts_with("/computer/")
    {
        return Ok(String::new());
    }

    let series_root = format!("{clean_mount}/{PURE_SERIES_DIR_NAME}");
    make_directory(client, base_url, token, &series_root).await?;
    for sub in PURE_SERIES_SUBDIRS {
        make_directory(client, base_url, token, &format!("{series_root}/{sub}")).await?;
    }
    Ok(series_root)
}

/// 后台只读巡检任务（绝不自动向任何网盘创建 `Pure Series` 文件夹）：
/// - 每 20 秒以 `refresh=true` 增量探测：
///   1) 用户已显式配置的 `sync_root` 下的 `PureView/state`、`PureRead`、`PureNote`；
///   2) 其它在线云盘中**已经实际存在** `Pure Series` 目录的挂载点（若不存在则直接跳过，零写入污染）。
/// - 当手机端等其它设备通过网盘直连改动同步清单时，自动失效 `MediaGateway` 旧缓存并立即递增 `SyncHub` 修订号广播唤醒客户端。
async fn run_periodic_cloud_manifest_poller(
    cfg: Arc<CompanionBridgeConfig>,
    runtime_ctx: Arc<BridgeRuntimeCtx>,
    sync_hub: Arc<SyncHub>,
    stop_rx: &mut watch::Receiver<bool>,
) {
    let mut last_fingerprints: HashMap<String, String> = HashMap::new();

    tokio::select! {
        _ = stop_rx.changed() => return,
        _ = tokio::time::sleep(Duration::from_millis(3000)) => {}
    }

    loop {
        if *stop_rx.borrow() {
            return;
        }

        let ctx_opt = {
            let mgr_snapshot_ok = {
                let mut mgr = runtime_ctx.ol_manager.lock().await;
                (
                    mgr.snapshot().state == EngineRunState::Running,
                    mgr.gdrive_status.reachable,
                )
            };
            if mgr_snapshot_ok.0 {
                runtime_ctx
                    .get_cached_api_ctx()
                    .await
                    .ok()
                    .map(|(c, u, t, _)| (c, u, t, mgr_snapshot_ok.1))
            } else {
                None
            }
        };

        if let Some((client, base_url, token, gdrive_ok)) = ctx_opt {
            let can_touch_path = |p: &str| -> bool {
                let lower = normalize_cloud_path(p).to_ascii_lowercase();
                if crate::storage::CloudDriveKind::from_driver_or_path("", &lower)
                    == crate::storage::CloudDriveKind::Gdrive
                {
                    gdrive_ok
                } else {
                    true
                }
            };

            let is_local_or_pc_mount = |mp: &str| -> bool {
                let lower = normalize_cloud_path(mp).to_ascii_lowercase();
                lower == "/"
                    || lower == "/local"
                    || lower.starts_with("/local/")
                    || lower == "/computer"
                    || lower.starts_with("/computer/")
                    || lower.starts_with("/pc_")
            };

            // 仅收集已实际存在 `Pure Series` 目录的在线云盘，严禁主动 mkdir 污染用户网盘
            let mut existing_series_mounts: Vec<String> = Vec::new();
            if let Ok(drives) = list_mounted_drives(&client, &base_url, &token).await {
                for drv in drives {
                    if drv.disabled || !drv.status.eq_ignore_ascii_case("work") {
                        continue;
                    }
                    if is_local_or_pc_mount(&drv.mount_path) || !can_touch_path(&drv.mount_path) {
                        continue;
                    }
                    let clean_mp = normalize_cloud_path(&drv.mount_path);
                    if existing_series_mounts.contains(&clean_mp) {
                        continue;
                    }
                    if let Ok(root_listing) =
                        list_directory(&client, &base_url, &token, &clean_mp, false).await
                    {
                        let has_series_dir = root_listing.items.iter().any(|it| {
                            it.is_dir && it.name.eq_ignore_ascii_case(PURE_SERIES_DIR_NAME)
                        });
                        if has_series_dir {
                            existing_series_mounts.push(clean_mp);
                        }
                    }
                }
            }

            // 汇总待只读巡检的所有 (app_key, primary_dir, fallback_dir)
            let mut targets: Vec<(&'static str, String, String)> = Vec::new();
            let mut seen_primary: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            let mut push_app_roots = |pv_root: &str, pr_root: &str, pn_root: &str| {
                if !pv_root.trim().is_empty() {
                    let pv_norm = normalize_cloud_path(pv_root);
                    let pv_state = format!("{}/state", pv_norm.trim_end_matches('/'));
                    if seen_primary.insert(pv_state.to_ascii_lowercase()) {
                        targets.push(("pureview", pv_state, pv_norm));
                    }
                }
                if !pr_root.trim().is_empty() {
                    let pr_norm = normalize_cloud_path(pr_root);
                    if seen_primary.insert(pr_norm.to_ascii_lowercase()) {
                        targets.push(("pureread", pr_norm.clone(), pr_norm));
                    }
                }
                if !pn_root.trim().is_empty() {
                    let pn_norm = normalize_cloud_path(pn_root);
                    if seen_primary.insert(pn_norm.to_ascii_lowercase()) {
                        targets.push(("purenote", pn_norm.clone(), pn_norm));
                    }
                }
            };

            if !cfg.sync_root.trim().is_empty() {
                push_app_roots(
                    cfg.pureview_root.as_str(),
                    cfg.pureread_root.as_str(),
                    cfg.purenote_root.as_str(),
                );
            }

            for mp in &existing_series_mounts {
                let sr = format!("{}/{PURE_SERIES_DIR_NAME}", mp.trim_end_matches('/'));
                push_app_roots(
                    &format!("{sr}/PureView"),
                    &format!("{sr}/PureRead"),
                    &format!("{sr}/PureNote"),
                );
            }

            for (app_key, primary_dir, fallback_dir) in targets {
                if !can_touch_path(&primary_dir) {
                    continue;
                }
                let listing_res =
                    match list_directory(&client, &base_url, &token, &primary_dir, true).await {
                        Ok(r) => Ok(r),
                        Err(_) if primary_dir != fallback_dir => {
                            list_directory(&client, &base_url, &token, &fallback_dir, true).await
                        }
                        Err(e) => Err(e),
                    };

                if let Ok(listing) = listing_res {
                    let mut sig = String::with_capacity(listing.items.len() * 32);
                    for item in &listing.items {
                        sig.push_str(&item.name);
                        sig.push(':');
                        sig.push_str(&item.size.to_string());
                        sig.push(':');
                        sig.push_str(&item.modified);
                        sig.push(';');
                    }

                    let fp_key = format!("{app_key}:{}", primary_dir.to_ascii_lowercase());
                    if let Some(prev_sig) = last_fingerprints.insert(fp_key, sig.clone()) {
                        if prev_sig != sig {
                            for item in &listing.items {
                                if !item.is_dir {
                                    runtime_ctx.invalidate_gateway_path(&item.full_path).await;
                                }
                            }
                            let now_ms = Utc::now().timestamp_millis();
                            let recently_bumped = sync_hub
                                .current_state(app_key)
                                .map(|(_, _, updated_ms)| {
                                    now_ms.saturating_sub(updated_ms) < 2_500
                                })
                                .unwrap_or(false);
                            if !recently_bumped {
                                let _ = sync_hub.bump(app_key);
                            }
                        }
                    }
                }
            }
        }

        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedHttpHeader {
    pub(crate) method: String,
    pub(crate) route_path: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) content_length: u64,
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn parse_query_map(raw_query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(pair), String::new()),
        };
        map.insert(k, v);
    }
    map
}

/// 仅读取并解析 HTTP 请求头（绝不一次性将大体积请求体读入内存），返回解析后的请求头与可能随首包预读到的少量 body 前缀字节
pub(crate) async fn read_http_request_head<R: AsyncRead + Unpin>(
    stream: &mut R,
) -> Result<(ParsedHttpHeader, Bytes), String> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end_pos;

    loop {
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk))
            .await
            .map_err(|_| "读取请求头超时".to_string())?
            .map_err(|e| format!("读取请求套接字失败: {e}"))?;
        if n == 0 {
            return Err("客户端已关闭连接".to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_double_crlf(&buf) {
            header_end_pos = pos;
            break;
        }
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err("请求头超出安全大小上限".to_string());
        }
    }

    let header_str = String::from_utf8_lossy(&buf[..header_end_pos]);
    let mut lines = header_str.split("\r\n");
    let first_line = lines.next().ok_or_else(|| "无效的 HTTP 请求行".to_string())?;
    let mut req_parts = first_line.split_whitespace();
    let method = req_parts
        .next()
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let full_target = req_parts.next().unwrap_or("/");

    let (raw_path, raw_query) = match full_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (full_target, ""),
    };
    let route_path = percent_decode(raw_path);
    let query = parse_query_map(raw_query);

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    let body_start = header_end_pos + 4;
    let prefetched = if buf.len() > body_start {
        let avail = (buf.len() - body_start) as u64;
        let take_n = avail.min(content_length) as usize;
        Bytes::copy_from_slice(&buf[body_start..body_start + take_n])
    } else {
        Bytes::new()
    };

    Ok((
        ParsedHttpHeader {
            method,
            route_path,
            query,
            headers,
            content_length,
        },
        prefetched,
    ))
}

/// 读取小型控制接口（JSON）的完整请求体（带最大字节数上限保护）
pub(crate) async fn read_small_http_body<R: AsyncRead + Unpin>(
    stream: &mut R,
    prefetched: Bytes,
    content_length: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if content_length > max_bytes as u64 {
        return Err(format!(
            "控制请求体大小超出上限 ({} MB)",
            max_bytes / (1024 * 1024)
        ));
    }
    let total = content_length as usize;
    let mut body = Vec::with_capacity(total);
    let pre_take = prefetched.len().min(total);
    body.extend_from_slice(&prefetched[..pre_take]);

    let mut chunk = [0u8; 8192];
    while body.len() < total {
        let need = (total - body.len()).min(chunk.len());
        let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut chunk[..need]))
            .await
            .map_err(|_| "读取控制请求数据体超时".to_string())?
            .map_err(|e| format!("读取控制请求体中断: {e}"))?;
        if n == 0 {
            return Err("请求体未完整发送即断开".to_string());
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(body)
}

/// 构造将预读字节与底层 `AsyncRead` 组合为恒定 `< 2 MB` 内存占用的定长流
pub(crate) fn build_bounded_upload_reader<R: AsyncRead + Unpin>(
    prefetched: Bytes,
    rest_reader: R,
    content_length: u64,
) -> impl AsyncRead + Unpin {
    let pre_len = (prefetched.len() as u64).min(content_length);
    let remaining = content_length.saturating_sub(pre_len);
    let head_cursor = std::io::Cursor::new(prefetched.slice(..pre_len as usize));
    head_cursor.chain(rest_reader.take(remaining))
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn verify_request_token(req: &ParsedHttpHeader, expected_token: &str) -> bool {
    if let Some(auth) = req.headers.get("authorization") {
        let stripped = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
            .unwrap_or(auth)
            .trim();
        if constant_time_eq(stripped, expected_token) {
            return true;
        }
    }
    if let Some(hdr) = req.headers.get("x-bridge-token") {
        if constant_time_eq(hdr.trim(), expected_token) {
            return true;
        }
    }
    if let Some(q_tok) = req.query.get("token") {
        if constant_time_eq(q_tok.trim(), expected_token) {
            return true;
        }
    }
    false
}

async fn write_json_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    status_code: u16,
    payload: Value,
) {
    let status_text = match status_code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Response",
    };
    let body_bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
    let header = format!(
        "HTTP/1.1 {status_code} {status_text}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, PUT, DELETE, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Authorization, X-Bridge-Token, Content-Type, Range\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    let _ = writer.write_all(header.as_bytes()).await;
    let _ = writer.write_all(&body_bytes).await;
    let _ = writer.shutdown().await;
}

fn parse_modified_epoch_ms(modified: &str) -> Option<i64> {
    if modified.trim().is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(modified.trim()) {
        return Some(dt.timestamp_millis());
    }
    modified.trim().parse::<i64>().ok()
}

async fn ensure_cloud_dir_recursive(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    dir_path: &str,
) -> Result<(), String> {
    let clean = normalize_cloud_path(dir_path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() <= 1 {
        return Ok(());
    }
    let mut acc = format!("/{}", segs[0]);
    for seg in &segs[1..] {
        acc = format!("{acc}/{seg}");
        crate::fs_ops::ensure_sync_directory(client, base_url, token, &acc).await?;
    }
    Ok(())
}

async fn query_openlist_file_meta(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    full_path: &str,
) -> Result<(u64, String, String), String> {
    let clean = normalize_cloud_path(full_path);
    let resp = client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": clean, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("查询文件详情失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析文件详情响应失败: {e}"))?;
    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("文件不存在");
        return Err(format!("{msg} (code {code})"));
    }
    let size = body
        .pointer("/data/size")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let sign = body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let modified = body
        .pointer("/data/modified")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok((size, sign, modified))
}

fn build_openlist_direct_stream_url(base_url: &str, full_path: &str, sign: &str) -> String {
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

/// 根据请求头 `Host` 与 `allow_lan` 安全推导当前桥接 HTTP Origin（防御 Host Header 注入，保证局域网/Tailscale 跨设备流式播放地址可达）
fn resolve_bridge_http_origin(
    headers: &HashMap<String, String>,
    bridge_port: u16,
    allow_lan: bool,
) -> String {
    if allow_lan {
        if let Some(raw_host) = headers
            .get("host")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let valid_chars = raw_host.len() <= 128
                && raw_host.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || b == b'.'
                        || b == b'-'
                        || b == b':'
                        || b == b'['
                        || b == b']'
                });
            if valid_chars {
                let has_port = if raw_host.starts_with('[') {
                    raw_host.contains("]:")
                } else {
                    raw_host.contains(':')
                };
                if has_port {
                    return format!("http://{raw_host}");
                }
                return format!("http://{raw_host}:{bridge_port}");
            }
        }
    }
    format!("http://127.0.0.1:{bridge_port}")
}

/// 连接池复用版流请求：复用 `BridgeRuntimeCtx` 中的 Keep-Alive 连接池，消除高频 HTTP Range 拖动时的重复握手与句柄泄漏
async fn send_upstream_file_stream_pooled(
    ctx: &BridgeRuntimeCtx,
    method: &str,
    local_dl_url: &str,
    range_hdr: Option<&str>,
    resolved_proxy: &ResolvedProxy,
) -> Result<reqwest::Response, String> {
    let mut hop1 = if method == "HEAD" {
        ctx.local_hop_client.head(local_dl_url)
    } else {
        ctx.local_hop_client.get(local_dl_url)
    };
    if let Some(r) = range_hdr {
        hop1 = hop1.header("Range", r);
    }

    let resp = hop1
        .send()
        .await
        .map_err(|e| format!("连接本地存储流失败: {e}"))?;

    if !resp.status().is_redirection() {
        return Ok(resp);
    }

    let Some(loc_raw) = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(resp);
    };

    let target_url = if loc_raw.starts_with("http://") || loc_raw.starts_with("https://") {
        loc_raw
    } else if let Ok(base) = Url::parse(local_dl_url) {
        base.join(&loc_raw)
            .map(|u| u.to_string())
            .unwrap_or(loc_raw)
    } else {
        loc_raw
    };

    let routed_client = ctx
        .get_upstream_client_for_url(&target_url, resolved_proxy)
        .await?;
    let mut hop2 = if method == "HEAD" {
        routed_client.head(&target_url)
    } else {
        routed_client.get(&target_url)
    };
    if let Some(r) = range_hdr {
        hop2 = hop2.header("Range", r);
    }
    let lower_target = target_url.to_ascii_lowercase();
    if lower_target.contains("quark.cn") || lower_target.contains("uc.cn") {
        hop2 = hop2.header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch",
        );
    }

    hop2.send()
        .await
        .map_err(|e| format!("拉取重定向云端流失败: {e}"))
}

/// 向本地 OpenList `/d/...` 发起流请求：
/// - 第一跳始终直连本机 `127.0.0.1` 且禁用自动跟随重定向（`Policy::none()`）；
/// - 若 OpenList 返回 `301/302/303/307/308` 外部重定向（例如 Google Drive 的 `googleapis.com` 直链），
///   自动切换为 `build_routed_http_client`（海外地址自动走电脑当前有效 VPN 代理、国内阿里/夸克满速直连）并透传 `Range` 头拉取字节流！
#[allow(dead_code)]
pub(crate) async fn send_upstream_file_stream_request(
    method: &str,
    local_dl_url: &str,
    range_hdr: Option<&str>,
    resolved_proxy: &ResolvedProxy,
) -> Result<reqwest::Response, String> {
    let local_no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("初始化本地流客户端失败: {e}"))?;

    let mut hop1 = if method == "HEAD" {
        local_no_redirect.head(local_dl_url)
    } else {
        local_no_redirect.get(local_dl_url)
    };
    if let Some(r) = range_hdr {
        hop1 = hop1.header("Range", r);
    }

    let resp = hop1
        .send()
        .await
        .map_err(|e| format!("连接本地存储流失败: {e}"))?;

    if !resp.status().is_redirection() {
        return Ok(resp);
    }

    let Some(loc_raw) = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(resp);
    };

    let target_url = if loc_raw.starts_with("http://") || loc_raw.starts_with("https://") {
        loc_raw
    } else if let Ok(base) = Url::parse(local_dl_url) {
        base.join(&loc_raw)
            .map(|u| u.to_string())
            .unwrap_or(loc_raw)
    } else {
        loc_raw
    };

    let routed_client = build_routed_http_client(&target_url, resolved_proxy, 15, None)?;
    let mut hop2 = if method == "HEAD" {
        routed_client.head(&target_url)
    } else {
        routed_client.get(&target_url)
    };
    if let Some(r) = range_hdr {
        hop2 = hop2.header("Range", r);
    }
    let lower_target = target_url.to_ascii_lowercase();
    if lower_target.contains("quark.cn") || lower_target.contains("uc.cn") {
        hop2 = hop2.header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch",
        );
    }

    hop2.send()
        .await
        .map_err(|e| format!("拉取重定向云端流失败: {e}"))
}

/// 清空目标目录内全部与 `file_name` 同名的既有副本（专治 Google Drive 允许同目录存在多份同名文件的问题）：
/// 1) 若挂载属于 Google Drive，优先通过 `gdrive_direct::try_remove_gdrive_entry_direct` 一次性清理全部匹配 ID；
/// 2) 其他网盘或无直连凭证时，循环调用 `remove_entries_with_proxy` 并强刷目录列表直至无残留同名条目（最多 8 轮）。
async fn remove_all_existing_copies(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    parent_dir: &str,
    file_name: &str,
    effective_proxy: Option<&str>,
) {
    if let Ok(true) = crate::gdrive_direct::try_remove_gdrive_entry_direct(
        client,
        base_url,
        token,
        effective_proxy,
        parent_dir,
        file_name,
        false,
    )
    .await
    {
        return;
    }
    for _ in 0..8 {
        let _ = remove_entries_with_proxy(
            client,
            base_url,
            token,
            parent_dir,
            vec![file_name.to_string()],
            effective_proxy,
        )
        .await;
        match list_directory(client, base_url, token, parent_dir, true).await {
            Ok(res) if !res.items.iter().any(|e| !e.is_dir && e.name == file_name) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
}

async fn handle_bridge_connection(
    mut stream: TcpStream,
    cfg: Arc<CompanionBridgeConfig>,
    runtime_ctx: Arc<BridgeRuntimeCtx>,
    sync_hub: Arc<SyncHub>,
    bridge_port: u16,
    sandbox: bool,
    library: Arc<crate::library_link::Link>,
) -> Result<(), String> {
    let (req, prefetched) = match read_http_request_head(&mut stream).await {
        Ok(r) => r,
        Err(e) => {
            write_json_response(&mut stream, 400, json!({ "ok": false, "error": e })).await;
            return Ok(());
        }
    };

    if req.method == "OPTIONS" {
        let hdr = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, PUT, DELETE, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Authorization, X-Bridge-Token, Content-Type, Range\r\nAccess-Control-Max-Age: 86400\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(hdr.as_bytes()).await;
        let _ = stream.shutdown().await;
        return Ok(());
    }

    if !sandbox && req.method == "POST" && req.route_path == crate::library_link::ROUTE {
        let input = tokio::time::timeout(Duration::from_secs(12),
            read_small_http_body(&mut stream, prefetched, req.content_length, crate::library_link::MAX)).await;
        let reply = match input {
            Ok(Ok(bytes)) => library.receive(&bytes).await.ok(),
            _ => None,
        };
        match reply {
            Some(data) => write_json_response(&mut stream, 200, data).await,
            None => write_json_response(&mut stream, 403, json!({"ok":false})).await,
        }
        return Ok(());
    }

    if !sandbox
        && matches!(
            req.route_path.as_str(),
            crate::library_link::UNIFIED_HELLO_ROUTE
                | crate::library_link::UNIFIED_LIBRARY_ROUTE
                | crate::library_link::UNIFIED_VAULT_ROUTE
        )
    {
        let is_loopback = stream
            .peer_addr()
            .is_ok_and(|addr| addr.ip().is_loopback());
        let provided_secret = req
            .headers
            .get("x-purecloud-tailscale-secret")
            .map(String::as_str)
            .unwrap_or("");
        if !is_loopback || !library.verify_ts_secret(provided_secret).await {
            write_json_response(
                &mut stream,
                403,
                json!({ "ok": false, "error": "同账号 Tailscale 身份校验未通过" }),
            )
            .await;
            return Ok(());
        }

        match (req.method.as_str(), req.route_path.as_str()) {
            ("GET" | "POST", crate::library_link::UNIFIED_HELLO_ROUTE) => {
                let (hostname, ol_port, drives_count) = {
                    let mut mgr = runtime_ctx.ol_manager.lock().await;
                    let h = crate::config::normalize_embedded_ts_hostname(
                        &mgr.config.computer_remote.embedded_ts_hostname,
                    );
                    let snap = mgr.snapshot();
                    (h, mgr.config.preferred_port, snap.mounted_storages_count)
                };
                let is_desktop = !cfg!(target_os = "android");
                write_json_response(
                    &mut stream,
                    200,
                    json!({
                        "ok": true,
                        "hostname": hostname,
                        "os": std::env::consts::OS,
                        "is_desktop": is_desktop,
                        "bridge_port": bridge_port,
                        "files_port": if is_desktop { if ol_port >= 1024 { ol_port } else { 5244 } } else { 0 },
                        "drives_count": drives_count,
                    }),
                )
                .await;
                return Ok(());
            }
            ("POST", crate::library_link::UNIFIED_LIBRARY_ROUTE) => {
                let ip = req.headers.get("x-purecloud-tailscale-peer-ip")
                    .map(String::as_str).unwrap_or_default();
                if !library.library_allowed(ip).await {
                    write_json_response(&mut stream, 403, json!({
                        "ok": false, "error": "此设备未获 View / Read 同步授权"
                    })).await;
                    return Ok(());
                }
                let input = tokio::time::timeout(
                    Duration::from_secs(15),
                    read_small_http_body(
                        &mut stream,
                        prefetched,
                        req.content_length,
                        crate::library_link::MAX,
                    ),
                )
                .await;
                let reply = match input {
                    Ok(Ok(bytes)) => library.receive_trusted(&bytes).await.ok(),
                    _ => None,
                };
                match reply {
                    Some(data) => write_json_response(&mut stream, 200, data).await,
                    None => {
                        write_json_response(
                            &mut stream,
                            502,
                            json!({ "ok": false, "error": "本机未响应同步请求" }),
                        )
                        .await
                    }
                }
                return Ok(());
            }
            ("POST", crate::library_link::UNIFIED_VAULT_ROUTE) => {
                // The loopback bridge verifies the shared secret above. Go overwrites
                // this header with the same-account peer address obtained from WhoIs.
                let ip = req.headers.get("x-purecloud-tailscale-peer-ip")
                    .map(String::as_str).unwrap_or_default();
                if !library.take_vault_permission(ip).await {
                    write_json_response(&mut stream, 403, json!({
                        "ok": false, "error": "请在对端同步页面为本设备选择「允许一次」，然后重试"
                    })).await;
                    return Ok(());
                }
                let input = tokio::time::timeout(
                    Duration::from_secs(20),
                    read_small_http_body(
                        &mut stream,
                        prefetched,
                        req.content_length,
                        MAX_CONTROL_JSON_BODY_BYTES,
                    ),
                )
                .await;
                let req_json = match input {
                    Ok(Ok(bytes)) if !bytes.is_empty() => {
                        serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}))
                    }
                    _ => json!({}),
                };

                let (client, base_url, token, data_dir, gdrive_ok, local_prefs, ol_port, ol_pwd) = {
                    let mut mgr = runtime_ctx.ol_manager.lock().await;
                    let Ok((c, u, t)) = mgr.client_and_credentials().await else {
                        write_json_response(
                            &mut stream,
                            503,
                            json!({ "ok": false, "error": "本机网盘服务尚未就绪" }),
                        )
                        .await;
                        return Ok(());
                    };
                    let prefs = crate::sync_vault::SyncedAppPreferences::from_config(&mgr.config);
                    (
                        c,
                        u,
                        t,
                        mgr.paths.data_dir.clone(),
                        mgr.gdrive_status.reachable,
                        prefs,
                        mgr.config.preferred_port,
                        mgr.config.openlist_admin_password.clone(),
                    )
                };

                if let Some(push_val) = req_json.get("push_vault").filter(|v| v.is_object()) {
                    if let Ok(incoming) =
                        serde_json::from_value::<crate::sync_vault::SyncVaultPayload>(
                            push_val.clone(),
                        )
                    {
                        if let Ok(pushed_report) =
                            crate::sync_vault::apply_vault_to_openlist_adaptive(
                                &client,
                                &base_url,
                                &token,
                                incoming,
                                Some(&data_dir),
                                gdrive_ok,
                            )
                            .await
                        {
                            if let Some(ref sp) = pushed_report.applied_preferences {
                                let mut mgr = runtime_ctx.ol_manager.lock().await;
                                sp.apply_to_config(&mut mgr.config);
                                let _ = mgr.config.save(&mgr.paths.config_file);
                            }
                            if pushed_report.imported_count > 0 || pushed_report.preferences_synced {
                                library.emit_sync_updated().await;
                            }
                        }
                    }
                }

                let computer_access = if cfg!(target_os = "android") {
                    None
                } else {
                    Some(crate::sync_vault::SyncedComputerAccess {
                        host: String::new(),
                        port: if ol_port >= 1024 { ol_port } else { 5244 },
                        username: "admin".to_string(),
                        password: ol_pwd,
                        root_folder_path: "/local".to_string(),
                    })
                };
                let sync_root = if cfg.sync_root.trim().is_empty() {
                    None
                } else {
                    Some(cfg.sync_root.clone())
                };
                match crate::sync_vault::build_live_sync_vault(
                    &client,
                    &base_url,
                    &token,
                    &data_dir,
                    Some(local_prefs),
                    sync_root,
                    computer_access,
                )
                .await
                {
                    Ok(vault) => {
                        write_json_response(
                            &mut stream,
                            200,
                            json!({ "ok": true, "vault": vault }),
                        )
                        .await;
                    }
                    Err(err) => {
                        write_json_response(
                            &mut stream,
                            500,
                            json!({ "ok": false, "error": err }),
                        )
                        .await;
                    }
                }
                return Ok(());
            }
            _ => {
                write_json_response(
                    &mut stream,
                    405,
                    json!({ "ok": false, "error": "Method not allowed" }),
                )
                .await;
                return Ok(());
            }
        }
    }

    if !verify_request_token(&req, &cfg.bridge_token) {
        write_json_response(
            &mut stream,
            401,
            json!({
                "ok": false,
                "error": "未授权访问：请携带有效的 PureCloud Bridge Token"
            }),
        )
        .await;
        return Ok(());
    }

    let cfg: Arc<CompanionBridgeConfig> = {
        let dyn_root = runtime_ctx.dynamic_purenote_root.read().await.clone();
        if let Some(root) = dyn_root {
            let mut next = (*cfg).clone();
            next.purenote_root = root.clone();
            next.notes_root = root;
            Arc::new(next)
        } else {
            cfg
        }
    };

    if sandbox && (req.method != "GET" || req.route_path != "/v1/health") {
        write_json_response(
            &mut stream,
            403,
            json!({"ok": false, "error": "WP-00A bridge forwarding disabled"}),
        )
        .await;
        return Ok(());
    }

    match (req.method.as_str(), req.route_path.as_str()) {
        ("GET", "/v1/health") => {
            let (snap, data_dir) = {
                let mut mgr = runtime_ctx.ol_manager.lock().await;
                (mgr.snapshot(), mgr.paths.data_dir.clone())
            };
            let api_ctx = if snap.state == EngineRunState::Running {
                runtime_ctx
                    .get_cached_api_ctx()
                    .await
                    .ok()
                    .map(|(c, u, t, _)| (c, u, t))
            } else {
                None
            };

            let drives = if let Some((client, base_url, token)) = api_ctx {
                list_mounted_drives(&client, &base_url, &token)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let standby_drives = if sandbox {
                Vec::new()
            } else {
                vpn_guard::read_standby_mounts(&data_dir)
            };
            let active_sync_mounts: Vec<String> = drives
                .iter()
                .filter(|d| {
                    !d.disabled
                        && d.status.eq_ignore_ascii_case("work")
                        && !matches!(
                            d.kind,
                            crate::storage::CloudDriveKind::Local
                                | crate::storage::CloudDriveKind::Computer
                        )
                        && (!matches!(d.kind, crate::storage::CloudDriveKind::Gdrive)
                            || snap.google_drive.reachable)
                })
                .map(|d| normalize_cloud_path(&d.mount_path))
                .collect();
            let auth_warnings: Vec<Value> = drives
                .iter()
                .filter(|d| !d.disabled && !d.status.eq_ignore_ascii_case("work"))
                .map(|d| {
                    json!({
                        "mount_path": d.mount_path,
                        "kind": d.kind,
                        "auth_expired": d.auth_expired,
                        "message": d.status_message,
                    })
                })
                .collect();
            let revisions = sync_hub.revisions_snapshot();

            write_json_response(
                &mut stream,
                200,
                json!({
                    "ok": true,
                    "service": "PureCloud Sync Hub",
                    "version": env!("CARGO_PKG_VERSION"),
                    "engine_state": snap.state,
                    "openlist_base_url": snap.base_url,
                    "google_drive_reachable": snap.google_drive.reachable,
                    "standby_drives": standby_drives,
                    "active_sync_mounts": active_sync_mounts,
                    "auth_warnings": auth_warnings,
                    "drives": drives,
                    "allow_full_browse": true,
                    "revisions": revisions,
                    "bound_roots": {
                        "sync_root": cfg.sync_root,
                        "pureview_root": cfg.pureview_root,
                        "pureread_root": cfg.pureread_root,
                        "purenote_root": cfg.purenote_root,
                        "notes_root": cfg.notes_root,
                        "media_root": cfg.media_root
                    }
                }),
            )
            .await;
        }

        ("POST", "/v1/sync/notify") => {
            let body_bytes = match read_small_http_body(
                &mut stream,
                prefetched,
                req.content_length,
                MAX_CONTROL_JSON_BODY_BYTES,
            )
            .await
            {
                Ok(b) => b,
                Err(e) => {
                    write_json_response(&mut stream, 400, json!({ "ok": false, "error": e })).await;
                    return Ok(());
                }
            };
            let body_json: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
            let raw_app = body_json
                .get("app")
                .and_then(|v| v.as_str())
                .or_else(|| req.query.get("app").map(|s| s.as_str()))
                .unwrap_or("");

            if matches!(
                raw_app.trim().to_ascii_lowercase().as_str(),
                "purenote" | "note" | "recording"
            ) {
                write_json_response(
                    &mut stream,
                    410,
                    json!({
                        "ok": false,
                        "error": "PureCloud 与 PureNote 的同步功能已移除"
                    }),
                )
                .await;
                return Ok(());
            }

            match sync_hub.bump(raw_app) {
                Some((canonical, rev, updated_at_ms)) => {
                    write_json_response(
                        &mut stream,
                        200,
                        json!({
                            "ok": true,
                            "app": canonical,
                            "revision": rev,
                            "updated_at_ms": updated_at_ms
                        }),
                    )
                    .await;
                }
                None => {
                    write_json_response(
                        &mut stream,
                        400,
                        json!({
                            "ok": false,
                            "error": "请指定有效的 app (pureview | pureread | purenote)"
                        }),
                    )
                    .await;
                }
            }
        }

        ("POST", "/v1/sync/select-root") => {
            write_json_response(
                &mut stream,
                410,
                json!({
                    "ok": false,
                    "error": "PureCloud 与 PureNote 的同步功能已移除"
                }),
            )
            .await;
        }

        ("GET", "/v1/sync/watch") => {
            let raw_app = req.query.get("app").map(|s| s.as_str()).unwrap_or("");
            if matches!(
                raw_app.trim().to_ascii_lowercase().as_str(),
                "purenote" | "note" | "recording"
            ) {
                write_json_response(
                    &mut stream,
                    410,
                    json!({
                        "ok": false,
                        "error": "PureCloud 与 PureNote 的同步功能已移除"
                    }),
                )
                .await;
                return Ok(());
            }
            let since_rev = req
                .query
                .get("since_rev")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let timeout_ms = req
                .query
                .get("timeout_ms")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(25_000);

            match sync_hub.watch(raw_app, since_rev, timeout_ms).await {
                Ok((canonical, changed, rev, updated_at_ms)) => {
                    write_json_response(
                        &mut stream,
                        200,
                        json!({
                            "ok": true,
                            "changed": changed,
                            "app": canonical,
                            "revision": rev,
                            "updated_at_ms": updated_at_ms
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 400, json!({ "ok": false, "error": e })).await;
                }
            }
        }

        ("GET", "/v1/fs/list") => {
            let raw_path = req
                .query
                .get("path")
                .cloned()
                .unwrap_or_else(|| "/".to_string());
            let clean_path = match validate_readonly_bridge_path(&raw_path, true) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let refresh = req
                .query
                .get("refresh")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let since_ms = req
                .query
                .get("since")
                .and_then(|s| parse_modified_epoch_ms(s));

            let (client, base_url, token, _) = match runtime_ctx.get_cached_api_ctx().await {
                Ok(c) => c,
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                    return Ok(());
                }
            };

            match list_directory(&client, &base_url, &token, &clean_path, refresh).await {
                Ok(res) => {
                    let bridge_origin =
                        resolve_bridge_http_origin(&req.headers, bridge_port, cfg.allow_lan);
                    let mut items_out = Vec::with_capacity(res.items.len());
                    for entry in res.items {
                        let mod_ms = parse_modified_epoch_ms(&entry.modified);
                        if let (Some(threshold), Some(actual)) = (since_ms, mod_ms) {
                            if !entry.is_dir && actual <= threshold {
                                continue;
                            }
                        }
                        let bridge_file_url = if entry.is_dir {
                            String::new()
                        } else {
                            format!(
                                "{bridge_origin}/v1/fs/file?path={}&token={}",
                                percent_encode_component(&entry.full_path),
                                percent_encode_component(&cfg.bridge_token)
                            )
                        };
                        items_out.push(json!({
                            "name": entry.name,
                            "full_path": entry.full_path,
                            "size": entry.size,
                            "is_dir": entry.is_dir,
                            "modified": entry.modified,
                            "modified_ms": mod_ms,
                            "category": entry.category,
                            "drive_kind": entry.drive_kind,
                            "stream_url": entry.stream_url,
                            "bridge_stream_url": bridge_file_url,
                        }));
                    }
                    write_json_response(
                        &mut stream,
                        200,
                        json!({
                            "ok": true,
                            "path": res.path,
                            "incremental": since_ms.is_some(),
                            "total": items_out.len(),
                            "items": items_out
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    let lower = e.to_ascii_lowercase();
                    let status = if lower.contains("not found")
                        || lower.contains("notfound")
                        || lower.contains("no such file")
                        || lower.contains("404")
                    {
                        404
                    } else {
                        500
                    };
                    write_json_response(&mut stream, status, json!({ "ok": false, "error": e }))
                        .await;
                }
            }
        }

        ("GET", "/v1/fs/search") => {
            let raw_parent = req
                .query
                .get("parent")
                .or_else(|| req.query.get("path"))
                .cloned()
                .unwrap_or_else(|| "/".to_string());
            let clean_parent = match validate_readonly_bridge_path(&raw_parent, true) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let keywords = req
                .query
                .get("keywords")
                .or_else(|| req.query.get("q"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if keywords.is_empty() {
                write_json_response(
                    &mut stream,
                    400,
                    json!({ "ok": false, "error": "缺少查询参数 ?keywords=" }),
                )
                .await;
                return Ok(());
            }

            let (client, base_url, token, _) = match runtime_ctx.get_cached_api_ctx().await {
                Ok(c) => c,
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                    return Ok(());
                }
            };

            match search_entries(&client, &base_url, &token, &clean_parent, &keywords).await {
                Ok(entries) => {
                    let bridge_origin =
                        resolve_bridge_http_origin(&req.headers, bridge_port, cfg.allow_lan);
                    let mut items_out = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let bridge_file_url = if entry.is_dir {
                            String::new()
                        } else {
                            format!(
                                "{bridge_origin}/v1/fs/file?path={}&token={}",
                                percent_encode_component(&entry.full_path),
                                percent_encode_component(&cfg.bridge_token)
                            )
                        };
                        items_out.push(json!({
                            "name": entry.name,
                            "full_path": entry.full_path,
                            "size": entry.size,
                            "is_dir": entry.is_dir,
                            "modified": entry.modified,
                            "category": entry.category,
                            "drive_kind": entry.drive_kind,
                            "stream_url": entry.stream_url,
                            "bridge_stream_url": bridge_file_url,
                        }));
                    }
                    write_json_response(
                        &mut stream,
                        200,
                        json!({
                            "ok": true,
                            "parent": clean_parent,
                            "total": items_out.len(),
                            "items": items_out
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                }
            }
        }

        ("PUT", "/v1/fs/file") | ("POST", "/v1/fs/upload") => {
            if req.content_length > MAX_STREAM_UPLOAD_BYTES {
                write_json_response(
                    &mut stream,
                    413,
                    json!({
                        "ok": false,
                        "error": format!(
                            "单次流式上传大小超出安全上限 ({} GB)",
                            MAX_STREAM_UPLOAD_BYTES / (1024 * 1024 * 1024)
                        )
                    }),
                )
                .await;
                return Ok(());
            }

            let Some(raw_path) = req.query.get("path") else {
                write_json_response(
                    &mut stream,
                    400,
                    json!({ "ok": false, "error": "缺少查询参数 ?path=<目标网盘文件完整路径>" }),
                )
                .await;
                return Ok(());
            };
            let clean_file_path = match validate_scoped_bridge_path(raw_path, &cfg) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let Some((parent_dir, raw_name)) = clean_file_path.rsplit_once('/') else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "文件路径无效" }))
                    .await;
                return Ok(());
            };
            let safe_name = crate::cloud_export::sanitize_cross_cloud_name(raw_name);
            let final_parent = if parent_dir.is_empty() { "/" } else { parent_dir };
            let final_full_path = join_cloud_path(final_parent, &safe_name);
            let expected_size = req.content_length;

            let (client, base_url, token, resolved_px) = match runtime_ctx.get_cached_api_ctx().await {
                Ok(c) => c,
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                    return Ok(());
                }
            };
            let effective_proxy = resolved_px.effective_proxy;

            if let Err(error) = ensure_cloud_dir_recursive(&client, &base_url, &token, final_parent).await {
                write_json_response(&mut stream, 409, json!({"ok":false,"error":error})).await;
                return Ok(());
            }

            // PC-BUG-023: 检测目标目录是否已存在同名文件（尤其是 Google Drive 允许同目录多份同名文件，
            // 直接 PUT /api/fs/put 会产生重复副本并触发后续大小校验 500）。
            // 对可变文件（非内容寻址 `.blob`）强制 refresh=true 穿透缓存，若已存在旧副本则采用
            // 「唯一临时名流式上传 → 清理全部同名旧副本 → 原子重命名」的零损覆盖协议！
            let force_check_refresh = !safe_name.ends_with(".blob");
            let has_existing_target = list_directory(
                &client,
                &base_url,
                &token,
                final_parent,
                force_check_refresh,
            )
            .await
            .map(|res| res.items.iter().any(|e| !e.is_dir && e.name == safe_name))
            .unwrap_or(false);

            let stage_name = if has_existing_target {
                let ts_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                Some(format!(
                    "__purecloud_stage_{}_{}_{}",
                    ts_ms,
                    rand::random::<u32>(),
                    safe_name
                ))
            } else {
                None
            };
            let upload_target_path = match &stage_name {
                Some(sn) => join_cloud_path(final_parent, sn),
                None => final_full_path.clone(),
            };

            // 将底层 TcpStream 拆分为 OwnedReadHalf 与 OwnedWriteHalf，零内存堆积（256KB 环形块）直接流式转发给 OpenList /api/fs/put
            let (read_half, mut write_half) = stream.into_split();
            let upload_client = runtime_ctx.upload_client.clone();
            let upload_res: Result<(), String> = async {
                let encoded_dest = format!("/{}", encode_cloud_path_for_url(&upload_target_path));
                let put_url = format!("{base_url}/api/fs/put");

                let req_builder = upload_client
                    .put(&put_url)
                    .header("Authorization", &token)
                    .header("File-Path", encoded_dest)
                    .header("Content-Type", "application/octet-stream")
                    .header("Content-Length", expected_size)
                    .header("As-Task", "false");

                let resp = if expected_size == 0 {
                    req_builder.body(Vec::<u8>::new()).send().await
                } else {
                    let bounded_reader =
                        build_bounded_upload_reader(prefetched, read_half, expected_size);
                    let body_stream = reqwest::Body::wrap_stream(
                        tokio_util::io::ReaderStream::with_capacity(
                            bounded_reader,
                            STREAM_UPLOAD_CHUNK_BYTES,
                        ),
                    );
                    req_builder.body(body_stream).send().await
                }
                .map_err(|e| format!("流式转发上传失败: {e}"))?;

                let body_val: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("解析上传响应失败: {e}"))?;
                let code = body_val.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code != 200 {
                    let msg = body_val
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("上传被存储服务端拒绝");
                    return Err(format!("上传失败 ({code}): {msg}"));
                }
                Ok(())
            }
            .await;

            if let Err(e) = upload_res {
                if let Some(ref sn) = stage_name {
                    let _ = remove_all_existing_copies(
                        &client,
                        &base_url,
                        &token,
                        final_parent,
                        sn,
                        effective_proxy.as_deref(),
                    )
                    .await;
                }
                write_json_response(&mut write_half, 500, json!({ "ok": false, "error": e })).await;
                return Ok(());
            }

            if let Some(ref sn) = stage_name {
                // 新数据已安全落盘于临时文件：先清空全部历史同名旧副本（含 Google Drive 遗留重名副本），再原子改名切换
                remove_all_existing_copies(
                    &client,
                    &base_url,
                    &token,
                    final_parent,
                    &safe_name,
                    effective_proxy.as_deref(),
                )
                .await;
                if let Err(e) =
                    rename_entry(&client, &base_url, &token, &upload_target_path, &safe_name).await
                {
                    let _ = remove_all_existing_copies(
                        &client,
                        &base_url,
                        &token,
                        final_parent,
                        sn,
                        effective_proxy.as_deref(),
                    )
                    .await;
                    write_json_response(
                        &mut write_half,
                        500,
                        json!({ "ok": false, "error": format!("覆盖重命名失败: {e}") }),
                    )
                    .await;
                    return Ok(());
                }
            }

            // 穿透失效 MediaGateway 旧缓存并强制刷新父目录
            runtime_ctx.invalidate_gateway_path(&final_full_path).await;
            let _ = list_directory(&client, &base_url, &token, final_parent, true).await;

            let mut meta_res =
                query_openlist_file_meta(&client, &base_url, &token, &final_full_path).await;
            if match &meta_res {
                Ok((sz, _, _)) => *sz != expected_size,
                Err(_) => true,
            } {
                tokio::time::sleep(Duration::from_millis(180)).await;
                let _ = list_directory(&client, &base_url, &token, final_parent, true).await;
                meta_res =
                    query_openlist_file_meta(&client, &base_url, &token, &final_full_path).await;
            }

            match meta_res {
                Ok((remote_size, sign, modified)) => {
                    if remote_size != expected_size {
                        write_json_response(
                            &mut write_half,
                            500,
                            json!({
                                "ok": false,
                                "error": format!("远端文件大小强校验失败：远端 {remote_size} B != 预期 {expected_size} B")
                            }),
                        )
                        .await;
                        return Ok(());
                    }
                    sync_hub.bump_for_path_or_app(
                        req.query.get("app").map(|s| s.as_str()),
                        &final_full_path,
                        &cfg,
                    );
                    let direct_url =
                        build_openlist_direct_stream_url(&base_url, &final_full_path, &sign);
                    write_json_response(
                        &mut write_half,
                        200,
                        json!({
                            "ok": true,
                            "verified": true,
                            "full_path": final_full_path,
                            "size": remote_size,
                            "modified": modified,
                            "stream_url": direct_url
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    write_json_response(&mut write_half, 500, json!({ "ok": false, "error": e }))
                        .await;
                }
            }
        }

        ("GET", "/v1/fs/stream-url") => {
            let Some(raw_path) = req.query.get("path") else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "缺少 ?path 参数" }))
                    .await;
                return Ok(());
            };
            let clean_path = match validate_readonly_bridge_path(raw_path, false) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let (client, base_url, token, _) = match runtime_ctx.get_cached_api_ctx().await {
                Ok(c) => c,
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                    return Ok(());
                }
            };
            match query_openlist_file_meta(&client, &base_url, &token, &clean_path).await {
                Ok((size, sign, modified)) => {
                    let stream_url = build_openlist_direct_stream_url(&base_url, &clean_path, &sign);
                    let bridge_origin =
                        resolve_bridge_http_origin(&req.headers, bridge_port, cfg.allow_lan);
                    let bridge_range_url = format!(
                        "{bridge_origin}/v1/fs/file?path={}&token={}",
                        percent_encode_component(&clean_path),
                        percent_encode_component(&cfg.bridge_token)
                    );
                    write_json_response(
                        &mut stream,
                        200,
                        json!({
                            "ok": true,
                            "path": clean_path,
                            "size": size,
                            "modified": modified,
                            "supports_http_range": true,
                            "stream_url": stream_url,
                            "bridge_stream_url": bridge_range_url
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 404, json!({ "ok": false, "error": e })).await;
                }
            }
        }

        ("GET", "/v1/fs/file") | ("HEAD", "/v1/fs/file") => {
            let Some(raw_path) = req.query.get("path") else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "缺少 ?path 参数" }))
                    .await;
                return Ok(());
            };
            let clean_path = match validate_readonly_bridge_path(raw_path, false) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let force_refresh = req
                .query
                .get("refresh")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);

            let (meta_client, base_url, token, resolved_proxy) =
                match runtime_ctx.get_cached_api_ctx().await {
                    Ok(ctx) => ctx,
                    Err(e) => {
                        write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                            .await;
                        return Ok(());
                    }
                };

            // 支持 ?refresh=1 强制穿透缓存（用于同步清单被覆盖后读取最新内容）
            if force_refresh {
                runtime_ctx.invalidate_gateway_path(&clean_path).await;
                if let Some((parent, name)) = clean_path.rsplit_once('/') {
                    let p_dir = if parent.is_empty() { "/" } else { parent };
                    if req.method == "GET" && name.ends_with("_manifest.json") {
                        if let Ok(Some(latest_bytes)) =
                            crate::gdrive_direct::try_read_latest_gdrive_manifest_if_duplicated(
                                &meta_client,
                                &base_url,
                                &token,
                                resolved_proxy.effective_proxy.as_deref(),
                                p_dir,
                                name,
                            )
                            .await
                        {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nConnection: close\r\n\r\n",
                                latest_bytes.len()
                            );
                            if stream.write_all(hdr.as_bytes()).await.is_ok() {
                                let _ = stream.write_all(&latest_bytes).await;
                            }
                            let _ = stream.shutdown().await;
                            return Ok(());
                        }
                    }
                    let _ = list_directory(&meta_client, &base_url, &token, p_dir, true).await;
                }
            }

            let (total_size, sign, _) =
                match query_openlist_file_meta(&meta_client, &base_url, &token, &clean_path).await {
                    Ok(m) => m,
                    Err(e) => {
                        write_json_response(&mut stream, 404, json!({ "ok": false, "error": e }))
                            .await;
                        return Ok(());
                    }
                };

            let dl_url = build_openlist_direct_stream_url(&base_url, &clean_path, &sign);
            let range_val = req.headers.get("range").map(|s| s.as_str());

            let upstream_resp = match send_upstream_file_stream_pooled(
                &runtime_ctx,
                &req.method,
                &dl_url,
                range_val,
                &resolved_proxy,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        500,
                        json!({ "ok": false, "error": format!("读取上游流媒体失败: {e}") }),
                    )
                    .await;
                    return Ok(());
                }
            };

            // 若 HEAD 请求被个别外网签名源返回 405 Method Not Allowed，直接用已查明的元数据大小响应 200
            if req.method == "HEAD" && upstream_resp.status().as_u16() == 405 {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nContent-Length: {total_size}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.shutdown().await;
                return Ok(());
            }

            let status = upstream_resp.status();
            let status_code = status.as_u16();
            let reason = status.canonical_reason().unwrap_or("OK");
            let content_type = upstream_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let content_len_hdr = upstream_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    if status_code == 200 {
                        total_size.to_string()
                    } else {
                        String::new()
                    }
                });
            let content_range_hdr = upstream_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            let mut resp_hdr = format!(
                "HTTP/1.1 {status_code} {reason}\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nConnection: close\r\n"
            );
            if !content_len_hdr.is_empty() {
                resp_hdr.push_str(&format!("Content-Length: {content_len_hdr}\r\n"));
            }
            if let Some(cr) = content_range_hdr {
                resp_hdr.push_str(&format!("Content-Range: {cr}\r\n"));
            }
            resp_hdr.push_str("\r\n");

            if stream.write_all(resp_hdr.as_bytes()).await.is_err() {
                return Ok(());
            }

            if req.method != "HEAD" {
                let mut byte_stream = upstream_resp.bytes_stream();
                while let Some(Ok(chunk)) = byte_stream.next().await {
                    if stream.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
            }
            let _ = stream.shutdown().await;
        }

        ("POST", "/v1/fs/mkdir") => {
            let body_bytes = match read_small_http_body(
                &mut stream,
                prefetched,
                req.content_length,
                MAX_CONTROL_JSON_BODY_BYTES,
            )
            .await
            {
                Ok(b) => b,
                Err(e) => {
                    write_json_response(&mut stream, 400, json!({ "ok": false, "error": e })).await;
                    return Ok(());
                }
            };
            let body_json: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
            let raw_path = body_json
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let clean_path = match validate_scoped_bridge_path(raw_path, &cfg) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let (client, base_url, token, _) = match runtime_ctx.get_cached_api_ctx().await {
                Ok(c) => c,
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                        .await;
                    return Ok(());
                }
            };
            match ensure_cloud_dir_recursive(&client, &base_url, &token, &clean_path).await {
                Ok(()) => {
                    sync_hub.bump_for_path_or_app(
                        req.query.get("app").map(|s| s.as_str()),
                        &clean_path,
                        &cfg,
                    );
                    write_json_response(&mut stream, 200, json!({ "ok": true, "path": clean_path }))
                        .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e })).await;
                }
            }
        }

        ("POST", "/v1/fs/move") => {
            let body_bytes = match read_small_http_body(
                &mut stream,
                prefetched,
                req.content_length,
                MAX_CONTROL_JSON_BODY_BYTES,
            )
            .await
            {
                Ok(b) => b,
                Err(e) => {
                    write_json_response(&mut stream, 400, json!({ "ok": false, "error": e })).await;
                    return Ok(());
                }
            };
            let body_json: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
            // 同时兼容 {"src_path", "dst_path"} 与 {"from", "to"}
            let raw_src = body_json
                .get("src_path")
                .or_else(|| body_json.get("from"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let raw_dst = body_json
                .get("dst_path")
                .or_else(|| body_json.get("to"))
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let clean_src = match validate_scoped_bridge_path(raw_src, &cfg) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            let clean_dst = match validate_scoped_bridge_path(raw_dst, &cfg) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };

            if is_protected_bound_root(&clean_src, &cfg) {
                write_json_response(
                    &mut stream,
                    403,
                    json!({ "ok": false, "error": "禁止直接移动绑定的根同步目录" }),
                )
                .await;
                return Ok(());
            }

            let Some((src_parent, src_name)) = clean_src.rsplit_once('/') else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "源路径无效" }))
                    .await;
                return Ok(());
            };
            let Some((dst_parent, dst_name_raw)) = clean_dst.rsplit_once('/') else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "目标路径无效" }))
                    .await;
                return Ok(());
            };
            let safe_dst_name = crate::cloud_export::sanitize_cross_cloud_name(dst_name_raw);

            let (client, base_url, token, resolved_px) =
                match runtime_ctx.get_cached_api_ctx().await {
                    Ok(c) => c,
                    Err(e) => {
                        write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                            .await;
                        return Ok(());
                    }
                };
            let effective_proxy = resolved_px.effective_proxy;

            let sp = if src_parent.is_empty() { "/" } else { src_parent };
            let dp = if dst_parent.is_empty() { "/" } else { dst_parent };
            let final_dst = join_cloud_path(dp, &safe_dst_name);

            let result = if sp == dp {
                if src_name == safe_dst_name {
                    Ok(())
                } else {
                    // PC-BUG-023: 先检测并清理目标同名旧副本再重命名，避免 Google Drive 静默生成同名重复文件
                    let dst_exists = list_directory(&client, &base_url, &token, dp, true)
                        .await
                        .map(|res| res.items.iter().any(|e| e.name == safe_dst_name))
                        .unwrap_or(false);
                    if dst_exists {
                        remove_all_existing_copies(
                            &client,
                            &base_url,
                            &token,
                            dp,
                            &safe_dst_name,
                            effective_proxy.as_deref(),
                        )
                        .await;
                    }
                    match rename_entry(&client, &base_url, &token, &clean_src, &safe_dst_name).await
                    {
                        Ok(()) => Ok(()),
                        Err(_) => {
                            remove_all_existing_copies(
                                &client,
                                &base_url,
                                &token,
                                dp,
                                &safe_dst_name,
                                effective_proxy.as_deref(),
                            )
                            .await;
                            rename_entry(&client, &base_url, &token, &clean_src, &safe_dst_name)
                                .await
                        }
                    }
                }
            } else {
                if let Err(error) = ensure_cloud_dir_recursive(&client, &base_url, &token, dp).await {
                    write_json_response(&mut stream, 409, json!({"ok":false,"error":error})).await;
                    return Ok(());
                }
                let dst_exists = list_directory(&client, &base_url, &token, dp, true)
                    .await
                    .map(|res| res.items.iter().any(|e| e.name == safe_dst_name))
                    .unwrap_or(false);
                if dst_exists {
                    remove_all_existing_copies(
                        &client,
                        &base_url,
                        &token,
                        dp,
                        &safe_dst_name,
                        effective_proxy.as_deref(),
                    )
                    .await;
                }
                let move_resp = client
                    .post(format!("{base_url}/api/fs/move"))
                    .header("Authorization", &token)
                    .json(&json!({
                        "src_dir": sp,
                        "dst_dir": dp,
                        "names": [src_name]
                    }))
                    .send()
                    .await
                    .map_err(|e| format!("移动请求失败: {e}"));

                match move_resp {
                    Ok(r) => {
                        let b: Value = r.json().await.unwrap_or_else(|_| json!({}));
                        if b.get("code").and_then(|v| v.as_i64()) != Some(200) {
                            Err(format!(
                                "移动失败: {}",
                                b.get("message").and_then(|v| v.as_str()).unwrap_or("未知错误")
                            ))
                        } else if safe_dst_name != src_name {
                            let moved_path = join_cloud_path(dp, src_name);
                            match rename_entry(
                                &client,
                                &base_url,
                                &token,
                                &moved_path,
                                &safe_dst_name,
                            )
                            .await
                            {
                                Ok(()) => Ok(()),
                                Err(_) => {
                                    remove_all_existing_copies(
                                        &client,
                                        &base_url,
                                        &token,
                                        dp,
                                        &safe_dst_name,
                                        effective_proxy.as_deref(),
                                    )
                                    .await;
                                    rename_entry(
                                        &client,
                                        &base_url,
                                        &token,
                                        &moved_path,
                                        &safe_dst_name,
                                    )
                                    .await
                                }
                            }
                        } else {
                            Ok(())
                        }
                    }
                    Err(e) => Err(e),
                }
            };

            match result {
                Ok(()) => {
                    runtime_ctx.invalidate_gateway_path(&clean_src).await;
                    runtime_ctx.invalidate_gateway_path(&final_dst).await;
                    let _ = list_directory(&client, &base_url, &token, dp, true).await;
                    if sp != dp {
                        let _ = list_directory(&client, &base_url, &token, sp, true).await;
                    }
                    sync_hub.bump_for_path_or_app(
                        req.query.get("app").map(|s| s.as_str()),
                        &final_dst,
                        &cfg,
                    );
                    write_json_response(
                        &mut stream,
                        200,
                        json!({ "ok": true, "dst_path": final_dst }),
                    )
                    .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e })).await;
                }
            }
        }

        ("POST", "/v1/fs/delete") | ("DELETE", "/v1/fs/file") => {
            let raw_path = if req.method == "DELETE" {
                req.query.get("path").cloned().unwrap_or_default()
            } else {
                let body_bytes = match read_small_http_body(
                    &mut stream,
                    prefetched,
                    req.content_length,
                    MAX_CONTROL_JSON_BODY_BYTES,
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        write_json_response(&mut stream, 400, json!({ "ok": false, "error": e }))
                            .await;
                        return Ok(());
                    }
                };
                let body_json: Value =
                    serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
                body_json
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let clean_path = match validate_scoped_bridge_path(&raw_path, &cfg) {
                Ok(p) => p,
                Err(msg) => {
                    write_json_response(&mut stream, 403, json!({ "ok": false, "error": msg }))
                        .await;
                    return Ok(());
                }
            };
            if is_protected_bound_root(&clean_path, &cfg) {
                write_json_response(
                    &mut stream,
                    403,
                    json!({ "ok": false, "error": "安全保护：不允许直接删除绑定的根目录" }),
                )
                .await;
                return Ok(());
            }
            let Some((parent, name)) = clean_path.rsplit_once('/') else {
                write_json_response(&mut stream, 400, json!({ "ok": false, "error": "路径无效" }))
                    .await;
                return Ok(());
            };
            let p_dir = if parent.is_empty() { "/" } else { parent };

            let (client, base_url, token, resolved_px) =
                match runtime_ctx.get_cached_api_ctx().await {
                    Ok(c) => c,
                    Err(e) => {
                        write_json_response(&mut stream, 500, json!({ "ok": false, "error": e }))
                            .await;
                        return Ok(());
                    }
                };
            match remove_entries_with_proxy(
                &client,
                &base_url,
                &token,
                p_dir,
                vec![name.to_string()],
                resolved_px.effective_proxy.as_deref(),
            )
            .await
            {
                Ok(()) => {
                    runtime_ctx.invalidate_gateway_path(&clean_path).await;
                    sync_hub.bump_for_path_or_app(
                        req.query.get("app").map(|s| s.as_str()),
                        &clean_path,
                        &cfg,
                    );
                    write_json_response(&mut stream, 200, json!({ "ok": true, "deleted": clean_path }))
                        .await;
                }
                Err(e) => {
                    write_json_response(&mut stream, 500, json!({ "ok": false, "error": e })).await;
                }
            }
        }

        _ => {
            write_json_response(
                &mut stream,
                404,
                json!({
                    "ok": false,
                    "error": format!("未知的桥接路由: {} {}", req.method, req.route_path)
                }),
            )
            .await;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn test_lan_ip_skips_tun_proxy_benchmark_range() {
        use std::net::Ipv4Addr;
        let tun = Ipv4Addr::new(198, 18, 0, 1);
        assert!(!is_usable_lan_ipv4(tun));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(100, 97, 32, 24)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 1, 2)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 200, 232, 106)));

        let adapters = vec![
            ("未知适配器 NexGen".to_string(), tun),
            ("未知适配器 Tailscale".to_string(), Ipv4Addr::new(100, 97, 32, 24)),
            ("以太网适配器 vEthernet (WSL)".to_string(), Ipv4Addr::new(172, 22, 0, 1)),
            ("无线局域网适配器 WLAN 2".to_string(), Ipv4Addr::new(10, 200, 232, 106)),
        ];
        assert_eq!(
            pick_lan_ipv4(Some(tun), &adapters),
            Some(Ipv4Addr::new(10, 200, 232, 106))
        );
        assert_eq!(
            pick_lan_ipv4(Some(Ipv4Addr::new(192, 168, 1, 8)), &adapters),
            Some(Ipv4Addr::new(192, 168, 1, 8))
        );
        assert_eq!(sanitize_cached_lan_ip(Some("198.18.0.1".into())), None);
        assert_eq!(
            sanitize_cached_lan_ip(Some("192.168.31.88".into())),
            Some("192.168.31.88".to_string())
        );
    }

    #[test]
    fn test_scoped_bridge_path_sandbox_and_pureseries_whitelist() {
        let mut cfg = CompanionBridgeConfig::default();
        cfg.sync_root = "/quark/CustomSync".to_string();
        cfg.pureview_root = "/quark/CustomSync/PureView".to_string();
        cfg.pureread_root = "/quark/CustomSync/PureRead".to_string();
        cfg.purenote_root = "/quark/CustomSync/PureNote".to_string();
        cfg.notes_root = "/quark/RecordingVault".to_string();
        cfg.media_root = "/aliyun/RecordingMedia".to_string();

        // 标准带空格 `/<mount>/Pure Series` 跨 Google Drive / 夸克 / 阿里等多网盘始终放行
        assert_eq!(
            validate_scoped_bridge_path("/gdrive/Pure Series", &cfg).unwrap(),
            "/gdrive/Pure Series"
        );
        assert_eq!(
            validate_scoped_bridge_path("/gdrive/Pure Series/PureView/state/pureview_state.json", &cfg).unwrap(),
            "/gdrive/Pure Series/PureView/state/pureview_state.json"
        );
        assert_eq!(
            validate_scoped_bridge_path("/quark/Pure Series/PureRead/manifest.json", &cfg).unwrap(),
            "/quark/Pure Series/PureRead/manifest.json"
        );
        assert_eq!(
            validate_scoped_bridge_path("/aliyun/Pure Series/PureNote/objects/a1.blob", &cfg).unwrap(),
            "/aliyun/Pure Series/PureNote/objects/a1.blob"
        );

        // 同时向后兼容无空格 `/<mount>/PureSeries`
        assert_eq!(
            validate_scoped_bridge_path("/gdrive/PureSeries/PureNote/vault.blob", &cfg).unwrap(),
            "/gdrive/PureSeries/PureNote/vault.blob"
        );
        assert_eq!(
            validate_scoped_bridge_path("/quark/PureSeries/PureView/thumbs/1.jpg", &cfg).unwrap(),
            "/quark/PureSeries/PureView/thumbs/1.jpg"
        );

        // 允许用户绑定的自定义根路径及兼容旧路径
        assert_eq!(
            validate_scoped_bridge_path("/quark/CustomSync/PureRead/book_1/meta.json", &cfg)
                .unwrap(),
            "/quark/CustomSync/PureRead/book_1/meta.json"
        );
        assert_eq!(
            validate_scoped_bridge_path("/quark/RecordingVault/2026/note.md", &cfg).unwrap(),
            "/quark/RecordingVault/2026/note.md"
        );
        assert_eq!(
            validate_scoped_bridge_path("/aliyun/RecordingMedia/bbc_01.mp4", &cfg).unwrap(),
            "/aliyun/RecordingMedia/bbc_01.mp4"
        );

        // 拦截 .. 路径穿越与同名前缀欺骗（含带空格与无空格欺骗）
        assert!(validate_scoped_bridge_path("/gdrive/Pure Series/../MyDocs/a.pdf", &cfg).is_err());
        assert!(validate_scoped_bridge_path("/gdrive/Pure Series Secret/a.md", &cfg).is_err());
        assert!(validate_scoped_bridge_path("/gdrive/PureSeriesSecret/a.md", &cfg).is_err());
        assert!(validate_scoped_bridge_path("/quark/RecordingVaultSecret/a.md", &cfg).is_err());
        // 拦截未授权的其他网盘私有目录与根目录
        assert!(validate_scoped_bridge_path("/gdrive/MyDocs/secret.pdf", &cfg).is_err());
        assert!(validate_scoped_bridge_path("/", &cfg).is_err());

        // 保护顶层 Pure Series 与三端程序根目录不被整根误删，但允许删除其下具体文件
        assert!(is_protected_bound_root("/gdrive/Pure Series", &cfg));
        assert!(is_protected_bound_root("/quark/Pure Series/PureNote", &cfg));
        assert!(!is_protected_bound_root(
            "/quark/Pure Series/PureNote/_recording_sync_manifest.json",
            &cfg
        ));

        // 只读浏览与流读取允许跨网盘自由自选，但依然拦截 .. 与空字节
        assert_eq!(validate_readonly_bridge_path("/", true).unwrap(), "/");
        assert!(validate_readonly_bridge_path("/", false).is_err());
        assert_eq!(
            validate_readonly_bridge_path("/gdrive/Pure Series/PureView/视频/lesson 01.mp4", false).unwrap(),
            "/gdrive/Pure Series/PureView/视频/lesson 01.mp4"
        );
        assert!(validate_readonly_bridge_path("/quark/../etc/passwd", true).is_err());
    }

    #[test]
    fn test_bridge_config_migration_and_unified_uri_generation() {
        let tmp = std::env::temp_dir().join(format!("cg_bridge_test_{}.json", rand::random::<u32>()));
        // 1) 模拟旧版 v1 companion_bridge.json
        let legacy_v1_json = r#"{
            "enabled": true,
            "port": 5245,
            "allow_lan": false,
            "bridge_token": "cgb_legacytoken1234567890abcdefghijkl",
            "notes_root": "/quark/RecordingVault",
            "media_root": "/quark/RecordingMedia"
        }"#;
        std::fs::write(&tmp, legacy_v1_json).expect("write v1 config");

        let migrated_v1 = CompanionBridgeConfig::load_or_create(&tmp);
        assert!(!migrated_v1.allow_lan);
        assert_eq!(migrated_v1.bridge_token, "cgb_legacytoken1234567890abcdefghijkl");
        assert_eq!(migrated_v1.sync_root, "/gdrive/Pure Series");
        assert_eq!(migrated_v1.pureview_root, "/gdrive/Pure Series/PureView");
        assert_eq!(migrated_v1.pureread_root, "/gdrive/Pure Series/PureRead");
        assert_eq!(migrated_v1.purenote_root, "/gdrive/Pure Series/PureNote");
        assert_eq!(migrated_v1.notes_root, "/gdrive/Pure Series/PureNote");

        // 2) 模拟上一轮 v2 无空格 `/gdrive/PureSeries` 配置，验证自动平滑迁移为带空格 `/gdrive/Pure Series`
        let legacy_v2_json = r#"{
            "enabled": true,
            "port": 5245,
            "allow_lan": true,
            "bridge_token": "cgb_v2token1234567890abcdefghijklmnop",
            "sync_root": "/gdrive/PureSeries",
            "pureview_root": "/gdrive/PureSeries/PureView",
            "pureread_root": "/gdrive/PureSeries/PureRead",
            "purenote_root": "/gdrive/PureSeries/PureNote",
            "notes_root": "/gdrive/PureSeries/PureNote",
            "media_root": "/gdrive/PureSeries/PureView",
            "schema_version": 2
        }"#;
        std::fs::write(&tmp, legacy_v2_json).expect("write v2 config");

        let migrated = CompanionBridgeConfig::load_or_create(&tmp);
        assert_eq!(migrated.schema_version, 3);
        assert_eq!(migrated.sync_root, "/gdrive/Pure Series");
        assert_eq!(migrated.pureview_root, "/gdrive/Pure Series/PureView");
        assert_eq!(migrated.pureread_root, "/gdrive/Pure Series/PureRead");
        assert_eq!(migrated.purenote_root, "/gdrive/Pure Series/PureNote");
        assert_eq!(migrated.notes_root, "/gdrive/Pure Series/PureNote");
        assert_eq!(migrated.media_root, "/gdrive/Pure Series/PureView");

        let uri = build_unified_cgbridge_uri(
            "http://192.168.31.88:5245",
            "http://127.0.0.1:5245",
            Some("http://192.168.31.88:5245"),
            Some("http://100.88.1.2:5245"),
            "http://192.168.31.88:5244",
            &migrated,
        );
        assert!(uri.starts_with("cgbridge://connect?"));
        assert!(uri.contains("sync_root=%2Fgdrive%2FPure%20Series"));
        let (_, query_str) = uri.split_once('?').unwrap();
        let params = parse_query_map(query_str);
        assert_eq!(params.get("endpoint").unwrap(), "http://192.168.31.88:5245");
        assert_eq!(
            params.get("token").unwrap(),
            "cgb_v2token1234567890abcdefghijklmnop"
        );
        assert_eq!(
            params.get("lan_endpoint").unwrap(),
            "http://192.168.31.88:5245"
        );
        assert_eq!(params.get("ts_endpoint").unwrap(), "http://100.88.1.2:5245");
        assert_eq!(
            params.get("local_endpoint").unwrap(),
            "http://127.0.0.1:5245"
        );
        assert_eq!(params.get("sync_root").unwrap(), "/gdrive/Pure Series");
        assert_eq!(
            params.get("pureview_root").unwrap(),
            "/gdrive/Pure Series/PureView"
        );
        assert_eq!(
            params.get("pureread_root").unwrap(),
            "/gdrive/Pure Series/PureRead"
        );
        assert_eq!(
            params.get("purenote_root").unwrap(),
            "/gdrive/Pure Series/PureNote"
        );
        assert_eq!(
            params.get("notes_root").unwrap(),
            "/gdrive/Pure Series/PureNote"
        );

        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test]
    async fn test_streaming_upload_header_parse_with_spaced_pure_series_paths() {
        let (mut client_io, mut server_io) = tokio::io::duplex(64 * 1024);
        let declared_size: u64 = 512 * 1024 * 1024;
        // 验证 `%20` 编码与 `+` 编码均可精确还原为带空格的 `/gdrive/Pure Series/...`
        let req_head = format!(
            "PUT /v1/fs/file?path=%2Fgdrive%2FPure%20Series%2FPureRead%2Fbig+book.pdf&app=pureread HTTP/1.1\r\nHost: 127.0.0.1:5245\r\nAuthorization: Bearer cgb_test\r\nContent-Length: {declared_size}\r\n\r\nHELLO_STREAM_PREFIX"
        );
        client_io.write_all(req_head.as_bytes()).await.unwrap();

        let (parsed, prefetched) = read_http_request_head(&mut server_io).await.unwrap();
        assert_eq!(parsed.method, "PUT");
        assert_eq!(parsed.route_path, "/v1/fs/file");
        assert_eq!(
            parsed.query.get("path").map(|s| s.as_str()),
            Some("/gdrive/Pure Series/PureRead/big book.pdf")
        );
        assert_eq!(
            encode_cloud_path_for_url(parsed.query.get("path").unwrap()),
            "gdrive/Pure%20Series/PureRead/big%20book.pdf"
        );
        assert_eq!(parsed.query.get("app").map(|s| s.as_str()), Some("pureread"));
        assert_eq!(parsed.content_length, declared_size);
        assert_eq!(&prefetched[..], b"HELLO_STREAM_PREFIX");

        client_io.write_all(b"_TAIL_PART_EXTRA_NOISE").await.unwrap();
        let mut bounded = build_bounded_upload_reader(prefetched, &mut server_io, 29);
        let mut collected = Vec::new();
        bounded.read_to_end(&mut collected).await.unwrap();
        assert_eq!(&collected[..], b"HELLO_STREAM_PREFIX_TAIL_PART");
    }

    #[tokio::test]
    async fn test_sync_hub_watch_instant_wakeup_and_spaced_path_inference() {
        let hub = Arc::new(SyncHub::new());
        let cfg = CompanionBridgeConfig::default();

        assert_eq!(
            infer_app_from_cloud_path("/gdrive/Pure Series/PureView/state/pureview_state.json", &cfg),
            Some("pureview")
        );
        assert_eq!(
            infer_app_from_cloud_path("/quark/Pure Series/PureRead/manifest.json", &cfg),
            Some("pureread")
        );
        assert_eq!(
            infer_app_from_cloud_path("/aliyun/Pure Series/PureNote/_recording_sync_manifest.json", &cfg),
            Some("purenote")
        );

        let t0 = Instant::now();
        let (app, changed, rev, _) = hub.watch("purenote", 0, 5000).await.unwrap();
        assert_eq!(app, "purenote");
        assert!(changed);
        assert_eq!(rev, 1);
        assert!(t0.elapsed() < Duration::from_millis(50));

        let hub_waiter = hub.clone();
        let waiter = tokio::spawn(async move {
            let started = Instant::now();
            let res = hub_waiter.watch("pureread", 1, 10_000).await.unwrap();
            (res, started.elapsed())
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        hub.bump_for_path_or_app(None, "/gdrive/Pure Series/PureRead/manifest.json", &cfg);

        let ((w_app, w_changed, w_rev, _), elapsed) = waiter.await.unwrap();
        assert_eq!(w_app, "pureread");
        assert!(w_changed);
        assert_eq!(w_rev, 2);
        assert!(elapsed < Duration::from_millis(250));
        assert_eq!(hub.revisions_snapshot().pureview, 1);
    }


    #[tokio::test]
    async fn test_pc_bug_022_single_root_fresh_read_and_fail_closed() {
        use std::sync::Mutex as StdMutex;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let trace = Arc::new(StdMutex::new(Vec::new()));
        let log = trace.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (req, prefix) = read_http_request_head(&mut socket).await.unwrap();
                assert_eq!(req.method, "POST");
                let bytes = read_small_http_body(&mut socket, prefix, req.content_length, 4096)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let path = body["path"].as_str().unwrap().to_string();
                let mkdir = req.route_path == "/api/fs/mkdir";
                assert!(mkdir || req.route_path == "/api/fs/list");
                let fresh = body["refresh"] == true;
                let (status, data) = if mkdir {
                    (200, json!({"code":200,"message":"ok"}))
                } else if path == "/offline" {
                    (503, json!({"code":503,"message":"offline"}))
                } else {
                    let entry = json!({"name":"Pure Series","is_dir":true,"size":0});
                    let rows =
                        match path.as_str() {
                            "/duplicate" => vec![entry.clone(), entry],
                            "/drive" if fresh => vec![entry],
                            "/delayed"
                                if log.lock().unwrap().iter().any(
                                    |(_, p, _, _): &(bool, String, bool, u16)| p == "/delayed",
                                ) =>
                            {
                                vec![entry]
                            }
                            "/race"
                                if log.lock().unwrap().iter().any(
                                    |(_, p, _, _): &(bool, String, bool, u16)| p == "/race/Pure Series",
                                ) =>
                            {
                                vec![entry]
                            }
                            _ => vec![],
                        };
                    (
                        200,
                        json!({"code":200,"data":{"total":rows.len(),"content":rows}}),
                    )
                };
                log.lock().unwrap().push((mkdir, path, fresh, status));
                let raw = data.to_string();
                let response = format!(
                    "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                    raw.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let check = |p| ensure_cloud_dir_recursive(&client, &url, "test", p);
        let cached = check("/drive/Pure Series").await;
        let delayed = check("/delayed/Pure Series").await;
        let failed = check("/offline/Pure Series").await;
        let duplicate = check("/duplicate/Pure Series").await;
        let (a, b) = tokio::join!(check("/race/Pure Series"), check("/race/Pure Series"));
        server.abort();
        let rows = trace.lock().unwrap();
        assert!(rows.iter().any(|(_, p, _, s)| p == "/offline" && *s == 503));
        assert!(rows.iter().any(|(_, p, _, s)| p == "/drive" && *s == 200));
        let creates: Vec<_> = rows.iter().filter(|r| r.0).map(|r| r.1.as_str()).collect();
        assert_eq!(creates, ["/race/Pure Series"], "unexpected writes {rows:?}");
        assert!(rows.iter().all(|(mkdir, _, refresh, _)| *mkdir || *refresh));
        assert!(delayed.is_ok());
        assert_eq!(
            rows.iter().filter(|(_, p, _, _)| p == "/delayed").count(),
            2
        );
        assert!(failed.is_err() && duplicate.is_err());
        assert!(cached.is_ok() && a.is_ok() && b.is_ok());
    }

    #[tokio::test]
    async fn test_ensure_pure_series_tree_on_mount_creates_all_three_app_folders() {
        use std::collections::HashSet;
        use std::sync::Mutex as StdMutex;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let created_dirs: Arc<StdMutex<HashSet<String>>> = Arc::new(StdMutex::new(HashSet::new()));
        let dirs_ref = created_dirs.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let dirs = dirs_ref.clone();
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

                    let payload = if first_line.contains("/api/fs/mkdir") {
                        if let Some(p) = body_json.get("path").and_then(|v| v.as_str()) {
                            dirs.lock().unwrap().insert(p.to_string());
                        }
                        json!({ "code": 200, "message": "success" })
                    } else if first_line.contains("/api/fs/list") {
                        let req_path = body_json.get("path").and_then(|v| v.as_str()).unwrap_or("/");
                        let guard = dirs.lock().unwrap();
                        let prefix = format!("{}/", req_path.trim_end_matches('/'));
                        let mut content = Vec::new();
                        for d in guard.iter() {
                            if let Some(rest) = d.strip_prefix(&prefix) {
                                if !rest.is_empty() && !rest.contains('/') {
                                    content.push(json!({
                                        "name": rest,
                                        "is_dir": true,
                                        "size": 0
                                    }));
                                }
                            }
                        }
                        json!({
                            "code": 200,
                            "message": "success",
                            "data": { "content": content, "total": content.len() }
                        })
                    } else {
                        json!({ "code": 200 })
                    };

                    let resp_bytes = serde_json::to_vec(&payload).unwrap();
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_bytes.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&resp_bytes).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_url = format!("http://{addr}");

        // 挂载夸克网盘后自动创建 `/quark/Pure Series` 及三个子目录
        let root_created = ensure_pure_series_tree_on_mount(&client, &base_url, "tok", "/quark")
            .await
            .unwrap();
        assert_eq!(root_created, "/quark/Pure Series");

        let snapshot = created_dirs.lock().unwrap().clone();
        assert!(snapshot.contains("/quark/Pure Series"));
        assert!(snapshot.contains("/quark/Pure Series/PureView"));
        assert!(snapshot.contains("/quark/Pure Series/PureRead"));
        assert!(snapshot.contains("/quark/Pure Series/PureNote"));

        // 二次幂等调用不报错，且 `/local` 本机磁盘自动跳过不污染本地根目录
        let second = ensure_pure_series_tree_on_mount(&client, &base_url, "tok", "/quark")
            .await
            .unwrap();
        assert_eq!(second, "/quark/Pure Series");
        let local_skip = ensure_pure_series_tree_on_mount(&client, &base_url, "tok", "/local/C盘")
            .await
            .unwrap();
        assert_eq!(local_skip, "");

        server.abort();
    }

    #[tokio::test]
    async fn test_file_stream_302_redirect_uses_routed_client() {
        // 模拟外网/目标文件服务器（验证 Range 请求头被完整透传并返回 206）
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let target_task = tokio::spawn(async move {
            let (mut sock, _) = target_listener.accept().await.unwrap();
            let (hdr, _) = read_http_request_head(&mut sock).await.unwrap();
            assert_eq!(hdr.headers.get("range").map(|s| s.as_str()), Some("bytes=0-3"));
            let resp = b"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/100\r\nConnection: close\r\n\r\nABCD";
            sock.write_all(resp).await.unwrap();
            let _ = sock.shutdown().await;
        });

        // 模拟本地 OpenList /d/... 返回 302 Redirect
        let ol_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ol_addr = ol_listener.local_addr().unwrap();
        let redirect_target_url = format!("http://{target_addr}/drive/v3/files/mock_id?alt=media");
        let ol_task = tokio::spawn(async move {
            let (mut sock, _) = ol_listener.accept().await.unwrap();
            let _ = read_http_request_head(&mut sock).await.unwrap();
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {redirect_target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        });

        let dummy_proxy = ResolvedProxy {
            mode: crate::config::ProxyMode::Auto,
            effective_proxy: None,
            no_proxy: crate::proxy::MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: Default::default(),
        };

        let local_dl = format!("http://{ol_addr}/d/gdrive/PureSeries/PureView/demo.mp4");
        let resp = send_upstream_file_stream_request(
            "GET",
            &local_dl,
            Some("bytes=0-3"),
            &dummy_proxy,
        )
        .await
        .unwrap();

        assert_eq!(resp.status().as_u16(), 206);
        assert_eq!(
            resp.headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes 0-3/100")
        );
        let body = resp.bytes().await.unwrap();
        assert_eq!(&body[..], b"ABCD");

        let _ = ol_task.await;
        let _ = target_task.await;
    }

    #[test]
    fn test_resolve_bridge_http_origin_lan_and_injection_guard() {
        let mut hdrs = HashMap::new();
        hdrs.insert("host".to_string(), "192.168.31.88:5245".to_string());

        assert_eq!(
            resolve_bridge_http_origin(&hdrs, 5245, false),
            "http://127.0.0.1:5245"
        );
        assert_eq!(
            resolve_bridge_http_origin(&hdrs, 5245, true),
            "http://192.168.31.88:5245"
        );

        hdrs.insert("host".to_string(), "100.90.12.34".to_string());
        assert_eq!(
            resolve_bridge_http_origin(&hdrs, 5245, true),
            "http://100.90.12.34:5245"
        );

        hdrs.insert("host".to_string(), "evil.com/../../?x=1".to_string());
        assert_eq!(
            resolve_bridge_http_origin(&hdrs, 5245, true),
            "http://127.0.0.1:5245"
        );
    }

    #[tokio::test]
    async fn test_sync_hub_persistence_and_higher_since_rev_self_heals_immediately() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "purecloud_synchub_test_{}",
            rand::random::<u64>()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let persist_file = tmp_dir.join("sync_hub_revisions.json");

        {
            let hub1 = SyncHub::with_persist_path(Some(persist_file.clone()));
            assert_eq!(hub1.revisions_snapshot().pureview, 1);
            let (_, r1, _) = hub1.bump("pureview").unwrap();
            let (_, r2, _) = hub1.bump("pureview").unwrap();
            let (_, rr, _) = hub1.bump("pureread").unwrap();
            assert_eq!(r1, 2);
            assert_eq!(r2, 3);
            assert_eq!(rr, 2);
        }

        // 模拟 PureCloud 重启后从磁盘恢复修订号，保证单调递增不归零
        let hub2 = SyncHub::with_persist_path(Some(persist_file.clone()));
        assert_eq!(hub2.revisions_snapshot().pureview, 3);
        assert_eq!(hub2.revisions_snapshot().pureread, 2);
        assert_eq!(hub2.revisions_snapshot().purenote, 1);

        // 关键自愈断言：若客户端持有的旧 since_rev (例如 99) 大于服务端当前 rev (3)，
        // watch 必须在数毫秒内立即返回 changed=true 且 revision=3，绝不能挂起超时 25 秒！
        let start = Instant::now();
        let (app, changed, rev, _) = hub2.watch("pureview", 99, 10_000).await.unwrap();
        assert_eq!(app, "pureview");
        assert!(changed, "since_rev > current_rev must immediately trigger resync");
        assert_eq!(rev, 3);
        assert!(start.elapsed() < Duration::from_millis(200));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_default_bridge_config_is_drive_agnostic_and_sync_root_normalization() {
        let mut fresh = CompanionBridgeConfig::default();
        assert!(fresh.sync_root.is_empty());
        assert!(fresh.pureview_root.is_empty());
        assert!(fresh.pureread_root.is_empty());
        assert!(fresh.purenote_root.is_empty());

        // sanitize 绝不把未选择的空同步目录强行回填成 Google Drive
        fresh.sanitize();
        assert!(fresh.sync_root.is_empty());
        assert!(fresh.pureview_root.is_empty());
        assert!(fresh.pureread_root.is_empty());
        assert!(fresh.purenote_root.is_empty());

        // 选择任意网盘根路径自动规范为 `/<mount>/Pure Series`，置空或 `/` 保持空串
        assert_eq!(normalize_sync_root_input(""), "");
        assert_eq!(normalize_sync_root_input("/"), "");
        assert_eq!(normalize_sync_root_input("/quark"), "/quark/Pure Series");
        assert_eq!(normalize_sync_root_input("/123/"), "/123/Pure Series");
        assert_eq!(
            normalize_sync_root_input("/aliyun/Pure Series"),
            "/aliyun/Pure Series"
        );
        assert_eq!(
            normalize_sync_root_input("/webdav/Pure Series/"),
            "/webdav/Pure Series"
        );
    }

    #[test]
    fn test_storage_auth_expired_detection_and_explicit_message() {
        use crate::storage::{describe_storage_status, is_storage_auth_expired_status};

        assert!(!is_storage_auth_expired_status("work", false));
        assert!(!is_storage_auth_expired_status("cookie expired", true));
        assert!(is_storage_auth_expired_status("401 Unauthorized: __puus cookie expired", false));
        assert!(is_storage_auth_expired_status("failed to refresh_token: invalid_grant", false));

        assert_eq!(describe_storage_status("work", false), "已连接");
        assert_eq!(describe_storage_status("cookie expired", true), "已暂停");
        let msg = describe_storage_status("403 cookie expired", false);
        assert!(msg.contains("登录凭证已失效或过期"));
        assert!(msg.contains("403 cookie expired"));
    }

    #[tokio::test]
    async fn test_pc_bug_023_put_file_overwrites_gdrive_duplicates_without_size_mismatch_500() {
        use std::sync::Mutex as StdMutex;

        // 模拟 Google Drive 允许同目录多份同名文件：
        // - `/api/fs/put` 追加一份新文件而不删除旧副本；
        // - `/api/fs/get` 始终命中最早创建的旧副本（2026-12-08 的 120 字节旧清单），精准复现 HTTP 500 大小校验失败；
        // - `/api/fs/remove` 每次删除 1 份匹配文件名的旧副本；
        // - `/api/fs/rename` 将暂存文件改名为正式文件名。
        #[derive(Clone)]
        struct FakeGdriveFile {
            name: String,
            bytes: Vec<u8>,
            modified: String,
        }

        let dir_files: Arc<StdMutex<Vec<FakeGdriveFile>>> = Arc::new(StdMutex::new(vec![
            FakeGdriveFile {
                name: "_recording_sync_manifest.json".to_string(),
                bytes: b"{\"revision\":5,\"updatedAt\":\"2026-12-08T00:00:00Z\",\"files\":{\"deleted.md\":{\"sha256\":\"aaa\",\"size\":3,\"modifiedMs\":1}}}".to_vec(),
                modified: "2026-12-08T00:00:00Z".to_string(),
            },
            FakeGdriveFile {
                name: "_recording_sync_manifest.json".to_string(),
                bytes: b"{\"revision\":6,\"updatedAt\":\"2026-12-08T01:00:00Z\",\"files\":{\"deleted.md\":{\"sha256\":\"aaa\",\"size\":3,\"modifiedMs\":1}}}".to_vec(),
                modified: "2026-12-08T01:00:00Z".to_string(),
            },
        ]));
        let files_ref = dir_files.clone();

        let ol_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ol_addr = ol_listener.local_addr().unwrap();
        let ol_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = ol_listener.accept().await else {
                    break;
                };
                let files = files_ref.clone();
                tokio::spawn(async move {
                    let Ok((hdr, prefetched)) = read_http_request_head(&mut sock).await else {
                        return;
                    };
                    let body = read_small_http_body(&mut sock, prefetched, hdr.content_length, 4 * 1024 * 1024)
                        .await
                        .unwrap_or_default();

                    if hdr.route_path == "/api/fs/list" {
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let path = req_json.get("path").and_then(|v| v.as_str()).unwrap_or("/");
                        let content: Vec<Value> = if path == "/gdrive-2/Pure Series/PureNote" {
                            files
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|f| {
                                    json!({
                                        "name": f.name,
                                        "size": f.bytes.len(),
                                        "is_dir": false,
                                        "modified": f.modified,
                                        "sign": "sig"
                                    })
                                })
                                .collect()
                        } else if path == "/gdrive-2" {
                            vec![json!({"name": "Pure Series", "size": 0, "is_dir": true, "modified": "2026-12-08T00:00:00Z"})]
                        } else if path == "/gdrive-2/Pure Series" {
                            vec![json!({"name": "PureNote", "size": 0, "is_dir": true, "modified": "2026-12-08T00:00:00Z"})]
                        } else if path == "/" {
                            vec![json!({"name": "gdrive-2", "size": 0, "is_dir": true, "modified": "2026-12-08T00:00:00Z"})]
                        } else {
                            vec![]
                        };
                        write_json_response(
                            &mut sock,
                            200,
                            json!({"code": 200, "message": "success", "data": {"content": content, "total": content.len()}}),
                        )
                        .await;
                    } else if hdr.route_path == "/api/admin/storage/list" {
                        write_json_response(
                            &mut sock,
                            200,
                            json!({"code": 200, "message": "success", "data": {"content": [], "total": 0}}),
                        )
                        .await;
                    } else if hdr.route_path == "/api/fs/put" {
                        let raw_fp = hdr.headers.get("file-path").cloned().unwrap_or_default();
                        let decoded = percent_decode(&raw_fp);
                        let name = decoded.rsplit('/').next().unwrap_or("").to_string();
                        files.lock().unwrap().push(FakeGdriveFile {
                            name,
                            bytes: body,
                            modified: "2026-12-14T11:30:00Z".to_string(),
                        });
                        write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                    } else if hdr.route_path == "/api/fs/remove" {
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let names: Vec<String> = req_json
                            .get("names")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        {
                            let mut guard = files.lock().unwrap();
                            // 模拟 Google Drive 经 OpenList 单次 remove 仅删除一个同名副本
                            for target in names {
                                if let Some(pos) = guard.iter().position(|f| f.name == target) {
                                    guard.remove(pos);
                                }
                            }
                        }
                        write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                    } else if hdr.route_path == "/api/fs/rename" {
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let old_path = req_json.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let old_name = old_path.rsplit('/').next().unwrap_or("");
                        let new_name = req_json.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let renamed = {
                            let mut guard = files.lock().unwrap();
                            if let Some(entry) = guard.iter_mut().find(|f| f.name == old_name) {
                                entry.name = new_name.to_string();
                                true
                            } else {
                                false
                            }
                        };
                        if renamed {
                            write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                        } else {
                            write_json_response(&mut sock, 200, json!({"code": 500, "message": "object not found"})).await;
                        }
                    } else if hdr.route_path == "/api/fs/get" {
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let req_path = req_json.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let target_name = req_path.rsplit('/').next().unwrap_or("");
                        // Google Drive 同名重复时 OpenList 返回首个匹配项（历史旧副本）
                        let found_opt = {
                            let guard = files.lock().unwrap();
                            guard.iter().find(|f| f.name == target_name).cloned()
                        };
                        if let Some(found) = found_opt {
                            write_json_response(
                                &mut sock,
                                200,
                                json!({
                                    "code": 200,
                                    "message": "success",
                                    "data": {
                                        "name": found.name,
                                        "size": found.bytes.len(),
                                        "is_dir": false,
                                        "modified": found.modified,
                                        "sign": "sig"
                                    }
                                }),
                            )
                            .await;
                        } else {
                            write_json_response(&mut sock, 200, json!({"code": 500, "message": "object not found"})).await;
                        }
                    } else {
                        write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                    }
                });
            }
        });

        let tmp = std::env::temp_dir().join(format!("pc_bug_023_put_{}", rand::random::<u64>()));
        let _ = std::fs::create_dir_all(&tmp);
        let paths = crate::paths::AppPaths {
            data_dir: tmp.clone(),
            bin_dir: tmp.clone(),
            temp_dir: tmp.clone(),
            webview_dir: tmp.clone(),
            config_file: tmp.join("cfg.json"),
            bridge_config_file: tmp.join("bridge.json"),
            video_cookies_file: tmp.join("cookies.txt"),
            release_dir: tmp.clone(),
        };
        let dummy_proxy = ResolvedProxy {
            mode: crate::config::ProxyMode::Direct,
            effective_proxy: None,
            no_proxy: crate::proxy::MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: Default::default(),
        };
        let ol_mgr = Arc::new(Mutex::new(OpenListManager::new(
            paths,
            crate::config::CloudGlassConfig::default(),
            dummy_proxy.clone(),
        )));
        let runtime_ctx = Arc::new(BridgeRuntimeCtx::new(ol_mgr, Arc::new(OnceCell::new())));
        let ol_client = reqwest::Client::builder().no_proxy().build().unwrap();
        let ol_url = format!("http://{ol_addr}");
        *runtime_ctx.api_ctx_cache.write().await = Some((
            ol_client,
            ol_url,
            "mock-admin-token".to_string(),
            dummy_proxy,
            Instant::now(),
        ));

        let mut cfg = CompanionBridgeConfig::default();
        cfg.bridge_token = "tok-023".to_string();
        cfg.sync_root = "/gdrive-2/Pure Series".to_string();
        cfg.purenote_root = "/gdrive-2/Pure Series/PureNote".to_string();
        cfg.notes_root = cfg.purenote_root.clone();
        let cfg = Arc::new(cfg);
        let sync_hub = Arc::new(SyncHub::new());
        let lib_link = Arc::new(crate::library_link::Link::default());

        let bridge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_addr = bridge_listener.local_addr().unwrap();
        let cfg_srv = cfg.clone();
        let ctx_srv = runtime_ctx.clone();
        let hub_srv = sync_hub.clone();
        let lib_srv = lib_link.clone();
        let bridge_server = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = bridge_listener.accept().await else {
                    break;
                };
                let c = cfg_srv.clone();
                let x = ctx_srv.clone();
                let h = hub_srv.clone();
                let l = lib_srv.clone();
                let port = bridge_addr.port();
                tokio::spawn(async move {
                    let _ = handle_bridge_connection(sock, c, x, h, port, false, l).await;
                });
            }
        });

        // 发起新清单覆盖写入（体积与 2026-12-08 旧清单不同，已移除被删笔记）
        let new_manifest = b"{\"revision\":7,\"updatedAt\":\"2026-12-14T11:30:00Z\",\"files\":{}}".to_vec();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let put_url = format!(
            "http://{bridge_addr}/v1/fs/file?path=%2Fgdrive-2%2FPure%20Series%2FPureNote%2F_recording_sync_manifest.json&app=purenote"
        );
        let resp = client
            .put(&put_url)
            .header("X-Bridge-Token", "tok-023")
            .body(new_manifest.clone())
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let resp_body = resp.text().await.unwrap();

        bridge_server.abort();
        ol_server.abort();
        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(
            status, 200,
            "PUT /v1/fs/file must overwrite Google Drive duplicates cleanly without size-mismatch 500; got {status}: {resp_body}"
        );
        let remaining = dir_files.lock().unwrap();
        let manifest_copies: Vec<&FakeGdriveFile> = remaining
            .iter()
            .filter(|f| f.name == "_recording_sync_manifest.json")
            .collect();
        assert_eq!(
            manifest_copies.len(),
            1,
            "Google Drive folder must contain exactly 1 manifest copy after overwrite, found {}",
            manifest_copies.len()
        );
        assert_eq!(manifest_copies[0].bytes, new_manifest);
    }

    #[tokio::test]
    async fn test_pc_bug_023_move_cleans_existing_destination_before_rename_on_duplicate_allowing_drive() {
        use std::sync::Mutex as StdMutex;

        #[derive(Clone)]
        struct FakeFile {
            name: String,
            bytes: Vec<u8>,
        }

        let dir_files: Arc<StdMutex<Vec<FakeFile>>> = Arc::new(StdMutex::new(vec![
            FakeFile {
                name: "_recording_sync_manifest.json".to_string(),
                bytes: b"old-dec-8".to_vec(),
            },
            FakeFile {
                name: "_recording_sync_manifest.json.tmp".to_string(),
                bytes: b"new-dec-14".to_vec(),
            },
        ]));
        let files_ref = dir_files.clone();

        let ol_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ol_addr = ol_listener.local_addr().unwrap();
        let ol_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = ol_listener.accept().await else {
                    break;
                };
                let files = files_ref.clone();
                tokio::spawn(async move {
                    let Ok((hdr, prefetched)) = read_http_request_head(&mut sock).await else {
                        return;
                    };
                    let body = read_small_http_body(&mut sock, prefetched, hdr.content_length, 1024 * 1024)
                        .await
                        .unwrap_or_default();
                    if hdr.route_path == "/api/fs/list" {
                        let content: Vec<Value> = files
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|f| json!({"name": f.name, "size": f.bytes.len(), "is_dir": false, "modified": "2026-12-14T00:00:00Z"}))
                            .collect();
                        write_json_response(
                            &mut sock,
                            200,
                            json!({"code": 200, "message": "success", "data": {"content": content, "total": content.len()}}),
                        )
                        .await;
                    } else if hdr.route_path == "/api/admin/storage/list" {
                        write_json_response(
                            &mut sock,
                            200,
                            json!({"code": 200, "message": "success", "data": {"content": [], "total": 0}}),
                        )
                        .await;
                    } else if hdr.route_path == "/api/fs/remove" {
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let names: Vec<String> = req_json
                            .get("names")
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        {
                            let mut guard = files.lock().unwrap();
                            for t in names {
                                if let Some(pos) = guard.iter().position(|f| f.name == t) {
                                    guard.remove(pos);
                                }
                            }
                        }
                        write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                    } else if hdr.route_path == "/api/fs/rename" {
                        // Google Drive 的 rename 即使目标已存在也不会报错，会直接产生重名副本！
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                        let old_path = req_json.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let old_name = old_path.rsplit('/').next().unwrap_or("");
                        let new_name = req_json.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let renamed = {
                            let mut guard = files.lock().unwrap();
                            if let Some(entry) = guard.iter_mut().find(|f| f.name == old_name) {
                                entry.name = new_name.to_string();
                                true
                            } else {
                                false
                            }
                        };
                        if renamed {
                            write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                        } else {
                            write_json_response(&mut sock, 200, json!({"code": 500, "message": "not found"})).await;
                        }
                    } else {
                        write_json_response(&mut sock, 200, json!({"code": 200, "message": "success"})).await;
                    }
                });
            }
        });

        let tmp = std::env::temp_dir().join(format!("pc_bug_023_mv_{}", rand::random::<u64>()));
        let _ = std::fs::create_dir_all(&tmp);
        let paths = crate::paths::AppPaths {
            data_dir: tmp.clone(),
            bin_dir: tmp.clone(),
            temp_dir: tmp.clone(),
            webview_dir: tmp.clone(),
            config_file: tmp.join("cfg.json"),
            bridge_config_file: tmp.join("bridge.json"),
            video_cookies_file: tmp.join("cookies.txt"),
            release_dir: tmp.clone(),
        };
        let dummy_proxy = ResolvedProxy {
            mode: crate::config::ProxyMode::Direct,
            effective_proxy: None,
            no_proxy: crate::proxy::MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: Default::default(),
        };
        let ol_mgr = Arc::new(Mutex::new(OpenListManager::new(
            paths,
            crate::config::CloudGlassConfig::default(),
            dummy_proxy.clone(),
        )));
        let runtime_ctx = Arc::new(BridgeRuntimeCtx::new(ol_mgr, Arc::new(OnceCell::new())));
        let ol_client = reqwest::Client::builder().no_proxy().build().unwrap();
        *runtime_ctx.api_ctx_cache.write().await = Some((
            ol_client,
            format!("http://{ol_addr}"),
            "mock-admin-token".to_string(),
            dummy_proxy,
            Instant::now(),
        ));

        let mut cfg = CompanionBridgeConfig::default();
        cfg.bridge_token = "tok-023".to_string();
        cfg.sync_root = "/gdrive-2/Pure Series".to_string();
        cfg.purenote_root = "/gdrive-2/Pure Series/PureNote".to_string();
        cfg.notes_root = cfg.purenote_root.clone();
        let cfg = Arc::new(cfg);
        let sync_hub = Arc::new(SyncHub::new());
        let lib_link = Arc::new(crate::library_link::Link::default());

        let bridge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_addr = bridge_listener.local_addr().unwrap();
        let cfg_srv = cfg.clone();
        let ctx_srv = runtime_ctx.clone();
        let hub_srv = sync_hub.clone();
        let lib_srv = lib_link.clone();
        let bridge_server = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = bridge_listener.accept().await else {
                    break;
                };
                let c = cfg_srv.clone();
                let x = ctx_srv.clone();
                let h = hub_srv.clone();
                let l = lib_srv.clone();
                let port = bridge_addr.port();
                tokio::spawn(async move {
                    let _ = handle_bridge_connection(sock, c, x, h, port, false, l).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .post(format!("http://{bridge_addr}/v1/fs/move"))
            .header("X-Bridge-Token", "tok-023")
            .json(&json!({
                "src_path": "/gdrive-2/Pure Series/PureNote/_recording_sync_manifest.json.tmp",
                "dst_path": "/gdrive-2/Pure Series/PureNote/_recording_sync_manifest.json"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);

        bridge_server.abort();
        ol_server.abort();
        let _ = std::fs::remove_dir_all(&tmp);

        let guard = dir_files.lock().unwrap();
        let copies: Vec<&FakeFile> = guard
            .iter()
            .filter(|f| f.name == "_recording_sync_manifest.json")
            .collect();
        assert_eq!(
            copies.len(),
            1,
            "POST /v1/fs/move must remove existing destination before rename so Google Drive does not accumulate duplicates; found {}",
            copies.len()
        );
        assert_eq!(copies[0].bytes, b"new-dec-14");
    }

    #[tokio::test]
    async fn test_pc_bug_026_unified_tailscale_endpoints_enforce_secret_and_hello() {
        let tmp = std::env::temp_dir().join(format!("pc_bug_026_unified_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ol_paths = crate::paths::AppPaths {
            release_dir: tmp.clone(),
            bin_dir: tmp.join("bin"),
            data_dir: tmp.clone(),
            temp_dir: tmp.join("temp"),
            webview_dir: tmp.join("webview2"),
            config_file: tmp.join("cloudglass_config.json"),
            bridge_config_file: tmp.join("companion_bridge.json"),
            video_cookies_file: tmp.join("video_cookies.txt"),
        };
        let dummy_proxy = ResolvedProxy {
            mode: crate::config::ProxyMode::Direct,
            effective_proxy: None,
            no_proxy: crate::proxy::MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: Default::default(),
        };
        let ol_mgr = Arc::new(Mutex::new(OpenListManager::new(
            ol_paths,
            crate::config::CloudGlassConfig::default(),
            dummy_proxy,
        )));
        let runtime_ctx = Arc::new(BridgeRuntimeCtx::new(ol_mgr, Arc::new(OnceCell::new())));
        let cfg = Arc::new(CompanionBridgeConfig::default());
        let sync_hub = Arc::new(SyncHub::new());
        let lib_link = Arc::new(crate::library_link::Link::default());
        lib_link
            .set_ts_secret("pc026_loopback_secret_token_999".to_string())
            .await;

        let bridge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_addr = bridge_listener.local_addr().unwrap();
        let c0 = cfg.clone();
        let x0 = runtime_ctx.clone();
        let h0 = sync_hub.clone();
        let l0 = lib_link.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = bridge_listener.accept().await else {
                    break;
                };
                let (c, x, h, l, port) = (c0.clone(), x0.clone(), h0.clone(), l0.clone(), bridge_addr.port());
                tokio::spawn(async move {
                    let _ = handle_bridge_connection(sock, c, x, h, port, false, l).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // 1. 缺少或伪造密钥必须严格返回 403
        let r_missing = client
            .get(format!("http://{bridge_addr}/v1/unified/hello"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_missing.status().as_u16(), 403);

        let r_wrong = client
            .post(format!("http://{bridge_addr}/v1/unified/library"))
            .header("X-PureCloud-Tailscale-Secret", "wrong-secret")
            .json(&json!({"kind": "ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_wrong.status().as_u16(), 403);

        // 2. 携带正确同机验证头必须返回 200 与纯净节点名
        let r_hello = client
            .get(format!("http://{bridge_addr}/v1/unified/hello"))
            .header("X-PureCloud-Tailscale-Secret", "pc026_loopback_secret_token_999")
            .send()
            .await
            .unwrap();
        assert_eq!(r_hello.status().as_u16(), 200);
        let hello_json: Value = r_hello.json().await.unwrap();
        assert_eq!(hello_json["ok"], true);
        assert_eq!(hello_json["hostname"], crate::config::default_embedded_ts_hostname());
        assert!(!hello_json["hostname"].as_str().unwrap().contains("cloudglass"));

        // 3. 携带正确同机验证头调用 /v1/unified/library ping 返回 ok: true
        let r_ping = client
            .post(format!("http://{bridge_addr}/v1/unified/library"))
            .header("X-PureCloud-Tailscale-Secret", "pc026_loopback_secret_token_999")
            .json(&json!({"kind": "ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_ping.status().as_u16(), 200);
        let ping_json: Value = r_ping.json().await.unwrap();
        assert_eq!(ping_json["ok"], true);

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_ps_bug_002_tun_172_19_filter_and_trusted_ts_bridge_select_root() {
        // 1. sing-box/Mihomo/Clash TUN 常见虚拟网段 172.19.0.1 必须被过滤，严禁选作局域网连接地址
        assert!(!is_usable_lan_ipv4(std::net::Ipv4Addr::new(172, 19, 0, 1)));
        assert!(!is_usable_lan_ipv4(std::net::Ipv4Addr::new(172, 19, 0, 2)));
        assert!(!is_usable_lan_ipv4(std::net::Ipv4Addr::new(172, 17, 0, 1)));
        assert!(!is_usable_lan_ipv4(std::net::Ipv4Addr::new(198, 18, 0, 1)));
        assert!(is_usable_lan_ipv4(std::net::Ipv4Addr::new(192, 168, 1, 25)));
        let adapters = vec![
            (
                "sing-tun".to_string(),
                std::net::Ipv4Addr::new(172, 19, 0, 1),
            ),
            (
                "WLAN".to_string(),
                std::net::Ipv4Addr::new(192, 168, 31, 88),
            ),
        ];
        assert_eq!(
            pick_lan_ipv4(Some(std::net::Ipv4Addr::new(172, 19, 0, 1)), &adapters),
            Some(std::net::Ipv4Addr::new(192, 168, 31, 88))
        );
        assert!(sanitize_cached_lan_ip(Some("172.19.0.1".to_string())).is_none());

        // 2. 自定义同步文件夹路径校验
        assert_eq!(
            validate_selectable_purenote_root("/aliyun/MyNotes/Work").unwrap(),
            "/aliyun/MyNotes/Work"
        );
        assert_eq!(
            validate_selectable_purenote_root("/gdrive/PureSeries/PureNote").unwrap(),
            "/gdrive/Pure Series/PureNote"
        );
        assert!(validate_selectable_purenote_root("/").is_err());
        assert!(validate_selectable_purenote_root("/aliyun").is_err());
        assert!(validate_selectable_purenote_root("/local/Notes").is_err());
        assert!(validate_selectable_purenote_root("/computer/Notes").is_err());
        assert!(validate_selectable_purenote_root("/aliyun/../local/x").is_err());

        // 3. 回环 + 有效 X-PureCloud-Tailscale-Secret 应免 bridge_token 放行 /v1/health 与 /v1/sync/select-root，无密钥仍 401
        let tmp = std::env::temp_dir().join(format!("ps_bug_002_ts_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ol_paths = crate::paths::AppPaths {
            release_dir: tmp.clone(),
            bin_dir: tmp.join("bin"),
            data_dir: tmp.clone(),
            temp_dir: tmp.join("temp"),
            webview_dir: tmp.join("webview2"),
            config_file: tmp.join("cloudglass_config.json"),
            bridge_config_file: tmp.join("companion_bridge.json"),
            video_cookies_file: tmp.join("video_cookies.txt"),
        };
        let dummy_proxy = ResolvedProxy {
            mode: crate::config::ProxyMode::Direct,
            effective_proxy: None,
            no_proxy: crate::proxy::MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: Default::default(),
        };
        let ol_mgr = Arc::new(Mutex::new(OpenListManager::new(
            ol_paths.clone(),
            crate::config::CloudGlassConfig::default(),
            dummy_proxy,
        )));
        let runtime_ctx = Arc::new(BridgeRuntimeCtx::with_config_path(
            ol_mgr,
            Arc::new(OnceCell::new()),
            Some(ol_paths.bridge_config_file.clone()),
        ));
        let cfg = Arc::new(CompanionBridgeConfig::default());
        let sync_hub = Arc::new(SyncHub::new());
        let lib_link = Arc::new(crate::library_link::Link::default());
        lib_link
            .set_ts_secret("ps002_trusted_secret_xyz".to_string())
            .await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (c0, x0, h0, l0) = (
            cfg.clone(),
            runtime_ctx.clone(),
            sync_hub.clone(),
            lib_link.clone(),
        );
        let srv = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let (c, x, h, l, port) = (c0.clone(), x0.clone(), h0.clone(), l0.clone(), addr.port());
                tokio::spawn(async move {
                    let _ = handle_bridge_connection(sock, c, x, h, port, false, l).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let unauth = client
            .get(format!("http://{addr}/v1/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // PC-BUG-027: Tailscale Secret 仅用于 PureCloud 自身 /v1/unified/*，不再免 Token 放行 PureNote 桥接 /v1/health
        let ts_only_health = client
            .get(format!("http://{addr}/v1/health"))
            .header("X-PureCloud-Tailscale-Secret", "ps002_trusted_secret_xyz")
            .send()
            .await
            .unwrap();
        assert_eq!(ts_only_health.status().as_u16(), 401);

        let unified_ok = client
            .get(format!("http://{addr}/v1/unified/hello"))
            .header("X-PureCloud-Tailscale-Secret", "ps002_trusted_secret_xyz")
            .send()
            .await
            .unwrap();
        assert_eq!(unified_ok.status().as_u16(), 200);
        let unified_json: Value = unified_ok.json().await.unwrap();
        assert_eq!(unified_json["ok"], true);

        // 携带 Bridge Token 访问已移除的 PureNote 同步控制端点一律返回 410 Gone
        let select_gone = client
            .post(format!("http://{addr}/v1/sync/select-root"))
            .header("Authorization", format!("Bearer {}", cfg.bridge_token))
            .json(&json!({ "purenote_root": "/quark/NotesVault" }))
            .send()
            .await
            .unwrap();
        assert_eq!(select_gone.status().as_u16(), 410);

        let notify_gone = client
            .post(format!("http://{addr}/v1/sync/notify"))
            .header("Authorization", format!("Bearer {}", cfg.bridge_token))
            .json(&json!({ "app": "purenote" }))
            .send()
            .await
            .unwrap();
        assert_eq!(notify_gone.status().as_u16(), 410);
        let notify_json: Value = notify_gone.json().await.unwrap();
        assert_eq!(notify_json["ok"], false);

        let watch_gone = client
            .get(format!("http://{addr}/v1/sync/watch?app=purenote&since_rev=0&timeout_ms=100"))
            .header("Authorization", format!("Bearer {}", cfg.bridge_token))
            .send()
            .await
            .unwrap();
        assert_eq!(watch_gone.status().as_u16(), 410);

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
