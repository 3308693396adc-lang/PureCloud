use crate::cloud_export::{
    build_google_http_client, escape_gdrive_query_literal, find_any_gdrive_mount_creds,
    get_gdrive_file_by_id, obtain_gdrive_access_token, prepare_gdrive_meta_for_transfer,
    sanitize_cross_cloud_name, GDriveFileMeta, PreparedSpecialSource,
};
use crate::fs_ops::{join_cloud_path, list_directory, normalize_cloud_path, remove_entries};
use crate::openlist::OpenListManager;
use crate::proxy::{
    fast_verify_overseas_reachability, is_overseas_url_requiring_vpn, ResolvedProxy,
    OVERSEAS_UNREACHABLE_FAST_MSG,
};
use crate::storage::{percent_encode_component, CloudDriveKind};
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferQueueSnapshot,
    TransferTaskState,
};
use reqwest::header::{HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Mutex};

const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IngestLinkKind {
    QuarkShare,
    AliyunShare,
    GdriveShare,
    BaiduShare,
    VideoUrl,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifiedIngestInput {
    pub kind: IngestLinkKind,
    pub clean_url: String,
    pub passcode: String,
    pub share_id: String,
    pub folder_id_hint: Option<String>,
    pub is_overseas: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareFileNode {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub updated_at: String,
    /// 夸克分享转存所需的 `share_fid_token` 或 Google Drive `mimeType`
    pub extra_token: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareResolveResponse {
    pub kind: IngestLinkKind,
    pub title: String,
    pub share_id: String,
    /// 夸克 `stoken` 或阿里云盘 `share_token`
    pub session_token: String,
    pub current_parent_id: String,
    pub items: Vec<ShareFileNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareSaveSubmitResult {
    /// "native_instant"（同盘服务端秒存已完成）或 "queued_stream"（跨盘流式转存已入队 TransferBasket）
    pub mode: String,
    pub message: String,
    pub saved_count: usize,
    pub task_id: Option<String>,
    pub queue_snapshot: Option<TransferQueueSnapshot>,
}

/// 从用户粘贴的任意混合口令文本中提取首个 HTTP/HTTPS URL 与提取码，并自动判定链接类别
pub fn classify_ingest_input(
    raw_input: &str,
    explicit_passcode: Option<&str>,
) -> Result<ClassifiedIngestInput, String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err("请输入或粘贴网盘分享链接 / 视频网页链接".to_string());
    }

    let url_str = extract_first_http_url(trimmed)
        .ok_or_else(|| "未在输入文本中识别到有效的 http:// 或 https:// 链接".to_string())?;

    let parsed = Url::parse(&url_str).map_err(|e| format!("链接格式无效: {e}"))?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();

    let mut passcode = explicit_passcode
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| extract_passcode_from_text(trimmed, &parsed));

    // 1. 夸克网盘分享: pan.quark.cn/s/<pwd_id>
    if host.ends_with("quark.cn") && parsed.path().contains("/s/") {
        let after_s = parsed
            .path()
            .split("/s/")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if after_s.is_empty() {
            return Err("夸克分享链接缺少分享标识 (pwd_id)".to_string());
        }
        let folder_hint = extract_quark_fragment_fid(parsed.fragment());
        return Ok(ClassifiedIngestInput {
            kind: IngestLinkKind::QuarkShare,
            clean_url: url_str,
            passcode,
            share_id: after_s,
            folder_id_hint: folder_hint,
            is_overseas: false,
        });
    }

    // 2. 阿里云盘分享: alipan.com/s/<share_id> 或 aliyundrive.com/s/<share_id>
    if (host.ends_with("alipan.com") || host.ends_with("aliyundrive.com"))
        && parsed.path().contains("/s/")
    {
        let segs: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
        let mut share_id = String::new();
        let mut folder_hint = None;
        for i in 0..segs.len() {
            if segs[i] == "s" && i + 1 < segs.len() {
                share_id = segs[i + 1].to_string();
            }
            if segs[i] == "folder" && i + 1 < segs.len() {
                folder_hint = Some(segs[i + 1].to_string());
            }
        }
        if share_id.is_empty() {
            return Err("阿里云盘分享链接缺少 share_id".to_string());
        }
        return Ok(ClassifiedIngestInput {
            kind: IngestLinkKind::AliyunShare,
            clean_url: url_str,
            passcode,
            share_id,
            folder_id_hint: folder_hint,
            is_overseas: false,
        });
    }

    // 3. Google Drive / Google Docs 分享链接
    if host == "drive.google.com" || host == "docs.google.com" {
        if let Some((item_id, is_folder)) = extract_google_drive_id(&parsed) {
            passcode.clear();
            return Ok(ClassifiedIngestInput {
                kind: IngestLinkKind::GdriveShare,
                clean_url: url_str,
                passcode,
                share_id: item_id.clone(),
                folder_id_hint: if is_folder { Some(item_id) } else { None },
                is_overseas: true,
            });
        }
    }

    // 4. 百度网盘分享: pan.baidu.com/s/1xxx 或 share/init?surl=xxx
    if host == "pan.baidu.com" || host == "yun.baidu.com" {
        if let Some((with_one, _no_one)) = crate::baidu_transfer::extract_baidu_share_ids(&parsed) {
            return Ok(ClassifiedIngestInput {
                kind: IngestLinkKind::BaiduShare,
                clean_url: url_str,
                passcode,
                share_id: with_one,
                folder_id_hint: None,
                is_overseas: false,
            });
        }
    }

    // 5. 其余视频/音频网站链接（YouTube / 抖音 / TikTok / Bilibili / BBC / Pornhub 等）
    let normalized_video_url = normalize_video_page_url(&url_str);
    let is_overseas = is_overseas_url_requiring_vpn(&normalized_video_url);
    Ok(ClassifiedIngestInput {
        kind: IngestLinkKind::VideoUrl,
        clean_url: normalized_video_url,
        passcode: String::new(),
        share_id: String::new(),
        folder_id_hint: None,
        is_overseas,
    })
}

/// 从任意混合口令文本提取并规范化目标视频页 URL（自动转换抖音 `modal_id` / `iesdouyin` 为标准作品页）
pub fn normalize_video_page_url(raw_input: &str) -> String {
    let trimmed = raw_input.trim();
    let candidate = extract_first_http_url(trimmed).unwrap_or_else(|| trimmed.to_string());
    let Ok(parsed) = Url::parse(&candidate) else {
        return candidate;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.ends_with("douyin.com") || host.ends_with("iesdouyin.com") {
        let path = parsed.path();
        // 1. iesdouyin 移动端分享路径 `/share/video/<id>` -> 标准 `douyin.com/video/<id>`
        if let Some(rest) = path.split("/share/video/").nth(1) {
            let vid = rest.split('/').next().unwrap_or("").trim();
            if vid.len() >= 10 && vid.chars().all(|c| c.is_ascii_digit()) {
                return format!("https://www.douyin.com/video/{vid}");
            }
        }
        // 2. 抖音网页精选/发现/用户主页弹窗 `?modal_id=<id>` -> 标准 `douyin.com/video/<id>`
        if !path.contains("/video/") && !path.contains("/note/") {
            for (k, v) in parsed.query_pairs() {
                if k == "modal_id" {
                    let vid = v.trim();
                    if vid.len() >= 10 && vid.chars().all(|c| c.is_ascii_digit()) {
                        return format!("https://www.douyin.com/video/{vid}");
                    }
                }
            }
        }
    }
    candidate
}

pub fn extract_first_http_url(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let start = lower
        .find("https://")
        .or_else(|| lower.find("http://"))?;
    let rest = &text[start..];
    let mut end = rest.len();
    for (idx, ch) in rest.char_indices() {
        if ch.is_whitespace()
            || !ch.is_ascii()
            || matches!(ch, '"' | '\'' | '<' | '>')
        {
            end = idx;
            break;
        }
    }
    let mut candidate = rest[..end].to_string();
    // 复刻 link-downloader 智能括号配对尾标点修剪：保留如 movie_(cut) 的成对括号，剔除独立拖尾标点
    loop {
        let Some(last) = candidate.chars().last() else {
            break;
        };
        if !matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | ')' | ']' | '}') {
            break;
        }
        let open_pair = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            _ => None,
        };
        if let Some(open_ch) = open_pair {
            let opens = candidate.chars().filter(|&c| c == open_ch).count();
            let closes = candidate.chars().filter(|&c| c == last).count();
            if opens >= closes {
                break;
            }
        }
        candidate.pop();
    }
    if candidate.len() > 10 {
        Some(candidate)
    } else {
        None
    }
}

