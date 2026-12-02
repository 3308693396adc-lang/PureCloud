use crate::paths::AppPaths;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DEFAULT_TSBRIDGE_CONTROL_PORT: u16 = 5246;
pub const DEFAULT_TSBRIDGE_PROXY_PORT: u16 = 5247;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmbeddedTailscalePeerDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub cur_addr: String,
    #[serde(default)]
    pub relay: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddedTailscaleStatusDto {
    pub available: bool,
    pub state: String,
    pub backend_state: String,
    pub logged_in: bool,
    pub running: bool,
    pub self_ip: String,
    pub self_dns_name: String,
    pub hostname: String,
    pub tailnet_name: String,
    pub auth_url: String,
    pub control_port: u16,
    pub proxy_port: u16,
    pub target_host: String,
    pub target_port: u16,
    pub peers: Vec<EmbeddedTailscalePeerDto>,
    pub last_error: String,
}

impl EmbeddedTailscaleStatusDto {
    pub fn unavailable() -> Self {
        Self {
            available: false,
            state: "unavailable".to_string(),
            backend_state: "Unavailable".to_string(),
            logged_in: false,
            running: false,
            self_ip: String::new(),
            self_dns_name: String::new(),
            hostname: "cloudglass-mobile".to_string(),
            tailnet_name: String::new(),
            auth_url: String::new(),
            control_port: DEFAULT_TSBRIDGE_CONTROL_PORT,
            proxy_port: DEFAULT_TSBRIDGE_PROXY_PORT,
            target_host: String::new(),
            target_port: 5244,
            peers: Vec::new(),
            last_error: String::new(),
        }
    }

