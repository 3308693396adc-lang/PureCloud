use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// 自动读取 Windows 注册表系统代理（默认）
    Auto,
    /// 使用用户在设置中填写的手动代理
    Manual,
    /// 强制全部直连（不注入 HTTP_PROXY）
    Direct,
}

impl Default for ProxyMode {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ConflictPolicy {
    Rename,
    Skip,
    Overwrite,
}

impl Default for ConflictPolicy {
    fn default() -> Self {
        Self::Rename
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StartupBehavior {
    /// 启动时自动打开上次退出前浏览的目录（若目标网盘待机则优雅回退 `/`）
    Last,
    /// 每次启动固定回到 `/` 全部网盘首页
    Home,
    /// 每次启动打开用户指定的常用目录（如 `/quark`）
    Custom,
}

impl Default for StartupBehavior {
    fn default() -> Self {
        Self::Last
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FileSortBy {
    Name,
    Size,
    Modified,
}

impl Default for FileSortBy {
    fn default() -> Self {
        Self::Name
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FileSortOrder {
    Asc,
    Desc,
}

impl Default for FileSortOrder {
    fn default() -> Self {
        Self::Asc
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPreferencesDto {
    #[serde(default)]
    pub default_conflict_policy: ConflictPolicy,
    #[serde(default)]
    pub auto_clear_completed: bool,
    #[serde(default = "default_transfer_concurrency")]
    pub transfer_concurrency: usize,
    #[serde(default)]
    pub startup_behavior: StartupBehavior,
    #[serde(default = "default_startup_custom_path")]
    pub startup_custom_path: String,
    #[serde(default = "default_root_path")]
    pub last_browsed_path: String,
    #[serde(default)]
    pub file_sort_by: FileSortBy,
    #[serde(default)]
    pub file_sort_order: FileSortOrder,
    #[serde(default = "default_video_quality")]
    pub default_video_quality: String,
    #[serde(default)]
    pub default_video_dir: String,
    #[serde(default)]
    pub hidden_drive_mounts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudGlassConfig {
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    #[serde(default)]
    pub manual_proxy: String,
    #[serde(default = "default_preferred_port")]
    pub preferred_port: u16,
    #[serde(default = "generate_admin_secret")]
    pub openlist_admin_password: String,
    #[serde(default)]
    pub cached_admin_token: String,
    /// 全局外观主色 / 文字图标颜色（HEX `#RRGGBB`，默认纯正曜石黑 `#09090B`，固定纯白亮色基底）
    #[serde(default = "default_ink_color")]
    pub ink_color: String,
    /// 全局深浅色外观模式（`light` | `dark`）
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    /// 跨端同步的非敏感前端体验偏好白名单（阅读排版、漫画翻页、播放器设置等）
    #[serde(default)]
    pub frontend_sync_prefs: BTreeMap<String, String>,
    /// 跨网盘流式传输并发数上限（1..=16，默认 3）
    #[serde(default = "default_transfer_concurrency")]
    pub transfer_concurrency: usize,
    /// Windows 关闭主窗口时最小化到系统托盘，保持本地网盘与 Recording 桥接常驻（默认开启）
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    /// Android 退出界面后保持跨应用本地服务常驻，供同设备 Recording 随时读写与流播放（默认开启）
    #[serde(default = "default_true")]
    pub keep_alive_background: bool,
    /// 全局默认同名文件冲突策略
    #[serde(default)]
    pub default_conflict_policy: ConflictPolicy,
    /// 传输任务完成后自动从队列清理已完成项（延迟 1.2s 保留目录刷新与视觉反馈）
    #[serde(default)]
    pub auto_clear_completed: bool,
    /// 启动默认打开目录策略
    #[serde(default)]
    pub startup_behavior: StartupBehavior,
    /// 自定义启动目录（当 `startup_behavior == Custom` 时生效）
    #[serde(default = "default_startup_custom_path")]
    pub startup_custom_path: String,
    /// 上次浏览的网盘目录
    #[serde(default = "default_root_path")]
    pub last_browsed_path: String,
    /// 文件列表排序依据
    #[serde(default)]
    pub file_sort_by: FileSortBy,
    /// 文件列表排序方向
    #[serde(default)]
    pub file_sort_order: FileSortOrder,
    /// 视频保存默认清晰度（`best` / `1080` / `720` / `480` / `360`）
    #[serde(default = "default_video_quality")]
    pub default_video_quality: String,
    /// 视频保存默认目标目录（空字符串表示跟随当前目录）
    #[serde(default)]
    pub default_video_dir: String,
    /// 在主页顶栏与根目录列表中隐藏的网盘挂载路径（如 `["/baidu"]`），后台保持挂载与登录态供链接解析转存
    #[serde(default)]
    pub hidden_drive_mounts: Vec<String>,
    /// 用户长按拖拽自定义的网盘展示顺序（按规范化 `mount_path` 持久化，例如 `["/quark", "/gdrive", "/gdrive-2"]`）
    #[serde(default)]
    pub drive_order: Vec<String>,
    /// 本机 Local 驱动根目录（桌面端兼容旧单目录，Android 默认 `/storage/emulated/0`）
    #[serde(default)]
    pub local_root_path: String,
    /// 桌面端本机多盘符 / 多文件夹挂载列表（统一挂载至 `/local/*` 下，实现“此电脑”多盘与任意文件夹共存）
    #[serde(default)]
    pub local_mounts: Vec<LocalMountEntry>,
    /// 远程电脑（Tailscale）挂载配置（挂载点 `/computer`）
    #[serde(default)]
    pub computer_remote: ComputerRemoteConfig,
    /// Windows 桌面端共享给手机 Tailscale 访问的设置
    #[serde(default)]
    pub desktop_tailscale_share: DesktopTailscaleShareConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LocalMountEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mount_path: String,
    #[serde(default)]
    pub local_path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerRemoteConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_preferred_port")]
    pub port: u16,
    /// `"openlist"` (AList V3 / OpenList) 或 `"webdav"`
    #[serde(default = "default_computer_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_computer_root_path")]
    pub root_folder_path: String,
    /// Android 端是否启用 APK 内嵌用户态 Tailscale 引擎（不占系统 VPN 槽位，不开 Tailscale App 即可穿透连电脑）
    #[serde(default = "default_use_embedded_tailscale")]
    pub use_embedded_tailscale: bool,
    /// 内嵌 Tailscale 节点主机名
    #[serde(default = "default_embedded_ts_hostname")]
    pub embedded_ts_hostname: String,
}

impl Default for ComputerRemoteConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_preferred_port(),
            protocol: default_computer_protocol(),
            username: String::new(),
            password: String::new(),
            token: String::new(),
            root_folder_path: default_computer_root_path(),
            use_embedded_tailscale: default_use_embedded_tailscale(),
            embedded_ts_hostname: default_embedded_ts_hostname(),
        }
    }
}

fn default_use_embedded_tailscale() -> bool {
    cfg!(target_os = "android")
}

pub fn default_embedded_ts_hostname() -> String {
    if cfg!(target_os = "android") {
        "purecloud-mobile".to_string()
    } else {
        "purecloud-desktop".to_string()
    }
}

pub fn normalize_embedded_ts_hostname(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("cloudglass-mobile")
        || trimmed.eq_ignore_ascii_case("cloudglass-desktop")
    {
        return default_embedded_ts_hostname();
    }
    trimmed.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesktopSharedFolder {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mount_path: String,
    #[serde(default)]
    pub local_path: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DesktopTailscaleShareConfig {
    #[serde(default)]
    pub allow_remote_access: bool,
    #[serde(default)]
    pub preferred_listen_ip: String,
    #[serde(default)]
    pub shared_folders: Vec<DesktopSharedFolder>,
}

fn default_computer_protocol() -> String {
    "openlist".to_string()
}

fn default_true() -> bool {
    true
}

fn default_preferred_port() -> u16 {
    5244
}

fn default_startup_custom_path() -> String {
    "/quark".to_string()
}

fn default_root_path() -> String {
    "/".to_string()
}

fn default_computer_root_path() -> String {
    "/local".to_string()
}

pub fn default_video_quality() -> String {
    "1080".to_string()
}

pub fn sanitize_video_quality(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "best" | "1080" | "720" | "480" | "360" => trimmed,
        _ => default_video_quality(),
    }
}

pub fn sanitize_pref_cloud_path(raw: &str, allow_empty: bool) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return if allow_empty {
            String::new()
        } else {
            "/".to_string()
        };
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        parts.push(s);
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

pub fn default_ink_color() -> String {
    "#09090B".to_string()
}

pub fn default_theme_mode() -> String {
    "light".to_string()
}

pub fn sanitize_theme_mode(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => Some("light".to_string()),
        "dark" => Some("dark".to_string()),
        _ => None,
    }
}

pub fn is_allowed_frontend_sync_pref_key(key: &str) -> bool {
    matches!(
        key,
        "pc.reader.paper"
            | "pc.reader.font"
            | "pc.reader.line"
            | "pc.comic.layout"
            | "pc.comic.direction"
            | "pc.library.layout.View"
            | "pc.library.layout.Read"
            | "cg_video_player_prefs_v1"
            | "cg_view_player_prefs_v1"
            | "cg_ingest_last_target_v1"
    )
}

pub fn sanitize_frontend_sync_prefs(map: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let key = k.trim();
        if !is_allowed_frontend_sync_pref_key(key) {
            continue;
        }
        if v.len() > 4096 {
            continue;
        }
        out.insert(key.to_string(), v.clone());
    }
    out
}

fn extract_ingest_target_updated_at(raw: &str) -> u64 {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v.get("updatedAt").and_then(|t| t.as_u64()))
        .unwrap_or(0)
}

/// 合并单条前端同步偏好：对 `cg_ingest_last_target_v1` 按 `updatedAt` 较新优先，
/// 防止旧版同步快照或过期设备心跳把最新保存路径覆写回固定旧路径。
pub fn merge_frontend_sync_pref_value(
    key: &str,
    existing: Option<&str>,
    incoming: &str,
) -> String {
    if key == "cg_ingest_last_target_v1" {
        if let Some(prev) = existing.filter(|s| !s.trim().is_empty()) {
            let prev_ts = extract_ingest_target_updated_at(prev);
            let next_ts = extract_ingest_target_updated_at(incoming);
            if prev_ts > 0 && next_ts <= prev_ts {
                return prev.to_string();
            }
        }
    }
    incoming.to_string()
}

pub fn sanitize_hex_color(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return format!("#{}", trimmed.to_ascii_uppercase());
    }
    if trimmed.len() == 3 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut expanded = String::with_capacity(7);
        expanded.push('#');
        for ch in trimmed.chars() {
            let up = ch.to_ascii_uppercase();
            expanded.push(up);
            expanded.push(up);
        }
        return expanded;
    }
    default_ink_color()
}

fn default_transfer_concurrency() -> usize {
    3
}

fn generate_admin_secret() -> String {
    let rand_part: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(18)
        .map(char::from)
        .collect();
    format!("Cg!9_{}", rand_part)
}

pub fn sanitize_hidden_mounts(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let norm = sanitize_pref_cloud_path(item, true);
        if norm.is_empty() || norm == "/" {
            continue;
        }
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&norm)) {
            out.push(norm);
        }
    }
    out
}