fn extract_passcode_from_text(full_text: &str, parsed_url: &Url) -> String {
    for (k, v) in parsed_url.query_pairs() {
        let key = k.to_ascii_lowercase();
        if key == "pwd" || key == "passcode" || key == "password" || key == "code" {
            let trimmed = v.trim();
            if (3..=12).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_alphanumeric())
            {
                return trimmed.to_string();
            }
        }
    }

    let markers = ["提取码", "访问码", "分享密码", "密码", "pwd"];
    for marker in markers {
        if let Some(pos) = full_text.find(marker) {
            let tail = &full_text[pos + marker.len()..];
            let trimmed_tail =
                tail.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '=' | '为' | '是'));
            let code: String = trimmed_tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if (4..=8).contains(&code.len()) {
                return code;
            }
        }
    }
    String::new()
}

fn extract_quark_fragment_fid(fragment: Option<&str>) -> Option<String> {
    let frag = fragment?;
    // 例如 #/list/share/9a8b7c6d5e4f-文件夹名
    if let Some(rest) = frag.split("/list/share/").nth(1) {
        let last_seg = rest.split('/').next_back().unwrap_or("");
        let fid = last_seg.split('-').next().unwrap_or("").trim();
        if !fid.is_empty() && fid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(fid.to_string());
        }
    }
    None
}

fn extract_google_drive_id(url: &Url) -> Option<(String, bool)> {
    let path = url.path();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    for i in 0..segs.len() {
        if segs[i] == "folders" && i + 1 < segs.len() {
            let id = segs[i + 1].trim();
            if !id.is_empty() {
                return Some((id.to_string(), true));
            }
        }
        if segs[i] == "d" && i + 1 < segs.len() {
            let id = segs[i + 1].trim();
            if !id.is_empty() {
                return Some((id.to_string(), false));
            }
        }
    }

    for (k, v) in url.query_pairs() {
        if k == "id" && !v.trim().is_empty() {
            return Some((v.trim().to_string(), false));
        }
    }
    None
}

fn check_compliance_block_in_message(msg: &str) -> Option<String> {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("captcha")
        || lower.contains("verify you are human")
        || msg.contains("验证码")
        || msg.contains("人机验证")
        || msg.contains("滑块验证")
    {
        return Some(format!(
            "源站触发了人机验证（{msg}），PureCloud 不会绕过验证，请在网页或官方客户端查看。"
        ));
    }
    None
}

// ============================================================================
// 已挂载存储原始凭证提取器
// ============================================================================

#[derive(Debug, Clone)]
struct QuarkMountCreds {
    mount_path: String,
    root_folder_id: String,
    cookie: String,
}

#[derive(Debug, Clone)]
struct AliyunMountCreds {
    mount_path: String,
    refresh_token: String,
}

async fn find_quark_creds(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    preferred_mount: Option<&str>,
) -> Result<QuarkMountCreds, String> {
    let resp = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", admin_token)
        .send()
        .await
        .map_err(|e| format!("查询本地存储列表失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析本地存储列表失败: {e}"))?;

    let arr = body
        .pointer("/data/content")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut chosen: Option<QuarkMountCreds> = None;
    for item in arr {
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.eq_ignore_ascii_case("Quark") {
            continue;
        }
        let mount_path = item
            .get("mount_path")
            .and_then(|v| v.as_str())
            .unwrap_or("/quark")
            .trim_end_matches('/')
            .to_string();
        let addition: Value = item
            .get("addition")
            .and_then(|v| v.as_str())
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let cookie = addition
            .get("cookie")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if cookie.is_empty() {
            continue;
        }
        let root_folder_id = addition
            .get("root_folder_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("0")
            .to_string();

        let creds = QuarkMountCreds {
            mount_path: mount_path.clone(),
            root_folder_id,
            cookie,
        };
        if let Some(pref) = preferred_mount {
            if pref == mount_path || pref.starts_with(&format!("{mount_path}/")) {
                return Ok(creds);
            }
        }
        if chosen.is_none() {
            chosen = Some(creds);
        }
    }

    chosen.ok_or_else(|| "尚未接入夸克网盘，请先点击顶栏「+ 网盘」扫码挂载夸克网盘后再解析分享链接".to_string())
}

async fn find_aliyun_creds(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
) -> Result<Option<AliyunMountCreds>, String> {
    let resp = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", admin_token)
        .send()
        .await
        .map_err(|e| format!("查询本地存储列表失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析本地存储列表失败: {e}"))?;

    let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) else {
        return Ok(None);
    };

    for item in arr {
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.to_ascii_lowercase().contains("aliyun") {
            continue;
        }
        let mount_path = item
            .get("mount_path")
            .and_then(|v| v.as_str())
            .unwrap_or("/aliyun")
            .trim_end_matches('/')
            .to_string();
        let addition: Value = item
            .get("addition")
            .and_then(|v| v.as_str())
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let refresh_token = addition
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !refresh_token.is_empty() {
            return Ok(Some(AliyunMountCreds {
                mount_path,
                refresh_token,
            }));
        }
    }
    Ok(None)
}

fn build_quark_http_client(cookie: &str) -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_UA));
    headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
    let cookie_val =
        HeaderValue::from_str(cookie).map_err(|_| "夸克 Cookie 包含无效 HTTP 头字符".to_string())?;
    headers.insert("Cookie", cookie_val);

    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| format!("创建夸克直连客户端失败: {e}"))
}

// ============================================================================
// 分享目录解析与按层浏览（统一入口）
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub async fn resolve_or_list_share(
    ol_manager: &Arc<Mutex<OpenListManager>>,
    raw_input: &str,
    passcode: Option<&str>,
    parent_id: Option<&str>,
    cached_session_token: Option<&str>,
) -> Result<ShareResolveResponse, String> {
    let classified = classify_ingest_input(raw_input, passcode)?;
    if classified.kind == IngestLinkKind::VideoUrl {
        return Err("当前链接识别为视频/音频网页，请使用视频解析通道".to_string());
    }

    let (local_client, base_url, admin_token, resolved_proxy, gdrive_ok, data_dir) = {
        let mut mgr = ol_manager.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            mgr.resolved_proxy.clone(),
            mgr.gdrive_status.reachable,
            mgr.paths.data_dir.clone(),
        )
    };

    match classified.kind {
        IngestLinkKind::QuarkShare => {
            let creds = find_quark_creds(&local_client, &base_url, &admin_token, None).await?;
            let q_client = build_quark_http_client(&creds.cookie)?;
            resolve_quark_share_dir(
                &q_client,
                &classified.share_id,
                &classified.passcode,
                parent_id.or(classified.folder_id_hint.as_deref()),
                cached_session_token,
            )
            .await
        }
        IngestLinkKind::AliyunShare => {
            resolve_aliyun_share_dir(
                &classified.share_id,
                &classified.passcode,
                parent_id.or(classified.folder_id_hint.as_deref()),
                cached_session_token,
            )
            .await
        }
        IngestLinkKind::GdriveShare => {
            // 严格执行 <1s 海外 VPN 快速预检
            fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
            resolve_gdrive_share_dir(
                &local_client,
                &base_url,
                &admin_token,
                &resolved_proxy,
                &classified.share_id,
                parent_id,
            )
            .await
        }
        IngestLinkKind::BaiduShare => {
            crate::baidu_transfer::resolve_baidu_share_dir(
                &data_dir,
                &classified.share_id,
                &classified.passcode,
                parent_id,
                cached_session_token,
            )
            .await
        }
        IngestLinkKind::VideoUrl => unreachable!(),
    }
}

