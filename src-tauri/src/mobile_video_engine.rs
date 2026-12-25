use crate::video_captions::{self, CaptionFile, CaptionSource};
use crate::cloud_export::sanitize_cross_cloud_name;
use crate::paths::AppPaths;
use crate::proxy::{is_domestic_direct_url, ResolvedProxy};
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferTaskState,
    VideoIngestStage,
};
use crate::video_ingest::{
    check_media_toolchain, check_video_compliance_error_pub, fetch_thumbnail_data_uri_pub,
    has_any_youtube_or_google_cookies, has_configured_video_cookies,
    has_valid_youtube_auth_cookies, load_matching_cookies_for_domain, load_youtube_session_cookies,
    SubmitVideoIngestInput, VideoIngestSpec, VideoInspectResult, VideoQualityOption,
};
use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes128;
use bytes::Bytes;
use futures_util::stream::{FuturesOrdered, FuturesUnordered, StreamExt};
use regex::Regex;
use reqwest::cookie::{CookieStore, Jar};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;

const DESKTOP_CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MOBILE_ANDROID_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8 Pro) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const IOS_SAFARI_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 16_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1";

/// HLS 并发分片拉取路数：强制独立 HTTP/1.1 连接池 + 16 路滑窗，彻底打破 Hyper HTTP/2 64 KB 窗口在海外高延迟链路下的 ~2 MB/s 瓶颈
const HLS_DOWNLOAD_CONCURRENCY: usize = 16;
/// 多线程 Range 分片大小：4 MB（减少单连接慢启动与往返次数）
const RANGE_DOWNLOAD_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
/// 多线程 Range 并发通道数：12 路独立 HTTP/1.1 TCP 连接并发拉取
const RANGE_DOWNLOAD_CONCURRENCY: usize = 12;
/// 媒体下载客户端每个宿主机保活连接上限
const MEDIA_DOWNLOAD_POOL_IDLE_PER_HOST: usize = 32;

/// 构建高吞吐媒体下载 HTTP/1.1 客户端：
/// - 强制 `http1_only()`：避免多路并发 HLS / Range 分片挤在单条 HTTP/2 连接的 64 KB 静态流控窗口里被锁死在 2~3 MB/s；
/// - 启用 `tcp_nodelay(true)`、`tcp_keepalive` 与 32 路连接池复用，充分跑满代理节点与物理下行带宽。
fn build_high_throughput_media_client(
    url: &str,
    user_agent: &str,
    effective_proxy: Option<&str>,
    req_timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(MEDIA_DOWNLOAD_POOL_IDLE_PER_HOST)
        .pool_idle_timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(12))
        .user_agent(user_agent);

    if let Some(t) = req_timeout {
        builder = builder.timeout(t);
    }

    if is_domestic_direct_url(url) {
        builder = builder.no_proxy();
    } else if let Some(px_url) = effective_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        let px = reqwest::Proxy::all(px_url)
            .map_err(|e| format!("代理配置无效 ({px_url}): {e}"))?;
        builder = builder.proxy(px);
    } else {
        builder = builder.no_proxy();
    }

    builder
        .build()
        .map_err(|e| format!("构建高吞吐媒体下载器失败: {e}"))
}

/// 从 MP4 开头字节流中解析视频轨真实宽高（自动处理 90°/270° 竖屏旋转矩阵）与编码格式（完全复刻 link-downloader `probe_mp4_header`）
pub fn probe_mp4_header(data: &[u8]) -> (Option<u32>, Option<u32>, Option<&'static str>) {
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut codec: Option<&'static str> = None;

    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let Some(rel) = data[pos..].windows(4).position(|w| w == b"tkhd") else {
            break;
        };
        let found = pos + rel;
        if found < 4 || found + 92 > data.len() {
            pos = found + 4;
            continue;
        }
        let base = found - 4;
        let version = data[base + 8];
        let off = base + 8 + 4 + if version == 1 { 32 } else { 20 } + 16;
        if off + 44 <= data.len() {
            let matrix_a = i32::from_be_bytes([
                data[off],
                data[off + 1],
                data[off + 2],
                data[off + 3],
            ]);
            let matrix_b = i32::from_be_bytes([
                data[off + 4],
                data[off + 5],
                data[off + 6],
                data[off + 7],
            ]);
            let mut w = u32::from_be_bytes([
                data[off + 36],
                data[off + 37],
                data[off + 38],
                data[off + 39],
            ]) >> 16;
            let mut h = u32::from_be_bytes([
                data[off + 40],
                data[off + 41],
                data[off + 42],
                data[off + 43],
            ]) >> 16;
            if w > 0 && h > 0 {
                if matrix_a == 0 && matrix_b != 0 {
                    std::mem::swap(&mut w, &mut h);
                }
                width = Some(w);
                height = Some(h);
                break;
            }
        }
        pos = found + 4;
    }

    let mut spos = 0usize;
    while spos + 4 <= data.len() {
        let Some(rel) = data[spos..].windows(4).position(|w| w == b"stsd") else {
            break;
        };
        let found = spos + rel;
        if found >= 4 && found + 20 <= data.len() {
            let fourcc = &data[found + 16..found + 20];
            codec = match fourcc {
                b"avc1" | b"avc3" => Some("H.264"),
                b"hvc1" | b"hev1" => Some("H.265"),
                b"av01" => Some("AV1"),
                b"vp09" => Some("VP9"),
                _ => None,
            };
            if codec.is_some() {
                break;
            }
        }
        spos = found + 4;
    }

    if codec.is_none() {
        for (tag, name) in [
            (b"hvc1", "H.265"),
            (b"hev1", "H.265"),
            (b"avc1", "H.264"),
            (b"avc3", "H.264"),
            (b"av01", "AV1"),
            (b"vp09", "VP9"),
        ] {
            if data.windows(4).any(|w| w == tag) {
                codec = Some(name);
                break;
            }
        }
    }

    (width, height, codec)
}

/// 判断该站点是否应优先走 CloudGlass 自研免登录原生提取器（双端一致：抖音/快手/小红书免 Cookie 直解，不依赖作者开放保存或 yt-dlp cookies）
pub fn is_native_first_video_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    host.contains("douyin.com")
        || host.contains("iesdouyin.com")
        || host.contains("kuaishou.com")
        || host.contains("kuaishouapp.com")
        || host.contains("gifshow.com")
        || host.contains("chenzhongtech.com")
        || host.contains("xiaohongshu.com")
        || host.contains("xhslink.com")
        || host.contains("xhslink.cn")
}

#[derive(Debug, Clone)]
pub enum NativeStreamSource {
    DirectHttp {
        url: String,
        referer: String,
        user_agent: String,
        cookie_header: Option<String>,
    },
    HlsPlaylist {
        m3u8_url: String,
        referer: String,
        user_agent: String,
        cookie_header: Option<String>,
    },
    BilibiliApiStream {
        bvid: String,
        cid: u64,
        qn: u32,
        cookie_header: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct NativeStreamVariant {
    pub id: String,
    pub label: String,
    pub height: u32,
    pub is_audio_only: bool,
    pub ext: String,
    pub estimated_bytes: Option<u64>,
    pub source: NativeStreamSource,
}

#[derive(Debug, Clone, Default)]
pub struct NativeMediaItemMeta {
    pub thumbnail: Option<String>,
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct CachedNativeMedia {
    pub clean_url: String,
    pub title: String,
    pub uploader: String,
    pub extractor: String,
    pub duration_secs: Option<f64>,
    pub thumbnail_url: String,
    pub is_overseas: bool,
    pub variants: Vec<NativeStreamVariant>,
    pub item_meta: HashMap<String, NativeMediaItemMeta>,
    caption_source: Option<CaptionSource>,
    pub cached_at: Instant,
}

pub(crate) fn cache_native_media(clean_url: &str, media: CachedNativeMedia) {
    if let Ok(mut guard) = native_media_cache().lock() {
        guard.insert(clean_url.to_string(), media);
    }
}

fn native_media_cache() -> &'static StdMutex<HashMap<String, CachedNativeMedia>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, CachedNativeMedia>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn build_session_http_client(
    target_url_str: &str,
    resolved_proxy: &ResolvedProxy,
    paths: &AppPaths,
    user_agent: &str,
    seed_cookies: &[(&str, &str, &str)],
    timeout_secs: Option<u64>,
) -> Result<(reqwest::Client, Arc<Jar>), String> {
    build_session_http_client_inner(
        target_url_str,
        resolved_proxy,
        paths,
        user_agent,
        seed_cookies,
        timeout_secs,
        true,
    )
}

pub(crate) fn build_caption_http_client(
    referer: &str,
    paths: &AppPaths,
    proxy: &ResolvedProxy,
) -> Result<reqwest::Client, String> {
    build_session_http_client(referer, proxy, paths, DESKTOP_CHROME_UA, &[], Some(15))
        .map(|(client, _)| client)
        .map_err(|_| "无法初始化字幕来源连接".into())
}

/// PC-BUG-016：不携带用户 Cookie 的匿名字幕客户端，供 YouTube timedtext 在带 Cookie 返回空响应或 429 时自动回退
pub(crate) fn build_anonymous_caption_http_client(
    referer: &str,
    paths: &AppPaths,
    proxy: &ResolvedProxy,
) -> Result<reqwest::Client, String> {
    build_session_http_client_inner(
        referer,
        proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(15),
        false,
    )
    .map(|(client, _)| client)
    .map_err(|_| "无法初始化匿名字幕来源连接".into())
}

/// PC-BUG-006：YouTube InnerTube 的 ANDROID_VR / IOS / MWEB 等免 JS 客户端不支持账号 Cookie
/// （实测携带账号 Cookie + SAPISIDHASH 直接 `HTTP 400`，yt-dlp 亦在传入 Cookie 时跳过这些客户端），
/// 因此 YouTube 原生提取器必须使用不注入用户 Cookie 的匿名会话。
pub(crate) fn build_youtube_innertube_client(
    resolved_proxy: &ResolvedProxy,
    paths: &AppPaths,
) -> Result<(reqwest::Client, Arc<Jar>), String> {
    build_session_http_client_inner(
        "https://www.youtube.com/",
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(20),
        false,
    )
}

fn build_session_http_client_inner(
    target_url_str: &str,
    resolved_proxy: &ResolvedProxy,
    paths: &AppPaths,
    user_agent: &str,
    seed_cookies: &[(&str, &str, &str)],
    timeout_secs: Option<u64>,
    load_user_cookies: bool,
) -> Result<(reqwest::Client, Arc<Jar>), String> {
    let jar = Arc::new(Jar::default());

    if let Some(host) = Url::parse(target_url_str)
        .ok()
        .filter(|_| load_user_cookies)
        .and_then(|parsed| parsed.host_str().map(str::to_string))
    {
        let user_cks = load_matching_cookies_for_domain(paths, &host);
        for (name, val, dom) in user_cks {
            let cookie_origin = format!("https://{}/", dom.trim_start_matches('.'));
            if let Ok(u) = Url::parse(&cookie_origin) {
                jar.add_cookie_str(&format!("{name}={val}; Domain={dom}; Path=/"), &u);
            }
        }
    }

    for &(ck_url, name, val) in seed_cookies {
        if let Ok(u) = Url::parse(ck_url) {
            if let Some(h) = u.host_str() {
                let root_dom = extract_registrable_domain(h);
                jar.add_cookie_str(&format!("{name}={val}; Domain=.{root_dom}; Path=/"), &u);
            }
        }
    }

    let mut builder = reqwest::Client::builder()
        .cookie_provider(jar.clone())
        .connect_timeout(Duration::from_secs(12))
        .user_agent(user_agent);

    if let Some(secs) = timeout_secs {
        builder = builder.timeout(Duration::from_secs(secs));
    }

    if is_domestic_direct_url(target_url_str) {
        builder = builder.no_proxy();
    } else if let Some(ref px_url) = resolved_proxy.effective_proxy {
        let px = reqwest::Proxy::all(px_url)
            .map_err(|e| format!("代理配置无效 ({px_url}): {e}"))?;
        builder = builder.proxy(px);
    } else {
        builder = builder.no_proxy();
    }

    let client = builder
        .build()
        .map_err(|e| format!("创建原生媒体网络客户端失败: {e}"))?;
    Ok((client, jar))
}

fn extract_registrable_domain(host: &str) -> String {
    let parts: Vec<&str> = host.trim_start_matches('.').split('.').collect();
    if parts.len() >= 2 {
        if parts.len() >= 3 && parts[parts.len() - 2] == "co" {
            format!(
                "{}.{}.{}",
                parts[parts.len() - 3],
                parts[parts.len() - 2],
                parts[parts.len() - 1]
            )
        } else {
            format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
        }
    } else {
        host.to_string()
    }
}

fn cookie_header_from_jar(jar: &Jar, url_str: &str) -> Option<String> {
    let u = Url::parse(url_str).ok()?;
    jar.cookies(&u)
        .and_then(|hv| hv.to_str().ok().map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty())
}

/// 从指定起始下标起按括号平衡提取完整 JSON 对象或数组字符串（自动跳过字符串字面量内的括号与转义字符）
pub fn extract_balanced_json(text: &str, start_idx: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if start_idx >= bytes.len() {
        return None;
    }
    let mut open_idx = None;
    let mut open_ch = b'{';
    let mut close_ch = b'}';
    for (offset, &b) in bytes[start_idx..].iter().enumerate() {
        if b == b'{' {
            open_idx = Some(start_idx + offset);
            open_ch = b'{';
            close_ch = b'}';
            break;
        } else if b == b'[' {
            open_idx = Some(start_idx + offset);
            open_ch = b'[';
            close_ch = b']';
            break;
        } else if !b.is_ascii_whitespace() && b != b'=' && b != b':' {
            // 允许 marker 后紧跟变量后缀（如 flashvars_123456 = {）
            if offset > 48 {
                return None;
            }
        }
    }
    let begin = open_idx?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;

    for (rel, &b) in bytes[begin..].iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == open_ch {
            depth += 1;
        } else if b == close_ch {
            depth -= 1;
            if depth == 0 {
                return text.get(begin..=begin + rel);
            }
        }
    }
    None
}

fn extract_meta_content(html: &str, prop_or_name: &str) -> Option<String> {
    let pattern = format!(
        r#"(?i)<meta[^>]+(?:property|name)\s*=\s*["']{}["'][^>]+content\s*=\s*["']([^"']+)["']"#,
        regex::escape(prop_or_name)
    );
    if let Ok(re) = Regex::new(&pattern) {
        if let Some(caps) = re.captures(html) {
            if let Some(m) = caps.get(1) {
                return Some(unescape_basic_html(m.as_str().trim()));
            }
        }
    }
    let rev_pattern = format!(
        r#"(?i)<meta[^>]+content\s*=\s*["']([^"']+)["'][^>]+(?:property|name)\s*=\s*["']{}["']"#,
        regex::escape(prop_or_name)
    );
    if let Ok(re2) = Regex::new(&rev_pattern) {
        if let Some(caps) = re2.captures(html) {
            if let Some(m) = caps.get(1) {
                return Some(unescape_basic_html(m.as_str().trim()));
            }
        }
    }
    None
}

fn unescape_basic_html(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn quality_bucket_and_label(short_edge: u32) -> (u32, &'static str) {
    if short_edge >= 2160 {
        (2160, "4K")
    } else if short_edge >= 1440 {
        (1440, "2K")
    } else if short_edge >= 1080 {
        (1080, "1080P")
    } else if short_edge >= 720 {
        (720, "720P")
    } else if short_edge >= 480 {
        (480, "480P")
    } else {
        (360, "360P")
    }
}

// ============================================================================
// 1. Pornhub (P站) 原生提取器：支持 get_media MP4 直链 + HLS Master/Media 分片流
// ============================================================================

pub fn parse_pornhub_flashvars_html(html: &str) -> Option<Value> {
    if let Some(pos) = html.find("var flashvars_") {
        let after_eq = html[pos..].find('=').map(|off| pos + off + 1)?;
        if let Some(json_str) = extract_balanced_json(html, after_eq) {
            if let Ok(val) = serde_json::from_str::<Value>(json_str) {
                return Some(val);
            }
        }
    }
    if let Some(pos) = html.find("\"mediaDefinitions\"") {
        let colon = html[pos..].find(':').map(|off| pos + off + 1)?;
        if let Some(arr_str) = extract_balanced_json(html, colon) {
            if let Ok(arr_val) = serde_json::from_str::<Value>(arr_str) {
                return Some(json!({ "mediaDefinitions": arr_val }));
            }
        }
    }
    None
}

async fn resolve_pornhub_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let seed = [
        (clean_url, "accessAgeDisclaimerPH", "1"),
        (clean_url, "accessAgeDisclaimerUK", "1"),
        (clean_url, "accessPH", "1"),
        (clean_url, "age_verified", "1"),
        (clean_url, "platform", "pc"),
    ];
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &seed,
        Some(20),
    )?;

    let resp = client
        .get(clean_url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
        .send()
        .await
        .map_err(|e| format!("连接 Pornhub 页面失败（请确认 VPN 节点畅通）: {e}"))?;

    let final_page_url = resp.url().to_string();
    let status = resp.status();
    let html = resp
        .text()
        .await
        .map_err(|e| format!("读取页面内容失败: {e}"))?;

    if !status.is_success() {
        return Err(format!("站点返回 HTTP {status}"));
    }

    let Some(flashvars) = parse_pornhub_flashvars_html(&html) else {
        let lower_html = html.to_ascii_lowercase();
        if lower_html.contains("captcha") || lower_html.contains("turnstile") {
            return Err(check_video_compliance_error_pub(
                "CAPTCHA verification required",
                has_configured_video_cookies(paths),
            ));
        }
        return Err(
            "未能从页面提取到视频流定义（该视频可能已下架、需专属会员登录或节点受限，可点击下方「弹出内置窗口一键登录」登录账号后重试）"
                .to_string(),
        );
    };

    let title = flashvars
        .get("video_title")
        .and_then(|v| v.as_str())
        .map(unescape_basic_html)
        .or_else(|| extract_meta_content(&html, "og:title"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Pornhub_Video".to_string());

    let thumbnail_url = flashvars
        .get("image_url")
        .and_then(|v| v.as_str())
        .map(|s| s.replace("\\/", "/"))
        .or_else(|| extract_meta_content(&html, "og:image"))
        .unwrap_or_default();

    let duration_secs = flashvars.get("video_duration").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    });

    let uploader = extract_pornhub_uploader(&html).unwrap_or_default();

    let defs = flashvars
        .get("mediaDefinitions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // 按分辨率收集候选：同清晰度优先选择单文件 MP4 直链，其次选择 HLS 分片流
    let mut mp4_by_res = BTreeMap::<u32, String>::new();
    let mut hls_by_res = BTreeMap::<u32, String>::new();
    let mut master_hls_urls = Vec::<String>::new();

    for d in &defs {
        let fmt = d
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let vurl = d
            .get("videoUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace("\\/", "/")
            .trim()
            .to_string();
        if vurl.is_empty() {
            continue;
        }

        let single_q = d.get("quality").and_then(|q| {
            q.as_u64()
                .map(|n| n as u32)
                .or_else(|| q.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
        });

        if fmt == "mp4" {
            if vurl.contains("get_media") || d.get("remote").and_then(|b| b.as_bool()).unwrap_or(false) {
                if let Ok(gm_resp) = client
                    .get(&vurl)
                    .header(reqwest::header::REFERER, &final_page_url)
                    .header("X-Requested-With", "XMLHttpRequest")
                    .send()
                    .await
                {
                    if let Ok(gm_arr) = gm_resp.json::<Vec<Value>>().await {
                        for item in gm_arr {
                            let iq = item.get("quality").and_then(|q| {
                                q.as_u64()
                                    .map(|n| n as u32)
                                    .or_else(|| q.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
                            });
                            let iurl = item
                                .get("videoUrl")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .replace("\\/", "/")
                                .trim()
                                .to_string();
                            if let (Some(h), false) = (iq, iurl.is_empty()) {
                                let (bucket, _) = quality_bucket_and_label(h);
                                mp4_by_res.insert(bucket, iurl);
                            }
                        }
                    }
                }
            } else if let Some(h) = single_q {
                let (bucket, _) = quality_bucket_and_label(h);
                mp4_by_res.insert(bucket, vurl);
            }
        } else if fmt == "hls" {
            if let Some(h) = single_q {
                let (bucket, _) = quality_bucket_and_label(h);
                hls_by_res.entry(bucket).or_insert(vurl);
            } else {
                master_hls_urls.push(vurl);
            }
        }
    }

    // 若仍未拆出单分辨率流，解析 Master HLS 播放列表获取各分辨率子流
    if mp4_by_res.is_empty() && hls_by_res.is_empty() {
        for m_url in master_hls_urls.iter().take(2) {
            if let Ok(m_resp) = client
                .get(m_url)
                .header(reqwest::header::REFERER, &final_page_url)
                .send()
                .await
            {
                if let Ok(m_txt) = m_resp.text().await {
                    for (short_h, sub_u) in parse_hls_master_variants(&m_txt, m_url, true) {
                        let (bucket, _) = quality_bucket_and_label(short_h);
                        hls_by_res.entry(bucket).or_insert(sub_u);
                    }
                }
            }
        }
    }

    let mut all_heights: Vec<u32> = mp4_by_res
        .keys()
        .chain(hls_by_res.keys())
        .copied()
        .collect();
    all_heights.sort_unstable();
    all_heights.dedup();
    all_heights.reverse();

    let mut variants = Vec::new();
    for h in all_heights {
        let (_, label) = quality_bucket_and_label(h);
        // 优先选择 HLS 分片流：绕过 Pornhub CDN 对单条 MP4 连接的服务端限速，跑满 10 路并发分片带宽
        if let Some(hls_u) = hls_by_res.get(&h) {
            let ck = cookie_header_from_jar(&jar, hls_u)
                .or_else(|| cookie_header_from_jar(&jar, &final_page_url));
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: label.to_string(),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::HlsPlaylist {
                    m3u8_url: hls_u.clone(),
                    referer: final_page_url.clone(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck,
                },
            });
        } else if let Some(mp4_u) = mp4_by_res.get(&h) {
            let ck = cookie_header_from_jar(&jar, mp4_u)
                .or_else(|| cookie_header_from_jar(&jar, &final_page_url));
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: label.to_string(),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: mp4_u.clone(),
                    referer: final_page_url.clone(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck,
                },
            });
        }
    }

    if variants.is_empty() {
        return Err("未能提取到可用的 Pornhub 视频流，请尝试在「视频账号登录」中登录账号后重试".to_string());
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "PornHub".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(
            video_captions::pornhub_caption_tracks(&flashvars, &final_page_url)
                .into_iter().chain(video_captions::webpage_caption_tracks(&html, &final_page_url))
                .collect(),
        )),
        cached_at: Instant::now(),
    })
}

fn extract_pornhub_uploader(html: &str) -> Option<String> {
    let re = Regex::new(r#"class="usernameBadgesWrapper"[^>]*>[\s\S]{0,240}?<a[^>]*>([^<]+)</a>"#).ok()?;
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| unescape_basic_html(m.as_str().trim()))
}

// ============================================================================
// 2. 抖音 (Douyin) 自研免登录无水印全画质提取器（参考 link-downloader DouyinShareIE）
//    - 预置 gfkadpd + 3 次重试获取 ttwid，绕过分享页反爬拦截
//    - 直接通过 video.play_addr.uri 请求 aweme.snssdk.com/aweme/v1/play/?video_id=...&ratio=...
//      彻底突破“作者未开启允许保存/无下载按钮”限制，并并行探测 540p/720p/1080p/原画 (最高 4K H.265)
//    - 支持抖音图集/幻灯片 (images) 及其配乐提取
// ============================================================================

pub fn extract_douyin_aweme_id(url_str: &str) -> Option<String> {
    if let Ok(parsed) = Url::parse(url_str) {
        for (k, v) in parsed.query_pairs() {
            if k == "modal_id" || k == "aweme_id" || k == "item_id" {
                let d: String = v.chars().filter(|c| c.is_ascii_digit()).collect();
                if d.len() >= 15 {
                    return Some(d);
                }
            }
        }
    }
    let re = Regex::new(r"(?:video|note|slides)/(\d{15,22})").ok()?;
    re.captures(url_str)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn douyin_gallery_page(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        let path = url.path();
        path.contains("/note/") || path.contains("/slides/")
    })
}

fn douyin_images(item: &Value) -> Option<&Vec<Value>> {
    [
        "/images",
        "/image_post_info/images",
        "/imagePostInfo/images",
        "/image_infos",
        "/slides",
        "/aweme_detail/images",
    ]
    .iter()
    .find_map(|path| item.pointer(path)?.as_array().filter(|a| !a.is_empty()))
}

fn json_as_u64_flexible(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn is_audio_only_media_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        let lower = u.path().to_ascii_lowercase();
        lower.ends_with(".mp3")
            || lower.ends_with(".m4a")
            || lower.ends_with(".aac")
            || lower.ends_with(".wav")
    })
}

fn is_image_media_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        let lower = u.path().to_ascii_lowercase();
        lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".png")
            || lower.ends_with(".webp")
            || lower.ends_with(".gif")
            || lower.ends_with(".heic")
            || lower.ends_with(".heif")
            || lower.ends_with(".avif")
    })
}

fn is_video_media_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        let lower = u.path().to_ascii_lowercase();
        lower.ends_with(".mp4")
            || lower.ends_with(".m3u8")
            || lower.ends_with(".mov")
            || lower.contains("/play/")
            || lower.contains("/playwm/")
    })
}

fn extract_douyin_item_image_url(image: &Value) -> Option<(String, String)> {
    let candidates: Vec<(Url, &'static str)> = [
        "/url_list",
        "/urlList",
        "/download_url_list",
        "/downloadUrlList",
        "/display_image/url_list",
        "/displayImage/urlList",
        "/origin_url/url_list",
        "/image/url_list",
    ]
    .iter()
    .filter_map(|path| image.pointer(path)?.as_array())
    .flatten()
    .filter_map(|item| {
        item.as_str()
            .or_else(|| item.get("url").and_then(Value::as_str))
            .or_else(|| item.get("src").and_then(Value::as_str))
    })
    .map(|s| s.replace("\\u002F", "/").replace("\\/", "/"))
    .filter(|s| !is_video_media_url(s) && !is_audio_only_media_url(s))
    .filter_map(|s| Url::parse(&s).ok())
    .filter(|u| matches!(u.scheme(), "https" | "http") && u.host_str().is_some())
    .map(|u| {
        let path = u.path().to_ascii_lowercase();
        let ext = ["webp", "png", "gif", "avif", "heic", "jpeg"]
            .into_iter()
            .find(|ext| path.ends_with(&format!(".{ext}")))
            .unwrap_or("jpg");
        (u, ext)
    })
    .collect();

    // 优先选择跨平台通用图片格式（jpg/jpeg/png/webp/gif），其次才降级到 heic/avif，避免手机/电脑预览与下载兼容问题
    let chosen = candidates
        .iter()
        .find(|(_, ext)| matches!(*ext, "jpg" | "jpeg" | "png" | "webp" | "gif"))
        .or_else(|| candidates.first())?;
    Some((chosen.0.to_string(), chosen.1.to_string()))
}

fn pick_clean_douyin_video_url_from_value(val: &Value) -> Option<String> {
    let check_raw = |raw: &str| -> Option<String> {
        let clean = convert_douyin_watermark_url_to_clean(raw.trim());
        if clean.is_empty()
            || is_audio_only_media_url(&clean)
            || is_image_media_url(&clean)
        {
            return None;
        }
        Url::parse(&clean)
            .ok()
            .filter(|p| matches!(p.scheme(), "https" | "http") && p.host_str().is_some())
            .map(|_| clean)
    };

    if let Some(s) = val.as_str() {
        return check_raw(s);
    }
    if let Some(arr) = val.as_array() {
        for elem in arr {
            if let Some(found) = pick_clean_douyin_video_url_from_value(elem) {
                return Some(found);
            }
        }
        return None;
    }
    if let Some(obj) = val.as_object() {
        for key in ["url_list", "urlList", "src", "url"] {
            if let Some(sub) = obj.get(key) {
                if let Some(found) = pick_clean_douyin_video_url_from_value(sub) {
                    return Some(found);
                }
            }
        }
    }
    None
}

struct DouyinEmbeddedVideo {
    url: String,
    height: u32,
    estimated_bytes: Option<u64>,
    duration_secs: Option<f64>,
    cover_url: Option<String>,
}

fn extract_douyin_video_object(vid_obj: &Value) -> Option<DouyinEmbeddedVideo> {
    if !vid_obj.is_object() {
        return None;
    }
    let src_w = vid_obj.get("width").and_then(json_as_u64_flexible).unwrap_or(0) as u32;
    let src_h = vid_obj.get("height").and_then(json_as_u64_flexible).unwrap_or(0) as u32;
    let duration_secs = vid_obj
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|&d| d > 0.0)
        .map(|d| if d > 1000.0 { d / 1000.0 } else { d });
    let cover_url = [
        "/cover/url_list/0",
        "/origin_cover/url_list/0",
        "/dynamic_cover/url_list/0",
        "/cover/urlList/0",
    ]
    .iter()
    .find_map(|p| vid_obj.pointer(p).and_then(Value::as_str))
    .map(|s| s.replace("\\u002F", "/").replace("\\/", "/"))
    .filter(|s| Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.host_str().is_some()));

    let mut best_candidate: Option<(u32, u64, String)> = None;
    for br_path in ["/bit_rate", "/bitRate", "/bitRateList", "/bit_rate_list"] {
        if let Some(bit_rates) = vid_obj.pointer(br_path).and_then(Value::as_array) {
            for br in bit_rates {
                let pa = br
                    .get("play_addr")
                    .or_else(|| br.get("playAddr"))
                    .unwrap_or(br);
                if let Some(clean_u) = pick_clean_douyin_video_url_from_value(pa) {
                    let w = pa
                        .get("width")
                        .or_else(|| br.get("width"))
                        .and_then(json_as_u64_flexible)
                        .unwrap_or(src_w as u64) as u32;
                    let h = pa
                        .get("height")
                        .or_else(|| br.get("height"))
                        .and_then(json_as_u64_flexible)
                        .unwrap_or(src_h as u64) as u32;
                    let short_edge = if w > 0 && h > 0 { w.min(h) } else { h.max(w) };
                    let sz = pa
                        .get("data_size")
                        .or_else(|| pa.get("dataSize"))
                        .or_else(|| br.get("data_size"))
                        .or_else(|| br.get("dataSize"))
                        .and_then(json_as_u64_flexible)
                        .unwrap_or(0);
                    let replace = best_candidate
                        .as_ref()
                        .is_none_or(|(bh, bsz, _)| (short_edge, sz) > (*bh, *bsz));
                    if replace {
                        best_candidate = Some((short_edge, sz, clean_u));
                    }
                }
            }
        }
    }

    if let Some((short_edge, sz, url)) = best_candidate {
        return Some(DouyinEmbeddedVideo {
            url,
            height: short_edge,
            estimated_bytes: (sz > 0).then_some(sz),
            duration_secs,
            cover_url,
        });
    }

    for list_path in [
        "/play_addr/url_list",
        "/playAddr/urlList",
        "/play_addr",
        "/playAddr",
        "/play_addr_h264/url_list",
        "/download_addr/url_list",
        "/play_url/url_list",
        "/playUrl/urlList",
        "/play_url",
        "/playUrl",
        "/url_list",
        "/urlList",
        "/url",
        "/src",
    ] {
        if let Some(node) = vid_obj.pointer(list_path) {
            if let Some(clean_u) = pick_clean_douyin_video_url_from_value(node) {
                let pa = vid_obj
                    .get("play_addr")
                    .or_else(|| vid_obj.get("playAddr"))
                    .filter(|v| v.is_object())
                    .unwrap_or(vid_obj);
                let w = pa.get("width").and_then(json_as_u64_flexible).unwrap_or(src_w as u64) as u32;
                let h = pa.get("height").and_then(json_as_u64_flexible).unwrap_or(src_h as u64) as u32;
                let short_edge = if w > 0 && h > 0 { w.min(h) } else { h.max(w) };
                let sz = pa
                    .get("data_size")
                    .or_else(|| pa.get("dataSize"))
                    .and_then(json_as_u64_flexible)
                    .filter(|&n| n > 0);
                return Some(DouyinEmbeddedVideo {
                    url: clean_u,
                    height: short_edge,
                    estimated_bytes: sz,
                    duration_secs,
                    cover_url,
                });
            }
        }
    }

    let uri = vid_obj
        .pointer("/play_addr/uri")
        .or_else(|| vid_obj.pointer("/playAddr/uri"))
        .or_else(|| vid_obj.get("vid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.ends_with(".mp3")
                && !s.ends_with(".m4a")
                && !s.ends_with(".aac")
                && !s.starts_with("http")
        });
    if let Some(video_id) = uri {
        let short_edge = if src_w > 0 && src_h > 0 {
            src_w.min(src_h)
        } else {
            src_h.max(src_w)
        };
        return Some(DouyinEmbeddedVideo {
            url: format!(
                "https://aweme.snssdk.com/aweme/v1/play/?video_id={}&ratio=1080p&line=0",
                crate::storage::percent_encode_component(video_id)
            ),
            height: short_edge,
            estimated_bytes: None,
            duration_secs,
            cover_url,
        });
    }

    None
}

