use crate::config::{CloudGlassConfig, ProxyMode};
use chrono::Local;
use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

/// 严格遵循 AGENTS.md 规范的国内网盘、视频、局域网/Tailscale 内网直连白名单
/// 确保阿里云盘、夸克网盘、百度网盘、123/115/天翼云盘、抖音、Bilibili、Tailscale (`100.64.0.0/10`)、LAN 私网及本地回环始终满速直连，不经过海外代理
pub const MANDATORY_NO_PROXY: &str =
    "100.64.0.0/10,192.168.0.0/16,172.16.0.0/12,10.0.0.0/8,169.254.0.0/16,localhost,127.0.0.1,::1,.ts.net,.local,.aliyundrive.com,.alipan.com,.aliyundrive.cloud,.aliyundrive.net,.aliyuncs.com,.alicloudccp.com,.quark.cn,.uc.cn,.myqcloud.com,.baidu.com,.bdimg.com,.baidupcs.com,.pcs.baidu.com,.bcebos.com,.123pan.com,.123pan.cn,.115.com,.189.cn,.ctyunapi.cn,.bilibili.com,.bilivideo.com,.bilivideo.cn,.hdslb.com,.b23.tv,.douyin.com,.iesdouyin.com,.douyinvod.com,.douyincdn.com,.douyinpic.com,.byteimg.com,.bytegoofy.com,.amemv.com,.snssdk.com,.zjcdn.com,.zjbyte.com,.toutiaovod.com,.kuaishou.com,.kuaishouapp.com,.gifshow.com,.chenzhongtech.com,.kwaicdn.com,.kwimgs.com,.yximgs.com,.xiaohongshu.com,.xhscdn.com,.xhslink.com,.weibo.com,.weibo.cn,.weibocdn.com,.sinaimg.cn";

pub const OVERSEAS_UNREACHABLE_FAST_MSG: &str =
    "未检测到可用 VPN 代理，海外链接暂不可达（夸克/阿里/抖音/B站可直连解析）";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemProxyInfo {
    pub enabled: bool,
    pub raw_server: String,
    pub normalized_url: Option<String>,
    /// Android 系统级 VPN / TUN 隧道是否处于激活状态（不代表 Google 一定可达）
    #[serde(default)]
    pub vpn_tun_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedProxy {
    pub mode: ProxyMode,
    /// 当前注入到 OpenList 的 HTTP_PROXY / HTTPS_PROXY（None 表示直连不注入）
    pub effective_proxy: Option<String>,
    /// 强制注入到 OpenList 的 NO_PROXY 分流规则
    pub no_proxy: String,
    /// 代理来源描述（用于 UI 状态诊断）
    pub source_label: String,
    /// 系统代理原始快照
    pub system_proxy: SystemProxyInfo,
}

impl ResolvedProxy {
    /// 判断当前设备是否已开启任意形式的代理或系统 VPN（含桌面本地代理端口及 Android TUN 虚拟网卡）
    pub fn has_any_vpn_or_proxy(&self) -> bool {
        self.effective_proxy.is_some()
            || self.system_proxy.enabled
            || self.system_proxy.vpn_tun_active
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleDriveProbeStatus {
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    /// 顶部液态玻璃胶囊展示文案
    pub pill_text: String,
    pub detail: String,
    pub checked_at: String,
}

impl Default for GoogleDriveProbeStatus {
    fn default() -> Self {
        Self {
            reachable: false,
            latency_ms: None,
            pill_text: "正在检测网络 · 谷歌网盘待连接".to_string(),
            detail: "正在非阻塞探测 Google Drive 连通性...".to_string(),
            checked_at: Local::now().format("%H:%M:%S").to_string(),
        }
    }
}

/// 将系统代理字符串规范化为标准代理 URL
pub fn normalize_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('=') {
        let mut http_candidate: Option<String> = None;
        let mut https_candidate: Option<String> = None;
        let mut socks_candidate: Option<String> = None;

        for segment in trimmed.split(';') {
            let seg = segment.trim();
            if let Some((k, v)) = seg.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                if val.is_empty() {
                    continue;
                }
                match key.as_str() {
                    "http" => http_candidate = Some(ensure_scheme(val, "http")),
                    "https" => https_candidate = Some(ensure_scheme(val, "http")),
                    "socks" | "socks5" => socks_candidate = Some(ensure_scheme(val, "socks5")),
                    _ => {}
                }
            }
        }

        return https_candidate.or(http_candidate).or(socks_candidate);
    }

    Some(ensure_scheme(trimmed, "http"))
}

fn ensure_scheme(addr: &str, default_scheme: &str) -> String {
    let clean = addr.trim();
    if clean.contains("://") {
        clean.to_string()
    } else {
        format!("{default_scheme}://{clean}")
    }
}

/// 检测候选代理端口是否真实存活监听，防止 VPN 软件关闭后残留死代理导致全盘断网；
/// 同时对高并发流式下载期间本地代理瞬时队列繁忙做超时放宽与自动二次确认，杜绝误判断连。
pub fn is_proxy_endpoint_reachable(proxy_url: &str) -> bool {
    let Ok(parsed) = Url::parse(proxy_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let port = parsed.port_or_known_default().unwrap_or(7890);
    let is_local = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "::1";
    let timeout = if is_local {
        Duration::from_millis(450)
    } else {
        Duration::from_millis(700)
    };

    let addr_str = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    let Ok(addrs_iter) = addr_str.to_socket_addrs() else {
        return false;
    };
    let addrs: Vec<SocketAddr> = addrs_iter.collect();
    if addrs.is_empty() {
        return false;
    }

    let mut saw_transient_busy = false;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(_) => return true,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::ConnectionRefused {
                    saw_transient_busy = true;
                }
            }
        }
    }

    // 若并非明确的 ConnectionRefused（例如高负载下载时 accept 队列瞬时超时），短暂退避后二次确认
    if saw_transient_busy {
        std::thread::sleep(Duration::from_millis(65));
        for addr in &addrs {
            if TcpStream::connect_timeout(addr, timeout).is_ok() {
                return true;
            }
        }
    }

    false
}

