use crate::config::{ComputerRemoteConfig, DesktopSharedFolder, LocalMountEntry};
use crate::fs_ops::normalize_cloud_path;
use crate::proxy::is_tailscale_or_lan_host;
use crate::storage::{
    build_computer_endpoint_url, delete_mounted_drive, list_mounted_drives, mount_computer_drive,
    mount_local_drive, toggle_mounted_drive, MountedDriveSummary,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceBridgeConfigDto {
    pub local_root_path: String,
    #[serde(default)]
    pub local_mounts: Vec<LocalMountEntry>,
    pub computer_remote: ComputerRemoteConfig,
    pub desktop_tailscale_share: crate::config::DesktopTailscaleShareConfig,
    pub default_android_local_path: String,
    pub is_android: bool,
    pub active_port: u16,
    pub admin_token_preview: String,
    pub openlist_admin_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub resolved_url: String,
    pub driver_hint: String,
    pub message: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnsureComputerMountResult {
    pub configured: bool,
    pub mounted: bool,
    pub drive: Option<MountedDriveSummary>,
    pub latency_ms: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub resolved_root_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailscaleInterfaceDto {
    pub name: String,
    pub ip: String,
    pub is_tailscale_cgnat: bool,
    pub is_lan: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsDriveDto {
    pub letter: String,
    pub mount_path: String,
    pub root_path: String,
    pub label: String,
}

/// 构造强制绕过系统/VPN代理、严格直连且限定超时的 HTTP 客户端（防止访问 Tailscale 时误走代理）
pub fn build_direct_test_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    let secs = timeout_secs.clamp(1, 15);
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(secs))
        .timeout(Duration::from_secs(secs))
        .build()
        .map_err(|e| format!("初始化直连探测客户端失败: {e}"))
}

fn classify_connect_error(err: &reqwest::Error, port: u16, host_hint: &str) -> (String, String) {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let is_ts_ip = crate::embedded_tailscale::should_route_via_embedded_tailscale(host_hint);
    if err.is_timeout() || lower.contains("timed out") {
        (
            "连接超时（5 秒内未响应）".to_string(),
            if is_ts_ip {
                format!(
                    "{host_hint} 是 Tailscale 内网地址，请确认已开启内置远程连接并完成登录，且电脑端 PureCloud 正在运行（端口 {port}）。"
                )
            } else {
                format!(
                    "请检查电脑与手机是否在同一局域网、地址 {host_hint} 是否在线，以及电脑端 PureCloud 是否已开启远程接入（端口 {port}）。"
                )
            },
        )
    } else if lower.contains("connection refused") || lower.contains("actively refused") {
        (
            format!("电脑拒绝连接（端口 {port} 未开放）"),
            format!(
                "请在电脑端 PureCloud 设置 -> 设备 中开启远程连接，并确认防火墙放行端口 {port}。"
            ),
        )
    } else if lower.contains("dns") || lower.contains("resolve") {
        (
            "无法解析主机名".to_string(),
            format!("请改填 100.x.x.x 格式的 Tailscale IPv4 地址（原始信息: {raw}）。"),
        )
    } else {
        (
            "无法连接到目标电脑".to_string(),
            format!("网络错误: {raw}"),
        )
    }
}

/// 规范化远程电脑起始路径（空值默认 `/local`，仅暴露电脑本地磁盘，避免把电脑端云盘套娃进手机）
pub fn normalize_computer_root_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        "/local".to_string()
    } else if trimmed.starts_with('/') {
        let collapsed = normalize_cloud_path(&trimmed);
        collapsed
    } else {
        normalize_cloud_path(&format!("/{trimmed}"))
    }
}

