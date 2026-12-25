use crate::cloud_export::sanitize_cross_cloud_name;
use crate::fs_ops::normalize_cloud_path;
#[cfg(windows)]
use crate::job_object::WinJobObject;
use crate::openlist::OpenListManager;
use crate::paths::AppPaths;
use crate::proxy::{
    build_routed_http_client, fast_verify_overseas_reachability, is_overseas_url_requiring_vpn,
    ResolvedProxy,
};
#[cfg(windows)]
use crate::proxy::{is_domestic_direct_url, MANDATORY_NO_PROXY};
use crate::share_transfer::normalize_video_page_url;
use crate::storage::CloudDriveKind;
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferQueueSnapshot,
    TransferTaskState, VideoIngestStage,
};
use crate::video_captions;
use base64::Engine as _;
#[cfg(not(target_os = "android"))]
use futures_util::StreamExt;
use reqwest::Url;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use serde_json::json;
#[cfg(any(windows, test))]
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::Stdio;
use std::sync::Arc;
#[cfg(not(target_os = "android"))]
use std::sync::OnceLock;
#[cfg(windows)]
use tokio::io::{AsyncBufReadExt, BufReader};
#[cfg(not(target_os = "android"))]
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 固定已知官方开源发布源（仅在用户点击一键配置工具链时受控下载至 `data\bin`）
#[cfg(windows)]
const OFFICIAL_YTDLP_WIN_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(windows)]
const OFFICIAL_FFMPEG_WIN_ZIP_URL: &str =
    "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaToolchainStatus {
    pub platform: String,
    pub bin_dir: String,
    pub ytdlp_ready: bool,
    pub ytdlp_path: Option<String>,
    pub ffmpeg_ready: bool,
    pub ffmpeg_path: Option<String>,
    pub js_runtime: Option<String>,
    pub direct_stream_supported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoAuthStatus {
    pub configured: bool,
    pub cookie_count: usize,
    pub authorized_sites: Vec<String>,
    pub storage_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoQualityOption {
    pub id: String,
    pub label: String,
    pub height: u32,
    pub estimated_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoInspectResult {
    pub url: String,
    pub title: String,
    pub safe_base_name: String,
    pub uploader: String,
    pub extractor: String,
    pub duration_secs: Option<f64>,
    pub thumbnail: String,
    pub is_direct_media: bool,
    pub is_overseas: bool,
    pub qualities: Vec<VideoQualityOption>,
    pub toolchain: MediaToolchainStatus,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoIngestSpec {
    Image,
    HdVideoMp4,
    AudioM4a,
    AudioMp3,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitVideoIngestInput {
    pub url: String,
    pub title_hint: Option<String>,
    pub target_dir: String,
    pub spec: VideoIngestSpec,
    /// 例如 "best" | "1080" | "720" | "480"
    pub quality_id: String,
    #[serde(default = "default_rename_policy")]
    pub conflict_policy: ConflictPolicy,
    #[serde(default = "default_save_subtitles")]
    pub save_subtitles: bool,
}

fn default_rename_policy() -> ConflictPolicy {
    ConflictPolicy::Rename
}

fn default_save_subtitles() -> bool {
    true
}

impl SubmitVideoIngestInput {
    pub(crate) fn wants_subtitles(&self) -> bool {
        self.spec == VideoIngestSpec::HdVideoMp4 && self.save_subtitles
    }
}

/// 零残留临时工作目录守卫：无论成功、报错或中途取消，析构时立即删除 `data\temp\vid_*`
#[cfg(any(not(target_os = "android"), test))]
struct TempWorkDirGuard {
    dir: PathBuf,
}

#[cfg(any(not(target_os = "android"), test))]
impl TempWorkDirGuard {
    fn create(base_temp_dir: &Path, prefix: &str) -> Result<Self, String> {
        let dir = base_temp_dir.join(format!("{prefix}_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建受控临时目录失败 ({}): {e}", dir.display()))?;
        Ok(Self { dir })
    }
}

#[cfg(any(not(target_os = "android"), test))]
impl Drop for TempWorkDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn check_media_toolchain(paths: &AppPaths) -> MediaToolchainStatus {
    #[cfg(windows)]
    {
        let ytdlp = paths.bin_dir.join("yt-dlp.exe");
        let ffmpeg = paths.bin_dir.join("ffmpeg.exe");
        let y_ok = ytdlp.is_file();
        let f_ok = ffmpeg.is_file();
        return MediaToolchainStatus {
            platform: "windows".to_string(),
            bin_dir: paths.bin_dir.to_string_lossy().to_string(),
            ytdlp_ready: y_ok,
            ytdlp_path: if y_ok {
                Some(ytdlp.to_string_lossy().to_string())
            } else {
                None
            },
            ffmpeg_ready: f_ok,
            ffmpeg_path: if f_ok {
                Some(ffmpeg.to_string_lossy().to_string())
            } else {
                None
            },
            js_runtime: detect_js_runtime_arg(paths),
            direct_stream_supported: true,
        };
    }

    #[cfg(target_os = "linux")]
    {
        let find_linux_tool = |name: &str| -> Option<PathBuf> {
            let in_bin = paths.bin_dir.join(name);
            if in_bin.is_file() {
                return Some(in_bin);
            }
            if crate::paths::SandboxPolicy::current_or_disabled().is_enabled() {
                return None;
            }
            let path_var = std::env::var_os("PATH")?;
            std::env::split_paths(&path_var)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        };
        let ytdlp = find_linux_tool("yt-dlp");
        let ffmpeg = find_linux_tool("ffmpeg");
        let js_runtime = find_linux_tool("deno")
            .map(|p| format!("deno:{}", p.to_string_lossy()))
            .or_else(|| find_linux_tool("node").map(|p| format!("node:{}", p.to_string_lossy())));
        return MediaToolchainStatus {
            platform: "linux".to_string(),
            bin_dir: paths.bin_dir.to_string_lossy().to_string(),
            ytdlp_ready: ytdlp.is_some(),
            ytdlp_path: ytdlp.map(|p| p.to_string_lossy().to_string()),
            ffmpeg_ready: ffmpeg.is_some(),
            ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().to_string()),
            js_runtime,
            direct_stream_supported: true,
        };
    }

    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        MediaToolchainStatus {
            platform: "android".to_string(),
            bin_dir: paths.bin_dir.to_string_lossy().to_string(),
            ytdlp_ready: false,
            ytdlp_path: None,
            ffmpeg_ready: false,
            ffmpeg_path: None,
            js_runtime: None,
            direct_stream_supported: true,
        }
    }
}

#[derive(Debug, Clone)]
struct NetscapeCookieRow {
    domain: String,
    include_subdomains: String,
    path: String,
    secure: String,
    expires: u64,
    name: String,
    value: String,
}

/// RFC 6265 cookie-name 即 HTTP token：禁止空白、控制字符与 `()<>@,;:\"/[]?={}` 分隔符。
/// PC-BUG-006：用户误把剪贴板里的视频链接（如 `https://youtu.be/xxx?si=yyy`）当作 Cookie 粘贴时，
/// 旧版会生成名为 `https://youtu.be/xxx?si` 的脏 Cookie 行并永久写入 `video_cookies.txt`。
pub(crate) fn is_valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b'(' | b')' | b'<' | b'>' | b'@' | b',' | b';' | b':' | b'\\' | b'"' | b'/'
                        | b'[' | b']' | b'?' | b'=' | b'{' | b'}'
                )
        })
}

fn parse_cookie_rows_flexible(raw: &str, site_hint: Option<&str>) -> Result<Vec<NetscapeCookieRow>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("未检测到任何 Cookie 内容，请先粘贴或选择文件".to_string());
    }
    if !trimmed.contains(['\n', ';', '\t']) && (trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("粘贴的内容是网页/视频链接而不是 Cookie。视频链接请粘贴到上方「分享口令或视频网址」输入框；登录凭证请使用「弹出内置窗口一键登录」自动获取。".to_string());
    }

    let default_exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() + 180 * 86400)
        .unwrap_or(1_950_000_000);

    // 1. 尝试识别 JSON 数组格式（如 Cookie-Editor / EditThisCookie 导出的 JSON）
    if trimmed.starts_with('[') {
        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(trimmed) {
            let mut rows = Vec::new();
            for item in arr {
                let Some(name) = item.get("name").and_then(|v| v.as_str()).map(|s| s.trim()) else {
                    continue;
                };
                if !is_valid_cookie_name(name) {
                    continue;
                }
                let value = item
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let raw_dom = item
                    .get("domain")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".youtube.com")
                    .trim();
                let domain = if raw_dom.is_empty() {
                    ".youtube.com".to_string()
                } else {
                    raw_dom.to_string()
                };
                let sub = if domain.starts_with('.') { "TRUE" } else { "FALSE" }.to_string();
                let path = item
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("/")
                    .to_string();
                let secure = if item.get("secure").and_then(|v| v.as_bool()).unwrap_or(true) {
                    "TRUE"
                } else {
                    "FALSE"
                }
                .to_string();
                let exp = item
                    .get("expirationDate")
                    .or_else(|| item.get("expires"))
                    .and_then(|v| v.as_f64().map(|f| f.max(0.0) as u64).or_else(|| v.as_u64()))
                    .filter(|&e| e > 0)
                    .unwrap_or(default_exp);

                rows.push(NetscapeCookieRow {
                    domain,
                    include_subdomains: sub,
                    path,
                    secure,
                    expires: exp,
                    name: name.to_string(),
                    value,
                });
            }
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
    }

    // 2. 尝试识别标准 Netscape HTTP Cookie File（7 列 Tab 分隔，支持 #HttpOnly_ 前缀）
    let mut netscape_rows = Vec::new();
    for line in trimmed.lines() {
        let mut l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some(stripped) = l.strip_prefix("#HttpOnly_") {
            l = stripped;
        } else if l.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = l.split('\t').collect();
        if cols.len() >= 7 {
            let dom = cols[0].trim();
            let name = cols[5].trim();
            if !dom.is_empty() && is_valid_cookie_name(name) {
                let exp = cols[4].trim().parse::<u64>().ok().unwrap_or(default_exp);
                netscape_rows.push(NetscapeCookieRow {
                    domain: dom.to_string(),
                    include_subdomains: if dom.starts_with('.') {
                        "TRUE".to_string()
                    } else {
                        cols[1].trim().to_ascii_uppercase()
                    },
                    path: if cols[2].trim().is_empty() {
                        "/".to_string()
                    } else {
                        cols[2].trim().to_string()
                    },
                    secure: if cols[3].trim().eq_ignore_ascii_case("true") {
                        "TRUE".to_string()
                    } else {
                        "FALSE".to_string()
                    },
                    expires: if exp == 0 { default_exp } else { exp },
                    name: name.to_string(),
                    value: cols[6].trim().to_string(),
                });
            }
        }
    }
    if !netscape_rows.is_empty() {
        return Ok(netscape_rows);
    }

    // 3. 尝试识别浏览器请求头原始字符串 `Cookie: SID=...; HSID=...`
    let header_body = trimmed
        .strip_prefix("Cookie:")
        .or_else(|| trimmed.strip_prefix("cookie:"))
        .unwrap_or(trimmed)
        .trim();

    let hint = site_hint.unwrap_or("youtube").trim().to_ascii_lowercase();
    let target_domains: Vec<&str> = if hint.contains("bili") {
        vec![".bilibili.com"]
    } else if hint.contains("douyin") {
        vec![".douyin.com", ".iesdouyin.com"]
    } else if hint.contains("kuaishou") || hint.contains("gifshow") {
        vec![".kuaishou.com", ".gifshow.com"]
    } else if hint.contains("xiaohongshu") || hint.contains("xhs") {
        vec![".xiaohongshu.com"]
    } else if hint.contains("twitter") || hint == "x" {
        vec![".x.com", ".twitter.com"]
    } else if hint.contains("telegram") || hint == "tg" {
        vec![".telegram.org", ".t.me"]
    } else if hint.contains("weibo") {
        vec![".weibo.com", ".weibo.cn"]
    } else if hint.contains("tiktok") {
        vec![".tiktok.com"]
    } else if hint.contains("pornhub") {
        vec![".pornhub.com"]
    } else if hint.contains("bbc") {
        vec![".bbc.co.uk", ".bbc.com"]
    } else {
        vec![".youtube.com", ".google.com"]
    };

    let mut kv_rows = Vec::new();
    for pair in header_body.split(';') {
        let p = pair.trim();
        if p.is_empty() || p.contains('\n') || p.contains('\t') {
            continue;
        }
        if let Some((k, v)) = p.split_once('=') {
            let name = k.trim();
            let val = v.trim();
            if !is_valid_cookie_name(name)
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "path" | "domain" | "expires" | "max-age" | "samesite" | "secure" | "httponly"
                )
            {
                continue;
            }
            for &dom in &target_domains {
                kv_rows.push(NetscapeCookieRow {
                    domain: dom.to_string(),
                    include_subdomains: "TRUE".to_string(),
                    path: "/".to_string(),
                    secure: "TRUE".to_string(),
                    expires: default_exp,
                    name: name.to_string(),
                    value: val.to_string(),
                });
            }
        }
    }

    if !kv_rows.is_empty() {
        return Ok(kv_rows);
    }

    Err("未能识别 Cookie 格式。请粘贴 Netscape 格式 cookies.txt、Cookie-Editor JSON，或浏览器请求头中的 Cookie 键值对字符串。".to_string())
}

fn summarize_cookie_sites(rows: &[NetscapeCookieRow]) -> Vec<String> {
    let mut has_yt = false;
    let mut has_douyin = false;
    let mut has_kuaishou = false;
    let mut has_xhs = false;
    let mut has_twitter = false;
    let mut has_telegram = false;
    let mut has_weibo = false;
    let mut has_tiktok = false;
    let mut has_bili = false;
    let mut has_pornhub = false;
    let mut has_bbc = false;
    let mut other_count = 0usize;

    for r in rows {
        let d = r.domain.to_ascii_lowercase();
        if d.contains("youtube.com") || d.contains("google.com") {
            has_yt = true;
        } else if d.contains("douyin.com") || d.contains("iesdouyin.com") {
            has_douyin = true;
        } else if d.contains("kuaishou.com") || d.contains("gifshow.com") {
            has_kuaishou = true;
        } else if d.contains("xiaohongshu.com") {
            has_xhs = true;
        } else if d.contains("twitter.com") || d == "x.com" || d.ends_with(".x.com") {
            has_twitter = true;
        } else if d.contains("telegram.org") || d == "t.me" || d.ends_with(".t.me") || d.contains("telegram.me") {
            has_telegram = true;
        } else if d.contains("weibo.com") || d.contains("weibo.cn") {
            has_weibo = true;
        } else if d.contains("tiktok.com") {
            has_tiktok = true;
        } else if d.contains("bilibili.com") {
            has_bili = true;
        } else if d.contains("pornhub.com") {
            has_pornhub = true;
        } else if d.contains("bbc.co") || d.contains("bbc.com") {
            has_bbc = true;
        } else {
            other_count += 1;
        }
    }

    let mut sites = Vec::new();
    if has_yt {
        sites.push("YouTube".to_string());
    }
    if has_douyin {
        sites.push("抖音".to_string());
    }
    if has_kuaishou {
        sites.push("快手".to_string());
    }
    if has_xhs {
        sites.push("小红书".to_string());
    }
    if has_twitter {
        sites.push("X (Twitter)".to_string());
    }
    if has_telegram {
        sites.push("Telegram".to_string());
    }
    if has_weibo {
        sites.push("微博".to_string());
    }
    if has_tiktok {
        sites.push("TikTok".to_string());
    }
    if has_bili {
        sites.push("Bilibili".to_string());
    }
    if has_pornhub {
        sites.push("Pornhub".to_string());
    }
    if has_bbc {
        sites.push("BBC".to_string());
    }
    if other_count > 0 && sites.is_empty() {
        sites.push("已授权站点".to_string());
    }
    sites
}