async fn resolve_quark_share_dir(
    q_client: &reqwest::Client,
    pwd_id: &str,
    passcode: &str,
    parent_fid: Option<&str>,
    cached_stoken: Option<&str>,
) -> Result<ShareResolveResponse, String> {
    let mut title = format!("夸克分享 ({pwd_id})");
    let stoken = if let Some(st) = cached_stoken.filter(|s| !s.trim().is_empty()) {
        st.to_string()
    } else {
        let token_resp = q_client
            .post("https://drive-pc.quark.cn/1/clouddrive/share/sharepage/token?pr=ucpro&fr=pc")
            .json(&json!({
                "pwd_id": pwd_id,
                "passcode": passcode
            }))
            .send()
            .await
            .map_err(|e| format!("请求夸克分享口令校验失败: {e}"))?;

        let body: Value = token_resp
            .json()
            .await
            .map_err(|e| format!("解析夸克口令响应失败: {e}"))?;
        let status = body.get("status").and_then(|v| v.as_i64()).unwrap_or(500);
        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if status != 200 || code != 0 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("分享已失效或需要提取码");
            if let Some(block) = check_compliance_block_in_message(msg) {
                return Err(block);
            }
            if passcode.is_empty() {
                return Err(format!("该夸克分享受提取码保护，请填写提取码后重试（{msg}）"));
            }
            return Err(format!("夸克分享校验未通过: {msg}"));
        }

        if let Some(t) = body.pointer("/data/title").and_then(|v| v.as_str()) {
            if !t.trim().is_empty() {
                title = t.trim().to_string();
            }
        }
        body.pointer("/data/stoken")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| "夸克接口未返回有效 stoken".to_string())?
    };

    let pdir = parent_fid
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "root")
        .unwrap_or("0");

    let detail_url = format!(
        "https://drive-pc.quark.cn/1/clouddrive/share/sharepage/detail?pr=ucpro&fr=pc&pwd_id={}&stoken={}&pdir_fid={}&force=0&_page=1&_size=200&_fetch_banner=0&_fetch_share=1&_fetch_total=1&_sort=file_type:asc,file_name:asc",
        percent_encode_component(pwd_id),
        percent_encode_component(&stoken),
        percent_encode_component(pdir)
    );

    let detail_resp = q_client
        .get(&detail_url)
        .send()
        .await
        .map_err(|e| format!("读取夸克分享文件列表失败: {e}"))?;
    let detail_body: Value = detail_resp
        .json()
        .await
        .map_err(|e| format!("解析夸克分享列表失败: {e}"))?;

    if detail_body.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        let msg = detail_body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("列目录失败");
        if let Some(block) = check_compliance_block_in_message(msg) {
            return Err(block);
        }
        return Err(format!("读取夸克分享目录失败: {msg}"));
    }

    if let Some(t) = detail_body
        .pointer("/data/share/title")
        .and_then(|v| v.as_str())
    {
        if !t.trim().is_empty() {
            title = t.trim().to_string();
        }
    }

    let mut items = Vec::new();
    if let Some(list) = detail_body.pointer("/data/list").and_then(|v| v.as_array()) {
        for raw in list {
            let fid = raw
                .get("fid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = raw
                .get("file_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if fid.is_empty() || name.is_empty() {
                continue;
            }
            let is_dir = raw
                .get("dir")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| raw.get("file_type").and_then(|v| v.as_i64()) == Some(0));
            let size = raw.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let fid_token = raw
                .get("share_fid_token")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let updated_ms = raw.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
            let updated_at = if updated_ms > 0 {
                chrono::DateTime::from_timestamp_millis(updated_ms)
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_default()
            } else {
                String::new()
            };

            items.push(ShareFileNode {
                id: fid,
                name,
                size,
                is_dir,
                updated_at,
                extra_token: fid_token,
                mime_type: String::new(),
            });
        }
    }

    Ok(ShareResolveResponse {
        kind: IngestLinkKind::QuarkShare,
        title,
        share_id: pwd_id.to_string(),
        session_token: stoken,
        current_parent_id: pdir.to_string(),
        items,
    })
}

async fn resolve_aliyun_share_dir(
    share_id: &str,
    passcode: &str,
    parent_file_id: Option<&str>,
    cached_share_token: Option<&str>,
) -> Result<ShareResolveResponse, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .user_agent(DESKTOP_UA)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("创建阿里云盘客户端失败: {e}"))?;

    let mut title = format!("阿里云盘分享 ({share_id})");
    if let Ok(anon_resp) = client
        .post("https://api.aliyundrive.com/adrive/v3/share_link/get_share_by_anonymous")
        .header(REFERER, "https://www.alipan.com/")
        .json(&json!({ "share_id": share_id }))
        .send()
        .await
    {
        if let Ok(anon_json) = anon_resp.json::<Value>().await {
            if let Some(name) = anon_json.get("share_name").and_then(|v| v.as_str()) {
                if !name.trim().is_empty() {
                    title = name.trim().to_string();
                }
            }
        }
    }

    let share_token = if let Some(st) = cached_share_token.filter(|s| !s.trim().is_empty()) {
        st.to_string()
    } else {
        let tok_resp = client
            .post("https://api.aliyundrive.com/v2/share_link/get_share_token")
            .header(REFERER, "https://www.alipan.com/")
            .json(&json!({
                "share_id": share_id,
                "share_pwd": passcode
            }))
            .send()
            .await
            .map_err(|e| format!("获取阿里云盘 share_token 失败: {e}"))?;

        let tok_json: Value = tok_resp
            .json()
            .await
            .map_err(|e| format!("解析阿里云盘 share_token 失败: {e}"))?;

        if let Some(st) = tok_json.get("share_token").and_then(|v| v.as_str()) {
            st.to_string()
        } else {
            let msg = tok_json
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("提取码错误或分享已失效");
            if let Some(block) = check_compliance_block_in_message(msg) {
                return Err(block);
            }
            return Err(format!("阿里云盘分享口令校验失败: {msg}"));
        }
    };

    let pdir = parent_file_id
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "0")
        .unwrap_or("root");

    let list_resp = client
        .post("https://api.aliyundrive.com/adrive/v3/file/list")
        .header(REFERER, "https://www.alipan.com/")
        .header("x-share-token", &share_token)
        .json(&json!({
            "share_id": share_id,
            "parent_file_id": pdir,
            "limit": 200,
            "all": false,
            "image_thumbnail_process": "image/resize,w_160/format,jpeg",
            "order_by": "name",
            "order_direction": "ASC"
        }))
        .send()
        .await
        .map_err(|e| format!("读取阿里云盘分享目录失败: {e}"))?;

    let list_json: Value = list_resp
        .json()
        .await
        .map_err(|e| format!("解析阿里云盘分享目录失败: {e}"))?;

    let Some(arr) = list_json.get("items").and_then(|v| v.as_array()) else {
        let msg = list_json
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("无法读取该分享目录");
        return Err(format!("阿里云盘分享列表返回异常: {msg}"));
    };

    let mut items = Vec::with_capacity(arr.len());
    for raw in arr {
        let fid = raw
            .get("file_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if fid.is_empty() || name.is_empty() {
            continue;
        }
        let is_dir = raw.get("type").and_then(|v| v.as_str()) == Some("folder");
        let size = raw.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let updated_at = raw
            .get("updated_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        items.push(ShareFileNode {
            id: fid,
            name,
            size,
            is_dir,
            updated_at,
            extra_token: String::new(),
            mime_type: raw
                .get("mime_type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }

    items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(ShareResolveResponse {
        kind: IngestLinkKind::AliyunShare,
        title,
        share_id: share_id.to_string(),
        session_token: share_token,
        current_parent_id: pdir.to_string(),
        items,
    })
}

async fn resolve_gdrive_share_dir(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    resolved_proxy: &ResolvedProxy,
    root_item_id: &str,
    parent_id: Option<&str>,
) -> Result<ShareResolveResponse, String> {
    let creds = find_any_gdrive_mount_creds(local_client, base_url, admin_token)
        .await?
        .ok_or_else(|| {
            "尚未接入 Google Drive，请先在顶栏「+ 网盘」完成 Google Drive 授权挂载后再解析分享链接"
                .to_string()
        })?;

    let g_client = build_google_http_client(resolved_proxy.effective_proxy.as_deref())?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;

    let target_id = parent_id
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "root" && *s != "0")
        .unwrap_or(root_item_id);

    let root_meta = get_gdrive_file_by_id(&g_client, &access_token, target_id).await?;
    let is_folder = root_meta.mime_type == "application/vnd.google-apps.folder";

    if !is_folder {
        // 单个分享文件或在线文档直接作为单条目返回
        let size = root_meta
            .size
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let node = ShareFileNode {
            id: root_meta.id.clone(),
            name: root_meta.name.clone(),
            size,
            is_dir: false,
            updated_at: root_meta.modified_time.unwrap_or_default(),
            extra_token: String::new(),
            mime_type: root_meta.mime_type,
        };
        return Ok(ShareResolveResponse {
            kind: IngestLinkKind::GdriveShare,
            title: root_meta.name,
            share_id: root_item_id.to_string(),
            session_token: "oauth_ready".to_string(),
            current_parent_id: target_id.to_string(),
            items: vec![node],
        });
    }

    let files = list_gdrive_folder_children(&g_client, &access_token, target_id).await?;
    let mut items: Vec<ShareFileNode> = files
        .into_iter()
        .map(|f| ShareFileNode {
            id: f.id,
            name: f.name,
            size: f
                .size
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
            is_dir: f.mime_type == "application/vnd.google-apps.folder",
            updated_at: f.modified_time.unwrap_or_default(),
            extra_token: String::new(),
            mime_type: f.mime_type,
        })
        .collect();

    items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(ShareResolveResponse {
        kind: IngestLinkKind::GdriveShare,
        title: root_meta.name,
        share_id: root_item_id.to_string(),
        session_token: "oauth_ready".to_string(),
        current_parent_id: target_id.to_string(),
        items,
    })
}

async fn list_gdrive_folder_children(
    g_client: &reqwest::Client,
    access_token: &str,
    folder_id: &str,
) -> Result<Vec<GDriveFileMeta>, String> {
    let q = format!(
        "'{}' in parents and trashed = false",
        escape_gdrive_query_literal(folder_id)
    );
    let mut all = Vec::new();
    let mut page_token: Option<String> = None;

    for _ in 0..10 {
        let mut url = Url::parse("https://www.googleapis.com/drive/v3/files")
            .map_err(|e| format!("构造 Google 列表 URL 失败: {e}"))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("q", &q)
                .append_pair(
                    "fields",
                    "nextPageToken,files(id,name,mimeType,size,modifiedTime,webViewLink,exportLinks,shortcutDetails)",
                )
                .append_pair("includeItemsFromAllDrives", "true")
                .append_pair("supportsAllDrives", "true")
                .append_pair("pageSize", "200");
            if let Some(ref pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }

        let resp = g_client
            .get(url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("列出 Google 分享文件夹内容失败: {e}"))?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Google 文件夹拒绝访问 ({st}): {txt}"));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 Google 文件夹响应失败: {e}"))?;
        if let Some(arr) = body.get("files").cloned() {
            let mut batch: Vec<GDriveFileMeta> = serde_json::from_value(arr).unwrap_or_default();
            all.append(&mut batch);
        }
        page_token = body
            .get("nextPageToken")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        if page_token.is_none() {
            break;
        }
    }

    Ok(all)
}