/// 精简探测远端 OpenList 电脑端并智能解析最优本地磁盘根路径：
/// - 省去多余的 `/api/public/settings` RTT：直接登录(若有账密且无 Token) + 实测 `/api/fs/list`；
/// - 若配置为默认 `/` 或 `/local`，优先探测电脑端 `/local` 是否存在真实磁盘，有则直接定位 `/local` 彻底隐藏 `aliyun`/`quark` 套娃；
/// - 若电脑端尚未挂载 `/local`，再回退探测 `/`。
async fn probe_openlist_computer_and_resolve_root(
    client: &reqwest::Client,
    resolved_url: &str,
    cfg: &ComputerRemoteConfig,
    effective_port: u16,
) -> Result<(u64, String, usize), (u64, String, String)> {
    let started = Instant::now();
    let requested_root = normalize_computer_root_path(&cfg.root_folder_path);

    let mut active_token = cfg.token.trim().to_string();
    if active_token.is_empty() && !cfg.username.trim().is_empty() {
        let login_url = format!("{resolved_url}/api/auth/login");
        let login_res = client
            .post(&login_url)
            .json(&json!({
                "username": cfg.username.trim(),
                "password": cfg.password,
            }))
            .send()
            .await;
        match login_res {
            Ok(resp) => {
                if !resp.status().is_success() {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    return Err((
                        latency_ms,
                        format!("目标端口有响应但非 OpenList 服务 (HTTP {})", resp.status()),
                        "请确认端口号是否为电脑端 OpenList HTTP 端口（默认 5244）。".to_string(),
                    ));
                }
                let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code != 200 {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let msg = body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("用户名或密码错误");
                    return Err((
                        latency_ms,
                        format!("账号密码验证未通过 ({code}): {msg}"),
                        "请核对电脑端 PureCloud 中的用户名、密码或访问凭证。".to_string(),
                    ));
                }
                if let Some(tk) = body.pointer("/data/token").and_then(|v| v.as_str()) {
                    active_token = tk.to_string();
                }
            }
            Err(err) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let (message, detail) = classify_connect_error(&err, effective_port, &cfg.host);
                return Err((latency_ms, message, detail));
            }
        }
    }

    let fs_list_url = format!("{resolved_url}/api/fs/list");
    let try_list = |path_to_probe: String, tok: String| {
        let c = client.clone();
        let u = fs_list_url.clone();
        async move {
            let mut req = c.post(&u).json(&json!({
                "path": path_to_probe,
                "password": "",
                "page": 1,
                "per_page": 30,
                "refresh": false,
            }));
            if !tok.is_empty() {
                req = req.header("Authorization", &tok);
            }
            req.send().await
        }
    };

    // 默认 `/` 或 `/local` 时优先探 `/local`（直接看到 C盘/D盘/E盘/F盘，跳过 aliyun/quark 套娃）
    let probe_candidates: Vec<String> = if requested_root == "/" || requested_root == "/local" {
        vec!["/local".to_string(), "/".to_string()]
    } else {
        vec![requested_root.clone()]
    };

    let mut last_err: Option<(String, String)> = None;
    for (idx, candidate_root) in probe_candidates.iter().enumerate() {
        match try_list(candidate_root.clone(), active_token.clone()).await {
            Ok(resp) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
                if code == 200 {
                    let count = body
                        .pointer("/data/content")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    // 如果优先探测 `/local` 但电脑端尚未添加任何本地盘（0 条目），自动回退检查 `/`
                    if candidate_root == "/local" && count == 0 && idx + 1 < probe_candidates.len() {
                        continue;
                    }
                    return Ok((latency_ms, candidate_root.clone(), count));
                }
                let msg = body
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("无权限或目录不存在");
                last_err = Some((
                    format!("鉴权或目录校验未通过 ({code}): {msg}"),
                    format!("请检查用户名/密码/Token，或确认电脑端已勾选本机磁盘（路径 {candidate_root}）。"),
                ));
            }
            Err(err) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let (message, detail) = classify_connect_error(&err, effective_port, &cfg.host);
                return Err((latency_ms, message, detail));
            }
        }
    }

    let latency_ms = started.elapsed().as_millis() as u64;
    let (m, d) = last_err.unwrap_or_else(|| {
        (
            "无法读取电脑目录".to_string(),
            "请确认电脑端 PureCloud 已开启远程连接并勾选本地磁盘。".to_string(),
        )
    });
    Err((latency_ms, m, d))
}