pub fn get_video_auth_status(paths: &AppPaths) -> VideoAuthStatus {
    let storage_path = paths.video_cookies_file.to_string_lossy().to_string();
    let Ok(raw) = std::fs::read_to_string(&paths.video_cookies_file) else {
        return VideoAuthStatus {
            configured: false,
            cookie_count: 0,
            authorized_sites: Vec::new(),
            storage_path,
        };
    };
    let rows = parse_cookie_rows_flexible(&raw, None).unwrap_or_default();
    let sites = summarize_cookie_sites(&rows);
    VideoAuthStatus {
        configured: !rows.is_empty(),
        cookie_count: rows.len(),
        authorized_sites: sites,
        storage_path,
    }
}

pub(crate) fn has_configured_video_cookies(paths: &AppPaths) -> bool {
    get_video_auth_status(paths).configured
}

pub(crate) fn read_video_cookies_for_sync(
    data_dir: &Path,
) -> Option<(String, usize, Vec<String>)> {
    let cookie_file = data_dir.join("video_cookies.txt");
    let raw = std::fs::read_to_string(&cookie_file).ok()?;
    let rows = parse_cookie_rows_flexible(&raw, None).ok()?;
    if rows.is_empty() {
        return None;
    }
    let sites = summarize_cookie_sites(&rows);
    Some((raw, rows.len(), sites))
}

pub(crate) fn merge_synced_video_cookies_to_dir(
    data_dir: &Path,
    raw_content: &str,
) -> Result<(usize, Vec<String>), String> {
    let incoming = parse_cookie_rows_flexible(raw_content, None)?;
    if incoming.is_empty() {
        return Ok((0, Vec::new()));
    }
    let cookie_file = data_dir.join("video_cookies.txt");
    let mut merged: Vec<NetscapeCookieRow> = std::fs::read_to_string(&cookie_file)
        .ok()
        .and_then(|old| parse_cookie_rows_flexible(&old, None).ok())
        .unwrap_or_default();

    for row in incoming {
        if let Some(existing) = merged.iter_mut().find(|r| {
            r.domain.eq_ignore_ascii_case(&row.domain) && r.path == row.path && r.name == row.name
        }) {
            *existing = row;
        } else {
            merged.push(row);
        }
    }

    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
    let mut out = String::from(
        "# Netscape HTTP Cookie File\n# Managed by Pure Cloud Portable Video Auth (Zero AppData)\n\n",
    );
    for r in &merged {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.domain, r.include_subdomains, r.path, r.secure, r.expires, r.name, r.value
        ));
    }
    std::fs::write(&cookie_file, out).map_err(|e| format!("写入同步 Cookie 失败: {e}"))?;
    let sites = summarize_cookie_sites(&merged);
    Ok((merged.len(), sites))
}

/// 按目标请求域名加载用户已绑定的站点 Cookie，并自动打通同站点子域/镜像域（如 cn.pornhub.com <-> www.pornhub.com、douyin.com -> iesdouyin.com、www.bilibili.com -> api.bilibili.com）
pub(crate) fn load_matching_cookies_for_domain(
    paths: &AppPaths,
    host: &str,
) -> Vec<(String, String, String)> {
    let host_lower = host.trim().trim_start_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return Vec::new();
    }
    let Ok(raw) = std::fs::read_to_string(&paths.video_cookies_file) else {
        return Vec::new();
    };
    let rows = parse_cookie_rows_flexible(&raw, None).unwrap_or_default();
    let mut matched = Vec::new();

    for row in rows {
        let dom_clean = row.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        if dom_clean.is_empty() || row.name.trim().is_empty() {
            continue;
        }

        let direct_match =
            host_lower == dom_clean || host_lower.ends_with(&format!(".{dom_clean}"));

        let effective_domain = if direct_match {
            Some(format!(".{dom_clean}"))
        } else if host_lower.ends_with("pornhub.com") && dom_clean.ends_with("pornhub.com") {
            Some(".pornhub.com".to_string())
        } else if host_lower.ends_with("iesdouyin.com")
            && (dom_clean.ends_with("douyin.com") || dom_clean.ends_with("iesdouyin.com"))
        {
            Some(".iesdouyin.com".to_string())
        } else if host_lower.ends_with("douyin.com") && dom_clean.ends_with("douyin.com") {
            Some(".douyin.com".to_string())
        } else if host_lower.ends_with("bilibili.com") && dom_clean.ends_with("bilibili.com") {
            Some(".bilibili.com".to_string())
        } else if host_lower.ends_with("tiktok.com") && dom_clean.ends_with("tiktok.com") {
            Some(".tiktok.com".to_string())
        } else if (host_lower.ends_with("youtube.com") || host_lower == "youtu.be")
            && (dom_clean == "youtube.com" || dom_clean.ends_with(".youtube.com"))
        {
            // PC-BUG-008：严禁将 .google.com 的同名 Cookie（SAPISID/SID/__Secure-3PSID 等）映射到
            // .youtube.com，否则会覆盖破坏真实的 YouTube 登录会话导致 InnerTube 返回 LOGIN_REQUIRED。
            Some(".youtube.com".to_string())
        } else {
            None
        };

        if let Some(target_dom) = effective_domain {
            matched.push((row.name, row.value, target_dom));
        }
    }

    matched
}

/// PC-BUG-008：仅读取属于 YouTube 域（`.youtube.com` / `www.youtube.com` / `m.youtube.com`）的会话 Cookie，
/// 彻底隔离 `.google.com` 同名 Cookie 覆盖污染；同名项优先保留根域 `.youtube.com` / `www.youtube.com`。
pub(crate) fn load_youtube_session_cookies(paths: &AppPaths) -> HashMap<String, String> {
    let Ok(raw) = std::fs::read_to_string(&paths.video_cookies_file) else {
        return HashMap::new();
    };
    let rows = parse_cookie_rows_flexible(&raw, None).unwrap_or_default();
    let mut ranked: HashMap<String, (u8, String)> = HashMap::new();

    for row in rows {
        let dom_clean = row.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        let rank = if dom_clean == "youtube.com" {
            3u8
        } else if dom_clean == "www.youtube.com" {
            2u8
        } else if dom_clean == "m.youtube.com" || dom_clean.ends_with(".youtube.com") {
            1u8
        } else {
            continue;
        };
        if row.name.trim().is_empty() {
            continue;
        }
        let replace = ranked
            .get(&row.name)
            .map(|(old_rank, _)| rank >= *old_rank)
            .unwrap_or(true);
        if replace {
            ranked.insert(row.name, (rank, row.value));
        }
    }

    ranked.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// 判断本地是否存在有效的 `.youtube.com` 已登录态凭证（区分真实登录态与仅访客 Cookie 或仅 `.google.com`）。
pub(crate) fn has_valid_youtube_auth_cookies(paths: &AppPaths) -> bool {
    let cks = load_youtube_session_cookies(paths);
    let has_sapisid = cks.contains_key("SAPISID")
        || cks.contains_key("__Secure-3PAPISID")
        || cks.contains_key("__Secure-1PAPISID");
    let has_session = cks.contains_key("SID")
        || cks.contains_key("__Secure-1PSID")
        || cks.contains_key("__Secure-3PSID")
        || cks.contains_key("LOGIN_INFO")
        || cks.contains_key("HSID")
        || cks.contains_key("SSID");
    has_sapisid && has_session
}

/// 判断用户是否保存了任意 YouTube/Google 相关 Cookie（用于识别未跳转到 YouTube 首页就关闭登录窗的半登录态）。
pub(crate) fn has_any_youtube_or_google_cookies(paths: &AppPaths) -> bool {
    get_video_auth_status(paths)
        .authorized_sites
        .iter()
        .any(|s| s.eq_ignore_ascii_case("YouTube"))
}

pub fn save_video_auth_cookies(
    paths: &AppPaths,
    raw_content: &str,
    site_hint: Option<&str>,
    merge_existing: bool,
) -> Result<VideoAuthStatus, String> {
    let incoming = parse_cookie_rows_flexible(raw_content, site_hint)?;
    let mut merged: Vec<NetscapeCookieRow> = if merge_existing {
        std::fs::read_to_string(&paths.video_cookies_file)
            .ok()
            .and_then(|old| parse_cookie_rows_flexible(&old, None).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    for row in incoming {
        if let Some(existing) = merged.iter_mut().find(|r| {
            r.domain.eq_ignore_ascii_case(&row.domain) && r.path == row.path && r.name == row.name
        }) {
            *existing = row;
        } else {
            merged.push(row);
        }
    }

    if let Some(parent) = paths.video_cookies_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建便携数据目录失败: {e}"))?;
    }

    let mut out = String::from("# Netscape HTTP Cookie File\n# Managed by Pure Cloud Portable Video Auth (Zero AppData)\n\n");
    for r in &merged {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.domain, r.include_subdomains, r.path, r.secure, r.expires, r.name, r.value
        ));
    }

    std::fs::write(&paths.video_cookies_file, out)
        .map_err(|e| format!("保存 video_cookies.txt 失败: {e}"))?;

    Ok(get_video_auth_status(paths))
}

pub fn import_video_cookies_file(
    paths: &AppPaths,
    source_file_path: &str,
    site_hint: Option<&str>,
    merge_existing: bool,
) -> Result<VideoAuthStatus, String> {
    let src = PathBuf::from(source_file_path.trim());
    if !src.is_file() {
        return Err(format!("未找到指定的 Cookie 文件: {}", src.display()));
    }
    let raw = std::fs::read_to_string(&src)
        .map_err(|e| format!("读取本地 Cookie 文件失败: {e}"))?;
    save_video_auth_cookies(paths, &raw, site_hint, merge_existing)
}

pub fn clear_video_auth_cookies(paths: &AppPaths) -> Result<VideoAuthStatus, String> {
    if paths.video_cookies_file.exists() {
        std::fs::remove_file(&paths.video_cookies_file)
            .map_err(|e| format!("清除 video_cookies.txt 失败: {e}"))?;
    }
    Ok(get_video_auth_status(paths))
}

/// 将内置便携登录窗口（WebView2）中的原生 Cookie（含 HttpOnly）无损合并至 `data\video_cookies.txt`
#[cfg(not(target_os = "android"))]
pub fn merge_webview_cookies_to_store(
    paths: &AppPaths,
    cookies: &[tauri::webview::Cookie<'static>],
) -> Result<VideoAuthStatus, String> {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_794_600_000);
    let default_session_exp = now_secs + 45 * 86400;

    let mut merged: Vec<NetscapeCookieRow> = std::fs::read_to_string(&paths.video_cookies_file)
        .ok()
        .and_then(|old| parse_cookie_rows_flexible(&old, None).ok())
        .unwrap_or_default();

    for c in cookies {
        let name = c.name().trim();
        if name.is_empty() || name.contains('\t') || name.contains('\n') {
            continue;
        }
        let Some(raw_dom) = c
            .domain()
            .map(|d| d.trim().trim_start_matches('.'))
            .filter(|d| !d.is_empty())
        else {
            continue;
        };

        let (domain, include_subdomains) = if name.starts_with("__Host-") {
            (raw_dom.to_string(), "FALSE".to_string())
        } else {
            (format!(".{raw_dom}"), "TRUE".to_string())
        };

        let path = c
            .path()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .unwrap_or("/")
            .to_string();

        // 处理过期时间：若服务端明确下发了已过期时间戳（用于撤销旧 Cookie），同步从本地移除
        let expires = match c.expires_datetime() {
            Some(dt) => {
                let ts = dt.unix_timestamp();
                if ts <= now_secs as i64 {
                    merged.retain(|r| {
                        !(r.domain.eq_ignore_ascii_case(&domain)
                            && r.path == path
                            && r.name == name)
                    });
                    continue;
                }
                ts as u64
            }
            None => default_session_exp,
        };

        let value: String = c
            .value()
            .chars()
            .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
            .collect();

        let secure = if c.secure().unwrap_or(false) {
            "TRUE"
        } else {
            "FALSE"
        }
        .to_string();

        let row = NetscapeCookieRow {
            domain,
            include_subdomains,
            path,
            secure,
            expires,
            name: name.to_string(),
            value,
        };

        if let Some(existing) = merged.iter_mut().find(|r| {
            r.domain.eq_ignore_ascii_case(&row.domain) && r.path == row.path && r.name == row.name
        }) {
            *existing = row;
        } else {
            merged.push(row);
        }
    }

    if let Some(parent) = paths.video_cookies_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建便携数据目录失败: {e}"))?;
    }

    let mut out = String::from(
        "# Netscape HTTP Cookie File\n# Managed by Pure Cloud Portable Video Auth (Zero AppData)\n\n",
    );
    for r in &merged {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.domain, r.include_subdomains, r.path, r.secure, r.expires, r.name, r.value
        ));
    }

    std::fs::write(&paths.video_cookies_file, out)
        .map_err(|e| format!("保存 video_cookies.txt 失败: {e}"))?;

    Ok(get_video_auth_status(paths))
}

#[cfg(windows)]
fn stage_session_cookies_file(paths: &AppPaths, work_dir: &Path) -> Option<PathBuf> {
    if !paths.video_cookies_file.is_file() {
        return None;
    }
    let status = get_video_auth_status(paths);
    if !status.configured {
        return None;
    }
    let dst = work_dir.join("session_cookies.txt");
    if std::fs::copy(&paths.video_cookies_file, &dst).is_ok() {
        Some(dst)
    } else {
        None
    }
}

#[cfg(windows)]
fn detect_js_runtime_arg(paths: &AppPaths) -> Option<String> {
    let policy = crate::paths::SandboxPolicy::current_or_disabled();
    detect_js_runtime_arg_with_policy(paths, &policy)
}

/// 探测 yt-dlp 所需的外部 JS 运行时：
/// - 沙盒模式下严格限定于沙盒 `paths.bin_dir`，彻底禁用硬编码 `开发机运行时` 及宿主机 `PATH` 逃逸探测。
/// - 非沙盒模式下保持原有探测顺序不变。
#[cfg(windows)]
pub fn detect_js_runtime_arg_with_policy(
    paths: &AppPaths,
    policy: &crate::paths::SandboxPolicy,
) -> Option<String> {
    let deno_in_bin = paths.bin_dir.join("deno.exe");
    if deno_in_bin.is_file() && policy.validate_sandbox_binary_path(&deno_in_bin) {
        return Some(format!("deno:{}", deno_in_bin.to_string_lossy()));
    }
    let node_in_bin = paths.bin_dir.join("node.exe");
    if node_in_bin.is_file() && policy.validate_sandbox_binary_path(&node_in_bin) {
        return Some(format!("node:{}", node_in_bin.to_string_lossy()));
    }
    if policy.is_enabled() {
        return None;
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let d = dir.join("deno.exe");
            if d.is_file() {
                return Some(format!("deno:{}", d.to_string_lossy()));
            }
            let n = dir.join("node.exe");
            if n.is_file() {
                return Some(format!("node:{}", n.to_string_lossy()));
            }
        }
    }
    None
}

