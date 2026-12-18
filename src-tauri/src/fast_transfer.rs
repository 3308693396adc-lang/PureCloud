//! PureCloud 高性能多线程 HTTP Range 并发传输核心模块（PC-BUG-009）
//!
//! 根治「8 并发总速仅 ~30 MB/s（单文件不足 4 MB/s）」的底层架构瓶颈：
//! 1. 全局常驻 HTTP/1.1 高并发连接池（`pool_max_idle_per_host(64)` + `tcp_nodelay(true)`），
//!    消除每个文件重复 TCP/TLS 握手与慢启动，并以独立 HTTP/1.1 TCP 通道突破国内网盘单连接限速；
//! 2. 全网盘直链 `raw_url` 解析（覆盖阿里云盘、夸克、百度、123云盘、115、天翼、Google Drive 等），
//!    自动绕过 OpenList `web_proxy` 慢速代理；
//! 3. 多线程 HTTP Range 分片并发落盘引擎（`download_cloud_file_to_local_multi_range`）：
//!    针对任意网盘 -> `/local`（以及压缩包下载缓存），4~8 路 Range 并发无锁原位写盘，
//!    自动刷新失效 403/401 直链并校验字节完整性；
//! 4. 多线程 HTTP Range 顺序滑窗流引擎（`pump_cloud_source_multi_range_to_ring`）：
//!    针对跨盘复制（云盘 -> 云盘），源端 4~6 路并发 Range 预读滑窗按序直灌 32MB 环形缓冲，
//!    恒定低内存且成倍突破源端单流限速。

use crate::fs_ops::{encode_cloud_path_for_url, normalize_cloud_path};
use crate::staging_bridge::extract_quark_mount_cookie_pub;
use crate::storage::{percent_encode_component, CloudDriveKind};
use crate::transfer::MemoryRingBuffer;
use bytes::Bytes;
use futures_util::stream::{self, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ORIGIN, RANGE, REFERER, USER_AGENT};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

const DESKTOP_CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 触发多线程 Range 分片并发下载的最小文件体积（4 MB）
pub const MULTI_RANGE_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

/// 跨平台全局并发传输上限（支持用户调整至最高 16 并发）
pub const MAX_USER_CONCURRENCY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangePlan {
    pub chunk_size: u64,
    pub workers: usize,
    pub total_chunks: usize,
}

/// 根据文件大小与调用方最大并发度计算最优 Range 分片与并发通道数（纯函数，便于单测）。
pub fn compute_range_plan(file_size: u64, max_workers: usize) -> RangePlan {
    let cap = max_workers.clamp(1, 12);
    if file_size < MULTI_RANGE_THRESHOLD_BYTES || cap == 1 {
        return RangePlan {
            chunk_size: file_size.max(1),
            workers: 1,
            total_chunks: usize::from(file_size > 0),
        };
    }

    let (chunk_size, target_workers): (u64, usize) = if file_size >= 256 * 1024 * 1024 {
        (4 * 1024 * 1024, 8)
    } else if file_size >= 32 * 1024 * 1024 {
        (3 * 1024 * 1024, 6)
    } else {
        (2 * 1024 * 1024, 4)
    };

    let total_chunks = file_size.div_ceil(chunk_size) as usize;
    let workers = target_workers.min(cap).min(total_chunks).max(1);
    RangePlan {
        chunk_size,
        workers,
        total_chunks,
    }
}

/// 全局常驻直连 HTTP/1.1 高并发连接池（专供国内网盘与局域网多连接 Range 下载，绕过所有系统代理）
pub fn pooled_direct_http1_client() -> Result<reqwest::Client, String> {
    static DIRECT_POOL: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    DIRECT_POOL
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .http1_only()
                .tcp_nodelay(true)
                .tcp_keepalive(Duration::from_secs(30))
                .pool_max_idle_per_host(64)
                .pool_idle_timeout(Duration::from_secs(90))
                .connect_timeout(Duration::from_secs(15))
                .user_agent(DESKTOP_CHROME_UA)
                .build()
                .map_err(|e| format!("初始化直连高并发连接池失败: {e}"))
        })
        .clone()
}