/// 读取 Windows 注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`
pub fn read_windows_system_proxy() -> SystemProxyInfo {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) =
            hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        {
            let enable: u32 = key.get_value("ProxyEnable").unwrap_or(0);
            let server: String = key.get_value("ProxyServer").unwrap_or_default();
            let enabled = enable != 0 && !server.trim().is_empty();
            let normalized_url = if enabled {
                normalize_proxy_server(&server)
            } else {
                None
            };
            return SystemProxyInfo {
                enabled,
                raw_server: server,
                normalized_url,
                vpn_tun_active: false,
            };
        }
    }

    SystemProxyInfo::default()
}

fn read_platform_system_proxy(data_dir: Option<&Path>) -> SystemProxyInfo {
    #[cfg(windows)]
    {
        let _ = data_dir;
        return read_windows_system_proxy();
    }

    #[cfg(not(windows))]
    {
        let mut vpn_tun_active = false;
        if let Some(dir) = data_dir {
            let mut candidate_dirs = vec![dir.to_path_buf()];
            if let Some(parent) = dir.parent() {
                candidate_dirs.push(parent.join("files").join("openlist"));
                if let Some(grand) = parent.parent() {
                    candidate_dirs.push(grand.join("openlist"));
                }
            }
            for cdir in &candidate_dirs {
                let vpn_marker = cdir.join("android_vpn_active.txt");
                if let Ok(v_raw) = std::fs::read_to_string(&vpn_marker) {
                    if v_raw.trim() == "1" {
                        vpn_tun_active = true;
                        break;
                    }
                }
            }
            for cdir in &candidate_dirs {
                let marker = cdir.join("android_system_proxy.txt");
                if let Ok(raw) = std::fs::read_to_string(&marker) {
                    let trimmed = raw.trim().to_string();
                    if let Some(norm) = normalize_proxy_server(&trimmed) {
                        return SystemProxyInfo {
                            enabled: true,
                            raw_server: trimmed,
                            normalized_url: Some(norm),
                            vpn_tun_active,
                        };
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            for env_key in [
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                if let Ok(raw) = std::env::var(env_key) {
                    let trimmed = raw.trim().to_string();
                    if let Some(norm) = normalize_proxy_server(&trimmed) {
                        return SystemProxyInfo {
                            enabled: true,
                            raw_server: trimmed,
                            normalized_url: Some(norm),
                            vpn_tun_active,
                        };
                    }
                }
            }
        }
        SystemProxyInfo {
            enabled: false,
            raw_server: String::new(),
            normalized_url: None,
            vpn_tun_active,
        }
    }
}

/// 综合系统代理与用户手动代理设置（并附带死代理存活过滤），计算最终注入到 OpenList 的分流代理策略
pub fn resolve_effective_proxy(config: &CloudGlassConfig) -> ResolvedProxy {
    resolve_effective_proxy_with_data_dir(config, None)
}

pub fn resolve_effective_proxy_with_data_dir(
    config: &CloudGlassConfig,
    data_dir: Option<&Path>,
) -> ResolvedProxy {
    let system_proxy = read_platform_system_proxy(data_dir);

    match config.proxy_mode {
        ProxyMode::Auto => {
            if let Some(ref url) = system_proxy.normalized_url {
                if is_proxy_endpoint_reachable(url) {
                    return ResolvedProxy {
                        mode: ProxyMode::Auto,
                        effective_proxy: Some(url.clone()),
                        no_proxy: MANDATORY_NO_PROXY.to_string(),
                        source_label: format!("系统代理自动接管 ({url})"),
                        system_proxy,
                    };
                } else {
                    return ResolvedProxy {
                        mode: ProxyMode::Auto,
                        effective_proxy: None,
                        no_proxy: MANDATORY_NO_PROXY.to_string(),
                        source_label: format!("系统代理端口未就绪 ({url}) · 已自动切换直连"),
                        system_proxy,
                    };
                }
            }

            if !config.manual_proxy.trim().is_empty() {
                if let Some(manual_url) = normalize_proxy_server(&config.manual_proxy) {
                    if is_proxy_endpoint_reachable(&manual_url) {
                        return ResolvedProxy {
                            mode: ProxyMode::Auto,
                            effective_proxy: Some(manual_url.clone()),
                            no_proxy: MANDATORY_NO_PROXY.to_string(),
                            source_label: format!("备用手动代理 ({manual_url})"),
                            system_proxy,
                        };
                    } else {
                        return ResolvedProxy {
                            mode: ProxyMode::Auto,
                            effective_proxy: None,
                            no_proxy: MANDATORY_NO_PROXY.to_string(),
                            source_label: format!(
                                "备用代理未启动 ({manual_url}) · 国内网盘满速直连"
                            ),
                            system_proxy,
                        };
                    }
                }
            }

            ResolvedProxy {
                mode: ProxyMode::Auto,
                effective_proxy: None,
                no_proxy: MANDATORY_NO_PROXY.to_string(),
                source_label: if system_proxy.vpn_tun_active {
                    "已检测到系统 VPN 隧道".to_string()
                } else {
                    "未检测到系统代理 · 国内网盘满速直连".to_string()
                },
                system_proxy,
            }
        }
        ProxyMode::Manual => {
            let manual_norm = normalize_proxy_server(&config.manual_proxy);
            match manual_norm {
                Some(u) if is_proxy_endpoint_reachable(&u) => ResolvedProxy {
                    mode: ProxyMode::Manual,
                    effective_proxy: Some(u.clone()),
                    no_proxy: MANDATORY_NO_PROXY.to_string(),
                    source_label: format!("手动指定代理 ({u})"),
                    system_proxy,
                },
                Some(u) => ResolvedProxy {
                    mode: ProxyMode::Manual,
                    effective_proxy: None,
                    no_proxy: MANDATORY_NO_PROXY.to_string(),
                    source_label: format!("手动代理端口未启动 ({u}) · 已自动保护性直连"),
                    system_proxy,
                },
                None => ResolvedProxy {
                    mode: ProxyMode::Manual,
                    effective_proxy: None,
                    no_proxy: MANDATORY_NO_PROXY.to_string(),
                    source_label: "手动代理地址为空 · 回退直连".to_string(),
                    system_proxy,
                },
            }
        }
        ProxyMode::Direct => ResolvedProxy {
            mode: ProxyMode::Direct,
            effective_proxy: None,
            no_proxy: MANDATORY_NO_PROXY.to_string(),
            source_label: "用户强制直连模式".to_string(),
            system_proxy,
        },
    }
}

static PROBE_CLIENT_CACHE: OnceLock<StdMutex<Option<((Option<String>, bool), reqwest::Client)>>> =
    OnceLock::new();

fn get_or_build_probe_client(resolved: &ResolvedProxy) -> Result<reqwest::Client, String> {
    let has_any_vpn = resolved.has_any_vpn_or_proxy();
    let cache_key = (resolved.effective_proxy.clone(), has_any_vpn);
    let cache = PROBE_CLIENT_CACHE.get_or_init(|| StdMutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ref cached_key, ref client)) = *guard {
            if *cached_key == cache_key {
                return Ok(client.clone());
            }
        }
    }

    // 检测到系统代理或 Android TRANSPORT_VPN 虚拟网卡开启时，留足 4.5s/6.0s 兼容 5G 高并发下载负载下的跨国握手；
    // 未识别到 VPN 时也做有界探测，兼容透明代理与系统未暴露的 TUN 路由。
    let (conn_ms, total_ms) = if has_any_vpn {
        (4500, 6000)
    } else if cfg!(target_os = "android") {
        (2500, 3200)
    } else {
        (1800, 2500)
    };

    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(conn_ms))
        .timeout(Duration::from_millis(total_ms))
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .tcp_keepalive(Duration::from_secs(30))
        .user_agent(concat!("CloudGlass-NetProbe/", env!("CARGO_PKG_VERSION")));

    builder = if let Some(ref proxy_url) = resolved.effective_proxy {
        let px = reqwest::Proxy::all(proxy_url)
            .map_err(|err| format!("代理地址格式无效 ({proxy_url}): {err}"))?;
        builder.proxy(px)
    } else {
        builder.no_proxy()
    };

    let client = builder
        .build()
        .map_err(|err| format!("构建网络探测器失败: {err}"))?;

    if let Ok(mut guard) = cache.lock() {
        *guard = Some((cache_key, client.clone()));
    }
    Ok(client)
}