// ============================================================================
// 一键转存调度：同盘原生秒存 vs 跨盘 4MB 内存环形缓冲流式转存
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub async fn save_share_selection(
    transfer_engine: &Arc<TransferEngine>,
    kind: IngestLinkKind,
    share_id: String,
    passcode: String,
    session_token: String,
    selected_nodes: Vec<ShareFileNode>,
    target_dir: String,
    conflict_policy: ConflictPolicy,
) -> Result<ShareSaveSubmitResult, String> {
    if selected_nodes.is_empty() {
        return Err("请至少勾选一个要转存的文件或文件夹".to_string());
    }
    let clean_dst = normalize_cloud_path(&target_dir);
    if clean_dst == "/" {
        return Err("请选择具体的目标网盘目录（如 /quark、/aliyun 或 /gdrive）".to_string());
    }

    let dst_drive = CloudDriveKind::from_driver_or_path("", &clean_dst);
    let ol_mgr = transfer_engine.ol_manager_arc();
    let (local_client, base_url, admin_token, resolved_proxy, gdrive_ok, data_dir) = {
        let mut mgr = ol_mgr.lock().await;
        let (c, u, t) = mgr.client_and_credentials().await?;
        (
            c,
            u,
            t,
            mgr.resolved_proxy.clone(),
            mgr.gdrive_status.reachable,
            mgr.paths.data_dir.clone(),
        )
    };

    // 若源是 Google Drive 或目标是 Google Drive，先做 <1s VPN 快速预检
    if kind == IngestLinkKind::GdriveShare || dst_drive == CloudDriveKind::Gdrive {
        if !gdrive_ok && resolved_proxy.effective_proxy.is_none() {
            fast_verify_overseas_reachability(&resolved_proxy, false)
                .await
                .map_err(|_| OVERSEAS_UNREACHABLE_FAST_MSG.to_string())?;
        } else {
            fast_verify_overseas_reachability(&resolved_proxy, gdrive_ok).await?;
        }
    }

    match kind {
        IngestLinkKind::QuarkShare => {
            let creds =
                find_quark_creds(&local_client, &base_url, &admin_token, Some(&clean_dst)).await?;
            let same_quark = clean_dst == creds.mount_path
                || clean_dst.starts_with(&format!("{}/", creds.mount_path));

            if same_quark {
                let q_client = build_quark_http_client(&creds.cookie)?;
                let to_fid =
                    resolve_or_create_quark_path_fid(&q_client, &creds, &clean_dst).await?;
                quark_native_save_to_fid(
                    &q_client,
                    &share_id,
                    &session_token,
                    &selected_nodes,
                    &to_fid,
                )
                .await?;
                let _ = list_directory(&local_client, &base_url, &admin_token, &clean_dst, true)
                    .await;
                return Ok(ShareSaveSubmitResult {
                    mode: "native_instant".to_string(),
                    message: format!(
                        "已在夸克服务端毫秒级秒存 {} 项至 {}",
                        selected_nodes.len(),
                        clean_dst
                    ),
                    saved_count: selected_nodes.len(),
                    task_id: None,
                    queue_snapshot: None,
                });
            }

            // 跨网盘流式转存（夸克分享 -> 阿里云盘 / Google Drive）
            let total_est: u64 = selected_nodes.iter().map(|n| n.size).sum();
            let has_dir = selected_nodes.iter().any(|n| n.is_dir) || selected_nodes.len() > 1;
            let display = if selected_nodes.len() == 1 {
                selected_nodes[0].name.clone()
            } else {
                format!("夸克分享转存 ({} 项)", selected_nodes.len())
            };

            let runner = Arc::new(QuarkShareCrossCloudRunner {
                creds,
                pwd_id: share_id.clone(),
                stoken: session_token,
                nodes: selected_nodes.clone(),
                dst_dir: clean_dst.clone(),
                conflict_policy,
            });

            let (tid, snap) = transfer_engine
                .enqueue_external_job(
                    display,
                    format!("pan.quark.cn/s/{share_id}"),
                    clean_dst,
                    CloudDriveKind::Quark,
                    total_est,
                    has_dir,
                    selected_nodes.len(),
                    conflict_policy,
                    runner,
                )
                .await?;

            Ok(ShareSaveSubmitResult {
                mode: "queued_stream".to_string(),
                message: "已加入跨网盘零落盘流式转存队列".to_string(),
                saved_count: selected_nodes.len(),
                task_id: Some(tid),
                queue_snapshot: Some(snap),
            })
        }

        IngestLinkKind::AliyunShare => {
            let ali_creds = find_aliyun_creds(&local_client, &base_url, &admin_token).await?;
            let same_aliyun = ali_creds
                .as_ref()
                .map(|c| {
                    clean_dst == c.mount_path
                        || clean_dst.starts_with(&format!("{}/", c.mount_path))
                })
                .unwrap_or(false);

            // 若目标在阿里云盘且当前凭证支持原生 Web 秒存，优先尝试服务端秒存
            if same_aliyun {
                if let Some(ref c) = ali_creds {
                    if let Ok(cnt) = try_aliyun_native_save(
                        &c.refresh_token,
                        &c.mount_path,
                        &share_id,
                        &session_token,
                        &selected_nodes,
                        &clean_dst,
                    )
                    .await
                    {
                        let _ = list_directory(
                            &local_client,
                            &base_url,
                            &admin_token,
                            &clean_dst,
                            true,
                        )
                        .await;
                        return Ok(ShareSaveSubmitResult {
                            mode: "native_instant".to_string(),
                            message: format!("已在阿里云盘服务端极速转存 {cnt} 项至 {clean_dst}"),
                            saved_count: cnt,
                            task_id: None,
                            queue_snapshot: None,
                        });
                    }
                }
            }

            // 跨盘（或 OpenAPI 挂载模式下同盘流式转存）：通过 OpenList 临时只读沙箱挂载 AliyundriveShare 或直链流式写入
            let total_est: u64 = selected_nodes.iter().map(|n| n.size).sum();
            let has_dir = selected_nodes.iter().any(|n| n.is_dir) || selected_nodes.len() > 1;
            let display = if selected_nodes.len() == 1 {
                selected_nodes[0].name.clone()
            } else {
                format!("阿里云盘分享转存 ({} 项)", selected_nodes.len())
            };

            let runner = Arc::new(AliyunShareStreamRunner {
                share_id: share_id.clone(),
                passcode,
                share_token: session_token,
                refresh_token: ali_creds.map(|c| c.refresh_token).unwrap_or_default(),
                nodes: selected_nodes.clone(),
                dst_dir: clean_dst.clone(),
                conflict_policy,
            });

            let (tid, snap) = transfer_engine
                .enqueue_external_job(
                    display,
                    format!("alipan.com/s/{share_id}"),
                    clean_dst,
                    CloudDriveKind::Aliyun,
                    total_est,
                    has_dir,
                    selected_nodes.len(),
                    conflict_policy,
                    runner,
                )
                .await?;

            Ok(ShareSaveSubmitResult {
                mode: "queued_stream".to_string(),
                message: "已加入跨盘 4MB 内存环形缓冲流式转存队列".to_string(),
                saved_count: selected_nodes.len(),
                task_id: Some(tid),
                queue_snapshot: Some(snap),
            })
        }

        IngestLinkKind::GdriveShare => {
            let creds = find_any_gdrive_mount_creds(&local_client, &base_url, &admin_token)
                .await?
                .ok_or_else(|| "尚未挂载 Google Drive，无法转存 Google Drive 分享内容".to_string())?;

            let same_gdrive = clean_dst == creds.mount_path
                || clean_dst.starts_with(&format!("{}/", creds.mount_path));

            if same_gdrive {
                let g_client = build_google_http_client(resolved_proxy.effective_proxy.as_deref())?;
                let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;
                let target_folder_id =
                    resolve_or_create_gdrive_path_id(&g_client, &access_token, &creds, &clean_dst)
                        .await?;
                let mut copied = 0usize;
                for node in &selected_nodes {
                    copied += gdrive_server_side_copy_recursive(
                        &g_client,
                        &access_token,
                        node,
                        &target_folder_id,
                    )
                    .await?;
                }
                let _ = list_directory(&local_client, &base_url, &admin_token, &clean_dst, true)
                    .await;
                return Ok(ShareSaveSubmitResult {
                    mode: "native_instant".to_string(),
                    message: format!("已在 Google Drive 云端直存 {copied} 个文件至 {clean_dst}"),
                    saved_count: copied,
                    task_id: None,
                    queue_snapshot: None,
                });
            }

            // 跨盘流式转存（Google Drive -> 夸克网盘 / 阿里云盘，自动复用 cloud_export.rs 导出 .gdoc/.gsheet/.gslides/Shortcut）
            let total_est: u64 = selected_nodes.iter().map(|n| n.size).sum();
            let has_dir = selected_nodes.iter().any(|n| n.is_dir) || selected_nodes.len() > 1;
            let display = if selected_nodes.len() == 1 {
                selected_nodes[0].name.clone()
            } else {
                format!("Google Drive 分享转存 ({} 项)", selected_nodes.len())
            };

            let runner = Arc::new(GDriveShareCrossCloudRunner {
                creds,
                effective_proxy: resolved_proxy.effective_proxy.clone(),
                nodes: selected_nodes.clone(),
                dst_dir: clean_dst.clone(),
                conflict_policy,
            });

            let (tid, snap) = transfer_engine
                .enqueue_external_job(
                    display,
                    format!("drive.google.com/{share_id}"),
                    clean_dst,
                    CloudDriveKind::Gdrive,
                    total_est,
                    has_dir,
                    selected_nodes.len(),
                    conflict_policy,
                    runner,
                )
                .await?;

            Ok(ShareSaveSubmitResult {
                mode: "queued_stream".to_string(),
                message: "已加入跨网盘流式转存队列（在线文档自动无损导出）".to_string(),
                saved_count: selected_nodes.len(),
                task_id: Some(tid),
                queue_snapshot: Some(snap),
            })
        }

        IngestLinkKind::BaiduShare => {
            let stored = crate::baidu_transfer::load_stored_baidu_auth(&data_dir).ok_or_else(|| {
                "尚未授权百度网盘登录态，请先点击「登录百度网盘给权限」完成一键登录（默认仅在后台保活供解析转存，不占用主页显示）"
                    .to_string()
            })?;

            let total_est: u64 = selected_nodes.iter().map(|n| n.size).sum();
            let has_dir = selected_nodes.iter().any(|n| n.is_dir) || selected_nodes.len() > 1;
            let display = if selected_nodes.len() == 1 {
                selected_nodes[0].name.clone()
            } else {
                format!("百度分享转存 ({} 项)", selected_nodes.len())
            };

            let runner = Arc::new(crate::baidu_transfer::BaiduShareCrossCloudRunner {
                cookie: stored.cookie,
                share_id: share_id.clone(),
                session_token,
                nodes: selected_nodes.clone(),
                dst_dir: clean_dst.clone(),
                conflict_policy,
            });

            let (tid, snap) = transfer_engine
                .enqueue_external_job(
                    display,
                    format!("pan.baidu.com/s/{share_id}"),
                    clean_dst,
                    CloudDriveKind::Baidu,
                    total_est,
                    has_dir,
                    selected_nodes.len(),
                    conflict_policy,
                    runner,
                )
                .await?;

            Ok(ShareSaveSubmitResult {
                mode: "queued_stream".to_string(),
                message: "已加入百度分享跨网盘高速流式转存队列".to_string(),
                saved_count: selected_nodes.len(),
                task_id: Some(tid),
                queue_snapshot: Some(snap),
            })
        }

        IngestLinkKind::VideoUrl => Err("视频链接请使用视频入盘通道".to_string()),
    }
}