/// 全局常驻本机回环高速连接池（专供 `127.0.0.1:5244` OpenList 上传 `PUT /api/fs/put` 与控制面）
pub fn pooled_local_loopback_client() -> Result<reqwest::Client, String> {
    static LOCAL_POOL: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    LOCAL_POOL
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .tcp_nodelay(true)
                .tcp_keepalive(Duration::from_secs(30))
                .pool_max_idle_per_host(64)
                .pool_idle_timeout(Duration::from_secs(90))
                .connect_timeout(Duration::from_secs(12))
                .user_agent(DESKTOP_CHROME_UA)
                .build()
                .map_err(|e| format!("初始化本地回环高并发连接池失败: {e}"))
        })
        .clone()
}

/// 按代理地址缓存复用的海外网盘 HTTP/1.1 高并发连接池
pub fn pooled_client_for_drive(
    drive_kind: &CloudDriveKind,
    effective_proxy: Option<&str>,
) -> Result<reqwest::Client, String> {
    let use_proxy = matches!(
        drive_kind,
        CloudDriveKind::Gdrive | CloudDriveKind::Onedrive | CloudDriveKind::Pikpak
    );
    let proxy_opt = if use_proxy {
        effective_proxy.map(str::trim).filter(|s| !s.is_empty())
    } else {
        None
    };

    let Some(proxy_url) = proxy_opt else {
        return pooled_direct_http1_client();
    };

    static PROXY_POOLS: OnceLock<StdMutex<HashMap<String, reqwest::Client>>> = OnceLock::new();
    let cache = PROXY_POOLS.get_or_init(|| StdMutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(existing) = guard.get(proxy_url) {
            return Ok(existing.clone());
        }
    }

    let px = reqwest::Proxy::all(proxy_url)
        .map_err(|e| format!("配置海外高并发代理失败 ({proxy_url}): {e}"))?;
    let built = reqwest::Client::builder()
        .proxy(px)
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(48)
        .pool_idle_timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(15))
        .user_agent(DESKTOP_CHROME_UA)
        .build()
        .map_err(|e| format!("初始化海外代理高并发连接池失败: {e}"))?;

    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 8 {
            guard.clear();
        }
        guard.insert(proxy_url.to_string(), built.clone());
    }
    Ok(built)
}

#[derive(Debug, Clone)]
pub struct ResolvedCloudDownloadSpec {
    pub url: String,
    pub headers: HeaderMap,
    pub exact_size: u64,
    pub is_direct_cdn: bool,
    pub drive_kind: CloudDriveKind,
}