fn extract_douyin_entry_video(entry: &Value) -> Option<DouyinEmbeddedVideo> {
    for key in [
        "video",
        "video_info",
        "videoInfo",
        "live_photo_video",
        "livePhotoVideo",
        "live_photo",
        "livePhoto",
        "live_photo_info",
        "livePhotoInfo",
    ] {
        if let Some(vid_obj) = entry.get(key) {
            if let Some(nested) = vid_obj.get("video") {
                if let Some(found) = extract_douyin_video_object(nested) {
                    return Some(found);
                }
            }
            if let Some(found) = extract_douyin_video_object(vid_obj) {
                return Some(found);
            }
        }
    }
    None
}

fn douyin_entry_expects_video(entry: &Value) -> bool {
    let clip_type = entry
        .get("clip_type")
        .or_else(|| entry.get("clipType"))
        .and_then(json_as_u64_flexible);
    let live_photo_type = entry
        .get("live_photo_type")
        .or_else(|| entry.get("livePhotoType"))
        .and_then(json_as_u64_flexible)
        .unwrap_or(0);
    let is_live = entry
        .get("is_live_photo")
        .or_else(|| entry.get("isLivePhoto"))
        .or_else(|| entry.get("livePhoto"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || entry.get("live_photo").is_some_and(|v| v == &Value::Bool(true) || v.is_object())
        || entry.get("livePhoto").is_some_and(Value::is_object);
    let media_type = entry
        .get("media_type")
        .or_else(|| entry.get("mediaType"))
        .and_then(json_as_u64_flexible);
    matches!(clip_type, Some(2 | 3 | 4 | 5)) || live_photo_type > 0 || is_live || media_type == Some(4)
}

fn douyin_images_missing_expected_video(images: &[Value]) -> bool {
    images
        .iter()
        .any(|entry| douyin_entry_expects_video(entry) && extract_douyin_entry_video(entry).is_none())
}

fn extract_douyin_top_live_photo_video(item: &Value) -> Option<DouyinEmbeddedVideo> {
    for ptr in [
        "/image_info/live_photo/video",
        "/image_info/live_photo_info/video",
        "/image_info/live_photo",
        "/live_photo/video",
        "/live_photo",
    ] {
        if let Some(v) = item.pointer(ptr) {
            if let Some(found) = extract_douyin_video_object(v) {
                return Some(found);
            }
        }
    }
    None
}

fn douyin_item_video_slide_count(item: &Value) -> usize {
    let from_images = douyin_images(item)
        .map(|imgs| {
            imgs.iter()
                .filter(|entry| extract_douyin_entry_video(entry).is_some())
                .count()
        })
        .unwrap_or(0);
    if from_images > 0 {
        from_images
    } else if extract_douyin_top_live_photo_video(item).is_some() {
        1
    } else {
        0
    }
}

fn douyin_multimodal_variants(
    item: &Value,
    images: &[Value],
    cookie_header: Option<String>,
) -> Result<(Vec<NativeStreamVariant>, HashMap<String, NativeMediaItemMeta>, String), String> {
    enum RawSlide {
        Image {
            index: usize,
            url: String,
            ext: String,
            is_live_still: bool,
        },
        Video {
            index: usize,
            video: DouyinEmbeddedVideo,
            fallback_thumb: Option<String>,
            is_live_video: bool,
        },
    }

    let mut slides: Vec<RawSlide> = Vec::new();
    let mut has_video_item = false;
    let mut has_image_item = false;
    let top_live_video = extract_douyin_top_live_photo_video(item);

    for (idx, entry) in images.iter().enumerate() {
        let n = idx + 1;
        let image_opt = extract_douyin_item_image_url(entry);
        let mut video_opt = extract_douyin_entry_video(entry);
        let mut from_top_live = false;
        if video_opt.is_none() && idx == 0 {
            if let Some(ref lv) = top_live_video {
                video_opt = Some(DouyinEmbeddedVideo {
                    url: lv.url.clone(),
                    height: lv.height,
                    estimated_bytes: lv.estimated_bytes,
                    duration_secs: lv.duration_secs,
                    cover_url: lv.cover_url.clone(),
                });
                from_top_live = true;
            }
        }
        let clip_type = entry
            .get("clip_type")
            .or_else(|| entry.get("clipType"))
            .and_then(json_as_u64_flexible);
        let live_photo_type = entry
            .get("live_photo_type")
            .or_else(|| entry.get("livePhotoType"))
            .and_then(json_as_u64_flexible)
            .unwrap_or(0);
        let is_live_flag = from_top_live
            || entry
                .get("is_live_photo")
                .or_else(|| entry.get("isLivePhoto"))
                .or_else(|| entry.get("livePhoto"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
            || entry.get("live_photo").is_some_and(|v| v == &Value::Bool(true) || v.is_object())
            || entry.get("livePhoto").is_some_and(Value::is_object);
        let media_type = entry
            .get("media_type")
            .or_else(|| entry.get("mediaType"))
            .and_then(json_as_u64_flexible);

        match (image_opt, video_opt) {
            (Some((url, ext)), None) => {
                has_image_item = true;
                slides.push(RawSlide::Image {
                    index: n,
                    url,
                    ext,
                    is_live_still: false,
                });
            }
            (img_opt, Some(video)) => {
                let is_pure_video = matches!(clip_type, Some(3 | 4))
                    || media_type == Some(4)
                    || img_opt.is_none();
                let is_live_photo = !is_pure_video
                    && (matches!(clip_type, Some(2 | 5)) || live_photo_type > 0 || is_live_flag);
                let is_long_video = !is_pure_video
                    && !is_live_photo
                    && video.duration_secs.unwrap_or(0.0) >= 4.0;
                let fallback_thumb = img_opt.as_ref().map(|(u, _)| u.clone());

                has_video_item = true;
                slides.push(RawSlide::Video {
                    index: n,
                    video,
                    fallback_thumb,
                    is_live_video: is_live_photo,
                });

                if !is_pure_video && !is_long_video {
                    if let Some((url, ext)) = img_opt {
                        has_image_item = true;
                        slides.push(RawSlide::Image {
                            index: n,
                            url,
                            ext,
                            is_live_still: is_live_photo,
                        });
                    }
                }
            }
            (None, None) => {
                return Err(format!("抖音图集第 {n} 项缺少有效图片或视频地址，请重新解析"));
            }
        }
    }

    // 兜底：若 images 仅含静态图，但顶层 item.video 为真实有效视频（宽/高/时长均 > 0 且提取到非音频/非图片真实视频流），
    // 一并暴露为视频项供用户与图片同屏自由勾选（兼容 aweme_type 68/150 混排作品）
    if !has_video_item {
        if let Some(top_vid_obj) = item.get("video") {
            let w = top_vid_obj.get("width").and_then(json_as_u64_flexible).unwrap_or(0);
            let h = top_vid_obj.get("height").and_then(json_as_u64_flexible).unwrap_or(0);
            let dur = top_vid_obj.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            if w > 0 && h > 0 && dur > 0.0 {
                if let Some(video) = extract_douyin_video_object(top_vid_obj) {
                    has_video_item = true;
                    slides.push(RawSlide::Video {
                        index: images.len() + 1,
                        video,
                        fallback_thumb: None,
                        is_live_video: false,
                    });
                }
            }
        }
    }

    let is_multimodal = has_video_item && (has_image_item || slides.len() > 1);
    let mut variants: Vec<NativeStreamVariant> = Vec::with_capacity(slides.len());
    let mut item_meta: HashMap<String, NativeMediaItemMeta> = HashMap::new();
    let mut primary_thumb = String::new();

    for slide in slides {
        match slide {
            RawSlide::Image {
                index,
                url,
                ext,
                is_live_still,
            } => {
                if primary_thumb.is_empty() {
                    primary_thumb = url.clone();
                }
                let id = format!("image_{index}");
                let label = if is_live_still {
                    format!("第 {index} 项 · 实况照片")
                } else if is_multimodal || has_video_item {
                    format!("第 {index} 项 · 照片")
                } else {
                    format!("第 {index} 张")
                };
                item_meta.insert(
                    id.clone(),
                    NativeMediaItemMeta {
                        thumbnail: Some(url.clone()),
                        duration_secs: None,
                    },
                );
                variants.push(NativeStreamVariant {
                    id,
                    label,
                    height: 0,
                    is_audio_only: false,
                    ext,
                    estimated_bytes: None,
                    source: NativeStreamSource::DirectHttp {
                        url,
                        referer: "https://www.douyin.com/".into(),
                        user_agent: IOS_SAFARI_UA.into(),
                        cookie_header: None,
                    },
                });
            }
            RawSlide::Video {
                index,
                video,
                fallback_thumb,
                is_live_video,
            } => {
                let thumb = video.cover_url.or(fallback_thumb);
                if primary_thumb.is_empty() {
                    if let Some(ref t) = thumb {
                        primary_thumb = t.clone();
                    }
                }
                let id = format!("slide_video_{index}");
                let res_tag = if video.height > 0 {
                    let (_, q_label) = quality_bucket_and_label(video.height.max(360));
                    format!(" · {q_label}")
                } else {
                    String::new()
                };
                let label = if is_live_video {
                    format!("第 {index} 项 · 实况视频{res_tag}")
                } else {
                    format!("第 {index} 项 · 视频{res_tag}")
                };
                item_meta.insert(
                    id.clone(),
                    NativeMediaItemMeta {
                        thumbnail: thumb,
                        duration_secs: video.duration_secs,
                    },
                );
                variants.push(NativeStreamVariant {
                    id,
                    label,
                    height: video.height.max(720),
                    is_audio_only: false,
                    ext: "mp4".into(),
                    estimated_bytes: video.estimated_bytes,
                    source: NativeStreamSource::DirectHttp {
                        url: video.url,
                        referer: "https://www.douyin.com/".into(),
                        user_agent: IOS_SAFARI_UA.into(),
                        cookie_header: cookie_header.clone(),
                    },
                });
            }
        }
    }

    if let Some(music_u) = item
        .pointer("/music/play_url/url_list/0")
        .or_else(|| item.pointer("/music/play_url/uri"))
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        let clean_m = convert_douyin_watermark_url_to_clean(music_u);
        variants.push(NativeStreamVariant {
            id: "audio_m4a".to_string(),
            label: "作品原声配乐".to_string(),
            height: 0,
            is_audio_only: true,
            ext: if clean_m.to_ascii_lowercase().contains(".mp3") {
                "mp3".to_string()
            } else {
                "m4a".to_string()
            },
            estimated_bytes: None,
            source: NativeStreamSource::DirectHttp {
                url: clean_m,
                referer: "https://www.douyin.com/".to_string(),
                user_agent: IOS_SAFARI_UA.to_string(),
                cookie_header,
            },
        });
    }

    Ok((variants, item_meta, primary_thumb))
}

#[cfg(test)]
fn douyin_image_variants(images: &[Value]) -> Result<Vec<NativeStreamVariant>, String> {
    let dummy = serde_json::json!({"aweme_type": 68});
    let (variants, _, _) = douyin_multimodal_variants(&dummy, images, None)?;
    Ok(variants.into_iter().filter(|v| !v.is_audio_only).collect())
}

pub(crate) fn build_douyin_multimodal_media_from_item(
    aweme_id: &str,
    item: &Value,
    cookie_header: Option<String>,
) -> Result<CachedNativeMedia, String> {
    let images = douyin_images(item)
        .ok_or_else(|| "抖音图集未返回图片列表，请刷新授权或稍后重试".to_string())?;
    let (variants, item_meta, thumb) = douyin_multimodal_variants(item, images, cookie_header)?;
    let title = item
        .get("desc")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("抖音_{aweme_id}"));
    let uploader = item
        .pointer("/author/nickname")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(CachedNativeMedia {
        clean_url: format!("https://www.douyin.com/note/{aweme_id}"),
        title,
        uploader,
        extractor: "Douyin".to_string(),
        duration_secs: None,
        thumbnail_url: thumb,
        is_overseas: false,
        variants,
        item_meta,
        caption_source: None,
        cached_at: Instant::now(),
    })
}

fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) { Some("jpg") }
    else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { Some("png") }
    else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { Some("gif") }
    else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") { Some("webp") }
    else {
        match bytes.get(4..12)? {
            b"ftypavif" | b"ftypavis" => Some("avif"),
            b"ftypheic" | b"ftypheix" | b"ftyphevc" | b"ftyphevx" => Some("heic"),
            b"ftypmif1" | b"ftypmsf1" => Some("heif"),
            _ => None,
        }
    }
}