// ============================================================================
// 夸克同盘秒存 & 跨盘流式转存实现
// ============================================================================

async fn resolve_or_create_quark_path_fid(
    q_client: &reqwest::Client,
    creds: &QuarkMountCreds,
    target_cloud_path: &str,
) -> Result<String, String> {
    let rel = target_cloud_path
        .strip_prefix(&creds.mount_path)
        .unwrap_or("")
        .trim_matches('/');
    if rel.is_empty() {
        return Ok(creds.root_folder_id.clone());
    }

    let mut current_fid = creds.root_folder_id.clone();
    for raw_seg in rel.split('/').filter(|s| !s.is_empty()) {
        let seg = sanitize_cross_cloud_name(raw_seg);
        let sort_url = format!(
            "https://drive-pc.quark.cn/1/clouddrive/file/sort?pr=ucpro&fr=pc&pdir_fid={}&_page=1&_size=200&_fetch_total=0&_sort=file_type:asc,file_name:asc",
            percent_encode_component(&current_fid)
        );
        let resp = q_client
            .get(&sort_url)
            .send()
            .await
            .map_err(|e| format!("查询夸克目标目录失败: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析夸克目标目录响应失败: {e}"))?;

        let mut found_fid = None;
        if let Some(list) = body.pointer("/data/list").and_then(|v| v.as_array()) {
            for item in list {
                let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false)
                    || item.get("file_type").and_then(|v| v.as_i64()) == Some(0);
                let fname = item.get("file_name").and_then(|v| v.as_str()).unwrap_or("");
                if is_dir && fname.eq_ignore_ascii_case(&seg) {
                    found_fid = item
                        .get("fid")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    break;
                }
            }
        }

        if let Some(fid) = found_fid {
            current_fid = fid;
        } else {
            let mk_resp = q_client
                .post("https://drive-pc.quark.cn/1/clouddrive/file?pr=ucpro&fr=pc")
                .json(&json!({
                    "pdir_fid": current_fid,
                    "file_name": seg,
                    "dir_path": "",
                    "dir_init_lock": false
                }))
                .send()
                .await
                .map_err(|e| format!("在夸克网盘创建目录「{seg}」失败: {e}"))?;
            let mk_body: Value = mk_resp
                .json()
                .await
                .map_err(|e| format!("解析夸克建目录响应失败: {e}"))?;
            current_fid = mk_body
                .pointer("/data/fid")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .ok_or_else(|| format!("创建夸克目录「{seg}」未返回 fid: {mk_body}"))?;
        }
    }

    Ok(current_fid)
}

async fn quark_native_save_to_fid(
    q_client: &reqwest::Client,
    pwd_id: &str,
    stoken: &str,
    nodes: &[ShareFileNode],
    to_pdir_fid: &str,
) -> Result<(), String> {
    let fid_list: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let token_list: Vec<&str> = nodes.iter().map(|n| n.extra_token.as_str()).collect();

    let save_resp = q_client
        .post("https://drive-pc.quark.cn/1/clouddrive/share/sharepage/save?pr=ucpro&fr=pc")
        .json(&json!({
            "fid_list": fid_list,
            "fid_token_list": token_list,
            "to_pdir_fid": to_pdir_fid,
            "pwd_id": pwd_id,
            "stoken": stoken,
            "pdir_fid": "0",
            "scene": "link"
        }))
        .send()
        .await
        .map_err(|e| format!("提交夸克原生转存请求失败: {e}"))?;

    let save_body: Value = save_resp
        .json()
        .await
        .map_err(|e| format!("解析夸克转存响应失败: {e}"))?;

    if save_body.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        let msg = save_body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("夸克服务端拒绝转存");
        return Err(format!("夸克转存失败: {msg}"));
    }

    let Some(task_id) = save_body.pointer("/data/task_id").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    if task_id.is_empty() {
        return Ok(());
    }

    for retry_idx in 0..35 {
        tokio::time::sleep(Duration::from_millis(380)).await;
        let poll_url = format!(
            "https://drive-pc.quark.cn/1/clouddrive/task?pr=ucpro&fr=pc&task_id={}&retry_index={retry_idx}",
            percent_encode_component(task_id)
        );
        if let Ok(r) = q_client.get(&poll_url).send().await {
            if let Ok(b) = r.json::<Value>().await {
                let st = b.pointer("/data/status").and_then(|v| v.as_i64()).unwrap_or(0);
                if st == 2 {
                    return Ok(());
                }
                if st == 3 || b.get("code").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
                    let msg = b
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("夸克转存任务失败（请检查网盘剩余容量）");
                    return Err(msg.to_string());
                }
            }
        }
    }

    Ok(())
}