async fn probe_single_google_url(
    client: &reqwest::Client,
    url: &str,
    hard_timeout: Duration,
) -> Option<(u64, u16)> {
    let start = Instant::now();
    let resp = tokio::time::timeout(hard_timeout, client.get(url).send())
        .await
        .ok()?
        .ok()?;
    let status = resp.status();
    // 未携带 OAuth 的 Drive API 返回 401/403 也证明 TLS 与 Google API 已连通。
    if status.is_success() || matches!(status.as_u16(), 401 | 403) {
        Some((start.elapsed().as_millis() as u64, status.as_u16()))
    } else {
        None
    }
}

/// 0ms 生成待机快照，Google 网络在国内网盘启动后继续后台检测。
pub fn instant_offline_gdrive_probe_status(detail: impl Into<String>) -> GoogleDriveProbeStatus {
    GoogleDriveProbeStatus {
        reachable: false,
        latency_ms: None,
        pill_text: "正在检测网络 · 谷歌网盘待连接".to_string(),
        detail: detail.into(),
        checked_at: Local::now().format("%H:%M:%S").to_string(),
    }
}

fn failed_gdrive_probe_status(resolved: &ResolvedProxy, detail: String) -> GoogleDriveProbeStatus {
    let pill_text = if resolved.has_any_vpn_or_proxy() {
        "已检测到 VPN / 代理 · Google 暂不可达"
    } else {
        "未检测到 VPN · 谷歌网盘待连接"
    };
    GoogleDriveProbeStatus {
        reachable: false,
        latency_ms: None,
        pill_text: pill_text.to_string(),
        detail,
        checked_at: Local::now().format("%H:%M:%S").to_string(),
    }
}