pub fn sanitize_drive_order(list: &[String]) -> Vec<String> {
    sanitize_hidden_mounts(list)
}

impl Default for CloudGlassConfig {
    fn default() -> Self {
        Self {
            proxy_mode: ProxyMode::Auto,
            manual_proxy: String::new(),
            preferred_port: default_preferred_port(),
            openlist_admin_password: generate_admin_secret(),
            cached_admin_token: String::new(),
            ink_color: default_ink_color(),
            theme_mode: default_theme_mode(),
            frontend_sync_prefs: BTreeMap::new(),
            transfer_concurrency: default_transfer_concurrency(),
            close_to_tray: true,
            keep_alive_background: true,
            default_conflict_policy: ConflictPolicy::Rename,
            auto_clear_completed: false,
            startup_behavior: StartupBehavior::Last,
            startup_custom_path: default_startup_custom_path(),
            last_browsed_path: default_root_path(),
            file_sort_by: FileSortBy::Name,
            file_sort_order: FileSortOrder::Asc,
            default_video_quality: default_video_quality(),
            default_video_dir: String::new(),
            hidden_drive_mounts: Vec::new(),
            drive_order: Vec::new(),
            local_root_path: String::new(),
            local_mounts: Vec::new(),
            computer_remote: ComputerRemoteConfig::default(),
            desktop_tailscale_share: DesktopTailscaleShareConfig::default(),
        }
    }
}

