use bytes::Bytes;
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{OnceLock, Mutex as StdMutex};
use std::time::{Duration, Instant};

/// Google OAuth Access Token 内存缓存有效期（45 分钟）
const TOKEN_CACHE_TTL: Duration = Duration::from_secs(45 * 60);
/// 内存转换文档的最大安全体积上限（128 MB）
const MAX_EXPORT_IN_MEMORY_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone)]
struct CachedAccessToken {
    access_token: String,
    fetched_at: Instant,
}

fn token_cache() -> &'static StdMutex<HashMap<String, CachedAccessToken>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, CachedAccessToken>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(crate) fn refresh_token_fingerprint(refresh_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(refresh_token.trim().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn build_token_cache_key(mount_path: &str, refresh_token: &str) -> String {
    let clean_mp = mount_path.trim().trim_end_matches('/').to_ascii_lowercase();
    format!("{clean_mp}:{}", refresh_token_fingerprint(refresh_token))
}

/// 清除指定挂载路径的 Google Access Token 内存缓存（续签、重新挂载或改名后调用）
pub fn invalidate_gdrive_token_cache(mount_path: &str) {
    let clean_mp = mount_path.trim().trim_end_matches('/').to_ascii_lowercase();
    let prefix = format!("{clean_mp}:");
    if let Ok(mut guard) = token_cache().lock() {
        guard.retain(|k, _| k != &clean_mp && !k.starts_with(&prefix));
    }
}