struct QuarkShareCrossCloudRunner {
    creds: QuarkMountCreds,
    pwd_id: String,
    stoken: String,
    nodes: Vec<ShareFileNode>,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
}

impl ExternalJobRunner for QuarkShareCrossCloudRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let q_client = build_quark_http_client(&self.creds.cookie)?;
            let staging_folder_name = format!(".cg_share_tmp_{}", rand::random::<u32>());
            let staging_cloud_path =
                join_cloud_path(&self.creds.mount_path, &staging_folder_name);

            let staging_fid =
                resolve_or_create_quark_path_fid(&q_client, &self.creds, &staging_cloud_path)
                    .await?;

            let save_res = quark_native_save_to_fid(
                &q_client,
                &self.pwd_id,
                &self.stoken,
                &self.nodes,
                &staging_fid,
            )
            .await;

            if let Err(e) = save_res {
                // 清理空临时目录后返回错误
                let _ = cleanup_openlist_staging_dir(
                    engine,
                    &self.creds.mount_path,
                    &staging_folder_name,
                )
                .await;
                return Err(e);
            }

            let stream_res = stream_openlist_tree_to_target(
                engine,
                task_id,
                &staging_cloud_path,
                &self.dst_dir,
                self.conflict_policy,
                &mut ctrl_rx,
            )
            .await;

            // 无论成功或中止，立即清理夸克网盘中的临时中转文件夹
            let _ = cleanup_openlist_staging_dir(
                engine,
                &self.creds.mount_path,
                &staging_folder_name,
            )
            .await;

            stream_res?;
            engine
                .update_external_progress(
                    task_id,
                    None,
                    None,
                    Some(0),
                    Some(TransferTaskState::Completed),
                    None,
                    None,
                    None,
                    Some(true),
                    true,
                )
                .await;
            Ok(TransferTaskState::Completed)
        })
    }
}

async fn cleanup_openlist_staging_dir(
    engine: &Arc<TransferEngine>,
    mount_root: &str,
    staging_name: &str,
) -> Result<(), String> {
    let ol_mgr = engine.ol_manager_arc();
    let (client, base_url, token) = {
        let mut mgr = ol_mgr.lock().await;
        mgr.client_and_credentials().await?
    };
    let _ = list_directory(&client, &base_url, &token, mount_root, true).await;
    remove_entries(
        &client,
        &base_url,
        &token,
        mount_root,
        vec![staging_name.to_string()],
    )
    .await
}