/// 手动从本地路径导入 `yt-dlp.exe` 或 `ffmpeg.exe` 至 `data\bin`（按用户隔离 写入）
pub fn import_local_media_binary(
    paths: &AppPaths,
    tool_name: &str,
    source_file_path: &str,
) -> Result<MediaToolchainStatus, String> {
    #[cfg(not(windows))]
    {
        let _ = (paths, tool_name, source_file_path);
        return Err("移动端无需导入 Windows 便携二进制工具".to_string());
    }

    #[cfg(windows)]
    {
        let src = PathBuf::from(source_file_path.trim());
        if !src.is_file() {
            return Err(format!("未找到指定的本地可执行文件: {}", src.display()));
        }
        let meta = std::fs::metadata(&src).map_err(|e| format!("读取文件信息失败: {e}"))?;
        if meta.len() < 64 * 1024 {
            return Err("所选文件体积过小，不是有效的可执行工具".to_string());
        }

        std::fs::create_dir_all(&paths.bin_dir)
            .map_err(|e| format!("创建 data/bin 目录失败: {e}"))?;

        let dst_name = match tool_name.trim().to_ascii_lowercase().as_str() {
            "yt-dlp" | "ytdlp" | "yt-dlp.exe" => "yt-dlp.exe",
            "ffmpeg" | "ffmpeg.exe" => "ffmpeg.exe",
            "ffprobe" | "ffprobe.exe" => "ffprobe.exe",
            other => return Err(format!("不支持的工具标识: {other}")),
        };

        let dst = paths.bin_dir.join(dst_name);
        std::fs::copy(&src, &dst).map_err(|e| format!("复制工具到 data/bin 失败: {e}"))?;
        Ok(check_media_toolchain(paths))
    }
}

/// 一键按官方已知发布源受控下载便携版 `yt-dlp.exe` 与 `ffmpeg.exe` 到 `data/bin`
pub async fn install_portable_media_toolchain(
    ol_manager: &Arc<Mutex<OpenListManager>>,
    install_ffmpeg: bool,
) -> Result<MediaToolchainStatus, String> {
    #[cfg(not(windows))]
    {
        let _ = (ol_manager, install_ffmpeg);
        return Err(
            "Android 端仅支持公开音视频直链入盘；网页视频混流工具链请在 Windows 桌面端一键配置"
                .to_string(),
        );
    }

    #[cfg(windows)]
    {
        let (paths, resolved_proxy) = {
            let mgr = ol_manager.lock().await;
            (mgr.paths.clone(), mgr.resolved_proxy.clone())
        };
        std::fs::create_dir_all(&paths.bin_dir)
            .map_err(|e| format!("创建 data/bin 失败: {e}"))?;
        std::fs::create_dir_all(&paths.temp_dir)
            .map_err(|e| format!("创建 data/temp 失败: {e}"))?;

        let client = build_routed_http_client(OFFICIAL_YTDLP_WIN_URL, &resolved_proxy, 12, None)?;

        // 1. 若 yt-dlp.exe 尚未就绪，下载并校验 PE 可执行头后移入 data/bin
        let ytdlp_dst = paths.bin_dir.join("yt-dlp.exe");
        if !ytdlp_dst.is_file() {
            let tmp_guard = TempWorkDirGuard::create(&paths.temp_dir, "dl_ytdlp")?;
            let tmp_exe = tmp_guard.dir.join("yt-dlp.exe");
            download_url_to_temp_file(&client, OFFICIAL_YTDLP_WIN_URL, &tmp_exe).await?;
            verify_windows_pe_header(&tmp_exe)?;
            std::fs::copy(&tmp_exe, &ytdlp_dst)
                .map_err(|e| format!("落盘 yt-dlp.exe 至 data/bin 失败: {e}"))?;
        }

        // 2. 若请求同时配置 ffmpeg.exe 且尚未就绪，下载便携 zip 至 data/temp 解压提取后立即清除临时包
        let ffmpeg_dst = paths.bin_dir.join("ffmpeg.exe");
        if install_ffmpeg && !ffmpeg_dst.is_file() {
            let tmp_guard = TempWorkDirGuard::create(&paths.temp_dir, "dl_ffmpeg")?;
            let zip_file = tmp_guard.dir.join("ffmpeg_win64.zip");
            let extract_dir = tmp_guard.dir.join("extracted");
            std::fs::create_dir_all(&extract_dir)
                .map_err(|e| format!("创建临时解压目录失败: {e}"))?;

            download_url_to_temp_file(&client, OFFICIAL_FFMPEG_WIN_ZIP_URL, &zip_file).await?;

            // 使用 Windows 10/11 内置系统 tar.exe 无窗口受控解压
            {
                use std::os::windows::process::CommandExt;
                let job = WinJobObject::new().ok();
                let mut cmd = std::process::Command::new("tar.exe");
                cmd.args([
                    "-xf",
                    &zip_file.to_string_lossy(),
                    "-C",
                    &extract_dir.to_string_lossy(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);

                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("调用系统解压组件提取 ffmpeg 失败: {e}"))?;
                if let Some(ref j) = job {
                    let _ = j.assign_child(&child);
                }
                let status = child
                    .wait()
                    .map_err(|e| format!("等待 ffmpeg 解压完成失败: {e}"))?;
                if !status.success() {
                    return Err("解压便携版 ffmpeg 压缩包失败，请重试或使用「手动导入本地文件」".to_string());
                }
            }

            let found_ffmpeg = find_file_recursive(&extract_dir, "ffmpeg.exe")
                .ok_or_else(|| "在下载包中未定位到 ffmpeg.exe".to_string())?;
            verify_windows_pe_header(&found_ffmpeg)?;
            std::fs::copy(&found_ffmpeg, &ffmpeg_dst)
                .map_err(|e| format!("写入 data/bin/ffmpeg.exe 失败: {e}"))?;

            if let Some(found_probe) = find_file_recursive(&extract_dir, "ffprobe.exe") {
                let _ = std::fs::copy(&found_probe, paths.bin_dir.join("ffprobe.exe"));
            }
        }

        Ok(check_media_toolchain(&paths))
    }
}

#[cfg(windows)]
async fn download_url_to_temp_file(
    client: &reqwest::Client,
    url: &str,
    dst: &Path,
) -> Result<(), String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("连接官方组件源失败（若处于无代理环境请检查网络或手动导入）: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载便携组件返回 HTTP {}", resp.status()));
    }
    let mut file = tokio::fs::File::create(dst)
        .await
        .map_err(|e| format!("创建临时下载文件失败: {e}"))?;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("下载便携组件数据流中断: {e}"))?;
        file.write_all(&bytes)
            .await
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
    }
    file.flush()
        .await
        .map_err(|e| format!("刷新临时文件缓冲失败: {e}"))?;
    Ok(())
}

#[cfg(windows)]
fn verify_windows_pe_header(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("校验可执行文件失败: {e}"))?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|_| "下载的可执行文件不完整".to_string())?;
    if &magic != b"MZ" {
        return Err("二进制文件头校验未通过 (非有效 Windows PE 文件)".to_string());
    }
    Ok(())
}

#[cfg(windows)]
fn find_file_recursive(dir: &Path, target_name_lower: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, target_name_lower) {
                return Some(found);
            }
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if name.eq_ignore_ascii_case(target_name_lower) {
                return Some(p);
            }
        }
    }
    None
}

// ============================================================================
// 合规安全检查与视频元数据解析
// ============================================================================

pub fn is_direct_media_file_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let path_lower = parsed.path().to_ascii_lowercase();
    const MEDIA_EXTS: &[&str] = &[
        ".mp4", ".m4v", ".mov", ".webm", ".mkv", ".m4a", ".mp3", ".aac", ".flac", ".wav", ".ogg",
    ];
    MEDIA_EXTS.iter().any(|ext| path_lower.ends_with(ext))
}

/// PC-BUG-006：识别 yt-dlp 因版本过旧无法解算 YouTube 播放器 JS 挑战（n / signature）的典型 stderr。
/// 实测 2026.10.26 版对播放器 `4478f82b` 报 `n challenge solving failed` → `Only images are available`，
/// 升级至 2026.12.06 后同一链接立即恢复 1080p。
pub(crate) fn ytdlp_stderr_suggests_outdated(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("n challenge solving failed")
        || lower.contains("error solving n challenge")
        || lower.contains("signature solving failed")
        || lower.contains("error solving sig challenge")
        || lower.contains("only images are available")
}

fn check_video_compliance_error(raw_err: &str, has_user_cookies: bool) -> String {
    let lower = raw_err.to_ascii_lowercase();
    if lower.contains("drm") || raw_err.contains("数字版权") {
        return "该视频受 DRM 加密保护，PureCloud 暂不支持解析。"
            .to_string();
    }

    // 精准识别抖音无 Cookie 会话拦截（Fresh cookies ... are needed）
    if lower.contains("fresh cookies") || (lower.contains("douyin") && lower.contains("cookie")) {
        return "解析抖音高清无水印视频需要浏览器会话凭证。请点击下方「弹出内置窗口一键登录」选择『抖音』，扫码或等待页面加载后直接关闭登录窗口，即可全自动绑定并解析！"
            .to_string();
    }

    // PC-BUG-006：yt-dlp 明确报告已绑定的账号 Cookie 已被浏览器轮换失效（而非“未登录”）
    if lower.contains("cookies are no longer valid") || lower.contains("likely been rotated") {
        return "已绑定的站点登录 Cookie 已失效（在浏览器中继续使用该账号会让 YouTube 轮换并作废旧 Cookie）。请点击下方「弹出内置窗口一键登录」重新登录，登录完成后直接关闭窗口即可自动更新凭证；请勿从正在使用的浏览器复制 Cookie。"
            .to_string();
    }

    // PC-BUG-006：YouTube 播放器 JS 签名/n 挑战解算失败 = 便携 yt-dlp 版本过旧（已登录也只剩封面图）
    if ytdlp_stderr_suggests_outdated(raw_err) {
        return "YouTube 已更新播放器签名算法，当前便携 yt-dlp 版本过旧且自动升级未成功（只能拿到封面图）。请确认 VPN 可访问 GitHub 后重新解析，或点击「一键配置便携工具链」更新 yt-dlp。"
            .to_string();
    }

    // 精准识别 YouTube / TikTok / Pornhub 等因共享代理匿名请求或年龄确认而要求登录身份
    let is_signin_required = lower.contains("sign in to confirm")
        || lower.contains("use --cookies")
        || lower.contains("sign in to view")
        || lower.contains("login required")
        || lower.contains("confirm your age")
        || lower.contains("age-restricted")
        || raw_err.contains("请先登录");

    if is_signin_required {
        if has_user_cookies {
            return "当前尚未登录该站点或登录态已过期（Sign in required）。请点击下方「弹出内置窗口一键登录」登录您的 YouTube Premium / 对应站点账号，关闭登录窗口即可自动同步并重新解析！"
                .to_string();
        } else {
            return "站点要求验证账号登录身份（如共享 VPN 节点访问 YouTube 或年龄确认）。请点击下方「弹出内置窗口一键登录」直接登录您的 YouTube Premium / 对应站点账号，关闭窗口即自动完成绑定！"
                .to_string();
        }
    }

    if lower.contains("captcha")
        || lower.contains("recaptcha")
        || lower.contains("hcaptcha")
        || lower.contains("turnstile")
        || lower.contains("verify you are human")
        || lower.contains("not a bot")
        || raw_err.contains("验证码")
        || raw_err.contains("人机验证")
    {
        return "目标网站触发了人机验证，PureCloud 不会绕过验证；可先登录后再试。"
            .to_string();
    }

    if lower.contains("members-only")
        || lower.contains("subscriber")
        || lower.contains("paywall")
        || lower.contains("payment")
        || lower.contains("premium")
        || raw_err.contains("付费")
        || raw_err.contains("会员专享")
    {
        if has_user_cookies {
            return "该视频需要对应频道的专属付费会员权限，当前已绑定的账号暂无访问权限。".to_string();
        } else {
            return "该视频属于会员/订阅专享内容。若您已开通 YouTube Premium 或对应会员，请点击下方「弹出内置窗口一键登录」登录账号后重试。"
                .to_string();
        }
    }

    let error_lines: Vec<&str> = raw_err
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("ERROR:"))
        .collect();
    if error_lines.is_empty() {
        format!("解析视频信息失败: {}", raw_err.trim())
    } else {
        format!("解析视频信息失败: {}", error_lines.join("\n"))
    }
}

/// 通过 Rust 分流代理 + 防盗链 Referer 预抓取视频缩略图并编码为内联 Base64 Data URI，
/// 彻底解决主窗口 WebView2 直连模式下 Pornhub (`phncdn.com`)、TikTok、B站、抖音等封面图被墙或防盗链裂图问题
async fn fetch_thumbnail_as_data_uri(
    thumb_url: &str,
    page_url: &str,
    resolved_proxy: &ResolvedProxy,
) -> String {
    let trimmed = thumb_url.trim();
    if trimmed.is_empty() || trimmed.starts_with("data:") {
        return trimmed.to_string();
    }
    let Ok(client) = build_routed_http_client(trimmed, resolved_proxy, 4, Some(6)) else {
        return String::new();
    };
    let Ok(resp) = client
        .get(trimmed)
        .header(reqwest::header::REFERER, page_url)
        .header(
            reqwest::header::ACCEPT,
            "image/webp,image/jpeg,image/png,image/*,*/*;q=0.8",
        )
        .send()
        .await
    else {
        return String::new();
    };
    if !resp.status().is_success() {
        return String::new();
    }

    let raw_ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let Ok(bytes) = resp.bytes().await else {
        return String::new();
    };
    if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
        return String::new();
    }

    let mime = if raw_ct.starts_with("image/") {
        raw_ct
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png".to_string()
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp".to_string()
    } else {
        "image/jpeg".to_string()
    };

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    format!("data:{mime};base64,{b64}")
}

pub(crate) fn check_video_compliance_error_pub(raw_err: &str, has_user_cookies: bool) -> String {
    check_video_compliance_error(raw_err, has_user_cookies)
}

pub(crate) async fn fetch_thumbnail_data_uri_pub(
    thumb_url: &str,
    page_url: &str,
    resolved_proxy: &ResolvedProxy,
) -> String {
    fetch_thumbnail_as_data_uri(thumb_url, page_url, resolved_proxy).await
}

pub fn is_douyin_video_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    host == "douyin.com"
        || host.ends_with(".douyin.com")
        || host == "iesdouyin.com"
        || host.ends_with(".iesdouyin.com")
}

#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DouyinStreamVariant {
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub size: u64,
    pub url: String,
}

#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone, Deserialize)]
struct DouyinCapturePayload {
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub uploader: String,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub thumbnail: String,
    #[serde(default)]
    pub streams: Vec<DouyinStreamVariant>,
    #[serde(default)]
    pub aweme_detail: Option<serde_json::Value>,
}

#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone)]
struct CachedDouyinMedia {
    pub title: String,
    pub uploader: String,
    pub duration_secs: Option<f64>,
    pub thumbnail_url: String,
    pub streams: Vec<DouyinStreamVariant>,
    pub aweme_detail: Option<serde_json::Value>,
    pub cached_at: std::time::Instant,
}

