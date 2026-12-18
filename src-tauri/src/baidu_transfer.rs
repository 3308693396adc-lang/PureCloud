use crate::cloud_export::sanitize_cross_cloud_name;
use crate::fs_ops::join_cloud_path;
use crate::paths::AppPaths;
use crate::share_transfer::{IngestLinkKind, ShareFileNode, ShareResolveResponse};
use crate::storage::percent_encode_component;
use crate::transfer::{
    ConflictPolicy, ControlSignal, ExternalJobRunner, TransferEngine, TransferTaskState,
};
use chrono::Local;
use reqwest::header::{HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const BAIDU_WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const BAIDU_PCS_UA: &str = "pan.baidu.com";
const BAIDU_AUTH_FILE: &str = "baidu_auth.json";
/// 百度免费账号单次转存文件上限约 500 个，分批时保守控制在每批 100 个以内
const BAIDU_SAFE_BATCH_FILE_LIMIT: usize = 100;
/// 跨盘流式转存单批中转字节上限（2 GiB，单文件超限时独占一批）
const BAIDU_STAGING_BATCH_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 单批自适应二分重试的最小文件数阈值
const BAIDU_MIN_RETRY_SPLIT_SIZE: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StoredBaiduAuth {
    pub cookie: String,
    pub nickname: String,
    pub vip_type: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BaiduAuthStatus {
    pub configured: bool,
    pub nickname: String,
    pub vip_label: String,
    pub has_bduss: bool,
    pub has_stoken: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct BaiduShareSession {
    pub surl_no_one: String,
    pub shorturl_with_one: String,
    pub randsk: String,
    pub shareid: String,
    pub uk: String,
    pub bdstoken: String,
    pub title: String,
}

fn baidu_auth_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(BAIDU_AUTH_FILE)
}

pub fn load_stored_baidu_auth(data_dir: &Path) -> Option<StoredBaiduAuth> {
    let p = baidu_auth_path(data_dir);
    let raw = std::fs::read_to_string(p).ok()?;
    let parsed: StoredBaiduAuth = serde_json::from_str(&raw).ok()?;
    if parsed.cookie.trim().is_empty() {
        None
    } else {
        Some(parsed)
    }
}

pub fn export_baidu_cookie_for_sync(data_dir: &Path) -> Option<String> {
    load_stored_baidu_auth(data_dir).map(|s| s.cookie)
}

pub fn get_baidu_auth_status(paths: &AppPaths) -> BaiduAuthStatus {
    let Some(stored) = load_stored_baidu_auth(&paths.data_dir) else {
        return BaiduAuthStatus::default();
    };
    let map = parse_cookie_kv_map(&stored.cookie);
    let has_bduss = map.contains_key("BDUSS") || map.contains_key("BDUSS_BFESS");
    let has_stoken = map.contains_key("STOKEN");
    let vip_label = match stored.vip_type {
        2 => "SVIP 超级会员".to_string(),
        1 => "VIP 会员".to_string(),
        _ => "普通登录授权".to_string(),
    };
    BaiduAuthStatus {
        configured: has_bduss,
        nickname: if stored.nickname.is_empty() {
            "百度网盘已授权账号".to_string()
        } else {
            stored.nickname
        },
        vip_label,
        has_bduss,
        has_stoken,
        updated_at: stored.updated_at,
    }
}

pub fn clear_baidu_auth(paths: &AppPaths) -> Result<BaiduAuthStatus, String> {
    let p = baidu_auth_path(&paths.data_dir);
    if p.exists() {
        std::fs::remove_file(&p).map_err(|e| format!("清理百度网盘登录态失败: {e}"))?;
    }
    Ok(BaiduAuthStatus::default())
}

fn parse_cookie_kv_map(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return out;
    }

    // 1. 支持 JSON 数组格式（如 Android WebView 提取的 `[{"name":"BDUSS","value":"..."}]`）
    if trimmed.starts_with('[') {
        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(trimmed) {
            for item in arr {
                let domain = item
                    .get("domain")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !domain.is_empty() && !domain.contains("baidu.com") {
                    continue;
                }
                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let val = item.get("value").and_then(|v| v.as_str()).unwrap_or("").trim();
                if !name.is_empty() && !val.is_empty() {
                    out.insert(name.to_string(), val.to_string());
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }

    // 2. 支持 Netscape cookies.txt 多行格式
    if trimmed.lines().any(|l| l.split('\t').count() >= 7) {
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() || (l.starts_with('#') && !l.starts_with("#HttpOnly_")) {
                continue;
            }
            let clean_l = l.strip_prefix("#HttpOnly_").unwrap_or(l);
            let cols: Vec<&str> = clean_l.split('\t').collect();
            if cols.len() >= 7 && cols[0].to_ascii_lowercase().contains("baidu.com") {
                let name = cols[5].trim();
                let val = cols[6].trim();
                if !name.is_empty() && !val.is_empty() {
                    out.insert(name.to_string(), val.to_string());
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    // 3. 标准请求头 Cookie 字符串 `BDUSS=xxx; STOKEN=yyy`
    let body = trimmed
        .trim_start_matches("Cookie:")
        .trim_start_matches("cookie:")
        .replace(['\r', '\n'], ";");
    for seg in body.split(';') {
        let s = seg.trim();
        if let Some((k, v)) = s.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                out.insert(key.to_string(), val.to_string());
            }
        }
    }
    out
}

fn serialize_cookie_header(map: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys.into_iter()
        .filter_map(|k| map.get(k).map(|v| format!("{k}={v}")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 保存并在线校验百度网盘 Cookie（提取昵称与 VIP 等级并持久化至 `data/baidu_auth.json`）
pub async fn save_and_verify_baidu_cookie(
    paths: &AppPaths,
    raw_cookie_input: &str,
) -> Result<BaiduAuthStatus, String> {
    let mut map = parse_cookie_kv_map(raw_cookie_input);
    if !map.contains_key("BDUSS") {
        if let Some(bfess) = map.get("BDUSS_BFESS").cloned() {
            map.insert("BDUSS".to_string(), bfess);
        }
    }
    if !map.contains_key("BDUSS") {
        return Err("未在登录凭证中检测到 BDUSS，请先在登录窗口完成百度账号登录".to_string());
    }

    let cookie_str = serialize_cookie_header(&map);
    let (nickname, vip_type) = fetch_baidu_account_info(&cookie_str)
        .await
        .unwrap_or_else(|_| ("百度网盘用户".to_string(), 0));

    let stored = StoredBaiduAuth {
        cookie: cookie_str,
        nickname,
        vip_type,
        updated_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    if let Some(parent) = baidu_auth_path(&paths.data_dir).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json_txt =
        serde_json::to_string_pretty(&stored).map_err(|e| format!("序列化百度凭证失败: {e}"))?;
    std::fs::write(baidu_auth_path(&paths.data_dir), json_txt)
        .map_err(|e| format!("保存百度凭证失败: {e}"))?;

    Ok(get_baidu_auth_status(paths))
}

#[cfg(not(target_os = "android"))]
pub async fn save_webview_cookies_for_baidu(
    paths: &AppPaths,
    cookies: &[tauri::webview::Cookie<'_>],
) -> Result<BaiduAuthStatus, String> {
    let mut arr = Vec::new();
    for c in cookies {
        let dom = c.domain().unwrap_or("").to_ascii_lowercase();
        if dom.contains("baidu.com") {
            arr.push(json!({
                "name": c.name(),
                "value": c.value(),
                "domain": dom,
            }));
        }
    }
    if arr.is_empty() {
        return Err("尚未检测到百度网盘登录 Cookie，请先完成扫码或账号登录".to_string());
    }
    let raw = serde_json::to_string(&arr).unwrap_or_default();
    save_and_verify_baidu_cookie(paths, &raw).await
}

fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 将百度分享 `randsk` / `sekey` 统一规范化为单次 URL 编码字符串（避免二次编码成 `%253D`）
fn normalize_baidu_randsk_encoded(raw: &str) -> String {
    let mut cur = raw.trim().to_string();
    if cur.is_empty() {
        return cur;
    }
    for _ in 0..3 {
        let dec = percent_decode_once(&cur);
        if dec == cur {
            break;
        }
        cur = dec;
    }
    percent_encode_component(&cur)
}

fn build_baidu_web_client(cookie: &str, extra_bdclnd: Option<&str>) -> Result<reqwest::Client, String> {
    let clean_bdclnd = extra_bdclnd
        .map(normalize_baidu_randsk_encoded)
        .filter(|s| !s.is_empty());

    let mut segments: Vec<String> = cookie
        .split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter(|seg| {
            if clean_bdclnd.is_some() {
                !seg.split_once('=')
                    .map(|(k, _)| k.trim().eq_ignore_ascii_case("BDCLND"))
                    .unwrap_or(false)
            } else {
                true
            }
        })
        .map(|s| s.to_string())
        .collect();

    if let Some(norm_sk) = clean_bdclnd {
        segments.push(format!("BDCLND={norm_sk}"));
    }
    let full_cookie = segments.join("; ");

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(BAIDU_WEB_UA));
    headers.insert(REFERER, HeaderValue::from_static("https://pan.baidu.com/disk/main"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://pan.baidu.com"));
    if !full_cookie.is_empty() {
        let c_val = HeaderValue::from_str(&full_cookie)
            .map_err(|_| "百度 Cookie 包含无效 HTTP 头部字符".to_string())?;
        headers.insert("Cookie", c_val);
    }

    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| format!("创建百度网盘直连客户端失败: {e}"))
}

async fn fetch_baidu_account_info(cookie: &str) -> Result<(String, i64), String> {
    let client = build_baidu_web_client(cookie, None)?;
    let resp = client
        .get("https://pan.baidu.com/rest/2.0/xpan/nas?method=uinfo")
        .send()
        .await
        .map_err(|e| format!("请求百度用户信息失败: {e}"))?;
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    if body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1) == 0 {
        let name = body
            .get("baidu_name")
            .or_else(|| body.get("netdisk_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("百度网盘用户")
            .to_string();
        let vip = body.get("vip_type").and_then(|v| v.as_i64()).unwrap_or(0);
        return Ok((name, vip));
    }
    Err("获取百度账号信息未返回 errno=0".to_string())
}

async fn fetch_baidu_bdstoken(client: &reqwest::Client) -> Result<String, String> {
    let resp = client
        .get("https://pan.baidu.com/api/gettemplatevariable?clienttype=0&app_id=250528&web=1&fields=%5B%22bdstoken%22%2C%22username%22%5D")
        .send()
        .await
        .map_err(|e| format!("获取百度 bdstoken 失败: {e}"))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析百度 bdstoken 响应失败: {e}"))?;
    if body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        return Err("百度网盘登录凭证已过期或未授权，请重新登录百度网盘获取权限".to_string());
    }
    let tok = body
        .pointer("/result/bdstoken")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if tok.is_empty() || tok == "null" {
        return Err("未能提取有效的百度 bdstoken，请重新登录百度网盘刷新权限".to_string());
    }
    Ok(tok)
}

/// 从百度网盘分享链接中提取 `(shorturl_with_1, surl_without_1)`
pub fn extract_baidu_share_ids(parsed: &Url) -> Option<(String, String)> {
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !host.ends_with("baidu.com") {
        return None;
    }
    let path = parsed.path();
    // 1. https://pan.baidu.com/s/1xxxxxx
    if let Some(after_s) = path.split("/s/").nth(1) {
        let seg = after_s.split('/').next().unwrap_or("").trim();
        if !seg.is_empty() {
            let with_one = if seg.starts_with('1') {
                seg.to_string()
            } else {
                format!("1{seg}")
            };
            let no_one = seg.strip_prefix('1').unwrap_or(seg).to_string();
            return Some((with_one, no_one));
        }
    }
    // 2. https://pan.baidu.com/share/init?surl=xxxxxx
    if path.contains("/share/init") {
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("surl") && !v.trim().is_empty() {
                let raw = v.trim();
                let no_one = raw.strip_prefix('1').unwrap_or(raw).to_string();
                let with_one = format!("1{no_one}");
                return Some((with_one, no_one));
            }
        }
    }
    None
}

async fn verify_baidu_share_passcode(
    base_cookie: &str,
    surl_no_one: &str,
    passcode: &str,
) -> Result<String, String> {
    let client = build_baidu_web_client(base_cookie, None)?;
    let ts = chrono::Utc::now().timestamp_millis();
    let verify_url = format!(
        "https://pan.baidu.com/share/verify?surl={}&t={ts}&channel=chunlei&web=1&app_id=250528&clienttype=0",
        percent_encode_component(surl_no_one)
    );
    let init_referer = format!(
        "https://pan.baidu.com/share/init?surl={}",
        percent_encode_component(surl_no_one)
    );

    let resp = client
        .post(&verify_url)
        .header(REFERER, init_referer)
        .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
        .body(format!(
            "pwd={}&vcode=&vcode_str=",
            percent_encode_component(passcode.trim())
        ))
        .send()
        .await
        .map_err(|e| format!("校验百度网盘提取码网络失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析百度提取码校验响应失败: {e}"))?;
    let errno = body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1);
    if errno != 0 {
        let msg = match errno {
            -9 | -12 => "提取码错误，请核对 4 位提取码后重试",
            -21 | 105 | 145 => "该百度网盘分享链接不存在、已过期或已被取消",
            _ => body
                .get("show_msg")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("百度网盘提取码校验未通过"),
        };
        return Err(format!("{msg} (errno {errno})"));
    }

    body.get("randsk")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| "百度接口未返回有效访问凭证 (randsk)".to_string())
}

fn parse_baidu_file_item(item: &Value) -> Option<ShareFileNode> {
    let fs_id = item
        .get("fs_id")
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.to_string()))
        })?;
    let name = item
        .get("server_filename")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        return None;
    }
    let is_dir = item
        .get("isdir")
        .and_then(|v| {
            v.as_i64()
                .map(|n| n == 1)
                .or_else(|| v.as_str().map(|s| s == "1"))
                .or_else(|| v.as_bool())
        })
        .unwrap_or(false);
    let size = item
        .get("size")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0);
    let full_dir_path = item
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mtime = item
        .get("server_mtime")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .unwrap_or(0);
    let updated_at = if mtime > 0 {
        chrono::DateTime::from_timestamp(mtime, 0)
            .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };

    Some(ShareFileNode {
        // 对于文件夹，我们把完整路径放在 extra_token，id 始终保留百度 fs_id（方便直接勾选整个文件夹转存！）
        id: fs_id,
        name,
        size,
        is_dir,
        updated_at,
        extra_token: full_dir_path,
        mime_type: String::new(),
    })
}

fn extract_locals_mset_json(html: &str) -> Option<Value> {
    for marker in ["locals.mset(", "window.locals = "] {
        if let Some(pos) = html.find(marker) {
            let rest = &html[pos + marker.len()..];
            let start_brace = rest.find('{')?;
            let slice = &rest[start_brace..];
            let mut depth = 0i32;
            let mut in_str = false;
            let mut esc = false;
            for (idx, ch) in slice.char_indices() {
                if in_str {
                    if esc {
                        esc = false;
                    } else if ch == '\\' {
                        esc = true;
                    } else if ch == '"' {
                        in_str = false;
                    }
                    continue;
                }
                match ch {
                    '"' => in_str = true,
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            let json_candidate = &slice[..=idx];
                            if let Ok(val) = serde_json::from_str::<Value>(json_candidate) {
                                return Some(val);
                            }
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

/// 解析百度网盘分享链接根目录或任意子目录（支持带提取码与免提取码链接）
pub async fn resolve_baidu_share_dir(
    data_dir: &Path,
    share_id_raw: &str,
    passcode: &str,
    parent_id: Option<&str>,
    cached_session_token: Option<&str>,
) -> Result<ShareResolveResponse, String> {
    let base_cookie = load_stored_baidu_auth(data_dir)
        .map(|s| s.cookie)
        .unwrap_or_default();

    let no_one = share_id_raw.trim().strip_prefix('1').unwrap_or(share_id_raw.trim());
    let with_one = format!("1{no_one}");

    let mut session: BaiduShareSession = cached_session_token
        .filter(|s| s.trim().starts_with('{'))
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| BaiduShareSession {
            surl_no_one: no_one.to_string(),
            shorturl_with_one: with_one.clone(),
            ..Default::default()
        });

    if session.randsk.is_empty() && !passcode.trim().is_empty() {
        session.randsk = verify_baidu_share_passcode(&base_cookie, no_one, passcode).await?;
    }

    let client = build_baidu_web_client(&base_cookie, Some(&session.randsk))?;
    let share_referer = format!("https://pan.baidu.com/s/{with_one}");

    let target_sub_dir = parent_id
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "root" && *s != "0" && *s != "/");

    // 若尚未加载根信息或正处于根目录，抓取分享根上下文（shareid, uk, root file_list）
    if session.shareid.is_empty() || session.uk.is_empty() || target_sub_dir.is_none() {
        // 优先尝试官方轻量 JSON 接口 share/wxlist
        let wx_url = format!(
            "https://pan.baidu.com/share/wxlist?channel=weixin&version=2.2.2&clienttype=25&web=1&qq-pf-to=pcqq.c2c&shorturl={}&root=1&pwd={}",
            percent_encode_component(&with_one),
            percent_encode_component(passcode.trim())
        );
        if let Ok(wx_resp) = client.get(&wx_url).header(REFERER, &share_referer).send().await {
            if let Ok(wx_json) = wx_resp.json::<Value>().await {
                let errno = wx_json.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1);
                if errno == 0 {
                    if let Some(data) = wx_json.get("data") {
                        if let Some(sid) = data.get("shareid").and_then(|v| {
                            v.as_u64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(|s| s.to_string()))
                        }) {
                            session.shareid = sid;
                        }
                        if let Some(uk_val) = data.get("uk").and_then(|v| {
                            v.as_u64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(|s| s.to_string()))
                        }) {
                            session.uk = uk_val;
                        }
                        if let Some(sekey) = data.get("sekey").and_then(|v| v.as_str()) {
                            if !sekey.is_empty() && session.randsk.is_empty() {
                                session.randsk = sekey.to_string();
                            }
                        }
                        if let Some(title) = data.get("title").and_then(|v| v.as_str()) {
                            if !title.trim().is_empty() {
                                session.title = title.trim().to_string();
                            }
                        }
                        if target_sub_dir.is_none() {
                            if let Some(list_arr) = data.get("list").and_then(|v| v.as_array()) {
                                let mut items: Vec<ShareFileNode> = list_arr
                                    .iter()
                                    .filter_map(parse_baidu_file_item)
                                    .collect();
                                items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
                                    (true, false) => std::cmp::Ordering::Less,
                                    (false, true) => std::cmp::Ordering::Greater,
                                    _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                                });
                                let tok_str = serde_json::to_string(&session).unwrap_or_default();
                                return Ok(ShareResolveResponse {
                                    kind: IngestLinkKind::BaiduShare,
                                    title: if session.title.is_empty() {
                                        format!("百度网盘分享 ({with_one})")
                                    } else {
                                        session.title
                                    },
                                    share_id: with_one,
                                    session_token: tok_str,
                                    current_parent_id: "root".to_string(),
                                    items,
                                });
                            }
                        }
                    }
                }
            }
        }

        // 双重保险：请求标准网页版 `/s/1xxx` 解析 `locals.mset(...)`
        let html_resp = client
            .get(&share_referer)
            .send()
            .await
            .map_err(|e| format!("访问百度网盘分享页失败: {e}"))?;
        let final_url = html_resp.url().as_str().to_string();
        if final_url.contains("/share/init") && session.randsk.is_empty() {
            return Err("该百度网盘分享链接受提取码保护，请输入 4 位提取码后点击解析".to_string());
        }
        let html = html_resp
            .text()
            .await
            .map_err(|e| format!("读取百度分享页内容失败: {e}"))?;
        if html.contains("啊哦，你来晚了") || html.contains("分享的文件已经被取消") {
            return Err("该百度网盘分享链接已失效或已被分享者取消".to_string());
        }

        let locals = extract_locals_mset_json(&html).ok_or_else(|| {
            if base_cookie.is_empty() {
                "百度网盘要求登录后查看此分享，请先点击「登录百度网盘给权限」完成一键授权".to_string()
            } else {
                "未能解析百度分享页结构（可能需要输入提取码或重新刷新百度登录权限）".to_string()
            }
        })?;

        if let Some(sid) = locals.get("shareid").and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.to_string()))
        }) {
            session.shareid = sid;
        }
        if let Some(uk_val) = locals
            .get("share_uk")
            .or_else(|| locals.get("uk"))
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(|s| s.to_string()))
            })
        {
            session.uk = uk_val;
        }
        if let Some(bds) = locals.get("bdstoken").and_then(|v| v.as_str()) {
            if !bds.is_empty() && bds != "null" {
                session.bdstoken = bds.to_string();
            }
        }
        if let Some(t) = locals.get("title").and_then(|v| v.as_str()) {
            if !t.trim().is_empty() {
                session.title = t.trim().to_string();
            }
        }

        if target_sub_dir.is_none() {
            let list_arr = locals
                .pointer("/file_list/list")
                .or_else(|| locals.get("file_list"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let mut items: Vec<ShareFileNode> =
                list_arr.iter().filter_map(parse_baidu_file_item).collect();

            // 若 locals 中未直接内嵌 file_list，则调用 share/list 拉取根目录
            if items.is_empty() && !session.shareid.is_empty() && !session.uk.is_empty() {
                items = list_baidu_share_subdir(&client, &session, "/", true, &share_referer).await?;
            }

            items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            });

            let tok_str = serde_json::to_string(&session).unwrap_or_default();
            return Ok(ShareResolveResponse {
                kind: IngestLinkKind::BaiduShare,
                title: if session.title.is_empty() {
                    format!("百度网盘分享 ({with_one})")
                } else {
                    session.title
                },
                share_id: with_one,
                session_token: tok_str,
                current_parent_id: "root".to_string(),
                items,
            });
        }
    }

    let dir_path = target_sub_dir.unwrap_or("/");
    let client_with_sk = build_baidu_web_client(&base_cookie, Some(&session.randsk))?;
    let mut items =
        list_baidu_share_subdir(&client_with_sk, &session, dir_path, false, &share_referer).await?;
    items.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    let tok_str = serde_json::to_string(&session).unwrap_or_default();
    Ok(ShareResolveResponse {
        kind: IngestLinkKind::BaiduShare,
        title: if session.title.is_empty() {
            format!("百度网盘分享 ({with_one})")
        } else {
            session.title
        },
        share_id: with_one,
        session_token: tok_str,
        current_parent_id: dir_path.to_string(),
        items,
    })
}

