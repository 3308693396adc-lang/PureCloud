use crate::cloud_export::sanitize_cross_cloud_name;
use crate::fs_ops::list_directory;
use crate::paths::AppPaths;
use crate::proxy::{is_domestic_direct_url, ResolvedProxy};
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferTaskState,
};
use crate::video_ingest::{
    check_media_toolchain, check_video_compliance_error_pub, fetch_thumbnail_data_uri_pub,
    has_configured_video_cookies, load_matching_cookies_for_domain, SubmitVideoIngestInput,
    VideoChapterItem, VideoIngestSpec, VideoInspectResult, VideoQualityOption, VideoSubtitleTrack,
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

#[derive(Debug, Clone)]
pub struct NativeSubtitleItem {
    pub lang: String,
    pub label: String,
    pub is_auto_cc: bool,
    pub url: String,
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
    pub chapters: Vec<VideoChapterItem>,
    pub variants: Vec<NativeStreamVariant>,
    pub subtitles: Vec<NativeSubtitleItem>,
    pub cached_at: Instant,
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
    let jar = Arc::new(Jar::default());

    if let Ok(parsed) = Url::parse(target_url_str) {
        if let Some(host) = parsed.host_str() {
            let user_cks = load_matching_cookies_for_domain(paths, host);
            for (name, val, dom) in user_cks {
                let cookie_origin = format!(
                    "https://{}/",
                    dom.trim_start_matches('.')
                );
                if let Ok(u) = Url::parse(&cookie_origin) {
                    jar.add_cookie_str(&format!("{name}={val}; Domain={dom}; Path=/"), &u);
                }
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
        (2160, "4K 超清 (2160p)")
    } else if short_edge >= 1440 {
        (1440, "2K 高清 (1440p)")
    } else if short_edge >= 1080 {
        (1080, "1080P 全高清")
    } else if short_edge >= 720 {
        (720, "720P 清晰")
    } else if short_edge >= 480 {
        (480, "480P 标清省流")
    } else {
        (360, "360P 轻量流畅")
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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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
            if k == "modal_id" || k == "aweme_id" {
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

pub fn find_douyin_aweme_node(val: &Value) -> Option<&Value> {
    match val {
        Value::Object(map) => {
            if (map.contains_key("video") || map.contains_key("images"))
                && (map.contains_key("desc") || map.contains_key("aweme_id"))
            {
                if map
                    .get("video")
                    .and_then(|v| v.get("play_addr"))
                    .is_some()
                    || map
                        .get("images")
                        .and_then(|v| v.as_array())
                        .map(|a| !a.is_empty())
                        .unwrap_or(false)
            {
                    return Some(val);
                }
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
            if let Some(res) = child.get("videoInfoRes") {
                if res.is_object() {
                    return Some(res);
                }
            }
        }
    }
    None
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
    let mut aweme_id = extract_douyin_aweme_id(clean_url);
    if aweme_id.is_none() {
        if let Ok(resp) = client
            .get(clean_url)
            .header(reqwest::header::REFERER, "https://www.douyin.com/")
            .send()
            .await
        {
            let final_u = resp.url().to_string();
            aweme_id = extract_douyin_aweme_id(&final_u);
        }
    }
    let aweme_id = aweme_id
        .ok_or_else(|| "未能从抖音链接中识别到有效作品 ID，请确认粘贴了完整的抖音分享链接".to_string())?;

    let share_url = format!("https://www.iesdouyin.com/share/video/{aweme_id}/");
    let mut matched_item: Option<Value> = None;
    let mut filter_reason: Option<String> = None;

    // 最多重试 3 次：首次请求让服务端下发 ttwid Cookie，后续请求即可稳定拿回完整 _ROUTER_DATA
    for attempt in 0..3 {
        let Ok(resp) = client
            .get(&share_url)
            .header(reqwest::header::REFERER, "https://www.douyin.com/")
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9")
            .send()
            .await
        else {
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            return Err("直连抖音分享页失败，请检查网络连接".to_string());
        };

        let Ok(html) = resp.text().await else {
            continue;
        };

        if let Some(router_json) = extract_douyin_router_json(&html) {
            if let Some(res) = find_douyin_video_info_res(&router_json) {
                if let Some(first_item) = res.pointer("/item_list/0").filter(|v| v.is_object()) {
                    matched_item = Some(first_item.clone());
                    break;
                }
                filter_reason = res
                    .pointer("/filter_list/0/detail_msg")
                    .or_else(|| res.pointer("/filter_list/0/filter_reason"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if filter_reason.is_some() {
                    break;
                }
            }
            if let Some(node) = find_douyin_aweme_node(&router_json) {
                matched_item = Some(node.clone());
                break;
            }
        }

        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(220)).await;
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

    let ck = cookie_header_from_jar(&jar, &share_url);

    // 情况 A：抖音图文/幻灯片作品（提取无水印高清原图 + 配乐音频）
    if let Some(images) = item.get("images").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
        let mut variants = Vec::new();
        let mut thumb = String::new();
        if let Some(first_img) = images.first() {
            if let Some(u) = first_img
                .pointer("/url_list")
                .and_then(|v| v.as_array())
                .and_then(|a| a.last().or_else(|| a.first()))
                .and_then(|v| v.as_str())
            {
                let clean_u = convert_douyin_watermark_url_to_clean(u);
                thumb = clean_u.clone();
                let ext = if clean_u.to_ascii_lowercase().contains(".webp") {
                    "webp"
                } else {
                    "jpg"
                };
                variants.push(NativeStreamVariant {
                    id: "image_1".to_string(),
                    label: format!("图集高清无水印原图 (共 {} 张 · 第1张)", images.len()),
                    height: 1080,
                    is_audio_only: false,
                    ext: ext.to_string(),
                    estimated_bytes: None,
                    source: NativeStreamSource::DirectHttp {
                        url: clean_u,
                        referer: "https://www.douyin.com/".to_string(),
                        user_agent: IOS_SAFARI_UA.to_string(),
                        cookie_header: ck.clone(),
                    },
                });
            }
        }
        if let Some(music_u) = item
            .pointer("/music/play_url/url_list/0")
            .or_else(|| item.pointer("/music/play_url/uri"))
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("http"))
        {
            variants.push(NativeStreamVariant {
                id: "audio_m4a".to_string(),
                label: "作品原声配乐 (MP3/M4A)".to_string(),
                height: 0,
                is_audio_only: true,
                ext: if music_u.to_ascii_lowercase().contains(".mp3") {
                    "mp3".to_string()
                } else {
                    "m4a".to_string()
                },
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: convert_douyin_watermark_url_to_clean(music_u),
                    referer: "https://www.douyin.com/".to_string(),
                    user_agent: IOS_SAFARI_UA.to_string(),
                    cookie_header: ck.clone(),
                },
            });
        }
        if !variants.is_empty() {
            return Ok(CachedNativeMedia {
                clean_url: format!("https://www.douyin.com/note/{aweme_id}"),
                title,
                uploader,
                extractor: "Douyin".to_string(),
                duration_secs: None,
                thumbnail_url: thumb,
                is_overseas: false,
                chapters: Vec::new(),
                variants,
                subtitles: Vec::new(),
                cached_at: Instant::now(),
            });
        }
    }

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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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
                                            chapters: Vec::new(),
                                            variants,
                                            subtitles: Vec::new(),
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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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
    let (client, jar) = build_session_http_client(
        clean_url,
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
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

    let mut title = extract_meta_content(&html, "og:title")
        .unwrap_or_else(|| "小红书视频".to_string())
        .replace(" - 小红书", "")
        .trim()
        .to_string();
    let mut uploader = String::new();
    let mut thumbnail_url = extract_meta_content(&html, "og:image").unwrap_or_default();
    let mut duration_secs: Option<f64> = None;
    let mut variants = Vec::new();
    let ck = cookie_header_from_jar(&jar, &final_url);

    if let Some(pos) = html.find("__INITIAL_STATE__") {
        if let Some(eq) = html[pos..].find('=').map(|o| pos + o + 1) {
            if let Some(raw_js) = extract_balanced_json(&html, eq) {
                let sanitized = raw_js
                    .replace(":undefined", ":null")
                    .replace(": undefined", ": null")
                    .replace("[undefined", "[null")
                    .replace(",undefined", ",null");
                if let Ok(root) = serde_json::from_str::<Value>(&sanitized) {
                    if let Some(note_map) = root.pointer("/note/noteDetailMap").and_then(|v| v.as_object()) {
                        for entry in note_map.values() {
                            let Some(note) = entry.get("note") else {
                                continue;
                            };
                            if let Some(t) = note
                                .get("title")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| {
                                    note.get("desc")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.trim().is_empty())
                                })
                            {
                                title = t.trim().chars().take(80).collect();
                            }
                            if let Some(u) = note.pointer("/user/nickname").and_then(|v| v.as_str()) {
                                uploader = u.to_string();
                            }
                            if let Some(d) = note.pointer("/video/capa/duration").and_then(|v| v.as_f64()) {
                                duration_secs = Some(d);
                            }
                            if let Some(img) = note
                                .pointer("/imageList/0/urlDefault")
                                .or_else(|| note.pointer("/imageList/0/url"))
                                .and_then(|v| v.as_str())
                            {
                                thumbnail_url = img.replace("\\u002F", "/").replace("\\/", "/");
                            }

                            // 提取 h264 / h265 无水印高清流
                            for (key, cname) in [("h264", "H.264"), ("h265", "H.265")] {
                                if let Some(arr) = note
                                    .pointer(&format!("/video/media/stream/{key}"))
                                    .and_then(|v| v.as_array())
                                {
                                    for item in arr {
                                        let Some(u) = item
                                            .get("masterUrl")
                                            .or_else(|| item.pointer("/backupUrls/0"))
                                            .and_then(|v| v.as_str())
                                            .filter(|s| s.starts_with("http"))
                                        else {
                                            continue;
                                        };
                                        let w = item.get("width").and_then(|v| v.as_u64()).unwrap_or(720) as u32;
                                        let h = item.get("height").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
                                        let sz = item.get("size").and_then(|v| v.as_u64()).filter(|&n| n > 0);
                                        let short_e = w.min(h).max(360);
                                        let (bucket, b_label) = quality_bucket_and_label(short_e);
                                        variants.push(NativeStreamVariant {
                                            id: format!("{bucket}_{key}"),
                                            label: format!("{b_label} · 无水印 {cname}"),
                                            height: short_e,
                                            is_audio_only: false,
                                            ext: "mp4".to_string(),
                                            estimated_bytes: sz,
                                            source: NativeStreamSource::DirectHttp {
                                                url: u.replace("\\u002F", "/").replace("\\/", "/"),
                                                referer: "https://www.xiaohongshu.com/".to_string(),
                                                user_agent: DESKTOP_CHROME_UA.to_string(),
                                                cookie_header: ck.clone(),
                                            },
                                        });
                                    }
                                }
                            }

                            // 备用：originVideoKey 直接拼接官方无水印 CDN
                            if variants.is_empty() {
                                if let Some(vkey) = note
                                    .pointer("/video/consumer/originVideoKey")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    variants.push(NativeStreamVariant {
                                        id: "original".to_string(),
                                        label: "原画无水印 MP4".to_string(),
                                        height: 1080,
                                        is_audio_only: false,
                                        ext: "mp4".to_string(),
                                        estimated_bytes: None,
                                        source: NativeStreamSource::DirectHttp {
                                            url: format!("https://sns-video-bd.xhscdn.com/{}", vkey.trim_start_matches('/')),
                                            referer: "https://www.xiaohongshu.com/".to_string(),
                                            user_agent: DESKTOP_CHROME_UA.to_string(),
                                            cookie_header: ck.clone(),
                                        },
                                    });
                                }
                            }
                            if !variants.is_empty() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    // 兜底：og:video meta 标签或页面内联 xhscdn mp4
    if variants.is_empty() {
        if let Some(og_vid) = extract_meta_content(&html, "og:video")
            .filter(|s| s.starts_with("http"))
        {
            variants.push(NativeStreamVariant {
                id: "best".to_string(),
                label: "高清无水印 MP4".to_string(),
                height: 1080,
                is_audio_only: false,
                ext: "mp4".to_string(),
                estimated_bytes: None,
                source: NativeStreamSource::DirectHttp {
                    url: og_vid,
                    referer: "https://www.xiaohongshu.com/".to_string(),
                    user_agent: DESKTOP_CHROME_UA.to_string(),
                    cookie_header: ck,
                },
            });
        }
    }

    if variants.is_empty() {
        return Err("未能提取到小红书视频流（可能是图文笔记或需要登录查看）".to_string());
    }
    variants.sort_by(|a, b| b.height.cmp(&a.height));

    Ok(CachedNativeMedia {
        clean_url: final_url,
        title,
        uploader,
        extractor: "XiaoHongShu".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: false,
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
        cached_at: Instant::now(),
    })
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

    // 通道 1：FxTwitter 公开免登录 API
    let fx_url = format!("https://api.fxtwitter.com/status/{tweet_id}");
    if let Ok(resp) = client.get(&fx_url).send().await {
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(tweet) = body.get("tweet") {
                let text = tweet
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().replace('\n', " "))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("X_Video_{tweet_id}"));
                let title: String = text.chars().take(80).collect();
                let uploader = tweet
                    .pointer("/author/name")
                    .or_else(|| tweet.pointer("/author/screen_name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let mut variants = Vec::new();
                let mut thumbnail_url = String::new();
                let mut duration_secs: Option<f64> = None;

                if let Some(videos) = tweet.pointer("/media/videos").and_then(|v| v.as_array()) {
                    if let Some(v0) = videos.first() {
                        thumbnail_url = v0
                            .get("thumbnail_url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        duration_secs = v0.get("duration").and_then(|v| v.as_f64());

                        if let Some(v_arr) = v0.get("variants").and_then(|v| v.as_array()) {
                            let mut by_res = BTreeMap::<u32, (String, u64)>::new();
                            for vr in v_arr {
                                let ct = vr.get("content_type").and_then(|v| v.as_str()).unwrap_or("");
                                if !ct.contains("mp4") {
                                    continue;
                                }
                                let Some(u) = vr.get("url").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                let br = vr.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
                                let short_e = extract_res_from_url_path(u).unwrap_or_else(|| {
                                    if br >= 2_000_000 { 1080 } else if br >= 800_000 { 720 } else { 480 }
                                });
                                let (bucket, _) = quality_bucket_and_label(short_e);
                                let keep = by_res
                                    .get(&bucket)
                                    .map(|(_, prev_br)| br > *prev_br)
                                    .unwrap_or(true);
                                if keep {
                                    by_res.insert(bucket, (u.to_string(), br));
                                }
                            }
                            for (&h, (u, _)) in by_res.iter().rev() {
                                let (_, label) = quality_bucket_and_label(h);
                                variants.push(NativeStreamVariant {
                                    id: h.to_string(),
                                    label: label.to_string(),
                                    height: h,
                                    is_audio_only: false,
                                    ext: "mp4".to_string(),
                                    estimated_bytes: None,
                                    source: NativeStreamSource::DirectHttp {
                                        url: u.clone(),
                                        referer: "https://x.com/".to_string(),
                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                        cookie_header: None,
                                    },
                                });
                            }
                        }
                        if variants.is_empty() {
                            if let Some(u) = v0.get("url").and_then(|v| v.as_str()).filter(|s| s.starts_with("http")) {
                                let w = v0.get("width").and_then(|v| v.as_u64()).unwrap_or(720) as u32;
                                let h = v0.get("height").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
                                let (bucket, label) = quality_bucket_and_label(w.min(h).max(480));
                                variants.push(NativeStreamVariant {
                                    id: bucket.to_string(),
                                    label: label.to_string(),
                                    height: bucket,
                                    is_audio_only: false,
                                    ext: "mp4".to_string(),
                                    estimated_bytes: None,
                                    source: NativeStreamSource::DirectHttp {
                                        url: u.to_string(),
                                        referer: "https://x.com/".to_string(),
                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                        cookie_header: None,
                                    },
                                });
                            }
                        }
                    }
                }

                if !variants.is_empty() {
                    return Ok(CachedNativeMedia {
                        clean_url: target_url,
                        title,
                        uploader,
                        extractor: "X (Twitter)".to_string(),
                        duration_secs,
                        thumbnail_url,
                        is_overseas: true,
                        chapters: Vec::new(),
                        variants,
                        subtitles: Vec::new(),
                        cached_at: Instant::now(),
                    });
                }
            }
        }
    }

    // 通道 2：Twitter 官方公开 Syndication API 兜底
    let syn_url = format!(
        "https://cdn.syndication.twimg.com/tweet-result?id={tweet_id}&lang=en&token=4c2mmul6mnh"
    );
    if let Ok(resp) = client.get(&syn_url).send().await {
        if let Ok(body) = resp.json::<Value>().await {
            let text = body
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().replace('\n', " "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("X_Video_{tweet_id}"));
            let title: String = text.chars().take(80).collect();
            let uploader = body
                .pointer("/user/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut variants = Vec::new();
            let mut thumb = String::new();
            let mut dur: Option<f64> = None;

            if let Some(details) = body.get("mediaDetails").and_then(|v| v.as_array()) {
                for m in details {
                    if let Some(vi) = m.get("video_info") {
                        thumb = m
                            .get("media_url_https")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        dur = vi.get("duration_millis").and_then(|v| v.as_f64()).map(|ms| ms / 1000.0);
                        if let Some(arr) = vi.get("variants").and_then(|v| v.as_array()) {
                            let mut by_res = BTreeMap::<u32, (String, u64)>::new();
                            for vr in arr {
                                if !vr
                                    .get("content_type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .contains("mp4")
                                {
                                    continue;
                                }
                                let Some(u) = vr.get("url").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                let br = vr.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
                                let short_e = extract_res_from_url_path(u).unwrap_or(720);
                                let (bucket, _) = quality_bucket_and_label(short_e);
                                if by_res.get(&bucket).map(|(_, p)| br > *p).unwrap_or(true) {
                                    by_res.insert(bucket, (u.to_string(), br));
                                }
                            }
                            for (&h, (u, _)) in by_res.iter().rev() {
                                let (_, label) = quality_bucket_and_label(h);
                                variants.push(NativeStreamVariant {
                                    id: h.to_string(),
                                    label: label.to_string(),
                                    height: h,
                                    is_audio_only: false,
                                    ext: "mp4".to_string(),
                                    estimated_bytes: None,
                                    source: NativeStreamSource::DirectHttp {
                                        url: u.clone(),
                                        referer: "https://x.com/".to_string(),
                                        user_agent: DESKTOP_CHROME_UA.to_string(),
                                        cookie_header: None,
                                    },
                                });
                            }
                        }
                        if !variants.is_empty() {
                            break;
                        }
                    }
                }
            }
            if !variants.is_empty() {
                return Ok(CachedNativeMedia {
                    clean_url: target_url,
                    title,
                    uploader,
                    extractor: "X (Twitter)".to_string(),
                    duration_secs: dur,
                    thumbnail_url: thumb,
                    is_overseas: true,
                    chapters: Vec::new(),
                    variants,
                    subtitles: Vec::new(),
                    cached_at: Instant::now(),
                });
            }
        }
    }

    Err("未能从该 X (Twitter) 推文中提取视频流（可能为纯图文、敏感内容需登录或推文已删除）".to_string())
}

fn extract_res_from_url_path(u: &str) -> Option<u32> {
    let re = Regex::new(r"/(\d{3,4})x(\d{3,4})/").ok()?;
    let caps = re.captures(u)?;
    let w = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let h = caps.get(2)?.as_str().parse::<u32>().ok()?;
    Some(w.min(h))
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
                                chapters: Vec::new(),
                                variants,
                                subtitles: Vec::new(),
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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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
            112 | 80 => (1080, "1080P 高清 MP4"),
            64 => (720, "720P 清晰 MP4"),
            32 => (480, "480P 标清 MP4"),
            16 => (360, "360P 流畅 MP4"),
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
                label: "720P 清晰 MP4".to_string(),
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
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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

async fn resolve_youtube_native(
    clean_url: &str,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<CachedNativeMedia, String> {
    let video_id = extract_youtube_video_id(clean_url)
        .ok_or_else(|| "未能识别有效的 YouTube 视频 ID".to_string())?;

    let (client, jar) = build_session_http_client(
        "https://www.youtube.com/",
        resolved_proxy,
        paths,
        DESKTOP_CHROME_UA,
        &[],
        Some(20),
    )?;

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
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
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
        return Err(check_video_compliance_error_pub(
            if last_reason.is_empty() {
                "Sign in to confirm you’re not a bot"
            } else {
                &last_reason
            },
            has_configured_video_cookies(paths),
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

    // 4. 提取官方与 CC 字幕轨道 (.vtt)
    let mut subtitles = Vec::new();
    if let Some(cap_arr) = info
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(|v| v.as_array())
    {
        for c in cap_arr {
            let Some(base_u) = c.get("baseUrl").and_then(|v| v.as_str()) else {
                continue;
            };
            let lang = c
                .get("languageCode")
                .and_then(|v| v.as_str())
                .unwrap_or("en")
                .to_string();
            let is_auto = c.get("kind").and_then(|v| v.as_str()) == Some("asr");
            let name = c
                .pointer("/name/simpleText")
                .or_else(|| c.pointer("/name/runs/0/text"))
                .and_then(|v| v.as_str())
                .unwrap_or(&lang);
            let vtt_url = if base_u.contains("fmt=") {
                base_u.to_string()
            } else if base_u.contains('?') {
                format!("{base_u}&fmt=vtt")
            } else {
                format!("{base_u}?fmt=vtt")
            };
            subtitles.push(NativeSubtitleItem {
                lang: lang.clone(),
                label: format!("{name} ({lang})"),
                is_auto_cc: is_auto,
                url: vtt_url,
            });
        }
    }

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "YouTube".to_string(),
        duration_secs,
        thumbnail_url,
        is_overseas: true,
        chapters: Vec::new(),
        variants,
        subtitles,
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

    Ok(CachedNativeMedia {
        clean_url: clean_url.to_string(),
        title,
        uploader,
        extractor: "WebSniff".to_string(),
        duration_secs: None,
        thumbnail_url,
        is_overseas,
        chapters: Vec::new(),
        variants,
        subtitles: Vec::new(),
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

    for raw_line in playlist_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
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
        }
    }

    Ok(ParsedHlsMediaPlaylist {
        init_map_url,
        encryption,
        media_sequence,
        segments,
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

pub async fn inspect_video_native(
    clean_url: &str,
    is_overseas: bool,
    paths: &AppPaths,
    resolved_proxy: &ResolvedProxy,
) -> Result<VideoInspectResult, String> {
    let media = resolve_and_cache_native_media(clean_url, is_overseas, paths, resolved_proxy).await?;
    let toolchain = check_media_toolchain(paths);
    let safe_base_name = sanitize_cross_cloud_name(&media.title);
    let thumbnail =
        fetch_thumbnail_data_uri_pub(&media.thumbnail_url, clean_url, resolved_proxy).await;

    let video_vars: Vec<&NativeStreamVariant> = media
        .variants
        .iter()
        .filter(|v| !v.is_audio_only)
        .collect();

    let mut qualities = vec![VideoQualityOption {
        id: "best".to_string(),
        label: "最佳可用高清画质 (Auto Best MP4)".to_string(),
        height: 9999,
        estimated_bytes: video_vars.first().and_then(|v| v.estimated_bytes),
    }];

    for v in video_vars {
        qualities.push(VideoQualityOption {
            id: v.id.clone(),
            label: v.label.clone(),
            height: v.height,
            estimated_bytes: v.estimated_bytes,
        });
    }

    let subtitles = media
        .subtitles
        .iter()
        .map(|s| VideoSubtitleTrack {
            lang: s.lang.clone(),
            label: s.label.clone(),
            is_auto_cc: s.is_auto_cc,
        })
        .collect();

    Ok(VideoInspectResult {
        url: clean_url.to_string(),
        title: media.title,
        safe_base_name,
        uploader: media.uploader,
        extractor: media.extractor,
        duration_secs: media.duration_secs,
        thumbnail,
        is_direct_media: false,
        is_overseas: media.is_overseas,
        chapters: media.chapters,
        qualities,
        subtitles,
        toolchain,
    })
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
    } else if host.contains("xiaohongshu.com") || host.contains("xhslink.com") {
        resolve_xiaohongshu_native(clean_url, paths, resolved_proxy).await
    } else if host == "x.com"
        || host.ends_with(".x.com")
        || host.contains("twitter.com")
        || host == "t.co"
        || host.contains("fxtwitter.com")
        || host.contains("vxtwitter.com")
    {
        resolve_twitter_native(clean_url, paths, resolved_proxy).await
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

fn select_variant_for_spec(
    media: &CachedNativeMedia,
    spec: VideoIngestSpec,
    quality_id: &str,
) -> Result<NativeStreamVariant, String> {
    match spec {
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
                media.variants.iter().filter(|v| !v.is_audio_only).collect();
            let q = quality_id.trim();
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
    let safe_stem = sanitize_cross_cloud_name(&raw_title);
    let final_ext = format!(".{}", chosen_variant.ext);
    let display_name = if safe_stem.to_ascii_lowercase().ends_with(&final_ext) {
        safe_stem.clone()
    } else {
        format!("{safe_stem}{final_ext}")
    };

    let subs_to_save = if input.save_companion_metadata {
        media
            .subtitles
            .iter()
            .filter(|s| {
                let l = s.lang.to_ascii_lowercase();
                l == "en" || l.starts_with("en-") || l.starts_with("zh")
            })
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let runner = Arc::new(NativeMediaIngestRunner {
        paths,
        source_page_url: clean_url.clone(),
        is_overseas,
        spec: input.spec,
        quality_id: input.quality_id.clone(),
        enqueued_at: Instant::now(),
        safe_stem,
        file_name: display_name.clone(),
        dst_dir: clean_dst.clone(),
        conflict_policy: input.conflict_policy,
        variant: chosen_variant.clone(),
        subtitles: subs_to_save,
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
    safe_stem: String,
    file_name: String,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
    variant: NativeStreamVariant,
    subtitles: Vec<NativeSubtitleItem>,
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

            // 若任务在队列中等待超过 75 秒，开始下载前自动刷新最新鲜 CDN 签名流地址，杜绝排队导致 403 过期
            let mut active_variant = self.variant.clone();
            if self.enqueued_at.elapsed() >= Duration::from_secs(75) {
                if let Ok(fresh_media) = resolve_and_cache_native_media_opts(
                    &self.source_page_url,
                    self.is_overseas,
                    &self.paths,
                    &resolved_proxy,
                    true,
                )
                .await
                {
                    if let Ok(v) = select_variant_for_spec(&fresh_media, self.spec, &self.quality_id)
                    {
                        active_variant = v;
                    }
                }
            }

            let mut attempt_res = self
                .execute_variant_ingest(
                    engine,
                    task_id,
                    &resolved_proxy,
                    &active_variant,
                    &mut ctrl_rx,
                )
                .await;

            // 若首次请求遭遇 CDN 短效签名过期 (HTTP 403 / 410)，自动强制重解析源页并无缝重试一次
            if let Err(ref err_txt) = attempt_res {
                if err_txt.contains("HTTP 403") || err_txt.contains("HTTP 410") {
                    if let Ok(fresh_media) = resolve_and_cache_native_media_opts(
                        &self.source_page_url,
                        self.is_overseas,
                        &self.paths,
                        &resolved_proxy,
                        true,
                    )
                    .await
                    {
                        if let Ok(v) =
                            select_variant_for_spec(&fresh_media, self.spec, &self.quality_id)
                        {
                            attempt_res = self
                                .execute_variant_ingest(
                                    engine,
                                    task_id,
                                    &resolved_proxy,
                                    &v,
                                    &mut ctrl_rx,
                                )
                                .await;
                        }
                    }
                }
            }

            let (final_path, uploaded_bytes) = match attempt_res {
                Ok(pair) => pair,
                Err(err_txt) => {
                    // 主动取消时立即彻底删除临时工作目录；暂停（__PAUSED__）或瞬态错误保留已下分片供秒级恢复
                    if err_txt == "__CANCELLED__" {
                        let _ = tokio::fs::remove_dir_all(&work_dir).await;
                    }
                    return Err(err_txt);
                }
            };

            // 若存在伴随英/中字幕 (.vtt)，顺手下载并上传至同目录
            if !self.subtitles.is_empty() {
                if let Ok((sub_client, _)) = build_session_http_client(
                    &self.source_page_url,
                    &resolved_proxy,
                    &self.paths,
                    DESKTOP_CHROME_UA,
                    &[],
                    Some(12),
                ) {
                    for sub in &self.subtitles {
                        if let Ok(r) = sub_client.get(&sub.url).send().await {
                            if let Ok(b) = r.bytes().await {
                                if !b.is_empty() && b.len() < 4 * 1024 * 1024 {
                                    let sub_name = format!("{}.{}.vtt", self.safe_stem, sub.lang);
                                    let _ = engine
                                        .upload_prepared_bytes_verified(
                                            task_id,
                                            &self.dst_dir,
                                            &sub_name,
                                            b,
                                            self.conflict_policy,
                                            uploaded_bytes,
                                        )
                                        .await;
                                }
                            }
                        }
                    }
                }
            }

            // 网盘上传及强校验全部完成后，立即删除本地/手机内部存储中的 native_job_<task_id> 临时合并视频目录，杜绝空间泄漏
            let _ = tokio::fs::remove_dir_all(&work_dir).await;

            // 刷新目标网盘目录列表缓存
            {
                let (c, u, t) = {
                    let mut mgr = ol_mgr.lock().await;
                    mgr.client_and_credentials().await?
                };
                let _ = list_directory(&c, &u, &t, &self.dst_dir, true).await;
            }

            engine
                .update_external_progress(
                    task_id,
                    Some(uploaded_bytes),
                    Some(uploaded_bytes),
                    Some(0),
                    Some(TransferTaskState::Completed),
                    Some(1),
                    Some(1),
                    final_path,
                    Some(true),
                    true,
                )
                .await;

            Ok(TransferTaskState::Completed)
        })
    }
}

impl NativeMediaIngestRunner {
    async fn execute_variant_ingest(
        &self,
        engine: &Arc<TransferEngine>,
        task_id: &str,
        resolved_proxy: &ResolvedProxy,
        variant: &NativeStreamVariant,
        ctrl_rx: &mut watch::Receiver<ControlSignal>,
    ) -> Result<(Option<String>, u64), String> {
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
    ) -> Result<(Option<String>, u64), String> {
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
            &self.file_name,
            ctrl_rx,
        )
        .await?;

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

        let uploaded = engine
            .stream_local_file_to_cloud_verified(
                task_id,
                &local_file,
                &self.dst_dir,
                &self.file_name,
                self.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?;

        let bytes = uploaded.as_ref().map(|(_, b)| *b).unwrap_or(dl_bytes);
        Ok((uploaded.map(|(p, _)| p), bytes))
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
    ) -> Result<(Option<String>, u64), String> {
        let work_dir = self.paths.temp_dir.join(format!("native_job_{task_id}"));
        tokio::fs::create_dir_all(&work_dir)
            .await
            .map_err(|e| format!("创建 HLS 缓冲目录失败: {e}"))?;
        let merged_path = work_dir.join(&self.file_name);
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
            let mut builder = reqwest::Client::builder()
                .tcp_nodelay(true)
                .connect_timeout(Duration::from_secs(12))
                .timeout(Duration::from_secs(30))
                .user_agent(user_agent);

            if is_domestic_direct_url(initial_m3u8_url) {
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
                .map_err(|e| format!("构建 HLS 下载器失败: {e}"))?;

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
                let target_h = variant_height;
                let chosen_u = sub_vars
                    .iter()
                    .find(|(h, _)| *h <= target_h + 60)
                    .or_else(|| sub_vars.first())
                    .map(|(_, u)| u.clone())
                    .ok_or_else(|| "HLS 主播放列表中无有效子流".to_string())?;
                let sub_txt = fetch_text(chosen_u.clone()).await?;
                (chosen_u, sub_txt)
            } else {
                (initial_m3u8_url.to_string(), first_txt)
            };

            let parsed = parse_hls_media_playlist(&media_txt, &media_m3u8_url)?;
            if parsed.segments.is_empty() {
                return Err("HLS 分片列表为空".to_string());
            }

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
            if let Ok(ckpt_raw) = tokio::fs::read(&ckpt_path).await {
                if let Ok(v) = serde_json::from_slice::<Value>(&ckpt_raw) {
                    let saved_seg = v.get("next_seg_idx").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let saved_bytes = v.get("written_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                    if saved_seg > 0 && saved_seg <= total_segs && saved_bytes > 0 && merged_path.exists() {
                        resume_seg_idx = saved_seg;
                        cur_written = saved_bytes;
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
                    let init_bytes =
                        download_segment_with_retry(&client, map_u, referer, cookie_header).await?;
                    f.write_all(&init_bytes)
                        .await
                        .map_err(|e| format!("写入 fMP4 初始化头失败: {e}"))?;
                    cur_written += init_bytes.len() as u64;
                }
                f
            };

            // 10 路并发滑动窗口保序拉取分片：跑满物理下行带宽且暂停不丢已下分片
            const HLS_CONCURRENCY: usize = 10;
            let mut seg_iter = parsed.segments.into_iter().enumerate().skip(resume_seg_idx);
            let mut in_flight = FuturesOrdered::new();
            let mut speed_meter = crate::gdrive_direct::SlidingSpeedMeter::new();

            for _ in 0..HLS_CONCURRENCY {
                if let Some((idx, seg_u)) = seg_iter.next() {
                    in_flight.push_back(download_indexed_segment(
                        idx,
                        client.clone(),
                        seg_u,
                        referer.to_string(),
                        cookie_header.map(|s| s.to_string()),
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
                    });
                    let _ = tokio::fs::write(&ckpt_path, ckpt_doc.to_string()).await;
                    return Err(ctrl_err);
                }

                let (idx, raw_bytes) = seg_res?;
                if let Some((next_idx, next_u)) = seg_iter.next() {
                    in_flight.push_back(download_indexed_segment(
                        next_idx,
                        client.clone(),
                        next_u,
                        referer.to_string(),
                        cookie_header.map(|s| s.to_string()),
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
                next_ckpt_seg = idx + 1;
                let speed = speed_meter.record_and_compute(delta_len);

                if next_ckpt_seg % 6 == 0 {
                    let _ = out_file.flush().await;
                    let ckpt_doc = json!({
                        "next_seg_idx": next_ckpt_seg,
                        "written_bytes": cur_written,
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

            out_file.flush().await.ok();
            drop(out_file);
            let _ = tokio::fs::write(&done_marker, b"ok").await;
            let _ = tokio::fs::remove_file(&ckpt_path).await;
            cur_written
        };

        // 切换至网盘高速分块上传阶段（支持 Google Drive 原生 HTTP/1.1 会话级断点续传与国内直连满速入盘）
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
                &self.file_name,
                self.conflict_policy,
                0,
                ctrl_rx,
            )
            .await?;

        let final_bytes = uploaded.as_ref().map(|(_, b)| *b).unwrap_or(final_local_bytes);
        Ok((uploaded.map(|(p, _)| p), final_bytes))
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

    let mut builder = reqwest::Client::builder()
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(12))
        .user_agent(user_agent);

    if is_domestic_direct_url(url) {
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
        .map_err(|e| format!("构建多线程下载客户端失败: {e}"))?;

    // 发送轻量 `GET Range: bytes=0-0` 探测：兼容拒绝 HEAD 的签名 CDN，同时零浪费回退非 Range 流
    let mut probe_req = client
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0");
    if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
        probe_req = probe_req.header(reqwest::header::REFERER, r);
    }
    if let Some(ck) = cookie_header.filter(|s| !s.trim().is_empty()) {
        probe_req = probe_req.header(reqwest::header::COOKIE, ck);
    }

    let probe_resp = probe_req
        .send()
        .await
        .map_err(|e| format!("连接视频媒体流失败: {e}"))?;

    let status = probe_resp.status();
    if !status.is_success() {
        return Err(format!("视频媒体源返回 HTTP {status}"));
    }

    let range_total = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        probe_resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total)
    } else {
        None
    };

    const RANGE_CHUNK_BYTES: u64 = 2 * 1024 * 1024; // 2 MB 并发切片
    const RANGE_CONCURRENCY: usize = 8;

    if let Some(total_size) = range_total.filter(|&sz| sz > RANGE_CHUNK_BYTES) {
        let _ = probe_resp.bytes().await;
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
                    url.to_string(),
                    referer.map(|s| s.to_string()),
                    cookie_header.map(|s| s.to_string()),
                ));
            }
        }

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

            let (idx, start, data) = res?;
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
                    url.to_string(),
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

        file.flush().await.ok();
        drop(file);
        let _ = tokio::fs::write(&done_marker, b"ok").await;
        let _ = tokio::fs::remove_file(&state_path).await;
        return Ok((out_path, total_size));
    }

    // 小文件（<=2MB）或不支持 HTTP 206 Range 的流：若刚才探测返回的是 206 1字节，则重新发起全量 GET；若已是 200 OK 全量流则零浪费直接读取
    let full_resp = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let _ = probe_resp.bytes().await;
        let mut req = client.get(url);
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
        probe_resp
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

async fn download_indexed_segment(
    idx: usize,
    client: reqwest::Client,
    url: String,
    referer: String,
    cookie_header: Option<String>,
) -> Result<(usize, Bytes), String> {
    let b = download_segment_with_retry(&client, &url, &referer, cookie_header.as_deref()).await?;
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
}