pub fn find_douyin_aweme_node(val: &Value) -> Option<&Value> {
    match val {
        Value::Object(map) => {
            if (map.contains_key("desc") || map.contains_key("aweme_id") || map.contains_key("awemeId"))
                && (val.pointer("/video/play_addr").is_some() || douyin_images(val).is_some())
            {
                return Some(val);
            }
            for child in map.values() {
                if let Some(found) = find_douyin_aweme_node(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = find_douyin_aweme_node(item) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_douyin_video_info_res(val: &Value) -> Option<&Value> {
    if let Some(loader) = val.get("loaderData").and_then(|v| v.as_object()) {
        for child in loader.values() {
            for key in ["videoInfoRes", "videoInfo", "noteInfoRes", "slidesInfoRes", "detailInfoRes"] {
                if let Some(res) = child.get(key) {
                    if res.is_object() {
                        return Some(res);
                    }
                }
            }
        }
    }
    None
}

fn is_douyin_waf_html(html: &str) -> bool {
    let head = html.get(..html.len().min(6000)).unwrap_or(html).to_ascii_lowercase();
    head.contains("waf_js")
        || head.contains("wafchallengeid")
        || head.contains("argus-csp-token")
        || head.contains("/waf-jschallenge/")
}

pub fn convert_douyin_watermark_url_to_clean(raw_url: &str) -> String {
    raw_url
        .replace("\\u002F", "/")
        .replace("\\/", "/")
        .replace("/playwm/", "/play/")
}

async fn resolve_douyin_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let seed = [("https://www.iesdouyin.com/", "gfkadpd", "1243,16720")];
    let (client, jar) = build_session_http_client(
        "https://www.iesdouyin.com/",
        resolved_proxy,
        paths,
        IOS_SAFARI_UA,
        &seed,
        Some(15),
    )?;

    // 若为 v.douyin.com 短链或其他跳转链接，自动追踪获取 aweme_id
    let mut gallery_page = douyin_gallery_page(clean_url);
    let mut aweme_id = extract_douyin_aweme_id(clean_url);
    if aweme_id.is_none() {
        if let Ok(resp) = client
            .get(clean_url)
            .header(reqwest::header::REFERER, "https://www.douyin.com/")
            .send()
            .await
        {
            let final_u = resp.url().to_string();
            gallery_page |= douyin_gallery_page(&final_u);
            aweme_id = extract_douyin_aweme_id(&final_u);
        }
    }
    let aweme_id = aweme_id
        .ok_or_else(|| "未能从抖音链接中识别到有效作品 ID，请确认粘贴了完整的抖音分享链接".to_string())?;

    let video_page = format!("https://www.iesdouyin.com/share/video/{aweme_id}/");
    let slides_page = format!("https://www.iesdouyin.com/share/slides/{aweme_id}/");
    let note_page = format!("https://www.iesdouyin.com/share/note/{aweme_id}/");
    let mut share_url = video_page.clone();
    let mut matched_item: Option<Value> = None;
    let mut filter_reason: Option<String> = None;

    let fetch_page_item = |target_url: String| {
        let req_client = client.clone();
        async move {
            let resp = tokio::time::timeout(
                Duration::from_secs(7),
                req_client
                    .get(&target_url)
                    .header(reqwest::header::REFERER, "https://www.douyin.com/")
                    .header(
                        reqwest::header::ACCEPT,
                        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                    )
                    .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9")
                    .send(),
            )
            .await
            .ok()?
            .ok()?;
            let html = tokio::time::timeout(Duration::from_secs(6), resp.text())
                .await
                .ok()?
                .ok()?;
            if is_douyin_waf_html(&html) {
                return None;
            }
            let router_json = extract_douyin_router_json(&html)?;
            if let Some(res) = find_douyin_video_info_res(&router_json) {
                if let Some(first_item) = res.pointer("/item_list/0").filter(|v| v.is_object()) {
                    return Some(Ok(first_item.clone()));
                }
                if let Some(reason) = res
                    .pointer("/filter_list/0/detail_msg")
                    .or_else(|| res.pointer("/filter_list/0/filter_reason"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    return Some(Err(reason));
                }
            }
            find_douyin_aweme_node(&router_json).map(|n| Ok(n.clone()))
        }
    };

    // 最多重试 3~4 次：首次请求让服务端下发 ttwid Cookie，后续请求即可稳定拿回完整 _ROUTER_DATA。
    // 图文/混排链接优先探测 /share/note/（SSR _ROUTER_DATA 命中率最高），其次 /share/slides/ 与 /share/video/。
    let attempts: Vec<String> = if gallery_page {
        vec![
            note_page.clone(),
            slides_page.clone(),
            video_page.clone(),
            note_page.clone(),
        ]
    } else {
        vec![video_page.clone(), video_page.clone(), video_page.clone()]
    };

    let mut fetched_urls: HashSet<String> = HashSet::new();
    for (attempt, candidate_url) in attempts.iter().enumerate() {
        share_url = candidate_url.clone();
        fetched_urls.insert(candidate_url.clone());
        match fetch_page_item(candidate_url.clone()).await {
            Some(Ok(found)) => {
                if gallery_page && douyin_images(&found).is_none() {
                    if matched_item.is_none() {
                        matched_item = Some(found);
                    }
                    continue;
                }
                matched_item = Some(found);
                break;
            }
            Some(Err(reason)) => {
                filter_reason = Some(reason);
                if !gallery_page {
                    break;
                }
            }
            None => {}
        }
        if attempt + 1 < attempts.len() {
            tokio::time::sleep(Duration::from_millis(220)).await;
        }
    }

    // 关键：抖音多模态（图文+视频混排 / 实况图文）短链常跳转至 /share/video/{id}/ 且该页常隐去 images 列表或裁剪掉其中视频项的 video/clip_type 字段。
    // 当未拿到 images、缺失预期视频、或拿到 images 但尚未发现任何内嵌视频项时，主动探测 /share/note/ 与 /share/slides/ 并择优合并。
    let needs_slides_probe = match matched_item.as_ref() {
        Some(item) => {
            douyin_images(item).is_none()
                || douyin_images(item).is_some_and(|imgs| douyin_images_missing_expected_video(imgs))
                || (douyin_images(item).is_some() && douyin_item_video_slide_count(item) == 0)
        }
        None => !gallery_page && filter_reason.is_none(),
    };

    if needs_slides_probe {
        let probe_urls = vec![note_page.clone(), slides_page.clone()];
        for probe_url in probe_urls {
            if fetched_urls.contains(&probe_url) && matched_item.as_ref().and_then(douyin_images).is_some() {
                continue;
            }
            fetched_urls.insert(probe_url.clone());
            if let Some(Ok(slides_item)) = fetch_page_item(probe_url.clone()).await {
                if let Some(new_images) = douyin_images(&slides_item) {
                    let existing_missing = matched_item
                        .as_ref()
                        .and_then(douyin_images)
                        .map(|imgs| douyin_images_missing_expected_video(imgs))
                        .unwrap_or(true);
                    let existing_vid_count = matched_item
                        .as_ref()
                        .map(douyin_item_video_slide_count)
                        .unwrap_or(0);
                    let new_vid_count = douyin_item_video_slide_count(&slides_item);
                    let new_better = matched_item.as_ref().and_then(douyin_images).is_none()
                        || (existing_missing && !douyin_images_missing_expected_video(new_images))
                        || new_vid_count > existing_vid_count;
                    if new_better {
                        let mut merged = slides_item;
                        if let (Some(prev), Some(obj)) = (matched_item.as_ref(), merged.as_object_mut()) {
                            if !obj.contains_key("music") {
                                if let Some(m) = prev.get("music") {
                                    obj.insert("music".to_string(), m.clone());
                                }
                            }
                            if !obj.contains_key("desc") {
                                if let Some(d) = prev.get("desc") {
                                    obj.insert("desc".to_string(), d.clone());
                                }
                            }
                            if !obj.contains_key("video") {
                                if let Some(v) = prev.get("video") {
                                    obj.insert("video".to_string(), v.clone());
                                }
                            }
                        }
                        share_url = probe_url;
                        matched_item = Some(merged);
                        if new_vid_count > 0 {
                            break;
                        }
                    }
                }
            }
        }
    }

    let item = match matched_item {
        Some(v) => v,
        None => {
            if let Some(reason) = filter_reason {
                return Err(format!("抖音未返回作品数据：{reason}"));
            }
            return Err(
                "未能从抖音分享页提取作品数据（可能已删除、设为私密或触发临时风控，可稍后重试或在下方登录抖音账号）"
                    .to_string(),
            );
        }
    };

    let ck = cookie_header_from_jar(&jar, &share_url);

    if douyin_images(&item).is_some() {
        return build_douyin_multimodal_media_from_item(&aweme_id, &item, ck);
    }
    if matches!(item.get("aweme_type").and_then(Value::as_u64), Some(68 | 150))
        || gallery_page
    {
        return Err("抖音图集未返回图片列表，请刷新授权或稍后重试".into());
    }

    let title = item
        .get("desc")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("抖音_{aweme_id}"));

    let uploader = item
        .pointer("/author/nickname")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let raw_dur = item.pointer("/video/duration").and_then(|v| v.as_f64());
    let duration_secs = raw_dur.map(|d| if d > 1000.0 { d / 1000.0 } else { d });

    let thumbnail_url = item
        .pointer("/video/cover/url_list/0")
        .or_else(|| item.pointer("/video/origin_cover/url_list/0"))
        .and_then(|v| v.as_str())
        .map(|s| s.replace("\\u002F", "/").replace("\\/", "/"))
        .unwrap_or_default();

    let src_w = item.pointer("/video/width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let src_h = item.pointer("/video/height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let play_uri = item
        .pointer("/video/play_addr/uri")
        .or_else(|| item.pointer("/video/vid"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut variants: Vec<NativeStreamVariant> = Vec::new();

    // 核心通道：通过 aweme.snssdk.com/aweme/v1/play/?video_id={uri}&ratio={ratio}&line=0
    // 即使作者禁止保存/关闭下载按钮，也能免登录直出 540p / 720p / 1080p / 原画 (最高 4K H.265) 无水印直链！
    if let Some(ref uri) = play_uri {
        let ratios = ["540p", "720p", "1080p", "default"];
        let mut probe_futs = FuturesOrdered::new();
        for ratio in ratios {
            let probe_client = client.clone();
            let play_u = format!(
                "https://aweme.snssdk.com/aweme/v1/play/?video_id={}&ratio={ratio}&line=0",
                crate::storage::percent_encode_component(uri)
            );
            probe_futs.push_back(async move {
                let resp = tokio::time::timeout(
                    Duration::from_secs(6),
                    probe_client
                        .get(&play_u)
                        .header(reqwest::header::REFERER, "https://www.douyin.com/")
                        .header(reqwest::header::RANGE, "bytes=0-65535")
                        .send(),
                )
                .await
                .ok()?
                .ok()?;

                if !resp.status().is_success() {
                    return None;
                }
                let final_cdn_url = resp.url().to_string();
                let size = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total)
                    .or_else(|| resp.content_length().filter(|&n| n > 65536));
                let head = tokio::time::timeout(Duration::from_secs(5), resp.bytes())
                    .await
                    .ok()?
                    .ok()?;
                if head.len() < 16 {
                    return None;
                }
                let (w, h, codec) = probe_mp4_header(&head);
                Some((ratio, play_u, final_cdn_url, size, w, h, codec))
            });
        }

        let mut probed: Vec<(
            &'static str,
            String,
            Option<u64>,
            u32,
            Option<&'static str>,
        )> = Vec::new();
        let mut seen_size_idx: HashMap<u64, usize> = HashMap::new();

        while let Some(res_opt) = probe_futs.next().await {
            let Some((ratio, play_u, _cdn_u, size, w_opt, h_opt, codec)) = res_opt else {
                continue;
            };
            let (mut w, mut h) = (w_opt.unwrap_or(0), h_opt.unwrap_or(0));
            if ratio == "default" && (w == 0 || h == 0) {
                w = src_w;
                h = src_h;
            }
            let short_edge = if w > 0 && h > 0 {
                w.min(h)
            } else {
                match ratio {
                    "540p" => 540,
                    "720p" => 720,
                    "1080p" => 1080,
                    _ => src_w.min(src_h).max(1080),
                }
            };

            if let Some(sz) = size {
                if let Some(&existing_idx) = seen_size_idx.get(&sz) {
                    // 服务器回落到同一文件时去重；原画 (default) 优先升级标注
                    if ratio == "default" {
                        probed[existing_idx].0 = "default";
                        probed[existing_idx].1 = play_u;
                        if short_edge > probed[existing_idx].3 {
                            probed[existing_idx].3 = short_edge;
                        }
                        if codec.is_some() {
                            probed[existing_idx].4 = codec;
                        }
                    }
                    continue;
                }
                seen_size_idx.insert(sz, probed.len());
            }
            probed.push((ratio, play_u, size, short_edge, codec));
        }

        // 按清晰度降序、原画排最前
        probed.sort_by(|a, b| {
            let a_orig = a.0 == "default";
            let b_orig = b.0 == "default";
            b.3.cmp(&a.3)
                .then_with(|| b_orig.cmp(&a_orig))
                .then_with(|| b.2.unwrap_or(0).cmp(&a.2.unwrap_or(0)))
        });

        for (ratio, play_u, size, short_edge, codec) in probed {
            let (bucket, base_label) = quality_bucket_and_label(short_edge.max(360));
            let is_orig = ratio == "default";
            let id = if is_orig {
                "original".to_string()
            } else {
                bucket.to_string()
            };
            let codec_tag = codec.map(|c| format!(" · {c}")).unwrap_or_default();
            let label = if is_orig {
                format!("原画 {short_edge}P 无水印{codec_tag}")
            } else {
                format!("{base_label} · 无水印{codec_tag}")
            };
            variants.push(NativeStreamVariant {
                id,
                label,
                height: short_edge.max(bucket),
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: size,
                source: NativeStreamSource::DirectHttp {
                    url: play_u,
                    referer: "https://www.douyin.com/".to_string(),
                    user_agent: IOS_SAFARI_UA.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    // 保底通道：若 snssdk 探测全被拦截，自动回退到 bit_rate & play_addr.url_list 无水印替换
    if variants.is_empty() {
        let mut by_res = BTreeMap::<u32, (String, Option<u64>)>::new();
        if let Some(bit_rates) = item.pointer("/video/bit_rate").and_then(|v| v.as_array()) {
            for br in bit_rates {
                if let Some(u) = br
                    .pointer("/play_addr/url_list/0")
                    .and_then(|v| v.as_str())
                {
                    let clean_u = convert_douyin_watermark_url_to_clean(u);
                    let w = br.pointer("/play_addr/width").and_then(|v| v.as_u64()).unwrap_or(1080) as u32;
                    let h = br.pointer("/play_addr/height").and_then(|v| v.as_u64()).unwrap_or(1920) as u32;
                    let sz = br.pointer("/play_addr/data_size").and_then(|v| v.as_u64()).filter(|&n| n > 0);
                    let (bucket, _) = quality_bucket_and_label(w.min(h).max(360));
                    by_res.entry(bucket).or_insert((clean_u, sz));
                }
            }
        }
        if let Some(u) = item
            .pointer("/video/play_addr/url_list/0")
            .and_then(|v| v.as_str())
        {
            let clean_u = convert_douyin_watermark_url_to_clean(u);
            let sz = item
                .pointer("/video/play_addr/data_size")
                .and_then(|v| v.as_u64())
                .filter(|&n| n > 0);
            let (bucket, _) = quality_bucket_and_label(src_w.min(src_h).max(720));
            by_res.entry(bucket).or_insert((clean_u, sz));
        }
        for (&h, (u, sz)) in by_res.iter().rev() {
            let (_, label) = quality_bucket_and_label(h);
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: format!("{label} · 原画无水印"),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: *sz,
                source: NativeStreamSource::DirectHttp {
                    url: u.clone(),
                    referer: "https://www.douyin.com/".to_string(),
                    user_agent: IOS_SAFARI_UA.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    // 顺手附加抖音背景原声纯音频轨道（方便用户选“纯音频 M4A/MP3”直接无转码入盘）
    if let Some(music_u) = item
        .pointer("/music/play_url/url_list/0")
        .or_else(|| item.pointer("/music/play_url/uri"))
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        let clean_m = convert_douyin_watermark_url_to_clean(music_u);
        variants.push(NativeStreamVariant {
            id: "audio_m4a".to_string(),
            label: "作品原声配乐".to_string(),
            height: 0,
            is_audio_only: true,
            ext: if clean_m.to_ascii_lowercase().contains(".mp3") {
                "mp3".to_string()
            } else {
                "m4a".to_string()
            },
            estimated_bytes: None,
            source: NativeStreamSource::DirectHttp {
                url: clean_m,
                referer: "https://www.douyin.com/".to_string(),
                user_agent: IOS_SAFARI_UA.to_string(),
                cookie_header: ck,
            },
        });
    }

    if variants.is_empty() {
        return Err("未能提取到抖音无水印视频流".to_string());
    }

    Ok(CachedNativeMedia {
        clean_url: format!("https://www.douyin.com/video/{aweme_id}"),
        title,
        uploader,
        extractor: "Douyin".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: false,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(
            video_captions::douyin_caption_tracks(&item, "https://www.douyin.com/"),
        )),
        cached_at: Instant::now(),
    })
}

fn extract_douyin_router_json(html: &str) -> Option<Value> {
    if let Some(pos) = html.find("_ROUTER_DATA") {
        let eq = html[pos..].find('=').map(|off| pos + off + 1)?;
        if let Some(js_str) = extract_balanced_json(html, eq) {
            if let Ok(v) = serde_json::from_str::<Value>(js_str) {
                return Some(v);
            }
        }
    }
    if let Ok(re) = Regex::new(r#"<script[^>]+id=["']RENDER_DATA["'][^>]*>([^<]+)</script>"#) {
        if let Some(caps) = re.captures(html) {
            if let Some(m) = caps.get(1) {
                let decoded = percent_decode_str(m.as_str().trim());
                if let Ok(v) = serde_json::from_str::<Value>(&decoded) {
                    return Some(v);
                }
            }
        }
    }
    None
}

// ============================================================================
// 2B. 快手 (Kuaishou) 自研免登录提取器（完整复刻 link-downloader KuaishouShareIE）
//     - 桌面页 window.__APOLLO_STATE__ + 拒绝访问自动无缝切换手机页 m.gifshow.com window.INIT_STATE
// ============================================================================

pub fn extract_kuaishou_photo_id(url_str: &str) -> Option<String> {
    if let Ok(parsed) = Url::parse(url_str) {
        for (k, v) in parsed.query_pairs() {
            if k == "photoId" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    let re = Regex::new(r"(?:/short-video/|/photo/)([A-Za-z0-9_-]+)").ok()?;
    re.captures(url_str)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

async fn resolve_kuaishou_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(16),
    )?;

    let mut page_url = clean_url.to_string();
    if !page_url.contains("/short-video/") {
        if let Ok(resp) = client
            .get(&page_url)
            .header(reqwest::header::REFERER, "https://www.kuaishou.com/")
            .send()
            .await
        {
            page_url = resp.url().to_string();
        }
    }

    let photo_id = extract_kuaishou_photo_id(&page_url)
        .or_else(|| extract_kuaishou_photo_id(clean_url))
        .ok_or_else(|| "未能从快手链接中识别作品 ID，请检查粘贴的链接是否完整".to_string())?;

    let desktop_url = format!("https://www.kuaishou.com/short-video/{photo_id}");
    if let Ok(resp) = client
        .get(&desktop_url)
        .header(reqwest::header::REFERER, "https://www.kuaishou.com/")
        .send()
        .await
    {
        if let Ok(html) = resp.text().await {
            if let Some(pos) = html.find("__APOLLO_STATE__") {
                if let Some(eq) = html[pos..].find('=').map(|o| pos + o + 1) {
                    if let Some(js_str) = extract_balanced_json(&html, eq) {
                        if let Ok(state) = serde_json::from_str::<Value>(js_str) {
                            if let Some(default_client) =
                                state.get("defaultClient").and_then(|v| v.as_object())
                            {
                                let photo = default_client
                                    .get(&format!("VisionVideoDetailPhoto:{photo_id}"))
                                    .or_else(|| {
                                        default_client
                                            .iter()
                                            .find(|(k, _)| k.starts_with("VisionVideoDetailPhoto:"))
                                            .map(|(_, v)| v)
                                    });
                                if let Some(photo_val) = photo {
                                    let mut variants = Vec::new();
                                    let ck = cookie_header_from_jar(&jar, &desktop_url);
                                    if let Some(res_obj) =
                                        photo_val.pointer("/videoResource/json").and_then(|v| v.as_object())
                                    {
                                        for (codec_key, codec_name) in
                                            [("h264", "H.264"), ("hevc", "H.265")]
                                        {
                                            if let Some(sets) = res_obj
                                                .get(codec_key)
                                                .and_then(|v| v.get("adaptationSet"))
                                                .and_then(|v| v.as_array())
                                            {
                                                for set in sets {
                                                    if let Some(reps) = set
                                                        .get("representation")
                                                        .and_then(|v| v.as_array())
                                                    {
                                                        for rep in reps {
                                                            let Some(u) = rep
                                                                .get("url")
                                                                .and_then(|v| v.as_str())
                                                                .filter(|s| s.starts_with("http"))
                                                            else {
                                                                continue;
                                                            };
                                                            let w = rep.get("width").and_then(|v| v.as_u64()).unwrap_or(720) as u32;
                                                            let h = rep.get("height").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
                                                            let sz = rep.get("fileSize").and_then(|v| v.as_u64()).filter(|&n| n > 0);
                                                            let short_e = w.min(h).max(360);
                                                            let (bucket, b_label) = quality_bucket_and_label(short_e);
                                                            let q_label = rep
                                                                .get("qualityLabel")
                                                                .and_then(|v| v.as_str())
                                                                .filter(|s| !s.trim().is_empty())
                                                                .unwrap_or(b_label);
                                                            variants.push(NativeStreamVariant {
                                                                id: format!("{bucket}_{codec_key}"),
                                                                label: format!("{q_label} · {codec_name}"),
                                                                height: short_e,
                                                                is_audio_only: false,
                                                                ext: "mp4".to_string(),
                                                                estimated_bytes: sz,
                                                                source: NativeStreamSource::DirectHttp {
                                                                    url: u.to_string(),
                                                                    referer: "https://www.kuaishou.com/".to_string(),
                                                                    user_agent: DESKTOP_CHROME_UA.to_string(),
                                                                    cookie_header: ck.clone(),
                                                                },
                                                            });
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if variants.is_empty() {
                                        for (key, cname) in [("photoUrl", "H.264"), ("photoH265Url", "H.265")] {
                                            if let Some(u) = photo_val
                                                .get(key)
                                                .and_then(|v| v.as_str())
                                                .filter(|s| s.starts_with("http"))
                                            {
                                                variants.push(NativeStreamVariant {
                                                    id: key.to_string(),
                                                    label: format!("原画高清 · {cname}"),
                                                    height: 1080,
                                                    is_audio_only: false,
                                                    ext: "mp4".to_string(),
                                                    estimated_bytes: None,
                                                    source: NativeStreamSource::DirectHttp {
                                                        url: u.to_string(),
                                                        referer: "https://www.kuaishou.com/".to_string(),
                                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                                        cookie_header: ck.clone(),
                                                    },
                                                });
                                            }
                                        }
                                    }
                                    if !variants.is_empty() {
                                        variants.sort_by(|a, b| {
                                            b.height.cmp(&a.height).then_with(|| {
                                                b.estimated_bytes.unwrap_or(0).cmp(&a.estimated_bytes.unwrap_or(0))
                                            })
                                        });
                                        let author = default_client
                                            .iter()
                                            .find(|(k, _)| k.starts_with("VisionVideoDetailAuthor:"))
                                            .and_then(|(_, v)| v.get("name"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let title = photo_val
                                            .get("caption")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| format!("快手_{photo_id}"));
                                        let dur = photo_val
                                            .get("duration")
                                            .and_then(|v| v.as_f64())
                                            .map(|d| if d > 1000.0 { d / 1000.0 } else { d });
                                        let thumb = photo_val
                                            .get("coverUrl")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        return Ok(CachedNativeMedia {
                                            clean_url: desktop_url,
                                            title,
                                            uploader: author,
                                            extractor: "Kuaishou".to_string(),
                                            duration_secs: dur,
                                            thumbnail_url: thumb,
                                            is_overseas: false,
                                            variants,
                                            item_meta: HashMap::new(),
                                            caption_source: None,
                                            cached_at: Instant::now(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 通道 2：快手电脑版拒绝访问时自动切手机分享页 m.gifshow.com（数据 100% 完整免登录）
    let mobile_url = format!("https://m.gifshow.com/fw/photo/{photo_id}");
    let (m_client, m_jar) = build_session_http_client(
        &mobile_url,
        resolved_proxy,
        paths,
        MOBILE_ANDROID_UA,
        &[],
        Some(16),
    )?;
    let m_html = m_client
        .get(&mobile_url)
        .header(reqwest::header::REFERER, "https://m.gifshow.com/")
        .send()
        .await
        .map_err(|e| format!("连接快手手机分享页失败: {e}"))?
        .text()
        .await
        .map_err(|e| format!("读取快手响应失败: {e}"))?;

    let state_json: Value = m_html
        .find("window.INIT_STATE")
        .and_then(|pos| m_html[pos..].find('=').map(|o| pos + o + 1))
        .and_then(|eq| extract_balanced_json(&m_html, eq))
        .and_then(|js| serde_json::from_str::<Value>(js).ok())
        .ok_or_else(|| {
            if m_html.to_ascii_lowercase().contains("captcha") {
                "快手触发临时人机验证，请稍后重试".to_string()
            } else {
                "快手未返回视频数据（可能已删除或设为私密）".to_string()
            }
        })?;

    let photo = state_json
        .as_object()
        .and_then(|map| {
            map.values().find_map(|v| {
                let p = v.get("photo")?;
                if p.get("photoId").is_some() {
                    Some(p)
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| "快手未返回作品视频节点（可能已删除或设为私密）".to_string())?;

    let ck = cookie_header_from_jar(&m_jar, &mobile_url);
    let mut variants = Vec::new();
    if let Some(sets) = photo.pointer("/manifest/adaptationSet").and_then(|v| v.as_array()) {
        for set in sets {
            if let Some(reps) = set.get("representation").and_then(|v| v.as_array()) {
                for rep in reps {
                    let Some(u) = rep
                        .get("url")
                        .and_then(|v| v.as_str())
                        .filter(|s| s.starts_with("http"))
                    else {
                        continue;
                    };
                    let w = rep.get("width").and_then(|v| v.as_u64()).unwrap_or(720) as u32;
                    let h = rep.get("height").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
                    let sz = rep.get("fileSize").and_then(|v| v.as_u64()).filter(|&n| n > 0);
                    let short_e = w.min(h).max(360);
                    let (bucket, b_label) = quality_bucket_and_label(short_e);
                    let vc = match rep.get("videoCodec").and_then(|v| v.as_str()).unwrap_or("") {
                        "hevc" => "H.265",
                        "avc" => "H.264",
                        other if !other.is_empty() => other,
                        _ => "MP4",
                    };
                    let q_label = rep
                        .get("qualityLabel")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(b_label);
                    variants.push(NativeStreamVariant {
                        id: format!("{bucket}_{vc}"),
                        label: format!("{q_label} · {vc}"),
                        height: short_e,
                        is_audio_only: false,
                        ext: "mp4".to_string(),
                        estimated_bytes: sz,
                        source: NativeStreamSource::DirectHttp {
                            url: u.to_string(),
                            referer: "https://m.gifshow.com/".to_string(),
                            user_agent: MOBILE_ANDROID_UA.to_string(),
                            cookie_header: ck.clone(),
                        },
                    });
                }
            }
        }
    }
    if variants.is_empty() {
        if let Some(u) = photo
            .pointer("/mainMvUrls/0/url")
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("http"))
        {
            let w = photo.get("width").and_then(|v| v.as_u64()).unwrap_or(720) as u32;
            let h = photo.get("height").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
            let short_e = w.min(h).max(720);
            let (_, b_label) = quality_bucket_and_label(short_e);
            variants.push(NativeStreamVariant {
                id: short_e.to_string(),
                label: format!("{b_label} · 无水印"),
                height: short_e,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: u.to_string(),
                    referer: "https://m.gifshow.com/".to_string(),
                    user_agent: MOBILE_ANDROID_UA.to_string(),
                    cookie_header: ck,
                },
            });
        }
    }
    if variants.is_empty() {
        return Err("未能从快手分享页提取到视频流".to_string());
    }
    variants.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.estimated_bytes.unwrap_or(0).cmp(&a.estimated_bytes.unwrap_or(0)))
    });

    let title = photo
        .get("caption")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("快手_{photo_id}"));
    let uploader = photo
        .get("userName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let dur = photo
        .get("duration")
        .and_then(|v| v.as_f64())
        .map(|d| if d > 1000.0 { d / 1000.0 } else { d });
    let thumb = photo
        .pointer("/coverUrls/0/url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Ok(CachedNativeMedia {
        clean_url: desktop_url,
        title,
        uploader,
        extractor: "Kuaishou".to_string(),
        duration_secs: dur,
        thumbnail_url: thumb,
        is_overseas: false,
        variants,
        item_meta: HashMap::new(),
        caption_source: None,
        cached_at: Instant::now(),
    })
}

// ============================================================================
// 2C. 小红书 (XiaoHongShu) 自研免登录无水印视频提取器
// ============================================================================

async fn resolve_xiaohongshu_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    match resolve_xiaohongshu_page(clean_url, paths, resolved_proxy, MOBILE_ANDROID_UA).await {
        Ok(media) => Ok(media),
        Err(_) => resolve_xiaohongshu_page(clean_url, paths, resolved_proxy, DESKTOP_CHROME_UA).await,
    }
}

fn extract_xhs_image_url(img: &Value) -> Option<(String, String)> {
    let mut candidates: Vec<String> = Vec::new();
    for key in ["urlDefault", "url", "urlPre"] {
        if let Some(u) = img.get(key).and_then(Value::as_str) {
            let clean = u.replace("\\u002F", "/").replace("\\/", "/");
            if clean.starts_with("http") {
                candidates.push(clean);
            }
        }
    }
    if let Some(info_list) = img.get("infoList").and_then(Value::as_array) {
        // 优先原图 WB_DFT，其次 WB_PRV
        for scene in ["WB_DFT", "WB_PRV", ""] {
            for info in info_list {
                let s = info.get("imageScene").and_then(Value::as_str).unwrap_or("");
                if !scene.is_empty() && s != scene {
                    continue;
                }
                if let Some(u) = info.get("url").and_then(Value::as_str) {
                    let clean = u.replace("\\u002F", "/").replace("\\/", "/");
                    if clean.starts_with("http") {
                        candidates.push(clean);
                    }
                }
            }
        }
    }
    if candidates.is_empty() {
        if let Some(trace_id) = img
            .get("traceId")
            .or_else(|| img.get("fileId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            candidates.push(format!(
                "https://ci.xiaohongshu.com/{}?imageView2/2/w/0/format/jpg",
                trace_id.trim_start_matches('/')
            ));
        }
    }
    let chosen = candidates
        .into_iter()
        .find(|u| Url::parse(u).is_ok_and(|p| matches!(p.scheme(), "https" | "http") && p.host_str().is_some()))?;
    let lower = chosen.to_ascii_lowercase();
    let ext = if lower.contains(".png") {
        "png"
    } else if lower.contains(".webp") {
        "webp"
    } else if lower.contains(".gif") {
        "gif"
    } else {
        "jpg"
    };
    Some((chosen, ext.to_string()))
}

fn extract_xhs_stream_variants(
    stream_root: &Value,
    user_agent: &str,
    ck: &Option<String>,
) -> Vec<NativeStreamVariant> {
    let mut out = Vec::new();
    for (key, cname) in [("h264", "H.264"), ("h265", "H.265")] {
        if let Some(arr) = stream_root.get(key).and_then(Value::as_array) {
            for item in arr {
                let Some(u) = item
                    .get("masterUrl")
                    .or_else(|| item.pointer("/backupUrls/0"))
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("http"))
                else {
                    continue;
                };
                let w = item.get("width").and_then(json_as_u64_flexible).unwrap_or(720) as u32;
                let h = item.get("height").and_then(json_as_u64_flexible).unwrap_or(1280) as u32;
                let sz = item.get("size").and_then(json_as_u64_flexible).filter(|&n| n > 0);
                let short_e = w.min(h).max(360);
                let (bucket, b_label) = quality_bucket_and_label(short_e);
                out.push(NativeStreamVariant {
                    id: format!("{bucket}_{key}"),
                    label: format!("{b_label} · 无水印 {cname}"),
                    height: short_e,
                    is_audio_only: false,
                    ext: "mp4".to_string(),
                    estimated_bytes: sz,
                    source: NativeStreamSource::DirectHttp {
                        url: u.replace("\\u002F", "/").replace("\\/", "/"),
                        referer: "https://www.xiaohongshu.com/".to_string(),
                        user_agent: user_agent.to_string(),
                        cookie_header: ck.clone(),
                    },
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.estimated_bytes.unwrap_or(0).cmp(&a.estimated_bytes.unwrap_or(0)))
    });
    out
}

pub(crate) fn build_xiaohongshu_media_from_note(
    final_url: &str,
    note: &Value,
    fallback_title: &str,
    fallback_thumb: &str,
    user_agent: &str,
    ck: Option<String>,
    extra_captions: Vec<video_captions::CaptionTrack>,
) -> Option<CachedNativeMedia> {
    let title = note
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| note.get("desc").and_then(Value::as_str).filter(|s| !s.trim().is_empty()))
        .map(|s| s.trim().chars().take(80).collect::<String>())
        .unwrap_or_else(|| fallback_title.to_string());
    let uploader = note
        .pointer("/user/nickname")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let duration_secs = note.pointer("/video/capa/duration").and_then(Value::as_f64);

    let mut top_video_variants = note
        .pointer("/video/media/stream")
        .map(|s| extract_xhs_stream_variants(s, user_agent, &ck))
        .unwrap_or_default();
    if top_video_variants.is_empty() {
        if let Some(vkey) = note
            .pointer("/video/consumer/originVideoKey")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            top_video_variants.push(NativeStreamVariant {
                id: "original".to_string(),
                label: "原画无水印 MP4".to_string(),
                height: 1080,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: format!("https://sns-video-bd.xhscdn.com/{}", vkey.trim_start_matches('/')),
                    referer: "https://www.xiaohongshu.com/".to_string(),
                    user_agent: user_agent.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    let image_list = note
        .get("imageList")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let note_type = note
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let any_live_in_images = image_list.iter().any(|img| {
        img.get("livePhoto").and_then(Value::as_bool).unwrap_or(false)
            || img
                .get("stream")
                .is_some_and(|st| !extract_xhs_stream_variants(st, user_agent, &ck).is_empty())
    });

    // 纯视频笔记（仅有 0~1 张视频封面且无实况图）：保持清晰度多档位选择
    let is_pure_video = !top_video_variants.is_empty()
        && !any_live_in_images
        && (note_type == "video" || image_list.len() <= 1);
    if is_pure_video {
        let thumb = image_list
            .first()
            .and_then(extract_xhs_image_url)
            .map(|(u, _)| u)
            .unwrap_or_else(|| fallback_thumb.to_string());
        let mut tracks = video_captions::xiaohongshu_caption_tracks(note, final_url);
        tracks.extend(extra_captions);
        return Some(CachedNativeMedia {
            clean_url: final_url.to_string(),
            title,
            uploader,
            extractor: "XiaoHongShu".to_string(),
            duration_secs,
            thumbnail_url: thumb,
            is_overseas: false,
            variants: top_video_variants,
            item_meta: HashMap::new(),
            caption_source: Some(CaptionSource::Tracks(tracks)),
            cached_at: Instant::now(),
        });
    }

    // 图文 / 实况图 / 图片+视频混排笔记
    if image_list.is_empty() {
        return None;
    }

    let mut variants = Vec::new();
    let mut item_meta = HashMap::new();
    let mut primary_thumb = String::new();
    let has_any_video = any_live_in_images || !top_video_variants.is_empty();

    for (idx, img) in image_list.iter().enumerate() {
        let n = idx + 1;
        let img_opt = extract_xhs_image_url(img);
        let live_vid = img
            .get("stream")
            .and_then(|st| extract_xhs_stream_variants(st, user_agent, &ck).into_iter().next());

        if let Some((ref img_url, _)) = img_opt {
            if primary_thumb.is_empty() {
                primary_thumb = img_url.clone();
            }
        }
        let is_live = live_vid.is_some();

        if let Some(vid) = live_vid {
            let id = format!("slide_video_{n}");
            let (_, q_label) = quality_bucket_and_label(vid.height.max(360));
            item_meta.insert(
                id.clone(),
                NativeMediaItemMeta {
                    thumbnail: img_opt.as_ref().map(|(u, _)| u.clone()),
                    duration_secs: None,
                },
            );
            variants.push(NativeStreamVariant {
                id,
                label: format!("第 {n} 项 · 实况视频 · {q_label}"),
                height: vid.height.max(720),
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: vid.estimated_bytes,
                source: vid.source,
            });
        }

        if let Some((img_url, ext)) = img_opt {
            let id = format!("image_{n}");
            let label = if is_live {
                format!("第 {n} 项 · 实况照片")
            } else if has_any_video {
                format!("第 {n} 项 · 照片")
            } else {
                format!("第 {n} 张")
            };
            item_meta.insert(
                id.clone(),
                NativeMediaItemMeta {
                    thumbnail: Some(img_url.clone()),
                    duration_secs: None,
                },
            );
            variants.push(NativeStreamVariant {
                id,
                label,
                height: 0,
                is_audio_only: false,
                ext,
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: img_url,
                    referer: "https://www.xiaohongshu.com/".to_string(),
                    user_agent: user_agent.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    if let Some(top_vid) = top_video_variants.into_iter().next() {
        let n = image_list.len() + 1;
        let id = format!("slide_video_{n}");
        let (_, q_label) = quality_bucket_and_label(top_vid.height.max(360));
        item_meta.insert(
            id.clone(),
            NativeMediaItemMeta {
                thumbnail: (!primary_thumb.is_empty()).then(|| primary_thumb.clone()),
                duration_secs,
            },
        );
        variants.push(NativeStreamVariant {
            id,
            label: format!("第 {n} 项 · 视频 · {q_label}"),
            height: top_vid.height.max(720),
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: top_vid.estimated_bytes,
            source: top_vid.source,
        });
    }

    if variants.is_empty() {
        return None;
    }

    Some(CachedNativeMedia {
        clean_url: final_url.to_string(),
        title,
        uploader,
        extractor: "XiaoHongShu".to_string(),
        duration_secs: None,
        thumbnail_url: if primary_thumb.is_empty() {
            fallback_thumb.to_string()
        } else {
            primary_thumb
        },
        is_overseas: false,
        variants,
        item_meta,
        caption_source: None,
        cached_at: Instant::now(),
    })
}

async fn resolve_xiaohongshu_page(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
    user_agent: &str,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        user_agent,
        &[],
        Some(16),
    )?;

    let resp = client
        .get(clean_url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9")
        .send()
        .await
        .map_err(|e| format!("连接小红书页面失败: {e}"))?;
    let final_url = resp.url().to_string();
    let html = resp
        .text()
        .await
        .map_err(|e| format!("读取小红书页面失败: {e}"))?;

    let title = extract_meta_content(&html, "og:title")
        .unwrap_or_else(|| "小红书作品".to_string())
        .replace(" - 小红书", "")
        .trim()
        .to_string();
    let thumbnail_url = extract_meta_content(&html, "og:image").unwrap_or_default();
    let ck = cookie_header_from_jar(&jar, &final_url);
    let caption_tracks = video_captions::webpage_caption_tracks(&html, &final_url);

    if let Some(pos) = html.find("__INITIAL_STATE__") {
        if let Some(eq) = html[pos..].find('=').map(|o| pos + o + 1) {
            if let Some(raw_js) = extract_balanced_json(&html, eq) {
                let sanitized = raw_js
                    .replace(":undefined", ":null")
                    .replace(": undefined", ": null")
                    .replace("[undefined", "[null")
                    .replace(",undefined", ",null");
                if let Ok(root) = serde_json::from_str::<Value>(&sanitized) {
                    let desktop_notes = root
                        .pointer("/note/noteDetailMap")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flat_map(|notes| notes.values())
                        .filter_map(|entry| entry.get("note"));
                    let notes = root
                        .pointer("/noteData/data/noteData")
                        .into_iter()
                        .chain(desktop_notes);
                    for note in notes {
                        if let Some(media) = build_xiaohongshu_media_from_note(
                            &final_url,
                            note,
                            &title,
                            &thumbnail_url,
                            user_agent,
                            ck.clone(),
                            caption_tracks.clone(),
                        ) {
                            return Ok(media);
                        }
                    }
                }
            }
        }
    }

    // 兜底：og:video meta 标签或页面内联 xhscdn mp4
    if let Some(og_vid) = extract_meta_content(&html, "og:video")
        .filter(|s| s.starts_with("http"))
    {
        return Ok(CachedNativeMedia {
            clean_url: final_url,
            title,
            uploader: String::new(),
            extractor: "XiaoHongShu".to_string(),
            duration_secs: None,
            thumbnail_url,
            is_overseas: false,
            variants: vec![NativeStreamVariant {
                id: "best".to_string(),
                label: "高清无水印 MP4".to_string(),
                height: 1080,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: og_vid,
                    referer: "https://www.xiaohongshu.com/".to_string(),
                    user_agent: user_agent.to_string(),
                    cookie_header: ck,
                },
            }],
            item_meta: HashMap::new(),
            caption_source: Some(CaptionSource::Tracks(caption_tracks)),
            cached_at: Instant::now(),
        });
    }

    Err("未能提取到小红书图片或视频内容（可能需要登录查看或链接已失效）".to_string())
}

// ============================================================================
// 2D. X (Twitter) 免登录原生视频提取器（FxTwitter API + Twitter Syndication 双通道）
// ============================================================================

pub fn extract_twitter_status_id(url_str: &str) -> Option<String> {
    let re = Regex::new(r"(?:/status/|/statuses/)(\d{10,22})").ok()?;
    re.captures(url_str)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

#[path = "twitter_media.rs"]
mod twitter_media;

async fn resolve_twitter_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, _) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(18),
    )?;

    let mut target_url = clean_url.to_string();
    if target_url.to_ascii_lowercase().contains("://t.co/") {
        if let Ok(r) = client.get(&target_url).send().await {
            target_url = r.url().to_string();
        }
    }

    let tweet_id = extract_twitter_status_id(&target_url)
        .ok_or_else(|| "未能识别 X / Twitter 推文 ID".to_string())?;

    twitter_media::fetch(&client, &target_url, &tweet_id).await
}

// ============================================================================
// 2E. 微博 (Weibo) 原生视频提取器
// ============================================================================

async fn resolve_weibo_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        MOBILE_ANDROID_UA,
        &[],
        Some(16),
    )?;

    let bid_re = Regex::new(r"(?:/status/|/detail/|weibo\.com/\d+/)([A-Za-z0-9]+)").ok();
    let status_id = bid_re
        .as_ref()
        .and_then(|re| re.captures(clean_url))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());

    if let Some(id) = status_id {
        let api = format!("https://m.weibo.cn/statuses/show?id={id}");
        if let Ok(resp) = client
            .get(&api)
            .header(reqwest::header::REFERER, "https://m.weibo.cn/")
            .header("X-Requested-With", "XMLHttpRequest")
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                if let Some(data) = body.get("data") {
                    if let Some(pi) = data.get("page_info") {
                        let title = pi
                            .get("title")
                            .or_else(|| pi.get("content2"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("微博视频_{id}"));
                        let uploader = data
                            .pointer("/user/screen_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let thumb = pi
                            .pointer("/page_pic/url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let dur = pi.pointer("/media_info/duration").and_then(|v| v.as_f64());
                        let ck = cookie_header_from_jar(&jar, &api);

                        let mut variants = Vec::new();
                        if let Some(urls) = pi.get("urls").and_then(|v| v.as_object()) {
                            for (k, v) in urls {
                                let Some(u) = v.as_str().filter(|s| s.starts_with("http")) else {
                                    continue;
                                };
                                let h = if k.contains("1080") {
                                    1080
                                } else if k.contains("720") {
                                    720
                                } else if k.contains("480") {
                                    480
                                } else {
                                    360
                                };
                                let (_, label) = quality_bucket_and_label(h);
                                variants.push(NativeStreamVariant {
                                    id: h.to_string(),
                                    label: label.to_string(),
                                    height: h,
                                    is_audio_only: false,
                                    ext: "mp4".to_string(),
                                    estimated_bytes: None,
                                    source: NativeStreamSource::DirectHttp {
                                        url: u.to_string(),
                                        referer: "https://weibo.com/".to_string(),
                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                        cookie_header: ck.clone(),
                                    },
                                });
                            }
                        }
                        if variants.is_empty() {
                            if let Some(u) = pi
                                .pointer("/media_info/stream_url_hd")
                                .or_else(|| pi.pointer("/media_info/stream_url"))
                                .and_then(|v| v.as_str())
                                .filter(|s| s.starts_with("http"))
                            {
                                variants.push(NativeStreamVariant {
                                    id: "720".to_string(),
                                    label: "高清 MP4".to_string(),
                                    height: 720,
                                    is_audio_only: false,
                                    ext: "mp4".to_string(),
                                    estimated_bytes: None,
                                    source: NativeStreamSource::DirectHttp {
                                        url: u.to_string(),
                                        referer: "https://weibo.com/".to_string(),
                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                        cookie_header: ck,
                                    },
                                });
                            }
                        }
                        if !variants.is_empty() {
                            variants.sort_by(|a, b| b.height.cmp(&a.height));
                            return Ok(CachedNativeMedia {
                                clean_url: clean_url.to_string(),
                                title,
                                uploader,
                                extractor: "Weibo".to_string(),
                                duration_secs: dur,
                                thumbnail_url: thumb,
                                is_overseas: false,
                                variants,
                                item_meta: HashMap::new(),
                                caption_source: None,
                                cached_at: Instant::now(),
                            });
                        }
                    }
                }
            }
        }
    }

    // 兜底：走通用网页嗅探
    resolve_generic_webpage_native(clean_url, false, paths, resolved_proxy).await
}

// ============================================================================
// 3. TikTok 原生提取器 (`__UNIVERSAL_DATA_FOR_REHYDRATION__` + 会话 Cookie 保活)
// ============================================================================

async fn resolve_tiktok_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(20),
    )?;

    let resp = client
        .get(clean_url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .send()
        .await
        .map_err(|e| format!("连接 TikTok 失败（请确认 VPN 节点畅通）: {e}"))?;

    let final_url = resp.url().to_string();
    let html = resp
        .text()
        .await
        .map_err(|e| format!("读取 TikTok 页面失败: {e}"))?;

    let re = Regex::new(
        r#"<script[^>]+id=["']__UNIVERSAL_DATA_FOR_REHYDRATION__["'][^>]*>([\s\S]*?)</script>"#,
    )
    .map_err(|e| e.to_string())?;

    let json_text = re
        .captures(&html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim());

    let Some(json_text) = json_text else {
        if let Ok(fallback) = resolve_tiktok_via_tikwm(&client, &final_url).await {
            return Ok(fallback);
        }
        return Err(
            "未能读取 TikTok 作品数据（可能触发访问校验，请点击「弹出内置窗口一键登录 -> TikTok」登录账号后重试）"
                .to_string(),
        );
    };

    let root: Value = serde_json::from_str(json_text)
        .map_err(|e| format!("解析 TikTok 元数据失败: {e}"))?;

    let item = root
        .pointer("/__DEFAULT_SCOPE__/webapp.video-detail/itemInfo/itemStruct")
        .or_else(|| find_tiktok_item_struct(&root));

    let Some(item) = item else {
        if let Ok(fallback) = resolve_tiktok_via_tikwm(&client, &final_url).await {
            return Ok(fallback);
        }
        return Err("未能在 TikTok 页面定位到视频流（可能为私密或受限作品）".to_string());
    };

    let title = item
        .get("desc")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("TikTok_Video")
        .trim()
        .to_string();

    let uploader = item
        .pointer("/author/nickname")
        .or_else(|| item.pointer("/author/uniqueId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let duration_secs = item.pointer("/video/duration").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
    });

    let thumbnail_url = item
        .pointer("/video/cover")
        .or_else(|| item.pointer("/video/originCover"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut by_res = BTreeMap::<u32, (String, Option<u64>)>::new();
    if let Some(bit_arr) = item.pointer("/video/bitrateInfo").and_then(|v| v.as_array()) {
        for b in bit_arr {
            let u = b
                .pointer("/PlayAddr/UrlList/0")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if u.is_empty() {
                continue;
            }
            let w = b
                .pointer("/PlayAddr/Width")
                .and_then(|v| v.as_u64())
                .unwrap_or(1080) as u32;
            let h = b
                .pointer("/PlayAddr/Height")
                .and_then(|v| v.as_u64())
                .unwrap_or(1920) as u32;
            let sz = b
                .pointer("/PlayAddr/DataSize")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                })
                .filter(|&n| n > 0);
            let (bucket, _) = quality_bucket_and_label(w.min(h).max(360));
            by_res.entry(bucket).or_insert((u.to_string(), sz));
        }
    }

    if let Some(play_u) = item
        .pointer("/video/playAddr")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        let w = item
            .pointer("/video/width")
            .and_then(|v| v.as_u64())
            .unwrap_or(1080) as u32;
        let h = item
            .pointer("/video/height")
            .and_then(|v| v.as_u64())
            .unwrap_or(1920) as u32;
        let (bucket, _) = quality_bucket_and_label(w.min(h).max(720));
        by_res.entry(bucket).or_insert((play_u.to_string(), None));
    }

    let ck = cookie_header_from_jar(&jar, &final_url)
        .or_else(|| cookie_header_from_jar(&jar, "https://www.tiktok.com/"));

    let mut variants = Vec::new();
    for (&h, (u, sz)) in by_res.iter().rev() {
        let (_, label) = quality_bucket_and_label(h);
        variants.push(NativeStreamVariant {
            id: h.to_string(),
            label: label.to_string(),
            height: h,
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: *sz,
            source: NativeStreamSource::DirectHttp {
                url: u.clone(),
                referer: "https://www.tiktok.com/".to_string(),
                user_agent: DESKTOP_CHROME_UA.to_string(),
                cookie_header: ck.clone(),
            },
        });
    }

    if variants.is_empty() {
        return Err("未能获取 TikTok 可播放视频流，请尝试登录账号后重试".to_string());
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "TikTok".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(
            video_captions::douyin_caption_tracks(item, &final_url),
        )),
        cached_at: Instant::now(),
    })
}

fn find_tiktok_item_struct(val: &Value) -> Option<&Value> {
    match val {
        Value::Object(map) => {
            if let Some(s) = map.get("itemStruct") {
                return Some(s);
            }
            for v in map.values() {
                if let Some(found) = find_tiktok_item_struct(v) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_tiktok_item_struct),
        _ => None,
    }
}

async fn resolve_tiktok_via_tikwm(
    client: &reqwest::Client,
    page_url: &str,
) -> Result<CachedNativeMedia, String> {
    let api_url = format!(
        "https://www.tikwm.com/api/?url={}&hd=1",
        crate::storage::percent_encode_component(page_url)
    );
    let resp = tokio::time::timeout(Duration::from_secs(12), client.get(&api_url).send())
        .await
        .map_err(|_| "TikTok 备用通道超时".to_string())?
        .map_err(|e| e.to_string())?;
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    if body.get("code").and_then(|v| v.as_i64()) != Some(0) {
        return Err("TikTok 备用解析失败".to_string());
    }
    let data = body.get("data").ok_or_else(|| "无数据".to_string())?;
    let title = data
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "TikTok_Video".to_string());
    let uploader = data
        .pointer("/author/nickname")
        .or_else(|| data.pointer("/author/unique_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let duration_secs = data.get("duration").and_then(|v| v.as_f64());
    let thumbnail_url = data
        .get("cover")
        .or_else(|| data.get("origin_cover"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut variants = Vec::new();
    if let Some(hd_u) = data
        .get("hdplay")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        let sz = data.get("hd_size").and_then(|v| v.as_u64()).filter(|&n| n > 0);
        variants.push(NativeStreamVariant {
            id: "1080".to_string(),
            label: "1080P 高清无水印".to_string(),
            height: 1080,
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: sz,
            source: NativeStreamSource::DirectHttp {
                url: hd_u.to_string(),
                referer: "https://www.tiktok.com/".to_string(),
                user_agent: DESKTOP_CHROME_UA.to_string(),
                cookie_header: None,
            },
        });
    }
    if let Some(sd_u) = data
        .get("play")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        let sz = data.get("size").and_then(|v| v.as_u64()).filter(|&n| n > 0);
        variants.push(NativeStreamVariant {
            id: "720".to_string(),
            label: "720P 无水印".to_string(),
            height: 720,
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: sz,
            source: NativeStreamSource::DirectHttp {
                url: sd_u.to_string(),
                referer: "https://www.tiktok.com/".to_string(),
                user_agent: DESKTOP_CHROME_UA.to_string(),
                cookie_header: None,
            },
        });
    }
    if let Some(aud_u) = data
        .get("music")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("http"))
    {
        variants.push(NativeStreamVariant {
            id: "audio_m4a".to_string(),
            label: "原声配乐 (MP3)".to_string(),
            height: 0,
            is_audio_only: true,
            ext: "mp3".to_string(),
            estimated_bytes: None,
            source: NativeStreamSource::DirectHttp {
                url: aud_u.to_string(),
                referer: "https://www.tiktok.com/".to_string(),
                user_agent: DESKTOP_CHROME_UA.to_string(),
                cookie_header: None,
            },
        });
    }
    if variants.is_empty() {
        return Err("未找到视频流".to_string());
    }
    Ok(CachedNativeMedia {
        clean_url: page_url.to_string(),
        title,
        uploader,
        extractor: "TikTok".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        variants,
        item_meta: HashMap::new(),
        caption_source: None,
        cached_at: Instant::now(),
    })
}

/// 复刻 link-downloader B站 PCDN 节点识别与官方高速镜像优选
pub fn bili_is_pcdn_url(url_str: &str) -> bool {
    let Ok(p) = Url::parse(url_str) else {
        return false;
    };
    let host = p.host_str().unwrap_or("").to_ascii_lowercase();
    let custom_port = p.port().map(|pt| pt != 80 && pt != 443).unwrap_or(false);
    custom_port
        || host.ends_with(".mcdn.bilivideo.cn")
        || host.ends_with(".mcdn.bilivideo.com")
        || host.ends_with(".szbdyd.com")
        || host.ends_with("mountaintoys.cn")
}

pub fn bili_pick_best_cdn_url(base: &str, backups: &[String]) -> String {
    let mut all = Vec::with_capacity(1 + backups.len());
    if !base.is_empty() {
        all.push(base.to_string());
    }
    for b in backups {
        if !b.is_empty() && !all.iter().any(|x| x == b) {
            all.push(b.clone());
        }
    }
    if let Some(official) = all.iter().find(|u| !bili_is_pcdn_url(u)) {
        return official.clone();
    }
    // 全部为 PCDN 时，尝试将 /upgcxcode/ 路径改写到 B站官方阿里/华为/腾讯高速镜像
    for u in &all {
        if let Ok(mut parsed) = Url::parse(u) {
            if parsed.path().starts_with("/upgcxcode/") {
                let _ = parsed.set_scheme("https");
                let _ = parsed.set_host(Some("upos-sz-mirrorali.bilivideo.com"));
                let _ = parsed.set_port(None);
                return parsed.to_string();
            }
        }
    }
    all.into_iter().next().unwrap_or_default()
}

// ============================================================================
// 4. Bilibili (B站) 原生提取器 (`view` + `playurl` MP4 直连)
// ============================================================================

async fn resolve_bilibili_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(15),
    )?;

    // 若为 b23.tv 短链，先跟随重定向获取完整 BV 链接
    let effective_url = if clean_url.to_ascii_lowercase().contains("b23.tv") {
        client
            .get(clean_url)
            .send()
            .await
            .map(|r| r.url().to_string())
            .unwrap_or_else(|_| clean_url.to_string())
    } else {
        clean_url.to_string()
    };

    let bv_re = Regex::new(r"(?i)(BV[0-9A-Za-z]{10})").map_err(|e| e.to_string())?;
    let av_re = Regex::new(r"(?i)/av(\d+)").map_err(|e| e.to_string())?;
    let bvid_opt = bv_re
        .captures(&effective_url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let aid_opt = av_re
        .captures(&effective_url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());

    let view_api = if let Some(ref bv) = bvid_opt {
        format!("https://api.bilibili.com/x/web-interface/view?bvid={bv}")
    } else if let Some(ref av) = aid_opt {
        format!("https://api.bilibili.com/x/web-interface/view?aid={av}")
    } else {
        return Err("未能从 B站链接中识别到 BV / AV 号，请确认输入了标准视频链接".to_string());
    };

    let page_num: usize = Url::parse(&effective_url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "p")
                .and_then(|(_, v)| v.parse::<usize>().ok())
        })
        .unwrap_or(1)
        .max(1);

    let view_json: Value = client
        .get(&view_api)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/")
        .send()
        .await
        .map_err(|e| format!("请求 B站视频信息失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 B站响应失败: {e}"))?;

    if view_json.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        let msg = view_json
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("访问受限");
        return Err(format!("B站视频信息返回错误: {msg}"));
    }

    let data = view_json
        .get("data")
        .ok_or_else(|| "B站返回数据为空".to_string())?;
    let bvid = data
        .get("bvid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(bvid_opt)
        .ok_or_else(|| "未能获取 B站 BV 号".to_string())?;
    let base_title = data
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Bilibili_Video")
        .to_string();
    let uploader = data
        .pointer("/owner/name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut thumbnail_url = data
        .get("pic")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if thumbnail_url.starts_with("http://") {
        thumbnail_url = thumbnail_url.replacen("http://", "https://", 1);
    }

    let pages = data
        .get("pages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let chosen_page = pages.get(page_num - 1).or_else(|| pages.first());

    let cid = chosen_page
        .and_then(|p| p.get("cid"))
        .or_else(|| data.get("cid"))
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "未能获取 B站视频分P cid".to_string())?;

    let duration_secs = chosen_page
        .and_then(|p| p.get("duration"))
        .or_else(|| data.get("duration"))
        .and_then(|v| v.as_f64());

    let title = if pages.len() > 1 {
        let part_name = chosen_page
            .and_then(|p| p.get("part"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !part_name.is_empty() {
            format!("{base_title} - P{page_num} {part_name}")
        } else {
            base_title
        }
    } else {
        base_title
    };

    let play_api = format!(
        "https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&qn=80&fnval=1&high_quality=1&platform=html5"
    );
    let play_json: Value = client
        .get(&play_api)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/")
        .send()
        .await
        .map_err(|e| format!("请求 B站播放流失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 B站播放流失败: {e}"))?;

    if play_json.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        return Err("该 B站视频需要登录大会员或账号授权，请点击下方「视频账号登录 -> Bilibili」登录后重试".to_string());
    }

    let ck = cookie_header_from_jar(&jar, "https://api.bilibili.com/")
        .or_else(|| cookie_header_from_jar(&jar, "https://www.bilibili.com/"));

    let mut variants = Vec::new();
    let accept_q = play_json
        .pointer("/data/accept_quality")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let first_size = play_json
        .pointer("/data/durl/0/size")
        .and_then(|v| v.as_u64());

    for q_val in accept_q {
        let qn = q_val.as_u64().unwrap_or(0) as u32;
        let (h, label) = match qn {
            112 | 80 => (1080, "1080P"),
            64 => (720, "720P"),
            32 => (480, "480P"),
            16 => (360, "360P"),
            _ => continue,
        };
        if variants.iter().any(|v: &NativeStreamVariant| v.height == h) {
            continue;
        }
        variants.push(NativeStreamVariant {
            id: h.to_string(),
            label: label.to_string(),
            height: h,
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: if variants.is_empty() { first_size } else { None },
            source: NativeStreamSource::BilibiliApiStream {
                bvid: bvid.clone(),
                cid,
                qn,
                cookie_header: ck.clone(),
            },
        });
    }

    if variants.is_empty() {
        if let Some(direct_u) = play_json
            .pointer("/data/durl/0/url")
            .and_then(|v| v.as_str())
        {
            let backups: Vec<String> = play_json
                .pointer("/data/durl/0/backup_url")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let best_u = bili_pick_best_cdn_url(direct_u, &backups);
            variants.push(NativeStreamVariant {
                id: "720".to_string(),
                label: "720P".to_string(),
                height: 720,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: first_size,
                source: NativeStreamSource::DirectHttp {
                    url: best_u,
                    referer: "https://www.bilibili.com/".to_string(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck,
                },
            });
        }
    }

    if variants.is_empty() {
        return Err("未能获取 B站可播放 MP4 流，建议绑定登录态后重试".to_string());
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "BiliBili".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: false,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Bilibili { bvid, cid }),
        cached_at: Instant::now(),
    })
}

// ============================================================================
// 5. YouTube 原生提取器 (Innertube ANDROID_VR / IOS 双客户端 + 原生 M4A 音轨 + VTT 字幕)
// ============================================================================

pub fn extract_youtube_video_id(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "youtu.be" || host.ends_with(".youtu.be") {
        let seg = parsed.path_segments()?.next()?;
        if seg.len() == 11 {
            return Some(seg.to_string());
        }
    }
    if host.contains("youtube.com") {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && v.len() == 11 {
                return Some(v.into_owned());
            }
        }
        let segs: Vec<&str> = parsed.path_segments()?.collect();
        if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live" | "v") {
            if segs[1].len() == 11 {
                return Some(segs[1].to_string());
            }
        }
    }
    None
}

const YOUTUBE_WATCH_BASE: &str = "https://www.youtube.com";
const YOUTUBE_PLAYER_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const YOUTUBE_WEB_SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)";
const YOUTUBE_MWEB_IPAD_UA: &str = "Mozilla/5.0 (iPad; CPU OS 16_7_10 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1,gzip(gfe)";
const ANDROID_YT_SOLVER_BRIDGE_FILE: &str = "android_yt_solver_bridge.json";
const YOUTUBE_LOCAL_SOLVER_ERROR: &str = "本机 YouTube 解析引擎";

#[derive(Debug, Clone)]
pub(crate) struct YoutubeSolverEndpoint {
    pub url: String,
    pub token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct YoutubeResolveOptions {
    pub watch_base_url: String,
    pub player_endpoint: String,
    pub solver: Option<YoutubeSolverEndpoint>,
    pub is_mobile: bool,
}

#[derive(Debug, Clone)]
struct CachedYoutubePlayer {
    player_id: String,
    player_js: String,
    sts: Option<u64>,
}

fn youtube_player_cache() -> &'static StdMutex<HashMap<String, CachedYoutubePlayer>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, CachedYoutubePlayer>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn youtube_solver_warm_ids() -> &'static StdMutex<HashSet<String>> {
    static WARM: OnceLock<StdMutex<HashSet<String>>> = OnceLock::new();
    WARM.get_or_init(|| StdMutex::new(HashSet::new()))
}

fn youtube_solved_n_cache() -> &'static StdMutex<HashMap<String, String>> {
    static N_CACHE: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();
    N_CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn record_solved_youtube_n_pairs(n_map: &HashMap<String, String>) {
    if n_map.is_empty() {
        return;
    }
    if let Ok(mut guard) = youtube_solved_n_cache().lock() {
        if guard.len() > 64 {
            guard.clear();
        }
        for (raw, solved) in n_map {
            if !raw.is_empty() && !solved.is_empty() {
                guard.insert(raw.clone(), solved.clone());
            }
        }
    }
}

fn apply_cached_youtube_n_rewrite(url_str: &str) -> String {
    if !url_str.contains("googlevideo.com") {
        return url_str.to_string();
    }
    let Some(raw_n) = extract_youtube_n_param(url_str) else {
        return url_str.to_string();
    };
    // PC-BUG-012：分片 URL 的 n 通常是子流清单回显的「已解算值」，若它恰是缓存中的某个解算结果，绝不再次改写。
    let solved_opt = youtube_solved_n_cache().lock().ok().and_then(|g| {
        if g.values().any(|solved| solved == &raw_n) {
            None
        } else {
            g.get(&raw_n).cloned()
        }
    });
    let Some(solved_n) = solved_opt else {
        return url_str.to_string();
    };
    let mut map = HashMap::new();
    map.insert(raw_n, solved_n);
    rewrite_youtube_url_challenges(url_str, None, None, &map, &HashMap::new())
}

/// 纯 Rust RFC 3174 SHA-1 实现（零外部依赖，用于构造 YouTube `Authorization: SAPISIDHASH` 请求头）。
pub(crate) fn sha1_hex(input: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.chunks_exact(64) {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

/// 依据 `.youtube.com` 的 SAPISID 系列 Cookie 构造标准 YouTube InnerTube `Authorization` 头。
pub(crate) fn build_youtube_sapisid_authorization(
    cookies: &HashMap<String, String>,
    origin: &str,
    now_unix_secs: u64,
) -> Option<String> {
    let mut parts = Vec::new();
    let sapisid = cookies
        .get("SAPISID")
        .or_else(|| cookies.get("__Secure-3PAPISID"));
    if let Some(val) = sapisid.filter(|s| !s.trim().is_empty()) {
        let digest = sha1_hex(format!("{now_unix_secs} {} {origin}", val.trim()).as_bytes());
        parts.push(format!("SAPISIDHASH {now_unix_secs}_{digest}"));
    }
    if let Some(val) = cookies
        .get("__Secure-1PAPISID")
        .filter(|s| !s.trim().is_empty())
    {
        let digest = sha1_hex(format!("{now_unix_secs} {} {origin}", val.trim()).as_bytes());
        parts.push(format!("SAPISID1PHASH {now_unix_secs}_{digest}"));
    }
    if let Some(val) = cookies
        .get("__Secure-3PAPISID")
        .filter(|s| !s.trim().is_empty())
    {
        let digest = sha1_hex(format!("{now_unix_secs} {} {origin}", val.trim()).as_bytes());
        parts.push(format!("SAPISID3PHASH {now_unix_secs}_{digest}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub(crate) fn discover_youtube_solver_endpoint(paths: &AppPaths) -> Option<YoutubeSolverEndpoint> {
    let mut best: Option<(std::time::SystemTime, YoutubeSolverEndpoint)> = None;
    for dir in paths.android_shared_marker_dirs() {
        let bridge_file = dir.join(ANDROID_YT_SOLVER_BRIDGE_FILE);
        let Ok(raw) = std::fs::read_to_string(&bridge_file) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(port) = val.get("port").and_then(|v| v.as_u64()).filter(|&p| p > 0 && p <= 65535) else {
            continue;
        };
        let Some(token) = val
            .get("token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let mtime = std::fs::metadata(&bridge_file)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let ep = YoutubeSolverEndpoint {
            url: format!("http://127.0.0.1:{port}/solve"),
            token,
        };
        let should_replace = best
            .as_ref()
            .map(|(old_t, _)| mtime > *old_t)
            .unwrap_or(true);
        if should_replace {
            best = Some((mtime, ep));
        }
    }
    best.map(|(_, ep)| ep)
}

/// 提取 YouTube 流 URL 或 HLS 清单路径中的 `n` 挑战参数（兼容 `?n=<val>` 与 HLS 路径 `/n/<val>/`）。
pub(crate) fn extract_youtube_n_param(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "n" && !v.is_empty() {
            return Some(v.into_owned());
        }
    }
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    for pair in segs.windows(2) {
        if pair[0] == "n" && !pair[1].is_empty() {
            return Some(pair[1].to_string());
        }
    }
    None
}

fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 将解算后的 `n` 与 `sig` 参数回填至 YouTube 直链或 HLS 清单 URL。
pub(crate) fn rewrite_youtube_url_challenges(
    url_str: &str,
    sig_raw: Option<&str>,
    sp: Option<&str>,
    n_map: &HashMap<String, String>,
    sig_map: &HashMap<String, String>,
) -> String {
    let Ok(mut parsed) = Url::parse(url_str) else {
        return url_str.to_string();
    };

    // 1. 重写路径中的 `/n/<old>/`（YouTube WEB_SAFARI HLS 清单及分片常用格式）
    let segs: Vec<String> = parsed
        .path_segments()
        .map(|it| it.map(|s| s.to_string()).collect())
        .unwrap_or_default();
    if segs.len() >= 2 {
        let mut new_segs = segs.clone();
        let mut path_changed = false;
        let mut i = 0;
        while i + 1 < new_segs.len() {
            if new_segs[i] == "n" {
                if let Some(solved) = n_map.get(&new_segs[i + 1]) {
                    new_segs[i + 1] = solved.clone();
                    path_changed = true;
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        if path_changed {
            parsed.set_path(&format!("/{}", new_segs.join("/")));
        }
    }

    // 2. 重写 query 中的 `n=<old>` 并按需追加 `sp=sig`
    let has_query = parsed.query().is_some();
    let solved_sig = sig_raw.and_then(|raw| sig_map.get(raw));
    if has_query || solved_sig.is_some() {
        let mut pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let mut query_changed = false;
        for (k, v) in &mut pairs {
            if k == "n" {
                if let Some(solved) = n_map.get(v.as_str()) {
                    *v = solved.clone();
                    query_changed = true;
                }
            }
        }
        if let Some(sig_val) = solved_sig {
            let param_name = sp.filter(|s| !s.trim().is_empty()).unwrap_or("sig");
            pairs.retain(|(k, _)| k != param_name);
            pairs.push((param_name.to_string(), sig_val.clone()));
            query_changed = true;
        }
        if query_changed {
            let encoded = pairs
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}={}",
                        percent_encode_query_component(k),
                        percent_encode_query_component(v)
                    )
                })
                .collect::<Vec<_>>()
                .join("&");
            parsed.set_query(Some(&encoded));
        }
    }

    parsed.to_string()
}

fn extract_format_raw_url_and_cipher(f: &Value) -> Option<(String, Option<String>, Option<String>)> {
    if let Some(u) = f.get("url").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        return Some((u.to_string(), None, None));
    }
    let sc = f
        .get("signatureCipher")
        .or_else(|| f.get("cipher"))
        .and_then(|v| v.as_str())?;
    let dummy = format!("https://dummy.invalid/?{sc}");
    let parsed = Url::parse(&dummy).ok()?;
    let mut target_url: Option<String> = None;
    let mut sig_raw: Option<String> = None;
    let mut sp: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "url" => target_url = Some(v.into_owned()),
            "s" => sig_raw = Some(v.into_owned()),
            "sp" => sp = Some(v.into_owned()),
            _ => {}
        }
    }
    Some((target_url?, sig_raw, sp))
}

fn is_youtube_format_dubbed_audio(f: &Value) -> bool {
    let Some(track) = f.get("audioTrack") else {
        return false;
    };
    if track.get("isAutoDubbed").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    if track.get("audioIsDefault").and_then(|v| v.as_bool()) == Some(false) {
        return true;
    }
    false
}

/// 专门解析 YouTube `WEB_SAFARI` HLS Master Playlist：
/// - 过滤分离纯画轨（含 `AUDIO="..."`）；
/// - 严格优先选择无 `YT-EXT-AUDIO-CONTENT-ID` 的原声默认音轨，杜绝误选 AI 多语种自动配音轨（如 `ar.10`）；
/// - 同时提取 `BANDWIDTH` 供前端展示预估体积。
pub(crate) fn parse_youtube_hls_master_variants(
    master_text: &str,
    master_url: &str,
) -> Vec<(u32, String, Option<u64>)> {
    let base = Url::parse(master_url).ok();
    let lines: Vec<&str> = master_text.lines().map(|l| l.trim()).collect();
    let mut originals: BTreeMap<u32, (String, Option<u64>)> = BTreeMap::new();
    let mut dubbed_fallback: BTreeMap<u32, (String, Option<u64>)> = BTreeMap::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            if attrs.contains("AUDIO=\"") {
                i += 1;
                continue;
            }
            let mut short_edge = 0u32;
            if let Some(res_pos) = attrs.find("RESOLUTION=") {
                let after = &attrs[res_pos + "RESOLUTION=".len()..];
                let token = after.split(',').next().unwrap_or("");
                if let Some((w_s, h_s)) = token.split_once('x').or_else(|| token.split_once('X')) {
                    if let (Ok(w), Ok(h)) = (w_s.trim().parse::<u32>(), h_s.trim().parse::<u32>()) {
                        short_edge = w.min(h);
                    }
                }
            }
            let bandwidth = extract_m3u8_raw_attr(attrs, "BANDWIDTH")
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&b| b > 0);
            let is_dubbed = attrs.contains("YT-EXT-AUDIO-CONTENT-ID=");

            let mut j = i + 1;
            while j < lines.len() && (lines[j].is_empty() || lines[j].starts_with('#')) {
                j += 1;
            }
            if j < lines.len() && short_edge >= 240 {
                let raw_target = lines[j];
                let resolved_u = base
                    .as_ref()
                    .and_then(|b| b.join(raw_target).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| raw_target.to_string());
                let (bucket, _) = quality_bucket_and_label(short_edge);
                if !is_dubbed {
                    originals.entry(bucket).or_insert((resolved_u, bandwidth));
                } else {
                    dubbed_fallback.entry(bucket).or_insert((resolved_u, bandwidth));
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }

    for (bucket, item) in dubbed_fallback {
        originals.entry(bucket).or_insert(item);
    }

    originals
        .into_iter()
        .rev()
        .map(|(bucket, (url, bw))| (bucket, url, bw))
        .collect()
}

/// PC-BUG-012：从 player response `adaptiveFormats` 汇总各清晰度档位 H.264 (avc1) 画轨体积。
/// YouTube HLS 子流与 DASH avc1 画轨同码率阶梯，用其 `contentLength`（缺失时 `averageBitrate × 时长`）估算成片画面体积。
pub(crate) fn youtube_avc_video_sizes_by_bucket(
    adaptive_formats: &[Value],
    duration_secs: Option<f64>,
) -> BTreeMap<u32, u64> {
    let mut out: BTreeMap<u32, u64> = BTreeMap::new();
    for f in adaptive_formats {
        let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
        if !mime.starts_with("video/mp4") || !mime.contains("avc1") {
            continue;
        }
        let w = f.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let h = f.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let short_edge = if w > 0 && h > 0 { w.min(h) } else { w.max(h) };
        if short_edge < 240 {
            continue;
        }
        let size = f
            .get("contentLength")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| {
                let avg = f.get("averageBitrate").and_then(|v| v.as_u64())?;
                let dur = duration_secs.filter(|d| *d > 0.0)?;
                Some(((avg as f64) * dur / 8.0) as u64)
            })
            .filter(|&s| s > 0);
        let Some(size) = size else {
            continue;
        };
        let (bucket, _) = quality_bucket_and_label(short_edge);
        let entry = out.entry(bucket).or_insert(0);
        if size > *entry {
            *entry = size;
        }
    }
    out
}

/// PC-BUG-012：HLS 档位成片体积估算 = 同档位 avc1 画轨体积 + 原声音轨体积；
/// 无 adaptiveFormats 体积时才回退 `BANDWIDTH × 时长`（峰值码率，偏大，仅兜底）。
pub(crate) fn estimate_youtube_hls_variant_bytes(
    avc_video_bytes: Option<u64>,
    audio_bytes: Option<u64>,
    hls_bandwidth: Option<u64>,
    duration_secs: Option<f64>,
) -> Option<u64> {
    if let Some(video) = avc_video_bytes.filter(|&v| v > 0) {
        return Some(video + audio_bytes.unwrap_or(0));
    }
    match (hls_bandwidth, duration_secs) {
        (Some(bw), Some(dur)) if dur > 0.0 => Some(((bw as f64) * dur / 8.0) as u64),
        _ => None,
    }
}

fn youtube_watch_js_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""jsUrl"\s*:\s*"([^"]+)""#).expect("valid jsUrl regex"))
}

fn youtube_watch_visitor_data_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""VISITOR_DATA"\s*:\s*"([^"]+)""#).expect("valid visitorData regex")
    })
}

fn youtube_watch_session_idx_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""SESSION_INDEX"\s*:\s*"([^"]*)""#).expect("valid sessionIndex regex")
    })
}

fn youtube_watch_delegated_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""DELEGATED_SESSION_ID"\s*:\s*"([^"]+)""#).expect("valid delegatedId regex")
    })
}

fn youtube_watch_logged_in_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""LOGGED_IN"\s*:\s*(true|false)"#).expect("valid loggedIn regex"))
}

fn youtube_watch_client_version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""INNERTUBE_CLIENT_VERSION"\s*:\s*"([^"]+)""#)
            .expect("valid clientVersion regex")
    })
}

fn youtube_player_sts_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:signatureTimestamp|"signatureTimestamp")\s*:\s*(\d+)"#)
            .expect("valid sts regex")
    })
}

fn build_youtube_plain_http_client(
    target_url: &str,
    resolved_proxy: &ResolvedProxy,
    user_agent: &str,
    timeout_secs: u64,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(user_agent);

    if is_domestic_direct_url(target_url) {
        builder = builder.no_proxy();
    } else if let Some(ref px_url) = resolved_proxy.effective_proxy {
        let px = reqwest::Proxy::all(px_url)
            .map_err(|e| format!("代理配置无效 ({px_url}): {e}"))?;
        builder = builder.proxy(px);
    } else {
        builder = builder.no_proxy();
    }

    builder
        .build()
        .map_err(|e| format!("创建 YouTube 网络客户端失败: {e}"))
}

async fn fetch_or_cache_youtube_player(
    client: &reqwest::Client,
    full_js_url: &str,
) -> Result<CachedYoutubePlayer, String> {
    if let Ok(guard) = youtube_player_cache().lock() {
        if let Some(hit) = guard.get(full_js_url) {
            return Ok(hit.clone());
        }
    }

    let resp = client
        .get(full_js_url)
        .header(reqwest::header::USER_AGENT, DESKTOP_CHROME_UA)
        .send()
        .await
        .map_err(|e| format!("下载 YouTube 播放器脚本失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载 YouTube 播放器脚本返回 HTTP {}", resp.status()));
    }
    let player_js = resp
        .text()
        .await
        .map_err(|e| format!("读取 YouTube 播放器脚本失败: {e}"))?;
    let sts = youtube_player_sts_re()
        .captures(&player_js)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok());

    let entry = CachedYoutubePlayer {
        player_id: full_js_url.to_string(),
        player_js,
        sts,
    };

    if let Ok(mut guard) = youtube_player_cache().lock() {
        if guard.len() >= 4 {
            guard.clear();
        }
        guard.insert(full_js_url.to_string(), entry.clone());
    }
    Ok(entry)
}

fn youtube_local_solver_error(detail: &str) -> String {
    let detail = detail.lines().next().unwrap_or_default().trim_end_matches('。');
    format!("{YOUTUBE_LOCAL_SOLVER_ERROR}未完成解析。{detail}。请重新点击「解析」。")
}

async fn solve_youtube_js_challenges_via_bridge(
    solver: &YoutubeSolverEndpoint,
    player: &CachedYoutubePlayer,
    n_challenges: &[String],
    sig_challenges: &[String],
) -> Result<(HashMap<String, String>, HashMap<String, String>), String> {
    if n_challenges.is_empty() && sig_challenges.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|_| youtube_local_solver_error("无法连接离线 WebView"))?;

    let is_warm = youtube_solver_warm_ids()
        .lock()
        .ok()
        .map(|g| g.contains(&player.player_id))
        .unwrap_or(false);

    let mut send_player_js = !is_warm;
    for attempt in 0..2 {
        let mut body = json!({
            "player_id": player.player_id,
            "n": n_challenges,
            "sig": sig_challenges,
        });
        if send_player_js {
            body["player_js"] = Value::String(player.player_js.clone());
        }

        let resp = client
            .post(&solver.url)
            .header("X-PureCloud-Bridge-Token", &solver.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                let detail = if e.is_timeout() {
                    "等待离线 WebView 响应超时"
                } else {
                    "无法连接离线 WebView"
                };
                youtube_local_solver_error(detail)
            })?;

        if !resp.status().is_success() {
            return Err(youtube_local_solver_error(&format!(
                "离线 WebView 返回 HTTP {}",
                resp.status()
            )));
        }

        let val: Value = resp
            .json()
            .await
            .map_err(|_| youtube_local_solver_error("离线 WebView 返回了无效响应"))?;

        if val.get("need_player_js").and_then(|v| v.as_bool()) == Some(true)
            && !send_player_js
            && attempt == 0
        {
            if let Ok(mut g) = youtube_solver_warm_ids().lock() {
                g.remove(&player.player_id);
            }
            send_player_js = true;
            continue;
        }

        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err_msg = val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("未知 JS 解算错误");
            return Err(youtube_local_solver_error(err_msg));
        }

        if let Ok(mut g) = youtube_solver_warm_ids().lock() {
            if g.len() >= 8 {
                g.clear();
            }
            g.insert(player.player_id.clone());
        }

        let mut n_map = HashMap::new();
        if let Some(obj) = val.get("n").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    n_map.insert(k.clone(), s.to_string());
                }
            }
        }
        let mut sig_map = HashMap::new();
        if let Some(obj) = val.get("sig").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    sig_map.insert(k.clone(), s.to_string());
                }
            }
        }
        record_solved_youtube_n_pairs(&n_map);
        return Ok((n_map, sig_map));
    }

    Err(youtube_local_solver_error("离线 WebView 未返回有效结果"))
}

#[cfg(test)]
#[path = "pc_bug_011_android_solver_startup_test.rs"]
mod pc_bug_011_android_solver_startup_test;

#[derive(Debug)]
pub(crate) struct YoutubeAuthAttemptError {
    pub(crate) cookie_expired: bool,
    pub(crate) reason: String,
}

async fn resolve_youtube_authenticated(
    clean_url: &str,
    video_id: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
    opts: &YoutubeResolveOptions,
    solver: &YoutubeSolverEndpoint,
) -> Result<CachedNativeMedia, YoutubeAuthAttemptError> {
    let yt_cookies = load_youtube_session_cookies(paths);
    let now_unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_796_000_000);
    let Some(auth_header) =
        build_youtube_sapisid_authorization(&yt_cookies, YOUTUBE_WATCH_BASE, now_unix_secs)
    else {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: "未检测到 YouTube SAPISID 登录凭证".to_string(),
        });
    };

    let mut cookie_pairs: Vec<String> = yt_cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    cookie_pairs.sort();
    let cookie_header = cookie_pairs.join("; ");

    let watch_base = opts.watch_base_url.trim_end_matches('/');
    let watch_url = format!("{watch_base}/watch?v={video_id}");
    let client = build_youtube_plain_http_client(&watch_url, resolved_proxy, DESKTOP_CHROME_UA, 24)
        .map_err(|e| YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: e,
        })?;

    // 1. 请求 /watch 提取 jsUrl、VISITOR_DATA、SESSION_INDEX、DELEGATED_SESSION_ID、LOGGED_IN
    let watch_resp = client
        .get(&watch_url)
        .header(reqwest::header::USER_AGENT, DESKTOP_CHROME_UA)
        .header(reqwest::header::COOKIE, &cookie_header)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .send()
        .await
        .map_err(|e| YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: format!("连接 YouTube 页面失败: {e}"),
        })?;
    if !watch_resp.status().is_success() {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: format!("YouTube 页面返回 HTTP {}", watch_resp.status()),
        });
    }
    let watch_html = watch_resp
        .text()
        .await
        .map_err(|e| YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: format!("读取 YouTube 页面失败: {e}"),
        })?;

    let logged_in = youtube_watch_logged_in_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str() == "true");
    let visitor_data = youtube_watch_visitor_data_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let session_idx = youtube_watch_session_idx_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0".to_string());
    let delegated_id = youtube_watch_delegated_id_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty());

    let raw_js_url = youtube_watch_js_url_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().replace("\\/", "/"));

    let Some(js_rel_or_abs) = raw_js_url else {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: logged_in == Some(false),
            reason: "未能从 YouTube 页面提取播放器脚本地址".to_string(),
        });
    };

    let full_js_url = if js_rel_or_abs.starts_with("http://") || js_rel_or_abs.starts_with("https://") {
        js_rel_or_abs
    } else if js_rel_or_abs.starts_with('/') {
        format!("{watch_base}{js_rel_or_abs}")
    } else {
        format!("{watch_base}/{js_rel_or_abs}")
    };

    // 2. 获取并缓存播放器 base.js 及 signatureTimestamp (sts)
    let player = fetch_or_cache_youtube_player(&client, &full_js_url)
        .await
        .map_err(|e| YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: e,
        })?;

    let live_web_ver = youtube_watch_client_version_re()
        .captures(&watch_html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| s.starts_with("2.") && s.len() <= 32)
        .unwrap_or_else(|| "2.20260114.01.00".to_string());

    // 3. 依次调用已登录 InnerTube 客户端：优先 WEB_SAFARI（音画合一 1080P/720P/480P/360P HLS 原声流）
    let auth_clients: [(&str, &str, &str, &str); 4] = [
        ("WEB", "1", live_web_ver.as_str(), YOUTUBE_WEB_SAFARI_UA),
        ("MWEB", "2", live_web_ver.as_str(), YOUTUBE_MWEB_IPAD_UA),
        ("WEB", "1", live_web_ver.as_str(), DESKTOP_CHROME_UA),
        ("TVHTML5", "7", "7.20260114.12.00", DESKTOP_CHROME_UA),
    ];

    let mut chosen_info: Option<(Value, &str)> = None;
    let mut last_status = String::new();
    let mut last_reason = String::new();

    for (client_name, client_id, client_ver, client_ua) in auth_clients {
        let mut client_ctx = json!({
            "clientName": client_name,
            "clientVersion": client_ver,
            "userAgent": client_ua,
            "hl": "en",
            "gl": "US"
        });
        if let Some(ref vd) = visitor_data {
            client_ctx["visitorData"] = Value::String(vd.clone());
        }
        let mut body = json!({
            "videoId": video_id,
            "context": { "client": client_ctx },
            "contentCheckOk": true,
            "racyCheckOk": true
        });
        if let Some(sts_val) = player.sts {
            body["playbackContext"] = json!({
                "contentPlaybackContext": { "signatureTimestamp": sts_val }
            });
        }

        let mut req = client
            .post(&opts.player_endpoint)
            .header(reqwest::header::USER_AGENT, client_ua)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ORIGIN, YOUTUBE_WATCH_BASE)
            .header(reqwest::header::REFERER, format!("{YOUTUBE_WATCH_BASE}/"))
            .header("X-Origin", YOUTUBE_WATCH_BASE)
            .header("X-YouTube-Client-Name", client_id)
            .header("X-YouTube-Client-Version", client_ver)
            .header("X-Goog-AuthUser", &session_idx)
            .header("X-Youtube-Bootstrap-Logged-In", "true")
            .header(reqwest::header::COOKIE, &cookie_header)
            .header(reqwest::header::AUTHORIZATION, &auth_header);
        if let Some(ref did) = delegated_id {
            req = req.header("X-Goog-PageId", did);
        }
        if let Some(ref vd) = visitor_data {
            req = req.header("X-Goog-Visitor-Id", vd);
        }

        if let Ok(resp) = req.json(&body).send().await {
            if let Ok(val) = resp.json::<Value>().await {
                let status = val
                    .pointer("/playabilityStatus/status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if status == "OK" && val.get("streamingData").is_some() {
                    let sd = &val["streamingData"];
                    let has_hls = sd
                        .get("hlsManifestUrl")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false);
                    let has_direct_fmt = sd
                        .get("formats")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().any(|f| extract_format_raw_url_and_cipher(f).is_some()))
                        .unwrap_or(false);
                    let has_direct_adaptive = sd
                        .get("adaptiveFormats")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().any(|f| extract_format_raw_url_and_cipher(f).is_some()))
                        .unwrap_or(false);
                    if has_hls || has_direct_fmt || has_direct_adaptive {
                        chosen_info = Some((val, client_ua));
                        break;
                    }
                } else {
                    last_status = status.to_string();
                    last_reason = val
                        .pointer("/playabilityStatus/reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or(status)
                        .to_string();
                }
            }
        }
    }

    // /watch 网页也可能包含播放器客户端未返回的字幕清单。
    let watch_info: Option<Value> = (|| {
        let pos = watch_html.find("ytInitialPlayerResponse")?;
        let eq_off = watch_html[pos..].find('=')?;
        let json_str = extract_balanced_json(&watch_html, pos + eq_off + 1)?;
        serde_json::from_str(json_str).ok()
    })();
    let watch_captions = watch_info.as_ref().map(video_captions::youtube_caption_tracks).unwrap_or_default();
    if chosen_info.is_none() {
        chosen_info = watch_info
            .filter(|val| val.pointer("/playabilityStatus/status").and_then(Value::as_str) == Some("OK")
                && val.get("streamingData").is_some())
            .map(|val| (val, DESKTOP_CHROME_UA));
    }

    let Some((info, stream_ua)) = chosen_info else {
        let is_login_expired = logged_in == Some(false)
            || last_status == "LOGIN_REQUIRED"
            || last_reason.to_ascii_lowercase().contains("sign in");
        return Err(YoutubeAuthAttemptError {
            cookie_expired: is_login_expired,
            reason: if last_reason.is_empty() {
                "YouTube 已登录接口未返回可用流".to_string()
            } else {
                last_reason
            },
        });
    };

    let title = info
        .pointer("/videoDetails/title")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube_Video")
        .to_string();
    let uploader = info
        .pointer("/videoDetails/author")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let duration_secs = info
        .pointer("/videoDetails/lengthSeconds")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok());
    let thumbnail_url = info
        .pointer("/videoDetails/thumbnail/thumbnails")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.last())
        .and_then(|t| t.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // 4. 收集 HLS 清单流、渐进式 MP4 流与原生 M4A 音轨，并汇总去重后的 n / sig 挑战列表
    let mut hls_raw: Vec<(u32, String, Option<u64>)> = Vec::new();
    // PC-BUG-012：n 挑战在整条 HLS 链路上只能解算恰好一次（真实 YouTube 探针已实测）：
    // 主清单保持原始 n 拉取 → 子流 URL 回显原始 n → 在第 5 步统一解算子流 n → 媒体清单把「已解算 n」回显进分片 URL，分片原样下载即 200。
    // 若先解算主清单 n，再解算子流 n，分片 n 会被变换两次，媒体清单仍能拉取，但分片一律 HTTP 403（手机端「能解析不能下载」的根因）。
    if let Some(hls_master_raw) = info
        .pointer("/streamingData/hlsManifestUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let hls_master_url = hls_master_raw.to_string();
        if let Ok(m_resp) = client
            .get(&hls_master_url)
            .header(reqwest::header::USER_AGENT, stream_ua)
            .send()
            .await
        {
            if m_resp.status().is_success() {
                if let Ok(m_txt) = m_resp.text().await {
                    hls_raw = parse_youtube_hls_master_variants(&m_txt, &hls_master_url);
                }
            }
        }
    }

    struct RawMp4Entry {
        bucket: u32,
        url: String,
        sig: Option<String>,
        sp: Option<String>,
        size: Option<u64>,
        is_dubbed: bool,
    }
    let mut mp4_raw: BTreeMap<u32, RawMp4Entry> = BTreeMap::new();
    if let Some(fmts) = info.pointer("/streamingData/formats").and_then(|v| v.as_array()) {
        for f in fmts {
            let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
            if !mime.contains("video/mp4") {
                continue;
            }
            let Some((raw_u, sig_raw, sp)) = extract_format_raw_url_and_cipher(f) else {
                continue;
            };
            let w = f.get("width").and_then(|v| v.as_u64()).unwrap_or(640) as u32;
            let h = f.get("height").and_then(|v| v.as_u64()).unwrap_or(360) as u32;
            let sz = f
                .get("contentLength")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u64>().ok());
            let is_dubbed = is_youtube_format_dubbed_audio(f);
            let (bucket, _) = quality_bucket_and_label(w.min(h).max(360));
            let should_insert = mp4_raw
                .get(&bucket)
                .map(|old| old.is_dubbed && !is_dubbed)
                .unwrap_or(true);
            if should_insert {
                mp4_raw.insert(
                    bucket,
                    RawMp4Entry {
                        bucket,
                        url: raw_u,
                        sig: sig_raw,
                        sp,
                        size: sz,
                        is_dubbed,
                    },
                );
            }
        }
    }

    struct RawAudioEntry {
        url: String,
        sig: Option<String>,
        sp: Option<String>,
        size: Option<u64>,
        bitrate: u64,
        is_default: bool,
    }
    let mut best_audio_raw: Option<RawAudioEntry> = None;
    if let Some(afmts) = info
        .pointer("/streamingData/adaptiveFormats")
        .and_then(|v| v.as_array())
    {
        for f in afmts {
            let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
            if !mime.starts_with("audio/mp4") {
                continue;
            }
            let Some((raw_u, sig_raw, sp)) = extract_format_raw_url_and_cipher(f) else {
                continue;
            };
            let br = f.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
            let sz = f
                .get("contentLength")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u64>().ok());
            let is_default = !is_youtube_format_dubbed_audio(f);
            let better = match best_audio_raw {
                None => true,
                Some(ref cur) => (is_default && !cur.is_default) || (is_default == cur.is_default && br > cur.bitrate),
            };
            if better {
                best_audio_raw = Some(RawAudioEntry {
                    url: raw_u,
                    sig: sig_raw,
                    sp,
                    size: sz,
                    bitrate: br,
                    is_default,
                });
            }
        }
    }

    let mut n_set: Vec<String> = Vec::new();
    let mut sig_set: Vec<String> = Vec::new();
    let mut push_n = |u: &str| {
        if let Some(nv) = extract_youtube_n_param(u) {
            if !n_set.contains(&nv) {
                n_set.push(nv);
            }
        }
    };
    let mut push_sig = |s: &Option<String>| {
        if let Some(sv) = s.as_ref().filter(|x| !x.is_empty()) {
            if !sig_set.contains(sv) {
                sig_set.push(sv.clone());
            }
        }
    };

    for (_, hls_u, _) in &hls_raw {
        push_n(hls_u);
    }
    for entry in mp4_raw.values() {
        push_n(&entry.url);
        push_sig(&entry.sig);
    }
    if let Some(ref aud) = best_audio_raw {
        push_n(&aud.url);
        push_sig(&aud.sig);
    }

    // 5. 调用离线 JS 解算服务完成 n / sig 挑战变换
    let (n_map, sig_map) = solve_youtube_js_challenges_via_bridge(solver, &player, &n_set, &sig_set)
        .await
        .map_err(|e| YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: e,
        })?;

    if !n_set.is_empty() && n_map.is_empty() {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: "YouTube n 挑战解算结果为空，已中止返回会 403 的未签名链接".to_string(),
        });
    }
    if !sig_set.is_empty() && sig_map.is_empty() {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: "YouTube sig 签名解算结果为空".to_string(),
        });
    }

    // 6. 组装最终已解算的画质档位列表
    // PC-BUG-012：HLS `BANDWIDTH` 是峰值码率，直接乘时长会把体积高估 1.5~2.5 倍（手机端显示比电脑端大）；
    // 优先用 adaptiveFormats 同档位 H.264 画轨真实 contentLength + 原声音轨体积估算成片大小。
    let adaptive_video_sizes = info
        .pointer("/streamingData/adaptiveFormats")
        .and_then(|v| v.as_array())
        .map(|arr| youtube_avc_video_sizes_by_bucket(arr, duration_secs))
        .unwrap_or_default();
    let audio_size_for_estimate = best_audio_raw.as_ref().and_then(|a| a.size);
    let mut hls_by_bucket: BTreeMap<u32, (String, Option<u64>)> = BTreeMap::new();
    for (bucket, hls_u, bw_opt) in hls_raw {
        let solved_u = rewrite_youtube_url_challenges(&hls_u, None, None, &n_map, &sig_map);
        let est_bytes = estimate_youtube_hls_variant_bytes(
            adaptive_video_sizes.get(&bucket).copied(),
            audio_size_for_estimate,
            bw_opt,
            duration_secs,
        );
        hls_by_bucket.entry(bucket).or_insert((solved_u, est_bytes));
    }

    let mut heights: Vec<u32> = hls_by_bucket
        .keys()
        .chain(mp4_raw.keys())
        .copied()
        .collect();
    heights.sort_unstable();
    heights.dedup();
    heights.reverse();

    let mut variants = Vec::new();
    for h in heights {
        let (_, label) = quality_bucket_and_label(h);
        let mp4_opt = mp4_raw.get(&h);
        let hls_opt = hls_by_bucket.get(&h);

        // 同清晰度下：若存在原声渐进 MP4 直链则优先直链；若渐进 MP4 为自动配音且有原声 HLS，优先原声 HLS
        let prefer_mp4 = match (mp4_opt, hls_opt) {
            (Some(m), Some(_)) => !m.is_dubbed,
            (Some(_), None) => true,
            _ => false,
        };

        if prefer_mp4 {
            if let Some(m) = mp4_opt {
                let solved_u = rewrite_youtube_url_challenges(
                    &m.url,
                    m.sig.as_deref(),
                    m.sp.as_deref(),
                    &n_map,
                    &sig_map,
                );
                variants.push(NativeStreamVariant {
                    id: m.bucket.to_string(),
                    label: label.to_string(),
                    height: m.bucket,
                    is_audio_only: false,
                    ext: "mp4".to_string(),
                    estimated_bytes: m.size,
                    source: NativeStreamSource::DirectHttp {
                        url: solved_u,
                        referer: format!("{YOUTUBE_WATCH_BASE}/"),
                        user_agent: stream_ua.to_string(),
                        cookie_header: None,
                    },
                });
            }
        } else if let Some((hls_u, est_sz)) = hls_opt {
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: label.to_string(),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: *est_sz,
                source: NativeStreamSource::HlsPlaylist {
                    m3u8_url: hls_u.clone(),
                    referer: format!("{YOUTUBE_WATCH_BASE}/"),
                    user_agent: stream_ua.to_string(),
                    cookie_header: None,
                },
            });
        }
    }

    if let Some(aud) = best_audio_raw {
        let solved_u = rewrite_youtube_url_challenges(
            &aud.url,
            aud.sig.as_deref(),
            aud.sp.as_deref(),
            &n_map,
            &sig_map,
        );
        variants.push(NativeStreamVariant {
            id: "audio_m4a".to_string(),
            label: "原生高音质纯音频 (M4A)".to_string(),
            height: 0,
            is_audio_only: true,
            ext: "m4a".to_string(),
            estimated_bytes: aud.size,
            source: NativeStreamSource::DirectHttp {
                url: solved_u,
                referer: format!("{YOUTUBE_WATCH_BASE}/"),
                user_agent: stream_ua.to_string(),
                cookie_header: None,
            },
        });
    }

    if variants.is_empty() {
        return Err(YoutubeAuthAttemptError {
            cookie_expired: false,
            reason: "已登录 YouTube 接口未返回可播放流，请重试".to_string(),
        });
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "YouTube".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(
            video_captions::merge_youtube_caption_tracks(
                video_captions::youtube_caption_tracks(&info),
                watch_captions,
            ),
        )),
        cached_at: Instant::now(),
    })
}