/// 严格 5 秒非阻塞超时测试连接电脑端 OpenList / WebDAV 服务
pub async fn test_computer_connection_impl(
    cfg: &ComputerRemoteConfig,
) -> ComputerConnectionTestResult {
    if let Err(message) = crate::paths::require_regular_network("computer connection test") {
        return ComputerConnectionTestResult {
            ok: false,
            latency_ms: 0,
            resolved_url: String::new(),
            driver_hint: cfg.protocol.clone(),
            detail: message.clone(),
            message,
        };
    }
    let resolved_url = match build_computer_endpoint_url(&cfg.host, cfg.port, &cfg.protocol) {
        Ok(u) => u,
        Err(msg) => {
            return ComputerConnectionTestResult {
                ok: false,
                latency_ms: 0,
                resolved_url: String::new(),
                driver_hint: cfg.protocol.clone(),
                message: msg.clone(),
                detail: msg,
            };
        }
    };

    let client = match build_direct_test_client(5) {
        Ok(c) => c,
        Err(e) => {
            return ComputerConnectionTestResult {
                ok: false,
                latency_ms: 0,
                resolved_url,
                driver_hint: cfg.protocol.clone(),
                message: "探测客户端创建失败".to_string(),
                detail: e,
            };
        }
    };

    let effective_port = if cfg.port == 0 { 5244 } else { cfg.port };
    let is_webdav = cfg.protocol.trim().eq_ignore_ascii_case("webdav");
    let direct_note = if is_tailscale_or_lan_host(&cfg.host) {
        "（直连绕过代理）"
    } else {
        ""
    };
    let started = Instant::now();

    if is_webdav {
        let method = Method::from_bytes(b"PROPFIND").unwrap_or(Method::OPTIONS);
        let mut req = client
            .request(method, &resolved_url)
            .header("Depth", "0");
        if !cfg.username.trim().is_empty() {
            req = req.basic_auth(cfg.username.trim(), Some(&cfg.password));
        }
        return match req.send().await {
            Ok(resp) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let code = resp.status().as_u16();
                if matches!(code, 200 | 207 | 204) {
                    ComputerConnectionTestResult {
                        ok: true,
                        latency_ms,
                        resolved_url,
                        driver_hint: "WebDAV".to_string(),
                        message: format!("WebDAV 连接成功 ({latency_ms} ms){direct_note}"),
                        detail: format!("HTTP {code}，可挂载至 /computer"),
                    }
                } else if code == 401 || code == 403 {
                    ComputerConnectionTestResult {
                        ok: false,
                        latency_ms,
                        resolved_url,
                        driver_hint: "WebDAV".to_string(),
                        message: "账号或密码鉴权失败 (401/403)".to_string(),
                        detail: "请核对电脑端 WebDAV 用户名与密码。".to_string(),
                    }
                } else {
                    ComputerConnectionTestResult {
                        ok: false,
                        latency_ms,
                        resolved_url,
                        driver_hint: "WebDAV".to_string(),
                        message: format!("WebDAV 服务返回异常状态 HTTP {code}"),
                        detail: "请检查地址路径是否包含 /dav 以及电脑端 WebDAV 服务状态。".to_string(),
                    }
                }
            }
            Err(err) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let (message, detail) = classify_connect_error(&err, effective_port, &cfg.host);
                ComputerConnectionTestResult {
                    ok: false,
                    latency_ms,
                    resolved_url,
                    driver_hint: "WebDAV".to_string(),
                    message,
                    detail,
                }
            }
        };
    }

    // 默认 OpenList / AList V3 极速探测（自动优先匹配 /local 本机磁盘，零多余 /settings 往返）
    match probe_openlist_computer_and_resolve_root(&client, &resolved_url, cfg, effective_port)
        .await
    {
        Ok((latency_ms, matched_root, count)) => ComputerConnectionTestResult {
            ok: true,
            latency_ms,
            resolved_url,
            driver_hint: "OpenList / AList V3".to_string(),
            message: format!("连接电脑成功 · {latency_ms} ms{direct_note}"),
            detail: format!("已定位电脑磁盘目录 {matched_root}（可见 {count} 个磁盘/目录）"),
        },
        Err((latency_ms, message, detail)) => ComputerConnectionTestResult {
            ok: false,
            latency_ms,
            resolved_url,
            driver_hint: "OpenList / AList V3".to_string(),
            message,
            detail,
        },
    }
}

