use crate::fs_ops::{encode_cloud_path_for_url, join_cloud_path, normalize_cloud_path};
use crate::storage::percent_encode_component;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONNECTION, RANGE, USER_AGENT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as TokioMutex, OwnedSemaphorePermit, Semaphore};

const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 同时从电脑拉取文件的全局并发槽位上限（防止用户开 8 并发通道把 DERP / 5G 隧道打爆导致集体超时）
const COMPUTER_PULL_FILE_SLOTS: usize = 2;
/// 小于等于该阈值的文件直接单块顺序拉取，零额外建连开销
const SINGLE_CHUNK_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;
/// 单个分块写盘合并缓冲（256 KB，降低 syscall 频率且总内存占用极低）
const WRITE_COALESCE_BYTES: usize = 256 * 1024;
/// 单个分块最大独立重试次数（只重下当前未完成字节，绝不退回 0%）
const MAX_CHUNK_ATTEMPTS: usize = 6;
/// 单个分块建立 TCP 连接超时
const CHUNK_CONNECT_TIMEOUT_SECS: u64 = 12;
/// 单个分块等待 HTTP 响应头超时
const CHUNK_HEADER_TIMEOUT_SECS: u64 = 18;
/// 单个分块数据流空闲停滞超时（15 秒无新字节立即掐断重连，彻底消除“一直卡着”）
const CHUNK_STALL_TIMEOUT_SECS: u64 = 15;

static COMPUTER_PULL_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static ACTIVE_COMPUTER_PULLS: AtomicUsize = AtomicUsize::new(0);
static REMOTE_LOGIN_TOKEN_CACHE: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();

fn computer_pull_semaphore() -> &'static Arc<Semaphore> {
    COMPUTER_PULL_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(COMPUTER_PULL_FILE_SLOTS)))
}

fn remote_token_cache() -> &'static StdMutex<HashMap<String, String>> {
    REMOTE_LOGIN_TOKEN_CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

struct ActivePullGuard;