/// PC-BUG-006：无离线 JS 解算器时，YouTube 对当前出口 IP 启用「Sign in to confirm you’re not a bot」机器人闸门的如实提示。
pub(crate) fn youtube_native_block_message_for(
    last_reason: &str,
    has_user_cookies: bool,
    is_mobile: bool,
) -> String {
    let reason = if last_reason.trim().is_empty() {
        "Sign in to confirm you’re not a bot"
    } else {
        last_reason.trim()
    };
    let lower = reason.to_ascii_lowercase();
    let is_bot_gate = lower.contains("not a bot")
        || lower.contains("sign in to confirm")
        || lower == "login_required";
    if !is_bot_gate {
        return check_video_compliance_error_pub(reason, has_user_cookies);
    }
    let cookie_note = if has_user_cookies {
        "已同步的 YouTube 账号凭证无法让内置引擎通过该校验（重新登录也无效）。"
    } else {
        ""
    };
    if is_mobile {
        format!(
            "YouTube 将当前网络出口（VPN 节点 IP）判定为自动化流量并要求验证（Sign in to confirm you’re not a bot）。手机端内置引擎无法执行 YouTube 播放器 JS 签名挑战，{cookie_note}请在 VPN 中切换到其他节点（优先住宅 / 非机房 IP）后重试，或改用 Windows 桌面端 PureCloud 解析该链接（桌面端会使用已登录账号 + yt-dlp 完成签名）。"
        )
    } else {
        format!(
            "YouTube 将当前网络出口（VPN 节点 IP）判定为自动化流量并要求验证（Sign in to confirm you’re not a bot）。内置原生引擎无法执行 YouTube 播放器 JS 签名挑战，{cookie_note}请点击「一键配置便携工具链」安装 / 更新 yt-dlp 后重试，或切换 VPN 节点。"
        )
    }
}