#[cfg(not(target_os = "android"))]
fn douyin_stream_cache() -> &'static std::sync::Mutex<HashMap<String, CachedDouyinMedia>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, CachedDouyinMedia>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

#[cfg(not(target_os = "android"))]
fn douyin_probe_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(not(target_os = "android"))]
const DOUYIN_CAPTURE_INIT_JS: &str = r#"
(function () {
  if (window !== window.top) return;
  try {
    Object.defineProperty(HTMLMediaElement.prototype, 'muted', { get: function() { return true; }, set: function() {} });
    Object.defineProperty(HTMLMediaElement.prototype, 'volume', { get: function() { return 0; }, set: function() {} });
    HTMLMediaElement.prototype.play = function() { return Promise.resolve(); };
  } catch (_) {}

  var reported = false;
  function sendCapture(obj) {
    if (reported) return;
    reported = true;
    try {
      var dataStr = encodeURIComponent(JSON.stringify(obj));
      window.location.replace('https://cg-douyin-capture.local/result?d=' + dataStr);
    } catch (_) {}
  }

  function pickHttpsUrl(urlList) {
    if (!Array.isArray(urlList) || urlList.length === 0) return '';
    for (var i = 0; i < urlList.length; i++) {
      var u = String(urlList[i] || '');
      if (u.indexOf('https://www.douyinvod.com') === 0 || u.indexOf('https://v') === 0) return u;
    }
    for (var j = 0; j < urlList.length; j++) {
      var u2 = String(urlList[j] || '');
      if (u2.indexOf('https://') === 0) return u2;
    }
    return String(urlList[0] || '');
  }

  function extractFromAwemeDetail(detail) {
    if (!detail) return false;
    var rawImages = Array.isArray(detail.images)
      ? detail.images
      : (detail.image_post_info && Array.isArray(detail.image_post_info.images))
        ? detail.image_post_info.images
        : (detail.imagePostInfo && Array.isArray(detail.imagePostInfo.images))
          ? detail.imagePostInfo.images
          : null;
    function compactVideoObj(iv) {
      if (!iv || typeof iv !== 'object') return null;
      var pa = iv.play_addr || iv.playAddr || null;
      var brList = Array.isArray(iv.bit_rate) ? iv.bit_rate.slice(0, 3).map(function(b) {
        var bpa = b && (b.play_addr || b.playAddr);
        return bpa ? { play_addr: { url_list: Array.isArray(bpa.url_list) ? bpa.url_list.slice(0, 2) : (Array.isArray(bpa.urlList) ? bpa.urlList.slice(0, 2) : []), width: bpa.width, height: bpa.height, data_size: bpa.data_size, uri: bpa.uri } } : null;
      }).filter(Boolean) : [];
      var brCamel = Array.isArray(iv.bitRateList) ? iv.bitRateList.slice(0, 3).map(function(b) {
        var arr = Array.isArray(b && b.playAddr) ? b.playAddr : (b && b.playAddr ? [b.playAddr] : []);
        return { playAddr: arr.slice(0, 2).map(function(p) { return typeof p === 'string' ? p : { src: p && p.src, url: p && p.url }; }) };
      }) : [];
      return {
        width: iv.width,
        height: iv.height,
        duration: iv.duration,
        vid: iv.vid,
        url_list: Array.isArray(iv.url_list) ? iv.url_list.slice(0, 2) : (Array.isArray(iv.urlList) ? iv.urlList.slice(0, 2) : []),
        play_addr: pa && !Array.isArray(pa) ? { url_list: Array.isArray(pa.url_list) ? pa.url_list.slice(0, 2) : (Array.isArray(pa.urlList) ? pa.urlList.slice(0, 2) : []), width: pa.width, height: pa.height, data_size: pa.data_size, uri: pa.uri } : null,
        playAddr: Array.isArray(pa) ? pa.slice(0, 2) : null,
        bit_rate: brList,
        bitRateList: brCamel,
        cover: iv.cover && Array.isArray(iv.cover.url_list) ? { url_list: iv.cover.url_list.slice(0, 1) } : null
      };
    }
    if (rawImages && rawImages.length > 0) {
      var compactImages = [];
      for (var k = 0; k < rawImages.length; k++) {
        var img = rawImages[k] || {};
        var entry = {
          clip_type: img.clip_type !== undefined ? img.clip_type : img.clipType,
          live_photo_type: img.live_photo_type !== undefined ? img.live_photo_type : img.livePhotoType,
          is_live_photo: img.is_live_photo !== undefined ? img.is_live_photo : (img.isLivePhoto || img.livePhoto),
          media_type: img.media_type !== undefined ? img.media_type : img.mediaType,
          url_list: Array.isArray(img.url_list) ? img.url_list.slice(0, 3) : (Array.isArray(img.urlList) ? img.urlList.slice(0, 3) : []),
          download_url_list: Array.isArray(img.download_url_list) ? img.download_url_list.slice(0, 2) : []
        };
        var iv = img.video || img.video_info || img.videoInfo || img.live_photo_video || img.livePhotoVideo || (img.live_photo && img.live_photo.video) || (img.livePhoto && img.livePhoto.video) || null;
        if (iv && typeof iv === 'object') {
          entry.video = compactVideoObj(iv);
        }
        compactImages.push(entry);
      }
      var topVideo = detail.video && typeof detail.video === 'object' ? compactVideoObj(detail.video) : null;
      var topLive = detail.image_info && detail.image_info.live_photo ? {
        live_photo: typeof detail.image_info.live_photo === 'object' ? {
          video: compactVideoObj(detail.image_info.live_photo.video)
        } : detail.image_info.live_photo
      } : null;
      sendCapture({
        ok: true,
        title: String(detail.desc || document.title || 'Douyin_Media').trim(),
        uploader: String((detail.author && detail.author.nickname) || '').trim(),
        duration_secs: null,
        thumbnail: '',
        streams: [],
        aweme_detail: {
          aweme_id: detail.aweme_id,
          aweme_type: detail.aweme_type,
          desc: detail.desc,
          author: detail.author ? { nickname: detail.author.nickname } : null,
          images: compactImages,
          video: topVideo,
          image_info: topLive
        }
      });
      return true;
    }
    if (!detail.video) return false;
    var streams = [];
    var seen = {};
    if (Array.isArray(detail.video.bit_rate)) {
      for (var i = 0; i < detail.video.bit_rate.length; i++) {
        var br = detail.video.bit_rate[i];
        var pa = br && br.play_addr;
        var u = pa ? pickHttpsUrl(pa.url_list) : '';
        if (u && !seen[u]) {
          seen[u] = true;
          streams.push({
            width: Number(pa.width || detail.video.width || 0),
            height: Number(pa.height || detail.video.height || 0),
            size: Number(pa.data_size || 0),
            url: u
          });
        }
      }
    }
    if (detail.video.play_addr) {
      var fallbackUrl = pickHttpsUrl(detail.video.play_addr.url_list);
      if (fallbackUrl && !seen[fallbackUrl]) {
        seen[fallbackUrl] = true;
        streams.push({
          width: Number(detail.video.play_addr.width || detail.video.width || 0),
          height: Number(detail.video.play_addr.height || detail.video.height || 0),
          size: Number(detail.video.play_addr.data_size || 0),
          url: fallbackUrl
        });
      }
    }
    if (streams.length === 0) return false;
    var cover = '';
    if (detail.video.cover && Array.isArray(detail.video.cover.url_list)) {
      cover = pickHttpsUrl(detail.video.cover.url_list);
    } else if (detail.video.origin_cover && Array.isArray(detail.video.origin_cover.url_list)) {
      cover = pickHttpsUrl(detail.video.origin_cover.url_list);
    }
    var dur = detail.video.duration ? Number(detail.video.duration) / 1000.0 : null;
    sendCapture({
      ok: true,
      title: String(detail.desc || document.title || 'Douyin_Video').trim(),
      uploader: String((detail.author && detail.author.nickname) || '').trim(),
      duration_secs: dur,
      thumbnail: cover,
      streams: streams
    });
    return true;
  }

  function inspectJsonText(txt) {
    if (!txt) return;
    if (txt.indexOf('aweme_detail') === -1 && txt.indexOf('aweme_list') === -1 && txt.indexOf('item_list') === -1) return;
    try {
      var parsed = JSON.parse(txt);
      if (parsed && parsed.aweme_detail) {
        extractFromAwemeDetail(parsed.aweme_detail);
      } else if (parsed && Array.isArray(parsed.aweme_list) && parsed.aweme_list.length === 1) {
        extractFromAwemeDetail(parsed.aweme_list[0]);
      } else if (parsed && Array.isArray(parsed.item_list) && parsed.item_list.length === 1) {
        extractFromAwemeDetail(parsed.item_list[0]);
      }
    } catch (_) {}
  }

  var origFetch = window.fetch;
  if (origFetch) {
    window.fetch = function () {
      return origFetch.apply(this, arguments).then(function (resp) {
        try {
          var u = (resp && resp.url) ? String(resp.url) : '';
          if (u.indexOf('/aweme/v1/web/aweme/detail') !== -1 || u.indexOf('/aweme/slidesinfo') !== -1) {
            resp.clone().text().then(inspectJsonText).catch(function () {});
          }
        } catch (_) {}
        return resp;
      });
    };
  }

  var origOpen = XMLHttpRequest.prototype.open;
  var origSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function (method, url) {
    this.__cg_url = String(url || '');
    return origOpen.apply(this, arguments);
  };
  XMLHttpRequest.prototype.send = function () {
    this.addEventListener('load', function () {
      try {
        if (this.__cg_url && (this.__cg_url.indexOf('/aweme/v1/web/aweme/detail') !== -1 || this.__cg_url.indexOf('/aweme/slidesinfo') !== -1)) {
          inspectJsonText(this.responseText);
        }
      } catch (_) {}
    });
    return origSend.apply(this, arguments);
  };

  var ticks = 0;
  var timer = setInterval(function () {
    if (reported) {
      clearInterval(timer);
      return;
    }
    ticks++;
    try {
      var cap = document.querySelector('#captcha_container, .captcha_verify_container, .secsdk-captcha-drag-wrapper');
      if (cap && cap.offsetWidth > 10 && cap.offsetHeight > 10) {
        clearInterval(timer);
        sendCapture({ ok: false, error: 'CAPTCHA' });
        return;
      }

      var sources = document.querySelectorAll('video source, video');
      var domStreams = [];
      var domSeen = {};
      for (var i = 0; i < sources.length; i++) {
        var s = sources[i].src || sources[i].getAttribute('src') || '';
        if ((s.indexOf('https://') === 0 || s.indexOf('http://') === 0) && s.indexOf('blob:') !== 0 && !domSeen[s]) {
          domSeen[s] = true;
          domStreams.push({ width: 1080, height: 1920, size: 0, url: s });
        }
      }
      if (domStreams.length > 0 && ticks >= 3) {
        var h1 = document.querySelector('h1');
        var rawTitle = (h1 && h1.textContent) ? h1.textContent : document.title.replace(/\s*-\s*抖音.*$/, '');
        var vidEl = document.querySelector('video');
        var dur = (vidEl && Number.isFinite(vidEl.duration) && vidEl.duration > 0) ? vidEl.duration : null;
        clearInterval(timer);
        sendCapture({
          ok: true,
          title: String(rawTitle || 'Douyin_Video').trim(),
          uploader: '',
          duration_secs: dur,
          thumbnail: (vidEl && vidEl.poster) ? String(vidEl.poster) : '',
          streams: domStreams
        });
        return;
      }
    } catch (_) {}

    if (ticks >= 24) {
      clearInterval(timer);
      sendCapture({ ok: false, error: 'NEED_LOGIN' });
    }
  }, 350);
})();
"#;

#[cfg(not(target_os = "android"))]
async fn resolve_douyin_media_via_webview(
    app: &tauri::AppHandle,
    paths: &AppPaths,
    clean_url: &str,
) -> Result<CachedDouyinMedia, String> {
    use tauri::Manager;

    if let Ok(guard) = douyin_stream_cache().lock() {
        if let Some(cached) = guard.get(clean_url) {
            if cached.cached_at.elapsed() < std::time::Duration::from_secs(600)
                && (!cached.streams.is_empty() || cached.aweme_detail.is_some())
            {
                return Ok(cached.clone());
            }
        }
    }

    let _serial_guard = douyin_probe_mutex().lock().await;

    if let Some(old_win) = app.get_webview_window("cg-douyin-probe") {
        let _ = old_win.destroy();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }

    let target_url =
        tauri::Url::parse(clean_url).map_err(|e| format!("抖音链接格式无效: {e}"))?;
    let profile_dir = paths.webview_dir.join("video_auth_direct");
    let _ = std::fs::create_dir_all(&profile_dir);

    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let tx_cell = std::sync::Mutex::new(Some(tx));

    let probe_win = tauri::WebviewWindowBuilder::new(
        app,
        "cg-douyin-probe",
        tauri::WebviewUrl::External(target_url),
    )
    .title("PureCloud Douyin Probe")
    .inner_size(1280.0, 800.0)
    .visible(false)
    .focused(false)
    .skip_taskbar(true)
    .data_directory(profile_dir)
    .initialization_script(DOUYIN_CAPTURE_INIT_JS)
    .on_navigation(move |nav_url| {
        if nav_url.host_str() == Some("cg-douyin-capture.local") {
            for (k, v) in nav_url.query_pairs() {
                if k == "d" {
                    if let Ok(mut guard) = tx_cell.lock() {
                        if let Some(sender) = guard.take() {
                            let _ = sender.send(v.into_owned());
                        }
                    }
                    break;
                }
            }
            return false;
        }
        true
    })
    .build()
    .map_err(|e| format!("启动内置抖音解析器失败: {e}"))?;

    let waited = tokio::time::timeout(std::time::Duration::from_secs(11), rx).await;

    // 顺手在独立线程同步探测窗口最新访客 Cookie 到便携文件，随后销毁隐藏窗口
    {
        let win_for_ck = probe_win.clone();
        let paths_for_ck = paths.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(cks) = win_for_ck.cookies() {
                let _ = merge_webview_cookies_to_store(&paths_for_ck, &cks);
            }
            let _ = win_for_ck.destroy();
        })
        .await;
    }

    let raw_json = waited
        .map_err(|_| {
            "抖音页面响应超时。请点击下方「弹出内置窗口一键登录」选择『抖音』扫码登录后重试。"
                .to_string()
        })?
        .map_err(|_| "抖音解析通道意外中断，请重试".to_string())?;

    let payload: DouyinCapturePayload = serde_json::from_str(&raw_json)
        .map_err(|e| format!("解析抖音视频流元数据失败: {e}"))?;

    if !payload.ok || (payload.streams.is_empty() && payload.aweme_detail.is_none()) {
        if payload.error == "CAPTCHA" {
            return Err(
                "抖音触发了访问验证，PureCloud 不会绕过验证；请先登录抖音后再试。"
                    .to_string(),
            );
        }
        return Err(
            "该抖音作品需要登录账号后才能浏览高清流。请点击下方「弹出内置窗口一键登录」选择『抖音』扫码登录，关闭窗口后即可自动解析！"
                .to_string(),
        );
    }

    let resolved = CachedDouyinMedia {
        title: if payload.title.trim().is_empty() {
            "抖音视频".to_string()
        } else {
            payload.title.trim().to_string()
        },
        uploader: payload.uploader.trim().to_string(),
        duration_secs: payload.duration_secs,
        thumbnail_url: payload.thumbnail.trim().to_string(),
        streams: payload.streams,
        aweme_detail: payload.aweme_detail,
        cached_at: std::time::Instant::now(),
    };

    if let Ok(mut guard) = douyin_stream_cache().lock() {
        guard.insert(clean_url.to_string(), resolved.clone());
    }

    Ok(resolved)
}