impl CloudGlassConfig {
    pub fn preferences_dto(&self) -> UserPreferencesDto {
        UserPreferencesDto {
            default_conflict_policy: self.default_conflict_policy,
            auto_clear_completed: self.auto_clear_completed,
            transfer_concurrency: self.transfer_concurrency.clamp(1, 16),
            startup_behavior: self.startup_behavior,
            startup_custom_path: sanitize_pref_cloud_path(&self.startup_custom_path, false),
            last_browsed_path: sanitize_pref_cloud_path(&self.last_browsed_path, false),
            file_sort_by: self.file_sort_by,
            file_sort_order: self.file_sort_order,
            default_video_quality: sanitize_video_quality(&self.default_video_quality),
            default_video_dir: sanitize_pref_cloud_path(&self.default_video_dir, true),
            hidden_drive_mounts: sanitize_hidden_mounts(&self.hidden_drive_mounts),
        }
    }

    pub fn apply_preferences_dto(&mut self, dto: UserPreferencesDto) {
        self.default_conflict_policy = dto.default_conflict_policy;
        self.auto_clear_completed = dto.auto_clear_completed;
        self.transfer_concurrency = dto.transfer_concurrency.clamp(1, 16);
        self.startup_behavior = dto.startup_behavior;
        self.startup_custom_path = sanitize_pref_cloud_path(&dto.startup_custom_path, false);
        self.last_browsed_path = sanitize_pref_cloud_path(&dto.last_browsed_path, false);
        self.file_sort_by = dto.file_sort_by;
        self.file_sort_order = dto.file_sort_order;
        self.default_video_quality = sanitize_video_quality(&dto.default_video_quality);
        self.default_video_dir = sanitize_pref_cloud_path(&dto.default_video_dir, true);
        self.hidden_drive_mounts = sanitize_hidden_mounts(&dto.hidden_drive_mounts);
    }