/// 统一解析任意网盘文件的最佳直连下载 URL 与必要请求头（全网盘覆盖：阿里/夸克/百度/123/115/天翼/GDrive/Local）
pub async fn resolve_cloud_download_spec(
    local_client: &reqwest::Client,
    base_url: &str,
    token: &str,
    src_path: &str,
    drive_kind: &CloudDriveKind,
) -> Result<ResolvedCloudDownloadSpec, String> {
    let clean_src = normalize_cloud_path(src_path);
    let get_resp = local_client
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

    let size = get_body
        .pointer("/data/size")
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .ok_or_else(|| "源网盘未返回有效的文件大小".to_string())?;
    let sign = get_body
        .pointer("/data/sign")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let raw_url = get_body
        .pointer("/data/raw_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_CHROME_UA));

    match drive_kind {
        CloudDriveKind::Aliyun => {
            headers.insert(
                REFERER,
                HeaderValue::from_static("https://www.aliyundrive.com/"),
            );
            headers.insert(
                ORIGIN,
                HeaderValue::from_static("https://www.aliyundrive.com"),
            );
        }
        CloudDriveKind::Quark => {
            headers.insert(REFERER, HeaderValue::from_static("https://pan.quark.cn/"));
            headers.insert(ORIGIN, HeaderValue::from_static("https://pan.quark.cn"));
            if let Some(ck) =
                extract_quark_mount_cookie_pub(local_client, base_url, token, &clean_src).await
            {
                if let Ok(hv) = HeaderValue::from_str(&ck) {
                    headers.insert(reqwest::header::COOKIE, hv);
                }
            }
        }
        CloudDriveKind::Baidu => {
            headers.insert(REFERER, HeaderValue::from_static("https://pan.baidu.com/"));
        }
        _ => {}
    }

    if let Some(hdr_obj) = get_body.pointer("/data/header").and_then(|v| v.as_object()) {
        for (k, v) in hdr_obj {
            if let Ok(hname) = HeaderName::from_bytes(k.as_bytes()) {
                let raw_val = v.as_str().or_else(|| {
                    v.as_array()
                        .and_then(|a| a.first())
                        .and_then(|x| x.as_str())
                });
                if let Some(s) = raw_val {
                    if let Ok(hval) = HeaderValue::from_str(s) {
                        headers.insert(hname, hval);
                    }
                }
            }
        }
    }

    if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        let is_local_loopback = raw_url.contains("127.0.0.1") || raw_url.contains("localhost");
        return Ok(ResolvedCloudDownloadSpec {
            url: raw_url.to_string(),
            headers,
            exact_size: size,
            is_direct_cdn: !is_local_loopback,
            drive_kind: drive_kind.clone(),
        });
    }

    // 兜底探测 OpenList `/d/...` 是否 302 跳转至真实网盘 CDN 直链
    let encoded_src = encode_cloud_path_for_url(&clean_src);
    let local_dl_url = if sign.is_empty() {
        format!("{base_url}/d/{encoded_src}")
    } else {
        format!(
            "{base_url}/d/{encoded_src}?sign={}",
            percent_encode_component(sign)
        )
    };

    if let Ok(no_redir) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12))
        .build()
    {
        if let Ok(resp) = no_redir
            .head(&local_dl_url)
            .header("Authorization", token)
            .send()
            .await
        {
            if resp.status().is_redirection() {
                if let Some(loc) = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                {
                    if loc.starts_with("http://") || loc.starts_with("https://") {
                        return Ok(ResolvedCloudDownloadSpec {
                            url: loc.to_string(),
                            headers,
                            exact_size: size,
                            is_direct_cdn: true,
                            drive_kind: drive_kind.clone(),
                        });
                    }
                }
            }
        }
    }

    if let Ok(auth_val) = HeaderValue::from_str(token) {
        headers.insert(reqwest::header::AUTHORIZATION, auth_val);
    }
    Ok(ResolvedCloudDownloadSpec {
        url: local_dl_url,
        headers,
        exact_size: size,
        is_direct_cdn: false,
        drive_kind: drive_kind.clone(),
    })
}

/// 只接受与请求区间一致的 206，并返回响应声明的文件总长度。
pub(crate) fn validated_range_size(
    response: &reqwest::Response,
    start: u64,
    end: u64,
) -> Result<u64, String> {
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("源端不支持区间读取 (HTTP {})", response.status()));
    }
    let bounds = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('/'))
        .and_then(|(range, total)| {
            let (from, to) = range.split_once('-')?;
            Some((
                from.parse::<u64>().ok()?,
                to.parse::<u64>().ok()?,
                total.parse::<u64>().ok()?,
            ))
        });
    match bounds {
        Some((from, to, total)) if from == start && to == end && start <= end && end < total => {
            Ok(total)
        }
        _ => Err(format!(
            "响应的 Content-Range 与请求区间 {start}-{end} 不符"
        )),
    }
}

pub(crate) fn strong_etag(response: &reqwest::Response) -> Option<HeaderValue> {
    response
        .headers()
        .get(reqwest::header::ETAG)
        .filter(|tag| tag.as_bytes().starts_with(b"\"") && tag.as_bytes().ends_with(b"\""))
        .cloned()
}

struct DownloadBody {
    response: reqwest::Response,
    remaining: u64,
}

impl DownloadBody {
    fn new(response: reqwest::Response, expected: u64) -> Result<Self, String> {
        if let Some(length) = response.content_length() {
            if length != expected {
                return Err(format!(
                    "下载响应的长度为 {length} 字节，预期 {expected} 字节"
                ));
            }
        }
        Ok(Self {
            response,
            remaining: expected,
        })
    }

    async fn next(&mut self, cancel: &AtomicBool) -> Result<Option<Bytes>, String> {
        check_cancelled(cancel)?;
        let chunk = tokio::time::timeout(Duration::from_secs(35), self.response.chunk())
            .await
            .map_err(|_| "下载流读取超时 (35s)".to_string())?
            .map_err(|e| format!("读取下载数据失败: {}", e.without_url()))?;
        check_cancelled(cancel)?;
        match chunk {
            Some(bytes) => {
                self.remaining = self
                    .remaining
                    .checked_sub(bytes.len() as u64)
                    .ok_or_else(|| "下载响应超出预期长度".to_string())?;
                Ok(Some(bytes))
            }
            None if self.remaining == 0 => Ok(None),
            None => Err(format!("下载响应提前结束，还缺 {} 字节", self.remaining)),
        }
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("任务已被用户取消".to_string());
    }
    Ok(())
}