/// 针对国内主流短视频平台短链（`v.douyin.com` / `v.kuaishou.com` / `v.kuaishouapp.com` / `xhslink.com` / `b23.tv`）执行极速直连预展开
async fn expand_douyin_short_link_if_needed(url_str: &str) -> String {
    let normalized = normalize_video_page_url(url_str);
    let Ok(parsed) = Url::parse(&normalized) else {
        return normalized;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let is_domestic_short = matches!(
        host.as_str(),
        "v.douyin.com"
            | "v.kuaishou.com"
            | "v.kuaishouapp.com"
            | "xhslink.com"
            | "xhslink.cn"
            | "b23.tv"
            | "bili2233.cn"
    );
    if !is_domestic_short {
        return normalized;
    }

    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_millis(2200))
        .timeout(std::time::Duration::from_millis(3500))
        .user_agent("Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1")
        .build()
    else {
        return normalized;
    };

    if let Ok(resp) = client.get(&normalized).send().await {
        if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
            if let Ok(loc_str) = loc.to_str() {
                if let Ok(joined) = parsed.join(loc_str.trim()) {
                    return normalize_video_page_url(joined.as_str());
                }
            }
        }
    }
    normalized
}

/// Reserve space for conflict suffixes, sidecars and temporary upload prefixes.
/// Android limits each pathname component in bytes, not Unicode characters.
pub(crate) fn media_file_name(title: &str, suffix: &str) -> String {
    use sha2::{Digest, Sha256};
    let safe = sanitize_cross_cloud_name(title);
    let stem = if safe.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
        &safe[..safe.len() - suffix.len()]
    } else {
        &safe
    };
    let stem = if stem.trim_matches([' ', '.']).is_empty() { "media" } else { stem };
    const BUDGET: usize = 180;
    if stem.len() + suffix.len() <= BUDGET {
        return format!("{stem}{suffix}");
    }
    let tag = format!("{:x}", Sha256::digest(stem.as_bytes()));
    let mut end = BUDGET.saturating_sub(suffix.len() + 11);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}-{}{suffix}", stem[..end].trim_end_matches([' ', '.']), &tag[..10])
}

/// 解析视频网页或直链元数据（海外源在无 VPN 时 `<1s` 快速拦截提示）
pub async fn inspect_video_url(
    #[cfg(not(target_os = "android"))] app: Option<&tauri::AppHandle>,
    #[cfg(target_os = "android")] _app: Option<()>,
    ol_manager: &Arc<Mutex<OpenListManager>>,
    raw_url: &str,
) -> Result<VideoInspectResult, String> {
    let clean_url = expand_douyin_short_link_if_needed(raw_url).await;
    let parsed = Url::parse(&clean_url).map_err(|e| format!("视频链接格式无效: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("仅支持 HTTP / HTTPS 公开视频链接".to_string());
    }

    let (paths, resolved_proxy, gdrive_ok) = {
        let mgr = ol_manager.lock().await;
        (
            mgr.paths.clone(),
            mgr.resolved_proxy.clone(),
            mgr.gdrive_status.reachable,
        )
    };

    let is_overseas = is_overseas_url_requiring_vpn(&clean_url);
    if is_overseas {
        // 严格复用 <1s 快速预检，无有效 VPN 立即返回提示，绝不触发 30~90 秒 TCP 挂起
        fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
    }

    let toolchain = check_media_toolchain(&paths);

    // 情况 1：公开音视频直链（Windows 与 Android 双端原生零依赖直连解析）
    if is_direct_media_file_url(&clean_url) {
        let client = build_routed_http_client(&clean_url, &resolved_proxy, 8, Some(15))?;
        let head_resp = client.head(&clean_url).send().await.ok();
        let content_len = head_resp.as_ref().and_then(|r| r.content_length());

        let raw_seg = parsed
            .path_segments()
            .and_then(|s| s.last())
            .filter(|s| !s.is_empty())
            .unwrap_or("media_item.mp4");
        let decoded_name = urlencoding_light_decode(raw_seg);
        let stem = decoded_name
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(&decoded_name);
        let safe_base = sanitize_cross_cloud_name(stem);

        return Ok(VideoInspectResult {
            url: clean_url,
            title: decoded_name,
            safe_base_name: safe_base,
            uploader: parsed.host_str().unwrap_or("Direct").to_string(),
            extractor: "DirectStream".to_string(),
            duration_secs: None,
            thumbnail: String::new(),
            is_direct_media: true,
            is_overseas,
            qualities: vec![VideoQualityOption {
                id: "best".to_string(),
                label: "原始文件".to_string(),
                height: 1080,
                estimated_bytes: content_len,
                media_kind: None,
                thumbnail: None,
                duration_secs: None,
            }],
            toolchain,
        });
    }

    // 情况 1.5：抖音 / 快手 / 小红书等短链与禁止保存限制平台 —— Windows 与 Android 双端统一优先走自研免登录原生引擎！
    // （完整复刻 DouyinShareIE / KuaishouShareIE：无视作者关闭保存按钮，1 秒直出无水印原画全档位；桌面端抖音失败时自动降级 WebView2）
    if crate::mobile_video_engine::is_native_first_video_url(&clean_url) {
        match crate::mobile_video_engine::inspect_video_native(
            &clean_url,
            is_overseas,
            &paths,
            &resolved_proxy,
        )
        .await
        {
            Ok(native_res) => return Ok(native_res),
            Err(native_err) if native_err.starts_with("抖音图集") => return Err(native_err),
            Err(native_err) => {
                #[cfg(not(target_os = "android"))]
                if is_douyin_video_url(&clean_url) {
                    if let Some(app_handle) = app {
                        if let Ok(dy) =
                            resolve_douyin_media_via_webview(app_handle, &paths, &clean_url).await
                        {
                            if let Some(ref detail) = dy.aweme_detail {
                                let aweme_id = crate::mobile_video_engine::extract_douyin_aweme_id(&clean_url)
                                    .unwrap_or_else(|| "webview".to_string());
                                if let Ok(native_media) =
                                    crate::mobile_video_engine::build_douyin_multimodal_media_from_item(
                                        &aweme_id,
                                        detail,
                                        None,
                                    )
                                {
                                    let thumb = fetch_thumbnail_as_data_uri(
                                        &native_media.thumbnail_url,
                                        "https://www.douyin.com/",
                                        &resolved_proxy,
                                    )
                                    .await;
                                    crate::mobile_video_engine::cache_native_media(
                                        &clean_url,
                                        native_media.clone(),
                                    );
                                    return Ok(crate::mobile_video_engine::build_video_inspect_result(
                                        &clean_url,
                                        native_media,
                                        thumb,
                                        toolchain,
                                    ));
                                }
                            }
                            let safe_base_name = sanitize_cross_cloud_name(&dy.title);
                            let thumbnail = fetch_thumbnail_as_data_uri(
                                &dy.thumbnail_url,
                                "https://www.douyin.com/",
                                &resolved_proxy,
                            )
                            .await;

                            let mut max_size_by_res = std::collections::BTreeMap::<u32, u64>::new();
                            for s in &dy.streams {
                                let short_edge = if s.width > 0 && s.height > 0 {
                                    s.width.min(s.height)
                                } else {
                                    s.height.max(s.width).max(720)
                                };
                                let bucket = if short_edge >= 2160 {
                                    2160
                                } else if short_edge >= 1440 {
                                    1440
                                } else if short_edge >= 1080 {
                                    1080
                                } else if short_edge >= 720 {
                                    720
                                } else {
                                    480
                                };
                                let entry = max_size_by_res.entry(bucket).or_insert(0);
                                if s.size > *entry {
                                    *entry = s.size;
                                }
                            }

                            let mut qualities = vec![VideoQualityOption {
                                id: "best".to_string(),
                                label: "最高画质".to_string(),
                                height: 9999,
                                estimated_bytes: max_size_by_res
                                    .values()
                                    .copied()
                                    .max()
                                    .filter(|&n| n > 0),
                                media_kind: None,
                                thumbnail: None,
                                duration_secs: None,
                            }];
                            for (&h, &sz) in max_size_by_res.iter().rev() {
                                let tag = match h {
                                    2160 => "4K",
                                    1440 => "2K",
                                    1080 => "1080P",
                                    720 => "720P",
                                    _ => "480P",
                                };
                                qualities.push(VideoQualityOption {
                                    id: h.to_string(),
                                    label: tag.to_string(),
                                    height: h,
                                    estimated_bytes: if sz > 0 { Some(sz) } else { None },
                                    media_kind: None,
                                    thumbnail: None,
                                    duration_secs: None,
                                });
                            }

                            return Ok(VideoInspectResult {
                                url: clean_url,
                                title: dy.title,
                                safe_base_name,
                                uploader: dy.uploader,
                                extractor: "Douyin".to_string(),
                                duration_secs: dy.duration_secs,
                                thumbnail,
                                is_direct_media: false,
                                is_overseas: false,
                                qualities,
                                toolchain,
                            });
                        }
                    }
                }

                // 若非抖音且在 Windows 上已安装 yt-dlp，则继续落入下方 yt-dlp 兜底；否则直接返回清晰错误
                #[cfg(not(windows))]
                return Err(native_err);
                #[cfg(windows)]
                if is_douyin_video_url(&clean_url) || !toolchain.ytdlp_ready {
                    return Err(native_err);
                }
            }
        }
    }

    // 情况 2：主流视频网页（Bilibili / YouTube / TikTok / X / 微博 / Pornhub / 通用网页嗅探等）
    #[cfg(not(windows))]
    {
        return crate::mobile_video_engine::inspect_video_native(
            &clean_url,
            is_overseas,
            &paths,
            &resolved_proxy,
        )
        .await;
    }

    #[cfg(windows)]
    {
        if !toolchain.ytdlp_ready {
            return crate::mobile_video_engine::inspect_video_native(
                &clean_url,
                is_overseas,
                &paths,
                &resolved_proxy,
            )
            .await
            .map_err(|native_err| {
                format!(
                    "{native_err}（如需支持更多复杂站点，也可点击「一键配置便携工具链」安装 yt-dlp.exe）"
                )
            });
        }

        let ytdlp_bin = paths.bin_dir.join("yt-dlp.exe");
        let tmp_guard = TempWorkDirGuard::create(&paths.temp_dir, "inspect_vid")?;
        let is_domestic = is_domestic_direct_url(&clean_url);
        let staged_cookies = stage_session_cookies_file(&paths, &tmp_guard.dir);
        let has_user_cookies = staged_cookies.is_some();

        let mut args: Vec<String> = vec![
            "--dump-single-json".to_string(),
            "--no-playlist".to_string(),
            // PC-BUG-006：不再传 `--no-warnings`。stdout 仅含 JSON 不受影响，而 `cookies are no longer valid`、
            // `n challenge solving failed` 等关键诊断均为 WARNING，屏蔽后无法精准提示与自动升级 yt-dlp。
            "--no-cache-dir".to_string(),
            "--socket-timeout".to_string(),
            "14".to_string(),
            "--paths".to_string(),
            format!("temp:{}", tmp_guard.dir.to_string_lossy()),
        ];

        if let Some(ref js_rt) = toolchain.js_runtime {
            args.push("--js-runtimes".to_string());
            args.push(js_rt.clone());
        }
        if let Some(ref ck_path) = staged_cookies {
            args.push("--cookies".to_string());
            args.push(ck_path.to_string_lossy().to_string());
        }

        if is_domestic {
            args.push("--proxy".to_string());
            args.push("".to_string());
        } else if let Some(ref px) = resolved_proxy.effective_proxy {
            args.push("--proxy".to_string());
            args.push(px.clone());
        }
        args.push(clean_url.clone());

        let mut output = run_bound_windows_command(&ytdlp_bin, &args, is_domestic, &resolved_proxy.effective_proxy)
            .await?;

        // PC-BUG-006：YouTube 播放器算法更新导致旧版 yt-dlp 只能拿到封面图时，自动自升级一次并重试
        if !output.status.success()
            && ytdlp_stderr_suggests_outdated(&String::from_utf8_lossy(&output.stderr))
            && try_self_update_ytdlp(&ytdlp_bin, &resolved_proxy.effective_proxy).await
        {
            output = run_bound_windows_command(&ytdlp_bin, &args, is_domestic, &resolved_proxy.effective_proxy)
                .await?;
        }

        if !output.status.success() {
            let stderr_txt = String::from_utf8_lossy(&output.stderr);
            let lower_err = stderr_txt.to_ascii_lowercase();
            let is_hard_compliance = lower_err.contains("drm")
                || lower_err.contains("captcha")
                || lower_err.contains("recaptcha")
                || lower_err.contains("turnstile")
                || lower_err.contains("members-only")
                || lower_err.contains("paywall");
            // yt-dlp 无法支持该站点/页面结构变更时，自动无缝回退至自研全平台解析器 + 通用网页/iframe 嗅探引擎
            if !is_hard_compliance {
                if let Ok(native_res) = crate::mobile_video_engine::inspect_video_native(
                    &clean_url,
                    is_overseas,
                    &paths,
                    &resolved_proxy,
                )
                .await
                {
                    return Ok(native_res);
                }
            }
            return Err(check_video_compliance_error(&stderr_txt, has_user_cookies));
        }

        let info: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("解析视频结构化元数据失败: {e}"))?;

        if info
            .get("drm")
            .and_then(|v| {
                if let Some(b) = v.as_bool() {
                    Some(b)
                } else {
                    v.as_str().map(|s| !s.is_empty() && s != "none")
                }
            })
            .unwrap_or(false)
        {
            return Err(check_video_compliance_error(
                "DRM protected content",
                has_user_cookies,
            ));
        }

        let has_playable_formats = info
            .get("formats")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false)
            || info.get("url").and_then(|v| v.as_str()).is_some();

        if !has_playable_formats {
            if let Some(avail) = info.get("availability").and_then(|v| v.as_str()) {
                if matches!(avail, "subscriber_only" | "premium_only" | "needs_auth") {
                    return Err(check_video_compliance_error(avail, has_user_cookies));
                }
            }
        }

        let title = info
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Untitled_Video")
            .trim()
            .to_string();
        let safe_base_name = sanitize_cross_cloud_name(&title);
        let uploader = info
            .get("uploader")
            .or_else(|| info.get("channel"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let extractor = info
            .get("extractor_key")
            .or_else(|| info.get("extractor"))
            .and_then(|v| v.as_str())
            .unwrap_or("WebVideo")
            .to_string();
        let duration_secs = info.get("duration").and_then(|v| v.as_f64());
        let raw_thumbnail = info
            .get("thumbnail")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let thumbnail =
            fetch_thumbnail_as_data_uri(&raw_thumbnail, &clean_url, &resolved_proxy).await;

        // 归纳可用画质档位
        let qualities = extract_quality_options(&info);

        Ok(VideoInspectResult {
            url: clean_url,
            title,
            safe_base_name,
            uploader,
            extractor,
            duration_secs,
            thumbnail,
            is_direct_media: false,
            is_overseas,
            qualities,
            toolchain,
        })
    }
}

#[cfg(windows)]
fn extract_quality_options(info: &Value) -> Vec<VideoQualityOption> {
    let formats: &[Value] = info
        .get("formats")
        .and_then(|v| v.as_array())
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    build_quality_options_from_formats(formats)
}

/// PC-BUG-012：按下载时实际选择的格式估算各档位成片体积。
/// 下载参数为 `-f bv*+ba/b -S res:N,ext:mp4:m4a,vcodec:h264`：同档位优先 H.264 画轨，
/// 纯画轨（DASH）需再加上最佳 m4a 音轨体积，否则电脑端显示体积会因缺少音轨而偏小。
#[cfg(any(windows, test))]
pub(crate) fn build_quality_options_from_formats(formats: &[Value]) -> Vec<VideoQualityOption> {
    fn format_size(f: &Value) -> u64 {
        f.get("filesize")
            .and_then(|v| v.as_u64())
            .or_else(|| f.get("filesize_approx").and_then(|v| v.as_u64()))
            .or_else(|| {
                f.get("filesize_approx")
                    .and_then(|v| v.as_f64())
                    .map(|x| x as u64)
            })
            .unwrap_or(0)
    }

    // 最佳音轨：优先 m4a，其次任意音轨，取体积最大者（与 yt-dlp `ba` + `ext:m4a` 排序一致）
    let mut best_m4a_audio = 0u64;
    let mut best_any_audio = 0u64;
    for f in formats {
        let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
        let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
        if vcodec != "none" || acodec == "none" {
            continue;
        }
        let sz = format_size(f);
        let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("");
        if ext == "m4a" {
            best_m4a_audio = best_m4a_audio.max(sz);
        }
        best_any_audio = best_any_audio.max(sz);
    }
    let audio_bytes = if best_m4a_audio > 0 { best_m4a_audio } else { best_any_audio };

    // bucket -> (h264 最大体积(含音轨), 任意编码最大体积(含音轨))
    let mut size_by_res = std::collections::BTreeMap::<u32, (u64, u64)>::new();
    for f in formats {
        let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
        if vcodec == "none" {
            continue;
        }
        let w = f.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let h = f.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        // 采用横竖屏通用的短边维度（例如竖屏抖音/TikTok 1080x1920 的短边同样为 1080）
        let short_edge = if w > 0 && h > 0 { w.min(h) } else { h.max(w) };
        if short_edge < 240 {
            continue;
        }
        let video_sz = format_size(f);
        let has_audio = f
            .get("acodec")
            .and_then(|v| v.as_str())
            .map(|a| a != "none")
            .unwrap_or(false);
        let total = if video_sz == 0 {
            0
        } else if has_audio {
            video_sz
        } else {
            video_sz + audio_bytes
        };
        let bucket = if short_edge >= 2160 {
            2160
        } else if short_edge >= 1440 {
            1440
        } else if short_edge >= 1080 {
            1080
        } else if short_edge >= 720 {
            720
        } else if short_edge >= 480 {
            480
        } else {
            360
        };
        let is_h264 = vcodec.starts_with("avc1") || vcodec.eq_ignore_ascii_case("h264");
        let entry = size_by_res.entry(bucket).or_insert((0, 0));
        if is_h264 && total > entry.0 {
            entry.0 = total;
        }
        if total > entry.1 {
            entry.1 = total;
        }
    }
    let max_size_by_res: std::collections::BTreeMap<u32, u64> = size_by_res
        .into_iter()
        .map(|(k, (h264, any))| (k, if h264 > 0 { h264 } else { any }))
        .collect();

    let mut out = vec![VideoQualityOption {
        id: "best".to_string(),
        label: "最高画质".to_string(),
        height: 9999,
        estimated_bytes: max_size_by_res.values().copied().max().filter(|&n| n > 0),
        media_kind: None,
        thumbnail: None,
        duration_secs: None,
    }];

    for (&h, &sz) in max_size_by_res.iter().rev() {
        let tag = match h {
            2160 => "4K",
            1440 => "2K",
            1080 => "1080P",
            720 => "720P",
            480 => "480P",
            _ => "360P",
        };
        out.push(VideoQualityOption {
            id: h.to_string(),
            label: tag.to_string(),
            height: h,
            estimated_bytes: if sz > 0 { Some(sz) } else { None },
            media_kind: None,
            thumbnail: None,
            duration_secs: None,
        });
    }
    out
}

#[cfg(windows)]
async fn run_bound_windows_command(
    bin: &Path,
    args: &[String],
    is_domestic: bool,
    effective_proxy: &Option<String>,
) -> Result<std::process::Output, String> {
    run_bound_windows_command_with_timeout(bin, args, is_domestic, effective_proxy, 35).await
}

/// PC-BUG-006：每个进程生命周期内最多尝试一次 `yt-dlp -U` 自升级（经代理访问 GitHub 官方发布源）。
/// 仅当真正升级到新版本时返回 `true`（已是最新版或升级失败均返回 `false`，调用方无需重试）。
#[cfg(windows)]
async fn try_self_update_ytdlp(ytdlp_bin: &Path, effective_proxy: &Option<String>) -> bool {
    static TRIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if TRIED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let mut args = vec!["-U".to_string()];
    if let Some(px) = effective_proxy {
        args.push("--proxy".to_string());
        args.push(px.clone());
    }
    match run_bound_windows_command_with_timeout(ytdlp_bin, &args, false, effective_proxy, 180).await {
        Ok(out) => {
            let mut txt = String::from_utf8_lossy(&out.stdout).to_string();
            txt.push_str(&String::from_utf8_lossy(&out.stderr));
            out.status.success() && ytdlp_update_output_indicates_upgraded(&txt)
        }
        Err(_) => false,
    }
}

/// `yt-dlp -U` 输出中出现 `Updated yt-dlp to ...` 才表示确实完成了版本替换（`is up to date` 不算）。
#[cfg(any(windows, test))]
pub(crate) fn ytdlp_update_output_indicates_upgraded(output: &str) -> bool {
    output.to_ascii_lowercase().contains("updated yt-dlp to")
}

#[cfg(windows)]
async fn run_bound_windows_command_with_timeout(
    bin: &Path,
    args: &[String],
    is_domestic: bool,
    effective_proxy: &Option<String>,
    timeout_secs: u64,
) -> Result<std::process::Output, String> {
    let job = WinJobObject::new().ok();
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    cmd.env("NO_PROXY", MANDATORY_NO_PROXY);
    cmd.env("no_proxy", MANDATORY_NO_PROXY);
    if is_domestic {
        cmd.env_remove("HTTP_PROXY");
        cmd.env_remove("HTTPS_PROXY");
        cmd.env_remove("http_proxy");
        cmd.env_remove("https_proxy");
    } else if let Some(ref px) = effective_proxy {
        cmd.env("HTTP_PROXY", px);
        cmd.env("HTTPS_PROXY", px);
    }

    let child = cmd
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("启动媒体解析子进程失败: {e}"))?;
    if let (Some(ref j), Some(raw_handle)) = (&job, child.raw_handle()) {
        // SAFETY: `child` was just spawned and stays alive across this call.
        let _ = unsafe { j.assign_raw_handle(raw_handle as _) };
    }

    tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), child.wait_with_output())
        .await
        .map_err(|_| "解析视频页面超时（请检查网络连接或代理状态）".to_string())?
        .map_err(|e| format!("读取解析结果失败: {e}"))
}