    pub fn set_drive_hidden(&mut self, mount_path: &str, hidden: bool) {
        let norm = sanitize_pref_cloud_path(mount_path, true);
        if norm.is_empty() || norm == "/" {
            return;
        }
        let mut clean = sanitize_hidden_mounts(&self.hidden_drive_mounts);
        clean.retain(|m| !m.eq_ignore_ascii_case(&norm));
        if hidden {
            clean.push(norm);
        }
        self.hidden_drive_mounts = clean;
    }

    pub fn is_drive_hidden(&self, mount_path: &str) -> bool {
        let norm = sanitize_pref_cloud_path(mount_path, true);
        self.hidden_drive_mounts
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&norm))
    }

    pub fn set_drive_order(&mut self, mount_paths: &[String]) {
        self.drive_order = sanitize_drive_order(mount_paths);
    }

    pub fn remove_drive_from_order(&mut self, mount_path: &str) {
        let norm = sanitize_pref_cloud_path(mount_path, true);
        if norm.is_empty() || norm == "/" {
            return;
        }
        self.drive_order.retain(|m| !m.eq_ignore_ascii_case(&norm));
    }

    /// 修改已挂载网盘的挂载路径 ID 后，同步迁移排序、首页隐藏、启动目录、上次浏览目录与默认保存目录中的前缀引用
    pub fn rename_drive_mount_path(&mut self, old_mount_path: &str, new_mount_path: &str) {
        let old_norm = sanitize_pref_cloud_path(old_mount_path, true);
        let new_norm = sanitize_pref_cloud_path(new_mount_path, true);
        if old_norm.is_empty()
            || old_norm == "/"
            || new_norm.is_empty()
            || new_norm == "/"
            || old_norm.eq_ignore_ascii_case(&new_norm)
        {
            return;
        }
        let rewrite_prefix = |path: &str| -> String {
            let norm = sanitize_pref_cloud_path(path, true);
            if norm.eq_ignore_ascii_case(&old_norm) {
                return new_norm.clone();
            }
            let prefix = format!("{old_norm}/");
            if norm.len() > prefix.len()
                && norm[..prefix.len()].eq_ignore_ascii_case(&prefix)
            {
                return format!("{new_norm}{}", &norm[old_norm.len()..]);
            }
            path.to_string()
        };

        let next_order: Vec<String> = self
            .drive_order
            .iter()
            .map(|m| {
                if m.eq_ignore_ascii_case(&old_norm) {
                    new_norm.clone()
                } else {
                    m.clone()
                }
            })
            .collect();
        self.drive_order = sanitize_drive_order(&next_order);

        let next_hidden: Vec<String> = self
            .hidden_drive_mounts
            .iter()
            .map(|m| {
                if m.eq_ignore_ascii_case(&old_norm) {
                    new_norm.clone()
                } else {
                    m.clone()
                }
            })
            .collect();
        self.hidden_drive_mounts = sanitize_hidden_mounts(&next_hidden);

        self.startup_custom_path = rewrite_prefix(&self.startup_custom_path);
        self.last_browsed_path = rewrite_prefix(&self.last_browsed_path);
        if !self.default_video_dir.trim().is_empty() {
            self.default_video_dir = rewrite_prefix(&self.default_video_dir);
        }
    }

    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) {
                let mut dirty = false;
                if parsed.openlist_admin_password.trim().is_empty() {
                    parsed.openlist_admin_password = generate_admin_secret();
                    dirty = true;
                }
                let cleaned_color = sanitize_hex_color(&parsed.ink_color);
                if cleaned_color != parsed.ink_color {
                    parsed.ink_color = cleaned_color;
                    dirty = true;
                }
                let clamped_conc = parsed.transfer_concurrency.clamp(1, 16);
                if clamped_conc != parsed.transfer_concurrency {
                    parsed.transfer_concurrency = clamped_conc;
                    dirty = true;
                }
                let clean_qual = sanitize_video_quality(&parsed.default_video_quality);
                if clean_qual != parsed.default_video_quality {
                    parsed.default_video_quality = clean_qual;
                    dirty = true;
                }
                let clean_ts_host =
                    normalize_embedded_ts_hostname(&parsed.computer_remote.embedded_ts_hostname);
                if clean_ts_host != parsed.computer_remote.embedded_ts_hostname {
                    parsed.computer_remote.embedded_ts_hostname = clean_ts_host;
                    dirty = true;
                }
                if dirty {
                    let _ = parsed.save(path);
                } else {
                    parsed.sync_keep_alive_marker(path);
                }
                return parsed;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save(path);
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        }
        let body =
            serde_json::to_string_pretty(self).map_err(|e| format!("序列化配置失败: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, body).map_err(|e| format!("写入临时配置文件失败: {e}"))?;
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp_path, path).map_err(|e| format!("原子保存配置文件失败: {e}"))?;
        self.sync_keep_alive_marker(path);
        Ok(())
    }

    pub fn sync_keep_alive_marker(&self, config_path: &Path) {
        if let Some(parent) = config_path.parent() {
            let marker = parent.join("keep_alive_bg.txt");
            let val = if self.keep_alive_background { "1" } else { "0" };
            let _ = std::fs::write(marker, val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_drive_order_sanitize_and_atomic_persist() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "cg_pc_bug_002_cfg_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cfg_path = tmp_dir.join("cloudglass_config.json");

        let mut cfg = CloudGlassConfig::default();
        cfg.set_drive_order(&[
            "/gdrive-3".to_string(),
            "/quark".to_string(),
            "/GDRIVE-3".to_string(), // 大小写重复去重
            "/".to_string(),         // 根目录过滤
            "/gdrive".to_string(),
            "/gdrive-2".to_string(),
        ]);
        assert_eq!(
            cfg.drive_order,
            vec!["/gdrive-3", "/quark", "/gdrive", "/gdrive-2"]
        );

        cfg.save(&cfg_path).expect("atomic save should succeed");
        let reloaded = CloudGlassConfig::load_or_create(&cfg_path);
        assert_eq!(
            reloaded.drive_order,
            vec!["/gdrive-3", "/quark", "/gdrive", "/gdrive-2"]
        );

        let mut mutated = reloaded;
        mutated.remove_drive_from_order("/QUARK");
        assert_eq!(
            mutated.drive_order,
            vec!["/gdrive-3", "/gdrive", "/gdrive-2"]
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_legacy_config_with_removed_companion_meta_field_deserializes_safely() {
        let legacy_json = r#"{
            "default_video_quality": "720",
            "default_video_dir": "/gdrive/Videos",
            "default_save_companion_meta": true
        }"#;
        let parsed: CloudGlassConfig =
            serde_json::from_str(legacy_json).expect("legacy config should deserialize");
        assert_eq!(parsed.default_video_quality, "720");
        assert_eq!(parsed.default_video_dir, "/gdrive/Videos");
        let serialized = serde_json::to_string(&parsed.preferences_dto()).expect("serialize ok");
        assert!(!serialized.contains("default_save_companion_meta"));
    }

    #[test]
    fn test_pc_bug_027_rename_drive_mount_path_updates_all_references_and_removes_ai_pref() {
        assert!(!is_allowed_frontend_sync_pref_key("pc.reader.model"));
        assert!(is_allowed_frontend_sync_pref_key("pc.reader.font"));
        assert!(is_allowed_frontend_sync_pref_key("cg_view_player_prefs_v1"));

        let mut cfg = CloudGlassConfig::default();
        cfg.set_drive_order(&[
            "/aliyun".to_string(),
            "/quark".to_string(),
            "/gdrive".to_string(),
        ]);
        cfg.set_drive_hidden("/aliyun", true);
        cfg.startup_custom_path = "/aliyun/Books".to_string();
        cfg.last_browsed_path = "/aliyun/Videos/Ep01".to_string();
        cfg.default_video_dir = "/aliyun/Downloads".to_string();

        cfg.rename_drive_mount_path("/aliyun", "/mybox");

        assert_eq!(cfg.drive_order, vec!["/mybox", "/quark", "/gdrive"]);
        assert_eq!(cfg.hidden_drive_mounts, vec!["/mybox"]);
        assert_eq!(cfg.startup_custom_path, "/mybox/Books");
        assert_eq!(cfg.last_browsed_path, "/mybox/Videos/Ep01");
        assert_eq!(cfg.default_video_dir, "/mybox/Downloads");

        // 同前缀其他盘（例如 /mybox2）不受误改
        cfg.last_browsed_path = "/mybox2/Keep".to_string();
        cfg.rename_drive_mount_path("/mybox", "/vault");
        assert_eq!(cfg.last_browsed_path, "/mybox2/Keep");
        assert_eq!(cfg.startup_custom_path, "/vault/Books");
    }

    #[test]
    fn test_pc_bug_032_merge_ingest_target_memory_preserves_newer_path() {
        let newer = r#"{"last":"/gdrive166/抖音合集","byKind":{"video_url":"/gdrive166/抖音合集"},"updatedAt":2000}"#;
        let legacy_no_ts = r#"{"last":"/quark","byKind":{"video_url":"/quark"}}"#;
        let older = r#"{"last":"/quark/旧目录","byKind":{"video_url":"/quark/旧目录"},"updatedAt":1000}"#;
        let newest = r#"{"last":"/aliyun/新目录","byKind":{"video_url":"/aliyun/新目录"},"updatedAt":3000}"#;

        assert_eq!(
            merge_frontend_sync_pref_value("cg_ingest_last_target_v1", Some(newer), legacy_no_ts),
            newer
        );
        assert_eq!(
            merge_frontend_sync_pref_value("cg_ingest_last_target_v1", Some(newer), older),
            newer
        );
        assert_eq!(
            merge_frontend_sync_pref_value("cg_ingest_last_target_v1", Some(newer), newest),
            newest
        );
        assert_eq!(
            merge_frontend_sync_pref_value("cg_ingest_last_target_v1", Some(legacy_no_ts), newer),
            newer
        );
    }
}

#[cfg(test)]
mod public_profile_tests {
    use super::*;
    use crate::companion_bridge::CompanionBridgeConfig;

    #[test]
    fn fresh_profiles_are_empty_and_independent() {
        let a = CloudGlassConfig::default();
        let b = CloudGlassConfig::default();
        assert!(a.local_mounts.is_empty());
        assert!(!a.desktop_tailscale_share.allow_remote_access);
        assert!(a.desktop_tailscale_share.shared_folders.is_empty());
        assert!(a.computer_remote.host.is_empty());
        assert!(a.cached_admin_token.is_empty());
        assert!(!a.openlist_admin_password.is_empty());
        assert!(a.openlist_admin_password != b.openlist_admin_password);
        let first = CompanionBridgeConfig::default();
        let second = CompanionBridgeConfig::default();
        assert!(!first.allow_lan);
        assert!(!first.bridge_token.is_empty());
        assert!(first.bridge_token != second.bridge_token);
    }
}