pub(crate) async fn read_response_range(
    response: reqwest::Response,
    start: u64,
    end: u64,
    exact_size: u64,
    etag: Option<&HeaderValue>,
    cancel: &AtomicBool,
) -> Result<Bytes, String> {
    if validated_range_size(&response, start, end)? != exact_size {
        return Err("源文件大小在读取期间发生变化".to_string());
    }
    if let Some(expected) = etag {
        if let Some(actual) = response.headers().get(reqwest::header::ETAG) {
            if actual != expected {
                return Err("源文件版本在读取期间发生变化".to_string());
            }
        }
    }
    let length = end - start + 1;
    let mut body = DownloadBody::new(response, length)?;
    let mut data = Vec::with_capacity(length as usize);
    while let Some(bytes) = body.next(cancel).await? {
        data.extend_from_slice(&bytes);
    }
    Ok(Bytes::from(data))
}

struct DownloadSource<'a, R> {
    current: tokio::sync::RwLock<ResolvedCloudDownloadSpec>,
    effective_proxy: Option<&'a str>,
    refresh: R,
    cancel: &'a AtomicBool,
    exact_size: u64,
}

impl<'a, R, RFut> DownloadSource<'a, R>
where
    R: Fn() -> RFut,
    RFut: std::future::Future<Output = Result<ResolvedCloudDownloadSpec, String>>,
{
    fn new(
        initial: ResolvedCloudDownloadSpec,
        effective_proxy: Option<&'a str>,
        refresh: R,
        cancel: &'a AtomicBool,
    ) -> Self {
        let exact_size = initial.exact_size;
        Self {
            current: tokio::sync::RwLock::new(initial),
            effective_proxy,
            refresh,
            cancel,
            exact_size,
        }
    }

    async fn request(
        &self,
        range: Option<(u64, u64)>,
        etag: Option<&HeaderValue>,
    ) -> Result<reqwest::Response, String> {
        let spec = self.current.read().await.clone();
        let response = self.send(&spec, range, etag).await?;
        if matches!(response.status().as_u16(), 401 | 403) {
            drop(response);
            let fresh = {
                let mut current = self.current.write().await;
                if current.url == spec.url && current.headers == spec.headers {
                    check_cancelled(self.cancel)?;
                    let updated = (self.refresh)().await?;
                    if updated.exact_size != self.exact_size {
                        return Err("刷新直链后源文件大小已变化".to_string());
                    }
                    *current = updated;
                }
                current.clone()
            };
            return check_download_status(self.send(&fresh, range, etag).await?);
        }
        check_download_status(response)
    }

    async fn send(
        &self,
        spec: &ResolvedCloudDownloadSpec,
        range: Option<(u64, u64)>,
        etag: Option<&HeaderValue>,
    ) -> Result<reqwest::Response, String> {
        check_cancelled(self.cancel)?;
        let client = if spec.is_direct_cdn {
            pooled_client_for_drive(&spec.drive_kind, self.effective_proxy)?
        } else {
            pooled_local_loopback_client()?
        };
        let mut headers = spec.headers.clone();
        headers.remove(RANGE);
        headers.remove(reqwest::header::IF_RANGE);
        let mut request = client
            .get(&spec.url)
            .headers(headers)
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        if let Some((start, end)) = range {
            request = request.header(RANGE, format!("bytes={start}-{end}"));
            if let Some(tag) = etag {
                request = request.header(reqwest::header::IF_RANGE, tag);
            }
        }
        tokio::time::timeout(Duration::from_secs(20), request.send())
            .await
            .map_err(|_| "连接源网盘超时 (20s)".to_string())?
            .map_err(|e| format!("连接源网盘失败: {}", e.without_url()))
    }

    async fn chunk(
        &self,
        start: u64,
        end: u64,
        etag: Option<&HeaderValue>,
    ) -> Result<(u64, Bytes), String> {
        let mut last_error = String::new();
        for attempt in 0..3 {
            check_cancelled(self.cancel)?;
            if attempt != 0 {
                tokio::time::sleep(Duration::from_millis(350 * attempt)).await;
            }
            match self.request(Some((start, end)), etag).await {
                Ok(response) if response.status() == reqwest::StatusCode::OK => {
                    return Err("源端在分片读取期间改为返回整包，请重试传输".to_string());
                }
                Ok(response) => match read_response_range(
                    response,
                    start,
                    end,
                    self.exact_size,
                    etag,
                    self.cancel,
                )
                .await
                {
                    Ok(bytes) => return Ok((start, bytes)),
                    Err(error) => last_error = error,
                },
                Err(error) => last_error = error,
            }
        }
        Err(format!("读取分片 {start}-{end} 失败: {last_error}"))
    }
}