async fn stream_openlist_tree_to_target(
    engine: &Arc<TransferEngine>,
    task_id: &str,
    src_root: &str,
    dst_root: &str,
    conflict_policy: ConflictPolicy,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<(), String> {
    let ol_mgr = engine.ol_manager_arc();
    let (client, base_url, token) = {
        let mut mgr = ol_mgr.lock().await;
        mgr.client_and_credentials().await?
    };

    // 递归收集所有待传输子文件 `(src_file_path, dst_parent_dir, file_name, size, stream_url)`
    let mut stack = vec![(src_root.to_string(), dst_root.to_string())];
    let mut files = Vec::new();

    while let Some((cur_src, cur_dst)) = stack.pop() {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        let listing = list_directory(&client, &base_url, &token, &cur_src, true).await?;
        engine.ensure_remote_dir_recursive(&cur_dst).await?;
        for entry in listing.items {
            if entry.is_dir {
                let next_dst = join_cloud_path(&cur_dst, &sanitize_cross_cloud_name(&entry.name));
                stack.push((entry.full_path, next_dst));
            } else {
                files.push((
                    entry.full_path,
                    cur_dst.clone(),
                    entry.name,
                    entry.size,
                    entry.stream_url,
                ));
            }
        }
    }

    let total_bytes: u64 = files.iter().map(|f| f.3).sum();
    let total_count = files.len().max(1);
    engine
        .update_external_progress(
            task_id,
            Some(total_bytes),
            Some(0),
            None,
            Some(TransferTaskState::Transferring),
            Some(0),
            Some(total_count),
            None,
            None,
            true,
        )
        .await;

    let stream_client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("构建流传输客户端失败: {e}"))?;

    let mut base_done = 0u64;
    for (idx, (_src_path, target_parent, fname, fsize, dl_url)) in files.into_iter().enumerate() {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        let resp = stream_client
            .get(&dl_url)
            .header("Authorization", &token)
            .send()
            .await
            .map_err(|e| format!("打开源流失败 ({fname}): {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("读取源流返回异常 HTTP {} ({fname})", resp.status()));
        }

        if let Some((_, actual_uploaded)) = engine
            .stream_http_response_to_cloud_verified(
                task_id,
                resp,
                Some(fsize),
                &target_parent,
                &fname,
                conflict_policy,
                base_done,
                ctrl_rx,
            )
            .await?
        {
            base_done += actual_uploaded;
        }

        engine
            .update_external_progress(
                task_id,
                None,
                Some(base_done),
                None,
                None,
                Some(idx + 1),
                Some(total_count),
                None,
                None,
                true,
            )
            .await;
    }

    Ok(())
}

// ============================================================================
// 阿里云盘同盘秒存 & 跨盘流式转存实现
// ============================================================================

async fn try_aliyun_native_save(
    refresh_token: &str,
    mount_path: &str,
    _share_id: &str,
    share_token: &str,
    nodes: &[ShareFileNode],
    target_cloud_path: &str,
) -> Result<usize, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .user_agent(DESKTOP_UA)
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;

    let auth_resp = client
        .post("https://auth.aliyundrive.com/v2/account/token")
        .json(&json!({
            "refresh_token": refresh_token,
            "grant_type": "refresh_token"
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !auth_resp.status().is_success() {
        return Err("当前为 OpenAPI 令牌，改走流式转存通道".to_string());
    }
    let auth_json: Value = auth_resp.json().await.map_err(|e| e.to_string())?;
    let access_token = auth_json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "未返回 Web access_token".to_string())?;
    let drive_id = auth_json
        .get("resource_drive_id")
        .or_else(|| auth_json.get("default_drive_id"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "未返回 drive_id".to_string())?;

    // 解析目标目录 file_id
    let rel = target_cloud_path
        .strip_prefix(mount_path)
        .unwrap_or("")
        .trim_matches('/');
    let mut to_parent_id = "root".to_string();
    for raw_seg in rel.split('/').filter(|s| !s.is_empty()) {
        let seg = sanitize_cross_cloud_name(raw_seg);
        let mk_resp = client
            .post("https://api.aliyundrive.com/adrive/v2/file/createWithFolders")
            .bearer_auth(access_token)
            .json(&json!({
                "drive_id": drive_id,
                "parent_file_id": to_parent_id,
                "name": seg,
                "check_name_mode": "refuse",
                "type": "folder"
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let mk_json: Value = mk_resp.json().await.map_err(|e| e.to_string())?;
        to_parent_id = mk_json
            .get("file_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "定位阿里云盘目标文件夹失败".to_string())?
            .to_string();
    }

    let requests: Vec<Value> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            json!({
                "body": {
                    "file_id": n.id,
                    "share_id": _share_id,
                    "auto_rename": true,
                    "to_parent_file_id": to_parent_id,
                    "to_drive_id": drive_id
                },
                "headers": { "Content-Type": "application/json" },
                "id": format!("{i}"),
                "method": "POST",
                "url": "/file/copy"
            })
        })
        .collect();

    let batch_resp = client
        .post("https://api.aliyundrive.com/adrive/v4/batch")
        .bearer_auth(access_token)
        .header("x-share-token", share_token)
        .json(&json!({
            "requests": requests,
            "resource": "file"
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !batch_resp.status().is_success() {
        return Err("阿里云盘批量秒存返回非 200".to_string());
    }
    Ok(nodes.len())
}

struct AliyunShareStreamRunner {
    share_id: String,
    passcode: String,
    share_token: String,
    refresh_token: String,
    nodes: Vec<ShareFileNode>,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
}

impl ExternalJobRunner for AliyunShareStreamRunner {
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
            let (local_client, base_url, admin_token) = {
                let mut mgr = ol_mgr.lock().await;
                mgr.client_and_credentials().await?
            };

            // 挂载临时只读 AliyundriveShare 沙箱源，利用内嵌 OpenList 驱动统一拉流
            let temp_mount = format!("/__cg_alishare_{}", rand::random::<u32>());
            let create_resp = local_client
                .post(format!("{base_url}/api/admin/storage/create"))
                .header("Authorization", &admin_token)
                .json(&json!({
                    "mount_path": temp_mount,
                    "order": 999,
                    "remark": "Temp Aliyun Share Ingest",
                    "cache_expiration": 1,
                    "web_proxy": true,
                    "webdav_policy": "native_proxy",
                    "driver": "AliyundriveShare",
                    "addition": json!({
                        "refresh_token": self.refresh_token,
                        "share_id": self.share_id,
                        "share_pwd": self.passcode,
                        "root_folder_id": "root",
                        "order_by": "name",
                        "order_direction": "ASC"
                    }).to_string(),
                    "disabled": false,
                    "enable_sign": true,
                    "disable_index": true,
                    "seed_policy": "inherit"
                }))
                .send()
                .await;

            let mut mounted_id: Option<i64> = None;
            if let Ok(r) = create_resp {
                if let Ok(b) = r.json::<Value>().await {
                    if b.get("code").and_then(|v| v.as_i64()) == Some(200) {
                        mounted_id = b.pointer("/data/id").and_then(|v| v.as_i64());
                        if mounted_id.is_none() {
                            if let Ok(list) =
                                crate::storage::list_mounted_drives(&local_client, &base_url, &admin_token)
                                    .await
                            {
                                mounted_id = list
                                    .into_iter()
                                    .find(|d| d.mount_path == temp_mount)
                                    .map(|d| d.id);
                            }
                        }
                    }
                }
            }

            if let Some(mid) = mounted_id {
                let res = async {
                    let mut done_bytes = 0u64;
                    let total_nodes = self.nodes.len().max(1);
                    for (idx, node) in self.nodes.iter().enumerate() {
                        engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                        let src_item_path = join_cloud_path(&temp_mount, &node.name);
                        if node.is_dir {
                            let target_sub =
                                join_cloud_path(&self.dst_dir, &sanitize_cross_cloud_name(&node.name));
                            stream_openlist_tree_to_target(
                                engine,
                                task_id,
                                &src_item_path,
                                &target_sub,
                                self.conflict_policy,
                                &mut ctrl_rx,
                            )
                            .await?;
                        } else {
                            let listing = list_directory(
                                &local_client,
                                &base_url,
                                &admin_token,
                                &temp_mount,
                                false,
                            )
                            .await?;
                            let matched = listing
                                .items
                                .into_iter()
                                .find(|i| i.name == node.name)
                                .ok_or_else(|| format!("未在分享根目录找到文件 {}", node.name))?;
                            let dl_resp = local_client
                                .get(&matched.stream_url)
                                .header("Authorization", &admin_token)
                                .send()
                                .await
                                .map_err(|e| format!("拉取阿里云盘分享文件流失败: {e}"))?;
                            if !dl_resp.status().is_success() {
                                return Err(format!(
                                    "读取阿里云盘分享流被拒绝 (HTTP {})",
                                    dl_resp.status()
                                ));
                            }
                            if let Some((_, up)) = engine
                                .stream_http_response_to_cloud_verified(
                                    task_id,
                                    dl_resp,
                                    Some(matched.size),
                                    &self.dst_dir,
                                    &matched.name,
                                    self.conflict_policy,
                                    done_bytes,
                                    &mut ctrl_rx,
                                )
                                .await?
                            {
                                done_bytes += up;
                            }
                        }
                        engine
                            .update_external_progress(
                                task_id,
                                None,
                                None,
                                None,
                                None,
                                Some(idx + 1),
                                Some(total_nodes),
                                None,
                                None,
                                true,
                            )
                            .await;
                    }
                    Ok::<(), String>(())
                }
                .await;

                // 立即卸载清理临时挂载
                let _ = crate::storage::delete_mounted_drive(
                    &local_client,
                    &base_url,
                    &admin_token,
                    mid,
                )
                .await;

                res?;
                engine
                    .update_external_progress(
                        task_id,
                        None,
                        None,
                        Some(0),
                        Some(TransferTaskState::Completed),
                        None,
                        None,
                        None,
                        Some(true),
                        true,
                    )
                    .await;
                return Ok(TransferTaskState::Completed);
            }

            let _ = &self.share_token;
            Err("跨盘流式拉取阿里云盘分享需提供有效的阿里云盘 Web 刷新令牌（请确认已在「+ 网盘」中接入阿里云盘）".to_string())
        })
    }
}

// ============================================================================
// Google Drive 同盘云端秒存 & 跨盘无损导出流式转存实现
// ============================================================================

async fn resolve_or_create_gdrive_path_id(
    g_client: &reqwest::Client,
    access_token: &str,
    creds: &crate::cloud_export::GoogleDriveMountCreds,
    target_cloud_path: &str,
) -> Result<String, String> {
    let rel = target_cloud_path
        .strip_prefix(&creds.mount_path)
        .unwrap_or("")
        .trim_matches('/');
    if rel.is_empty() {
        return Ok(creds.root_folder_id.clone());
    }

    let mut current_id = creds.root_folder_id.clone();
    for raw_seg in rel.split('/').filter(|s| !s.is_empty()) {
        let seg = sanitize_cross_cloud_name(raw_seg);
        let q = format!(
            "'{}' in parents and name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
            escape_gdrive_query_literal(&current_id),
            escape_gdrive_query_literal(&seg)
        );
        let mut url = Url::parse("https://www.googleapis.com/drive/v3/files")
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("q", &q)
            .append_pair("fields", "files(id,name)")
            .append_pair("includeItemsFromAllDrives", "true")
            .append_pair("supportsAllDrives", "true")
            .append_pair("pageSize", "5");

        let resp = g_client
            .get(url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("定位 Google Drive 目录失败: {e}"))?;
        let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if let Some(found_id) = body
            .pointer("/files/0/id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            current_id = found_id.to_string();
        } else {
            let mk_resp = g_client
                .post("https://www.googleapis.com/drive/v3/files?supportsAllDrives=true")
                .bearer_auth(access_token)
                .json(&json!({
                    "name": seg,
                    "mimeType": "application/vnd.google-apps.folder",
                    "parents": [current_id]
                }))
                .send()
                .await
                .map_err(|e| format!("创建 Google Drive 目录「{seg}」失败: {e}"))?;
            let mk_body: Value = mk_resp
                .json()
                .await
                .map_err(|e| format!("解析 Google Drive 建目录响应失败: {e}"))?;
            current_id = mk_body
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("创建 Google Drive 目录未返回 id: {mk_body}"))?
                .to_string();
        }
    }

    Ok(current_id)
}

fn gdrive_server_side_copy_recursive<'a>(
    g_client: &'a reqwest::Client,
    access_token: &'a str,
    node: &'a ShareFileNode,
    target_parent_id: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<usize, String>> + Send + 'a>> {
    Box::pin(async move {
        if node.is_dir {
            let safe_folder = sanitize_cross_cloud_name(&node.name);
            let mk_resp = g_client
                .post("https://www.googleapis.com/drive/v3/files?supportsAllDrives=true")
                .bearer_auth(access_token)
                .json(&json!({
                    "name": safe_folder,
                    "mimeType": "application/vnd.google-apps.folder",
                    "parents": [target_parent_id]
                }))
                .send()
                .await
                .map_err(|e| format!("创建目标子文件夹失败: {e}"))?;
            let mk_body: Value = mk_resp.json().await.map_err(|e| e.to_string())?;
            let sub_parent_id = mk_body
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "新建 Google 子文件夹缺少 id".to_string())?
                .to_string();

            let children = list_gdrive_folder_children(g_client, access_token, &node.id).await?;
            let mut count = 0usize;
            for child in children {
                let child_node = ShareFileNode {
                    id: child.id,
                    name: child.name,
                    size: child
                        .size
                        .as_deref()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0),
                    is_dir: child.mime_type == "application/vnd.google-apps.folder",
                    updated_at: child.modified_time.unwrap_or_default(),
                    extra_token: String::new(),
                    mime_type: child.mime_type,
                };
                count += gdrive_server_side_copy_recursive(
                    g_client,
                    access_token,
                    &child_node,
                    &sub_parent_id,
                )
                .await?;
            }
            Ok(count)
        } else {
            let copy_url = format!(
                "https://www.googleapis.com/drive/v3/files/{}/copy?supportsAllDrives=true",
                percent_encode_component(&node.id)
            );
            let resp = g_client
                .post(&copy_url)
                .bearer_auth(access_token)
                .json(&json!({
                    "name": node.name,
                    "parents": [target_parent_id]
                }))
                .send()
                .await
                .map_err(|e| format!("Google Drive 云端复制请求失败 ({}): {e}", node.name))?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Err(format!(
                    "Google Drive 云端复制「{}」被拒绝 ({st}): {txt}",
                    node.name
                ));
            }
            Ok(1)
        }
    })
}