/// 点击 `Computer` 时的按需极速挂载入口：
/// 1. 若 `/computer` 已在线且根路径已升级为非 `/`（如 `/local`），直接复用省去全部重挂载 RTT；
/// 2. 否则执行精简 1~2 RTT 探活并自动定位电脑 `/local`（只显示 C/D/E/F 盘，剔除 aliyun/quark 套娃），确认可达后写入并启用 `/computer`。
pub async fn ensure_computer_mounted_impl(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    cfg: &ComputerRemoteConfig,
    tunnel_already_verified: bool,
) -> EnsureComputerMountResult {
    if let Err(error) = crate::paths::require_regular_network("computer mount") {
        return EnsureComputerMountResult {
            configured: !cfg.host.trim().is_empty(),
            mounted: false,
            drive: None,
            latency_ms: 0,
            error: Some(error),
            resolved_root_path: None,
        };
    }
    if cfg.host.trim().is_empty() {
        return EnsureComputerMountResult {
            configured: false,
            mounted: false,
            drive: None,
            latency_ms: 0,
            error: Some("尚未配置电脑 Tailscale 地址".to_string()),
            resolved_root_path: None,
        };
    }

    let req_root = normalize_computer_root_path(&cfg.root_folder_path);

    // 极速复用通道：若隧道刚校验通过且本地 /computer 已处于 work 状态且已指向具体磁盘目录（如 /local），0 额外 RTT 直接放行！
    if tunnel_already_verified && req_root != "/" {
        if let Ok(existing_list) = list_mounted_drives(client, base_url, token).await {
            if let Some(comp) = existing_list.into_iter().find(|d| {
                d.mount_path.eq_ignore_ascii_case("/computer")
                    && !d.disabled
                    && d.status.eq_ignore_ascii_case("work")
            }) {
                return EnsureComputerMountResult {
                    configured: true,
                    mounted: true,
                    drive: Some(comp),
                    latency_ms: 0,
                    error: None,
                    resolved_root_path: Some(req_root),
                };
            }
        }
    }

    let is_webdav = cfg.protocol.trim().eq_ignore_ascii_case("webdav");
    let mut mount_cfg = cfg.clone();
    let probe_latency_ms: u64;
    let mut resolved_root_out: Option<String> = None;

    if is_webdav {
        let test_res = test_computer_connection_impl(cfg).await;
        if !test_res.ok {
            return EnsureComputerMountResult {
                configured: true,
                mounted: false,
                drive: None,
                latency_ms: test_res.latency_ms,
                error: Some(format!("{}（{}）", test_res.message, test_res.detail)),
                resolved_root_path: None,
            };
        }
        probe_latency_ms = test_res.latency_ms;
    } else {
        let resolved_url = match build_computer_endpoint_url(&cfg.host, cfg.port, &cfg.protocol) {
            Ok(u) => u,
            Err(msg) => {
                return EnsureComputerMountResult {
                    configured: true,
                    mounted: false,
                    drive: None,
                    latency_ms: 0,
                    error: Some(msg),
                    resolved_root_path: None,
                };
            }
        };
        let direct_client = match build_direct_test_client(5) {
            Ok(c) => c,
            Err(e) => {
                return EnsureComputerMountResult {
                    configured: true,
                    mounted: false,
                    drive: None,
                    latency_ms: 0,
                    error: Some(e),
                    resolved_root_path: None,
                };
            }
        };
        let effective_port = if cfg.port == 0 { 5244 } else { cfg.port };
        match probe_openlist_computer_and_resolve_root(
            &direct_client,
            &resolved_url,
            cfg,
            effective_port,
        )
        .await
        {
            Ok((ms, matched_root, _)) => {
                probe_latency_ms = ms;
                mount_cfg.root_folder_path = matched_root.clone();
                resolved_root_out = Some(matched_root);
            }
            Err((ms, message, detail)) => {
                return EnsureComputerMountResult {
                    configured: true,
                    mounted: false,
                    drive: None,
                    latency_ms: ms,
                    error: Some(format!("{message}（{detail}）")),
                    resolved_root_path: None,
                };
            }
        }
    }

    match mount_computer_drive(client, base_url, token, &mount_cfg, true).await {
        Ok(drive) => EnsureComputerMountResult {
            configured: true,
            mounted: true,
            drive: Some(drive),
            latency_ms: probe_latency_ms,
            error: None,
            resolved_root_path: resolved_root_out,
        },
        Err(e) => EnsureComputerMountResult {
            configured: true,
            mounted: false,
            drive: None,
            latency_ms: probe_latency_ms,
            error: Some(e),
            resolved_root_path: None,
        },
    }
}

fn classify_ipv4(ip: Ipv4Addr) -> (bool, bool) {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    let is_lan = ip.is_private();
    (is_cgnat, is_lan)
}

#[cfg(windows)]
fn extract_ipv4_from_text(line: &str) -> Option<Ipv4Addr> {
    for raw_tok in line.split_whitespace() {
        let cleaned = raw_tok
            .trim_matches(|c: char| !c.is_ascii_digit() && c != '.')
            .trim();
        if let Ok(ip) = cleaned.parse::<Ipv4Addr>() {
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                return Some(ip);
            }
        }
    }
    None
}