// ============================================================================
// 提交视频 / 纯音频 + 伴随学习元数据入盘任务（接入 TransferBasket 统一队列）
// ============================================================================

pub async fn submit_video_ingest_job(
    #[cfg(not(target_os = "android"))] app: Option<tauri::AppHandle>,
    #[cfg(target_os = "android")] _app: Option<()>,
    transfer_engine: &Arc<TransferEngine>,
    mut input: SubmitVideoIngestInput,
) -> Result<(String, TransferQueueSnapshot), String> {
    let raw_trimmed = input.url.trim().to_string();
    if raw_trimmed.is_empty() {
        return Err("视频链接不能为空".to_string());
    }
    let clean_url = expand_douyin_short_link_if_needed(&raw_trimmed).await;
    input.url = clean_url.clone();
    let clean_dst = normalize_cloud_path(&input.target_dir);
    if clean_dst == "/" {
        return Err("请先选择保存目录".to_string());
    }

    let ol_mgr = transfer_engine.ol_manager_arc();
    let (paths, resolved_proxy, gdrive_ok) = {
        let mgr = ol_mgr.lock().await;
        (
            mgr.paths.clone(),
            mgr.resolved_proxy.clone(),
            mgr.gdrive_status.reachable,
        )
    };

    let dst_drive = CloudDriveKind::from_driver_or_path("", &clean_dst);
    if is_overseas_url_requiring_vpn(&clean_url) || dst_drive == CloudDriveKind::Gdrive {
        fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
    }

    let ext_hint = match input.spec {
        VideoIngestSpec::Image => {
            return crate::mobile_video_engine::submit_video_native_job(
                transfer_engine, paths, resolved_proxy, input, clean_dst,
            ).await;
        }
        VideoIngestSpec::HdVideoMp4 => ".mp4",
        VideoIngestSpec::AudioM4a => ".m4a",
        VideoIngestSpec::AudioMp3 => ".mp3",
    };
    let raw_title = input
        .title_hint
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Learning_Media".to_string());
    let display_name = media_file_name(&raw_title, ext_hint);

    if is_direct_media_file_url(&clean_url) {
        let runner = Arc::new(DirectMediaStreamRunner {
            paths,
            url: clean_url.clone(),
            referer: None,
            caption_page: None,
            file_name: display_name.clone(),
            dst_dir: clean_dst.clone(),
            conflict_policy: input.conflict_policy,
        });
        return transfer_engine
            .enqueue_external_job(
                display_name,
                clean_url,
                clean_dst,
                CloudDriveKind::Other,
                0,
                false,
                1,
                input.conflict_policy,
                runner,
            )
            .await;
    }

    // 原生直连优先通道：抖音/快手/小红书，以及解析阶段已命中自研原生引擎（如 X/微博/通用网页嗅探等）的链接
    let use_native_first = crate::mobile_video_engine::is_native_first_video_url(&clean_url)
        || crate::mobile_video_engine::has_cached_native_media(&clean_url);

    if use_native_first {
        match crate::mobile_video_engine::submit_video_native_job(
            transfer_engine,
            paths.clone(),
            resolved_proxy.clone(),
            input.clone(),
            clean_dst.clone(),
        )
        .await
        {
            Ok(res) => return Ok(res),
            Err(native_err) => {
                // 桌面端：若是因为站点仅提供音画合一视频流而用户选了 M4A/MP3，使用便携 ffmpeg.exe 无损剥离音频后入盘
                #[cfg(not(target_os = "android"))]
                if matches!(
                    input.spec,
                    VideoIngestSpec::AudioM4a | VideoIngestSpec::AudioMp3
                ) {
                    let tc = check_media_toolchain(&paths);
                    if tc.ffmpeg_ready {
                        if let Ok((stream_url, referer, cookie_hdr, sz)) =
                            crate::mobile_video_engine::resolve_native_direct_video_for_audio_extract(
                                &clean_url,
                                is_overseas_url_requiring_vpn(&clean_url),
                                &paths,
                                &resolved_proxy,
                            )
                            .await
                        {
                            let runner = Arc::new(DouyinAudioExtractRunner {
                                paths: paths.clone(),
                                stream_url,
                                referer,
                                cookie_header: cookie_hdr,
                                file_name: display_name.clone(),
                                dst_dir: clean_dst.clone(),
                                spec: input.spec,
                                conflict_policy: input.conflict_policy,
                            });
                            return transfer_engine
                                .enqueue_external_job(
                                    display_name,
                                    clean_url,
                                    clean_dst,
                                    CloudDriveKind::Other,
                                    sz.unwrap_or(0),
                                    false,
                                    1,
                                    input.conflict_policy,
                                    runner,
                                )
                                .await;
                        }
                    }
                }

                // 桌面端抖音兜底：若原生分享页通道临时失败，降级尝试 WebView2 捕获通道
                #[cfg(not(target_os = "android"))]
                if is_douyin_video_url(&clean_url) {
                    if let Some(app_handle) = app {
                        if let Ok(dy) =
                            resolve_douyin_media_via_webview(&app_handle, &paths, &clean_url).await
                        {
                            if let Some(ref detail) = dy.aweme_detail {
                                let aweme_id = crate::mobile_video_engine::extract_douyin_aweme_id(&clean_url)
                                    .unwrap_or_else(|| "webview".to_string());
                                if let Ok(native_media) =
                                    crate::mobile_video_engine::build_douyin_multimodal_media_from_item(
                                        &aweme_id,
                                        detail,
                                        None,
                                    )
                                {
                                    crate::mobile_video_engine::cache_native_media(&clean_url, native_media);
                                    return crate::mobile_video_engine::submit_video_native_job(
                                        transfer_engine,
                                        paths,
                                        resolved_proxy,
                                        input,
                                        clean_dst,
                                    )
                                    .await;
                                }
                            }
                            let target_res = input.quality_id.parse::<u32>().ok();
                            if let Some(chosen_stream) = if let Some(req_h) = target_res {
                                dy.streams
                                    .iter()
                                    .filter(|s| {
                                        let se = if s.width > 0 && s.height > 0 {
                                            s.width.min(s.height)
                                        } else {
                                            s.height.max(s.width)
                                        };
                                        se <= req_h + 60
                                    })
                                    .max_by_key(|s| (s.width.min(s.height), s.size))
                                    .or_else(|| dy.streams.first())
                            } else {
                                dy.streams
                                    .iter()
                                    .max_by_key(|s| (s.width.min(s.height), s.size))
                                    .or_else(|| dy.streams.first())
                            }
                            .cloned()
                            {
                                if input.spec == VideoIngestSpec::HdVideoMp4 {
                                    let runner = Arc::new(DirectMediaStreamRunner {
                                        paths,
                                        url: chosen_stream.url,
                                        referer: Some("https://www.douyin.com/".to_string()),
                                        caption_page: input.wants_subtitles().then(|| clean_url.clone()),
                                        file_name: display_name.clone(),
                                        dst_dir: clean_dst.clone(),
                                        conflict_policy: input.conflict_policy,
                                    });
                                    return transfer_engine
                                        .enqueue_external_job(
                                            display_name,
                                            clean_url,
                                            clean_dst,
                                            CloudDriveKind::Other,
                                            chosen_stream.size,
                                            false,
                                            1,
                                            input.conflict_policy,
                                            runner,
                                        )
                                        .await;
                                } else {
                                    let tc = check_media_toolchain(&paths);
                                    if tc.ffmpeg_ready {
                                        let runner = Arc::new(DouyinAudioExtractRunner {
                                            paths,
                                            stream_url: chosen_stream.url,
                                            referer: "https://www.douyin.com/".to_string(),
                                            cookie_header: None,
                                            file_name: display_name.clone(),
                                            dst_dir: clean_dst.clone(),
                                            spec: input.spec,
                                            conflict_policy: input.conflict_policy,
                                        });
                                        return transfer_engine
                                            .enqueue_external_job(
                                                display_name,
                                                clean_url,
                                                clean_dst,
                                                CloudDriveKind::Other,
                                                chosen_stream.size,
                                                false,
                                                1,
                                                input.conflict_policy,
                                                runner,
                                            )
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }

                #[cfg(not(windows))]
                return Err(native_err);
                #[cfg(windows)]
                {
                    let tc = check_media_toolchain(&paths);
                    if is_douyin_video_url(&clean_url) || !tc.ytdlp_ready {
                        return Err(native_err);
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        return crate::mobile_video_engine::submit_video_native_job(
            transfer_engine,
            paths,
            resolved_proxy,
            input,
            clean_dst,
        )
        .await;
    }

    #[cfg(windows)]
    {
        let tc = check_media_toolchain(&paths);
        if !tc.ytdlp_ready {
            return crate::mobile_video_engine::submit_video_native_job(
                transfer_engine,
                paths,
                resolved_proxy,
                input,
                clean_dst,
            )
            .await;
        }
        if input.spec == VideoIngestSpec::AudioMp3 && !tc.ffmpeg_ready {
            return Err("提取 MP3 格式需要便携版 ffmpeg.exe，请先一键配置完整工具链或改选 M4A 纯音频规格".to_string());
        }

        let runner = Arc::new(WindowsYtDlpIngestRunner {
            paths,
            input: input.clone(),
        });

        transfer_engine
            .enqueue_external_job(
                display_name,
                clean_url,
                clean_dst,
                CloudDriveKind::Other,
                0,
                false,
                1,
                input.conflict_policy,
                runner,
            )
            .await
    }
}

struct DirectMediaStreamRunner {
    paths: AppPaths,
    url: String,
    referer: Option<String>,
    caption_page: Option<String>,
    file_name: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
}

impl ExternalJobRunner for DirectMediaStreamRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let ol_mgr = engine.ol_manager_arc();
            let resolved_proxy = {
                let mgr = ol_mgr.lock().await;
                mgr.resolved_proxy.clone()
            };

            let work_dir = self.paths.temp_dir.join(format!("vid_job_{task_id}"));
            let uploaded = if let Some(video) = engine.verified_video_ingest(task_id).await {
                Some(video)
            } else {
                engine.set_video_ingest_stage(task_id, VideoIngestStage::Downloading).await;
                let (local_file, dl_bytes) = crate::mobile_video_engine::download_url_multi_range_resumable(
                    engine, task_id, &resolved_proxy, &self.url, self.referer.as_deref(),
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                    None, &work_dir, &self.file_name, &mut ctrl_rx,
                ).await?;
                engine.set_video_ingest_stage(task_id, VideoIngestStage::Uploading).await;
                engine.update_external_progress(
                    task_id, Some(dl_bytes), Some(0), Some(0), Some(TransferTaskState::Transferring),
                    Some(0), Some(1), None, None, true,
                ).await;
                engine.stream_local_file_to_cloud_verified(
                    task_id, &local_file, &self.dst_dir, &self.file_name, self.conflict_policy,
                    0, &mut ctrl_rx,
                ).await?
            };
            engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
            let captions = self.caption_page.as_deref().map(|page| {
                video_captions::download_webpage_caption(page, &self.paths, &resolved_proxy)
            });
            let result = video_captions::complete_video_ingest(
                engine, task_id, uploaded, self.conflict_policy, captions,
            ).await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            result
        })
    }
}

#[cfg(not(target_os = "android"))]
struct DouyinAudioExtractRunner {
    paths: AppPaths,
    stream_url: String,
    referer: String,
    cookie_header: Option<String>,
    file_name: String,
    dst_dir: String,
    spec: VideoIngestSpec,
    conflict_policy: ConflictPolicy,
}

#[cfg(not(target_os = "android"))]
impl ExternalJobRunner for DouyinAudioExtractRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let temp_guard =
                TempWorkDirGuard::create(&self.paths.temp_dir, &format!("dy_aud_{task_id}"))?;
            let raw_mp4 = temp_guard.dir.join("dy_source.mp4");
            let ol_mgr = engine.ol_manager_arc();
            let resolved_proxy = {
                let mgr = ol_mgr.lock().await;
                mgr.resolved_proxy.clone()
            };

            let client = build_routed_http_client(&self.stream_url, &resolved_proxy, 12, None)?;

            let mut req = client
                .get(&self.stream_url)
                .header(reqwest::header::REFERER, &self.referer);
            if let Some(ref ck) = self.cookie_header {
                req = req.header(reqwest::header::COOKIE, ck);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("连接源媒体流失败: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("源媒体流返回 HTTP {}", resp.status()));
            }

            let total_len = resp.content_length();
            let mut f = tokio::fs::File::create(&raw_mp4)
                .await
                .map_err(|e| format!("创建受控临时音频源文件失败: {e}"))?;
            let mut stream = resp.bytes_stream();
            let mut downloaded = 0u64;
            while let Some(chunk) = stream.next().await {
                engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                let bytes = chunk.map_err(|e| format!("读取抖音媒体流中断: {e}"))?;
                f.write_all(&bytes)
                    .await
                    .map_err(|e| format!("写入受控临时文件失败: {e}"))?;
                downloaded += bytes.len() as u64;
                engine
                    .update_external_progress(
                        task_id,
                        total_len,
                        Some(downloaded),
                        None,
                        Some(TransferTaskState::Transferring),
                        Some(0),
                        Some(1),
                        None,
                        None,
                        false,
                    )
                    .await;
            }
            f.flush().await.ok();
            drop(f);

            let out_ext = if self.spec == VideoIngestSpec::AudioMp3 {
                "mp3"
            } else {
                "m4a"
            };
            let audio_out = temp_guard.dir.join(format!("dy_audio.{out_ext}"));
            let ffmpeg_bin = check_media_toolchain(&self.paths)
                .ffmpeg_path
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    self.paths.bin_dir.join(if cfg!(windows) {
                        "ffmpeg.exe"
                    } else {
                        "ffmpeg"
                    })
                });

            {
                #[cfg(windows)]
                let job = WinJobObject::new().ok();
                let mut cmd = tokio::process::Command::new(&ffmpeg_bin);
                let mut ff_args = vec![
                    "-y".to_string(),
                    "-i".to_string(),
                    raw_mp4.to_string_lossy().to_string(),
                    "-vn".to_string(),
                ];
                if self.spec == VideoIngestSpec::AudioMp3 {
                    ff_args.extend([
                        "-acodec".to_string(),
                        "libmp3lame".to_string(),
                        "-q:a".to_string(),
                        "2".to_string(),
                    ]);
                } else {
                    ff_args.extend(["-acodec".to_string(), "copy".to_string()]);
                }
                ff_args.push(audio_out.to_string_lossy().to_string());

                cmd.args(&ff_args)
                    .kill_on_drop(true)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                #[cfg(windows)]
                cmd.creation_flags(CREATE_NO_WINDOW);

                let child = cmd
                    .spawn()
                    .map_err(|e| format!("启动 ffmpeg 音频提取失败: {e}"))?;
                #[cfg(windows)]
                if let (Some(ref j), Some(rh)) = (&job, child.raw_handle()) {
                    // SAFETY: `child` was just spawned and stays alive across this call.
                    let _ = unsafe { j.assign_raw_handle(rh as _) };
                }
                let out = child
                    .wait_with_output()
                    .await
                    .map_err(|e| format!("等待音频提取完成失败: {e}"))?;
                if !out.status.success() {
                    return Err("从抖音视频提取纯音频失败".to_string());
                }
            }

            let uploaded = engine
                .stream_local_file_to_cloud_verified(
                    task_id,
                    &audio_out,
                    &self.dst_dir,
                    &self.file_name,
                    self.conflict_policy,
                    0,
                    &mut ctrl_rx,
                )
                .await?;

            let ol_mgr = engine.ol_manager_arc();
            {
                let (c, u, t) = {
                    let mut mgr = ol_mgr.lock().await;
                    mgr.client_and_credentials().await?
                };
                let _ = crate::fs_ops::list_directory(&c, &u, &t, &self.dst_dir, true).await;
            }

            drop(temp_guard);

            let final_bytes = uploaded.as_ref().map(|(_, b)| *b).unwrap_or(0);
            engine
                .update_external_progress(
                    task_id,
                    Some(final_bytes),
                    Some(final_bytes),
                    Some(0),
                    Some(TransferTaskState::Completed),
                    Some(1),
                    Some(1),
                    uploaded.map(|(p, _)| p),
                    Some(true),
                    true,
                )
                .await;
            Ok(TransferTaskState::Completed)
        })
    }
}