async fn list_baidu_share_subdir(
    client: &reqwest::Client,
    session: &BaiduShareSession,
    dir_path: &str,
    is_root: bool,
    referer: &str,
) -> Result<Vec<ShareFileNode>, String> {
    let trimmed_dir = dir_path.trim();
    if !is_root && !trimmed_dir.starts_with('/') {
        return Err(format!(
            "无效的百度分享子目录路径（应以 / 开头，实际收到: {trimmed_dir}）"
        ));
    }

    let norm_sekey = normalize_baidu_randsk_encoded(&session.randsk);
    let mut all = Vec::new();
    for page in 1..=50 {
        let mut url = format!(
            "https://pan.baidu.com/share/list?uk={}&shareid={}&order=name&desc=0&showempty=0&web=1&page={page}&num=200&channel=chunlei&app_id=250528&clienttype=0",
            percent_encode_component(&session.uk),
            percent_encode_component(&session.shareid)
        );
        if is_root {
            url.push_str("&root=1");
        } else {
            url.push_str(&format!("&dir={}", percent_encode_component(trimmed_dir)));
        }
        if !norm_sekey.is_empty() {
            url.push_str(&format!("&sekey={norm_sekey}"));
        }

        let resp = client
            .get(&url)
            .header(REFERER, referer)
            .send()
            .await
            .map_err(|e| format!("读取百度分享目录失败: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析百度分享目录响应失败: {e}"))?;
        let errno = body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1);
        if errno != 0 {
            let detail = match errno {
                2 => "百度接口参数错误（子目录路径无效或不存在）",
                -7 => "该百度网盘分享链接已失效或已被取消",
                -9 | -12 | 4 => "百度分享访问凭证已失效或提取码校验未通过，请重新点击「智能解析」",
                _ => body
                    .get("show_msg")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("读取百度分享目录失败"),
            };
            return Err(format!("{detail} (errno {errno})"));
        }
        let batch_len = if let Some(arr) = body.get("list").and_then(|v| v.as_array()) {
            let n = arr.len();
            for raw in arr {
                if let Some(mut node) = parse_baidu_file_item(raw) {
                    if node.is_dir && node.extra_token.is_empty() {
                        node.extra_token = if is_root {
                            format!("/{}", node.name)
                        } else {
                            format!("{}/{}", trimmed_dir.trim_end_matches('/'), node.name)
                        };
                    }
                    all.push(node);
                }
            }
            n
        } else {
            0
        };
        if batch_len < 200 {
            break;
        }
    }
    Ok(all)
}