/// PC-BUG-008：当离线 JS 解算桥可用时，区分「未登录」「半登录未进首页」「已登录但凭证过期」给出精准可执行提示。
pub(crate) fn youtube_mobile_guidance_when_solver_ready(
    last_reason: &str,
    has_valid_yt_cookies: bool,
    has_any_yt_cookies: bool,
    auth_err: Option<&YoutubeAuthAttemptError>,
) -> String {
    if let Some(err) = auth_err {
        if err.reason.starts_with(YOUTUBE_LOCAL_SOLVER_ERROR) {
            return err.reason.clone();
        }
        if err.cookie_expired {
            return "已保存的 YouTube 登录凭证已过期或被重置（Sign in required）。请展开下方「授权与记录 → 视频站点账号」重新登录 YouTube，等待跳转到 YouTube 首页后再点击「完成登录并同步」。".to_string();
        }
        let lower = err.reason.to_ascii_lowercase();
        if lower.contains("members-only")
            || lower.contains("subscriber")
            || lower.contains("paywall")
            || lower.contains("private")
            || lower.contains("unavailable")
            || lower.contains("drm")
        {
            return check_video_compliance_error_pub(&err.reason, true);
        }
        return format!(
            "已登录 YouTube 解析失败：{}。可尝试在「授权与记录 → 视频站点账号」重新登录 YouTube 或稍后重试。",
            err.reason
        );
    }

    let reason = if last_reason.trim().is_empty() {
        "Sign in to confirm you’re not a bot"
    } else {
        last_reason.trim()
    };
    let lower = reason.to_ascii_lowercase();
    let is_bot_gate = lower.contains("not a bot")
        || lower.contains("sign in to confirm")
        || lower == "login_required";
    if !is_bot_gate {
        return check_video_compliance_error_pub(reason, has_valid_yt_cookies);
    }
    if !has_valid_yt_cookies && has_any_yt_cookies {
        return "尚未检测到完整的 YouTube 登录会话（可能未等待跳转到 YouTube 首页就关闭了登录窗口）。请展开下方「授权与记录 → 视频站点账号」重新打开 YouTube 登录窗口，等待进入 YouTube 首页后再点击「完成登录并同步」。".to_string();
    }
    "YouTube 要求验证账号登录身份（Sign in to confirm you’re not a bot）。请展开下方「授权与记录 → 视频站点账号」登录您的 YouTube 账号，同步后即可直接解析。".to_string()
}

async fn resolve_youtube_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    resolve_youtube_native_with_endpoint(clean_url, paths, resolved_proxy, YOUTUBE_PLAYER_ENDPOINT)
        .await
}

pub(crate) async fn resolve_youtube_native_with_endpoint(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
    player_endpoint: &str,
) -> Result<CachedNativeMedia, String> {
    let opts = YoutubeResolveOptions {
        watch_base_url: YOUTUBE_WATCH_BASE.to_string(),
        player_endpoint: player_endpoint.to_string(),
        solver: discover_youtube_solver_endpoint(paths),
        is_mobile: cfg!(target_os = "android"),
    };
    resolve_youtube_native_with_options(clean_url, paths, resolved_proxy, &opts).await
}

pub(crate) async fn resolve_youtube_native_with_options(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
    opts: &YoutubeResolveOptions,
) -> Result<CachedNativeMedia, String> {
    let video_id = extract_youtube_video_id(clean_url)
        .ok_or_else(|| "未能识别有效的 YouTube 视频 ID".to_string())?;

    let has_valid_yt_auth = has_valid_youtube_auth_cookies(paths);
    let mut auth_err: Option<YoutubeAuthAttemptError> = None;

    // PC-BUG-008：当已登录 YouTube 且本地离线 JS 解算服务可用时，优先走已登录高清解析通道
    if has_valid_yt_auth {
        if let Some(ref solver) = opts.solver {
            match resolve_youtube_authenticated(
                clean_url,
                &video_id,
                paths,
                resolved_proxy,
                opts,
                solver,
            )
            .await
            {
                Ok(media) => return Ok(media),
                Err(err) => {
                    auth_err = Some(err);
                }
            }
        }
    }

    let (client, jar) = build_youtube_innertube_client(resolved_proxy, paths)?;

    // 依次尝试免 JS 签名混淆的 ANDROID_VR / IOS / TVHTML5_SIMPLY_EMBEDDED_PLAYER / MWEB 客户端
    let clients = [
        (
            "ANDROID_VR",
            "28",
            "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            json!({
                "client": {
                    "clientName": "ANDROID_VR",
                    "clientVersion": "1.60.19",
                    "deviceMake": "Oculus",
                    "deviceModel": "Quest 3",
                    "androidSdkVersion": 32,
                    "osName": "Android",
                    "osVersion": "12L",
                    "hl": "en",
                    "gl": "US"
                }
            }),
        ),
        (
            "IOS",
            "5",
            "com.google.ios.youtube/20.03.02 (iPhone16,2; U; CPU iOS 18_2_1 like Mac OS X;)",
            json!({
                "client": {
                    "clientName": "IOS",
                    "clientVersion": "20.03.02",
                    "deviceMake": "Apple",
                    "deviceModel": "iPhone16,2",
                    "osName": "iPhone",
                    "osVersion": "18.2.1.22C161",
                    "hl": "en",
                    "gl": "US"
                }
            }),
        ),
        (
            "TVHTML5_SIMPLY_EMBEDDED_PLAYER",
            "85",
            DESKTOP_CHROME_UA,
            json!({
                "client": {
                    "clientName": "TVHTML5_SIMPLY_EMBEDDED_PLAYER",
                    "clientVersion": "2.0",
                    "hl": "en",
                    "gl": "US"
                },
                "thirdParty": {
                    "embedUrl": "https://www.youtube.com/"
                }
            }),
        ),
        (
            "MWEB",
            "2",
            MOBILE_ANDROID_UA,
            json!({
                "client": {
                    "clientName": "MWEB",
                    "clientVersion": "2.20250101.00.00",
                    "hl": "en",
                    "gl": "US"
                }
            }),
        ),
    ];

    let mut player_data: Option<(Value, &'static str)> = None;
    let mut last_reason = String::new();

    for (_c_name, c_id, c_ua, ctx) in clients {
        let body = json!({
            "videoId": video_id,
            "context": ctx,
            "contentCheckOk": true,
            "racyCheckOk": true
        });
        let resp_res = client
            .post(&opts.player_endpoint)
            .header(reqwest::header::USER_AGENT, c_ua)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("X-YouTube-Client-Name", c_id)
            .json(&body)
            .send()
            .await;

        if let Ok(resp) = resp_res {
            if let Ok(val) = resp.json::<Value>().await {
                let status = val
                    .pointer("/playabilityStatus/status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if status == "OK" && val.get("streamingData").is_some() {
                    player_data = Some((val, c_ua));
                    break;
                } else {
                    last_reason = val
                        .pointer("/playabilityStatus/reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or(status)
                        .to_string();
                }
            }
        }
    }

    let Some((info, stream_ua)) = player_data else {
        if opts.solver.is_some() {
            return Err(youtube_mobile_guidance_when_solver_ready(
                &last_reason,
                has_valid_yt_auth,
                has_any_youtube_or_google_cookies(paths),
                auth_err.as_ref(),
            ));
        }
        return Err(youtube_native_block_message_for(
            &last_reason,
            has_configured_video_cookies(paths),
            opts.is_mobile,
        ));
    };

    let title = info
        .pointer("/videoDetails/title")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube_Video")
        .to_string();
    let uploader = info
        .pointer("/videoDetails/author")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let duration_secs = info
        .pointer("/videoDetails/lengthSeconds")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok());

    let thumbnail_url = info
        .pointer("/videoDetails/thumbnail/thumbnails")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.last())
        .and_then(|t| t.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let ck = cookie_header_from_jar(&jar, "https://www.youtube.com/");
    let mut mp4_by_res = BTreeMap::<u32, (String, Option<u64>)>::new();
    let mut hls_by_res = BTreeMap::<u32, String>::new();
    let mut best_audio_m4a: Option<(String, Option<u64>, u64)> = None;

    // 1. 提取带声音的渐进式 MP4 单流 (formats)
    if let Some(fmts) = info.pointer("/streamingData/formats").and_then(|v| v.as_array()) {
        for f in fmts {
            let Some(u) = f.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
            if !mime.contains("video/mp4") {
                continue;
            }
            let w = f.get("width").and_then(|v| v.as_u64()).unwrap_or(640) as u32;
            let h = f.get("height").and_then(|v| v.as_u64()).unwrap_or(360) as u32;
            let sz = f
                .get("contentLength")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u64>().ok());
            let (bucket, _) = quality_bucket_and_label(w.min(h).max(360));
            mp4_by_res.insert(bucket, (u.to_string(), sz));
        }
    }

    // 2. 提取自适应流中的原生高音质 M4A 纯音频流 (adaptiveFormats, audio/mp4)
    if let Some(afmts) = info
        .pointer("/streamingData/adaptiveFormats")
        .and_then(|v| v.as_array())
    {
        for f in afmts {
            let Some(u) = f.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let mime = f.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
            if mime.starts_with("audio/mp4") {
                let br = f.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
                let sz = f
                    .get("contentLength")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok());
                if best_audio_m4a.as_ref().map(|x| br > x.2).unwrap_or(true) {
                    best_audio_m4a = Some((u.to_string(), sz, br));
                }
            }
        }
    }

    // 3. 若存在 HLS 播放列表，仅筛选音画合一（不含外挂分离 AUDIO 组）的流以保障无 FFmpeg 时 100% 有声音
    if let Some(hls_master) = info
        .pointer("/streamingData/hlsManifestUrl")
        .and_then(|v| v.as_str())
    {
        if let Ok(m_resp) = client
            .get(hls_master)
            .header(reqwest::header::USER_AGENT, stream_ua)
            .send()
            .await
        {
            if let Ok(m_txt) = m_resp.text().await {
                for (short_h, sub_u) in parse_hls_master_variants(&m_txt, hls_master, true) {
                    let (bucket, _) = quality_bucket_and_label(short_h);
                    hls_by_res.entry(bucket).or_insert(sub_u);
                }
            }
        }
    }

    let mut heights: Vec<u32> = mp4_by_res
        .keys()
        .chain(hls_by_res.keys())
        .copied()
        .collect();
    heights.sort_unstable();
    heights.dedup();
    heights.reverse();

    let mut variants = Vec::new();
    for h in heights {
        let (_, label) = quality_bucket_and_label(h);
        if let Some((mp4_u, sz)) = mp4_by_res.get(&h) {
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: label.to_string(),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: *sz,
                source: NativeStreamSource::DirectHttp {
                    url: mp4_u.clone(),
                    referer: "https://www.youtube.com/".to_string(),
                    user_agent: stream_ua.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        } else if let Some(hls_u) = hls_by_res.get(&h) {
            variants.push(NativeStreamVariant {
                id: h.to_string(),
                label: label.to_string(),
                height: h,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::HlsPlaylist {
                    m3u8_url: hls_u.clone(),
                    referer: "https://www.youtube.com/".to_string(),
                    user_agent: stream_ua.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    if let Some((aud_u, aud_sz, _)) = best_audio_m4a {
        variants.push(NativeStreamVariant {
            id: "audio_m4a".to_string(),
            label: "原生高音质纯音频 (M4A)".to_string(),
            height: 0,
            is_audio_only: true,
            ext: "m4a".to_string(),
            estimated_bytes: aud_sz,
            source: NativeStreamSource::DirectHttp {
                url: aud_u,
                referer: "https://www.youtube.com/".to_string(),
                user_agent: stream_ua.to_string(),
                cookie_header: ck,
            },
        });
    }

    if variants.is_empty() {
        return Err("未能获取 YouTube 媒体流，建议更换 VPN 节点或登录账号重试".to_string());
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "YouTube".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(video_captions::youtube_caption_tracks(&info))),
        cached_at: Instant::now(),
    })
}

// ============================================================================
// 6. 通用网页音视频嗅探提取器（完整对标 page_sniff.py：多变体解码 + JSON/Tag 抽取 + 同站 iframe 深挖 + HLS/fMP4 探测）
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SniffCandidate {
    pub url: String,
    pub kind: String, // "hls" | "file" | "audio"
    pub label: String,
    pub codec_hint: String,
    pub ext: String,
}

fn sniff_main_domain(host: &str) -> String {
    const SUFFIX2: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
        "com.hk", "com.tw", "co.jp", "ne.jp", "or.jp", "co.kr", "com.au", "com.br",
        "com.sg", "co.in", "com.mx", "com.tr", "com.ru",
    ];
    let clean = host.trim().trim_matches('.').to_ascii_lowercase();
    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 {
        let tail2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        if SUFFIX2.contains(&tail2.as_str()) {
            return format!("{}.{}", parts[parts.len() - 3], tail2);
        }
    }
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        clean
    }
}

pub fn same_main_domain(url_a: &str, url_b: &str) -> bool {
    let ha = Url::parse(url_a)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let hb = Url::parse(url_b)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_default();
    !ha.is_empty() && !hb.is_empty() && sniff_main_domain(&ha) == sniff_main_domain(&hb)
}

fn sniff_text_variants(html: &str) -> Vec<String> {
    let mut out = vec![html.to_string()];
    let unescaped = unescape_basic_html(html);
    if unescaped != html {
        out.push(unescaped.clone());
    }
    let decoded_json = unescaped
        .replace("\\/", "/")
        .replace("\\u002F", "/")
        .replace("\\u002f", "/")
        .replace("\\u0026", "&")
        .replace("\\x2F", "/")
        .replace("\\x2f", "/")
        .replace("\\x26", "&");
    if decoded_json != unescaped {
        out.push(decoded_json);
    }
    out
}

fn sniff_key_codec_hint(text: &str, match_start: usize) -> String {
    let lo = match_start.saturating_sub(80);
    // 确保按 UTF-8 字符边界切片
    let mut start = lo;
    while start < match_start && !text.is_char_boundary(start) {
        start += 1;
    }
    let prefix = &text[start..match_start].to_ascii_lowercase();
    if prefix.contains("h265") || prefix.contains("h.265") || prefix.contains("hevc") {
        "H.265".to_string()
    } else if prefix.contains("h264") || prefix.contains("h.264") || prefix.contains("avc") {
        "H.264".to_string()
    } else if prefix.contains("av1") {
        "AV1".to_string()
    } else {
        String::new()
    }
}

fn sniff_classify_ext(url_str: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let path = Url::parse(url_str)
        .ok()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|| {
            url_str
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        });
    if path.ends_with(".m3u8") {
        Some(("hls", "HLS", "mp4"))
    } else if path.ends_with(".mp4") || path.ends_with(".m4v") {
        Some(("file", "MP4", "mp4"))
    } else if path.ends_with(".webm") {
        Some(("file", "WebM", "webm"))
    } else if path.ends_with(".flv") {
        Some(("file", "FLV", "flv"))
    } else if path.ends_with(".mov") {
        Some(("file", "MOV", "mov"))
    } else if path.ends_with(".mkv") {
        Some(("file", "MKV", "mkv"))
    } else if path.ends_with(".m4a") {
        Some(("audio", "M4A", "m4a"))
    } else if path.ends_with(".mp3") {
        Some(("audio", "MP3", "mp3"))
    } else {
        None
    }
}