#[cfg(windows)]
struct WindowsYtDlpIngestRunner {
    paths: AppPaths,
    input: SubmitVideoIngestInput,
}

#[cfg(windows)]
fn twitter_video_sort(target: Option<u32>) -> String {
    let resolution = target.map_or_else(|| "res".to_owned(), |n| format!("res:{n}"));
    format!("{resolution},br,fps,vcodec:h264,ext:mp4:m4a")
}

#[cfg(windows)]
fn is_twitter_page(page: &str) -> bool {
    Url::parse(page).ok().and_then(|url|url.host_str().map(str::to_owned))
        .is_some_and(|h| matches!(h.as_str(), "x.com" | "twitter.com" | "t.co") ||
            h.ends_with(".x.com") || h.ends_with(".twitter.com"))
}

#[cfg(windows)]
impl WindowsYtDlpIngestRunner {
    async fn download_captions(
        &self,
        page: &str,
        work_dir: &Path,
        proxy: &ResolvedProxy,
        info: &Value,
    ) -> Result<Option<video_captions::CaptionFile>, String> {
        let client = crate::mobile_video_engine::build_caption_http_client(page, &self.paths, proxy)?;
        let anon_client =
            crate::mobile_video_engine::build_anonymous_caption_http_client(page, &self.paths, proxy)
                .ok();
        if is_twitter_page(page) {
            if let Some(client) = &anon_client {
                if let Ok(Some(file)) = video_captions::download_twitter_info(client, page, info).await {
                    return Ok(Some(file));
                }
            }
        }
        let initial_tracks = video_captions::ytdlp_caption_tracks(info, page);
        if !initial_tracks.is_empty() {
            let initial = video_captions::download_caption_tracks_with_fallback(
                &client, anon_client.as_ref(), page, initial_tracks,
            );
            if let Ok(Ok(Some(file))) =
                tokio::time::timeout(std::time::Duration::from_secs(10), initial).await
            {
                return Ok(Some(file));
            }
            // 若主 info.json 中的字幕链接因过期/空响应/429 全部失败，再向 yt-dlp 重新拉取一次最新字幕轨道兜底
        }

        // 对延迟提取字幕或首轮轨道下载失败的站点单独读取最新轨道信息，视频主流程已先完成确认。
        let is_domestic = is_domestic_direct_url(page);
        let mut args = [
            "--no-playlist", "--skip-download", "--dump-single-json",
            "--write-subs", "--write-auto-subs", "--sub-langs=-all",
            "--socket-timeout", "8",
        ].map(str::to_owned).to_vec();
        if let Some(runtime) = detect_js_runtime_arg(&self.paths) {
            args.extend(["--js-runtimes".to_owned(), runtime]);
        }
        if let Some(cookies) = stage_session_cookies_file(&self.paths, work_dir) {
            args.extend(["--cookies".to_owned(), cookies.to_string_lossy().into_owned()]);
        }
        if is_domestic || proxy.effective_proxy.is_some() {
            args.extend(["--proxy".to_owned(), proxy.effective_proxy.clone().filter(|_| !is_domestic).unwrap_or_default()]);
        }
        args.extend(["--".to_owned(), page.to_owned()]);
        let output = run_bound_windows_command_with_timeout(
            &self.paths.bin_dir.join("yt-dlp.exe"), &args, is_domestic, &proxy.effective_proxy, 18,
        ).await.map_err(|_| "读取媒体字幕列表超时或连接失败")?;
        if !output.status.success() {
            return Err("媒体来源未能返回字幕列表".into());
        }
        let fresh_info = serde_json::from_slice(&output.stdout).map_err(|_| "媒体字幕列表格式异常")?;
        if is_twitter_page(page) {
            if let Some(client) = &anon_client {
                if let Some(file) = video_captions::download_twitter_info(client, page, &fresh_info).await? {
                    return Ok(Some(file));
                }
            }
        }
        let fresh_tracks = video_captions::ytdlp_caption_tracks(&fresh_info, page);
        video_captions::download_caption_tracks_with_fallback(
            &client, anon_client.as_ref(), page, fresh_tracks,
        )
        .await
    }
}