/// 探测本机 Tailscale 网卡 IPv4 (`100.64.0.0/10`) 与局域网 IP
pub fn detect_local_tailscale_ips_impl() -> Vec<TailscaleInterfaceDto> {
    if crate::paths::require_regular_network("LAN discovery").is_err() {
        return Vec::new();
    }
    let mut found: Vec<TailscaleInterfaceDto> = Vec::new();
    let mut seen_ips: HashSet<String> = HashSet::new();

    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("ipconfig");
        cmd.creation_flags(CREATE_NO_WINDOW);
        if let Ok(output) = cmd.output() {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut current_adapter = "网络适配器".to_string();
            for raw_line in text.lines() {
                let line = raw_line.trim_end();
                if line.is_empty() {
                    continue;
                }
                if !line.starts_with(' ') && !line.starts_with('\t') && line.ends_with(':') {
                    let clean_name = line.trim_end_matches(':').trim();
                    if !clean_name.is_empty() {
                        current_adapter = clean_name.to_string();
                    }
                    continue;
                }
                if line.contains("IPv4") || line.contains("IP Address") {
                    if let Some(ip) = extract_ipv4_from_text(line) {
                        let ip_str = ip.to_string();
                        if seen_ips.insert(ip_str.clone()) {
                            let (is_cgnat, is_lan) = classify_ipv4(ip);
                            found.push(TailscaleInterfaceDto {
                                name: current_adapter.clone(),
                                ip: ip_str,
                                is_tailscale_cgnat: is_cgnat,
                                is_lan,
                            });
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            for iface in ifaces {
                if let IpAddr::V4(ip) = iface.ip() {
                    if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                        let ip_str = ip.to_string();
                        if seen_ips.insert(ip_str.clone()) {
                            let (is_cgnat, is_lan) = classify_ipv4(ip);
                            found.push(TailscaleInterfaceDto {
                                name: iface.name,
                                ip: ip_str,
                                is_tailscale_cgnat: is_cgnat,
                                is_lan,
                            });
                        }
                    }
                }
            }
        }
    }

    // 轻量 UDP socket 默认路由兜底探测
    for probe_target in ["100.100.100.100:80", "192.168.1.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe_target).is_ok() {
                if let Ok(local_addr) = sock.local_addr() {
                    if let IpAddr::V4(v4) = local_addr.ip() {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            let ip_str = v4.to_string();
                            if seen_ips.insert(ip_str.clone()) {
                                let (is_cgnat, is_lan) = classify_ipv4(v4);
                                found.push(TailscaleInterfaceDto {
                                    name: if is_cgnat {
                                        "Tailscale (100.x)".to_string()
                                    } else {
                                        "默认路由接口".to_string()
                                    },
                                    ip: ip_str,
                                    is_tailscale_cgnat: is_cgnat,
                                    is_lan,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    found.sort_by(|a, b| {
        b.is_tailscale_cgnat
            .cmp(&a.is_tailscale_cgnat)
            .then_with(|| b.is_lan.cmp(&a.is_lan))
            .then_with(|| a.ip.cmp(&b.ip))
    });
    found
}

/// 枚举桌面端可用磁盘盘符，供“Local 本机全盘视图”与“允许手机通过 Tailscale 连接本机”勾选
pub fn list_windows_drives_impl() -> Vec<WindowsDriveDto> {
    let mut drives = Vec::new();
    #[cfg(windows)]
    {
        for ch in b'A'..=b'Z' {
            let letter = (ch as char).to_string();
            let root = format!("{letter}:\\");
            let p = Path::new(&root);
            if p.exists() && std::fs::read_dir(p).is_ok() {
                drives.push(WindowsDriveDto {
                    letter: letter.clone(),
                    mount_path: format!("/pc_{}", letter.to_ascii_lowercase()),
                    root_path: root,
                    label: format!("本地磁盘 ({letter}:)"),
                });
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if trimmed.starts_with('/') && Path::new(trimmed).is_dir() {
                drives.push(WindowsDriveDto {
                    letter: "HOME".to_string(),
                    mount_path: "/pc_home".to_string(),
                    root_path: trimmed.to_string(),
                    label: format!("主目录 ({trimmed})"),
                });
            }
        }
        for mount_parent in ["/media", "/mnt"] {
            if let Ok(rd) = std::fs::read_dir(mount_parent) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir() && std::fs::read_dir(&p).is_ok() {
                        let name = entry.file_name().to_string_lossy().trim().to_string();
                        if !name.is_empty() {
                            let safe_id: String = name
                                .chars()
                                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                                .collect();
                            let mp_tag = if safe_id.is_empty() {
                                format!("vol_{}", drives.len() + 1)
                            } else {
                                safe_id.to_ascii_lowercase()
                            };
                            drives.push(WindowsDriveDto {
                                letter: name.clone(),
                                mount_path: format!("/pc_{mp_tag}"),
                                root_path: p.to_string_lossy().to_string(),
                                label: format!("挂载卷 ({})", p.display()),
                            });
                        }
                    }
                }
            }
        }
    }
    drives
}

/// 规范化桌面本地目录路径（Windows 盘符根保留 `X:\`；POSIX 绝对路径保留 `/` 分隔符并去除非根末尾 `/`）
pub fn normalize_windows_local_path(raw: &str) -> String {
    let raw_trimmed = raw.trim();
    if raw_trimmed.starts_with('/') {
        let collapsed = raw_trimmed.trim_end_matches('/');
        return if collapsed.is_empty() {
            "/".to_string()
        } else {
            collapsed.to_string()
        };
    }
    let trimmed = raw_trimmed.replace('/', "\\");
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        let up = trimmed.chars().next().unwrap_or('C').to_ascii_uppercase();
        return format!("{up}:\\");
    }
    if trimmed.len() == 3 && trimmed.as_bytes()[1] == b':' && trimmed.as_bytes()[2] == b'\\' {
        let up = trimmed.chars().next().unwrap_or('C').to_ascii_uppercase();
        return format!("{up}:\\");
    }
    let clean = trimmed.trim_end_matches('\\').to_string();
    if clean.len() == 2 && clean.as_bytes()[1] == b':' {
        let up = clean.chars().next().unwrap_or('C').to_ascii_uppercase();
        format!("{up}:\\")
    } else {
        clean
    }
}

/// 若路径指向盘符根目录（如 `C:\`、`D:`），返回大写盘符字母
pub fn extract_windows_drive_letter(local_path: &str) -> Option<char> {
    let norm = normalize_windows_local_path(local_path);
    let bytes = norm.as_bytes();
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

/// 根据本地路径与已占用挂载名生成干净无冲突的 `/local/<名称>` 虚拟子挂载项
pub fn build_local_mount_entry(
    raw_local_path: &str,
    used_mount_paths: &mut HashSet<String>,
) -> Option<LocalMountEntry> {
    let norm_path = normalize_windows_local_path(raw_local_path);
    if norm_path.is_empty() {
        return None;
    }

    let (base_seg, display_name) = if norm_path == "/" {
        ("根目录".to_string(), "系统根目录 (/)".to_string())
    } else if let Some(letter) = extract_windows_drive_letter(&norm_path) {
        (format!("{letter}盘"), format!("本地磁盘 ({letter}:)"))
    } else {
        let raw_name = norm_path
            .rsplit(['/', '\\'])
            .find(|s| !s.trim().is_empty())
            .map(|n| n.trim().to_string())
            .unwrap_or_else(|| "本地文件夹".to_string());
        let safe_seg: String = raw_name
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                _ => c,
            })
            .collect();
        let trimmed_seg = safe_seg.trim().trim_matches('.').to_string();
        let seg = if trimmed_seg.is_empty() {
            "本地文件夹".to_string()
        } else {
            trimmed_seg
        };
        (seg, raw_name)
    };

    let mut candidate = format!("/local/{base_seg}");
    let mut suffix = 2usize;
    while used_mount_paths.contains(&candidate.to_ascii_lowercase()) {
        // 若不同盘符下有同名文件夹，优先附带盘符标识区分（例如 `学习资料 (D盘)`）
        if suffix == 2 {
            let drive_tag = norm_path
                .as_bytes()
                .first()
                .filter(|b| b.is_ascii_alphabetic())
                .map(|b| (*b as char).to_ascii_uppercase());
            if let Some(ch) = drive_tag {
                let with_drv = format!("/local/{base_seg} ({ch}盘)");
                if !used_mount_paths.contains(&with_drv.to_ascii_lowercase()) {
                    candidate = with_drv;
                    break;
                }
            }
        }
        candidate = format!("/local/{base_seg} ({suffix})");
        suffix += 1;
    }

    used_mount_paths.insert(candidate.to_ascii_lowercase());
    Some(LocalMountEntry {
        name: display_name,
        mount_path: candidate,
        local_path: norm_path,
        enabled: true,
    })
}

/// 将桌面端本机多盘符/多文件夹列表同步至 OpenList `/local/*` 子挂载，并自动清理冲突的旧版单一 `/local` 根挂载
fn configured_local_mounts(entries: &[LocalMountEntry]) -> Vec<LocalMountEntry> {
    let mut target_mounts: Vec<LocalMountEntry> = Vec::new();
    let mut seen_mount_paths: HashSet<String> = HashSet::new();
    for item in entries {
        if !item.enabled {
            continue;
        }
        let clean_local = normalize_windows_local_path(&item.local_path);
        if clean_local.is_empty() || !Path::new(&clean_local).exists() {
            continue;
        }
        let mut clean_mp = normalize_cloud_path(&item.mount_path);
        if !clean_mp.to_ascii_lowercase().starts_with("/local/") {
            if let Some(built) = build_local_mount_entry(&clean_local, &mut seen_mount_paths) {
                target_mounts.push(built);
            }
            continue;
        }
        if seen_mount_paths.insert(clean_mp.to_ascii_lowercase()) {
            let clean_name = if item.name.trim().is_empty() {
                clean_mp
                    .rsplit('/')
                    .next()
                    .unwrap_or("本地目录")
                    .to_string()
            } else {
                item.name.trim().to_string()
            };
            // 统一规范化路径首段为小写 `/local/`
            if !clean_mp.starts_with("/local/") {
                clean_mp = format!("/local/{}", &clean_mp["/local/".len()..]);
            }
            target_mounts.push(LocalMountEntry {
                name: clean_name,
                mount_path: clean_mp,
                local_path: clean_local,
                enabled: true,
            });
        }
    }

    target_mounts
}

/// 启动恢复只补齐缺失的配置，保留现有挂载及其状态。
#[cfg(not(target_os = "android"))]
pub(crate) async fn recover_missing_local_mounts(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    entries: &[LocalMountEntry],
) -> Result<usize, String> {
    let targets = configured_local_mounts(entries);
    if targets.is_empty() {
        return Ok(0);
    }
    let existing = list_mounted_drives(client, base_url, token).await?;
    let mut created = 0;
    for (idx, item) in targets.iter().enumerate() {
        if existing.iter().any(|drive| drive.mount_path.eq_ignore_ascii_case(&item.mount_path)) {
            continue;
        }
        match mount_local_drive(
            client,
            base_url,
            token,
            &item.local_path,
            Some(&item.mount_path),
            Some(&item.name),
            Some(40 + idx as i64),
        )
        .await
        {
            Ok(_) => created += 1,
            Err(err) => log::warn!("[local_mounts] 补回 {} 失败: {err}", item.mount_path),
        }
    }
    Ok(created)
}

pub async fn sync_local_mounts_impl(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    entries: &[LocalMountEntry],
) -> Result<Vec<MountedDriveSummary>, String> {
    let existing = list_mounted_drives(client, base_url, token).await?;
    let target_mounts = configured_local_mounts(entries);
    let seen_mount_paths: HashSet<_> = target_mounts
        .iter()
        .map(|item| item.mount_path.to_ascii_lowercase())
        .collect();

    // 移除遮蔽子挂载的旧版 /local 根挂载和用户取消勾选的挂载。
    for drv in &existing {
        let lower_mp = drv.mount_path.to_ascii_lowercase();
        let is_legacy_root = lower_mp == "/local";
        let is_sub_local = lower_mp.starts_with("/local/");
        if (is_legacy_root && !target_mounts.is_empty())
            || (is_sub_local && !seen_mount_paths.contains(&lower_mp))
        {
            let _ = toggle_mounted_drive(client, base_url, token, drv.id, false).await;
            let _ = delete_mounted_drive(client, base_url, token, drv.id).await;
        }
    }

    // 2. 幂等挂载/更新所有启用的本机盘符与文件夹至 `/local/<名称>`（单盘容错：避免个别离线虚拟盘阻断其他盘符挂载）
    let mut mounted_ok = 0usize;
    let mut last_err: Option<String> = None;
    for (idx, item) in target_mounts.iter().enumerate() {
        match mount_local_drive(
            client,
            base_url,
            token,
            &item.local_path,
            Some(&item.mount_path),
            Some(&item.name),
            Some(40 + idx as i64),
        )
        .await
        {
            Ok(_) => {
                mounted_ok += 1;
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }
    if !target_mounts.is_empty() && mounted_ok == 0 {
        if let Some(err) = last_err {
            return Err(err);
        }
    }

    list_mounted_drives(client, base_url, token).await
}

/// 一键枚举并挂载 Windows 全部可用磁盘盘符到 `/local/C盘`、`/local/D盘`、`/local/F盘`...
pub async fn mount_all_windows_drives_impl(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    preserve_custom_folders: &[LocalMountEntry],
) -> Result<(Vec<LocalMountEntry>, Vec<MountedDriveSummary>), String> {
    let win_drives = list_windows_drives_impl();
    if win_drives.is_empty() {
        return Err("未检测到可用的本机磁盘或主目录".to_string());
    }

    let mut used_mp: HashSet<String> = HashSet::new();
    let mut used_local: HashSet<String> = HashSet::new();
    let mut final_entries: Vec<LocalMountEntry> = Vec::new();

    for drv in win_drives {
        if let Some(entry) = build_local_mount_entry(&drv.root_path, &mut used_mp) {
            used_local.insert(entry.local_path.to_ascii_lowercase());
            final_entries.push(entry);
        }
    }

    // 保留用户此前额外添加的非盘符根自定义文件夹（如特定项目目录）
    for custom in preserve_custom_folders {
        if !custom.enabled {
            continue;
        }
        let norm = normalize_windows_local_path(&custom.local_path);
        if norm.is_empty()
            || extract_windows_drive_letter(&norm).is_some()
            || !Path::new(&norm).exists()
            || !used_local.insert(norm.to_ascii_lowercase())
        {
            continue;
        }
        if let Some(entry) = build_local_mount_entry(&norm, &mut used_mp) {
            final_entries.push(entry);
        }
    }

    let drives = sync_local_mounts_impl(client, base_url, token, &final_entries).await?;
    Ok((final_entries, drives))
}

/// 同步桌面端快捷共享目录开关到内置 OpenList 存储列表中（幂等创建/更新或禁用移除）
pub async fn sync_desktop_shared_folders_impl(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    folders: &[DesktopSharedFolder],
) -> Result<Vec<MountedDriveSummary>, String> {
    let existing = list_mounted_drives(client, base_url, token).await?;
    for (idx, item) in folders.iter().enumerate() {
        let clean_mp = if item.mount_path.trim().starts_with('/') {
            item.mount_path.trim().to_string()
        } else {
            format!("/{}", item.mount_path.trim())
        };
        if clean_mp == "/" || item.local_path.trim().is_empty() {
            continue;
        }
        if item.enabled {
            let remark = if item.name.trim().is_empty() {
                format!("本机共享 ({})", item.local_path.trim())
            } else {
                item.name.trim().to_string()
            };
            let _ = mount_local_drive(
                client,
                base_url,
                token,
                item.local_path.trim(),
                Some(&clean_mp),
                Some(&remark),
                Some(20 + idx as i64),
            )
            .await?;
        } else if let Some(found) = existing
            .iter()
            .find(|d| d.mount_path.eq_ignore_ascii_case(&clean_mp))
        {
            let _ = toggle_mounted_drive(client, base_url, token, found.id, false).await;
            let _ = delete_mounted_drive(client, base_url, token, found.id).await;
        }
    }
    list_mounted_drives(client, base_url, token).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn incomplete_experiment_blocks_computer_mount_before_reuse() {
        // Keep the process-wide launch policy of parallel tests untouched.
        const CHILD: &str = "PURE_SERIES_TEST_MOUNT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "device_bridge::tests::incomplete_experiment_blocks_computer_mount_before_reuse",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("WP00A_ADMISSION_SHA256", "incomplete")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(String::from_utf8_lossy(&child.stdout).contains("test result: ok. 1 passed;"));
            return;
        }

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for host in ["  ", "127.0.0.1"] {
            let cfg = ComputerRemoteConfig {
                host: host.into(),
                root_folder_path: "/local".into(),
                ..Default::default()
            };
            let result = ensure_computer_mounted_impl(&client, "", "", &cfg, true).await;
            assert_eq!(result.configured, !host.trim().is_empty());
            assert!(!result.mounted);
            assert!(result.drive.is_none() && result.resolved_root_path.is_none());
            assert_eq!(result.latency_ms, 0);
            assert_eq!(
                result.error.as_deref(),
                Some("SANDBOX_VIOLATION: WP-00A inputs require the experimental entry")
            );
        }
    }

    #[tokio::test]
    async fn regular_computer_connection_reads_local_webdav_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (listener, port) = crate::paths::bind_test_loopback_listener("test WebDAV").unwrap();
        let responder = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                assert!(head.len() < 4096);
                head.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(head).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("propfind /dav http/1.1"));
            assert!(request.contains("\r\ndepth: 0\r\n"));
            socket
                .write_all(
                    b"HTTP/1.1 207 Multi-Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let config = ComputerRemoteConfig {
            host: "127.0.0.1".to_string(),
            port,
            protocol: "webdav".to_string(),
            ..Default::default()
        };
        let result = test_computer_connection_impl(&config).await;
        assert!(result.ok, "{}", result.detail);
        assert!(result.detail.contains("207"));
        responder.await.unwrap();
    }

    #[test]
    fn test_local_mount_entry_builder_and_dedup() {
        let mut used = HashSet::new();
        let c = build_local_mount_entry("c:", &mut used).expect("C drive");
        assert_eq!(c.mount_path, "/local/C盘");
        assert_eq!(c.local_path, "C:\\");
        assert_eq!(c.name, "本地磁盘 (C:)");

        let d_docs = build_local_mount_entry("D:\\学习资料\\", &mut used).expect("D folder");
        assert_eq!(d_docs.mount_path, "/local/学习资料");
        assert_eq!(d_docs.local_path, "D:\\学习资料");

        let f_docs = build_local_mount_entry("F:/学习资料", &mut used).expect("F folder");
        assert_eq!(f_docs.mount_path, "/local/学习资料 (F盘)");
        assert_eq!(f_docs.local_path, "F:\\学习资料");

        let linux_home =
            build_local_mount_entry("/home/alice/Videos/", &mut used).expect("Linux POSIX folder");
        assert_eq!(linux_home.local_path, "/home/alice/Videos");
        assert_eq!(linux_home.mount_path, "/local/Videos");
        assert_eq!(linux_home.name, "Videos");

        let linux_root = build_local_mount_entry("/", &mut used).expect("Linux root");
        assert_eq!(linux_root.local_path, "/");
        assert_eq!(linux_root.mount_path, "/local/根目录");
    }
}