fn check_download_status(response: reqwest::Response) -> Result<reqwest::Response, String> {
    match response.status().as_u16() {
        200 | 206 => Ok(response),
        status => Err(format!("源网盘返回 HTTP {status}")),
    }
}

#[derive(Debug, Clone)]
pub struct FastRangeProgress {
    pub transferred_bytes: u64,
    pub speed_bps: u64,
    pub workers: usize,
    pub is_direct_cdn: bool,
}

struct DownloadProgress<F> {
    on_progress: F,
    bytes: u64,
    workers: usize,
    is_direct_cdn: bool,
    meter: crate::gdrive_direct::SlidingSpeedMeter,
    last_update: Instant,
}

impl<F: Fn(FastRangeProgress)> DownloadProgress<F> {
    fn new(on_progress: F, workers: usize, is_direct_cdn: bool) -> Self {
        Self {
            on_progress,
            bytes: 0,
            workers,
            is_direct_cdn,
            meter: crate::gdrive_direct::SlidingSpeedMeter::new(),
            last_update: Instant::now() - Duration::from_millis(200),
        }
    }

    fn record(&mut self, received: usize) {
        self.bytes += received as u64;
        let speed = self.meter.record_and_compute(received as u64);
        if self.last_update.elapsed() >= Duration::from_millis(120) {
            self.last_update = Instant::now();
            self.emit(speed);
        }
    }

    fn emit(&self, speed_bps: u64) {
        (self.on_progress)(FastRangeProgress {
            transferred_bytes: self.bytes,
            speed_bps,
            workers: self.workers,
            is_direct_cdn: self.is_direct_cdn,
        });
    }
}

struct PartialDownload(PathBuf);

impl Drop for PartialDownload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn chunk_bounds(index: usize, plan: RangePlan, exact_size: u64) -> (u64, u64) {
    let start = index as u64 * plan.chunk_size;
    (
        start,
        start.saturating_add(plan.chunk_size).min(exact_size) - 1,
    )
}