#[cfg(windows)]
impl ExternalJobRunner for WindowsYtDlpIngestRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let ol_mgr = engine.ol_manager_arc();
            let (resolved_proxy, gdrive_ok) = {
                let mgr = ol_mgr.lock().await;
                (mgr.resolved_proxy.clone(), mgr.gdrive_status.reachable)
            };

            let clean_url = self.input.url.trim();
            let is_overseas = is_overseas_url_requiring_vpn(clean_url);
            if is_overseas {
                fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
            }
            let is_domestic = is_domestic_direct_url(clean_url);

            // 确定性断点缓冲目录（位于 data\temp\vid_job_<task_id>）：
            // 点击暂停时保留 `.part` 与已合成视频供秒级恢复续传；仅在最终完成或主动取消时彻底删除！
            let work_dir = self.paths.temp_dir.join(format!("vid_job_{task_id}"));
            tokio::fs::create_dir_all(&work_dir)
                .await
                .map_err(|e| format!("创建视频入盘缓冲目录失败: {e}"))?;
            let ytdlp_done_marker = work_dir.join("ytdlp_done.ok");

            if !ytdlp_done_marker.exists() {
                engine.set_video_ingest_stage(task_id, VideoIngestStage::Downloading).await;
                let ytdlp_bin = self.paths.bin_dir.join("yt-dlp.exe");
                let ffmpeg_bin = self.paths.bin_dir.join("ffmpeg.exe");
                let has_ffmpeg = ffmpeg_bin.is_file();
                let staged_cookies = stage_session_cookies_file(&self.paths, &work_dir);
                let has_user_cookies = staged_cookies.is_some();

                let mut args: Vec<String> = vec![
                    "--no-playlist".to_string(),
                    "--no-cache-dir".to_string(),
                    "--continue".to_string(),
                    "--newline".to_string(),
                    "--concurrent-fragments".to_string(),
                    "16".to_string(),
                    "--http-chunk-size".to_string(),
                    "4M".to_string(),
                    "--buffer-size".to_string(),
                    "128K".to_string(),
                    "--write-info-json".to_string(),
                    "--no-write-subs".to_string(),
                    "--no-write-auto-subs".to_string(),
                    "--progress-template".to_string(),
                    "CGPROG:%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s".to_string(),
                    "--progress-template".to_string(),
                    "postprocess:CGPOST:%(progress.status)s".to_string(),
                    "--paths".to_string(),
                    format!("home:{}", work_dir.to_string_lossy()),
                    "--paths".to_string(),
                    format!("temp:{}", work_dir.to_string_lossy()),
                    "-o".to_string(),
                    "media_out.%(ext)s".to_string(),
                ];

                if let Some(js_rt) = detect_js_runtime_arg(&self.paths) {
                    args.push("--js-runtimes".to_string());
                    args.push(js_rt);
                }
                if let Some(ref ck_path) = staged_cookies {
                    args.push("--cookies".to_string());
                    args.push(ck_path.to_string_lossy().to_string());
                }

                if has_ffmpeg {
                    args.push("--ffmpeg-location".to_string());
                    args.push(self.paths.bin_dir.to_string_lossy().to_string());
                }

                if is_domestic {
                    args.push("--proxy".to_string());
                    args.push("".to_string());
                } else if let Some(ref px) = resolved_proxy.effective_proxy {
                    args.push("--proxy".to_string());
                    args.push(px.clone());
                }

                match self.input.spec {
                    VideoIngestSpec::Image => return Err("图片请通过图集入口保存".into()),
                    VideoIngestSpec::HdVideoMp4 => {
                        let parsed_res = self.input.quality_id.parse::<u32>().ok();
                        if has_ffmpeg {
                            args.push("-f".to_string());
                            args.push("bv*+ba/b".to_string());
                            args.push("-S".to_string());
                            if is_twitter_page(clean_url) {
                                args.push(twitter_video_sort(parsed_res));
                            } else if let Some(res_n) = parsed_res {
                                // 使用 yt-dlp 官方短边分辨率排序器 `res:N`，同时完美兼容横屏 1920x1080、竖屏抖音/TikTok 1080x1920 与 HLS 分片流
                                args.push(format!("res:{res_n},ext:mp4:m4a,vcodec:h264"));
                            } else {
                                args.push("ext:mp4:m4a".to_string());
                            }
                            args.push("--merge-output-format".to_string());
                            args.push("mp4".to_string());
                        } else {
                            args.push("-f".to_string());
                            args.push("b[ext=mp4]/b".to_string());
                            if is_twitter_page(clean_url) {
                                args.push("-S".to_string());
                                args.push(twitter_video_sort(parsed_res));
                            } else if let Some(res_n) = parsed_res {
                                args.push("-S".to_string());
                                args.push(format!("res:{res_n},ext:mp4"));
                            }
                        }
                    }
                    VideoIngestSpec::AudioM4a => {
                        args.push("-f".to_string());
                        // 兼容仅有音画合一单流（如抖音/TikTok/Pornhub HLS）的站点：若无独立音频流自动回退单流并剥离 M4A
                        args.push("ba[ext=m4a]/ba/b".to_string());
                        if has_ffmpeg {
                            args.push("-x".to_string());
                            args.push("--audio-format".to_string());
                            args.push("m4a".to_string());
                        }
                    }
                    VideoIngestSpec::AudioMp3 => {
                        args.push("-f".to_string());
                        args.push("ba/b".to_string());
                        args.push("-x".to_string());
                        args.push("--audio-format".to_string());
                        args.push("mp3".to_string());
                        args.push("--audio-quality".to_string());
                        args.push("0".to_string());
                    }
                }

                args.push(clean_url.to_string());

                let job = WinJobObject::new().ok();
                let mut cmd = tokio::process::Command::new(&ytdlp_bin);
                cmd.args(&args)
                    .current_dir(&work_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .creation_flags(CREATE_NO_WINDOW);

                cmd.env("NO_PROXY", MANDATORY_NO_PROXY);
                cmd.env("no_proxy", MANDATORY_NO_PROXY);
                if is_domestic {
                    cmd.env_remove("HTTP_PROXY");
                    cmd.env_remove("HTTPS_PROXY");
                } else if let Some(ref px) = resolved_proxy.effective_proxy {
                    cmd.env("HTTP_PROXY", px);
                    cmd.env("HTTPS_PROXY", px);
                }

                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("启动 yt-dlp 下载进程失败: {e}"))?;
                if let (Some(ref j), Some(raw_h)) = (&job, child.raw_handle()) {
                    // SAFETY: `child` was just spawned and stays alive across this call.
                    let _ = unsafe { j.assign_raw_handle(raw_h as _) };
                }

                let stdout = child.stdout.take().unwrap();
                let stderr = child.stderr.take().unwrap();

                let stderr_task = tokio::spawn(async move {
                    let mut reader = BufReader::new(stderr).lines();
                    let mut collected = String::new();
                    while let Ok(Some(line)) = reader.next_line().await {
                        if collected.len() < 4096 {
                            collected.push_str(&line);
                            collected.push('\n');
                        }
                    }
                    collected
                });

                let mut out_lines = BufReader::new(stdout).lines();
                loop {
                    tokio::select! {
                        _ = ctrl_rx.changed() => {
                            let sig = *ctrl_rx.borrow();
                            if sig == ControlSignal::Paused {
                                let _ = child.kill().await;
                                return Err("__PAUSED__".to_string());
                            }
                            if sig == ControlSignal::Cancelled {
                                let _ = child.kill().await;
                                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                                return Err("__CANCELLED__".to_string());
                            }
                        }
                        line_res = out_lines.next_line() => {
                            match line_res {
                                Ok(Some(line)) => {
                                    if line.trim().starts_with("CGPOST:") {
                                        engine.set_video_ingest_stage(task_id, VideoIngestStage::Processing).await;
                                    }
                                    if let Some(rest) = line.trim().strip_prefix("CGPROG:") {
                                        engine.set_video_ingest_stage(task_id, VideoIngestStage::Downloading).await;
                                        let parts: Vec<&str> = rest.split('|').collect();
                                        if parts.len() >= 4 {
                                            let dl = parts[0].trim().parse::<f64>().ok().map(|v| v as u64);
                                            let total = parts[1].trim().parse::<f64>().ok()
                                                .or_else(|| parts[2].trim().parse::<f64>().ok())
                                                .map(|v| v as u64);
                                            let spd = parts[3].trim().parse::<f64>().ok().map(|v| v as u64);
                                            engine.update_external_progress(
                                                task_id,
                                                total,
                                                dl,
                                                spd,
                                                Some(TransferTaskState::Transferring),
                                                None,
                                                None,
                                                None,
                                                None,
                                                false,
                                            ).await;
                                        }
                                    }
                                }
                                Ok(None) => break,
                                Err(_) => break,
                            }
                        }
                    }
                }

                // 再次检查是否在流关闭瞬间收到了暂停/取消信号
                engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;

                let exit_status = child
                    .wait()
                    .await
                    .map_err(|e| format!("等待媒体合并完成失败: {e}"))?;
                let stderr_log = stderr_task.await.unwrap_or_default();

                if !exit_status.success() {
                    return Err(check_video_compliance_error(&stderr_log, has_user_cookies));
                }

                let _ = tokio::fs::write(&ytdlp_done_marker, b"ok").await;
            }

            // 解析生成的 info.json 以提取精确标题与章节信息
            let info_json_path = work_dir.join("media_out.info.json");
            let info_val: Value = std::fs::read(&info_json_path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({}));

            let real_title = self
                .input
                .title_hint
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    info_val
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| "Learning_Media".to_string());
            let safe_stem = sanitize_cross_cloud_name(&real_title);

            // 扫描 work_dir 下产出的主媒体文件
            let mut primary_media: Option<(PathBuf, String, u64)> = None;

            for entry in std::fs::read_dir(&work_dir)
                .map_err(|e| format!("扫描临时产出目录失败: {e}"))?
                .flatten()
            {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let fname = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if !fname.starts_with("media_out.") || fname.ends_with(".info.json") || fname.ends_with(".part") {
                    continue;
                }
                let fsize = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let suffix = fname.strip_prefix("media_out.").unwrap_or("");
                let lower_suf = suffix.to_ascii_lowercase();

                if lower_suf.ends_with(".vtt") || lower_suf.ends_with(".srt") || lower_suf.ends_with(".ass") {
                    continue;
                }
                if primary_media.is_none() || fsize > primary_media.as_ref().unwrap().2 {
                    let target_main_name = media_file_name(&safe_stem, &format!(".{suffix}"));
                    primary_media = Some((p, target_main_name, fsize));
                }
            }

            let (main_local_path, main_cloud_name, main_size) = primary_media
                .ok_or_else(|| "未在临时合成目录找到输出媒体文件".to_string())?;

            let uploaded = if let Some(video) = engine.verified_video_ingest(task_id).await {
                Some(video)
            } else {
                engine.set_video_ingest_stage(task_id, VideoIngestStage::Uploading).await;
                engine.update_external_progress(
                    task_id, Some(main_size), Some(0), Some(0), Some(TransferTaskState::Transferring),
                    Some(0), Some(1), None, None, true,
                ).await;
                engine.stream_local_file_to_cloud_verified(
                    task_id, &main_local_path, &normalize_cloud_path(&self.input.target_dir),
                    &main_cloud_name, self.input.conflict_policy, 0, &mut ctrl_rx,
                ).await?
            };

            engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
            let captions = self.input.wants_subtitles().then(|| {
                self.download_captions(clean_url, &work_dir, &resolved_proxy, &info_val)
            });
            let result = video_captions::complete_video_ingest(
                engine, task_id, uploaded, self.input.conflict_policy, captions,
            ).await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            result
        })
    }
}

fn urlencoding_light_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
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
    fn test_direct_media_detection_and_compliance_messages() {
        assert!(is_direct_media_file_url(
            "https://downloads.bbc.co.uk/learningenglish/features/6min/260101_6min_english.mp3? token=1"
        ));
        assert!(is_direct_media_file_url("https://cdn.example.com/lecture_01.MP4"));
        assert!(!is_direct_media_file_url("https://www.youtube.com/watch?v=abc12345"));

        let drm_msg = check_video_compliance_error("ERROR: This video is DRM protected.", false);
        assert!(drm_msg.contains("DRM"));

        let signin_msg = check_video_compliance_error(
            "ERROR: [youtube] h-NZcQF7jgI: Sign in to confirm you’re not a bot. Use --cookies for the authentication.",
            false,
        );
        assert!(signin_msg.contains("YouTube Premium") || signin_msg.contains("账号凭证"));

        let captcha_msg = check_video_compliance_error("Complete reCAPTCHA challenge", false);
        assert!(captcha_msg.contains("人机验证"));

        let douyin_msg = check_video_compliance_error(
            "ERROR: [Douyin] 74123: Fresh cookies (not necessarily logged in) are needed",
            false,
        );
        assert!(douyin_msg.contains("抖音") && douyin_msg.contains("内置窗口"));
    }

    #[cfg(windows)]
    #[test]
    fn test_portrait_short_video_quality_bucket_uses_short_edge() {
        let mock_info = json!({
            "formats": [
                { "vcodec": "h264", "width": 1080, "height": 1920, "filesize": 12_500_000 },
                { "vcodec": "h264", "width": 720, "height": 1280, "filesize": 6_200_000 }
            ]
        });
        let qs = extract_quality_options(&mock_info);
        let ids: Vec<String> = qs.into_iter().map(|q| q.id).collect();
        // 竖屏 1080x1920 应准确识别为 "1080" 而非误判为 "1440"
        assert!(ids.contains(&"1080".to_string()));
        assert!(ids.contains(&"720".to_string()));
        assert!(!ids.contains(&"1440".to_string()));
    }

    #[test]
    fn test_flexible_video_cookies_parsing_and_multi_site_merge() {
        // 1. JSON 格式（Cookie-Editor）
        let json_raw = r#"[{"domain":".youtube.com","name":"SID","value":"yt_sid_123","path":"/","secure":true,"expirationDate":1990000000}]"#;
        let rows_json = parse_cookie_rows_flexible(json_raw, Some("youtube")).unwrap();
        assert_eq!(rows_json.len(), 1);
        assert_eq!(rows_json[0].domain, ".youtube.com");
        assert_eq!(rows_json[0].name, "SID");

        // 2. 原始请求头 Cookie 键值对（Bilibili）
        let header_raw = "Cookie: SESSDATA=bili_sess_999; bili_jct=csrf_888";
        let rows_kv = parse_cookie_rows_flexible(header_raw, Some("bilibili")).unwrap();
        assert_eq!(rows_kv.len(), 2);
        assert_eq!(rows_kv[0].domain, ".bilibili.com");

        // 3. Netscape 标准格式
        let netscape_raw = "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1990000000\t__Secure-1PSID\tpsid_val\n";
        let rows_ns = parse_cookie_rows_flexible(netscape_raw, None).unwrap();
        assert_eq!(rows_ns.len(), 1);
        assert_eq!(rows_ns[0].name, "__Secure-1PSID");
    }

    #[test]
    fn test_temp_workdir_guard_zero_residue_cleanup() {
        let base = std::env::temp_dir();
        let created_path;
        {
            let guard = TempWorkDirGuard::create(&base, "cg_unit_test_vid").unwrap();
            created_path = guard.dir.clone();
            std::fs::write(created_path.join("dummy.part"), b"12345").unwrap();
            assert!(created_path.exists());
        }
        // 离开作用域后必须 100% 零残留删除
        assert!(!created_path.exists());
    }

    #[test]
    fn test_submit_video_ingest_input_ignores_removed_companion_fields() {
        let legacy_payload = r#"{
            "url": "https://youtu.be/yaLEGZuIIgE",
            "title_hint": "Stanford CS221",
            "target_dir": "/gdrive/Pure Series/PureView",
            "spec": "hd_video_mp4",
            "quality_id": "1080",
            "save_companion_metadata": true,
            "preferred_subtitle_langs": ["en", "zh"],
            "conflict_policy": "rename"
        }"#;
        let parsed: SubmitVideoIngestInput =
            serde_json::from_str(legacy_payload).expect("legacy submit input should parse");
        assert_eq!(parsed.quality_id, "1080");
        assert_eq!(parsed.target_dir, "/gdrive/Pure Series/PureView");
        let serialized = serde_json::to_string(&parsed).expect("serialize ok");
        assert!(!serialized.contains("save_companion_metadata"));
        assert!(!serialized.contains("preferred_subtitle_langs"));
    }

    #[cfg(windows)]
    #[test]
    fn test_quality_options_use_concise_labels() {
        let mock_info = json!({
            "formats": [
                { "vcodec": "h264", "width": 1920, "height": 1080, "filesize": 351_000_000 },
                { "vcodec": "h264", "width": 1280, "height": 720, "filesize": 139_000_000 },
                { "vcodec": "h264", "width": 854, "height": 480, "filesize": 74_900_000 },
                { "vcodec": "h264", "width": 640, "height": 360, "filesize": 69_600_000 }
            ]
        });
        let qs = extract_quality_options(&mock_info);
        let labels: Vec<String> = qs.into_iter().map(|q| q.label).collect();
        assert_eq!(labels, vec!["最高画质", "1080P", "720P", "480P", "360P"]);
    }

    #[test]
    fn test_pc_bug_028_xhs_x_telegram_cookie_parsing_and_summary() {
        let xhs_rows = parse_cookie_rows_flexible("web_session=abc123; a1=def456", Some("xiaohongshu"))
            .expect("xiaohongshu cookies should parse");
        assert!(xhs_rows.iter().any(|r| r.domain == ".xiaohongshu.com"));
        assert!(summarize_cookie_sites(&xhs_rows).contains(&"小红书".to_string()));

        let x_rows = parse_cookie_rows_flexible("auth_token=tok123; ct0=csrf456", Some("x"))
            .expect("x cookies should parse");
        assert!(x_rows.iter().any(|r| r.domain == ".x.com"));
        assert!(summarize_cookie_sites(&x_rows).contains(&"X (Twitter)".to_string()));

        let tg_rows = parse_cookie_rows_flexible("stel_ssid=tg789", Some("telegram"))
            .expect("telegram cookies should parse");
        assert!(tg_rows.iter().any(|r| r.domain == ".telegram.org"));
        assert!(tg_rows.iter().any(|r| r.domain == ".t.me"));
        assert!(summarize_cookie_sites(&tg_rows).contains(&"Telegram".to_string()));
    }
}