/// 并发竞速非阻塞探测 Google Drive / Google API 可达性：
/// - 无系统代理/隧道标记也执行限时后台探测，不能仅凭标记缺失判定断网；
/// - 显式代理、系统 VPN 状态与 Google 服务的实际连通性分别判断；
/// - 有代理或 VPN 时复用 Keep-Alive 连接池，3 个高可用端点并发竞速，首个返回成功即刻提前完成。
pub async fn probe_google_drive_nonblocking(resolved: &ResolvedProxy) -> GoogleDriveProbeStatus {
    let checked_at = Local::now().format("%H:%M:%S").to_string();
    let has_any_vpn = resolved.has_any_vpn_or_proxy();

    let client = match get_or_build_probe_client(resolved) {
        Ok(c) => c,
        Err(detail) => {
            return failed_gdrive_probe_status(resolved, detail);
        }
    };

    const PROBE_ENDPOINTS: &[&str] = &[
        "https://www.googleapis.com/drive/v3/about?fields=kind",
        "https://www.gstatic.com/generate_204",
        "https://clients3.google.com/generate_204",
    ];

    let hard_timeout = if has_any_vpn {
        Duration::from_millis(5200)
    } else {
        Duration::from_millis(3200)
    };

    let race_fut = async {
        let mut race = FuturesUnordered::new();
        for &ep in PROBE_ENDPOINTS {
            race.push(probe_single_google_url(&client, ep, hard_timeout));
        }
        while let Some(res) = race.next().await {
            if let Some(hit) = res {
                return Some(hit);
            }
        }
        None
    };

    if let Ok(Some((elapsed, code))) = tokio::time::timeout(hard_timeout, race_fut).await {
        let mode_tag = if resolved.effective_proxy.is_some() {
            "VPN 分流已连通"
        } else {
            "Google 网络已连通"
        };
        return GoogleDriveProbeStatus {
            reachable: true,
            latency_ms: Some(elapsed),
            pill_text: format!("{mode_tag} · 谷歌网盘就绪 ({elapsed}ms)"),
            detail: format!(
                "Google Drive API 握手成功 (HTTP {code})，阿里云盘与夸克保持 NO_PROXY 国内满速直连"
            ),
            checked_at,
        };
    }

    let detail = match &resolved.effective_proxy {
        Some(px) => format!(
            "已检测到代理 {px}，但暂无法连通 Google；国内网盘不受影响"
        ),
        None if resolved.system_proxy.vpn_tun_active =>
            "已检测到 VPN，但暂无法连通 Google；请检查分应用代理是否包含 PureCloud"
                .to_string(),
        None => "暂无法连通 Google；请确认 VPN 已开启且包含 PureCloud"
            .to_string(),
    };

    failed_gdrive_probe_status(resolved, detail)
}