impl ActivePullGuard {
    fn enter() -> Self {
        ACTIVE_COMPUTER_PULLS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for ActivePullGuard {
    fn drop(&mut self) {
        ACTIVE_COMPUTER_PULLS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRouteKind {
    LanDirect,
    TailscaleP2P,
    TailscaleRelay,
    LocalProxy,
}

impl PullRouteKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::LanDirect => "局域网直连",
            Self::TailscaleP2P => "P2P直连",
            Self::TailscaleRelay => "隧道分块",
            Self::LocalProxy => "直写分块",
        }
    }

    /// 根据链路特征和当前并行文件数，自适应选择最优分块尺寸与单文件分块并发路数
    pub fn tune_chunk_params(self, file_size: u64, active_files: usize) -> (u64, usize) {
        if file_size <= SINGLE_CHUNK_THRESHOLD_BYTES {
            return (file_size.max(1), 1);
        }
        match self {
            Self::LanDirect => {
                let conc = if active_files <= 1 { 3 } else { 2 };
                (4 * 1024 * 1024, conc)
            }
            Self::TailscaleP2P => {
                let conc = if active_files <= 1 { 3 } else { 2 };
                (2 * 1024 * 1024, conc)
            }
            Self::TailscaleRelay | Self::LocalProxy => {
                // DERP 高延迟/易抖动链路下，1MB 小分块 + 多路并发既突破单流 BDP 瓶颈，又保证任意抖动秒级恢复不丢进度
                let conc = if active_files <= 1 { 4 } else { 2 };
                (1024 * 1024, conc)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedPullSource {
    pub download_url: String,
    pub auth_header: Option<String>,
    pub exact_size: u64,
    pub route_kind: PullRouteKind,
    pub direct_computer: bool,
}

#[derive(Debug, Clone)]
struct ComputerMountUpstream {
    endpoint_url: String,
    root_folder_path: String,
    token: String,
    username: String,
    password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartResumeState {
    src_path: String,
    total_size: u64,
    chunk_size: u64,
    total_chunks: usize,
    completed: Vec<bool>,
}

/// 分块直写本地文件的实时进度快照
#[derive(Debug, Clone)]
pub struct DirectLocalPullProgress {
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub stage: &'static str, // "streaming" | "reconnecting" | "resumed" | "finalizing"
    pub route_label: &'static str,
    pub active_workers: usize,
    pub reconnecting_chunk: Option<usize>,
    pub total_chunks: usize,
}

fn check_cancel(cancel_flag: &AtomicBool) -> Result<(), String> {
    if cancel_flag.load(Ordering::Acquire) {
        Err("任务已被用户取消（源盘文件已安全保留）".to_string())
    } else {
        Ok(())
    }
}

async fn sleep_cancelable(total_ms: u64, cancel_flag: &AtomicBool) -> Result<(), String> {
    let mut left = total_ms;
    while left > 0 {
        check_cancel(cancel_flag)?;
        let step = left.min(60);
        tokio::time::sleep(Duration::from_millis(step)).await;
        left = left.saturating_sub(step);
    }
    check_cancel(cancel_flag)
}

async fn acquire_computer_pull_slot(
    cancel_flag: &AtomicBool,
) -> Result<OwnedSemaphorePermit, String> {
    let sem = computer_pull_semaphore().clone();
    loop {
        check_cancel(cancel_flag)?;
        match tokio::time::timeout(Duration::from_millis(120), sem.clone().acquire_owned()).await {
            Ok(Ok(permit)) => {
                check_cancel(cancel_flag)?;
                return Ok(permit);
            }
            Ok(Err(_)) => return Err("电脑拉取调度池已关闭".to_string()),
            Err(_) => continue,
        }
    }
}

fn fnv1a_64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn parse_addition_json(item: &Value) -> Option<Value> {
    if let Some(s) = item.get("addition").and_then(|v| v.as_str()) {
        serde_json::from_str::<Value>(s).ok()
    } else if item.get("addition").is_some_and(|v| v.is_object()) {
        item.get("addition").cloned()
    } else {
        None
    }
}

fn sanitize_relative_fs_segments(rel: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." || seg.contains('\0') || seg.contains('\\') {
            return None;
        }
        out.push(seg.to_string());
    }
    Some(out)
}

fn ensure_safe_file_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(format!("非法目标文件名: {name}"));
    }
    Ok(trimmed)
}

/// 将虚拟路径（如 `/local/Download` 或 Windows `/local/F盘/Release`）解析为本机真实物理目录。
/// 若目标不在本机活跃 `Local` 驱动下，返回 `None`，调用方平滑回退通用 `PUT /api/fs/put`。
pub async fn resolve_local_storage_fs_dir(
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    dst_cloud_dir: &str,
) -> Option<PathBuf> {
    let clean_dst = normalize_cloud_path(dst_cloud_dir);
    let resp = control_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", token)
        .send()
        .await
        .ok()?;
    let body: Value = resp.json().await.ok()?;
    let arr = body.pointer("/data/content")?.as_array()?;

    let mut best: Option<(String, String)> = None; // (mount_path, root_folder_path)
    for item in arr {
        let disabled = item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
        if disabled {
            continue;
        }
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.eq_ignore_ascii_case("local") {
            continue;
        }
        let mp = normalize_cloud_path(item.get("mount_path").and_then(|v| v.as_str()).unwrap_or(""));
        if mp == "/" {
            continue;
        }
        let matches = clean_dst == mp
            || (clean_dst.len() > mp.len()
                && clean_dst.starts_with(&mp)
                && clean_dst.as_bytes().get(mp.len()) == Some(&b'/'));
        if !matches {
            continue;
        }
        let Some(add) = parse_addition_json(item) else {
            continue;
        };
        let root_folder = add
            .get("root_folder_path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if root_folder.is_empty() {
            continue;
        }
        let is_longer = best
            .as_ref()
            .map(|(cur_mp, _)| mp.len() > cur_mp.len())
            .unwrap_or(true);
        if is_longer {
            best = Some((mp, root_folder));
        }
    }

    let (mount_path, root_folder) = best?;
    let rel_str = clean_dst
        .strip_prefix(&mount_path)
        .unwrap_or("")
        .trim_start_matches('/');
    let rel_segs = sanitize_relative_fs_segments(rel_str)?;

    let mut full_dir = PathBuf::from(&root_folder);
    for seg in rel_segs {
        full_dir.push(seg);
    }

    // 二次路径规范防御：不允许任何 ParentDir 组件
    if full_dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }

    if !full_dir.exists() {
        if tokio::fs::create_dir_all(&full_dir).await.is_err() {
            return None;
        }
    }
    if full_dir.is_dir() {
        Some(full_dir)
    } else {
        None
    }
}

/// 强制将电脑端返回的 `raw_url` 锚定到当前实际可达的 `endpoint_url`（避免电脑端 `site_url` 或 `0.0.0.0` 导致手机直连失败）
pub fn rewrite_computer_raw_url_origin(endpoint_url: &str, raw_url: &str) -> Option<String> {
    let trimmed_raw = raw_url.trim();
    if trimmed_raw.is_empty() {
        return None;
    }
    let ep = Url::parse(endpoint_url.trim()).ok()?;
    if trimmed_raw.starts_with('/') {
        let mut merged = ep.clone();
        if let Some((p, q)) = trimmed_raw.split_once('?') {
            merged.set_path(p);
            merged.set_query(Some(q));
        } else {
            merged.set_path(trimmed_raw);
            merged.set_query(None);
        }
        return Some(merged.to_string());
    }
    let parsed_raw = Url::parse(trimmed_raw).ok()?;
    let path = parsed_raw.path();
    // 电脑端本地磁盘文件走 `/p/...` 或 `/d/...`，一律重写 origin 到当前活跃隧道/局域网端点
    if path.starts_with("/p/") || path.starts_with("/d/") {
        let mut merged = ep;
        merged.set_path(path);
        merged.set_query(parsed_raw.query());
        return Some(merged.to_string());
    }
    Some(trimmed_raw.to_string())
}

/// 查询 tsbridge 控制面判断当前隧道是局域网直连、P2P 直连还是 DERP 中继
async fn probe_tsbridge_route_kind(endpoint_url: &str) -> PullRouteKind {
    let Ok(parsed) = Url::parse(endpoint_url) else {
        return PullRouteKind::TailscaleRelay;
    };
    let host = parsed.host_str().unwrap_or("");
    let port = parsed.port_or_known_default().unwrap_or(5244);

    // 若不是 127.0.0.1:5247，而是直接连局域网 IP（如 192.168.x.x / 172.x.x.x / 10.x.x.x），直接判定局域网直连！
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
            if ip.is_private() {
                return PullRouteKind::LanDirect;
            }
        }
        return PullRouteKind::TailscaleP2P;
    }

    if port != crate::embedded_tailscale::DEFAULT_TSBRIDGE_PROXY_PORT {
        return PullRouteKind::LocalProxy;
    }

    let ctrl_url = format!(
        "http://127.0.0.1:{}/status",
        crate::embedded_tailscale::DEFAULT_TSBRIDGE_CONTROL_PORT
    );
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(450))
        .timeout(Duration::from_millis(850))
        .build()
    else {
        return PullRouteKind::TailscaleRelay;
    };

    let Ok(resp) = client.get(&ctrl_url).send().await else {
        return PullRouteKind::TailscaleRelay;
    };
    let Ok(body) = resp.json::<Value>().await else {
        return PullRouteKind::TailscaleRelay;
    };

    if body
        .get("active_route")
        .and_then(|v| v.as_str())
        .is_some_and(|r| r.eq_ignore_ascii_case("lan_direct"))
    {
        return PullRouteKind::LanDirect;
    }

    let target_host = body
        .get("target_host")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if let Some(peers) = body.get("peers").and_then(|v| v.as_array()) {
        for p in peers {
            let ip = p
                .get("ip")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let hn = p
                .get("hostname")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let dns = p
                .get("dns_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !target_host.is_empty() && (ip == target_host || hn == target_host || dns == target_host)
            {
                let cur_addr = p.get("cur_addr").and_then(|v| v.as_str()).unwrap_or("").trim();
                if !cur_addr.is_empty() {
                    return PullRouteKind::TailscaleP2P;
                }
                return PullRouteKind::TailscaleRelay;
            }
        }
    }

    PullRouteKind::TailscaleRelay
}