    pub fn idle(state: &str, hostname: &str) -> Self {
        Self {
            available: true,
            state: state.to_string(),
            backend_state: if state == "standby" {
                "Standby".to_string()
            } else {
                "Unconfigured".to_string()
            },
            logged_in: false,
            running: false,
            self_ip: String::new(),
            self_dns_name: String::new(),
            hostname: hostname.to_string(),
            tailnet_name: String::new(),
            auth_url: String::new(),
            control_port: DEFAULT_TSBRIDGE_CONTROL_PORT,
            proxy_port: DEFAULT_TSBRIDGE_PROXY_PORT,
            target_host: String::new(),
            target_port: 5244,
            peers: Vec::new(),
            last_error: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct BridgeRawStatus {
    #[serde(default)]
    state: String,
    #[serde(default)]
    backend_state: String,
    #[serde(default)]
    logged_in: bool,
    #[serde(default)]
    running: bool,
    #[serde(default)]
    self_ip: String,
    #[serde(default)]
    self_dns_name: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    tailnet_name: String,
    #[serde(default)]
    auth_url: String,
    #[serde(default)]
    control_port: u16,
    #[serde(default)]
    proxy_port: u16,
    #[serde(default)]
    target_host: String,
    #[serde(default)]
    target_port: u16,
    #[serde(default)]
    peers: Vec<EmbeddedTailscalePeerDto>,
    #[serde(default)]
    last_error: String,
}

impl From<BridgeRawStatus> for EmbeddedTailscaleStatusDto {
    fn from(raw: BridgeRawStatus) -> Self {
        Self {
            available: true,
            state: raw.state,
            backend_state: raw.backend_state,
            logged_in: raw.logged_in,
            running: raw.running,
            self_ip: raw.self_ip,
            self_dns_name: raw.self_dns_name,
            hostname: raw.hostname,
            tailnet_name: raw.tailnet_name,
            auth_url: raw.auth_url,
            control_port: if raw.control_port == 0 {
                DEFAULT_TSBRIDGE_CONTROL_PORT
            } else {
                raw.control_port
            },
            proxy_port: if raw.proxy_port == 0 {
                DEFAULT_TSBRIDGE_PROXY_PORT
            } else {
                raw.proxy_port
            },
            target_host: raw.target_host,
            target_port: raw.target_port,
            peers: raw.peers,
            last_error: raw.last_error,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct BridgeProbeResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    latency_ms: u64,
    #[serde(default)]
    total_ms: u64,
    #[serde(default)]
    route: String,
    #[serde(default)]
    error: String,
}

/// 判断目标主机是否需要走内置用户态 Tailscale 隧道：
/// - `100.64.0.0/10` Tailscale CGNAT IP、`.ts.net` 域名或非局域网主机名走隧道；
/// - `127.0.0.1` / `localhost` / 私有局域网 `192.168.x.x` / `10.x.x.x` / `172.16-31.x.x` 保持直接访问不绕路。
pub fn should_route_via_embedded_tailscale(raw_host: &str) -> bool {
    let host = extract_clean_host(raw_host);
    if host.is_empty() {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower == "::1" || lower.starts_with("127.") {
        return false;
    }
    if lower.ends_with(".ts.net") {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let o = ip.octets();
        // Tailscale CGNAT 100.64.0.0/10
        if o[0] == 100 && (64..=127).contains(&o[1]) {
            return true;
        }
        // 私有局域网 IP 直接直连更快
        if ip.is_private() || ip.is_loopback() || ip.is_link_local() {
            return false;
        }
        return false;
    }
    // 纯主机名（例如 MagicDNS 短名 "my-pc"）也支持走内嵌 Tailscale 解析
    !lower.contains('.')
}

pub fn extract_clean_host(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("http://") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("https://") {
        s = rest;
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash;
    }
    if let Some((host_part, port_part)) = s.rsplit_once(':') {
        if !host_part.contains(':') && port_part.chars().all(|c| c.is_ascii_digit()) {
            s = host_part;
        }
    }
    s.trim().trim_matches(|c| c == '[' || c == ']').to_string()
}

pub struct EmbeddedTailscaleManager {
    paths: AppPaths,
    child: Option<Child>,
    control_port: u16,
    proxy_port: u16,
    local_http: reqwest::Client,
}

impl EmbeddedTailscaleManager {
    pub fn new(paths: AppPaths) -> Self {
        let local_http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(16))
            .build()
            .unwrap_or_default();
        Self {
            paths,
            child: None,
            control_port: DEFAULT_TSBRIDGE_CONTROL_PORT,
            proxy_port: DEFAULT_TSBRIDGE_PROXY_PORT,
            local_http,
        }
    }

    pub fn is_binary_available(&self) -> bool {
        self.paths.find_tsbridge_binary().is_some()
    }

    pub fn has_saved_state(&self) -> bool {
        let dir = self.paths.tsnet_state_dir();
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return false;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("tailscaled.state") || name.ends_with(".state") {
                if let Ok(meta) = entry.metadata() {
                    if meta.len() > 32 {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn control_base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.control_port)
    }

    async fn is_daemon_responding(&self) -> bool {
        let url = format!("{}/health", self.control_base_url());
        match self
            .local_http
            .get(&url)
            .timeout(Duration::from_millis(600))
            .send()
            .await
        {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    fn cleanup_exited_child(&mut self) {
        if let Some(ref mut ch) = self.child {
            if let Ok(Some(_)) = ch.try_wait() {
                self.child = None;
            }
        }
    }

    pub async fn ensure_daemon_running(
        &mut self,
        outbound_proxy: Option<&str>,
        hostname: &str,
    ) -> Result<(), String> {
        self.ensure_daemon_running_with_target(outbound_proxy, hostname, None, 5244)
            .await
    }

    pub async fn ensure_daemon_running_with_target(
        &mut self,
        outbound_proxy: Option<&str>,
        hostname: &str,
        initial_target_host: Option<&str>,
        initial_target_port: u16,
    ) -> Result<(), String> {
        self.cleanup_exited_child();
        if self.is_daemon_responding().await {
            return Ok(());
        }

        let Some(bin_path) = self.paths.find_tsbridge_binary() else {
            return Err("当前安装包未包含内嵌 Tailscale 隧道组件 (libtsbridge.so)".to_string());
        };

        let state_dir: PathBuf = self.paths.tsnet_state_dir();
        std::fs::create_dir_all(&state_dir)
            .map_err(|e| format!("创建内置 Tailscale 状态目录失败: {e}"))?;

        let clean_host = if hostname.trim().is_empty() {
            "cloudglass-mobile"
        } else {
            hostname.trim()
        };

        let mut args = vec![
            "--state-dir".to_string(),
            state_dir.to_string_lossy().to_string(),
            "--hostname".to_string(),
            clean_host.to_string(),
            "--control-port".to_string(),
            self.control_port.to_string(),
            "--proxy-port".to_string(),
            self.proxy_port.to_string(),
            "--auto-start=true".to_string(),
        ];
        if let Some(th) = initial_target_host
            .map(extract_clean_host)
            .filter(|s| !s.is_empty())
        {
            let tp = if initial_target_port == 0 {
                5244
            } else {
                initial_target_port
            };
            args.push("--target-host".to_string());
            args.push(th);
            args.push("--target-port".to_string());
            args.push(tp.to_string());
        }

        let mut cmd = Command::new(&bin_path);
        cmd.args(&args)
            .current_dir(&state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env("TS_NO_LOGS_NO_SUPPORT", "true")
            .env("NO_PROXY", "localhost,127.0.0.1,::1")
            .env("no_proxy", "localhost,127.0.0.1,::1");

        if let Some(px) = outbound_proxy.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.env("HTTP_PROXY", px)
                .env("HTTPS_PROXY", px)
                .env("http_proxy", px)
                .env("https_proxy", px);
        } else {
            cmd.env_remove("HTTP_PROXY")
                .env_remove("HTTPS_PROXY")
                .env_remove("http_proxy")
                .env_remove("https_proxy");
        }

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd
            .spawn()
            .map_err(|e| format!("拉起内置 Tailscale 引擎失败 ({}): {e}", bin_path.display()))?;
        self.child = Some(child);

        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if self.is_daemon_responding().await {
                return Ok(());
            }
            self.cleanup_exited_child();
            if self.child.is_none() {
                return Err("内置 Tailscale 进程启动后意外退出，请重试".to_string());
            }
        }

        Err("等待内置 Tailscale 控制服务就绪超时".to_string())
    }

    /// 启动期后台静默预热内置 Tailscale 隧道与目标电脑 P2P / 同局域网通道，绝不阻塞 UI 与国内网盘
    pub async fn prewarm_for_target(
        &mut self,
        outbound_proxy: Option<&str>,
        host: &str,
        port: u16,
        hostname: &str,
    ) {
        if !self.is_binary_available() || !self.has_saved_state() {
            return;
        }
        let clean_host = extract_clean_host(host);
        if clean_host.is_empty() {
            return;
        }
        let target_port = if port == 0 { 5244 } else { port };
        if self
            .ensure_daemon_running_with_target(
                outbound_proxy,
                hostname,
                Some(&clean_host),
                target_port,
            )
            .await
            .is_ok()
        {
            let target_url = format!("{}/target", self.control_base_url());
            let _ = self
                .local_http
                .post(&target_url)
                .json(&json!({
                    "host": clean_host,
                    "port": target_port,
                }))
                .timeout(Duration::from_secs(2))
                .send()
                .await;
        }
    }

    pub async fn get_status(
        &mut self,
        outbound_proxy: Option<&str>,
        hostname: &str,
        wake_if_saved: bool,
    ) -> EmbeddedTailscaleStatusDto {
        if !self.is_binary_available() {
            return EmbeddedTailscaleStatusDto::unavailable();
        }
        let clean_name = if hostname.trim().is_empty() {
            "cloudglass-mobile"
        } else {
            hostname.trim()
        };

        let alive = self.is_daemon_responding().await;
        if !alive {
            if !self.has_saved_state() {
                return EmbeddedTailscaleStatusDto::idle("unconfigured", clean_name);
            }
            if !wake_if_saved {
                return EmbeddedTailscaleStatusDto::idle("standby", clean_name);
            }
            if let Err(err) = self.ensure_daemon_running(outbound_proxy, clean_name).await {
                let mut dto = EmbeddedTailscaleStatusDto::idle("error", clean_name);
                dto.last_error = err;
                return dto;
            }
        }

        let url = format!("{}/status", self.control_base_url());
        match self
            .local_http
            .get(&url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
        {
            Ok(resp) => match resp.json::<BridgeRawStatus>().await {
                Ok(raw) => raw.into(),
                Err(e) => {
                    let mut dto = EmbeddedTailscaleStatusDto::idle("error", clean_name);
                    dto.last_error = format!("解析内置 Tailscale 状态失败: {e}");
                    dto
                }
            },
            Err(e) => {
                let mut dto = EmbeddedTailscaleStatusDto::idle("error", clean_name);
                dto.last_error = format!("查询内置 Tailscale 状态失败: {e}");
                dto
            }
        }
    }

    pub async fn connect_interactive(
        &mut self,
        outbound_proxy: Option<&str>,
        hostname: &str,
    ) -> Result<EmbeddedTailscaleStatusDto, String> {
        self.ensure_daemon_running(outbound_proxy, hostname).await?;
        let url = format!("{}/connect", self.control_base_url());
        let resp = self
            .local_http
            .post(&url)
            .json(&json!({
                "interactive": true,
                "hostname": hostname.trim(),
            }))
            .timeout(Duration::from_secs(18))
            .send()
            .await
            .map_err(|e| format!("触发内置 Tailscale 浏览器登录失败: {e}"))?;

        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("内置 Tailscale 登录请求异常: {txt}"));
        }
        let raw: BridgeRawStatus = resp
            .json()
            .await
            .map_err(|e| format!("解析内置 Tailscale 登录响应失败: {e}"))?;
        Ok(raw.into())
    }

    pub async fn connect_with_auth_key(
        &mut self,
        outbound_proxy: Option<&str>,
        auth_key: &str,
        hostname: &str,
    ) -> Result<EmbeddedTailscaleStatusDto, String> {
        let key = auth_key.trim();
        if key.is_empty() {
            return Err("请输入有效的 Tailscale Auth Key（例如 tskey-auth-...）".to_string());
        }
        self.ensure_daemon_running(outbound_proxy, hostname).await?;
        let url = format!("{}/connect", self.control_base_url());
        let resp = self
            .local_http
            .post(&url)
            .json(&json!({
                "auth_key": key,
                "hostname": hostname.trim(),
                "interactive": false,
            }))
            .timeout(Duration::from_secs(14))
            .send()
            .await
            .map_err(|e| format!("提交 Tailscale Auth Key 失败: {e}"))?;

        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Auth Key 登录被拒绝: {txt}"));
        }

        // 短暂轮询等待节点握手上线（最多 8 秒）
        for _ in 0..16 {
            let st = self.get_status(outbound_proxy, hostname, true).await;
            if st.running && st.logged_in {
                return Ok(st);
            }
            if !st.last_error.is_empty() {
                return Err(st.last_error);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(self.get_status(outbound_proxy, hostname, true).await)
    }

    /// 为指定电脑地址 (`100.x.x.x:5244` 或 MagicDNS) 按需唤醒并建立内置用户态 WireGuard 隧道，
    /// 优先走已预热隧道或同局域网直连快车道，返回本地回环代理端口 (`127.0.0.1:5247`) 与实测建连延迟
    pub async fn ensure_tunnel_for_target(
        &mut self,
        outbound_proxy: Option<&str>,
        host: &str,
        port: u16,
        hostname: &str,
    ) -> Result<(u16, u64), String> {
        let clean_host = extract_clean_host(host);
        if clean_host.is_empty() {
            return Err("目标电脑 Tailscale 地址不能为空".to_string());
        }
        let target_port = if port == 0 { 5244 } else { port };

        if !self.has_saved_state() && !self.is_daemon_responding().await {
            return Err(
                "手机内置 Tailscale 尚未登录授权，请先在「设置 → 设备与电脑」点击「一键登录 Tailscale」完成一次授权"
                    .to_string(),
            );
        }

        self.ensure_daemon_running_with_target(
            outbound_proxy,
            hostname,
            Some(&clean_host),
            target_port,
        )
        .await?;

        // 优先调用原子合并接口 /prepare（一步完成目标配置 + 登录状态校验 + 局域网/Tailscale 双路极速探活）
        let prepare_url = format!("{}/prepare", self.control_base_url());
        let prep_resp = self
            .local_http
            .post(&prepare_url)
            .json(&json!({
                "host": clean_host,
                "port": target_port,
                "timeout_ms": 9000,
            }))
            .timeout(Duration::from_secs(11))
            .send()
            .await
            .map_err(|e| format!("内置 Tailscale 极速建连探测失败: {e}"))?;

        if prep_resp.status().is_success() {
            let parsed: BridgeProbeResp = prep_resp
                .json()
                .await
                .map_err(|e| format!("解析穿透探测响应失败: {e}"))?;
            if !parsed.ok {
                return Err(if parsed.error.is_empty() {
                    format!(
                        "无法通过内置 Tailscale 连到 {clean_host}:{target_port}，请确认电脑已开机且开启远程访问"
                    )
                } else {
                    parsed.error
                });
            }
            let _ = (&parsed.total_ms, &parsed.route);
            return Ok((self.proxy_port, parsed.latency_ms.max(1)));
        }

        // 兼容旧版 tsbridge：回退 /target + /probe
        let target_url = format!("{}/target", self.control_base_url());
        let set_resp = self
            .local_http
            .post(&target_url)
            .json(&json!({
                "host": clean_host,
                "port": target_port,
            }))
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .map_err(|e| format!("更新内置隧道转发目标失败: {e}"))?;
        if !set_resp.status().is_success() {
            let txt = set_resp.text().await.unwrap_or_default();
            return Err(format!("配置内置隧道目标失败: {txt}"));
        }

        let probe_url = format!("{}/probe", self.control_base_url());
        let probe_resp = self
            .local_http
            .post(&probe_url)
            .json(&json!({
                "host": clean_host,
                "port": target_port,
                "timeout_ms": 9000,
            }))
            .timeout(Duration::from_secs(11))
            .send()
            .await
            .map_err(|e| format!("内置 Tailscale 穿透探测失败: {e}"))?;

        let parsed: BridgeProbeResp = probe_resp
            .json()
            .await
            .map_err(|e| format!("解析穿透探测响应失败: {e}"))?;
        if !parsed.ok {
            return Err(if parsed.error.is_empty() {
                format!("无法通过内置 Tailscale 连到 {clean_host}:{target_port}，请确认电脑已开机且开启远程访问")
            } else {
                parsed.error
            });
        }

        Ok((self.proxy_port, parsed.latency_ms.max(1)))
    }

    pub async fn logout(&mut self, hostname: &str) -> Result<EmbeddedTailscaleStatusDto, String> {
        if self.is_daemon_responding().await {
            let url = format!("{}/logout", self.control_base_url());
            let _ = self
                .local_http
                .post(&url)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }
        self.stop();
        let state_dir = self.paths.tsnet_state_dir();
        if state_dir.exists() {
            let _ = std::fs::remove_dir_all(&state_dir);
        }
        Ok(EmbeddedTailscaleStatusDto::idle("unconfigured", hostname))
    }

    pub fn stop(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

impl Drop for EmbeddedTailscaleManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_embedded_tailscale_routing_classifier() {
        assert!(should_route_via_embedded_tailscale("100.88.12.34"));
        assert!(should_route_via_embedded_tailscale("http://100.100.100.100:5244"));
        assert!(should_route_via_embedded_tailscale("my-pc.tail1234.ts.net"));
        assert!(should_route_via_embedded_tailscale("my-desktop"));
        assert!(!should_route_via_embedded_tailscale("192.168.1.10"));
        assert!(!should_route_via_embedded_tailscale("10.0.0.8"));
        assert!(!should_route_via_embedded_tailscale("127.0.0.1"));
        assert!(!should_route_via_embedded_tailscale("localhost"));
    }
}