/// 后台网络巡检防抖状态机（Hysteresis）：
/// - 任意 1 次探测成功立即清零失败计数并恢复在线；
/// - 此前在线时：
///   1. 若用户明确关闭了系统代理且直连/TUN 也不通 -> 立即平滑转入待机保护，不拖慢国内网盘；
///   2. 若当前存在活跃流式传输任务且代理未关闭 -> 强制保持在线保活，杜绝高带宽下载中途误踢 /gdrive；
///   3. 若本地代理依然存活开启 -> 容忍连续 4 次跨国瞬时网络抖动，不闪烁、不下线；连续 >= 5 次失败才判定节点彻底断网。
pub fn stabilize_periodic_gdrive_probe(
    raw_probe: GoogleDriveProbeStatus,
    prev_status: &GoogleDriveProbeStatus,
    latest_proxy: &ResolvedProxy,
    prev_had_proxy: bool,
    has_active_transfers: bool,
    consecutive_failures: &mut u32,
) -> GoogleDriveProbeStatus {
    if raw_probe.reachable {
        *consecutive_failures = 0;
        return raw_probe;
    }

    *consecutive_failures = consecutive_failures.saturating_add(1);

    if !prev_status.reachable {
        return raw_probe;
    }

    let current_has_proxy = latest_proxy.has_any_vpn_or_proxy();
    let proxy_explicitly_turned_off = prev_had_proxy && !current_has_proxy;
    if proxy_explicitly_turned_off {
        return raw_probe;
    }

    if has_active_transfers {
        return GoogleDriveProbeStatus {
            reachable: true,
            latency_ms: prev_status.latency_ms,
            pill_text: prev_status.pill_text.clone(),
            detail: "正在执行高带宽流式传输，VPN 通道自动保活锁定中".to_string(),
            checked_at: raw_probe.checked_at,
        };
    }

    let max_tolerated_glitches = if current_has_proxy { 5 } else { 2 };
    if *consecutive_failures <= max_tolerated_glitches {
        return GoogleDriveProbeStatus {
            reachable: true,
            latency_ms: prev_status.latency_ms,
            pill_text: prev_status.pill_text.clone(),
            detail: format!(
                "容忍瞬时网络波动 ({}/{max_tolerated_glitches})，保持 Google Drive 稳定在线",
                *consecutive_failures
            ),
            checked_at: raw_probe.checked_at,
        };
    }

    raw_probe
}

/// 判断主机名/IP 是否属于 Tailscale (`100.64.0.0/10` / `.ts.net`)、局域网私网或本地回环
pub fn is_tailscale_or_lan_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == "localhost" || trimmed.ends_with(".ts.net") || trimmed.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    // CGNAT / Tailscale 网段 100.64.0.0/10 (100.64.0.0 .. 100.127.255.255)
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || ((v6.segments()[0] & 0xfe00) == 0xfc00)
            }
        };
    }
    false
}

/// 判断 URL 是否属于国内/内网直连域名或 IP（Tailscale / LAN / 阿里云盘 / 夸克网盘 / 抖音 / Bilibili 等）
pub fn is_domestic_direct_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if is_tailscale_or_lan_host(&host) {
        return true;
    }
    const DOMESTIC_SUFFIXES: &[&str] = &[
        "localhost",
        "127.0.0.1",
        "::1",
        "aliyundrive.com",
        "alipan.com",
        "aliyundrive.cloud",
        "aliyundrive.net",
        "aliyuncs.com",
        "alicloudccp.com",
        "quark.cn",
        "uc.cn",
        "myqcloud.com",
        "baidu.com",
        "bdimg.com",
        "baidupcs.com",
        "pcs.baidu.com",
        "bcebos.com",
        "123pan.com",
        "123pan.cn",
        "115.com",
        "189.cn",
        "ctyunapi.cn",
        "bilibili.com",
        "bilivideo.com",
        "bilivideo.cn",
        "hdslb.com",
        "b23.tv",
        "douyin.com",
        "iesdouyin.com",
        "douyinvod.com",
        "douyincdn.com",
        "douyinpic.com",
        "byteimg.com",
        "bytegoofy.com",
        "amemv.com",
        "snssdk.com",
        "zjcdn.com",
        "zjbyte.com",
        "toutiaovod.com",
        "ixigua.com",
        "kuaishou.com",
        "kuaishouapp.com",
        "gifshow.com",
        "chenzhongtech.com",
        "kwaicdn.com",
        "kwimgs.com",
        "yximgs.com",
        "xiaohongshu.com",
        "xhscdn.com",
        "xhslink.com",
        "xhslink.cn",
        "weibo.com",
        "weibo.cn",
        "weibocdn.com",
        "sinaimg.cn",
        "163.com",
        "qq.com",
        "youku.com",
        "acfun.cn",
    ];
    DOMESTIC_SUFFIXES
        .iter()
        .any(|suf| host == *suf || host.ends_with(&format!(".{suf}")))
}