async fn lookup_computer_mount_upstream(
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Option<ComputerMountUpstream> {
    let resp = control_client
        .get(format!("{base_url}/api/admin/storage/list"))
        .header("Authorization", token)
        .send()
        .await
        .ok()?;
    let body: Value = resp.json().await.ok()?;
    let arr = body.pointer("/data/content")?.as_array()?;

    for item in arr {
        let mp = normalize_cloud_path(item.get("mount_path").and_then(|v| v.as_str()).unwrap_or(""));
        if !mp.eq_ignore_ascii_case("/computer") {
            continue;
        }
        let driver = item.get("driver").and_then(|v| v.as_str()).unwrap_or("");
        if !driver.eq_ignore_ascii_case("openlist") && !driver.eq_ignore_ascii_case("alist v3") {
            return None;
        }
        let add = parse_addition_json(item)?;
        let url = add
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_string();
        if url.is_empty() {
            return None;
        }
        let root_folder_path = normalize_cloud_path(
            add.get("root_folder_path")
                .and_then(|v| v.as_str())
                .unwrap_or("/local"),
        );
        let tok = add
            .get("token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let username = add
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let password = add
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return Some(ComputerMountUpstream {
            endpoint_url: url,
            root_folder_path,
            token: tok,
            username,
            password,
        });
    }
    None
}

async fn login_remote_openlist(
    client: &reqwest::Client,
    upstream: &ComputerMountUpstream,
) -> Option<String> {
    if upstream.username.is_empty() {
        return None;
    }
    let resp = client
        .post(format!("{}/api/auth/login", upstream.endpoint_url))
        .json(&json!({
            "username": upstream.username,
            "password": upstream.password,
        }))
        .send()
        .await
        .ok()?;
    let body: Value = resp.json().await.ok()?;
    if body.get("code").and_then(|v| v.as_i64()) != Some(200) {
        return None;
    }
    let tk = body
        .pointer("/data/token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let cache_key = format!("{}|{}", upstream.endpoint_url, upstream.username);
    if let Ok(mut g) = remote_token_cache().lock() {
        g.insert(cache_key, tk.clone());
    }
    Some(tk)
}

async fn try_resolve_computer_upstream_direct_url(
    control_client: &reqwest::Client,
    upstream: &ComputerMountUpstream,
    src_cloud_path: &str,
) -> Option<ResolvedPullSource> {
    let clean_src = normalize_cloud_path(src_cloud_path);
    let rel_after_computer = clean_src
        .strip_prefix("/computer/")
        .or_else(|| clean_src.strip_prefix("/Computer/"))?;
    let remote_path = join_cloud_path(&upstream.root_folder_path, rel_after_computer);

    let cache_key = format!("{}|{}", upstream.endpoint_url, upstream.username);
    let mut auth_tok = if !upstream.token.is_empty() {
        upstream.token.clone()
    } else {
        remote_token_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(&cache_key).cloned())
            .unwrap_or_default()
    };

    if auth_tok.is_empty() && !upstream.username.is_empty() {
        if let Some(fresh) = login_remote_openlist(control_client, upstream).await {
            auth_tok = fresh;
        }
    }

    for attempt in 0..2 {
        let mut req = control_client
            .post(format!("{}/api/fs/get", upstream.endpoint_url))
            .json(&json!({
                "path": remote_path,
                "password": "",
            }));
        if !auth_tok.is_empty() {
            req = req.header("Authorization", &auth_tok);
        }

        let Ok(resp) = req.send().await else {
            return None;
        };
        let Ok(body) = resp.json::<Value>().await else {
            return None;
        };
        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code == 200 {
            let size = body.pointer("/data/size").and_then(|v| v.as_u64()).unwrap_or(0);
            let raw_url = body
                .pointer("/data/raw_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sign = body.pointer("/data/sign").and_then(|v| v.as_str()).unwrap_or("");

            let final_url = rewrite_computer_raw_url_origin(&upstream.endpoint_url, raw_url)
                .unwrap_or_else(|| {
                    let enc = encode_cloud_path_for_url(&remote_path);
                    if sign.is_empty() {
                        format!("{}/d/{enc}", upstream.endpoint_url)
                    } else {
                        format!(
                            "{}/d/{enc}?sign={}",
                            upstream.endpoint_url,
                            percent_encode_component(sign)
                        )
                    }
                });

            let route_kind = probe_tsbridge_route_kind(&upstream.endpoint_url).await;
            return Some(ResolvedPullSource {
                download_url: final_url,
                auth_header: if auth_tok.is_empty() {
                    None
                } else {
                    Some(auth_tok)
                },
                exact_size: size,
                route_kind,
                direct_computer: true,
            });
        }

        // Token 失效时自动重新登录电脑端一次
        if (code == 401 || code == 403) && attempt == 0 && !upstream.username.is_empty() {
            if let Some(fresh) = login_remote_openlist(control_client, upstream).await {
                auth_tok = fresh;
                continue;
            }
        }
        break;
    }

    None
}

/// 解析 `/computer`（或任意源）的高速直连拉取目标：
/// - `/computer` 优先直接请求上游电脑端 OpenList `/api/fs/get`，完全绕过手机端 OpenList `/d/computer` 代理层；
/// - 任何异常情况下自动平滑回退到手机端 OpenList `/d/...?sign=...`。
pub async fn resolve_computer_or_local_source(
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_cloud_path: &str,
    hint_size: u64,
) -> Result<ResolvedPullSource, String> {
    crate::paths::require_regular_network("computer upstream resolution")?;
    let clean_src = normalize_cloud_path(src_cloud_path);
    let lower = clean_src.to_ascii_lowercase();
    if lower.starts_with("/computer/") {
        if let Some(upstream) = lookup_computer_mount_upstream(control_client, base_url, token).await
        {
            if let Some(mut direct) =
                try_resolve_computer_upstream_direct_url(control_client, &upstream, &clean_src)
                    .await
            {
                if direct.exact_size == 0 && hint_size > 0 {
                    direct.exact_size = hint_size;
                }
                return Ok(direct);
            }
        }
    }

    // 兜底：通过本地 OpenList `/api/fs/get` 解析签名下载流
    let get_resp = control_client
        .post(format!("{base_url}/api/fs/get"))
        .header("Authorization", token)
        .json(&json!({ "path": clean_src, "password": "" }))
        .send()
        .await
        .map_err(|e| format!("查询源文件元数据失败 ({clean_src}): {e}"))?;

    let get_body: Value = get_resp
        .json()
        .await
        .map_err(|e| format!("解析源文件元数据失败: {e}"))?;
    let code = get_body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = get_body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("源文件不可访问");
        return Err(format!("读取源文件信息失败 ({code}): {msg}"));
    }

    let queried_size = get_body
        .pointer("/data/size")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let sign = get_body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let encoded_src = encode_cloud_path_for_url(&clean_src);
    let local_dl_url = if sign.is_empty() {
        format!("{base_url}/d/{encoded_src}")
    } else {
        format!(
            "{base_url}/d/{encoded_src}?sign={}",
            percent_encode_component(sign)
        )
    };

    Ok(ResolvedPullSource {
        download_url: local_dl_url,
        auth_header: Some(token.to_string()),
        exact_size: if queried_size > 0 {
            queried_size
        } else {
            hint_size
        },
        route_kind: PullRouteKind::LocalProxy,
        direct_computer: false,
    })
}

fn build_pull_http_client(force_fresh_conn: bool) -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(CHROME_UA));
    if force_fresh_conn {
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
    }
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(CHUNK_CONNECT_TIMEOUT_SECS))
        .default_headers(headers);
    if force_fresh_conn {
        builder = builder.pool_max_idle_per_host(0);
    } else {
        builder = builder.pool_idle_timeout(Duration::from_secs(30));
    }
    builder
        .build()
        .map_err(|e| format!("初始化分块拉取客户端失败: {e}"))
}

#[cfg(windows)]
fn write_all_at(file: &std::fs::File, mut offset: u64, mut data: &[u8]) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let written = file.seek_write(data, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0 bytes",
            ));
        }
        offset += written as u64;
        data = &data[written..];
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &std::fs::File, mut offset: u64, mut data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !data.is_empty() {
        let written = file.write_at(data, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "write_at returned 0 bytes",
            ));
        }
        offset += written as u64;
        data = &data[written..];
    }
    Ok(())
}