// ============================================================================
// 百度分享跨网盘高速流式转存执行器（保存到 阿里云盘 / 夸克网盘 / Google Drive）
// ============================================================================

pub struct BaiduShareCrossCloudRunner {
    pub cookie: String,
    pub share_id: String,
    pub session_token: String,
    pub nodes: Vec<ShareFileNode>,
    pub dst_dir: String,
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone)]
struct BaiduStagedFile {
    fs_id: u64,
    rel_parent: String,
    file_name: String,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BaiduShareLeaf {
    fs_id: String,
    rel_parent: String,
    file_name: String,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BaiduShareBatch {
    rel_parent: String,
    items: Vec<BaiduShareLeaf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BaiduTransferError {
    TooManyFiles(String),
    InsufficientSpace(String),
    RateLimitOrBusy(String),
    SessionExpired(String),
    Other(String),
}

impl BaiduTransferError {
    fn into_message(self) -> String {
        match self {
            Self::TooManyFiles(m)
            | Self::InsufficientSpace(m)
            | Self::RateLimitOrBusy(m)
            | Self::SessionExpired(m)
            | Self::Other(m) => m,
        }
    }
}

fn extract_sub_errnos(body: &Value) -> Vec<i64> {
    let mut out = Vec::new();
    for arr_opt in [
        body.get("info").and_then(|v| v.as_array()),
        body.pointer("/extra/list").and_then(|v| v.as_array()),
        body.get("list").and_then(|v| v.as_array()),
    ] {
        if let Some(arr) = arr_opt {
            for item in arr {
                if let Some(code) = item.get("errno").and_then(|v| v.as_i64()) {
                    if code != 0 {
                        out.push(code);
                    }
                }
            }
        }
    }
    out
}

fn classify_baidu_transfer_error(
    errno: i64,
    show_msg: &str,
    sub_errnos: &[i64],
) -> BaiduTransferError {
    let msg_trimmed = show_msg.trim();

    // 1. 优先判定存储空间不足（避免被泛化的 errno 12 误判）
    if errno == -30
        || errno == -32
        || sub_errnos.contains(&-30)
        || sub_errnos.contains(&-32)
        || msg_trimmed.contains("空间不足")
        || msg_trimmed.contains("容量不足")
    {
        return BaiduTransferError::InsufficientSpace(format!(
            "您的百度网盘剩余空间不足以临时中转该文件，请清理百度网盘回收站或旧文件后重试 (errno {errno})"
        ));
    }

    // 2. 判定免费版单次转存文件数量上限（常见 errno 120 / 子项 120 / 中文提示）
    if errno == 120
        || sub_errnos.contains(&120)
        || msg_trimmed.contains("上限")
        || msg_trimmed.contains("数量")
        || msg_trimmed.contains("超过")
        || msg_trimmed.contains("太多")
        || msg_trimmed.contains("500")
        || msg_trimmed.contains("开通会员")
        || msg_trimmed.contains("超级会员")
    {
        return BaiduTransferError::TooManyFiles(format!(
            "单次转存文件数量超出百度免费账号上限（约 500 个/次），正在或建议分批转存 (errno {errno})"
        ));
    }

    // 3. errno 12 常见于批量转存部分失败/数量受限（已排除 -30/-32 空间不足）
    if errno == 12 {
        return BaiduTransferError::TooManyFiles(
            "单次批量转存受限（可能超出免费账号单次文件数上限） (errno 12)".to_string(),
        );
    }

    // 4. 异步任务并发忙或限流
    if errno == 111 {
        return BaiduTransferError::RateLimitOrBusy(
            "百度网盘当前有其他转存任务正在处理中，请稍候重试 (errno 111)".to_string(),
        );
    }

    // 5. share/transfer 阶段返回 -9/-12/4 说明分享访问凭证或校验失效（非用户输错密码）
    if errno == -9 || errno == -12 || errno == 4 {
        return BaiduTransferError::SessionExpired(format!(
            "百度分享访问凭证已失效或校验未通过，请重新点击「智能解析」后重试 (errno {errno})"
        ));
    }

    let detail = if !msg_trimmed.is_empty() {
        msg_trimmed
    } else {
        "百度服务端拒绝转存"
    };
    BaiduTransferError::Other(format!("{detail} (errno {errno})"))
}

async fn create_baidu_dir(
    client: &reqwest::Client,
    bdstoken: &str,
    cloud_dir_path: &str,
) -> Result<(), String> {
    let url = format!(
        "https://pan.baidu.com/api/create?a=commit&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
        percent_encode_component(bdstoken)
    );
    let form_body = format!(
        "path={}&isdir=1&block_list=%5B%5D",
        percent_encode_component(cloud_dir_path)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("在百度网盘创建临时中转目录失败: {e}"))?;
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let errno = body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1);
    if errno != 0 && errno != -8 {
        return Err(format!("百度创建中转目录返回异常 (errno {errno})"));
    }
    Ok(())
}

async fn create_baidu_dir_recursive(
    client: &reqwest::Client,
    bdstoken: &str,
    target_dir: &str,
    created_cache: &mut HashSet<String>,
) -> Result<(), String> {
    let clean = target_dir.trim().trim_end_matches('/');
    if clean.is_empty() || clean == "/" || created_cache.contains(clean) {
        return Ok(());
    }
    let mut acc = String::new();
    for seg in clean.split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(seg);
        if created_cache.contains(&acc) {
            continue;
        }
        create_baidu_dir(client, bdstoken, &acc).await?;
        created_cache.insert(acc.clone());
    }
    Ok(())
}

async fn transfer_baidu_share_to_dir(
    client: &reqwest::Client,
    bdstoken: &str,
    session: &BaiduShareSession,
    fsid_nums: &[String],
    target_baidu_dir: &str,
) -> Result<(), BaiduTransferError> {
    let cleaned_ids: Vec<&str> = fsid_nums
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned_ids.is_empty() {
        return Err(BaiduTransferError::Other(
            "未选择有效的百度分享文件 fs_id".to_string(),
        ));
    }

    let fsid_json = format!("[{}]", cleaned_ids.join(","));
    let mut url = format!(
        "https://pan.baidu.com/share/transfer?shareid={}&from={}&ondup=newcopy&async=1&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
        percent_encode_component(&session.shareid),
        percent_encode_component(&session.uk),
        percent_encode_component(bdstoken)
    );
    let norm_sekey = normalize_baidu_randsk_encoded(&session.randsk);
    if !norm_sekey.is_empty() {
        url.push_str(&format!("&sekey={norm_sekey}"));
    }
    let referer = format!("https://pan.baidu.com/s/{}", session.shorturl_with_one);
    let form_body = format!(
        "fsidlist={}&path={}",
        percent_encode_component(&fsid_json),
        percent_encode_component(target_baidu_dir)
    );

    let mut transfer_body = Value::Null;
    for attempt in 0..4 {
        let resp = client
            .post(&url)
            .header(REFERER, &referer)
            .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
            .body(form_body.clone())
            .send()
            .await
            .map_err(|e| BaiduTransferError::Other(format!("提交百度分享中转保存请求失败: {e}")))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| BaiduTransferError::Other(format!("解析百度转存响应失败: {e}")))?;
        let errno = body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1);
        if errno == 0 {
            transfer_body = body;
            break;
        }
        let show_msg = body.get("show_msg").and_then(|v| v.as_str()).unwrap_or("");
        let sub_errnos = extract_sub_errnos(&body);
        let classified = classify_baidu_transfer_error(errno, show_msg, &sub_errnos);
        if matches!(classified, BaiduTransferError::RateLimitOrBusy(_)) && attempt < 3 {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            continue;
        }
        return Err(classified);
    }

    // 轮询异步 task_id（若有）
    if let Some(task_id) = transfer_body.get("task_id").and_then(|v| {
        v.as_u64()
            .map(|n| n.to_string())
            .or_else(|| v.as_str().map(|s| s.to_string()))
    }) {
        if !task_id.is_empty() {
            let poll_url = format!(
                "https://pan.baidu.com/share/taskquery?taskid={}&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
                percent_encode_component(&task_id),
                percent_encode_component(bdstoken)
            );
            let mut finished = false;
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(450)).await;
                if let Ok(r) = client.post(&poll_url).header(REFERER, &referer).send().await {
                    if let Ok(b) = r.json::<Value>().await {
                        let st = b.get("status").and_then(|v| v.as_str()).unwrap_or("");
                        let task_errno = b.get("task_errno").and_then(|v| v.as_i64());
                        let show_msg = b.get("show_msg").and_then(|v| v.as_str()).unwrap_or("");
                        let sub_errnos = extract_sub_errnos(&b);
                        if st == "success" {
                            if let Some(te) = task_errno.filter(|&e| e != 0) {
                                return Err(classify_baidu_transfer_error(
                                    te,
                                    show_msg,
                                    &sub_errnos,
                                ));
                            }
                            finished = true;
                            break;
                        }
                        if st == "failed" {
                            let eff_errno = task_errno
                                .filter(|&e| e != 0)
                                .or_else(|| {
                                    b.get("errno").and_then(|v| v.as_i64()).filter(|&e| e != 0)
                                })
                                .unwrap_or(-1);
                            return Err(classify_baidu_transfer_error(
                                eff_errno,
                                show_msg,
                                &sub_errnos,
                            ));
                        }
                    }
                }
            }
            if !finished {
                return Err(BaiduTransferError::Other(
                    "等待百度异步转存完成超时，请稍后重试".to_string(),
                ));
            }
        }
    }

    Ok(())
}