fn sniff_classify_type(type_str: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match type_str.trim().to_ascii_lowercase().as_str() {
        "hls" | "m3u8" | "application/x-mpegurl" | "application/vnd.apple.mpegurl" => {
            Some(("hls", "HLS", "mp4"))
        }
        "mp4" | "video/mp4" => Some(("file", "MP4", "mp4")),
        "flv" | "video/x-flv" => Some(("file", "FLV", "flv")),
        "webm" | "video/webm" => Some(("file", "WebM", "webm")),
        "audio/mp4" | "m4a" => Some(("audio", "M4A", "m4a")),
        "audio/mpeg" | "mp3" => Some(("audio", "MP3", "mp3")),
        _ => None,
    }
}

pub fn sniff_candidates_in_html(html: &str, base_url: &str) -> Vec<SniffCandidate> {
    let base = Url::parse(base_url).ok();
    let mut out = Vec::new();
    let mut seen = HashSet::<(String, String)>::new();

    let ad_re = Regex::new(r"(?i)(?:^|[/._-])(?:ads?|advert|promo|preroll|pre-roll|trailer)(?:[/._-]|$)")
        .ok();
    let url_type_re =
        Regex::new(r#"(?i)"(?:url|src|file)"\s*:\s*"([^"]+)"\s*,\s*"type"\s*:\s*"([^"]+)""#).ok();
    let type_url_re =
        Regex::new(r#"(?i)"type"\s*:\s*"([^"]+)"\s*,\s*"(?:url|src|file)"\s*:\s*"([^"]+)""#).ok();
    let abs_re = Regex::new(
        r#"(?i)https?://[^\s"'<>()\\]+?\.(?:m3u8|mp4|m4v|webm|flv|mov|mkv|m4a|mp3)(?:\?[^\s"'<>\\]*)?"#,
    )
    .ok();
    let tag_src_re =
        Regex::new(r#"(?i)<(?:video|source)\b[^>]*?\bsrc\s*=\s*["']([^"']+)["']"#).ok();

    let mut push_cand = |raw_u: &str, kind: &str, label: &str, ext: &str, codec_hint: String| {
        let cleaned = unescape_basic_html(raw_u.trim())
            .replace("\\/", "/")
            .replace("\\u002F", "/")
            .replace("\\u002f", "/")
            .replace("\\u0026", "&");
        let lower = cleaned.to_ascii_lowercase();
        if cleaned.is_empty()
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
            || lower.starts_with("javascript:")
            || cleaned.contains('\\')
        {
            return;
        }
        let abs = if lower.starts_with("http://") || lower.starts_with("https://") {
            cleaned
        } else if let Some(ref b) = base {
            match b.join(&cleaned) {
                Ok(j) => j.to_string(),
                Err(_) => return,
            }
        } else {
            return;
        };
        let Ok(parsed) = Url::parse(&abs) else {
            return;
        };
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return;
        }
        if let Some(ref re) = ad_re {
            if re.is_match(parsed.path()) {
                return;
            }
        }
        let key = (
            parsed.host_str().unwrap_or("").to_ascii_lowercase(),
            parsed.path().to_string(),
        );
        if !seen.insert(key) {
            return;
        }
        out.push(SniffCandidate {
            url: abs,
            kind: kind.to_string(),
            label: label.to_string(),
            codec_hint,
            ext: ext.to_string(),
        });
    };

    for variant_text in sniff_text_variants(html) {
        if let Some(ref re) = url_type_re {
            for cap in re.captures_iter(&variant_text) {
                if let (Some(u_m), Some(t_m)) = (cap.get(1), cap.get(2)) {
                    if let Some((kind, label, ext)) = sniff_classify_type(t_m.as_str()) {
                        let hint = sniff_key_codec_hint(&variant_text, cap.get(0).map(|m| m.start()).unwrap_or(0));
                        push_cand(u_m.as_str(), kind, label, ext, hint);
                    }
                }
            }
        }
        if let Some(ref re) = type_url_re {
            for cap in re.captures_iter(&variant_text) {
                if let (Some(t_m), Some(u_m)) = (cap.get(1), cap.get(2)) {
                    if let Some((kind, label, ext)) = sniff_classify_type(t_m.as_str()) {
                        let hint = sniff_key_codec_hint(&variant_text, cap.get(0).map(|m| m.start()).unwrap_or(0));
                        push_cand(u_m.as_str(), kind, label, ext, hint);
                    }
                }
            }
        }
        if let Some(ref re) = abs_re {
            for m in re.find_iter(&variant_text) {
                if let Some((kind, label, ext)) = sniff_classify_ext(m.as_str()) {
                    push_cand(m.as_str(), kind, label, ext, String::new());
                }
            }
        }
        if let Some(ref re) = tag_src_re {
            for cap in re.captures_iter(&variant_text) {
                if let Some(u_m) = cap.get(1) {
                    let (kind, label, ext) =
                        sniff_classify_ext(u_m.as_str()).unwrap_or(("file", "MP4", "mp4"));
                    push_cand(u_m.as_str(), kind, label, ext, String::new());
                }
            }
        }
    }

    out
}

fn is_hls_drm_protected(playlist_text: &str) -> bool {
    let lower = playlist_text.to_ascii_lowercase();
    lower.contains("method=sample-aes")
        || lower.contains("com.widevine")
        || lower.contains("com.apple.streamingkeydelivery")
        || lower.contains("urn:uuid:edef8ba9")
        || lower.contains("com.microsoft.playready")
}

async fn resolve_generic_webpage_native(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(18),
    )?;

    let resp = client
        .get(clean_url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.7")
        .send()
        .await
        .map_err(|e| format!("请求目标网页失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("目标网页返回 HTTP {}", resp.status()));
    }
    let final_url = resp.url().to_string();
    let html = resp
        .text()
        .await
        .map_err(|e| format!("读取网页正文失败: {e}"))?;

    let title = extract_meta_content(&html, "og:title")
        .or_else(|| extract_meta_content(&html, "twitter:title"))
        .or_else(|| {
            Regex::new(r"(?is)<title[^>]*>([^<]+)</title>")
                .ok()
                .and_then(|re| re.captures(&html))
                .and_then(|c| c.get(1))
                .map(|m| unescape_basic_html(m.as_str().trim()))
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Web_Video".to_string());

    let thumbnail_url = extract_meta_content(&html, "og:image").unwrap_or_default();
    let uploader = Url::parse(&final_url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_default();

    let mut candidates = sniff_candidates_in_html(&html, &final_url);

    // 若主网页未直接内嵌流地址，跟进最多 3 个同主域名 <iframe> 播放页深挖（完全复刻 page_sniff.py）
    if candidates.is_empty() {
        if let (Ok(iframe_re), Ok(base_parsed)) = (
            Regex::new(r#"(?i)<iframe\b[^>]*?\bsrc\s*=\s*["']([^"']+)["']"#),
            Url::parse(&final_url),
        ) {
            let mut frames = Vec::new();
            for cap in iframe_re.captures_iter(&html) {
                if let Some(m) = cap.get(1) {
                    let raw_src = unescape_basic_html(m.as_str().trim());
                    if let Ok(joined) = base_parsed.join(&raw_src) {
                        let fu = joined.to_string();
                        if (fu.starts_with("http://") || fu.starts_with("https://"))
                            && same_main_domain(&fu, &final_url)
                            && !frames.contains(&fu)
                        {
                            frames.push(fu);
                            if frames.len() >= 3 {
                                break;
                            }
                        }
                    }
                }
            }
            for frame_url in frames {
                if let Ok(fr) = client
                    .get(&frame_url)
                    .header(reqwest::header::REFERER, &final_url)
                    .send()
                    .await
                {
                    if fr.status().is_success() {
                        let f_final = fr.url().to_string();
                        if let Ok(f_html) = fr.text().await {
                            candidates.extend(sniff_candidates_in_html(&f_html, &f_final));
                        }
                    }
                }
            }
        }
    }

    let ck = cookie_header_from_jar(&jar, &final_url);
    let mut variants = Vec::new();
    let mut saw_drm_only = false;
    let hls_map_re = Regex::new(r#"#EXT-X-MAP:URI="([^"]+)""#).ok();

    for (idx, cand) in candidates.into_iter().take(10).enumerate() {
        if cand.kind == "hls" {
            // 探测 m3u8：识别 DRM / Master 多清晰度 / fMP4 初始化段分辨率编码
            let mut req = client
                .get(&cand.url)
                .header(reqwest::header::REFERER, &final_url);
            if let Some(ref c) = ck {
                req = req.header(reqwest::header::COOKIE, c);
            }
            let m3u8_txt = match req.send().await {
                Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
                _ => String::new(),
            };
            if is_hls_drm_protected(&m3u8_txt) {
                saw_drm_only = true;
                continue;
            }
            if m3u8_txt.contains("#EXT-X-STREAM-INF:") {
                let mut subs = parse_hls_master_variants(&m3u8_txt, &cand.url, false);
                subs.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
                let mut seen_h = HashSet::new();
                for (short_h, sub_u) in subs {
                    let (bucket, b_label) = quality_bucket_and_label(short_h.max(360));
                    if !seen_h.insert(bucket) {
                        continue;
                    }
                    let codec_suffix = if cand.codec_hint.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", cand.codec_hint)
                    };
                    variants.push(NativeStreamVariant {
                        id: format!("{bucket}_hls_{idx}"),
                        label: format!("{b_label} · HLS{codec_suffix}"),
                        height: bucket,
                        is_audio_only: false,
                        ext: "mp4".to_string(),
                        estimated_bytes: None,
                        source: NativeStreamSource::HlsPlaylist {
                            m3u8_url: sub_u,
                            referer: final_url.clone(),
                            user_agent: DESKTOP_CHROME_UA.to_string(),
                            cookie_header: ck.clone(),
                        },
                    });
                }
                continue;
            }

            let mut detected_h = 1080u32;
            let mut detected_codec = cand.codec_hint.clone();
            if let Some(map_re) = hls_map_re.as_ref() {
                if let Some(cap) = map_re.captures(&m3u8_txt) {
                    if let Some(map_m) = cap.get(1) {
                        if let Ok(init_u) = Url::parse(&cand.url).and_then(|b| b.join(map_m.as_str())) {
                            if let Ok(ir) = client
                                .get(init_u.as_str())
                                .header(reqwest::header::REFERER, &final_url)
                                .header(reqwest::header::RANGE, "bytes=0-65535")
                                .send()
                                .await
                            {
                                if ir.status().is_success() {
                                    if let Ok(ib) = ir.bytes().await {
                                        let (w_opt, h_opt, vc_opt) = probe_mp4_header(&ib);
                                        if let (Some(w), Some(h)) = (w_opt, h_opt) {
                                            if w > 0 && h > 0 {
                                                detected_h = w.min(h);
                                            }
                                        }
                                        if detected_codec.is_empty() {
                                            if let Some(vc) = vc_opt {
                                                detected_codec = vc.to_string();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let (bucket, b_label) = quality_bucket_and_label(detected_h.max(360));
            let codec_suffix = if detected_codec.is_empty() {
                String::new()
            } else {
                format!(" · {detected_codec}")
            };
            variants.push(NativeStreamVariant {
                id: format!("hls_{idx}_{bucket}"),
                label: format!("{b_label} · HLS{codec_suffix}"),
                height: bucket,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::HlsPlaylist {
                    m3u8_url: cand.url,
                    referer: final_url.clone(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        } else {
            // 直链视频/音频：用轻探测排除伪链接（如 text/html 或 image/*）
            let mut est_bytes: Option<u64> = None;
            let mut skip_fake = false;
            if let Ok(hr) = client
                .head(&cand.url)
                .header(reqwest::header::REFERER, &final_url)
                .send()
                .await
            {
                let ct = hr
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ct.starts_with("text/") || ct.starts_with("image/") {
                    skip_fake = true;
                }
                est_bytes = hr.content_length().filter(|&n| n > 0);
            }
            if skip_fake {
                continue;
            }
            let is_aud = cand.kind == "audio";
            let codec_suffix = if cand.codec_hint.is_empty() {
                String::new()
            } else {
                format!(" · {}", cand.codec_hint)
            };
            variants.push(NativeStreamVariant {
                id: if is_aud {
                    format!("audio_{idx}")
                } else {
                    format!("web_{idx}")
                },
                label: if is_aud {
                    format!("网页音频流 ({})", cand.label)
                } else {
                    format!("网页视频流 · {}{codec_suffix}", cand.label)
                },
                height: if is_aud { 0 } else { 720 },
                is_audio_only: is_aud,
                ext: cand.ext,
                estimated_bytes: est_bytes,
                source: NativeStreamSource::DirectHttp {
                    url: cand.url,
                    referer: final_url.clone(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
    }

    if variants.is_empty() {
        if saw_drm_only {
            return Err("该视频受 DRM 加密保护，PureCloud 暂不支持解析。".to_string());
        }
        return Err("未能从该网页直接嗅探到公开媒体流（若站点需要登录，请点击「视频账号登录」绑定后再试）".to_string());
    }

    variants.sort_by(|a, b| {
        a.is_audio_only
            .cmp(&b.is_audio_only)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.estimated_bytes.unwrap_or(0).cmp(&a.estimated_bytes.unwrap_or(0)))
    });

    let caption_tracks = video_captions::webpage_caption_tracks(&html, &final_url);
    Ok(CachedNativeMedia {
        clean_url: final_url,
        title,
        uploader,
        extractor: "WebSniff".to_string(),
        duration_secs: None,
        thumbnail_url,
        is_overseas,
        variants,
        item_meta: HashMap::new(),
        caption_source: Some(CaptionSource::Tracks(caption_tracks)),
        cached_at: Instant::now(),
    })
}

// ============================================================================
// HLS (.m3u8) Master / Media 解析器与 AES-128-CBC 分片解密下载引擎
// ============================================================================

/// 解析 HLS Master Playlist，返回 `(短边分辨率, 子流绝对 URL)` 列表
/// 当 `require_muxed_audio` 为 true 时，自动跳过含外挂分离 `AUDIO="..."` 且无内嵌音轨的纯画面流，避免无 FFmpeg 时产出无声视频
pub fn parse_hls_master_variants(
    master_text: &str,
    master_url: &str,
    require_muxed_audio: bool,
) -> Vec<(u32, String)> {
    let base = Url::parse(master_url).ok();
    let lines: Vec<&str> = master_text.lines().map(|l| l.trim()).collect();
    let mut out = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            if require_muxed_audio && attrs.contains("AUDIO=\"") {
                i += 1;
                continue;
            }
            let mut short_edge = 720u32;
            if let Some(res_pos) = attrs.find("RESOLUTION=") {
                let after = &attrs[res_pos + "RESOLUTION=".len()..];
                let token = after.split(',').next().unwrap_or("");
                if let Some((w_s, h_s)) = token.split_once('x').or_else(|| token.split_once('X')) {
                    if let (Ok(w), Ok(h)) = (w_s.trim().parse::<u32>(), h_s.trim().parse::<u32>()) {
                        short_edge = w.min(h);
                    }
                }
            }
            // 找到下一行非注释 URL
            let mut j = i + 1;
            while j < lines.len() && (lines[j].is_empty() || lines[j].starts_with('#')) {
                j += 1;
            }
            if j < lines.len() {
                let raw_target = lines[j];
                let resolved_u = base
                    .as_ref()
                    .and_then(|b| b.join(raw_target).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| raw_target.to_string());
                out.push((short_edge, resolved_u));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[derive(Debug, Clone)]
pub struct HlsEncryptionSpec {
    pub key_url: String,
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone)]
pub struct ParsedHlsMediaPlaylist {
    pub init_map_url: Option<String>,
    pub encryption: Option<HlsEncryptionSpec>,
    pub media_sequence: u64,
    pub segments: Vec<String>,
    segment_durations_us: Vec<Option<u32>>,
}

pub fn parse_hls_media_playlist(
    playlist_text: &str,
    playlist_url: &str,
) -> Result<ParsedHlsMediaPlaylist, String> {
    let base = Url::parse(playlist_url).map_err(|e| format!("HLS 播放列表 URL 无效: {e}"))?;
    let mut init_map_url = None;
    let mut encryption = None;
    let mut media_sequence = 0u64;
    let mut segments = Vec::new();
    let mut segment_durations_us = Vec::new();
    let mut next_duration = None;

    for raw_line in playlist_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            next_duration =
                crate::hls_mp4_index::duration_micros(rest.split(',').next().unwrap_or(rest));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = rest.trim().parse::<u64>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = extract_m3u8_quoted_attr(rest, "URI") {
                if let Ok(joined) = base.join(&uri) {
                    init_map_url = Some(joined.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let method = extract_m3u8_raw_attr(rest, "METHOD").unwrap_or_default();
            if method.eq_ignore_ascii_case("NONE") || method.is_empty() {
                encryption = None;
            } else if method.eq_ignore_ascii_case("AES-128") {
                if let Some(uri) = extract_m3u8_quoted_attr(rest, "URI") {
                    let key_url = base
                        .join(&uri)
                        .map(|u| u.to_string())
                        .unwrap_or(uri);
                    let iv = extract_m3u8_raw_attr(rest, "IV").and_then(|s| parse_hex_iv_16(&s));
                    encryption = Some(HlsEncryptionSpec { key_url, iv });
                }
            } else {
                return Err(format!(
                    "该视频采用受保护的 {method} 加密，PureCloud 暂不支持解析。"
                ));
            }
        } else if !line.starts_with('#') {
            let seg_url = base
                .join(line)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| line.to_string());
            segments.push(seg_url);
            segment_durations_us.push(next_duration.take());
        }
    }

    Ok(ParsedHlsMediaPlaylist {
        init_map_url,
        encryption,
        media_sequence,
        segments,
        segment_durations_us,
    })
}

fn extract_m3u8_quoted_attr(attrs: &str, key: &str) -> Option<String> {
    let pat = format!(r#"{}=\"([^\"]+)\""#, regex::escape(key));
    Regex::new(&pat)
        .ok()?
        .captures(attrs)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_m3u8_raw_attr(attrs: &str, key: &str) -> Option<String> {
    for part in attrs.split(',') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

fn parse_hex_iv_16(raw: &str) -> Option<[u8; 16]> {
    let hex_str = raw
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw.trim().strip_prefix("0X"))
        .unwrap_or(raw.trim());
    if hex_str.len() > 32 {
        return None;
    }
    let padded = format!("{hex_str:0>32}");
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// 标准 AES-128-CBC + PKCS#7 解密（供公开 HLS `METHOD=AES-128` 分片还原使用）
pub fn decrypt_aes128_cbc_pkcs7(
    ciphertext: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err("HLS AES-128 分片长度不是 16 字节整数倍".to_string());
    }
    let cipher = Aes128::new_from_slice(key).map_err(|e| format!("AES 密钥无效: {e}"))?;
    let mut out = ciphertext.to_vec();
    let mut prev_block = *iv;

    for chunk in out.chunks_exact_mut(16) {
        let mut next_prev = [0u8; 16];
        next_prev.copy_from_slice(chunk);
        let block = aes::cipher::generic_array::GenericArray::from_mut_slice(chunk);
        cipher.decrypt_block(block);
        for i in 0..16 {
            chunk[i] ^= prev_block[i];
        }
        prev_block = next_prev;
    }

    if let Some(&pad_len) = out.last() {
        let p = pad_len as usize;
        if (1..=16).contains(&p) && out.len() >= p && out[out.len() - p..].iter().all(|&b| b == pad_len)
        {
            out.truncate(out.len() - p);
        }
    }
    Ok(out)
}

// ============================================================================
// 对外暴露入口：统一解析元数据 + 提交原生流式入盘任务
// ============================================================================

pub(crate) fn build_video_inspect_result(
    clean_url: &str,
    media: CachedNativeMedia,
    thumbnail: String,
    toolchain: crate::video_ingest::MediaToolchainStatus,
) -> VideoInspectResult {
    let safe_base_name = sanitize_cross_cloud_name(&media.title);
    let video_vars: Vec<&NativeStreamVariant> = media
        .variants
        .iter()
        .filter(|v| !v.is_audio_only)
        .collect();

    let is_multimodal_collection = video_vars
        .iter()
        .any(|v| v.id.starts_with("image_") || v.id.starts_with("slide_video_"));

    let mut qualities = if is_multimodal_collection {
        Vec::with_capacity(video_vars.len())
    } else {
        vec![VideoQualityOption {
            id: "best".to_string(),
            label: "最高画质".to_string(),
            height: 9999,
            estimated_bytes: video_vars.first().and_then(|v| v.estimated_bytes),
            media_kind: None,
            thumbnail: None,
            duration_secs: None,
        }]
    };

    for v in video_vars {
        let media_kind = if v.id.starts_with("image_") {
            Some("image".to_string())
        } else if v.id.starts_with("slide_video_") {
            Some("video".to_string())
        } else {
            None
        };
        let meta = media.item_meta.get(&v.id);
        let item_thumb = meta
            .and_then(|m| m.thumbnail.clone())
            .or_else(|| {
                if v.id.starts_with("image_") {
                    match &v.source {
                        NativeStreamSource::DirectHttp { url, .. } => Some(url.clone()),
                        _ => None,
                    }
                } else {
                    None
                }
            });
        qualities.push(VideoQualityOption {
            id: v.id.clone(),
            label: v.label.clone(),
            height: v.height,
            estimated_bytes: v.estimated_bytes,
            media_kind,
            thumbnail: item_thumb,
            duration_secs: meta.and_then(|m| m.duration_secs),
        });
    }

    VideoInspectResult {
        url: clean_url.to_string(),
        title: media.title,
        safe_base_name,
        uploader: media.uploader,
        extractor: media.extractor,
        duration_secs: media.duration_secs,
        thumbnail,
        is_direct_media: false,
        is_overseas: media.is_overseas,
        qualities,
        toolchain,
    }
}

pub async fn inspect_video_native(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<VideoInspectResult, String> {
    let media = resolve_and_cache_native_media(clean_url, is_overseas, paths, resolved_proxy).await?;
    let toolchain = check_media_toolchain(paths);
    let thumbnail =
        fetch_thumbnail_data_uri_pub(&media.thumbnail_url, clean_url, resolved_proxy).await;
    Ok(build_video_inspect_result(clean_url, media, thumbnail, toolchain))
}

async fn resolve_and_cache_native_media(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    resolve_and_cache_native_media_opts(clean_url, is_overseas, paths, resolved_proxy, false).await
}

pub fn has_cached_native_media(clean_url: &str) -> bool {
    if let Ok(guard) = native_media_cache().lock() {
        if let Some(hit) = guard.get(clean_url) {
            return hit.cached_at.elapsed() < Duration::from_secs(300) && !hit.variants.is_empty();
        }
    }
    false
}

/// 当桌面端用户对无独立纯音轨的站点（如抖音/快手/小红书）选择提取 M4A/MP3 时，返回最佳直连视频流供 ffmpeg 无损剥离音频
#[cfg(not(target_os = "android"))]
pub async fn resolve_native_direct_video_for_audio_extract(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<(String, String, Option<String>, Option<u64>), String> {
    let media = resolve_and_cache_native_media(clean_url, is_overseas, paths, resolved_proxy).await?;
    for v in media.variants.iter().filter(|v| !v.is_audio_only) {
        if let NativeStreamSource::DirectHttp {
            url,
            referer,
            cookie_header,
            ..
        } = &v.source
        {
            return Ok((url.clone(), referer.clone(), cookie_header.clone(), v.estimated_bytes));
        }
    }
    Err("当前原生流不支持音频剥离，请选择「高清视频 MP4」规格入盘".to_string())
}

/// 若站点专门提取器返回的是网络/页面结构变动类错误（非明确 DRM/验证码/登录墙/私密作品），允许无缝回退通用网页嗅探
fn should_fallback_to_webpage_sniff(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    let blocked = lower.contains("drm")
        || err_msg.contains("版权保护")
        || lower.contains("captcha")
        || err_msg.contains("人机验证")
        || err_msg.contains("验证码")
        || err_msg.contains("私密")
        || err_msg.contains("仅好友")
        || err_msg.contains("需要登录");
    !blocked
}

async fn resolve_and_cache_native_media_opts(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
    force_refresh: bool,
) -> Result<CachedNativeMedia, String> {
    if !force_refresh {
        if let Ok(guard) = native_media_cache().lock() {
            if let Some(hit) = guard.get(clean_url) {
                if hit.cached_at.elapsed() < Duration::from_secs(180) && !hit.variants.is_empty() {
                    return Ok(hit.clone());
                }
            }
        }
    }

    let host = Url::parse(clean_url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default();

    let primary_res = if host.contains("pornhub.com") || host.contains("pornhubpremium.com") {
        resolve_pornhub_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("douyin.com") || host.contains("iesdouyin.com") {
        resolve_douyin_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("kuaishou.com")
        || host.contains("kuaishouapp.com")
        || host.contains("gifshow.com")
        || host.contains("chenzhongtech.com")
    {
        resolve_kuaishou_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("xiaohongshu.com") || host.contains("xhslink.com") || host.contains("xhslink.cn") {
        resolve_xiaohongshu_native(clean_url, paths, resolved_proxy).await
    } else if host == "x.com"
        || host.ends_with(".x.com")
        || host.contains("twitter.com")
        || host == "t.co"
        || host.contains("fxtwitter.com")
        || host.contains("vxtwitter.com")
    {
        resolve_twitter_native(clean_url, paths, resolved_proxy).await
    } else if host == "t.me"
        || host.ends_with(".t.me")
        || host == "telegram.me"
        || host.ends_with(".telegram.me")
    {
        resolve_telegram_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("weibo.com") || host.contains("weibo.cn") {
        resolve_weibo_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("tiktok.com") || host.contains("musical.ly") {
        resolve_tiktok_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("bilibili.com") || host.contains("b23.tv") {
        resolve_bilibili_native(clean_url, paths, resolved_proxy).await
    } else if host.contains("youtube.com") || host.contains("youtu.be") {
        resolve_youtube_native(clean_url, paths, resolved_proxy).await
    } else {
        resolve_generic_webpage_native(clean_url, is_overseas, paths, resolved_proxy).await
    };

    let resolved = match primary_res {
        Ok(m) => m,
        Err(first_err) => {
            // 任意专门站点提取失败且非合规/隐私阻断时，自动用通用网页嗅探兜底一次
            if crate::video_ingest::is_douyin_video_url(clean_url) && douyin_gallery_page(clean_url) {
                return Err(format!("抖音图集解析失败，{first_err}"));
            }
            if first_err.starts_with("抖音图集") {
                return Err(first_err);
            }
            if should_fallback_to_webpage_sniff(&first_err)
                && !host.contains("youtube.com")
                && !host.contains("youtu.be")
                && !host.contains("weibo.com")
                && !host.contains("weibo.cn")
            {
                match resolve_generic_webpage_native(clean_url, is_overseas, paths, resolved_proxy)
                    .await
                {
                    Ok(sniffed) => sniffed,
                    Err(_) => return Err(first_err),
                }
            } else {
                return Err(first_err);
            }
        }
    };

    if let Ok(mut guard) = native_media_cache().lock() {
        guard.insert(clean_url.to_string(), resolved.clone());
    }
    Ok(resolved)
}

/// 从 Telegram 公开频道消息嵌入页 (`?embed=1&single=1`) 提取视频直链、标题与封面
pub(crate) fn extract_telegram_embed_video(html: &str) -> Option<(String, Option<String>, Option<String>)> {
    let video_re = Regex::new(
        r#"(?is)<video[^>]*\bsrc=["'](https?://[^"']+)["']|<source[^>]*\bsrc=["'](https?://[^"']+)["']"#,
    )
    .ok()?;
    let video_url = video_re.captures(html).and_then(|c| {
        c.get(1)
            .or_else(|| c.get(2))
            .map(|m| unescape_basic_html(m.as_str().trim()))
    })?;
    if video_url.is_empty() {
        return None;
    }

    let thumb_re = Regex::new(
        r#"(?is)tgme_widget_message_video_thumb[^>]*background-image:\s*url\(['"]?(https?://[^'")]+)['"]?\)"#,
    )
    .ok();
    let thumb = thumb_re.and_then(|re| {
        re.captures(html)
            .and_then(|c| c.get(1))
            .map(|m| unescape_basic_html(m.as_str().trim()))
    });

    let text_re = Regex::new(r#"(?is)class="tgme_widget_message_text[^"]*"[^>]*>(.*?)</div>"#).ok();
    let strip_tags = Regex::new(r"(?is)<[^>]+>").ok();
    let title = text_re.and_then(|re| {
        re.captures(html).and_then(|c| c.get(1)).map(|m| {
            let raw = unescape_basic_html(m.as_str());
            let plain = strip_tags
                .as_ref()
                .map(|r| r.replace_all(&raw, " ").into_owned())
                .unwrap_or(raw);
            plain
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(72)
                .collect::<String>()
        })
    }).filter(|s| !s.trim().is_empty());

    Some((video_url, title, thumb))
}

async fn resolve_telegram_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(18),
    )?;

    let mut embed_url = Url::parse(clean_url).map_err(|e| format!("Telegram 链接格式无效: {e}"))?;
    {
        let mut q = embed_url.query_pairs_mut();
        q.clear();
        q.append_pair("embed", "1");
        q.append_pair("single", "1");
    }

    let resp = client
        .get(embed_url.as_str())
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .send()
        .await
        .map_err(|e| format!("访问 Telegram 页面失败（请确认已开启代理）: {e}"))?;
    let html = resp
        .text()
        .await
        .map_err(|e| format!("读取 Telegram 页面内容失败: {e}"))?;

    let (video_url, extracted_title, thumb) = extract_telegram_embed_video(&html).ok_or_else(|| {
        "未在 Telegram 公开消息中提取到视频流（私密群组/频道消息请先登录 Telegram 或确认链接为公开频道视频消息）"
            .to_string()
    })?;

    let title = extracted_title.unwrap_or_else(|| {
        let segs: Vec<&str> = embed_url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 2 {
            format!("Telegram_{}_{}", segs[segs.len() - 2], segs[segs.len() - 1])
        } else {
            "Telegram 视频".to_string()
        }
    });

    let ck = cookie_header_from_jar(&jar, &video_url)
        .or_else(|| cookie_header_from_jar(&jar, clean_url));

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader: "Telegram".to_string(),
        extractor: "Telegram".to_string(),
        duration_secs: None,
        thumbnail_url: thumb.unwrap_or_default(),
        is_overseas: true,
        variants: vec![NativeStreamVariant {
            id: "best".to_string(),
            label: "原画".to_string(),
            height: 1080,
            is_audio_only: false,
            ext: "mp4".to_string(),
            estimated_bytes: None,
            source: NativeStreamSource::DirectHttp {
                url: video_url,
                referer: "https://t.me/".to_string(),
                user_agent: DESKTOP_CHROME_UA.to_string(),
                cookie_header: ck,
            },
        }],
        item_meta: HashMap::new(),
        caption_source: None,
        cached_at: Instant::now(),
    })
}

fn select_variant_for_spec(
    media: &CachedNativeMedia,
    spec: VideoIngestSpec,
    quality_id: &str,
) -> Result<NativeStreamVariant, String> {
    match spec {
        VideoIngestSpec::Image => media.variants.iter()
            .find(|v| v.id.starts_with("image_") && v.id == quality_id)
            .cloned()
            .ok_or_else(|| "图集内容已变化，请重新解析后选择图片".to_string()),
        VideoIngestSpec::AudioM4a | VideoIngestSpec::AudioMp3 => {
            if let Some(aud) = media.variants.iter().find(|v| v.is_audio_only) {
                Ok(aud.clone())
            } else {
                Err(format!(
                    "当前站点（{}）仅提供音画合一视频流，无外置音频剥离器时请选择「高清视频 MP4」规格直接入盘",
                    media.extractor
                ))
            }
        }
        VideoIngestSpec::HdVideoMp4 => {
            let video_only: Vec<&NativeStreamVariant> =
                media.variants.iter().filter(|v| !v.is_audio_only && !v.id.starts_with("image_")).collect();
            let q = quality_id.trim();
            if q.starts_with("image_") {
                return Err("所选项为图片而非视频，请重新选择后保存".to_string());
            }
            if q.starts_with("slide_video_") {
                return video_only
                    .iter()
                    .copied()
                    .find(|v| v.id == q)
                    .cloned()
                    .ok_or_else(|| "多模态作品内容已变化，请重新解析后选择视频".to_string());
            }
            // 1. 优先精确命中 variant.id（兼容 original / 1080_hevc / 720_H.265 / img_1 等）
            if !q.is_empty() && q != "best" {
                if let Some(exact) = video_only.iter().copied().find(|v| v.id == q) {
                    return Ok(exact.clone());
                }
            }
            // 2. 其次按短边数字匹配最接近不超标的档位
            let req_h = q
                .split('_')
                .next()
                .and_then(|s| s.parse::<u32>().ok());
            if let Some(target_h) = req_h {
                video_only
                    .iter()
                    .copied()
                    .find(|v| v.height <= target_h + 60)
                    .or_else(|| video_only.first().copied())
            } else {
                video_only.first().copied()
            }
            .cloned()
            .ok_or_else(|| "未找到匹配的MP4视频流档位".to_string())
        }
    }
}

pub async fn submit_video_native_job(
    transfer_engine: &Arc<TransferEngine>,
    paths: AppPaths,
    resolved_proxy: ResolvedProxy,
    input: SubmitVideoIngestInput,
    clean_dst: String,
) -> Result<(String, crate::transfer::TransferQueueSnapshot), String> {
    let clean_url = input.url.trim().to_string();
    let is_overseas = crate::proxy::is_overseas_url_requiring_vpn(&clean_url);
    let media =
        resolve_and_cache_native_media(&clean_url, is_overseas, &paths, &resolved_proxy).await?;

    let chosen_variant = select_variant_for_spec(&media, input.spec, &input.quality_id)?;

    let raw_title = input
        .title_hint
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| media.title.clone());
    let suffix = if let Some(index) = chosen_variant.id.strip_prefix("image_") {
        format!("_{index:0>3}.{}", chosen_variant.ext)
    } else if let Some(index) = chosen_variant.id.strip_prefix("slide_video_") {
        format!("_{index:0>3}.{}", chosen_variant.ext)
    } else {
        format!(".{}", chosen_variant.ext)
    };
    let display_name = crate::video_ingest::media_file_name(&raw_title, &suffix);

    let runner = Arc::new(NativeMediaIngestRunner {
        paths,
        source_page_url: clean_url.clone(),
        is_overseas,
        spec: input.spec,
        quality_id: input.quality_id.clone(),
        enqueued_at: Instant::now(),
        file_name: display_name.clone(),
        dst_dir: clean_dst.clone(),
        conflict_policy: input.conflict_policy,
        variant: chosen_variant.clone(),
        save_subtitles: input.wants_subtitles(),
        caption_site: media.caption_source.map(|source| (media.clean_url, source)),
    });

    transfer_engine
        .enqueue_external_job(
            display_name,
            clean_url,
            clean_dst,
            crate::storage::CloudDriveKind::Other,
            chosen_variant.estimated_bytes.unwrap_or(0),
            false,
            1,
            input.conflict_policy,
            runner,
        )
        .await
}

struct NativeMediaIngestRunner {
    paths: AppPaths,
    source_page_url: String,
    is_overseas: bool,
    spec: VideoIngestSpec,
    quality_id: String,
    enqueued_at: Instant,
    file_name: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
    variant: NativeStreamVariant,
    save_subtitles: bool,
    caption_site: Option<(String, CaptionSource)>,
}

impl ExternalJobRunner for NativeMediaIngestRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let work_dir = self.paths.temp_dir.join(format!("native_job_{task_id}"));
            let ol_mgr = engine.ol_manager_arc();
            let resolved_proxy = {
                let mgr = ol_mgr.lock().await;
                mgr.resolved_proxy.clone()
            };

            let mut caption_download = tokio::task::JoinSet::new();
            let uploaded = if let Some(video) = engine.verified_video_ingest(task_id).await {
                self.start_caption_download(&mut caption_download, self.caption_site.clone(), &resolved_proxy);
                Some(video)
            } else {
                let mut variant = self.variant.clone();
                let mut caption_site = self.caption_site.clone();
                if self.enqueued_at.elapsed() >= Duration::from_secs(75) {
                    if let Ok(fresh_media) = resolve_and_cache_native_media_opts(
                        &self.source_page_url, self.is_overseas, &self.paths, &resolved_proxy, true,
                    ).await {
                        if let Ok(fresh_variant) = select_variant_for_spec(&fresh_media, self.spec, &self.quality_id) {
                            variant = fresh_variant;
                            caption_site = fresh_media.caption_source.map(|source| (fresh_media.clean_url, source));
                        }
                    }
                }
                self.start_caption_download(&mut caption_download, caption_site, &resolved_proxy);
                let mut result = self.execute_variant_ingest(engine, task_id, &resolved_proxy, &variant, &mut ctrl_rx).await;
                // 签名流过期时重新解析，字幕跟随新选中的媒体版本。
                if result.as_ref().is_err_and(|error| error.contains("HTTP 403") || error.contains("HTTP 410")) {
                    if let Ok(fresh_media) = resolve_and_cache_native_media_opts(
                        &self.source_page_url, self.is_overseas, &self.paths, &resolved_proxy, true,
                    ).await {
                        if let Ok(fresh_variant) = select_variant_for_spec(&fresh_media, self.spec, &self.quality_id) {
                            caption_download.abort_all();
                            while caption_download.join_next().await.is_some() {}
                            let site = fresh_media.caption_source.map(|source| (fresh_media.clean_url, source));
                            self.start_caption_download(&mut caption_download, site, &resolved_proxy);
                            result = self.execute_variant_ingest(
                                engine, task_id, &resolved_proxy, &fresh_variant, &mut ctrl_rx,
                            ).await;
                        }
                    }
                }
                result?
            };
            engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
            let captions = async {
                caption_download.join_next().await
                    .map_or(Ok(None), |result| result.map_err(|_| "字幕下载中断".to_owned())?)
            };
            let result = video_captions::complete_video_ingest(
                engine, task_id, uploaded, self.conflict_policy, self.save_subtitles.then_some(captions),
            ).await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            result
        })
    }
}

impl NativeMediaIngestRunner {
    fn start_caption_download(
        &self,
        pending: &mut tokio::task::JoinSet<Result<Option<CaptionFile>, String>>,
        caption_site: Option<(String, CaptionSource)>,
        proxy: &ResolvedProxy,
    ) {
        if let (true, Some((page, source))) = (self.save_subtitles, caption_site) {
            let paths = self.paths.clone();
            let proxy = proxy.clone();
            pending.spawn(async move {
                video_captions::download_native_caption(source, &page, &paths, &proxy).await
            });
        }
    }

    async fn execute_variant_ingest(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        resolved_proxy: &ResolvedProxy,
        variant: &NativeStreamVariant,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<Option<(String, u64)>, String> {
        engine.set_video_ingest_stage(task_id, VideoIngestStage::Downloading).await;
        match &variant.source {
            NativeStreamSource::DirectHttp {
                url,
                referer,
                user_agent,
                cookie_header,
            } => {
                self.run_direct_http_stream(
                    engine,
                    task_id,
                    resolved_proxy,
                    url,
                    referer,
                    user_agent,
                    cookie_header.as_deref(),
                    ctrl_rx,
                )
                .await
            }
            NativeStreamSource::BilibiliApiStream {
                bvid,
                cid,
                qn,
                cookie_header,
            } => {
                let fresh_url =
                    fetch_bilibili_fresh_durl(bvid, *cid, *qn, cookie_header.as_deref()).await?;
                self.run_direct_http_stream(
                    engine,
                    task_id,
                    resolved_proxy,
                    &fresh_url,
                    "https://www.bilibili.com/",
                    DESKTOP_CHROME_UA,
                    cookie_header.as_deref(),
                    ctrl_rx,
                )
                .await
            }
            NativeStreamSource::HlsPlaylist {
                m3u8_url,
                referer,
                user_agent,
                cookie_header,
            } => {
                self.run_hls_segment_ingest(
                    engine,
                    task_id,
                    resolved_proxy,
                    m3u8_url,
                    referer,
                    user_agent,
                    cookie_header.as_deref(),
                    variant.height,
                    ctrl_rx,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_direct_http_stream(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        resolved_proxy: &ResolvedProxy,
        url: &str,
        referer: &str,
        user_agent: &str,
        cookie_header: Option<&str>,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<Option<(String, u64)>, String> {
        let work_dir = self.paths.temp_dir.join(format!("native_job_{task_id}"));
        let (local_file, dl_bytes) = download_url_multi_range_resumable(
            engine,
            task_id,
            resolved_proxy,
            url,
            Some(referer),
            user_agent,
            cookie_header,
            &work_dir,
            "payload.bin",
            ctrl_rx,
        )
        .await?;

        engine.set_video_ingest_stage(task_id, VideoIngestStage::Uploading).await;
        engine
            .update_external_progress(
                task_id,
                Some(dl_bytes),
                Some(0),
                Some(0),
                Some(TransferTaskState::Transferring),
                Some(0),
                Some(1),
                None,
                None,
                true,
            )
            .await;

        let mut upload_name = self.file_name.clone();
        if self.spec == VideoIngestSpec::Image {
            use tokio::io::AsyncReadExt;
            let mut file = tokio::fs::File::open(&local_file).await.map_err(|e| e.to_string())?;
            let mut header = [0; 12];
            file.read_exact(&mut header).await.map_err(|_| "图片数据不完整，请重新解析")?;
            let ext = image_extension(&header).ok_or("返回内容不是支持的图片，请重新解析")?;
            if let Some((stem, _)) = self.file_name.rsplit_once('.') {
                upload_name = format!("{stem}.{ext}");
            }
        } else if self.spec == VideoIngestSpec::HdVideoMp4 && dl_bytes < 8192 {
            use tokio::io::AsyncReadExt;
            if let Ok(mut file) = tokio::fs::File::open(&local_file).await {
                let mut peek = vec![0u8; (dl_bytes as usize).min(64)];
                if file.read_exact(&mut peek).await.is_ok() {
                    let trimmed = String::from_utf8_lossy(&peek).trim_start().to_ascii_lowercase();
                    if trimmed.starts_with("<!doctype")
                        || trimmed.starts_with("<html")
                        || trimmed.starts_with('{')
                    {
                        return Err("视频源返回了无效网页内容而非视频流，请重新解析后重试".to_string());
                    }
                }
            }
        }
        let uploaded = engine
            .stream_local_file_to_cloud_verified(
                task_id,
                &local_file,
                &self.dst_dir,
                &upload_name,
                self.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?;

        Ok(uploaded)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_hls_segment_ingest(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        resolved_proxy: &ResolvedProxy,
        initial_m3u8_url: &str,
        referer: &str,
        user_agent: &str,
        cookie_header: Option<&str>,
        variant_height: u32,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<Option<(String, u64)>, String> {
        let work_dir = self.paths.temp_dir.join(format!("native_job_{task_id}"));
        tokio::fs::create_dir_all(&work_dir)
            .await
            .map_err(|e| format!("创建 HLS 缓冲目录失败: {e}"))?;
        let merged_path = work_dir.join("merged.mp4");
        let done_marker = work_dir.join("hls_done.ok");
        let ckpt_path = work_dir.join("hls_ckpt.json");

        // 若该任务的 HLS 分片此前已全部下载合并完成（例如在上传阶段点了暂停后恢复），0 秒直入网盘断点续传！
        let written_bytes = if done_marker.exists() {
            match tokio::fs::metadata(&merged_path).await {
                Ok(m) if m.len() > 0 => m.len(),
                _ => {
                    let _ = tokio::fs::remove_file(&done_marker).await;
                    0
                }
            }
        } else {
            0
        };

        let final_local_bytes = if written_bytes > 0 {
            written_bytes
        } else {
            let client = build_high_throughput_media_client(
                initial_m3u8_url,
                user_agent,
                resolved_proxy.effective_proxy.as_deref(),
                Some(Duration::from_secs(30)),
            )?;

            let (parsed, seg_n_rewritten) = fetch_hls_media_plan(
                &client,
                initial_m3u8_url,
                referer,
                cookie_header,
                variant_height,
            )
            .await?;

            // 若存在标准 AES-128 密钥，预先拉取 16 字节密钥
            let aes_key: Option<([u8; 16], Option<[u8; 16]>)> =
                if let Some(ref enc) = parsed.encryption {
                    let mut req = client
                        .get(&enc.key_url)
                        .header(reqwest::header::REFERER, referer);
                    if let Some(ck) = cookie_header {
                        req = req.header(reqwest::header::COOKIE, ck);
                    }
                    let k_bytes = req
                        .send()
                        .await
                        .map_err(|e| format!("获取 HLS 密钥失败: {e}"))?
                        .bytes()
                        .await
                        .map_err(|e| format!("读取 HLS 密钥失败: {e}"))?;
                    if k_bytes.len() != 16 {
                        return Err(format!("HLS AES-128 密钥长度异常 ({})", k_bytes.len()));
                    }
                    let mut key_arr = [0u8; 16];
                    key_arr.copy_from_slice(&k_bytes);
                    Some((key_arr, enc.iv))
                } else {
                    None
                };

            let total_segs = parsed.segments.len();

            // 恢复 HLS 分片级断点（若用户此前在下载中途点击过暂停）
            let mut resume_seg_idx = 0usize;
            let mut cur_written = 0u64;
            let mut mp4_index = None;
            if let Ok(ckpt_raw) = tokio::fs::read(&ckpt_path).await {
                if let Ok(v) = serde_json::from_slice::<Value>(&ckpt_raw) {
                    let saved_seg = v.get("next_seg_idx").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let saved_bytes = v.get("written_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                    let saved_index = v.get("mp4_index").and_then(|value| {
                        serde_json::from_value::<crate::hls_mp4_index::HlsMp4Index>(value.clone()).ok()
                    });
                    if saved_seg > 0 && saved_seg <= total_segs && saved_bytes > 0
                        && tokio::fs::metadata(&merged_path).await.is_ok_and(|meta| meta.len() >= saved_bytes)
                        && saved_index.as_ref().is_none_or(|index| index.matches_checkpoint(total_segs, saved_seg, saved_bytes))
                    {
                        resume_seg_idx = saved_seg;
                        cur_written = saved_bytes;
                        mp4_index = saved_index;
                    }
                }
            }

            let mut out_file = if resume_seg_idx > 0 {
                let mut f = tokio::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&merged_path)
                    .await
                    .map_err(|e| format!("打开 HLS 断点临时文件失败: {e}"))?;
                f.set_len(cur_written)
                    .await
                    .map_err(|e| format!("对齐 HLS 断点文件长度失败: {e}"))?;
                f.seek(SeekFrom::Start(cur_written))
                    .await
                    .map_err(|e| format!("定位 HLS 断点偏移失败: {e}"))?;
                f
            } else {
                let mut f = tokio::fs::File::create(&merged_path)
                    .await
                    .map_err(|e| format!("创建 HLS 合成临时文件失败: {e}"))?;
                cur_written = 0;
                if let Some(ref map_u) = parsed.init_map_url {
                    let mut init_bytes =
                        download_segment_with_retry(&client, map_u, referer, cookie_header)
                            .await?
                            .to_vec();
                    crate::hls_mp4_index::patch_fmp4_init_duration(
                        &mut init_bytes,
                        &parsed.segment_durations_us,
                    );
                    f.write_all(&init_bytes)
                        .await
                        .map_err(|e| format!("写入 fMP4 初始化头失败: {e}"))?;
                    cur_written += init_bytes.len() as u64;
                    mp4_index = crate::hls_mp4_index::HlsMp4Index::from_init(
                        &init_bytes,
                        &parsed.segment_durations_us,
                    );
                    if mp4_index.is_some() {
                        let slot = crate::hls_mp4_index::HlsMp4Index::reservation(total_segs);
                        f.write_all(&slot).await.map_err(|e| format!("预留视频索引空间失败: {e}"))?;
                        cur_written += slot.len() as u64;
                    }
                }
                f
            };

            // 16 路并发独立 HTTP/1.1 连接滑窗保序拉取分片：破除 HTTP/2 64KB 窗口锁死且暂停不丢已下分片
            let mut seg_iter = parsed.segments.into_iter().enumerate().skip(resume_seg_idx);
            let mut in_flight = FuturesOrdered::new();
            let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();

            for _ in 0..HLS_DOWNLOAD_CONCURRENCY {
                if let Some((idx, seg_u)) = seg_iter.next() {
                    in_flight.push_back(download_indexed_segment(
                        idx,
                        total_segs,
                        client.clone(),
                        seg_u,
                        referer.to_string(),
                        cookie_header.map(|s| s.to_string()),
                        seg_n_rewritten.get(idx).copied().unwrap_or(false),
                    ));
                }
            }

            let mut next_ckpt_seg = resume_seg_idx;
            while let Some(seg_res) = in_flight.next().await {
                if let Err(ctrl_err) = engine.check_external_ctrl(task_id, ctrl_rx).await {
                    let _ = out_file.flush().await;
                    let ckpt_doc = json!({
                        "next_seg_idx": next_ckpt_seg,
                        "written_bytes": cur_written,
                        "mp4_index": &mp4_index,
                    });
                    let _ = tokio::fs::write(&ckpt_path, ckpt_doc.to_string()).await;
                    return Err(ctrl_err);
                }

                let (idx, raw_bytes) = seg_res?;
                if let Some((next_idx, next_u)) = seg_iter.next() {
                    in_flight.push_back(download_indexed_segment(
                        next_idx,
                        total_segs,
                        client.clone(),
                        next_u,
                        referer.to_string(),
                        cookie_header.map(|s| s.to_string()),
                        seg_n_rewritten.get(next_idx).copied().unwrap_or(false),
                    ));
                }

                let delta_len = if let Some((ref key_arr, ref explicit_iv)) = aes_key {
                    let iv = explicit_iv.unwrap_or_else(|| {
                        let seq = parsed.media_sequence + idx as u64;
                        let mut iv_buf = [0u8; 16];
                        iv_buf[8..16].copy_from_slice(&seq.to_be_bytes());
                        iv_buf
                    });
                    let plain = decrypt_aes128_cbc_pkcs7(&raw_bytes, key_arr, &iv)?;
                    out_file
                        .write_all(&plain)
                        .await
                        .map_err(|e| format!("写入解密分片失败: {e}"))?;
                    plain.len() as u64
                } else {
                    out_file
                        .write_all(&raw_bytes)
                        .await
                        .map_err(|e| format!("写入视频分片失败: {e}"))?;
                    raw_bytes.len() as u64
                };

                cur_written += delta_len;
                if let Some(index) = &mut mp4_index {
                    index.sizes.push(delta_len);
                }
                next_ckpt_seg = idx + 1;
                let speed = speed_meter.record_and_compute(delta_len);

                if next_ckpt_seg % 6 == 0 {
                    let _ = out_file.flush().await;
                    let ckpt_doc = json!({
                        "next_seg_idx": next_ckpt_seg,
                        "written_bytes": cur_written,
                        "mp4_index": &mp4_index,
                    });
                    let _ = tokio::fs::write(&ckpt_path, ckpt_doc.to_string()).await;
                }

                let est_total = if next_ckpt_seg > 0 {
                    (cur_written * total_segs as u64) / next_ckpt_seg as u64
                } else {
                    cur_written
                };

                engine
                    .update_external_progress(
                        task_id,
                        Some(est_total),
                        Some(cur_written),
                        Some(speed),
                        Some(TransferTaskState::Transferring),
                        Some(0),
                        Some(1),
                        None,
                        None,
                        false,
                    )
                    .await;
            }

            if let Some(index) = &mp4_index {
                if let Some(sidx) = index.encode(&parsed.segment_durations_us) {
                    out_file.seek(SeekFrom::Start(index.offset)).await
                        .map_err(|e| format!("定位视频索引失败: {e}"))?;
                    out_file.write_all(&sidx).await.map_err(|e| format!("写入视频索引失败: {e}"))?;
                }
            }
            out_file.flush().await.map_err(|e| format!("保存合成视频失败: {e}"))?;
            drop(out_file);

            // 支持的 H.264/AAC 流发布为 Faststart MP4。其他轨道布局保留原始 TS。
            if parsed.init_map_url.is_none()
                && self.file_name.to_ascii_lowercase().ends_with(".mp4")
            {
                engine
                    .set_video_ingest_stage(task_id, VideoIngestStage::Processing)
                    .await;
                let src_for_remux = merged_path.clone();
                let dst_for_remux = work_dir.join("remuxed_faststart.mp4");
                let remux_res = tokio::task::spawn_blocking(move || {
                    crate::ts_to_mp4::remux_ts_file_to_faststart_mp4(
                        &src_for_remux,
                        &dst_for_remux,
                    )
                })
                .await;
                if let Ok(Ok(crate::ts_to_mp4::RemuxOutcome::Remuxed {
                    output_bytes,
                    duration_secs,
                    ..
                })) = remux_res
                {
                    let remuxed_path = work_dir.join("remuxed_faststart.mp4");
                    if tokio::fs::rename(&remuxed_path, &merged_path).await.is_ok() {
                        log::info!(
                            "[HLS] MPEG-TS 已无损转封装为标准 Faststart MP4 ({output_bytes} B, {duration_secs:.1}s)"
                        );
                        cur_written = output_bytes;
                    } else {
                        let _ = tokio::fs::remove_file(&remuxed_path).await;
                    }
                } else {
                    let _ = tokio::fs::remove_file(work_dir.join("remuxed_faststart.mp4")).await;
                }
            }

            let _ = tokio::fs::write(&done_marker, b"ok").await;
            let _ = tokio::fs::remove_file(&ckpt_path).await;
            cur_written
        };

        let mut upload_name = self.file_name.clone();
        if upload_name.to_ascii_lowercase().ends_with(".mp4") {
            use tokio::io::AsyncReadExt;
            let mut header = Vec::with_capacity(4096);
            tokio::fs::File::open(&merged_path)
                .await
                .map_err(|err| format!("无法打开合并的视频: {err}"))?
                .take(4096)
                .read_to_end(&mut header)
                .await
                .map_err(|err| format!("无法检测视频容器: {err}"))?;
            if crate::ts_to_mp4::find_ts_sync_offset(&header).is_some() {
                upload_name.truncate(upload_name.len() - 4);
                upload_name.push_str(".ts");
            }
        }

        // 切换至网盘高速分块上传阶段（支持 Google Drive 原生 HTTP/1.1 会话级断点续传与国内直连满速入盘）
        engine.set_video_ingest_stage(task_id, VideoIngestStage::Uploading).await;
        engine
            .update_external_progress(
                task_id,
                Some(final_local_bytes),
                Some(0),
                Some(0),
                Some(TransferTaskState::Transferring),
                Some(0),
                Some(1),
                None,
                None,
                true,
            )
            .await;

        let uploaded = engine
            .stream_local_file_to_cloud_verified(
                task_id,
                &merged_path,
                &self.dst_dir,
                &upload_name,
                self.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?;

        Ok(uploaded)
    }
}

/// 8 路并发 HTTP Range 分块断点高速下载器（突破媒体源单连接限速；暂停保留已下切片，恢复秒续）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn download_url_multi_range_resumable(
    engine: &Arc<TransferEngine>,
    task_id: &str,
    resolved_proxy: &ResolvedProxy,
    url: &str,
    referer: Option<&str>,
    user_agent: &str,
    cookie_header: Option<&str>,
    work_dir: &Path,
    file_name: &str,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<(PathBuf, u64), String> {
    tokio::fs::create_dir_all(work_dir)
        .await
        .map_err(|e| format!("创建下载缓冲目录失败: {e}"))?;

    let out_path = work_dir.join(file_name);
    let done_marker = work_dir.join("download_done.ok");
    let state_path = work_dir.join("range_state.json");

    if done_marker.exists() {
        if let Ok(meta) = tokio::fs::metadata(&out_path).await {
            if meta.len() > 0 {
                return Ok((out_path, meta.len()));
            }
        }
        let _ = tokio::fs::remove_file(&done_marker).await;
    }

    let client = build_high_throughput_media_client(
        url,
        user_agent,
        resolved_proxy.effective_proxy.as_deref(),
        None,
    )?;

    // 发送轻量 `GET Range: bytes=0-0` 探测：兼容拒绝 HEAD 的签名 CDN；
    // 若图片/签名 CDN 拒绝 Range 探测（如 416/400/403/405/501），自动降级为无 Range 头的标准全量 GET。
    let mut probe_req = client
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0");
    if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
        probe_req = probe_req.header(reqwest::header::REFERER, r);
    }
    if let Some(ck) = cookie_header.filter(|s| !s.trim().is_empty()) {
        probe_req = probe_req.header(reqwest::header::COOKIE, ck);
    }

    let mut probe_resp = probe_req
        .send()
        .await
        .map_err(|e| format!("连接视频媒体流失败: {e}"))?;

    if !probe_resp.status().is_success() {
        let probe_status = probe_resp.status();
        let should_retry_plain_get = matches!(
            probe_status,
            reqwest::StatusCode::RANGE_NOT_SATISFIABLE
                | reqwest::StatusCode::BAD_REQUEST
                | reqwest::StatusCode::FORBIDDEN
                | reqwest::StatusCode::METHOD_NOT_ALLOWED
                | reqwest::StatusCode::NOT_IMPLEMENTED
        );
        if should_retry_plain_get {
            let mut plain_req = client.get(url);
            if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
                plain_req = plain_req.header(reqwest::header::REFERER, r);
            }
            if let Some(ck) = cookie_header.filter(|s| !s.trim().is_empty()) {
                plain_req = plain_req.header(reqwest::header::COOKIE, ck);
            }
            probe_resp = plain_req
                .send()
                .await
                .map_err(|e| format!("连接视频媒体流失败: {e}"))?;
        }
    }

    let status = probe_resp.status();
    if !status.is_success() {
        return Err(format!("视频媒体源返回 HTTP {status}"));
    }
    let resolved_url = probe_resp.url().to_string();

    let range_total = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        probe_resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total)
    } else {
        None
    };

    const RANGE_CHUNK_BYTES: u64 = RANGE_DOWNLOAD_CHUNK_BYTES; // 4 MB 并发切片
    const RANGE_CONCURRENCY: usize = RANGE_DOWNLOAD_CONCURRENCY; // 12 路独立 HTTP/1.1 并发连接

    let mut probe_resp_opt = Some(probe_resp);
    let mut range_fallback_needed = false;
    if let Some(total_size) = range_total.filter(|&sz| sz > RANGE_CHUNK_BYTES) {
        if let Some(resp) = probe_resp_opt.take() {
            let _ = resp.bytes().await;
        }
        let num_chunks = total_size.div_ceil(RANGE_CHUNK_BYTES) as usize;

        let mut done_chunks: HashSet<usize> = HashSet::new();
        if let Ok(raw) = tokio::fs::read(&state_path).await {
            if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                if val.get("total_size").and_then(|v| v.as_u64()) == Some(total_size)
                    && out_path.exists()
                {
                    if let Some(arr) = val.get("done_chunks").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(idx) = item.as_u64() {
                                let i = idx as usize;
                                if i < num_chunks {
                                    done_chunks.insert(i);
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut file = if !done_chunks.is_empty() && out_path.exists() {
            tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&out_path)
                .await
                .map_err(|e| format!("打开 Range 断点文件失败: {e}"))?
        } else {
            done_chunks.clear();
            let f = tokio::fs::File::create(&out_path)
                .await
                .map_err(|e| format!("创建并发下载临时文件失败: {e}"))?;
            f.set_len(total_size)
                .await
                .map_err(|e| format!("预分配临时文件空间失败: {e}"))?;
            f
        };

        let chunk_byte_len = |idx: usize| -> (u64, u64) {
            let start = (idx as u64) * RANGE_CHUNK_BYTES;
            let end = (start + RANGE_CHUNK_BYTES - 1).min(total_size - 1);
            (start, end)
        };

        let mut downloaded_bytes: u64 = done_chunks
            .iter()
            .map(|&i| {
                let (s, e) = chunk_byte_len(i);
                e - s + 1
            })
            .sum();

        engine
            .update_external_progress(
                task_id,
                Some(total_size),
                Some(downloaded_bytes),
                Some(0),
                Some(TransferTaskState::Transferring),
                Some(0),
                Some(1),
                None,
                None,
                true,
            )
            .await;

        let pending_indices: Vec<usize> =
            (0..num_chunks).filter(|i| !done_chunks.contains(i)).collect();
        let mut pending_iter = pending_indices.into_iter();
        let mut in_flight = FuturesUnordered::new();
        let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();

        for _ in 0..RANGE_CONCURRENCY {
            if let Some(idx) = pending_iter.next() {
                let (start, end) = chunk_byte_len(idx);
                in_flight.push(download_range_chunk_with_retry(
                    idx,
                    start,
                    end,
                    client.clone(),
                    resolved_url.clone(),
                    referer.map(|s| s.to_string()),
                    cookie_header.map(|s| s.to_string()),
                ));
            }
        }

        let mut range_failed = false;
        while let Some(res) = in_flight.next().await {
            if let Err(ctrl_err) = engine.check_external_ctrl(task_id, ctrl_rx).await {
                let _ = file.flush().await;
                let mut sorted_done: Vec<usize> = done_chunks.iter().copied().collect();
                sorted_done.sort_unstable();
                let doc = json!({
                    "total_size": total_size,
                    "done_chunks": sorted_done,
                });
                let _ = tokio::fs::write(&state_path, doc.to_string()).await;
                return Err(ctrl_err);
            }

            let Ok((idx, start, data)) = res else {
                range_failed = true;
                break;
            };
            file.seek(SeekFrom::Start(start))
                .await
                .map_err(|e| format!("定位切片写入偏移失败: {e}"))?;
            file.write_all(&data)
                .await
                .map_err(|e| format!("写入并发下载切片失败: {e}"))?;

            done_chunks.insert(idx);
            let n_len = data.len() as u64;
            downloaded_bytes += n_len;
            let bps = speed_meter.record_and_compute(n_len);

            if done_chunks.len() % 4 == 0 {
                let mut sorted_done: Vec<usize> = done_chunks.iter().copied().collect();
                sorted_done.sort_unstable();
                let doc = json!({
                    "total_size": total_size,
                    "done_chunks": sorted_done,
                });
                let _ = tokio::fs::write(&state_path, doc.to_string()).await;
            }

            if let Some(next_idx) = pending_iter.next() {
                let (ns, ne) = chunk_byte_len(next_idx);
                in_flight.push(download_range_chunk_with_retry(
                    next_idx,
                    ns,
                    ne,
                    client.clone(),
                    resolved_url.clone(),
                    referer.map(|s| s.to_string()),
                    cookie_header.map(|s| s.to_string()),
                ));
            }

            engine
                .update_external_progress(
                    task_id,
                    Some(total_size),
                    Some(downloaded_bytes),
                    Some(bps),
                    Some(TransferTaskState::Transferring),
                    Some(0),
                    Some(1),
                    None,
                    None,
                    false,
                )
                .await;
        }

        if !range_failed {
            file.flush().await.ok();
            drop(file);
            let _ = tokio::fs::write(&done_marker, b"ok").await;
            let _ = tokio::fs::remove_file(&state_path).await;
            return Ok((out_path, total_size));
        }

        drop(file);
        let _ = tokio::fs::remove_file(&state_path).await;
        let _ = tokio::fs::remove_file(&out_path).await;
        range_fallback_needed = true;
    }

    // 小文件（<=4MB）、不支持 HTTP 206 Range 或并发分块回退流：重新发起单连接全量 GET（优先原始 url 兼容短签 CDN）
    let full_resp = if range_fallback_needed || status == reqwest::StatusCode::PARTIAL_CONTENT {
        if let Some(resp) = probe_resp_opt.take() {
            let _ = resp.bytes().await;
        }
        let target_full_url = if range_fallback_needed { url } else { resolved_url.as_str() };
        let mut req = client.get(target_full_url);
        if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::REFERER, r);
        }
        if let Some(ck) = cookie_header.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::COOKIE, ck);
        }
        let r = req
            .send()
            .await
            .map_err(|e| format!("拉取媒体完整流失败: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("视频媒体源返回 HTTP {}", r.status()));
        }
        r
    } else {
        probe_resp_opt.expect("probe_resp must remain available on 200 OK stream")
    };

    let known_len = full_resp.content_length();
    let mut f = tokio::fs::File::create(&out_path)
        .await
        .map_err(|e| format!("创建临时缓冲文件失败: {e}"))?;
    let mut stream = full_resp.bytes_stream();
    let mut dl_bytes = 0u64;
    let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();

    loop {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        let next_opt = tokio::time::timeout(Duration::from_secs(45), stream.next())
            .await
            .map_err(|_| "视频流连续 45 秒无响应（网络切换或连接半开），请重试".to_string())?;
        let Some(chunk) = next_opt else {
            break;
        };
        let data = chunk.map_err(|e| format!("读取视频数据流中断: {e}"))?;
        f.write_all(&data)
            .await
            .map_err(|e| format!("写入临时缓冲失败: {e}"))?;
        let len = data.len() as u64;
        dl_bytes += len;
        let bps = speed_meter.record_and_compute(len);
        engine
            .update_external_progress(
                task_id,
                known_len,
                Some(dl_bytes),
                Some(bps),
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
    let _ = tokio::fs::write(&done_marker, b"ok").await;
    Ok((out_path, dl_bytes))
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_part) = header_val.trim().rsplit_once('/')?;
    let trimmed = total_part.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

async fn download_range_chunk_with_retry(
    idx: usize,
    start: u64,
    end: u64,
    client: reqwest::Client,
    url: String,
    referer: Option<String>,
    cookie_header: Option<String>,
) -> Result<(usize, u64, Bytes), String> {
    let expected_len = (end - start + 1) as usize;
    let range_hdr = format!("bytes={start}-{end}");
    let mut last_err = String::new();

    for attempt in 0..3 {
        let mut req = client
            .get(&url)
            .header(reqwest::header::RANGE, &range_hdr)
            .timeout(Duration::from_secs(38));
        if let Some(ref r) = referer {
            req = req.header(reqwest::header::REFERER, r);
        }
        if let Some(ref ck) = cookie_header {
            req = req.header(reqwest::header::COOKIE, ck);
        }

        match req.send().await {
            Ok(resp) if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                match resp.bytes().await {
                    Ok(b) if b.len() == expected_len => return Ok((idx, start, b)),
                    Ok(b) => {
                        last_err = format!(
                            "Range 切片长度不完整 (got {} != expected {})",
                            b.len(),
                            expected_len
                        );
                    }
                    Err(e) => last_err = e.to_string(),
                }
            }
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = e.to_string(),
        }

        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(250 * (attempt + 1) as u64)).await;
        }
    }

    Err(format!("并发下载视频分块 #{idx} 失败: {last_err}"))
}

/// PC-BUG-012：拉取 HLS 索引（必要时先从主播放列表挑选子流）并解析分片清单，再按已缓存的 YouTube n 解算结果做安全改写。
/// 返回解析结果与「每个分片是否发生过 n 改写」标记，供分片失败时输出脱敏诊断。
pub(crate) async fn fetch_hls_media_plan(
    client: &reqwest::Client,
    initial_m3u8_url: &str,
    referer: &str,
    cookie_header: Option<&str>,
    variant_height: u32,
) -> Result<(ParsedHlsMediaPlaylist, Vec<bool>), String> {
    let fetch_text = |u: String| {
        let c = client.clone();
        let ref_h = referer.to_string();
        let ck_opt = cookie_header.map(|s| s.to_string());
        async move {
            let mut req = c.get(&u).header(reqwest::header::REFERER, ref_h);
            if let Some(ck) = ck_opt {
                req = req.header(reqwest::header::COOKIE, ck);
            }
            let r = req
                .send()
                .await
                .map_err(|e| format!("拉取 HLS 索引失败: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("HLS 索引返回 HTTP {}", r.status()));
            }
            r.text().await.map_err(|e| format!("读取 HLS 索引失败: {e}"))
        }
    };

    let first_txt = fetch_text(initial_m3u8_url.to_string()).await?;
    let (media_m3u8_url, media_txt) = if first_txt.contains("#EXT-X-STREAM-INF:") {
        let mut sub_vars = parse_hls_master_variants(&first_txt, initial_m3u8_url, false);
        sub_vars.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
        let chosen_u = sub_vars
            .iter()
            .find(|(h, _)| *h <= variant_height + 60)
            .or_else(|| sub_vars.first())
            .map(|(_, u)| u.clone())
            .ok_or_else(|| "HLS 主播放列表中无有效子流".to_string())?;
        let sub_txt = fetch_text(chosen_u.clone()).await?;
        (chosen_u, sub_txt)
    } else {
        (initial_m3u8_url.to_string(), first_txt)
    };

    let mut parsed = parse_hls_media_playlist(&media_txt, &media_m3u8_url)?;
    if parsed.segments.is_empty() {
        return Err("HLS 分片列表为空".to_string());
    }
    let mut n_rewritten = Vec::with_capacity(parsed.segments.len());
    for seg_u in &mut parsed.segments {
        let rewritten = apply_cached_youtube_n_rewrite(seg_u);
        n_rewritten.push(rewritten != *seg_u);
        *seg_u = rewritten;
    }
    Ok((parsed, n_rewritten))
}

/// PC-BUG-012：分片失败的脱敏诊断（只报序号与 n 改写状态，绝不输出 URL、签名或 Token 原文）。
pub(crate) fn describe_hls_segment_failure(
    idx: usize,
    total: usize,
    url: &str,
    n_rewritten: bool,
) -> String {
    let n_state = if extract_youtube_n_param(url).is_none() {
        "分片 URL 不含 n 挑战参数"
    } else if n_rewritten {
        "分片 n 参数已按解算缓存改写"
    } else {
        "分片 n 参数沿用子流清单原值、未改写"
    };
    format!("第 {}/{} 个分片，{n_state}", idx + 1, total)
}

pub(crate) async fn download_indexed_segment(
    idx: usize,
    total: usize,
    client: reqwest::Client,
    url: String,
    referer: String,
    cookie_header: Option<String>,
    n_rewritten: bool,
) -> Result<(usize, Bytes), String> {
    let b = download_segment_with_retry(&client, &url, &referer, cookie_header.as_deref())
        .await
        .map_err(|e| {
            format!(
                "{e}（{}）",
                describe_hls_segment_failure(idx, total, &url, n_rewritten)
            )
        })?;
    Ok((idx, b))
}

async fn download_segment_with_retry(
    client: &reqwest::Client,
    url: &str,
    referer: &str,
    cookie_header: Option<&str>,
) -> Result<Bytes, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        let mut req = client.get(url).header(reqwest::header::REFERER, referer);
        if let Some(ck) = cookie_header.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::COOKIE, ck);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) => return Ok(b),
                Err(e) => last_err = e.to_string(),
            },
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = e.to_string(),
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(250 * (attempt + 1) as u64)).await;
        }
    }
    Err(format!("下载 HLS 视频分片失败: {last_err}"))
}

async fn fetch_bilibili_fresh_durl(
    bvid: &str,
    cid: u64,
    qn: u32,
    cookie_header: Option<&str>,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(DESKTOP_CHROME_UA)
        .build()
        .map_err(|e| e.to_string())?;

    let api = format!(
        "https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&qn={qn}&fnval=1&high_quality=1&platform=html5"
    );
    let mut req = client
        .get(&api)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/");
    if let Some(ck) = cookie_header {
        req = req.header(reqwest::header::COOKIE, ck);
    }
    let val: Value = req
        .send()
        .await
        .map_err(|e| format!("获取 B站直链失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析 B站直链失败: {e}"))?;

    let base_url = val
        .pointer("/data/durl/0/url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "B站未返回有效 MP4 地址".to_string())?;
    let mut backups = Vec::new();
    if let Some(arr) = val
        .pointer("/data/durl/0/backup_url")
        .and_then(|v| v.as_array())
    {
        for b in arr {
            if let Some(u) = b.as_str() {
                backups.push(u.to_string());
            }
        }
    }

    Ok(bili_pick_best_cdn_url(base_url, &backups))
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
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
    use aes::cipher::BlockEncrypt;

    #[test]
    fn test_pornhub_flashvars_extraction() {
        let mock_html = r#"
            <html><head><meta property="og:title" content="Sample Title"></head>
            <body>
            <script type="text/javascript">
                var flashvars_987654321 = {"video_title":"Test Clip {HD}","video_duration":"618","image_url":"https:\/\/ci.phncdn.com\/thumb.jpg","mediaDefinitions":[{"defaultQuality":true,"format":"hls","videoUrl":"https:\/\/ev-h.phncdn.com\/hls\/1080P.m3u8","quality":"1080"},{"format":"mp4","videoUrl":"https:\/\/cn.pornhub.com\/video\/get_media?s=abc","quality":[1080,720],"remote":true}]};
                var playerObjList = {};
            </script></body></html>
        "#;
        let fv = parse_pornhub_flashvars_html(mock_html).expect("应成功提取 flashvars JSON");
        assert_eq!(
            fv.get("video_title").and_then(|v| v.as_str()),
            Some("Test Clip {HD}")
        );
        let defs = fv
            .get("mediaDefinitions")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(defs.len(), 2);
    }

    #[test]
    fn ingest_regression_images_and_video_are_distinct() {
        assert!(douyin_gallery_page("https://www.douyin.com/note/1000000000000000"));
        assert!(douyin_gallery_page("https://www.iesdouyin.com/share/slides/1000000000000000/"));
        assert!(!douyin_gallery_page("https://www.douyin.com/video/1000000000000000?ref=/note/"));
        let item = serde_json::json!({
            "desc": "test", "video": {"play_addr": {}},
            "image_post_info": {"images": [
                {"url_list": ["", "https://cdn.example/a.jpg"]},
                {"urlList": ["https://cdn.example/b.webp?x=1"]}
            ]}
        });
        let variants = douyin_image_variants(douyin_images(find_douyin_aweme_node(&item).unwrap()).unwrap()).unwrap();
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[1].ext, "webp");
        let media = CachedNativeMedia {
            clean_url: String::new(), title: String::new(), uploader: String::new(),
            extractor: "Douyin".into(), duration_secs: None, thumbnail_url: String::new(),
            is_overseas: false, variants, item_meta: HashMap::new(), caption_source: None, cached_at: Instant::now(),
        };
        assert_eq!(select_variant_for_spec(&media, VideoIngestSpec::Image, "image_2").unwrap().id, "image_2");
        assert!(select_variant_for_spec(&media, VideoIngestSpec::Image, "image_3").is_err());
        assert!(select_variant_for_spec(&media, VideoIngestSpec::HdVideoMp4, "best").is_err());
        assert!(douyin_image_variants(&[serde_json::json!({"url_list":["file:///bad"]})]).is_err());
        assert_eq!(image_extension(b"RIFF1234WEBP"), Some("webp"));
        assert_eq!(image_extension(b"0000ftypisom"), None);
        assert_eq!(image_extension(b"<html>error"), None);
        assert!(douyin_images(&serde_json::json!({"images":[],"video":{}})).is_none());
    }

    #[test]
    fn test_pc_bug_032_douyin_multimodal_photo_and_video_selection() {
        // 典型抖音多模态作品：第 1 项是照片，第 2 项是混排视频 (clip_type=3)，第 3 项是实况图 (clip_type=2)
        let multimodal_item = serde_json::json!({
            "aweme_id": "7499999999999999999",
            "aweme_type": 68,
            "desc": "旅行混排日记",
            "author": { "nickname": "测试作者" },
            "images": [
                {
                    "clip_type": 1,
                    "url_list": ["https://cdn.example/photo1.jpg"]
                },
                {
                    "clip_type": 3,
                    "url_list": ["https://cdn.example/video2_cover.webp"],
                    "video": {
                        "width": 1080,
                        "height": 1920,
                        "duration": 12500,
                        "play_addr": {
                            "url_list": ["https://cdn.example/playwm/clip2.mp4"],
                            "data_size": 4500000
                        }
                    }
                },
                {
                    "clip_type": 2,
                    "url_list": ["https://cdn.example/live3.webp"],
                    "video": {
                        "width": 720,
                        "height": 1280,
                        "duration": 2400,
                        "play_addr": {
                            "url_list": ["https://cdn.example/playwm/live3.mp4"],
                            "data_size": 880000
                        }
                    }
                }
            ]
        });

        let media = build_douyin_multimodal_media_from_item(
            "7499999999999999999",
            &multimodal_item,
            None,
        )
        .expect("should parse multimodal douyin item");

        let inspect = build_video_inspect_result(
            "https://www.douyin.com/video/7499999999999999999",
            media.clone(),
            String::new(),
            crate::video_ingest::MediaToolchainStatus {
                platform: "windows".into(),
                bin_dir: String::new(),
                ytdlp_ready: true,
                ytdlp_path: None,
                ffmpeg_ready: true,
                ffmpeg_path: None,
                js_runtime: None,
                direct_stream_supported: true,
            },
        );

        // 应包含：第 1 项照片、第 2 项视频（去水印直链，不误产封面照片）、第 3 项实况视频 + 第 3 项实况照片
        let ids: Vec<&str> = inspect.qualities.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids, vec!["image_1", "slide_video_2", "slide_video_3", "image_3"]);
        assert_eq!(inspect.qualities[0].media_kind.as_deref(), Some("image"));
        assert_eq!(inspect.qualities[1].media_kind.as_deref(), Some("video"));
        assert_eq!(inspect.qualities[1].duration_secs, Some(12.5));
        assert_eq!(inspect.qualities[1].thumbnail.as_deref(), Some("https://cdn.example/video2_cover.webp"));
        assert_eq!(inspect.qualities[2].media_kind.as_deref(), Some("video"));
        assert_eq!(inspect.qualities[3].media_kind.as_deref(), Some("image"));

        // 校验可分别按图片和视频精准选择对应变体，且视频直链已清洗 /playwm/ -> /play/
        let v1 = select_variant_for_spec(&media, VideoIngestSpec::Image, "image_1").unwrap();
        assert_eq!(v1.id, "image_1");
        let v2 = select_variant_for_spec(&media, VideoIngestSpec::HdVideoMp4, "slide_video_2").unwrap();
        assert_eq!(v2.id, "slide_video_2");
        assert_eq!(v2.ext, "mp4");
        match v2.source {
            NativeStreamSource::DirectHttp { ref url, .. } => {
                assert_eq!(url, "https://cdn.example/play/clip2.mp4");
            }
            _ => panic!("expected DirectHttp"),
        }
        assert!(select_variant_for_spec(&media, VideoIngestSpec::Image, "slide_video_2").is_err());
        assert!(select_variant_for_spec(&media, VideoIngestSpec::HdVideoMp4, "image_1").is_err());

        // 若视频项不含静态图仅含 play_addr.uri，也必须能构造无水印视频直链而非报错
        let video_only_slide = serde_json::json!({
            "aweme_type": 150,
            "images": [
                {"url_list": ["https://cdn.example/p1.jpg"]},
                {"clip_type": 3, "video": {"width": 1080, "height": 1920, "play_addr": {"uri": "v0200fg10000demo"}}}
            ]
        });
        let m2 = build_douyin_multimodal_media_from_item("1234567890123456", &video_only_slide, None).unwrap();
        let sv = select_variant_for_spec(&m2, VideoIngestSpec::HdVideoMp4, "slide_video_2").unwrap();
        match sv.source {
            NativeStreamSource::DirectHttp { ref url, .. } => {
                assert!(url.contains("aweme.snssdk.com/aweme/v1/play/?video_id=v0200fg10000demo"));
            }
            _ => panic!("expected snssdk play url"),
        }
    }

    #[test]
    fn ingest_regression_utf8_limits() {
        use crate::video_ingest::media_file_name;
        let long = "雪山🌄日出".repeat(90);
        for suffix in [".mp4", "_002.webp", ".m4a", ".mp3"] {
            let name = media_file_name(&long, suffix);
            assert!(name.len() <= 180 && name.ends_with(suffix));
            assert_ne!(name, media_file_name(&format!("{long}x"), suffix));
            assert_eq!(media_file_name(&name, suffix), name);
        }
        assert_eq!(media_file_name("片段.MP4", ".mp4"), "片段.mp4");
        assert_eq!(media_file_name("片段", "_001.jpg"), "片段_001.jpg");
    }

    #[test]
    fn test_douyin_clean_url_and_id_extraction() {
        assert_eq!(
            extract_douyin_aweme_id("https://www.douyin.com/video/7435678901234567890"),
            Some("7435678901234567890".to_string())
        );
        assert_eq!(
            extract_douyin_aweme_id("https://www.douyin.com/jingxuan?modal_id=7435678901234567890"),
            Some("7435678901234567890".to_string())
        );
        let dirty = "https:\\u002F\\u002Faweme.snssdk.com\\u002Faweme\\u002Fv1\\u002Fplaywm\\u002F?video_id=v0200fg";
        let clean = convert_douyin_watermark_url_to_clean(dirty);
        assert_eq!(
            clean,
            "https://aweme.snssdk.com/aweme/v1/play/?video_id=v0200fg"
        );
    }

    #[test]
    fn test_hls_master_and_media_playlist_parsing() {
        let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",URI=\"a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\nsub_video_only.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720\nhls_720p_muxed.m3u8\n";
        let muxed_only =
            parse_hls_master_variants(master, "https://cdn.example.com/dir/master.m3u8", true);
        assert_eq!(muxed_only.len(), 1);
        assert_eq!(muxed_only[0].0, 720);
        assert_eq!(
            muxed_only[0].1,
            "https://cdn.example.com/dir/hls_720p_muxed.m3u8"
        );

        let media = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000001\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n";
        let parsed =
            parse_hls_media_playlist(media, "https://cdn.example.com/dir/hls_720p_muxed.m3u8")
                .unwrap();
        assert_eq!(
            parsed.init_map_url.as_deref(),
            Some("https://cdn.example.com/dir/init.mp4")
        );
        assert_eq!(parsed.segments.len(), 2);
        assert_eq!(parsed.segments[0], "https://cdn.example.com/dir/seg0.ts");
        assert_eq!(parsed.segment_durations_us, [Some(4_000_000), Some(4_000_000)]);
        assert!(parsed.encryption.is_some());
    }

    #[test]
    fn test_aes128_cbc_pkcs7_roundtrip() {
        let key = [0x11u8; 16];
        let iv = [0x22u8; 16];
        let plaintext = b"CloudGlass Native HLS Segment Payload!"; // 38 bytes -> pad 10 bytes of 0x0A -> 48 bytes
        let pad_len = 16 - (plaintext.len() % 16);
        let mut buf = plaintext.to_vec();
        buf.extend(std::iter::repeat_n(pad_len as u8, pad_len));

        let cipher = Aes128::new_from_slice(&key).unwrap();
        let mut prev = iv;
        for chunk in buf.chunks_exact_mut(16) {
            for i in 0..16 {
                chunk[i] ^= prev[i];
            }
            let block = aes::cipher::generic_array::GenericArray::from_mut_slice(chunk);
            cipher.encrypt_block(block);
            prev.copy_from_slice(chunk);
        }

        let decrypted = decrypt_aes128_cbc_pkcs7(&buf, &key, &iv).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_kuaishou_twitter_and_bili_pcdn_helpers() {
        assert_eq!(
            extract_kuaishou_photo_id("https://www.kuaishou.com/short-video/3x8abcDEF123"),
            Some("3x8abcDEF123".to_string())
        );
        assert_eq!(
            extract_kuaishou_photo_id("https://m.gifshow.com/fw/photo/3xyz999?foo=1"),
            Some("3xyz999".to_string())
        );
        assert_eq!(
            extract_twitter_status_id("https://x.com/elonmusk/status/1845678901234567890?s=20"),
            Some("1845678901234567890".to_string())
        );

        let pcdn = "https://xy123x45x67x89xy.mcdn.bilivideo.cn:4483/v1/abc.m4s";
        let mirror = "https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/abc.m4s";
        assert!(bili_is_pcdn_url(pcdn));
        assert!(!bili_is_pcdn_url(mirror));
        assert_eq!(
            bili_pick_best_cdn_url(pcdn, &[mirror.to_string()]),
            mirror
        );
    }

    #[test]
    fn test_probe_mp4_header_horizontal_and_rotated() {
        // 构造标准 ISO-BMFF tkhd (92B) + stsd(avc1) 字节流：1920x1080 旋转 90° -> 输出互换为 1080x1920 + H.264
        let mut buf = Vec::new();
        let tkhd_size: u32 = 92;
        buf.extend_from_slice(&tkhd_size.to_be_bytes());
        buf.extend_from_slice(b"tkhd");
        let mut body = vec![0u8; 84];
        // body[0..4]=version/flags, body[4..24]=times/id/dur, body[24..40]=reserved/layer/vol
        // matrix 位于 body[40..76]: a=0, b=65536 (1.0 in 16.16), u=0, c=-65536, d=0
        body[40..44].copy_from_slice(&0i32.to_be_bytes()); // a
        body[44..48].copy_from_slice(&65536i32.to_be_bytes()); // b
        body[52..56].copy_from_slice(&(-65536i32).to_be_bytes()); // c
        body[56..60].copy_from_slice(&0i32.to_be_bytes()); // d
        // width / height 为末尾 8 字节 (16.16 定点数)
        body[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        body[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        buf.extend_from_slice(&body);
        // 附加标准 stsd box (size + "stsd" + version/flags(4) + count(4) + entry_size(4) + "avc1")
        buf.extend_from_slice(&24u32.to_be_bytes());
        buf.extend_from_slice(b"stsd");
        buf.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(b"avc1");

        let (w, h, codec) = probe_mp4_header(&buf);
        assert_eq!((w, h, codec), (Some(1080), Some(1920), Some("H.264")));
    }

    #[test]
    fn test_webpage_sniff_and_main_domain() {
        assert!(same_main_domain(
            "https://player.video.sina.com.cn/embed/1",
            "https://news.sina.com.cn/a/b"
        ));
        assert!(!same_main_domain(
            "https://ads.other.com.cn/embed",
            "https://news.sina.com.cn/a/b"
        ));

        let html = r#"
            <script>
            var cfg = {
              "video_h265": {"url": "https:\/\/cdn.demo.org\/stream\/main.m3u8?k=1", "type": "hls"},
              "promo": {"url": "https://cdn.demo.org/ads/preroll.mp4", "type": "mp4"}
            };
            </script>
            <video src="/media/clip.mp4"></video>
        "#;
        let cands = sniff_candidates_in_html(html, "https://www.demo.org/watch/42");
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].url, "https://cdn.demo.org/stream/main.m3u8?k=1");
        assert_eq!(cands[0].kind, "hls");
        assert_eq!(cands[0].codec_hint, "H.265");
        assert_eq!(cands[1].url, "https://www.demo.org/media/clip.mp4");
        assert_eq!(cands[1].kind, "file");
    }

    #[test]
    fn test_mobile_quality_bucket_labels_are_concise() {
        assert_eq!(quality_bucket_and_label(2160), (2160, "4K"));
        assert_eq!(quality_bucket_and_label(1440), (1440, "2K"));
        assert_eq!(quality_bucket_and_label(1080), (1080, "1080P"));
        assert_eq!(quality_bucket_and_label(720), (720, "720P"));
        assert_eq!(quality_bucket_and_label(480), (480, "480P"));
        assert_eq!(quality_bucket_and_label(360), (360, "360P"));
    }

    #[test]
    fn test_pc_bug_028_extract_telegram_embed_video() {
        let html = r#"
            <div class="tgme_widget_message_video_wrap">
              <i class="tgme_widget_message_video_thumb" style="background-image:url('https://cdn4.telesco.pe/file/poster.jpg')"></i>
              <video src="https://cdn4.telesco.pe/file/demo_clip.mp4?token=abc&amp;v=1" playsinline></video>
            </div>
            <div class="tgme_widget_message_text js-message_text">PureCloud <b>Telegram</b> 测试视频</div>
        "#;
        let (video_url, title, thumb) =
            extract_telegram_embed_video(html).expect("should extract telegram video");
        assert_eq!(video_url, "https://cdn4.telesco.pe/file/demo_clip.mp4?token=abc&v=1");
        assert_eq!(title.as_deref(), Some("PureCloud Telegram 测试视频"));
        assert_eq!(thumb.as_deref(), Some("https://cdn4.telesco.pe/file/poster.jpg"));
    }

    #[test]
    fn test_pc_bug_029_high_throughput_media_download_tuning() {
        assert!(HLS_DOWNLOAD_CONCURRENCY >= 16);
        assert!(RANGE_DOWNLOAD_CONCURRENCY >= 12);
        assert!(RANGE_DOWNLOAD_CHUNK_BYTES >= 4 * 1024 * 1024);
        assert!(MEDIA_DOWNLOAD_POOL_IDLE_PER_HOST >= 32);

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut req_buf = [0u8; 1024];
                let n = sock.read(&mut req_buf).await.expect("read req");
                let req_str = String::from_utf8_lossy(&req_buf[..n]).to_string();
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nPONG";
                sock.write_all(resp.as_bytes()).await.expect("write resp");
                req_str
            });

            let url = format!("http://{addr}/chunk.ts");
            let client = build_high_throughput_media_client(
                &url,
                DESKTOP_CHROME_UA,
                None,
                Some(Duration::from_secs(5)),
            )
            .expect("build http1 media client");
            let body = client
                .get(&url)
                .send()
                .await
                .expect("send request")
                .text()
                .await
                .expect("read body");
            let raw_req = server.await.expect("server join");
            assert_eq!(body, "PONG");
            assert!(
                raw_req.starts_with("GET /chunk.ts HTTP/1.1"),
                "必须强制使用 HTTP/1.1 协议发送媒体分片请求，实际: {raw_req}"
            );
        });
    }

    #[test]
    fn test_pc_bug_033_douyin_multimodal_variants_and_xiaohongshu_mixed() {
        // 1. 抖音：支持 bitRateList[].playAddr[].src、字符串 clipType="5"、clip_type=4、heic降权优先jpg与扩展名魔数
        let camel_item = json!({
            "aweme_id": "7511111111111111111",
            "aweme_type": 68,
            "desc": "实况与混排视频测试",
            "author": { "nickname": "作者A" },
            "images": [
                {
                    "clipType": "1",
                    "url_list": ["https://p3-sign.douyinpic.com/a.heic", "https://p3-sign.douyinpic.com/a.jpg"]
                },
                {
                    "clipType": "5",
                    "url_list": ["https://p3-sign.douyinpic.com/live2.webp"],
                    "video": {
                        "width": 1080,
                        "height": 1920,
                        "duration": 2200,
                        "bitRateList": [
                            { "playAddr": [{ "src": "https://v26-web.douyinvod.com/live2.mp4" }] }
                        ]
                    }
                },
                {
                    "clip_type": 4,
                    "url_list": ["https://p3-sign.douyinpic.com/v3_cover.jpg"],
                    "video": {
                        "width": 1080,
                        "height": 1920,
                        "duration": 9500,
                        "play_addr": { "url_list": ["https://v26-web.douyinvod.com/v3.mp4"] }
                    }
                }
            ]
        });
        let m1 = build_douyin_multimodal_media_from_item("7511111111111111111", &camel_item, None)
            .expect("should parse bitRateList + clipType 5 + clip_type 4");
        let ids1: Vec<&str> = m1.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids1, vec!["image_1", "slide_video_2", "image_2", "slide_video_3"]);
        // 第一张图应优先选择通用 jpg 而非排首位的 heic
        assert!(matches!(
            &m1.variants[0].source,
            NativeStreamSource::DirectHttp { url, .. } if url.ends_with("/a.jpg")
        ));
        assert!(matches!(
            &m1.variants[1].source,
            NativeStreamSource::DirectHttp { url, .. } if url.ends_with("/live2.mp4")
        ));
        assert_eq!(image_extension(b"\x00\x00\x00\x18ftyphevc"), Some("heic"));
        assert_eq!(image_extension(b"\x00\x00\x00\x18ftypmsf1"), Some("heif"));

        // 2. 抖音：aweme_type=68 携带静态图片 + 顶层真实独立视频（非 mp3 BGM）
        let top_vid_mixed = json!({
            "aweme_id": "7522222222222222222",
            "aweme_type": 68,
            "desc": "照片加顶层视频",
            "images": [
                { "url_list": ["https://p3-sign.douyinpic.com/only_photo.jpg"] }
            ],
            "video": {
                "width": 1080,
                "height": 1920,
                "duration": 15000,
                "play_addr": { "url_list": ["https://v26-web.douyinvod.com/top_clip.mp4"] }
            }
        });
        let m2 = build_douyin_multimodal_media_from_item("7522222222222222222", &top_vid_mixed, None)
            .expect("should expose top-level real video alongside images");
        let ids2: Vec<&str> = m2.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids2, vec!["image_1", "slide_video_2"]);

        // 3. 抖音：纯图集 aweme_type=68 的顶层 video.play_addr 为 mp3 背景乐时，不得误产视频项
        let pure_photos_with_bgm = json!({
            "aweme_id": "7533333333333333333",
            "aweme_type": 68,
            "images": [
                { "url_list": ["https://p3-sign.douyinpic.com/p1.jpg"] }
            ],
            "video": {
                "width": 720,
                "height": 1280,
                "duration": 15000,
                "play_addr": { "url_list": ["https://sf16.douyincdn.com/bgm.mp3"] }
            }
        });
        let m3 = build_douyin_multimodal_media_from_item("7533333333333333333", &pure_photos_with_bgm, None)
            .expect("pure photo with mp3 bgm");
        assert_eq!(
            m3.variants.iter().filter(|v| !v.is_audio_only).map(|v| v.id.as_str()).collect::<Vec<_>>(),
            vec!["image_1"]
        );

        // 4. 小红书：图片 + 实况图 + 顶层视频混排
        let xhs_mixed_note = json!({
            "title": "小红书混排笔记",
            "type": "normal",
            "user": { "nickname": "小红书作者" },
            "imageList": [
                { "urlDefault": "https://sns-webpic-qc.xhscdn.com/photo1.jpg", "livePhoto": false },
                {
                    "urlDefault": "https://sns-webpic-qc.xhscdn.com/live2.jpg",
                    "livePhoto": true,
                    "stream": {
                        "h264": [{ "masterUrl": "https://sns-video-bd.xhscdn.com/live2.mp4", "width": 1080, "height": 1440 }]
                    }
                }
            ]
        });
        let xhs = build_xiaohongshu_media_from_note(
            "https://www.xiaohongshu.com/explore/abc",
            &xhs_mixed_note,
            "fallback",
            "",
            MOBILE_ANDROID_UA,
            None,
            Vec::new(),
        )
        .expect("xhs mixed note should parse");
        let xhs_ids: Vec<&str> = xhs.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(xhs_ids, vec!["image_1", "slide_video_2", "image_2"]);
        assert_eq!(
            select_variant_for_spec(&xhs, VideoIngestSpec::Image, "image_1").unwrap().id,
            "image_1"
        );
        assert_eq!(
            select_variant_for_spec(&xhs, VideoIngestSpec::HdVideoMp4, "slide_video_2").unwrap().id,
            "slide_video_2"
        );
    }

    #[test]
    fn test_pc_bug_033_range_probe_416_fallback_to_plain_get() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let jpeg_payload: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0xFF, 0xD9];
            let payload_for_srv = jpeg_payload.clone();

            let server = tokio::spawn(async move {
                let mut req_log: Vec<String> = Vec::new();
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().await.expect("accept");
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.expect("read req");
                    let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                    let has_range = raw.to_ascii_lowercase().contains("\r\nrange:");
                    req_log.push(if has_range { "RANGE".into() } else { "PLAIN".into() });
                    if has_range {
                        let resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        sock.write_all(resp.as_bytes()).await.expect("write 416");
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload_for_srv.len()
                        );
                        sock.write_all(head.as_bytes()).await.expect("write 200 head");
                        sock.write_all(&payload_for_srv).await.expect("write 200 body");
                    }
                }
                req_log
            });

            let tmp = std::env::temp_dir().join(format!("pc_bug_033_dl_{}", rand::random::<u32>()));
            let _ = std::fs::create_dir_all(&tmp);
            let paths = AppPaths::with_android_app_dir(Some(tmp.clone()));
            let cfg = crate::config::CloudGlassConfig {
                proxy_mode: crate::config::ProxyMode::Direct,
                ..Default::default()
            };
            let resolved = crate::proxy::resolve_effective_proxy(&cfg);
            let ol_mgr = Arc::new(tokio::sync::Mutex::new(
                crate::openlist::OpenListManager::new(paths, cfg, resolved.clone()),
            ));
            let engine = Arc::new(crate::transfer::TransferEngine::new(ol_mgr, 2));
            let (_tx, mut ctrl_rx) = watch::channel(ControlSignal::Running);
            let url = format!("http://{addr}/photo.jpg");

            let (file_path, bytes) = download_url_multi_range_resumable(
                &engine,
                "pc033_t1",
                &resolved,
                &url,
                Some("https://www.douyin.com/"),
                IOS_SAFARI_UA,
                None,
                &tmp,
                "photo.jpg",
                &mut ctrl_rx,
            )
            .await
            .expect("should fallback from 416 Range probe to plain GET");

            let reqs = server.await.expect("server join");
            assert_eq!(reqs, vec!["RANGE".to_string(), "PLAIN".to_string()]);
            assert_eq!(bytes as usize, jpeg_payload.len());
            assert_eq!(std::fs::read(&file_path).unwrap(), jpeg_payload);
            let _ = std::fs::remove_dir_all(&tmp);
        });
    }
}