#[derive(Debug, Clone)]
pub struct GoogleDriveMountCreds {
    pub mount_path: String,
    pub root_folder_id: String,
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
    pub use_online_api: bool,
    pub api_url_address: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GDriveShortcutDetails {
    #[serde(default)]
    pub(crate) target_id: String,
    #[serde(default)]
    pub(crate) target_mime_type: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GDriveFileMeta {
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) mime_type: String,
    #[serde(default)]
    pub(crate) size: Option<String>,
    #[serde(default)]
    pub(crate) modified_time: Option<String>,
    #[serde(default)]
    pub(crate) web_view_link: Option<String>,
    #[serde(default)]
    pub(crate) export_links: Option<HashMap<String, String>>,
    #[serde(default)]
    pub(crate) shortcut_details: Option<GDriveShortcutDetails>,
}

/// 特殊云端文件准备完成后的可传输源形态
pub enum PreparedSpecialSource {
    /// 已在内存中完成格式导出转换（如 `.gdoc -> .docx`、`.gsheet -> .xlsx`、`.gslides -> .pptx` 或 `.html` 云端链接书签）
    InMemoryConverted {
        final_file_name: String,
        bytes: Bytes,
    },
    /// 大体积二进制目标流（如 Google Drive 快捷方式指向真实大视频，或需 `acknowledgeAbuse=true` 的二进制文件），走 4MB 环形缓冲流式直传
    DirectBinaryStream {
        final_file_name: String,
        response: reqwest::Response,
        exact_size: u64,
    },
}

/// 跨网盘通用文件/文件夹名称兼容清洗：
/// Google Drive 允许文件名含 `:` `?` `*` `"` `<` `>` `|` `\` 或末尾句号/空格，
/// 但夸克网盘、阿里云盘与 Windows 文件系统会直接拒绝这些字符。
/// 此函数将其无损映射为对应的全角视觉字符，100% 保留可读性并消除跨盘命名拒绝。
pub fn sanitize_cross_cloud_name(raw_name: &str) -> String {
    let mut out = String::with_capacity(raw_name.len() + 4);
    for ch in raw_name.chars() {
        match ch {
            ':' => out.push('：'),
            '?' => out.push('？'),
            '*' => out.push('＊'),
            '"' => out.push('＂'),
            '<' => out.push('＜'),
            '>' => out.push('＞'),
            '|' => out.push('｜'),
            '\\' | '/' => out.push('_'),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }

    let trimmed = out
        .trim_matches(|c: char| c.is_whitespace())
        .trim_end_matches(['.', ' ']);

    if trimmed.is_empty() {
        "unnamed_item".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 为导出的文件智能补齐目标格式后缀（若原名已具备相同后缀则不重复添加）
pub fn append_extension_if_missing(base_name: &str, ext_with_dot: &str) -> String {
    let clean_base = sanitize_cross_cloud_name(base_name);
    if ext_with_dot.is_empty() {
        return clean_base;
    }
    let lower_base = clean_base.to_ascii_lowercase();
    let lower_ext = ext_with_dot.to_ascii_lowercase();
    if lower_base.ends_with(&lower_ext) {
        clean_base
    } else {
        format!("{clean_base}{ext_with_dot}")
    }
}

pub(crate) fn escape_gdrive_query_literal(s: &str) -> String {
    let mut escaped = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch == '\\' || ch == '\'' {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

pub(crate) fn build_google_http_client(effective_proxy: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(12));
    if let Some(proxy_url) = effective_proxy.filter(|s| !s.trim().is_empty()) {
        let proxy = reqwest::Proxy::all(proxy_url.trim())
            .map_err(|e| format!("配置 Google 导出代理 ({proxy_url}) 失败: {e}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| format!("创建 Google API 客户端失败: {e}"))
}

/// 从本地 OpenList 存储列表中匹配 `src_path` 对应的 GoogleDrive 挂载凭证
pub(crate) async fn find_gdrive_mount_creds(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    src_path: &str,
) -> Result<Option<GoogleDriveMountCreds>, String> {
    let resp = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", admin_token)
        .send()
        .await
        .map_err(|e| format!("查询 OpenList 存储配置失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 OpenList 存储配置失败: {e}"))?;

    let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) else {
        return Ok(None);
    };

    let mut best_match: Option<GoogleDriveMountCreds> = None;

    for item in arr {
        let disabled = item
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if disabled {
            continue;
        }
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.eq_ignore_ascii_case("GoogleDrive") {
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

        let matches_prefix =
            src_path == mount_path || src_path.starts_with(&format!("{mount_path}/"));
        if !matches_prefix {
            continue;
        }

        let is_longer = best_match
            .as_ref()
            .map(|prev| mount_path.len() > prev.mount_path.len())
            .unwrap_or(true);
        if !is_longer {
            continue;
        }

        let addition_raw = item
            .get("addition")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let addition: Value = serde_json::from_str(addition_raw).unwrap_or(Value::Null);

        let refresh_token = addition
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if refresh_token.is_empty() {
            continue;
        }

        let root_folder_id = addition
            .get("root_folder_id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("root")
            .to_string();

        let client_id = addition
            .get("client_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let client_secret = addition
            .get("client_secret")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let use_online_api = addition
            .get("use_online_api")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let api_url_address = addition
            .get("api_url_address")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        best_match = Some(GoogleDriveMountCreds {
            mount_path,
            root_folder_id,
            refresh_token,
            client_id,
            client_secret,
            use_online_api,
            api_url_address,
        });
    }

    Ok(best_match)
}

/// 查找本地已配置的任一 GoogleDrive 存储凭证（供分享链接解析与同盘/跨盘转存复用）
pub(crate) async fn find_any_gdrive_mount_creds(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
) -> Result<Option<GoogleDriveMountCreds>, String> {
    let resp = local_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", admin_token)
        .send()
        .await
        .map_err(|e| format!("查询 OpenList 存储配置失败: {e}"))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 OpenList 存储配置失败: {e}"))?;

    let Some(arr) = body.pointer("/data/content").and_then(|v| v.as_array()) else {
        return Ok(None);
    };

    let mut fallback_disabled: Option<GoogleDriveMountCreds> = None;

    for item in arr {
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.eq_ignore_ascii_case("GoogleDrive") {
            continue;
        }
        let disabled = item
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mount_path = item
            .get("mount_path")
            .and_then(|v| v.as_str())
            .unwrap_or("/gdrive")
            .trim_end_matches('/')
            .to_string();

        let addition_raw = item
            .get("addition")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let addition: Value = serde_json::from_str(addition_raw).unwrap_or(Value::Null);
        let refresh_token = addition
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if refresh_token.is_empty() {
            continue;
        }

        let creds = GoogleDriveMountCreds {
            mount_path,
            root_folder_id: addition
                .get("root_folder_id")
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("root")
                .to_string(),
            refresh_token,
            client_id: addition
                .get("client_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            client_secret: addition
                .get("client_secret")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            use_online_api: addition
                .get("use_online_api")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            api_url_address: addition
                .get("api_url_address")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        };

        if !disabled {
            return Ok(Some(creds));
        }
        if fallback_disabled.is_none() {
            fallback_disabled = Some(creds);
        }
    }

    Ok(fallback_disabled)
}

pub(crate) async fn obtain_gdrive_access_token(
    g_client: &reqwest::Client,
    creds: &GoogleDriveMountCreds,
) -> Result<String, String> {
    let cache_key = build_token_cache_key(&creds.mount_path, &creds.refresh_token);
    if let Ok(guard) = token_cache().lock() {
        if let Some(cached) = guard.get(&cache_key) {
            if cached.fetched_at.elapsed() < TOKEN_CACHE_TTL {
                return Ok(cached.access_token.clone());
            }
        }
    }

    let access_token = if !creds.client_id.is_empty() && !creds.client_secret.is_empty() {
        let resp = g_client
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("client_id", creds.client_id.as_str()),
                ("client_secret", creds.client_secret.as_str()),
                ("refresh_token", creds.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| format!("刷新 Google Drive 访问令牌失败: {e}"))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 Google OAuth 令牌响应失败: {e}"))?;

        if let Some(token) = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            token.to_string()
        } else {
            let err_code = body.get("error").and_then(|v| v.as_str()).unwrap_or("");
            if err_code.eq_ignore_ascii_case("invalid_grant") {
                return Err(
                    "Google Drive 刷新令牌已过期或被吊销 (invalid_grant)：若 Google Cloud 项目的「OAuth 同意屏幕 / Audience」处于「测试 (Testing)」状态，Google 会强制每 7 天吊销令牌。请发布为生产环境后在设置中一键续签".to_string(),
                );
            }
            return Err(format!("Google OAuth 未返回 access_token: {body}"));
        }
    } else if creds.use_online_api && !creds.api_url_address.is_empty() {
        // 对齐 OpenList google_drive/util.go：在线续签接口使用 GET Query (`refresh_ui` / `server_use` / `driver_txt`)
        let mut renew_url = Url::parse(&creds.api_url_address)
            .map_err(|e| format!("在线令牌刷新地址无效 ({}): {e}", creds.api_url_address))?;
        renew_url
            .query_pairs_mut()
            .append_pair("refresh_ui", creds.refresh_token.trim())
            .append_pair("server_use", "true")
            .append_pair("driver_txt", "googleui_go");
        let resp = g_client
            .get(renew_url)
            .send()
            .await
            .map_err(|e| format!("请求在线令牌刷新接口失败: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析在线令牌响应失败: {e}"))?;
        body.get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| {
                let err_txt = body
                    .get("text")
                    .or_else(|| body.get("error_description"))
                    .or_else(|| body.get("error"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("未返回 access_token");
                format!("在线刷新 Google Drive 令牌失败: {err_txt}")
            })?
    } else {
        return Err("Google Drive 挂载配置缺少 Client ID / Client Secret，无法导出在线文档".to_string());
    };

    if let Ok(mut guard) = token_cache().lock() {
        guard.insert(
            cache_key,
            CachedAccessToken {
                access_token: access_token.clone(),
                fetched_at: Instant::now(),
            },
        );
    }

    Ok(access_token)
}

pub(crate) async fn get_gdrive_file_by_id(
    g_client: &reqwest::Client,
    access_token: &str,
    file_id: &str,
) -> Result<GDriveFileMeta, String> {
    let mut url = Url::parse(&format!(
        "https://www.googleapis.com/drive/v3/files/{file_id}"
    ))
    .map_err(|e| format!("构造 Google 文件详情 URL 失败: {e}"))?;
    url.query_pairs_mut()
        .append_pair(
            "fields",
            "id,name,mimeType,size,modifiedTime,webViewLink,exportLinks,shortcutDetails",
        )
        .append_pair("supportsAllDrives", "true");

    let resp = g_client
        .get(url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("查询 Google 文件元数据 ({file_id}) 失败: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("Google 文件 ({file_id}) 不可访问 ({status}): {text}"));
    }

    resp.json::<GDriveFileMeta>()
        .await
        .map_err(|e| format!("解析 Google 文件元数据失败: {e}"))
}

/// 沿挂载点 `root_folder_id` 逐级定位 `src_path` 对应的 Google Drive 文件元数据
pub(crate) async fn resolve_gdrive_file_by_path(
    g_client: &reqwest::Client,
    access_token: &str,
    creds: &GoogleDriveMountCreds,
    src_path: &str,
) -> Result<GDriveFileMeta, String> {
    let rel = src_path
        .strip_prefix(&creds.mount_path)
        .unwrap_or(src_path)
        .trim_matches('/');

    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err("Google Drive 源文件路径不能为空".to_string());
    }

    let mut current_parent_id = creds.root_folder_id.clone();

    for (idx, seg_name) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        let q = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            escape_gdrive_query_literal(&current_parent_id),
            escape_gdrive_query_literal(seg_name)
        );

        let mut url = Url::parse("https://www.googleapis.com/drive/v3/files")
            .map_err(|e| format!("构造 Google 文件搜索 URL 失败: {e}"))?;
        url.query_pairs_mut()
            .append_pair("q", &q)
            .append_pair(
                "fields",
                "files(id,name,mimeType,size,webViewLink,exportLinks,shortcutDetails)",
            )
            .append_pair("includeItemsFromAllDrives", "true")
            .append_pair("supportsAllDrives", "true")
            .append_pair("pageSize", "20");

        let resp = g_client
            .get(url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("定位 Google Drive 路径段「{seg_name}」失败: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            return Err(format!(
                "查询 Google Drive 路径段「{seg_name}」返回 HTTP {status}: {detail}"
            ));
        }

        let payload: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 Google Drive 目录查询结果失败: {e}"))?;

        let files: Vec<GDriveFileMeta> = payload
            .get("files")
            .cloned()
            .map(|v| serde_json::from_value(v).unwrap_or_default())
            .unwrap_or_default();

        if files.is_empty() {
            return Err(format!("在 Google Drive 中未找到路径项「{seg_name}」"));
        }

        let chosen = if is_last {
            files
                .iter()
                .find(|f| f.mime_type != "application/vnd.google-apps.folder")
                .or_else(|| files.first())
                .cloned()
                .unwrap()
        } else {
            files
                .iter()
                .find(|f| {
                    f.mime_type == "application/vnd.google-apps.folder"
                        || f.shortcut_details
                            .as_ref()
                            .map(|s| s.target_mime_type == "application/vnd.google-apps.folder")
                            .unwrap_or(false)
                })
                .or_else(|| files.first())
                .cloned()
                .unwrap()
        };

        if is_last {
            return Ok(chosen);
        }

        // 若中间目录是 Google Drive 文件夹快捷方式，自动解引用其真实目标目录 ID
        if chosen.mime_type == "application/vnd.google-apps.shortcut" {
            if let Some(sc) = chosen.shortcut_details.as_ref() {
                if !sc.target_id.is_empty() {
                    current_parent_id = sc.target_id.clone();
                    continue;
                }
            }
        }
        current_parent_id = chosen.id;
    }

    Err("未能解析 Google Drive 目标文件".to_string())
}

/// 针对每种 Google Workspace 原生 MIME 类型返回按优先级排序的 `(export_mime, file_ext)` 列表
fn export_candidates_for_google_mime(
    google_mime: &str,
) -> Option<&'static [(&'static str, &'static str)]> {
    match google_mime {
        "application/vnd.google-apps.document" => Some(&[
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                ".docx",
            ),
            ("application/pdf", ".pdf"),
            ("text/plain", ".txt"),
        ]),
        "application/vnd.google-apps.spreadsheet" => Some(&[
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                ".xlsx",
            ),
            ("application/pdf", ".pdf"),
            ("text/csv", ".csv"),
        ]),
        "application/vnd.google-apps.presentation" => Some(&[
            (
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                ".pptx",
            ),
            ("application/pdf", ".pdf"),
        ]),
        "application/vnd.google-apps.drawing" => Some(&[
            ("image/png", ".png"),
            ("image/svg+xml", ".svg"),
            ("application/pdf", ".pdf"),
        ]),
        "application/vnd.google-apps.script" => {
            Some(&[("application/vnd.google-apps.script+json", ".json")])
        }
        "application/vnd.google-apps.jam" => Some(&[("application/pdf", ".pdf")]),
        "application/vnd.google-apps.vid" => Some(&[("video/mp4", ".mp4")]),
        "application/vnd.google-apps.site" => {
            Some(&[("text/plain", ".txt"), ("text/html", ".html")])
        }
        _ => None,
    }
}

fn build_cloud_link_html_bookmark(title: &str, target_url: &str, mime_note: &str) -> Bytes {
    let safe_title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let safe_url = target_url.replace('"', "%22");
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta http-equiv="refresh" content="0;url={safe_url}" />
<title>{safe_title}</title>
<style>
body{{font-family:-apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei UI",sans-serif;background:#F8F9FA;color:#09090B;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:24px}}
.card{{max-width:460px;background:#FFFFFF;border:1px solid rgba(9,9,11,0.1);border-radius:24px;padding:28px;box-shadow:0 12px 32px rgba(0,0,0,0.06);text-align:center}}
h1{{font-size:16px;margin:0 0 8px;word-break:break-all}}
p{{font-size:12px;color:rgba(9,9,11,0.6);line-height:1.6;margin:0 0 18px}}
a{{display:inline-block;background:#09090B;color:#FFF;text-decoration:none;font-size:12px;font-weight:600;padding:10px 22px;border-radius:999px}}
</style>
</head>
<body>
<div class="card">
  <h1>{safe_title}</h1>
  <p>此项目为云端交互对象（{mime_note}），已为您保留原始在线访问入口。</p>
  <a href="{safe_url}" rel="noopener noreferrer">在浏览器中打开原链接</a>
</div>
</body>
</html>
"#
    );
    Bytes::from(html.into_bytes())
}

async fn read_response_bounded(resp: reqwest::Response) -> Result<Bytes, String> {
    let full = resp
        .bytes()
        .await
        .map_err(|e| format!("读取导出文档字节流失败: {e}"))?;
    if full.len() > MAX_EXPORT_IN_MEMORY_BYTES {
        return Err(format!(
            "在线文档导出体积超过安全内存上限 ({} MB)",
            MAX_EXPORT_IN_MEMORY_BYTES / (1024 * 1024)
        ));
    }
    Ok(full)
}

/// 尝试将单个 Google Workspace 文件导出为标准通用格式字节流（内置 `exportLinks` 超 10MB 回退机制）
async fn export_google_workspace_item(
    g_client: &reqwest::Client,
    access_token: &str,
    meta: &GDriveFileMeta,
    original_display_name: &str,
) -> Result<PreparedSpecialSource, String> {
    if let Some(candidates) = export_candidates_for_google_mime(&meta.mime_type) {
        let mut last_err = String::new();

        for (export_mime, ext) in candidates {
            // 通道 1：Google Drive v3 标准 files.export 接口
            let mut export_url = Url::parse(&format!(
                "https://www.googleapis.com/drive/v3/files/{}/export",
                meta.id
            ))
            .map_err(|e| format!("构造 Google Export URL 失败: {e}"))?;
            export_url
                .query_pairs_mut()
                .append_pair("mimeType", export_mime);

            match g_client
                .get(export_url)
                .bearer_auth(access_token)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let bytes = read_response_bounded(resp).await?;
                    return Ok(PreparedSpecialSource::InMemoryConverted {
                        final_file_name: append_extension_if_missing(original_display_name, ext),
                        bytes,
                    });
                }
                Ok(resp) => {
                    let status = resp.status();
                    let err_txt = resp.text().await.unwrap_or_default();
                    last_err = format!("HTTP {status}: {err_txt}");

                    // 通道 2：若遇到 >10MB 导出限制，尝试元数据自带的直接 `exportLinks`
                    if let Some(link) = meta
                        .export_links
                        .as_ref()
                        .and_then(|m| m.get(*export_mime))
                    {
                        if let Ok(r2) = g_client.get(link).bearer_auth(access_token).send().await {
                            if r2.status().is_success() {
                                let bytes = read_response_bounded(r2).await?;
                                return Ok(PreparedSpecialSource::InMemoryConverted {
                                    final_file_name: append_extension_if_missing(
                                        original_display_name,
                                        ext,
                                    ),
                                    bytes,
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }

        // 若所有二进制导出均不支持（例如特殊受限站点），回退生成 `.html` 在线访问入口，确保不丢数据
        let link = meta
            .web_view_link
            .clone()
            .unwrap_or_else(|| format!("https://drive.google.com/open?id={}", meta.id));
        let html_bytes = build_cloud_link_html_bookmark(
            original_display_name,
            &link,
            &format!("{} · {}", meta.mime_type, last_err),
        );
        return Ok(PreparedSpecialSource::InMemoryConverted {
            final_file_name: append_extension_if_missing(original_display_name, ".html"),
            bytes: html_bytes,
        });
    }

    // 其它无导出接口的 `application/vnd.google-apps.*`（如 Google Forms 问卷、My Maps 地图等）
    // 优先检查 `exportLinks` 是否有可用导出项，否则转为可一键打开的 `.html` 快捷页
    if let Some(links) = meta.export_links.as_ref() {
        let preferred_mimes = [
            ("application/pdf", ".pdf"),
            ("application/zip", ".zip"),
            ("text/plain", ".txt"),
        ];
        for (mime, ext) in preferred_mimes {
            if let Some(url) = links.get(mime) {
                if let Ok(resp) = g_client.get(url).bearer_auth(access_token).send().await {
                    if resp.status().is_success() {
                        let bytes = read_response_bounded(resp).await?;
                        return Ok(PreparedSpecialSource::InMemoryConverted {
                            final_file_name: append_extension_if_missing(
                                original_display_name,
                                ext,
                            ),
                            bytes,
                        });
                    }
                }
            }
        }
    }

    let link = meta
        .web_view_link
        .clone()
        .unwrap_or_else(|| format!("https://drive.google.com/open?id={}", meta.id));
    let html_bytes = build_cloud_link_html_bookmark(original_display_name, &link, &meta.mime_type);
    Ok(PreparedSpecialSource::InMemoryConverted {
        final_file_name: append_extension_if_missing(original_display_name, ".html"),
        bytes: html_bytes,
    })
}

/// 当常规 `/d/...` 流式读取返回 HTTP 403/400 等非预期状态时，尝试通过云端原生 API 智能转换或解引用流读取：
/// - Google Docs / Sheets / Slides / Drawings / Script / Jamboard / Vids -> 自动导出为 `.docx` / `.xlsx` / `.pptx` / `.png` / `.json` / `.pdf` / `.mp4`
/// - Google Drive Shortcut（快捷方式）-> 自动追踪目标文件直传二进制流或导出在线文档（目标失效时保留 `.html` 链接备份）
/// - Google Forms / Maps 等纯云端交互应用 -> 自动转换为 `.html` 在线跳转页
/// - 触发滥用警告的普通二进制文件 -> 自动携带 `acknowledgeAbuse=true` 开启流式直传
pub async fn try_prepare_special_cloud_source(
    local_client: &reqwest::Client,
    base_url: &str,
    admin_token: &str,
    effective_proxy: Option<&str>,
    src_path: &str,
) -> Result<Option<PreparedSpecialSource>, String> {
    let Some(creds) = find_gdrive_mount_creds(local_client, base_url, admin_token, src_path).await?
    else {
        return Ok(None);
    };

    let g_client = build_google_http_client(effective_proxy)?;
    let access_token = obtain_gdrive_access_token(&g_client, &creds).await?;
    let target_meta =
        resolve_gdrive_file_by_path(&g_client, &access_token, &creds, src_path).await?;

    let original_name = src_path
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(&target_meta.name)
        .to_string();

    let prepared = prepare_gdrive_meta_for_transfer(
        &g_client,
        &access_token,
        target_meta,
        Some(&original_name),
    )
    .await?;
    Ok(Some(prepared))
}

/// 将任意已知 `GDriveFileMeta`（含在线文档 `.gdoc`/`.gsheet`/`.gslides`、Shortcut 快捷方式与普通二进制文件）
/// 准备为可流式跨盘写入的 `PreparedSpecialSource`（供本地跨盘传输与 Google Drive 分享链接转存共同复用）
pub(crate) async fn prepare_gdrive_meta_for_transfer(
    g_client: &reqwest::Client,
    access_token: &str,
    mut target_meta: GDriveFileMeta,
    preferred_display_name: Option<&str>,
) -> Result<PreparedSpecialSource, String> {
    let original_name = preferred_display_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&target_meta.name)
        .to_string();

    // 若为 Google Drive 快捷方式，最多递归解引用 3 层追踪真实目标对象
    for _ in 0..3 {
        if target_meta.mime_type != "application/vnd.google-apps.shortcut" {
            break;
        }
        let target_id = target_meta
            .shortcut_details
            .as_ref()
            .map(|s| s.target_id.trim().to_string())
            .unwrap_or_default();

        if target_id.is_empty() {
            let fallback_url = target_meta
                .web_view_link
                .clone()
                .unwrap_or_else(|| format!("https://drive.google.com/open?id={}", target_meta.id));
            return Ok(PreparedSpecialSource::InMemoryConverted {
                final_file_name: append_extension_if_missing(&original_name, ".html"),
                bytes: build_cloud_link_html_bookmark(
                    &original_name,
                    &fallback_url,
                    "Google Drive 快捷方式",
                ),
            });
        }

        match get_gdrive_file_by_id(g_client, access_token, &target_id).await {
            Ok(resolved) => {
                target_meta = resolved;
            }
            Err(_) => {
                let fallback_url = format!("https://drive.google.com/open?id={target_id}");
                return Ok(PreparedSpecialSource::InMemoryConverted {
                    final_file_name: append_extension_if_missing(&original_name, ".html"),
                    bytes: build_cloud_link_html_bookmark(
                        &original_name,
                        &fallback_url,
                        "外部受限或已失效的 Google Drive 快捷方式",
                    ),
                });
            }
        }
    }

    // 情况 A：Google Workspace 在线编辑器文档 / 云端原生应用对象 (`application/vnd.google-apps.*`)
    if target_meta
        .mime_type
        .starts_with("application/vnd.google-apps.")
    {
        return export_google_workspace_item(g_client, access_token, &target_meta, &original_name)
            .await;
    }

    // 情况 B：真实二进制文件
    let mut dl_url = Url::parse(&format!(
        "https://www.googleapis.com/drive/v3/files/{}",
        target_meta.id
    ))
    .map_err(|e| format!("构造 Google 二进制流 URL 失败: {e}"))?;
    dl_url
        .query_pairs_mut()
        .append_pair("alt", "media")
        .append_pair("supportsAllDrives", "true")
        .append_pair("acknowledgeAbuse", "true");

    let dl_resp = g_client
        .get(dl_url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("打开 Google Drive 二进制流失败: {e}"))?;

    if !dl_resp.status().is_success() {
        let status = dl_resp.status();
        let txt = dl_resp.text().await.unwrap_or_default();
        return Err(format!("Google Drive 二进制流拒绝访问 ({status}): {txt}"));
    }

    let final_name = if !original_name.contains('.') && target_meta.name.contains('.') {
        if let Some((_, real_ext)) = target_meta.name.rsplit_once('.') {
            append_extension_if_missing(&original_name, &format!(".{real_ext}"))
        } else {
            sanitize_cross_cloud_name(&original_name)
        }
    } else {
        sanitize_cross_cloud_name(&original_name)
    };

    let parsed_size = target_meta
        .size
        .as_deref()
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| dl_resp.content_length())
        .unwrap_or(0);

    if parsed_size > 0 {
        Ok(PreparedSpecialSource::DirectBinaryStream {
            final_file_name: final_name,
            response: dl_resp,
            exact_size: parsed_size,
        })
    } else {
        let bytes = read_response_bounded(dl_resp).await?;
        Ok(PreparedSpecialSource::InMemoryConverted {
            final_file_name: final_name,
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_cross_cloud_name_and_extension() {
        assert_eq!(
            sanitize_cross_cloud_name("素人:寸止?女王*测试\"<>| "),
            "素人：寸止？女王＊测试＂＜＞｜"
        );
        assert_eq!(sanitize_cross_cloud_name("trailing.dot... "), "trailing.dot");
        assert_eq!(
            append_extension_if_missing("素人女大生·寸止女王", ".docx"),
            "素人女大生·寸止女王.docx"
        );
        assert_eq!(
            append_extension_if_missing("report.DOCX", ".docx"),
            "report.DOCX"
        );
        assert_eq!(
            sanitize_cross_cloud_name(
                "BBC 6 Minute English: Why do we yawn? | Part 1 *HD* \"2026\" <CC>.mp4"
            ),
            "BBC 6 Minute English： Why do we yawn？ ｜ Part 1 ＊HD＊ ＂2026＂ ＜CC＞.mp4"
        );
    }

    #[test]
    fn test_escape_gdrive_query_literal() {
        assert_eq!(
            escape_gdrive_query_literal("Bob's \\ Folder"),
            "Bob\\'s \\\\ Folder"
        );
    }

    #[tokio::test]
    async fn test_pc_bug_034_online_renewapi_get_query_and_token_cache_invalidation() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex;

        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let req_log = requests.clone();
        tokio::spawn(async move {
            let mut seq = 0u32;
            while let Ok((mut sock, _)) = listener.accept().await {
                seq += 1;
                let log_ref = req_log.clone();
                let current_seq = seq;
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first = req.lines().next().unwrap_or("").to_string();
                    log_ref.lock().await.push(first);
                    let body = serde_json::json!({
                        "access_token": format!("ya29.online_token_{current_seq}"),
                        "refresh_token": "rt_rotated"
                    });
                    let bytes = serde_json::to_vec(&body).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&bytes).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mount_path = format!("/gdrive_pc034_cache_{}", std::process::id());
        invalidate_gdrive_token_cache(&mount_path);

        let creds_a = GoogleDriveMountCreds {
            mount_path: mount_path.clone(),
            root_folder_id: "root".to_string(),
            refresh_token: "rt_token_alpha".to_string(),
            client_id: String::new(),
            client_secret: String::new(),
            use_online_api: true,
            api_url_address: format!("http://{addr}/googleui/renewapi"),
        };

        // 1. 首次获取走 GET + OpenList 规范 Query 参数，并写入缓存
        let t1 = obtain_gdrive_access_token(&client, &creds_a).await.unwrap();
        assert_eq!(t1, "ya29.online_token_1");
        let t1_cached = obtain_gdrive_access_token(&client, &creds_a).await.unwrap();
        assert_eq!(t1_cached, "ya29.online_token_1");
        assert_eq!(requests.lock().await.len(), 1);
        let first_req = requests.lock().await[0].clone();
        assert!(first_req.starts_with("GET /googleui/renewapi?"));
        assert!(first_req.contains("refresh_ui=rt_token_alpha"));
        assert!(first_req.contains("server_use=true"));
        assert!(first_req.contains("driver_txt=googleui_go"));

        // 2. 更换 refresh_token 后绝不能命中旧缓存，必须重新刷新
        let mut creds_b = creds_a.clone();
        creds_b.refresh_token = "rt_token_beta".to_string();
        let t2 = obtain_gdrive_access_token(&client, &creds_b).await.unwrap();
        assert_eq!(t2, "ya29.online_token_2");
        assert_eq!(requests.lock().await.len(), 2);

        // 3. 显式失效挂载路径缓存后再次请求必须重新刷新
        invalidate_gdrive_token_cache(&mount_path);
        let t3 = obtain_gdrive_access_token(&client, &creds_b).await.unwrap();
        assert_eq!(t3, "ya29.online_token_3");
        assert_eq!(requests.lock().await.len(), 3);
    }
}