/// 分片并发下载，在完成完整性校验后才替换目标文件。整包响应直接流式写入。
pub async fn download_direct_url_to_local_multi_range<F, R, RFut>(
    initial_spec: ResolvedCloudDownloadSpec,
    effective_proxy: Option<&str>,
    target_file_path: &Path,
    max_workers: usize,
    cancel_flag: &Arc<AtomicBool>,
    refresh_spec: R,
    on_progress: F,
) -> Result<u64, String>
where
    F: Fn(FastRangeProgress) + Send + Sync,
    R: Fn() -> RFut + Send + Sync,
    RFut: std::future::Future<Output = Result<ResolvedCloudDownloadSpec, String>> + Send,
{
    use tokio::io::{AsyncSeekExt, AsyncWriteExt};

    check_cancelled(cancel_flag)?;
    if let Some(parent) = target_file_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目标本地目录失败: {e}"))?;
    }

    let part_path =
        target_file_path.with_extension(format!("{:016x}.cgpart", rand::random::<u64>()));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .await
        .map_err(|e| format!("创建临时下载文件失败: {e}"))?;
    let part = PartialDownload(part_path);
    let mut file = tokio::io::BufWriter::with_capacity(1024 * 1024, file);

    let exact_size = initial_spec.exact_size;
    let plan = compute_range_plan(exact_size, max_workers);
    let mut progress = DownloadProgress::new(on_progress, plan.workers, initial_spec.is_direct_cdn);
    let source = DownloadSource::new(initial_spec, effective_proxy, refresh_spec, cancel_flag);

    if exact_size > 0 {
        let first_end = chunk_bounds(0, plan, exact_size).1;
        let range = (plan.workers > 1).then_some((0, first_end));
        let response = source.request(range, None).await?;
        if response.status() == reqwest::StatusCode::OK {
            progress.workers = 1;
            let mut body = DownloadBody::new(response, exact_size)?;
            while let Some(bytes) = body.next(cancel_flag).await? {
                file.write_all(&bytes)
                    .await
                    .map_err(|e| format!("写盘失败: {e}"))?;
                progress.record(bytes.len());
            }
        } else {
            let etag = strong_etag(&response);
            let bytes = read_response_range(
                response,
                0,
                first_end,
                exact_size,
                etag.as_ref(),
                cancel_flag,
            )
            .await?;
            file.write_all(&bytes)
                .await
                .map_err(|e| format!("写入首分片失败: {e}"))?;
            progress.record(bytes.len());

            let mut chunks = stream::iter(1..plan.total_chunks)
                .map(|index| {
                    let (start, end) = chunk_bounds(index, plan, exact_size);
                    source.chunk(start, end, etag.as_ref())
                })
                .buffer_unordered(plan.workers);
            while let Some(chunk) = chunks.next().await {
                let (start, bytes) = chunk?;
                file.seek(std::io::SeekFrom::Start(start))
                    .await
                    .map_err(|e| format!("定位目标分片失败: {e}"))?;
                file.write_all(&bytes)
                    .await
                    .map_err(|e| format!("写入分片失败: {e}"))?;
                progress.record(bytes.len());
            }
        }
    }

    check_cancelled(cancel_flag)?;
    file.flush().await.map_err(|e| format!("刷盘失败: {e}"))?;
    drop(file);
    tokio::fs::rename(&part.0, target_file_path)
        .await
        .map_err(|e| format!("原子落盘重命名失败: {e}"))?;
    progress.emit(0);
    Ok(progress.bytes)
}

/// 跨盘复制用有界并发分片，严格按顺序向目标上传流交付。200 响应直接分块转发。
pub async fn pump_direct_spec_to_ring<F, R, RFut>(
    initial_spec: ResolvedCloudDownloadSpec,
    effective_proxy: Option<&str>,
    ring: &MemoryRingBuffer,
    max_workers: usize,
    cancel_flag: &Arc<AtomicBool>,
    refresh_spec: R,
    on_progress: F,
) -> Result<u64, String>
where
    F: Fn(FastRangeProgress) + Send + Sync,
    R: Fn() -> RFut + Send + Sync,
    RFut: std::future::Future<Output = Result<ResolvedCloudDownloadSpec, String>> + Send,
{
    let exact_size = initial_spec.exact_size;
    if exact_size == 0 {
        return Ok(0);
    }
    let plan = compute_range_plan(exact_size, max_workers.min(6));
    let mut progress = DownloadProgress::new(on_progress, plan.workers, initial_spec.is_direct_cdn);
    let source = DownloadSource::new(initial_spec, effective_proxy, refresh_spec, cancel_flag);
    let first_end = chunk_bounds(0, plan, exact_size).1;
    let range = (plan.workers > 1).then_some((0, first_end));
    let response = source.request(range, None).await?;

    if response.status() == reqwest::StatusCode::OK {
        progress.workers = 1;
        let mut body = DownloadBody::new(response, exact_size)?;
        while let Some(bytes) = body.next(cancel_flag).await? {
            let length = bytes.len();
            ring.push(bytes).await?;
            progress.record(length);
        }
    } else {
        let etag = strong_etag(&response);
        let first = read_response_range(
            response,
            0,
            first_end,
            exact_size,
            etag.as_ref(),
            cancel_flag,
        )
        .await?;
        let first_length = first.len();
        ring.push(first).await?;
        progress.record(first_length);

        let mut chunks = stream::iter(1..plan.total_chunks)
            .map(|index| {
                let (start, end) = chunk_bounds(index, plan, exact_size);
                source.chunk(start, end, etag.as_ref())
            })
            .buffered(plan.workers);
        while let Some(chunk) = chunks.next().await {
            let (_, bytes) = chunk?;
            check_cancelled(cancel_flag)?;
            let length = bytes.len();
            ring.push(bytes).await?;
            progress.record(length);
        }
    }
    Ok(progress.bytes)
}