/// 判断外部链接是否属于需 VPN 代理的海外站点（Google Drive / YouTube / TikTok / Pornhub / BBC 等）
pub fn is_overseas_url_requiring_vpn(url_str: &str) -> bool {
    if is_domestic_direct_url(url_str) {
        return false;
    }
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    const OVERSEAS_SUFFIXES: &[&str] = &[
        "google.com",
        "googleapis.com",
        "googleusercontent.com",
        "youtube.com",
        "youtu.be",
        "ytimg.com",
        "googlevideo.com",
        "tiktok.com",
        "tiktokv.com",
        "tiktokcdn.com",
        "musical.ly",
        "pornhub.com",
        "pornhubpremium.com",
        "phncdn.com",
        "xvideos.com",
        "xhamster.com",
        "bbc.co.uk",
        "bbc.com",
        "bbci.co.uk",
        "ted.com",
        "vimeo.com",
        "dailymotion.com",
        "dai.ly",
        "twitch.tv",
        "x.com",
        "twitter.com",
        "twimg.com",
        "t.co",
        "fxtwitter.com",
        "vxtwitter.com",
        "t.me",
        "telegram.org",
        "telegram.me",
        "telesco.pe",
        "telegra.ph",
        "instagram.com",
        "cdninstagram.com",
        "facebook.com",
        "fb.watch",
        "fbcdn.net",
        "reddit.com",
        "redd.it",
        "v.redd.it",
        "soundcloud.com",
        "coursera.org",
        "edx.org",
        "khanacademy.org",
        "npr.org",
        "voanews.com",
    ];
    OVERSEAS_SUFFIXES
        .iter()
        .any(|suf| host == *suf || host.ends_with(&format!(".{suf}")))
}

/// 对海外链接执行快速 VPN 可达性预检：
/// - 若已配置存活本地代理端口，直接放行交由分流代理执行业务请求（绝不用短超时 Google 探针误杀海外视频解析）；
/// - 仅在既无有效本地代理且缓存也未显示 TUN 连通时，执行 <=1.15s 极速探测，杜绝无 VPN 直连海外触发 60 秒 TCP 黑洞挂起。
pub async fn fast_verify_overseas_reachability(
    resolved: &ResolvedProxy,
    cached_reachable: bool,
) -> Result<(), String> {
    if resolved.system_proxy.vpn_tun_active {
        return Ok(());
    }

    if let Some(ref px) = resolved.effective_proxy {
        if is_proxy_endpoint_reachable(px) {
            return Ok(());
        }
    }

    if cached_reachable {
        return Ok(());
    }

    let probe = probe_google_drive_nonblocking(resolved).await;
    if probe.reachable {
        Ok(())
    } else {
        Err(OVERSEAS_UNREACHABLE_FAST_MSG.to_string())
    }
}