struct GDriveShareCrossCloudRunner {
    creds: crate::cloud_export::GoogleDriveMountCreds,
    effective_proxy: Option<String>,
    nodes: Vec<ShareFileNode>,
    dst_dir: String,
    conflict_policy: ConflictPolicy,
}

impl ExternalJobRunner for GDriveShareCrossCloudRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let g_client = build_google_http_client(self.effective_proxy.as_deref())?;
            let access_token = obtain_gdrive_access_token(&g_client, &self.creds).await?;

            // 递归展开选中的所有 Google Drive 分享项 -> `(GDriveFileMeta, dst_parent_dir)`
            let mut flat_files: Vec<(GDriveFileMeta, String)> = Vec::new();
            let mut dir_stack: Vec<(String, String)> = Vec::new();

            for node in &self.nodes {
                engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                if node.is_dir {
                    let sub_dst =
                        join_cloud_path(&self.dst_dir, &sanitize_cross_cloud_name(&node.name));
                    engine.ensure_remote_dir_recursive(&sub_dst).await?;
                    dir_stack.push((node.id.clone(), sub_dst));
                } else {
                    let meta = get_gdrive_file_by_id(&g_client, &access_token, &node.id).await?;
                    flat_files.push((meta, self.dst_dir.clone()));
                }
            }

            while let Some((folder_id, cur_dst)) = dir_stack.pop() {
                engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                let children =
                    list_gdrive_folder_children(&g_client, &access_token, &folder_id).await?;
                for child in children {
                    if child.mime_type == "application/vnd.google-apps.folder" {
                        let next_dst =
                            join_cloud_path(&cur_dst, &sanitize_cross_cloud_name(&child.name));
                        engine.ensure_remote_dir_recursive(&next_dst).await?;
                        dir_stack.push((child.id, next_dst));
                    } else {
                        flat_files.push((child, cur_dst.clone()));
                    }
                }
            }

            let est_total: u64 = flat_files
                .iter()
                .filter_map(|(m, _)| m.size.as_deref()?.parse::<u64>().ok())
                .sum();
            let total_files = flat_files.len().max(1);

            engine
                .update_external_progress(
                    task_id,
                    Some(est_total),
                    Some(0),
                    None,
                    Some(TransferTaskState::Transferring),
                    Some(0),
                    Some(total_files),
                    None,
                    None,
                    true,
                )
                .await;

            let mut done_bytes = 0u64;
            for (idx, (meta, target_parent)) in flat_files.into_iter().enumerate() {
                engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                let orig_name = meta.name.clone();
                // 直接复用 cloud_export.rs 全格式无损导出能力（.gdoc/.gsheet/.gslides/Shortcut/二进制大文件）
                let prepared = prepare_gdrive_meta_for_transfer(
                    &g_client,
                    &access_token,
                    meta,
                    Some(&orig_name),
                )
                .await?;

                match prepared {
                    PreparedSpecialSource::InMemoryConverted {
                        final_file_name,
                        bytes,
                    } => {
                        if let Some((_, up)) = engine
                            .upload_prepared_bytes_verified(
                                task_id,
                                &target_parent,
                                &final_file_name,
                                bytes,
                                self.conflict_policy,
                                done_bytes,
                            )
                            .await?
                        {
                            done_bytes += up;
                        }
                    }
                    PreparedSpecialSource::DirectBinaryStream {
                        final_file_name,
                        response,
                        exact_size,
                    } => {
                        if let Some((_, up)) = engine
                            .stream_http_response_to_cloud_verified(
                                task_id,
                                response,
                                Some(exact_size),
                                &target_parent,
                                &final_file_name,
                                self.conflict_policy,
                                done_bytes,
                                &mut ctrl_rx,
                            )
                            .await?
                        {
                            done_bytes += up;
                        }
                    }
                }

                engine
                    .update_external_progress(
                        task_id,
                        None,
                        Some(done_bytes),
                        None,
                        None,
                        Some(idx + 1),
                        Some(total_files),
                        None,
                        None,
                        true,
                    )
                    .await;
            }

            engine
                .update_external_progress(
                    task_id,
                    Some(done_bytes),
                    Some(done_bytes),
                    Some(0),
                    Some(TransferTaskState::Completed),
                    Some(total_files),
                    Some(total_files),
                    None,
                    Some(true),
                    true,
                )
                .await;

            Ok(TransferTaskState::Completed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_quark_aliyun_gdrive_and_video_links() {
        // 1. 夸克带中文口令与提取码
        let q = classify_ingest_input(
            "我用夸克网盘分享了「BBC英语六分钟」，点击链接即可保存。链接：https://pan.quark.cn/s/3a9b8c7d6e5f 提取码：88A9",
            None,
        )
        .unwrap();
        assert_eq!(q.kind, IngestLinkKind::QuarkShare);
        assert_eq!(q.share_id, "3a9b8c7d6e5f");
        assert_eq!(q.passcode, "88A9");
        assert!(!q.is_overseas);

        // 2. 阿里云盘子目录分享与提取码
        let ali = classify_ingest_input(
            "分享给你 https://www.alipan.com/s/Xyz123Abc/folder/6500112233 访问码: k9p2，快来看看",
            None,
        )
        .unwrap();
        assert_eq!(ali.kind, IngestLinkKind::AliyunShare);
        assert_eq!(ali.share_id, "Xyz123Abc");
        assert_eq!(ali.folder_id_hint.as_deref(), Some("6500112233"));
        assert_eq!(ali.passcode, "k9p2");
        assert!(!ali.is_overseas);

        // 3. Google Drive 文件夹与在线文档分享
        let gd_folder = classify_ingest_input(
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOpQrStUvWxYz?usp=sharing",
            None,
        )
        .unwrap();
        assert_eq!(gd_folder.kind, IngestLinkKind::GdriveShare);
        assert_eq!(gd_folder.share_id, "1AbCdEfGhIjKlMnOpQrStUvWxYz");
        assert!(gd_folder.is_overseas);

        let gd_doc = classify_ingest_input(
            "https://docs.google.com/document/d/1DocId987654321/edit?usp=sharing",
            None,
        )
        .unwrap();
        assert_eq!(gd_doc.kind, IngestLinkKind::GdriveShare);
        assert_eq!(gd_doc.share_id, "1DocId987654321");

        // 4. 视频学习网站链接（海外 BBC / YouTube vs 国内 Bilibili）
        let bbc = classify_ingest_input(
            "https://www.bbc.co.uk/learningenglish/english/features/6-minute-english_2026/ep-260101",
            None,
        )
        .unwrap();
        assert_eq!(bbc.kind, IngestLinkKind::VideoUrl);
        assert!(bbc.is_overseas);

        let bili = classify_ingest_input(
            "【英语听力】https://www.bilibili.com/video/BV1xx411c7mD/?spm_id_from=333",
            None,
        )
        .unwrap();
        assert_eq!(bili.kind, IngestLinkKind::VideoUrl);
        assert!(!bili.is_overseas);

        // 5. 抖音口令混合文本提取 + modal_id 规范化 + TikTok / Pornhub 海外分流识别
        let dy_short = classify_ingest_input(
            "7.53 复制打开抖音，看看【测试作品】精彩内容 https://v.douyin.com/iABCDEFG/ 08/21 Y@p.Sl",
            None,
        )
        .unwrap();
        assert_eq!(dy_short.kind, IngestLinkKind::VideoUrl);
        assert_eq!(dy_short.clean_url, "https://v.douyin.com/iABCDEFG/");
        assert!(!dy_short.is_overseas);

        let dy_modal = classify_ingest_input(
            "https://www.douyin.com/jingxuan?modal_id=7412345678901234567",
            None,
        )
        .unwrap();
        assert_eq!(
            dy_modal.clean_url,
            "https://www.douyin.com/video/7412345678901234567"
        );
        assert!(!dy_modal.is_overseas);

        let tiktok = classify_ingest_input(
            "Check out this TikTok https://vm.tiktok.com/ZMr123456/",
            None,
        )
        .unwrap();
        assert_eq!(tiktok.kind, IngestLinkKind::VideoUrl);
        assert!(tiktok.is_overseas);

        let ph = classify_ingest_input(
            "https://cn.pornhub.com/view_video.php?viewkey=ph66778899",
            None,
        )
        .unwrap();
        assert_eq!(ph.kind, IngestLinkKind::VideoUrl);
        assert!(ph.is_overseas);
    }
}