/// 若单批仍触发百度的文件数上限且大于最小拆分阈值，则自动二分拆小后顺序重试
async fn transfer_baidu_fsids_adaptive(
    client: &reqwest::Client,
    bdstoken: &str,
    session: &BaiduShareSession,
    fsid_nums: &[String],
    target_baidu_dir: &str,
    engine: &Arc<TransferEngine>,
    task_id: &str,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<(), String> {
    let mut queue: VecDeque<Vec<String>> = VecDeque::from([fsid_nums.to_vec()]);
    while let Some(chunk) = queue.pop_front() {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        match transfer_baidu_share_to_dir(client, bdstoken, session, &chunk, target_baidu_dir).await {
            Ok(()) => {}
            Err(BaiduTransferError::TooManyFiles(_)) if chunk.len() > BAIDU_MIN_RETRY_SPLIT_SIZE => {
                let mid = chunk.len() / 2;
                let (left, right) = chunk.split_at(mid);
                if !right.is_empty() {
                    queue.push_front(right.to_vec());
                }
                if !left.is_empty() {
                    queue.push_front(left.to_vec());
                }
            }
            Err(e) => return Err(e.into_message()),
        }
    }
    Ok(())
}

async fn collect_baidu_share_files_recursive(
    client: &reqwest::Client,
    session: &BaiduShareSession,
    nodes: &[ShareFileNode],
    referer: &str,
    engine: &Arc<TransferEngine>,
    task_id: &str,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<Vec<BaiduShareLeaf>, String> {
    let mut leaves = Vec::new();
    let mut dir_stack: Vec<(String, String)> = Vec::new();

    for node in nodes {
        if node.is_dir {
            let dir_path = node.extra_token.trim();
            if dir_path.is_empty() {
                return Err(format!(
                    "选中文件夹「{}」缺少完整路径信息，请重新点击「智能解析」",
                    node.name
                ));
            }
            dir_stack.push((dir_path.to_string(), sanitize_cross_cloud_name(&node.name)));
        } else {
            let fid = node.id.trim().to_string();
            if !fid.is_empty() {
                leaves.push(BaiduShareLeaf {
                    fs_id: fid,
                    rel_parent: String::new(),
                    file_name: sanitize_cross_cloud_name(&node.name),
                    size: node.size,
                });
            }
        }
    }

    while let Some((cur_dir_path, cur_rel)) = dir_stack.pop() {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        let children =
            list_baidu_share_subdir(client, session, &cur_dir_path, false, referer).await?;
        for child in children {
            if child.is_dir {
                let child_path = if !child.extra_token.trim().is_empty() {
                    child.extra_token.trim().to_string()
                } else {
                    format!("{}/{}", cur_dir_path.trim_end_matches('/'), child.name)
                };
                let safe_name = sanitize_cross_cloud_name(&child.name);
                let next_rel = if cur_rel.is_empty() {
                    safe_name
                } else {
                    format!("{cur_rel}/{safe_name}")
                };
                dir_stack.push((child_path, next_rel));
            } else {
                let fid = child.id.trim().to_string();
                if !fid.is_empty() {
                    leaves.push(BaiduShareLeaf {
                        fs_id: fid,
                        rel_parent: cur_rel.clone(),
                        file_name: sanitize_cross_cloud_name(&child.name),
                        size: child.size,
                    });
                }
            }
        }
    }

    Ok(leaves)
}

/// 按 `rel_parent` 隔离分组后切分批次，避免跨目录同名文件落入同一中转目录引发改名冲突
fn split_share_leaves_into_batches(
    leaves: &[BaiduShareLeaf],
    max_files: usize,
    max_bytes_opt: Option<u64>,
) -> Vec<BaiduShareBatch> {
    let limit = max_files.max(1);
    let mut grouped: BTreeMap<String, Vec<BaiduShareLeaf>> = BTreeMap::new();
    for leaf in leaves {
        grouped
            .entry(leaf.rel_parent.clone())
            .or_default()
            .push(leaf.clone());
    }

    let mut batches = Vec::new();
    for (rel_parent, group) in grouped {
        let mut cur_items: Vec<BaiduShareLeaf> = Vec::new();
        let mut cur_bytes: u64 = 0;

        for item in group {
            let exceed_files = cur_items.len() >= limit;
            let exceed_bytes = max_bytes_opt
                .map(|lim| cur_bytes.saturating_add(item.size) > lim)
                .unwrap_or(false);
            if !cur_items.is_empty() && (exceed_files || exceed_bytes) {
                batches.push(BaiduShareBatch {
                    rel_parent: rel_parent.clone(),
                    items: std::mem::take(&mut cur_items),
                });
                cur_bytes = 0;
            }
            cur_bytes = cur_bytes.saturating_add(item.size);
            cur_items.push(item);
        }

        if !cur_items.is_empty() {
            batches.push(BaiduShareBatch {
                rel_parent,
                items: cur_items,
            });
        }
    }
    batches
}

async fn delete_baidu_staging_dir(client: &reqwest::Client, bdstoken: &str, staging_dir: &str) {
    let url = format!(
        "https://pan.baidu.com/api/filemanager?opera=delete&async=2&onnest=fail&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
        percent_encode_component(bdstoken)
    );
    let filelist = serde_json::to_string(&vec![staging_dir]).unwrap_or_default();
    let form = format!("filelist={}", percent_encode_component(&filelist));
    let _ = client
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
        .body(form)
        .send()
        .await;
}

async fn collect_baidu_staged_files(
    client: &reqwest::Client,
    staging_root: &str,
) -> Result<Vec<BaiduStagedFile>, String> {
    let mut files = Vec::new();
    let mut stack = vec![(staging_root.to_string(), String::new())];

    while let Some((cur_bd_dir, rel_dir)) = stack.pop() {
        let mut page = 1;
        loop {
            let list_url = format!(
                "https://pan.baidu.com/api/list?order=name&desc=0&showempty=0&web=1&page={page}&num=200&dir={}&channel=chunlei&app_id=250528&clienttype=0",
                percent_encode_component(&cur_bd_dir)
            );
            let resp = client
                .get(&list_url)
                .send()
                .await
                .map_err(|e| format!("枚举百度中转目录失败: {e}"))?;
            let body: Value = resp.json().await.map_err(|e| e.to_string())?;
            if body.get("errno").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
                break;
            }
            let Some(arr) = body.get("list").and_then(|v| v.as_array()) else {
                break;
            };
            let count = arr.len();
            for item in arr {
                let name = item
                    .get("server_filename")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let full_p = item
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let is_dir = item.get("isdir").and_then(|v| v.as_i64()) == Some(1);
                if is_dir {
                    let next_rel = if rel_dir.is_empty() {
                        sanitize_cross_cloud_name(&name)
                    } else {
                        format!("{rel_dir}/{}", sanitize_cross_cloud_name(&name))
                    };
                    stack.push((full_p, next_rel));
                } else if let Some(fs_id) = item.get("fs_id").and_then(|v| v.as_u64()) {
                    let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                    files.push(BaiduStagedFile {
                        fs_id,
                        rel_parent: rel_dir.clone(),
                        file_name: sanitize_cross_cloud_name(&name),
                        size,
                    });
                }
            }
            if count < 200 {
                break;
            }
            page += 1;
        }
    }

    Ok(files)
}

async fn resolve_baidu_dlinks_batch(
    client: &reqwest::Client,
    fs_ids: &[u64],
) -> Result<HashMap<u64, String>, String> {
    let mut map = HashMap::new();
    for chunk in fs_ids.chunks(50) {
        let ids_str = chunk
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let url = format!(
            "https://pan.baidu.com/rest/2.0/xpan/multimedia?method=filemetas&dlink=1&fsids=%5B{ids_str}%5D"
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("请求百度 PCS 下载直链失败: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        if let Some(arr) = body.get("list").and_then(|v| v.as_array()) {
            for item in arr {
                if let (Some(fid), Some(dl)) = (
                    item.get("fs_id").and_then(|v| v.as_u64()),
                    item.get("dlink").and_then(|v| v.as_str()),
                ) {
                    if !dl.is_empty() {
                        map.insert(fid, dl.to_string());
                    }
                }
            }
        }
    }
    Ok(map)
}

fn build_baidu_pcs_client(cookie: &str) -> Result<reqwest::Client, String> {
    let mut dl_headers = HeaderMap::new();
    dl_headers.insert(USER_AGENT, HeaderValue::from_static(BAIDU_PCS_UA));
    let ck_val = HeaderValue::from_str(cookie.trim())
        .map_err(|_| "百度 Cookie 格式异常".to_string())?;
    dl_headers.insert("Cookie", ck_val);

    reqwest::Client::builder()
        .no_proxy()
        .default_headers(dl_headers)
        .connect_timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| format!("创建百度 PCS 流式下载器失败: {e}"))
}

async fn stream_baidu_staged_files_to_cloud(
    engine: &Arc<TransferEngine>,
    task_id: &str,
    web_client: &reqwest::Client,
    pcs_client: &reqwest::Client,
    staged_files: Vec<BaiduStagedFile>,
    dst_base_dir: &str,
    conflict_policy: ConflictPolicy,
    base_done: &mut u64,
    done_count: &mut usize,
    total_count: usize,
    ctrl_rx: &mut watch::Receiver<ControlSignal>,
) -> Result<(), String> {
    let all_fsids: Vec<u64> = staged_files.iter().map(|f| f.fs_id).collect();
    let dlink_map = resolve_baidu_dlinks_batch(web_client, &all_fsids).await?;

    for file in staged_files {
        engine.check_external_ctrl(task_id, ctrl_rx).await?;
        let dlink = dlink_map.get(&file.fs_id).ok_or_else(|| {
            format!("未能获取百度文件「{}」的高速下载链接 (dlink)", file.file_name)
        })?;

        let target_parent = if file.rel_parent.is_empty() {
            dst_base_dir.to_string()
        } else {
            join_cloud_path(dst_base_dir, &file.rel_parent)
        };
        engine.ensure_remote_dir_recursive(&target_parent).await?;

        let resp = pcs_client
            .get(dlink)
            .send()
            .await
            .map_err(|e| format!("连接百度下载流失败 ({}): {e}", file.file_name))?;
        if !resp.status().is_success() {
            return Err(format!(
                "百度 PCS 流返回 HTTP {} ({})，请确认百度账号登录有效",
                resp.status(),
                file.file_name
            ));
        }

        if let Some((_, uploaded)) = engine
            .stream_http_response_to_cloud_verified(
                task_id,
                resp,
                Some(file.size),
                &target_parent,
                &file.file_name,
                conflict_policy,
                *base_done,
                ctrl_rx,
            )
            .await?
        {
            *base_done += uploaded;
        }
        *done_count += 1;

        engine
            .update_external_progress(
                task_id,
                None,
                Some(*base_done),
                None,
                None,
                Some(*done_count),
                Some(total_count),
                None,
                None,
                true,
            )
            .await;
    }

    Ok(())
}

impl ExternalJobRunner for BaiduShareCrossCloudRunner {
    fn run<'a>(
        &'a self,
        engine: &'a Arc<TransferEngine>,
        task_id: &'a str,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransferTaskState, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let mut session: BaiduShareSession = serde_json::from_str(&self.session_token)
                .map_err(|_| "百度分享会话参数无效，请重新点击智能解析".to_string())?;
            if session.shorturl_with_one.is_empty() {
                let no_one = self.share_id.strip_prefix('1').unwrap_or(&self.share_id);
                session.surl_no_one = no_one.to_string();
                session.shorturl_with_one = format!("1{no_one}");
            }

            let web_client = build_baidu_web_client(&self.cookie, Some(&session.randsk))?;
            let bdstoken = if !session.bdstoken.is_empty() {
                session.bdstoken.clone()
            } else {
                fetch_baidu_bdstoken(&web_client).await?
            };
            let share_referer = format!("https://pan.baidu.com/s/{}", session.shorturl_with_one);
            let node_fsids: Vec<String> = self
                .nodes
                .iter()
                .map(|n| n.id.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let can_batch_fallback =
                self.nodes.iter().any(|n| n.is_dir) || self.nodes.len() > 1;

            // 若目标路径本身就是用户挂载的 `/baidu/...`，直接秒存至对应目录无需流式搬运
            if self.dst_dir == "/baidu" || self.dst_dir.starts_with("/baidu/") {
                let bd_target = self.dst_dir.strip_prefix("/baidu").unwrap_or("");
                let bd_clean = if bd_target.is_empty() { "/" } else { bd_target };
                let mut created_cache = HashSet::new();
                if bd_clean != "/" {
                    create_baidu_dir_recursive(&web_client, &bdstoken, bd_clean, &mut created_cache)
                        .await?;
                }

                match transfer_baidu_share_to_dir(
                    &web_client,
                    &bdstoken,
                    &session,
                    &node_fsids,
                    bd_clean,
                )
                .await
                {
                    Ok(()) => {}
                    Err(BaiduTransferError::TooManyFiles(_)) if can_batch_fallback => {
                        let leaves = collect_baidu_share_files_recursive(
                            &web_client,
                            &session,
                            &self.nodes,
                            &share_referer,
                            engine,
                            task_id,
                            &mut ctrl_rx,
                        )
                        .await?;
                        if leaves.is_empty() {
                            return Err("所选百度分享目录下未包含可转存的文件".to_string());
                        }
                        let total_count = leaves.len();
                        let batches = split_share_leaves_into_batches(
                            &leaves,
                            BAIDU_SAFE_BATCH_FILE_LIMIT,
                            None,
                        );
                        engine
                            .update_external_progress(
                                task_id,
                                None,
                                None,
                                None,
                                Some(TransferTaskState::Transferring),
                                Some(0),
                                Some(total_count),
                                None,
                                None,
                                true,
                            )
                            .await;

                        let mut done_count = 0usize;
                        let batch_total = batches.len();
                        for (idx, batch) in batches.into_iter().enumerate() {
                            engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                            let batch_target = if batch.rel_parent.is_empty() {
                                bd_clean.to_string()
                            } else {
                                join_cloud_path(bd_clean, &batch.rel_parent)
                            };
                            create_baidu_dir_recursive(
                                &web_client,
                                &bdstoken,
                                &batch_target,
                                &mut created_cache,
                            )
                            .await?;
                            let batch_fsids: Vec<String> =
                                batch.items.iter().map(|i| i.fs_id.clone()).collect();
                            transfer_baidu_fsids_adaptive(
                                &web_client,
                                &bdstoken,
                                &session,
                                &batch_fsids,
                                &batch_target,
                                engine,
                                task_id,
                                &mut ctrl_rx,
                            )
                            .await?;

                            done_count += batch.items.len();
                            engine
                                .update_external_progress(
                                    task_id,
                                    None,
                                    None,
                                    None,
                                    None,
                                    Some(done_count),
                                    Some(total_count),
                                    None,
                                    None,
                                    true,
                                )
                                .await;
                            if idx + 1 < batch_total {
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                        }
                    }
                    Err(e) => return Err(e.into_message()),
                }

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

            // 跨盘流式保存至阿里云盘 / 夸克网盘 / Google Drive 等任意目标网盘
            let pcs_client = build_baidu_pcs_client(&self.cookie)?;
            let staging_dir = format!("/.cg_bd_tmp_{}", rand::random::<u32>());
            create_baidu_dir(&web_client, &bdstoken, &staging_dir).await?;

            let fast_transfer_res = transfer_baidu_share_to_dir(
                &web_client,
                &bdstoken,
                &session,
                &node_fsids,
                &staging_dir,
            )
            .await;

            match fast_transfer_res {
                Ok(()) => {
                    let run_result: Result<(), String> = async {
                        let staged_files =
                            collect_baidu_staged_files(&web_client, &staging_dir).await?;
                        if staged_files.is_empty() {
                            return Err(
                                "未能在百度中转目录读取到已转存文件（可能等待异步处理超时）"
                                    .to_string(),
                            );
                        }

                        let total_bytes: u64 = staged_files.iter().map(|f| f.size).sum();
                        let total_count = staged_files.len().max(1);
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

                        let mut base_done = 0u64;
                        let mut done_count = 0usize;
                        stream_baidu_staged_files_to_cloud(
                            engine,
                            task_id,
                            &web_client,
                            &pcs_client,
                            staged_files,
                            &self.dst_dir,
                            self.conflict_policy,
                            &mut base_done,
                            &mut done_count,
                            total_count,
                            &mut ctrl_rx,
                        )
                        .await
                    }
                    .await;

                    delete_baidu_staging_dir(&web_client, &bdstoken, &staging_dir).await;
                    run_result?;
                }
                Err(BaiduTransferError::TooManyFiles(_))
                | Err(BaiduTransferError::InsufficientSpace(_))
                    if can_batch_fallback =>
                {
                    delete_baidu_staging_dir(&web_client, &bdstoken, &staging_dir).await;

                    let leaves = collect_baidu_share_files_recursive(
                        &web_client,
                        &session,
                        &self.nodes,
                        &share_referer,
                        engine,
                        task_id,
                        &mut ctrl_rx,
                    )
                    .await?;
                    if leaves.is_empty() {
                        return Err("所选百度分享目录下未包含可转存的文件".to_string());
                    }

                    let total_bytes: u64 = leaves.iter().map(|f| f.size).sum();
                    let total_count = leaves.len().max(1);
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

                    let batches = split_share_leaves_into_batches(
                        &leaves,
                        BAIDU_SAFE_BATCH_FILE_LIMIT,
                        Some(BAIDU_STAGING_BATCH_MAX_BYTES),
                    );
                    let batch_total = batches.len();
                    let mut base_done = 0u64;
                    let mut done_count = 0usize;

                    for (batch_idx, batch) in batches.into_iter().enumerate() {
                        engine.check_external_ctrl(task_id, &mut ctrl_rx).await?;
                        let batch_staging =
                            format!("/.cg_bd_tmp_{}_{}", rand::random::<u32>(), batch_idx);
                        create_baidu_dir(&web_client, &bdstoken, &batch_staging).await?;

                        let batch_dst_dir = if batch.rel_parent.is_empty() {
                            self.dst_dir.clone()
                        } else {
                            join_cloud_path(&self.dst_dir, &batch.rel_parent)
                        };
                        let batch_fsids: Vec<String> =
                            batch.items.iter().map(|i| i.fs_id.clone()).collect();

                        let batch_res: Result<(), String> = async {
                            transfer_baidu_fsids_adaptive(
                                &web_client,
                                &bdstoken,
                                &session,
                                &batch_fsids,
                                &batch_staging,
                                engine,
                                task_id,
                                &mut ctrl_rx,
                            )
                            .await?;

                            let staged_files =
                                collect_baidu_staged_files(&web_client, &batch_staging).await?;
                            if staged_files.is_empty() {
                                return Err(format!(
                                    "第 {} 批转存未能从百度中转目录读取到文件",
                                    batch_idx + 1
                                ));
                            }

                            stream_baidu_staged_files_to_cloud(
                                engine,
                                task_id,
                                &web_client,
                                &pcs_client,
                                staged_files,
                                &batch_dst_dir,
                                self.conflict_policy,
                                &mut base_done,
                                &mut done_count,
                                total_count,
                                &mut ctrl_rx,
                            )
                            .await
                        }
                        .await;

                        // 每批结束后立即清理本批临时中转目录，释放百度网盘剩余空间
                        delete_baidu_staging_dir(&web_client, &bdstoken, &batch_staging).await;
                        batch_res?;

                        if batch_idx + 1 < batch_total {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                }
                Err(e) => {
                    delete_baidu_staging_dir(&web_client, &bdstoken, &staging_dir).await;
                    return Err(e.into_message());
                }
            }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_baidu_share_ids_variants() {
        let u1 = Url::parse("https://pan.baidu.com/s/1xYzAbCdEfG12345?pwd=88ab").unwrap();
        assert_eq!(
            extract_baidu_share_ids(&u1),
            Some(("1xYzAbCdEfG12345".to_string(), "xYzAbCdEfG12345".to_string()))
        );

        let u2 = Url::parse("https://pan.baidu.com/share/init?surl=xYzAbCdEfG12345&pwd=9999").unwrap();
        assert_eq!(
            extract_baidu_share_ids(&u2),
            Some(("1xYzAbCdEfG12345".to_string(), "xYzAbCdEfG12345".to_string()))
        );
    }

    #[test]
    fn test_cookie_parser_supports_json_and_header() {
        let json_ck = r#"[{"name":"BDUSS","value":"bd123","domain":".baidu.com"},{"name":"STOKEN","value":"st456","domain":".pan.baidu.com"}]"#;
        let m1 = parse_cookie_kv_map(json_ck);
        assert_eq!(m1.get("BDUSS").map(|s| s.as_str()), Some("bd123"));
        assert_eq!(m1.get("STOKEN").map(|s| s.as_str()), Some("st456"));

        let hdr_ck = "Cookie: BDUSS_BFESS=bf789; STOKEN=st000";
        let m2 = parse_cookie_kv_map(hdr_ck);
        assert_eq!(m2.get("BDUSS_BFESS").map(|s| s.as_str()), Some("bf789"));
    }

    #[test]
    fn test_normalize_baidu_randsk_idempotent() {
        let expected = "QxduIrZhfrZ2EYWZVlBGedqgA57XL0Nwun076KSC3W0%3D";
        assert_eq!(normalize_baidu_randsk_encoded(expected), expected);
        assert_eq!(
            normalize_baidu_randsk_encoded("QxduIrZhfrZ2EYWZVlBGedqgA57XL0Nwun076KSC3W0="),
            expected
        );
        assert_eq!(
            normalize_baidu_randsk_encoded("QxduIrZhfrZ2EYWZVlBGedqgA57XL0Nwun076KSC3W0%253D"),
            expected
        );

        let complex = "ab+cd/ef=";
        let complex_expected = "ab%2Bcd%2Fef%3D";
        assert_eq!(normalize_baidu_randsk_encoded(complex), complex_expected);
        assert_eq!(
            normalize_baidu_randsk_encoded("ab%2Bcd%2Fef%3D"),
            complex_expected
        );
        assert_eq!(
            normalize_baidu_randsk_encoded("ab%252Bcd%252Fef%253D"),
            complex_expected
        );
    }

    #[test]
    fn test_classify_baidu_transfer_error_codes() {
        assert!(matches!(
            classify_baidu_transfer_error(120, "", &[]),
            BaiduTransferError::TooManyFiles(_)
        ));
        assert!(matches!(
            classify_baidu_transfer_error(12, "", &[]),
            BaiduTransferError::TooManyFiles(_)
        ));
        assert!(matches!(
            classify_baidu_transfer_error(12, "", &[-30]),
            BaiduTransferError::InsufficientSpace(_)
        ));
        assert!(matches!(
            classify_baidu_transfer_error(-1, "一次保存超过500个文件上限，开通会员解除限制", &[]),
            BaiduTransferError::TooManyFiles(_)
        ));
        let err_auth = classify_baidu_transfer_error(-9, "", &[]);
        assert!(matches!(err_auth, BaiduTransferError::SessionExpired(_)));
        assert!(!err_auth.into_message().contains("提取码错误"));
    }

    #[test]
    fn test_split_share_leaves_into_batches() {
        let leaves = vec![
            BaiduShareLeaf {
                fs_id: "1".to_string(),
                rel_parent: "A".to_string(),
                file_name: "same.pdf".to_string(),
                size: 600,
            },
            BaiduShareLeaf {
                fs_id: "2".to_string(),
                rel_parent: "A".to_string(),
                file_name: "b.pdf".to_string(),
                size: 600,
            },
            BaiduShareLeaf {
                fs_id: "3".to_string(),
                rel_parent: "A".to_string(),
                file_name: "huge.zip".to_string(),
                size: 2000,
            },
            BaiduShareLeaf {
                fs_id: "4".to_string(),
                rel_parent: "B".to_string(),
                file_name: "same.pdf".to_string(),
                size: 100,
            },
        ];

        // 字节上限 1000：A 中 600 与 600 拆分；2000 超上限独占一批；B 单独分组
        let batches = split_share_leaves_into_batches(&leaves, 10, Some(1000));
        assert_eq!(batches.len(), 4);
        assert_eq!(batches[0].rel_parent, "A");
        assert_eq!(batches[0].items.len(), 1);
        assert_eq!(batches[1].rel_parent, "A");
        assert_eq!(batches[1].items[0].fs_id, "2");
        assert_eq!(batches[2].rel_parent, "A");
        assert_eq!(batches[2].items[0].fs_id, "3");
        assert_eq!(batches[3].rel_parent, "B");
        assert_eq!(batches[3].items[0].fs_id, "4");

        // 无字节限制、每批最多 2 个：A(1,2), A(3), B(4)
        let by_count = split_share_leaves_into_batches(&leaves, 2, None);
        assert_eq!(by_count.len(), 3);
        assert_eq!(by_count[0].items.len(), 2);
        assert_eq!(by_count[1].items.len(), 1);
        assert_eq!(by_count[2].rel_parent, "B");
    }
}