/// 按目标 URL 自动构建分流 HTTP 客户端：国内源强制直连，海外源自动注入有效代理
pub fn build_routed_http_client(
    url_str: &str,
    resolved: &ResolvedProxy,
    connect_timeout_secs: u64,
    total_timeout_secs: Option<u64>,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(connect_timeout_secs))
        .user_agent(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        );
    if let Some(secs) = total_timeout_secs {
        builder = builder.timeout(Duration::from_secs(secs));
    }

    if is_domestic_direct_url(url_str) {
        builder = builder.no_proxy();
    } else if let Some(ref px_url) = resolved.effective_proxy {
        let px =
            reqwest::Proxy::all(px_url).map_err(|e| format!("代理配置无效 ({px_url}): {e}"))?;
        builder = builder.proxy(px);
    } else {
        builder = builder.no_proxy();
    }

    builder
        .build()
        .map_err(|e| format!("创建网络请求客户端失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_google_probe_accepts_api_auth_errors_but_rejects_redirects_and_server_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for (code, expected) in [
            (204, true),
            (401, true),
            (403, true),
            (302, false),
            (404, false),
            (500, false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/probe", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "expected non-empty HTTP probe request");
                socket.write_all(format!("HTTP/1.1 {code} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            });
            let result = probe_single_google_url(&client, &url, Duration::from_secs(1)).await;
            assert_eq!(result.is_some(), expected, "HTTP {code}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn test_google_probe_has_a_hard_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/probe", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let start = Instant::now();
        assert!(
            probe_single_google_url(&client, &url, Duration::from_millis(50))
                .await
                .is_none()
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        server.abort();
    }

    #[test]
    fn test_detected_vpn_is_not_reported_as_missing_when_google_is_unreachable() {
        let mut resolved = ResolvedProxy {
            mode: ProxyMode::Auto,
            effective_proxy: None,
            no_proxy: MANDATORY_NO_PROXY.to_string(),
            source_label: "test".to_string(),
            system_proxy: SystemProxyInfo::default(),
        };
        assert!(failed_gdrive_probe_status(&resolved, "timeout".into())
            .pill_text
            .contains("未检测到 VPN"));
        resolved.system_proxy.vpn_tun_active = true;
        let tun = failed_gdrive_probe_status(&resolved, "timeout".into());
        assert!(!tun.reachable);
        assert!(tun.pill_text.starts_with("已检测到 VPN"));
        resolved.system_proxy.vpn_tun_active = false;
        resolved.effective_proxy = Some("http://127.0.0.1:7897".into());
        assert!(failed_gdrive_probe_status(&resolved, "timeout".into())
            .pill_text
            .starts_with("已检测到 VPN"));
    }

    #[test]
    fn test_normalize_proxy_variants() {
        assert_eq!(
            normalize_proxy_server("127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".to_string())
        );
        assert_eq!(
            normalize_proxy_server("http://127.0.0.1:7890"),
            Some("http://127.0.0.1:7890".to_string())
        );
        assert_eq!(
            normalize_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891"),
            Some("http://127.0.0.1:7891".to_string())
        );
        assert_eq!(
            normalize_proxy_server("socks=127.0.0.1:10808"),
            Some("socks5://127.0.0.1:10808".to_string())
        );
        assert_eq!(normalize_proxy_server("   "), None);
    }

    #[test]
    fn test_dead_local_proxy_falls_back_to_direct() {
        let mut cfg = CloudGlassConfig::default();
        cfg.proxy_mode = ProxyMode::Manual;
        cfg.manual_proxy = "127.0.0.1:65431".to_string(); // 未监听端口
        let resolved = resolve_effective_proxy(&cfg);
        assert!(resolved.effective_proxy.is_none());
    }

    #[test]
    fn test_mandatory_no_proxy_domains() {
        for required in [
            "localhost",
            "127.0.0.1",
            ".aliyundrive.com",
            ".alipan.com",
            ".quark.cn",
            ".uc.cn",
            ".bilibili.com",
            ".bilivideo.com",
        ] {
            assert!(
                MANDATORY_NO_PROXY.split(',').any(|item| item == required),
                "NO_PROXY 缺少必要直连域名: {required}"
            );
        }
    }

    #[test]
    fn test_url_routing_classification() {
        assert!(is_domestic_direct_url("https://pan.quark.cn/s/abcdef123"));
        assert!(is_domestic_direct_url("https://www.alipan.com/s/xyz987"));
        assert!(is_domestic_direct_url(
            "https://www.bilibili.com/video/BV1xx411c7mD"
        ));
        assert!(is_domestic_direct_url("https://b23.tv/abcde"));
        assert!(is_domestic_direct_url("https://v.douyin.com/iABCDEF/"));
        assert!(is_domestic_direct_url(
            "https://www.iesdouyin.com/share/video/73123456/"
        ));
        assert!(!is_overseas_url_requiring_vpn(
            "https://www.bilibili.com/video/BV1xx411c7mD"
        ));
        assert!(!is_overseas_url_requiring_vpn(
            "https://v.douyin.com/iABCDEF/"
        ));

        assert!(is_overseas_url_requiring_vpn(
            "https://drive.google.com/file/d/123456/view"
        ));
        assert!(is_overseas_url_requiring_vpn(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(is_overseas_url_requiring_vpn(
            "https://www.tiktok.com/@creator/video/7300000000000"
        ));
        assert!(is_overseas_url_requiring_vpn(
            "https://vm.tiktok.com/ZMrABCDEF/"
        ));
        assert!(is_overseas_url_requiring_vpn(
            "https://cn.pornhub.com/view_video.php?viewkey=ph654321"
        ));
        assert!(is_overseas_url_requiring_vpn(
            "https://www.bbc.co.uk/learningenglish/english/features/6-minute-english"
        ));
    }

    #[test]
    fn test_vpn_probe_hysteresis_and_active_transfer_guard() {
        let online_status = GoogleDriveProbeStatus {
            reachable: true,
            latency_ms: Some(260),
            pill_text: "VPN 分流已连通 · 谷歌网盘就绪 (260ms)".to_string(),
            detail: "ok".to_string(),
            checked_at: "14:00:00".to_string(),
        };
        let failed_raw = GoogleDriveProbeStatus {
            reachable: false,
            latency_ms: None,
            pill_text: "未检测到 VPN · 谷歌网盘待连接".to_string(),
            detail: "timeout".to_string(),
            checked_at: "14:00:12".to_string(),
        };
        let proxy_alive = ResolvedProxy {
            mode: ProxyMode::Auto,
            effective_proxy: Some("http://127.0.0.1:7897".to_string()),
            no_proxy: MANDATORY_NO_PROXY.to_string(),
            source_label: "系统代理".to_string(),
            system_proxy: SystemProxyInfo {
                enabled: true,
                raw_server: "127.0.0.1:7897".to_string(),
                normalized_url: Some("http://127.0.0.1:7897".to_string()),
                vpn_tun_active: false,
            },
        };

        // 1. 代理存活时，前 5 次跨国探针抖动必须保持在线不掉线
        let mut fails = 0u32;
        let mut cur = online_status.clone();
        for _ in 1..=5 {
            cur = stabilize_periodic_gdrive_probe(
                failed_raw.clone(),
                &cur,
                &proxy_alive,
                true,
                false,
                &mut fails,
            );
            assert!(cur.reachable, "前 5 次抖动绝不应误判 VPN 断开");
        }
        // 连续第 6 次彻底失败才下线
        cur = stabilize_periodic_gdrive_probe(
            failed_raw.clone(),
            &cur,
            &proxy_alive,
            true,
            false,
            &mut fails,
        );
        assert!(!cur.reachable);

        // 2. 任意 1 次成功立即清零并恢复在线
        cur = stabilize_periodic_gdrive_probe(
            online_status.clone(),
            &cur,
            &proxy_alive,
            true,
            false,
            &mut fails,
        );
        assert!(cur.reachable);
        assert_eq!(fails, 0);

        // 3. Android TUN 模式（effective_proxy 为 None，vpn_tun_active 为 true）在大带宽传输期间绝不掉线
        let android_tun_alive = ResolvedProxy {
            mode: ProxyMode::Auto,
            effective_proxy: None,
            no_proxy: MANDATORY_NO_PROXY.to_string(),
            source_label: "TUN".to_string(),
            system_proxy: SystemProxyInfo {
                enabled: false,
                raw_server: String::new(),
                normalized_url: None,
                vpn_tun_active: true,
            },
        };
        for _ in 0..12 {
            cur = stabilize_periodic_gdrive_probe(
                failed_raw.clone(),
                &cur,
                &android_tun_alive,
                true,
                true,
                &mut fails,
            );
            assert!(
                cur.reachable,
                "Android TUN 流式传输期间绝不允许误踢 Google Drive"
            );
        }

        // 4. 用户主动关闭系统代理/VPN 开关时，立即平滑转入待机保护
        let proxy_turned_off = ResolvedProxy {
            mode: ProxyMode::Auto,
            effective_proxy: None,
            no_proxy: MANDATORY_NO_PROXY.to_string(),
            source_label: "直连".to_string(),
            system_proxy: SystemProxyInfo::default(),
        };
        cur = stabilize_periodic_gdrive_probe(
            failed_raw,
            &cur,
            &proxy_turned_off,
            true,
            false,
            &mut fails,
        );
        assert!(!cur.reachable, "用户主动关闭系统代理后应立即切换待机");
    }

    #[test]
    fn test_tailscale_and_lan_bypass_proxy() {
        for required in [
            "100.64.0.0/10",
            "192.168.0.0/16",
            "10.0.0.0/8",
            "localhost",
            "127.0.0.1",
        ] {
            assert!(
                MANDATORY_NO_PROXY.split(',').any(|item| item == required),
                "MANDATORY_NO_PROXY 缺少 Tailscale/LAN 直连段: {required}"
            );
        }
        assert!(is_tailscale_or_lan_host("100.64.0.1"));
        assert!(is_tailscale_or_lan_host("100.127.255.254"));
        assert!(!is_tailscale_or_lan_host("100.128.0.1"));
        assert!(!is_tailscale_or_lan_host("100.63.255.254"));
        assert!(is_tailscale_or_lan_host("192.168.31.10"));
        assert!(is_tailscale_or_lan_host("10.0.0.8"));
        assert!(is_tailscale_or_lan_host("172.16.8.9"));
        assert!(is_tailscale_or_lan_host("desktop-work.tailnet.ts.net"));
        assert!(is_domestic_direct_url("http://100.88.12.34:5244/"));
        assert!(is_domestic_direct_url("http://192.168.1.50:5244/dav"));
        assert!(!is_overseas_url_requiring_vpn("http://100.88.12.34:5244/"));
    }

    #[test]
    fn test_pc_bug_028_telegram_x_overseas_and_xiaohongshu_domestic_routing() {
        assert!(is_overseas_url_requiring_vpn("https://t.me/channel_demo/42"));
        assert!(is_overseas_url_requiring_vpn("https://web.telegram.org/a/"));
        assert!(is_overseas_url_requiring_vpn("https://cdn4.telesco.pe/file/demo.mp4"));
        assert!(is_overseas_url_requiring_vpn("https://x.com/user/status/123456"));
        assert!(is_domestic_direct_url("https://www.xiaohongshu.com/explore/abc"));
        assert!(is_domestic_direct_url("https://xhslink.com/a/demo"));
        assert!(!is_overseas_url_requiring_vpn("https://www.xiaohongshu.com/explore/abc"));
    }
}