async fn flush_chunk_buffer_at(
    file: &Arc<std::fs::File>,
    offset: u64,
    buf: Vec<u8>,
) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    let f = file.clone();
    tokio::task::spawn_blocking(move || write_all_at(&f, offset, &buf))
        .await
        .map_err(|e| format!("写盘线程异常: {e}"))?
        .map_err(|e| format!("写入本地临时分片失败: {e}"))
}

fn parse_content_range_start(header_val: &str) -> Option<u64> {
    // 形如 "bytes 1048576-2097151/44889153"
    let rest = header_val.trim().strip_prefix("bytes")?.trim();
    let (range_part, _) = rest.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn load_part_resume_state(
    state_path: &Path,
    part_path: &Path,
    src_path: &str,
    total_size: u64,
) -> Option<PartResumeState> {
    let part_meta = std::fs::metadata(part_path).ok()?;
    if part_meta.len() != total_size {
        return None;
    }
    let raw = std::fs::read_to_string(state_path).ok()?;
    let st: PartResumeState = serde_json::from_str(&raw).ok()?;
    if st.src_path != src_path || st.total_size != total_size || st.chunk_size == 0 {
        return None;
    }
    let expected_chunks = total_size.div_ceil(st.chunk_size) as usize;
    if st.total_chunks != expected_chunks || st.completed.len() != expected_chunks {
        return None;
    }
    Some(st)
}

fn save_part_resume_state(state_path: &Path, state: &PartResumeState) {
    if let Ok(bytes) = serde_json::to_vec(state) {
        let tmp = state_path.with_extension("json.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, state_path);
        }
    }
}

fn commit_part_file_atomic(
    part_path: &Path,
    state_path: &Path,
    final_path: &Path,
    expected_size: u64,
) -> Result<(), String> {
    let meta = std::fs::metadata(part_path)
        .map_err(|e| format!("校验临时分片文件失败: {e}"))?;
    if meta.len() != expected_size {
        return Err(format!(
            "临时分片文件字节数不一致：磁盘 {} B != 预期 {} B",
            meta.len(),
            expected_size
        ));
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(final_path);
    }
    if let Err(rename_err) = std::fs::rename(part_path, final_path) {
        // 极端跨分区场景回退拷贝后删源
        std::fs::copy(part_path, final_path)
            .map_err(|e| format!("提交目标文件失败 (rename: {rename_err}; copy: {e})"))?;
        let _ = std::fs::remove_file(part_path);
    }
    let _ = std::fs::remove_file(state_path);
    Ok(())
}

/// 面向 `Computer -> Local`（电脑文件拉取到手机/本机磁盘）的零中转、分块 Range、物理直写、真断点续传引擎：
/// - 跳过手机 OpenList `/d/computer` 代理层与 `PUT /api/fs/put` 回环层；
/// - 1~4 MB 自适应分块 + 多路并发（突破 DERP 单流 BDP 瓶颈）+ 块内字节级 15 秒停滞快速自愈；
/// - 真断点续传：网络断开失败保留 `.part` + `.state.json`，重试零重复下载；用户主动取消自动清理；
/// - 全部块校验落盘后原子 rename 为最终文件。
#[allow(clippy::too_many_arguments)]
pub async fn download_computer_file_to_local_direct<F>(
    control_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_cloud_path: &str,
    local_dst_dir: &Path,
    final_file_name: &str,
    hint_size: u64,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<u64, String>
where
    F: Fn(DirectLocalPullProgress) + Send + Sync + 'static,
{
    crate::paths::require_regular_network("computer pull")?;
    let safe_name = ensure_safe_file_name(final_file_name)?;
    let _slot = acquire_computer_pull_slot(cancel_flag).await?;
    let _active_guard = ActivePullGuard::enter();

    let clean_src = normalize_cloud_path(src_cloud_path);
    let initial_source =
        resolve_computer_or_local_source(control_client, base_url, token, &clean_src, hint_size)
            .await?;

    let final_path = local_dst_dir.join(safe_name);
    let exact_size = initial_source.exact_size;

    // 0 字节空文件直接落盘
    if exact_size == 0 {
        check_cancel(cancel_flag)?;
        tokio::fs::write(&final_path, &[])
            .await
            .map_err(|e| format!("写入本地空文件失败: {e}"))?;
        return Ok(0);
    }

    let key_hash = fnv1a_64_hex(&format!("{clean_src}->{safe_name}"));
    let part_path = local_dst_dir.join(format!(".purecloud.{key_hash}.part"));
    let state_path = local_dst_dir.join(format!(".purecloud.{key_hash}.state.json"));

    let active_now = ACTIVE_COMPUTER_PULLS.load(Ordering::Acquire).max(1);
    let (default_chunk_size, worker_conc) =
        initial_source.route_kind.tune_chunk_params(exact_size, active_now);

    let (resume_state, resumed_bytes) =
        if let Some(existing) = load_part_resume_state(&state_path, &part_path, &clean_src, exact_size)
        {
            let mut done_b = 0u64;
            for (idx, &is_done) in existing.completed.iter().enumerate() {
                if is_done {
                    let s = (idx as u64) * existing.chunk_size;
                    let e = ((s + existing.chunk_size).min(exact_size)).saturating_sub(s);
                    done_b = done_b.saturating_add(e);
                }
            }
            (existing, done_b)
        } else {
            let total_chunks = exact_size.div_ceil(default_chunk_size) as usize;
            let st = PartResumeState {
                src_path: clean_src.clone(),
                total_size: exact_size,
                chunk_size: default_chunk_size,
                total_chunks,
                completed: vec![false; total_chunks],
            };
            // 预分配 `.part` 文件大小，提前验证磁盘剩余空间
            let p_clone = part_path.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                let f = std::fs::OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(true)
                    .open(&p_clone)
                    .map_err(|e| format!("创建本地暂存文件失败: {e}"))?;
                f.set_len(exact_size)
                    .map_err(|e| format!("本地存储空间不足或无法分配文件空间: {e}"))?;
                Ok(())
            })
            .await
            .map_err(|e| format!("初始化暂存文件线程异常: {e}"))??;
            save_part_resume_state(&state_path, &st);
            (st, 0u64)
        };

    let chunk_size = resume_state.chunk_size;
    let total_chunks = resume_state.total_chunks;
    let route_label = initial_source.route_kind.label();

    let pending_chunks: Vec<usize> = resume_state
        .completed
        .iter()
        .enumerate()
        .filter_map(|(idx, &done)| if !done { Some(idx) } else { None })
        .collect();

    if resumed_bytes > 0 {
        on_progress(DirectLocalPullProgress {
            transferred_bytes: resumed_bytes,
            total_bytes: exact_size,
            speed_bps: 0,
            stage: "resumed",
            route_label,
            active_workers: worker_conc.min(pending_chunks.len().max(1)),
            reconnecting_chunk: None,
            total_chunks,
        });
    }

    let result: Result<(), String> = if pending_chunks.is_empty() {
        Ok(())
    } else {
        // 打开共享文件句柄（无锁 `write_at` / `seek_write` 并发写不同非重叠分块）
        let part_open = part_path.clone();
        let file_handle = tokio::task::spawn_blocking(move || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part_open)
                .map_err(|e| format!("打开本地暂存文件失败: {e}"))
        })
        .await
        .map_err(|e| format!("打开文件线程异常: {e}"))??;
        let shared_file = Arc::new(file_handle);

        let shared_source = Arc::new(TokioMutex::new(initial_source));
        let shared_state = Arc::new(StdMutex::new(resume_state));
        let transferred_total = Arc::new(AtomicU64::new(resumed_bytes));
        let active_streaming_workers = Arc::new(AtomicUsize::new(0));
        let range_not_supported = Arc::new(AtomicBool::new(false));
        let speed_meter = Arc::new(StdMutex::new(crate::gdrive_direct::SlidingSpeedMeter::new()));
        let last_cb_at = Arc::new(StdMutex::new(Instant::now() - Duration::from_secs(1)));
        let on_progress_arc = Arc::new(on_progress);
        let shared_client = build_pull_http_client(false)?;
        let queue_idx = Arc::new(AtomicUsize::new(0));
        let pending_arc = Arc::new(pending_chunks);
        let first_fatal_err: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));

        let eff_workers = worker_conc.clamp(1, 4).min(pending_arc.len().max(1));
        let mut handles = Vec::with_capacity(eff_workers);

        for _ in 0..eff_workers {
            let q_idx = queue_idx.clone();
            let pend = pending_arc.clone();
            let f_arc = shared_file.clone();
            let src_arc = shared_source.clone();
            let st_arc = shared_state.clone();
            let st_path = state_path.clone();
            let xfer_arc = transferred_total.clone();
            let active_w = active_streaming_workers.clone();
            let no_range = range_not_supported.clone();
            let meter = speed_meter.clone();
            let last_cb = last_cb_at.clone();
            let cb = on_progress_arc.clone();
            let cancel = cancel_flag.clone();
            let fatal_err = first_fatal_err.clone();
            let pooled_client = shared_client.clone();
            let ctrl_client = control_client.clone();
            let base_c = base_url.to_string();
            let tok_c = token.to_string();
            let clean_src_c = clean_src.clone();

            handles.push(tokio::spawn(async move {
                loop {
                    if cancel.load(Ordering::Acquire)
                        || no_range.load(Ordering::Acquire)
                        || fatal_err.lock().map(|g| g.is_some()).unwrap_or(false)
                    {
                        return;
                    }
                    let pos = q_idx.fetch_add(1, Ordering::AcqRel);
                    let Some(&chunk_idx) = pend.get(pos) else {
                        return;
                    };

                    let chunk_start = (chunk_idx as u64) * chunk_size;
                    let chunk_end = (chunk_start + chunk_size - 1).min(exact_size - 1);
                    let chunk_len = chunk_end - chunk_start + 1;

                    let mut chunk_got: u64 = 0;
                    let mut last_chunk_err = String::new();
                    let mut chunk_succeeded = false;

                    for attempt in 1..=MAX_CHUNK_ATTEMPTS {
                        if cancel.load(Ordering::Acquire)
                            || no_range.load(Ordering::Acquire)
                            || fatal_err.lock().map(|g| g.is_some()).unwrap_or(false)
                        {
                            return;
                        }

                        if attempt > 1 {
                            let backoff_ms = match attempt {
                                2 => 350,
                                3 => 800,
                                4 => 1600,
                                5 => 3000,
                                _ => 4500,
                            };
                            // 仅在没有其他分块正在流畅传输时才提示重连，避免刷屏误导用户以为卡死
                            if active_w.load(Ordering::Acquire) == 0 {
                                let cur_x = xfer_arc.load(Ordering::Acquire);
                                cb(DirectLocalPullProgress {
                                    transferred_bytes: cur_x,
                                    total_bytes: exact_size,
                                    speed_bps: 0,
                                    stage: "reconnecting",
                                    route_label,
                                    active_workers: eff_workers,
                                    reconnecting_chunk: Some(chunk_idx + 1),
                                    total_chunks,
                                });
                            }
                            if sleep_cancelable(backoff_ms, &cancel).await.is_err() {
                                return;
                            }
                        }

                        let (dl_url, auth_opt) = {
                            let g = src_arc.lock().await;
                            (g.download_url.clone(), g.auth_header.clone())
                        };

                        // 第 2 次起使用不复用池的新客户端，彻底避开已半死的 DERP Keep-Alive 坏连接
                        let req_client = if attempt == 1 {
                            pooled_client.clone()
                        } else {
                            match build_pull_http_client(true) {
                                Ok(c) => c,
                                Err(e) => {
                                    last_chunk_err = e;
                                    continue;
                                }
                            }
                        };

                        let req_start = chunk_start + chunk_got;
                        let mut req = req_client
                            .get(&dl_url)
                            .header(RANGE, format!("bytes={req_start}-{chunk_end}"));
                        if let Some(ref auth) = auth_opt {
                            req = req.header(AUTHORIZATION, auth);
                        }

                        let resp_res = tokio::time::timeout(
                            Duration::from_secs(CHUNK_HEADER_TIMEOUT_SECS),
                            req.send(),
                        )
                        .await;

                        let resp = match resp_res {
                            Ok(Ok(r)) => r,
                            Ok(Err(e)) => {
                                last_chunk_err = format!("分块 #{} 连接失败: {e}", chunk_idx + 1);
                                continue;
                            }
                            Err(_) => {
                                last_chunk_err =
                                    format!("分块 #{} 等待电脑响应超时 ({CHUNK_HEADER_TIMEOUT_SECS}s)", chunk_idx + 1);
                                continue;
                            }
                        };

                        let status = resp.status();
                        if status.as_u16() == 401 || status.as_u16() == 403 {
                            // 签名/令牌过期：自动刷新电脑直链后再重试该分块
                            if let Ok(fresh) = resolve_computer_or_local_source(
                                &ctrl_client,
                                &base_c,
                                &tok_c,
                                &clean_src_c,
                                exact_size,
                            )
                            .await
                            {
                                let mut g = src_arc.lock().await;
                                *g = fresh;
                            }
                            last_chunk_err = format!("分块 #{} 授权签名刷新 ({status})", chunk_idx + 1);
                            continue;
                        }

                        if status.as_u16() == 200 {
                            if req_start == 0 && chunk_len == exact_size {
                                // 单块整文件 200 OK 完全正常，继续接收！
                            } else {
                                // 远端不支持 Range 206，通知所有 worker 退出并走单流回退
                                no_range.store(true, Ordering::Release);
                                return;
                            }
                        } else if status.as_u16() != 206 {
                            last_chunk_err =
                                format!("分块 #{} 电脑返回异常状态 HTTP {status}", chunk_idx + 1);
                            continue;
                        } else if let Some(cr) = resp
                            .headers()
                            .get(reqwest::header::CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok())
                        {
                            if let Some(cr_start) = parse_content_range_start(cr) {
                                if cr_start != req_start {
                                    last_chunk_err = format!(
                                        "分块 #{} 偏移不匹配 (期望 {req_start}, 实际 {cr_start})",
                                        chunk_idx + 1
                                    );
                                    continue;
                                }
                            }
                        }

                        active_w.fetch_add(1, Ordering::AcqRel);
                        let mut byte_stream = resp.bytes_stream();
                        let mut write_buf: Vec<u8> = Vec::with_capacity(WRITE_COALESCE_BYTES);
                        let mut buf_file_offset = req_start;
                        let mut stream_err: Option<String> = None;

                        loop {
                            if cancel.load(Ordering::Acquire) {
                                stream_err = Some("任务已被用户取消".to_string());
                                break;
                            }
                            let next_item = tokio::time::timeout(
                                Duration::from_secs(CHUNK_STALL_TIMEOUT_SECS),
                                byte_stream.next(),
                            )
                            .await;

                            let opt_chunk = match next_item {
                                Ok(o) => o,
                                Err(_) => {
                                    stream_err = Some(format!(
                                        "分块 #{} 读取停滞超过 {CHUNK_STALL_TIMEOUT_SECS}s，自动切换新连接续传",
                                        chunk_idx + 1
                                    ));
                                    break;
                                }
                            };

                            let Some(piece_res) = opt_chunk else {
                                break;
                            };

                            let piece = match piece_res {
                                Ok(p) => p,
                                Err(e) => {
                                    stream_err = Some(format!("分块 #{} 数据流中断: {e}", chunk_idx + 1));
                                    break;
                                }
                            };

                            let remaining_in_chunk = chunk_len.saturating_sub(chunk_got) as usize;
                            if remaining_in_chunk == 0 {
                                break;
                            }
                            let take = piece.len().min(remaining_in_chunk);
                            write_buf.extend_from_slice(&piece[..take]);

                            if write_buf.len() >= WRITE_COALESCE_BYTES {
                                let flush_len = write_buf.len() as u64;
                                let to_write =
                                    std::mem::replace(&mut write_buf, Vec::with_capacity(WRITE_COALESCE_BYTES));
                                if let Err(we) = flush_chunk_buffer_at(&f_arc, buf_file_offset, to_write).await {
                                    stream_err = Some(we);
                                    break;
                                }
                                buf_file_offset += flush_len;
                                chunk_got += flush_len;
                                let cur_x =
                                    xfer_arc.fetch_add(flush_len, Ordering::AcqRel) + flush_len;
                                let bps = meter
                                    .lock()
                                    .map(|mut m| m.record_and_compute(flush_len))
                                    .unwrap_or(0);
                                let should_emit = last_cb
                                    .lock()
                                    .map(|mut t| {
                                        if t.elapsed() >= Duration::from_millis(140) {
                                            *t = Instant::now();
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if should_emit {
                                    cb(DirectLocalPullProgress {
                                        transferred_bytes: cur_x.min(exact_size),
                                        total_bytes: exact_size,
                                        speed_bps: bps,
                                        stage: "streaming",
                                        route_label,
                                        active_workers: active_w.load(Ordering::Acquire).max(1),
                                        reconnecting_chunk: None,
                                        total_chunks,
                                    });
                                }
                            }
                        }

                        // 无论正常结束还是中途抖动，都先把缓冲中已收齐的字节刷入磁盘，确保下次续传 0 浪费！
                        if !write_buf.is_empty() && !cancel.load(Ordering::Acquire) {
                            let flush_len = write_buf.len() as u64;
                            if let Err(we) =
                                flush_chunk_buffer_at(&f_arc, buf_file_offset, write_buf).await
                            {
                                stream_err = Some(we);
                            } else {
                                chunk_got += flush_len;
                                let cur_x =
                                    xfer_arc.fetch_add(flush_len, Ordering::AcqRel) + flush_len;
                                let bps = meter
                                    .lock()
                                    .map(|mut m| m.record_and_compute(flush_len))
                                    .unwrap_or(0);
                                let should_emit = last_cb
                                    .lock()
                                    .map(|mut t| {
                                        if t.elapsed() >= Duration::from_millis(140) {
                                            *t = Instant::now();
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if should_emit {
                                    cb(DirectLocalPullProgress {
                                        transferred_bytes: cur_x.min(exact_size),
                                        total_bytes: exact_size,
                                        speed_bps: bps,
                                        stage: "streaming",
                                        route_label,
                                        active_workers: active_w.load(Ordering::Acquire).max(1),
                                        reconnecting_chunk: None,
                                        total_chunks,
                                    });
                                }
                            }
                        }

                        active_w.fetch_sub(1, Ordering::AcqRel);

                        if chunk_got >= chunk_len {
                            chunk_succeeded = true;
                            break;
                        }
                        if let Some(se) = stream_err {
                            last_chunk_err = se;
                        } else {
                            last_chunk_err = format!(
                                "分块 #{} 连接提前结束（已保留 {}/{} B，自动续传）",
                                chunk_idx + 1,
                                chunk_got,
                                chunk_len
                            );
                        }
                    }

                    if !chunk_succeeded {
                        if !cancel.load(Ordering::Acquire) {
                            if let Ok(mut g) = fatal_err.lock() {
                                if g.is_none() {
                                    *g = Some(format!(
                                        "{last_chunk_err}（已下载进度已暂存，恢复网络后点击重试可断点续传）"
                                    ));
                                }
                            }
                        }
                        return;
                    }

                    // 当前分块 100% 落盘成功，立即持久化断点位图！
                    if let Ok(mut g) = st_arc.lock() {
                        if let Some(slot) = g.completed.get_mut(chunk_idx) {
                            *slot = true;
                        }
                        save_part_resume_state(&st_path, &g);
                    }
                }
            }));
        }

        for h in handles {
            let _ = h.await;
        }

        let need_single_stream = range_not_supported.load(Ordering::Acquire);
        let fatal = first_fatal_err.lock().ok().and_then(|g| g.clone());

        // 确保在 rename / 回退前释放所有共享文件句柄
        let sync_res = tokio::task::spawn_blocking(move || {
            let _ = shared_file.sync_data();
        })
        .await;
        let _ = sync_res;

        if cancel_flag.load(Ordering::Acquire) {
            Err("任务已被用户取消（源盘文件已安全保留）".to_string())
        } else if need_single_stream {
            // 极少数不支持 Range 的 WebDAV 源：回退单流顺序直写 `.part`
            download_single_stream_to_part_file(
                &shared_source,
                &part_path,
                exact_size,
                route_label,
                cancel_flag,
                &on_progress_arc,
            )
            .await
        } else if let Some(err) = fatal {
            Err(err)
        } else {
            let all_done = shared_state
                .lock()
                .map(|g| g.completed.iter().all(|&b| b))
                .unwrap_or(false);
            if !all_done {
                Err("存在未完成分块，已暂存断点，点击重试可继续下载".to_string())
            } else {
                on_progress_arc(DirectLocalPullProgress {
                    transferred_bytes: exact_size,
                    total_bytes: exact_size,
                    speed_bps: 0,
                    stage: "finalizing",
                    route_label,
                    active_workers: 0,
                    reconnecting_chunk: None,
                    total_chunks,
                });
                Ok(())
            }
        }
    };

    match result {
        Ok(()) => {
            let p_c = part_path.clone();
            let s_c = state_path.clone();
            let f_c = final_path.clone();
            tokio::task::spawn_blocking(move || commit_part_file_atomic(&p_c, &s_c, &f_c, exact_size))
                .await
                .map_err(|e| format!("提交落盘线程异常: {e}"))??;
            Ok(exact_size)
        }
        Err(e) => {
            if cancel_flag.load(Ordering::Acquire) {
                // 用户主动取消：立即清理 .part 和 .state.json，绝不留垃圾文件
                let _ = tokio::fs::remove_file(&part_path).await;
                let _ = tokio::fs::remove_file(&state_path).await;
            }
            Err(e)
        }
    }
}

/// 针对极少数不支持 HTTP Range (206) 的远端源的单流顺序直写回退（同样带 15s 停滞超时与 3 次自动重连）
async fn download_single_stream_to_part_file<F>(
    shared_source: &Arc<TokioMutex<ResolvedPullSource>>,
    part_path: &Path,
    exact_size: u64,
    route_label: &'static str,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &Arc<F>,
) -> Result<(), String>
where
    F: Fn(DirectLocalPullProgress) + Send + Sync + 'static,
{
    let mut last_err = String::new();
    for attempt in 1..=3 {
        check_cancel(cancel_flag)?;
        if attempt > 1 {
            sleep_cancelable((attempt as u64 - 1) * 1200, cancel_flag).await?;
        }
        let (dl_url, auth_opt) = {
            let g = shared_source.lock().await;
            (g.download_url.clone(), g.auth_header.clone())
        };
        let client = build_pull_http_client(attempt > 1)?;
        let mut req = client.get(&dl_url);
        if let Some(ref auth) = auth_opt {
            req = req.header(AUTHORIZATION, auth);
        }
        let resp = match tokio::time::timeout(
            Duration::from_secs(CHUNK_HEADER_TIMEOUT_SECS),
            req.send(),
        )
        .await
        {
            Ok(Ok(r)) if r.status().is_success() => r,
            Ok(Ok(r)) => {
                last_err = format!("远端拒绝单流读取: HTTP {}", r.status());
                continue;
            }
            Ok(Err(e)) => {
                last_err = format!("单流直连失败: {e}");
                continue;
            }
            Err(_) => {
                last_err = "单流等待电脑响应超时".to_string();
                continue;
            }
        };

        let mut out_file = tokio::fs::File::create(part_path)
            .await
            .map_err(|e| format!("重写本地暂存文件失败: {e}"))?;
        let mut stream = resp.bytes_stream();
        let mut got: u64 = 0;
        let mut meter = crate::gdrive_direct::SlidingSpeedMeter::new();
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut failed_msg: Option<String> = None;

        use tokio::io::AsyncWriteExt;
        loop {
            check_cancel(cancel_flag)?;
            match tokio::time::timeout(Duration::from_secs(CHUNK_STALL_TIMEOUT_SECS), stream.next())
                .await
            {
                Ok(Some(Ok(chunk))) => {
                    out_file
                        .write_all(&chunk)
                        .await
                        .map_err(|e| format!("写入本地文件失败: {e}"))?;
                    let n = chunk.len() as u64;
                    got = got.saturating_add(n);
                    let bps = meter.record_and_compute(n);
                    if last_emit.elapsed() >= Duration::from_millis(140) {
                        last_emit = Instant::now();
                        on_progress(DirectLocalPullProgress {
                            transferred_bytes: got.min(exact_size),
                            total_bytes: exact_size,
                            speed_bps: bps,
                            stage: "streaming",
                            route_label,
                            active_workers: 1,
                            reconnecting_chunk: None,
                            total_chunks: 1,
                        });
                    }
                }
                Ok(Some(Err(e))) => {
                    failed_msg = Some(format!("单流读取中断: {e}"));
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    failed_msg = Some(format!("单流停滞超过 {CHUNK_STALL_TIMEOUT_SECS}s"));
                    break;
                }
            }
        }
        let _ = out_file.flush().await;
        let _ = out_file.sync_data().await;
        if failed_msg.is_none() && (exact_size == 0 || got == exact_size) {
            return Ok(());
        }
        last_err = failed_msg
            .unwrap_or_else(|| format!("单流字节不完整: 已读 {got} B != 预期 {exact_size} B"));
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 启动本地 Mock OpenList 服务器：同时扮演“手机端 OpenList”和“电脑端 OpenList”（支持标准 HTTP Range 206 及人工注入断流/限速故障）
    async fn spawn_mock_computer_and_local_server(
        payload: Vec<u8>,
        local_root: PathBuf,
        drop_after_bytes_once: Option<usize>,
        fail_first_n_range_requests: usize,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let base_for_srv = base_url.clone();
        let range_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = range_hits.clone();
        let dropped_once = Arc::new(AtomicBool::new(false));
        let payload_arc = Arc::new(payload);

        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let b_url = base_for_srv.clone();
                let l_root = local_root.clone();
                let data = payload_arc.clone();
                let hits = hits_srv.clone();
                let drop_flag = dropped_once.clone();

                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 16384];
                    let n = match sock.read(&mut req_buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req_str = String::from_utf8_lossy(&req_buf[..n]).to_string();
                    let first_line = req_str.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let _method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");

                    if path.starts_with("/api/admin/storage/list") {
                        let local_add = json!({
                            "root_folder_path": l_root.to_string_lossy().to_string()
                        })
                        .to_string();
                        let comp_add = json!({
                            "url": b_url,
                            "root_folder_path": "/local",
                            "token": "pc_tok_ok",
                            "username": "admin",
                            "password": ""
                        })
                        .to_string();
                        let body = json!({
                            "code": 200,
                            "message": "success",
                            "data": {
                                "content": [
                                    {
                                        "id": 1,
                                        "mount_path": "/local",
                                        "driver": "Local",
                                        "disabled": false,
                                        "addition": local_add
                                    },
                                    {
                                        "id": 2,
                                        "mount_path": "/computer",
                                        "driver": "OpenList",
                                        "disabled": false,
                                        "addition": comp_add
                                    }
                                ]
                            }
                        });
                        let bytes = serde_json::to_vec(&body).unwrap();
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&bytes).await;
                        return;
                    }

                    if path.starts_with("/api/fs/get") {
                        let body = json!({
                            "code": 200,
                            "message": "success",
                            "data": {
                                "name": "test_release.apk",
                                "size": data.len(),
                                "is_dir": false,
                                "sign": "mock_sign",
                                "raw_url": format!("{b_url}/p/local/F/test_release.apk?sign=mock_sign")
                            }
                        });
                        let bytes = serde_json::to_vec(&body).unwrap();
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&bytes).await;
                        return;
                    }

                    if path.starts_with("/p/") || path.starts_with("/d/") {
                        let hit_idx = hits.fetch_add(1, Ordering::AcqRel);
                        if hit_idx < fail_first_n_range_requests {
                            // 模拟瞬时 502 / 网络重置
                            let _ = sock
                                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }

                        let mut range_start = 0usize;
                        let mut range_end = data.len().saturating_sub(1);
                        let mut is_range = false;
                        for line in req_str.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("range") {
                                    if let Some(spec) = v.trim().strip_prefix("bytes=") {
                                        if let Some((s, e)) = spec.split_once('-') {
                                            range_start = s.trim().parse().unwrap_or(0);
                                            range_end = e
                                                .trim()
                                                .parse()
                                                .unwrap_or(data.len().saturating_sub(1))
                                                .min(data.len().saturating_sub(1));
                                            is_range = true;
                                        }
                                    }
                                }
                            }
                        }

                        let slice = &data[range_start..=range_end];
                        let total = data.len();
                        let hdr = if is_range {
                            format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range_start}-{range_end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                slice.len()
                            )
                        } else {
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                slice.len()
                            )
                        };
                        let _ = sock.write_all(hdr.as_bytes()).await;

                        // 模拟某分块传到一半突然 TCP 断开（测试块内字节级自动续传不退回 0%）
                        if let Some(cut) = drop_after_bytes_once {
                            if slice.len() > cut
                                && drop_flag
                                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                    .is_ok()
                            {
                                let _ = sock.write_all(&slice[..cut]).await;
                                let _ = sock.shutdown().await;
                                return;
                            }
                        }

                        let _ = sock.write_all(slice).await;
                    }
                });
            }
        });

        (base_url, range_hits)
    }

    #[test]
    fn test_rewrite_computer_raw_url_origin_fixes_remote_host() {
        let rewritten = rewrite_computer_raw_url_origin(
            "http://127.0.0.1:5247",
            "http://0.0.0.0:5244/p/local/F%E7%9B%98/app.apk?sign=abc:0",
        )
        .unwrap();
        assert_eq!(
            rewritten,
            "http://127.0.0.1:5247/p/local/F%E7%9B%98/app.apk?sign=abc:0"
        );
    }

    #[tokio::test]
    async fn test_computer_pull_chunked_with_mid_stream_drop_and_502_recovers_byte_exact() {
        let temp_dir =
            std::env::temp_dir().join(format!("purecloud_pull_test_{}", rand::random::<u32>()));
        let download_dir = temp_dir.join("Download");
        std::fs::create_dir_all(&download_dir).unwrap();

        // 构造 3.5 MB 伪随机确定性数据（超过 2MB 触发多分块并发）
        let total_size: usize = 3 * 1024 * 1024 + 512 * 1024;
        let payload: Vec<u8> = (0usize..total_size)
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) & 0xff) as u8)
            .collect();

        // 注入双重故障：前 2 次请求 502 + 某分块传到 180KB 处直接断开 TCP
        let (base_url, _hits) = spawn_mock_computer_and_local_server(
            payload.clone(),
            temp_dir.clone(),
            Some(180 * 1024),
            2,
        )
        .await;

        let ctrl = reqwest::Client::builder().no_proxy().build().unwrap();
        let resolved_dir =
            resolve_local_storage_fs_dir(&ctrl, &base_url, "tk", "/local/Download")
                .await
                .expect("should resolve /local/Download");
        assert_eq!(resolved_dir, download_dir);

        let cancel = Arc::new(AtomicBool::new(false));
        let got_size = download_computer_file_to_local_direct(
            &ctrl,
            &base_url,
            "tk",
            "/computer/F盘/test_release.apk",
            &resolved_dir,
            "test_release.apk",
            payload.len() as u64,
            &cancel,
            |_| {},
        )
        .await
        .expect("chunked pull must recover cleanly from 502 and mid-chunk TCP drop");

        assert_eq!(got_size, payload.len() as u64);
        let written = std::fs::read(download_dir.join("test_release.apk")).unwrap();
        assert_eq!(written.len(), payload.len());
        assert_eq!(written, payload);

        // 验证提交后不留任何 .part 或 .state.json 临时文件
        let leftovers: Vec<_> = std::fs::read_dir(&download_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".purecloud."))
            .collect();
        assert!(leftovers.is_empty(), "leftover part files found: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_computer_pull_reuses_existing_part_resume_checkpoint() {
        let temp_dir =
            std::env::temp_dir().join(format!("purecloud_resume_test_{}", rand::random::<u32>()));
        let download_dir = temp_dir.join("Download");
        std::fs::create_dir_all(&download_dir).unwrap();

        let total_size = 3 * 1024 * 1024;
        let payload: Vec<u8> = (0..total_size).map(|i| ((i * 17 + 5) & 0xff) as u8).collect();
        let (base_url, hits) =
            spawn_mock_computer_and_local_server(payload.clone(), temp_dir.clone(), None, 0).await;

        let src_path = "/computer/F盘/resumable.apk";
        let file_name = "resumable.apk";
        let key_hash = fnv1a_64_hex(&format!("{src_path}->{file_name}"));
        let part_path = download_dir.join(format!(".purecloud.{key_hash}.part"));
        let state_path = download_dir.join(format!(".purecloud.{key_hash}.state.json"));

        // 预先写入前 2 块（共 2MB），模拟上次网络断线前已安全落盘 66%
        let mut pre = vec![0u8; total_size];
        pre[..2 * 1024 * 1024].copy_from_slice(&payload[..2 * 1024 * 1024]);
        std::fs::write(&part_path, &pre).unwrap();
        let st = PartResumeState {
            src_path: src_path.to_string(),
            total_size: total_size as u64,
            chunk_size: 1024 * 1024,
            total_chunks: 3,
            completed: vec![true, true, false],
        };
        save_part_resume_state(&state_path, &st);

        let ctrl = reqwest::Client::builder().no_proxy().build().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let got_size = download_computer_file_to_local_direct(
            &ctrl,
            &base_url,
            "tk",
            src_path,
            &download_dir,
            file_name,
            total_size as u64,
            &cancel,
            |_| {},
        )
        .await
        .expect("resume download should succeed");

        assert_eq!(got_size, total_size as u64);
        // 只应发起 1 次 HTTP Range 请求拉取第 3 块！
        assert_eq!(
            hits.load(Ordering::Acquire),
            1,
            "expected only 1 Range request for remaining chunk"
        );
        let written = std::fs::read(download_dir.join(file_name)).unwrap();
        assert_eq!(written, payload);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
