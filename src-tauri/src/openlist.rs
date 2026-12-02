use crate::config::{CloudGlassConfig, UserPreferencesDto};
use crate::job_object::WinJobObject;
use crate::paths::AppPaths;
use crate::proxy::{GoogleDriveProbeStatus, ResolvedProxy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineRunState {
    Starting,
    Running,
    Stopped,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStatusSnapshot {
    pub state: EngineRunState,
    pub pid: Option<u32>,
    pub port: u16,
    pub base_url: String,
    pub app_version: String,
    pub version: String,
    pub binary_path: String,
    pub data_dir: String,
    pub bin_dir: String,
    pub temp_dir: String,
    pub webview_dir: String,
    pub job_object_bound: bool,
    pub zero_appdata_compliant: bool,
    pub admin_authenticated: bool,
    pub mounted_storages_count: usize,
    pub proxy: ResolvedProxy,
    pub google_drive: GoogleDriveProbeStatus,
    pub standby_drives: Vec<String>,
    pub ink_color: String,
    pub close_to_tray: bool,
    pub keep_alive_background: bool,
    pub preferences: UserPreferencesDto,
    pub last_error: Option<String>,
}

pub struct OpenListManager {
    pub paths: AppPaths,
    pub config: CloudGlassConfig,
    job_object: Option<WinJobObject>,
    child: Option<Child>,
    external_daemon_alive: bool,
    active_port: u16,
    version: String,
    job_bound: bool,
    admin_token: Option<String>,
    mounted_storages_count: usize,
    pub applied_proxy_url: Option<String>,
    pub resolved_proxy: ResolvedProxy,
    pub gdrive_status: GoogleDriveProbeStatus,
    last_error: Option<String>,
    local_http: reqwest::Client,
}

impl OpenListManager {
    pub fn new(paths: AppPaths, config: CloudGlassConfig, resolved_proxy: ResolvedProxy) -> Self {
        let job_object = match WinJobObject::new() {
            Ok(j) => Some(j),
            Err(e) => {
                log::error!("初始化 Win32 Job Object 失败: {e}");
                None
            }
        };

        let local_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_default();

        let active_port = config.preferred_port;

        Self {
            paths,
            config,
            job_object,
            child: None,
            external_daemon_alive: false,
            active_port,
            version: "v4.2.9-lite".to_string(),
            job_bound: false,
            admin_token: None,
            mounted_storages_count: 0,
            applied_proxy_url: None,
            resolved_proxy,
            gdrive_status: GoogleDriveProbeStatus::default(),
            last_error: None,
            local_http,
        }
    }

    /// 查找空闲本地端口（优先 `preferred_port` 5244，若被外部程序占用则自动顺延 5245..=5299）
    fn select_available_port(preferred: u16) -> u16 {
        if TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
            return preferred;
        }
        for port in 5245..=5299 {
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
        preferred
    }

    /// 调用 `openlist admin token --data <dir>` 提取永久管理 API Token (`openlist-...`)
    fn fetch_admin_token_via_cli(&self, bin_path: &PathBuf) -> Result<String, String> {
        let mut cmd = Command::new(bin_path);
        cmd.args([
            "admin",
            "token",
            "--data",
            &self.paths.data_dir.to_string_lossy(),
        ])
        .current_dir(&self.paths.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let output = cmd
            .output()
            .map_err(|e| format!("执行 openlist admin token 失败: {e}"))?;

        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        for line in combined.lines() {
            if let Some(rest) = line.split("Admin token:").nth(1) {
                let token = rest.trim();
                if !token.is_empty() {
                    return Ok(token.to_string());
                }
            }
        }

        Err(format!("未能从 CLI 输出解析到 Admin token: {combined}"))
    }

    /// 确保 OpenList 数据目录与 `config.json` 安全参数（本地回环 127.0.0.1、端口与临时目录）就绪
    fn prepare_data_and_config(&self, _bin_path: &PathBuf, port: u16) -> Result<(), String> {
        std::fs::create_dir_all(&self.paths.data_dir)
            .map_err(|e| format!("创建数据目录失败: {e}"))?;
        std::fs::create_dir_all(&self.paths.temp_dir)
            .map_err(|e| format!("创建临时缓冲目录失败: {e}"))?;

        let ol_config_path = self.paths.data_dir.join("config.json");
        let mut root: Value = if ol_config_path.exists() {
            let content = std::fs::read_to_string(&ol_config_path)
                .map_err(|e| format!("读取 OpenList config.json 失败: {e}"))?;
            serde_json::from_str(&content).unwrap_or_else(|_| json!({}))
        } else {
            json!({})
        };

        if let Some(obj) = root.as_object_mut() {
            obj.insert(
                "temp_dir".to_string(),
                json!(self.paths.temp_dir.to_string_lossy().to_string()),
            );
            obj.insert(
                "bleve_dir".to_string(),
                json!(self.paths.data_dir.join("bleve").to_string_lossy().to_string()),
            );

            if let Some(db_obj) = obj.get_mut("database").and_then(|v| v.as_object_mut()) {
                let db_type = db_obj
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("sqlite3");
                if db_type.eq_ignore_ascii_case("sqlite3") || db_type.is_empty() {
                    db_obj.insert(
                        "db_file".to_string(),
                        json!(self.paths.data_dir.join("data.db").to_string_lossy().to_string()),
                    );
                }
            }

            if let Some(log_obj) = obj.get_mut("log").and_then(|v| v.as_object_mut()) {
                log_obj.insert(
                    "name".to_string(),
                    json!(
                        self.paths
                            .data_dir
                            .join("log")
                            .join("log.log")
                            .to_string_lossy()
                            .to_string()
                    ),
                );
            }

            #[cfg(target_os = "android")]
            let listen_addr = "127.0.0.1".to_string();
            #[cfg(not(target_os = "android"))]
            let listen_addr = if self.config.desktop_tailscale_share.allow_remote_access {
                let pref = self
                    .config
                    .desktop_tailscale_share
                    .preferred_listen_ip
                    .trim();
                if !pref.is_empty() && pref.parse::<std::net::IpAddr>().is_ok() {
                    pref.to_string()
                } else {
                    "0.0.0.0".to_string()
                }
            } else {
                "127.0.0.1".to_string()
            };

            let scheme = obj.entry("scheme").or_insert_with(|| json!({}));
            if let Some(scheme_obj) = scheme.as_object_mut() {
                scheme_obj.insert("address".to_string(), json!(listen_addr));
                scheme_obj.insert("http_port".to_string(), json!(port));
            }
        }

        let updated = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("序列化 OpenList config.json 失败: {e}"))?;
        std::fs::write(&ol_config_path, updated)
            .map_err(|e| format!("写入 OpenList config.json 失败: {e}"))?;

        Ok(())
    }

    /// 启动（或重启）OpenList 守护子进程
    pub async fn start_or_restart(&mut self) -> Result<(), String> {
        self.stop();

        #[cfg(target_os = "android")]
        {
            // Android 端内核优先由 OpenListForegroundService 启动并监听本地 5244（留足首次 SQLite 初始化时间）
            if self.wait_for_http_ready(self.config.preferred_port, 35).await {
                self.active_port = self.config.preferred_port;
                self.external_daemon_alive = true;
                self.applied_proxy_url = self.resolved_proxy.effective_proxy.clone();
                self.last_error = None;
                let _ = self.authenticate_admin().await;
                return Ok(());
            }
        }

        let bin_path = match self.paths.find_openlist_binary() {
            Some(p) => p,
            None => {
                let err = "未找到 OpenList 内核文件，请运行 scripts/fetch-openlist.ps1".to_string();
                self.last_error = Some(err.clone());
                return Err(err);
            }
        };

        let port = Self::select_available_port(self.config.preferred_port);
        self.active_port = port;

        if let Err(e) = self.prepare_data_and_config(&bin_path, port) {
            self.last_error = Some(e.clone());
            return Err(e);
        }

        // 拉起内核前根据当前 VPN/Google 可达性对 SQLite 执行无损待机保护或自动恢复，彻底杜绝无 VPN 时 GoogleDrive 卡死 30s 阻塞阿里/夸克
        crate::vpn_guard::prepare_sqlite_before_openlist_spawn(
            &self.paths.data_dir,
            self.gdrive_status.reachable,
        );

        let mut cmd = Command::new(&bin_path);
        cmd.args([
            "server",
            "--data",
            &self.paths.data_dir.to_string_lossy(),
        ])
        .current_dir(&self.paths.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        // 注入代理与强制国内网盘直连分流环境变量
        if let Some(ref px) = self.resolved_proxy.effective_proxy {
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
        cmd.env("NO_PROXY", &self.resolved_proxy.no_proxy)
            .env("no_proxy", &self.resolved_proxy.no_proxy)
            .env("TEMP", &self.paths.temp_dir)
            .env("TMP", &self.paths.temp_dir)
            .env("TMPDIR", &self.paths.temp_dir);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("拉起 OpenList 守护进程失败: {e}"))?;

        let mut bound = false;
        if let Some(ref job) = self.job_object {
            match job.assign_child(&child) {
                Ok(()) => {
                    bound = WinJobObject::is_supported();
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let msg = format!("绑定 Win32 Job Object 失败: {err}");
                    self.last_error = Some(msg.clone());
                    return Err(msg);
                }
            }
        }

        self.applied_proxy_url = self.resolved_proxy.effective_proxy.clone();
        self.job_bound = bound;
        self.child = Some(child);
        self.last_error = None;

        // 等待本地 HTTP 服务就绪（自动完成首次 SQLite 建表与静态 Admin Token 生成）
        if !self.wait_for_http_ready(port, 45).await {
            let err = format!("OpenList 启动后未能在 127.0.0.1:{port} 响应 HTTP 就绪探针");
            self.last_error = Some(err.clone());
            return Err(err);
        }

        // 自动校验并缓存 Admin Token
        if let Err(err) = self.ensure_authenticated(Some(&bin_path)).await {
            self.last_error = Some(err.clone());
            return Err(err);
        }

        Ok(())
    }

    async fn wait_for_http_ready(&mut self, port: u16, max_attempts: usize) -> bool {
        let url = format!("http://127.0.0.1:{port}/api/public/settings");
        for _ in 0..max_attempts {
            if let Ok(resp) = self.local_http.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        if let Some(ver) = body
                            .pointer("/data/version")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            self.version = ver.to_string();
                        }
                    }
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
        false
    }

    pub async fn authenticate_admin(&mut self) -> Result<String, String> {
        let bin_opt = self.paths.find_openlist_binary();
        self.ensure_authenticated(bin_opt.as_ref()).await
    }

    async fn ensure_authenticated(&mut self, bin_path: Option<&PathBuf>) -> Result<String, String> {
        // 1. 检查 OpenList v4 是否处于首次未初始化状态 (/api/public/init_status)
        let init_status_url = format!(
            "http://127.0.0.1:{}/api/public/init_status",
            self.active_port
        );
        if let Ok(resp) = self.local_http.get(&init_status_url).send().await {
            if let Ok(body) = resp.json::<Value>().await {
                let initialized = body
                    .pointer("/data/initialized")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                if !initialized {
                    let setup_url = format!(
                        "http://127.0.0.1:{}/api/public/init/setup",
                        self.active_port
                    );
                    let setup_resp = self
                        .local_http
                        .post(&setup_url)
                        .json(&json!({
                            "username": "admin",
                            "password": self.config.openlist_admin_password
                        }))
                        .send()
                        .await
                        .map_err(|e| format!("请求 /api/public/init/setup 失败: {e}"))?;
                    let setup_body: Value = setup_resp
                        .json()
                        .await
                        .map_err(|e| format!("解析首次初始化响应失败: {e}"))?;
                    let code = setup_body
                        .get("code")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(500);
                    if code != 200 {
                        let msg = setup_body
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("未知错误");
                        return Err(format!("首次自动初始化管理员失败 ({code}): {msg}"));
                    }
                }
            }
        }

        // 2. 若本地配置已有缓存 Token，先直接调用 /api/admin/storage/list 快速验证
        if !self.config.cached_admin_token.trim().is_empty() {
            let candidate = self.config.cached_admin_token.trim().to_string();
            if let Ok(count) = self.verify_token_with_storage_list(&candidate).await {
                self.admin_token = Some(candidate.clone());
                self.mounted_storages_count = count;
                return Ok(candidate);
            }
        }

        // 3. 标准 HTTP 登录获取 JWT Token (/api/auth/login)
        let login_url = format!("http://127.0.0.1:{}/api/auth/login", self.active_port);
        if let Ok(resp) = self
            .local_http
            .post(&login_url)
            .json(&json!({
                "username": "admin",
                "password": self.config.openlist_admin_password
            }))
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                if body.get("code").and_then(|v| v.as_i64()) == Some(200) {
                    if let Some(jwt) = body.pointer("/data/token").and_then(|v| v.as_str()) {
                        let jwt_str = jwt.to_string();
                        if let Ok(count) = self.verify_token_with_storage_list(&jwt_str).await {
                            self.config.cached_admin_token = jwt_str.clone();
                            let _ = self.config.save(&self.paths.config_file);
                            self.admin_token = Some(jwt_str.clone());
                            self.mounted_storages_count = count;
                            return Ok(jwt_str);
                        }
                    }
                }
            }
        }

        // 4. 兜底：若用户曾使用自定义密码初始化，通过 `openlist admin token` 获取静态管理令牌
        let Some(bin) = bin_path else {
            return Err("无法通过 HTTP 登录 OpenList 管理端，且未找到本地内核二进制路径".to_string());
        };
        let fresh_token = self.fetch_admin_token_via_cli(bin)?;
        let count = self.verify_token_with_storage_list(&fresh_token).await?;

        self.config.cached_admin_token = fresh_token.clone();
        let _ = self.config.save(&self.paths.config_file);
        self.admin_token = Some(fresh_token.clone());
        self.mounted_storages_count = count;
        Ok(fresh_token)
    }

    async fn verify_token_with_storage_list(&self, token: &str) -> Result<usize, String> {
        let url = format!("http://127.0.0.1:{}/api/admin/storage/list", self.active_port);
        let resp = self
            .local_http
            .get(&url)
            .header("Authorization", token)
            .send()
            .await
            .map_err(|e| format!("请求 /api/admin/storage/list 失败: {e}"))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析存储列表 JSON 失败: {e}"))?;

        let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(500);
        if code != 200 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误");
            return Err(format!("管理 Token 校验未通过 ({code}): {msg}"));
        }

        let count = body
            .pointer("/data/content")
            .and_then(|v| v.as_array())
            .map(|arr| arr.len())
            .unwrap_or(0);
        Ok(count)
    }

    pub async fn refresh_storage_summary(&mut self) -> Result<usize, String> {
        let token = match &self.admin_token {
            Some(t) => t.clone(),
            None => self.authenticate_admin().await?,
        };
        let count = self.verify_token_with_storage_list(&token).await?;
        self.mounted_storages_count = count;
        Ok(count)
    }

    /// 检查子进程是否存活（兼容 Windows 受控子进程与 Android ForegroundService 守护进程）
    pub fn check_process_alive(&mut self) -> bool {
        if let Some(ref mut child) = self.child {
            match child.try_wait() {
                Ok(Some(_exit_status)) => {
                    self.child = None;
                    self.job_bound = false;
                    self.admin_token = None;
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            self.external_daemon_alive
        }
    }

    /// 异步探活：在 Android ForegroundService 托管模式下通过本地 HTTP 探针实时同步存活与管理鉴权状态
    pub async fn probe_and_sync_health(&mut self) -> bool {
        if self.child.is_some() {
            return self.check_process_alive();
        }
        if self.wait_for_http_ready(self.active_port, 2).await {
            self.external_daemon_alive = true;
            self.last_error = None;
            if self.admin_token.is_none() {
                let _ = self.authenticate_admin().await;
            }
            return true;
        }
        self.external_daemon_alive = false;
        false
    }

    /// 判断生效代理是否发生变化（用于系统 VPN 开关自动热重载）
    pub fn has_proxy_changed(&self, latest: &ResolvedProxy) -> bool {
        self.applied_proxy_url != latest.effective_proxy
    }

    /// 优雅终止 OpenList 子进程
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.external_daemon_alive = false;
        self.job_bound = false;
        self.admin_token = None;
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.active_port)
    }

    /// 获取本地免代理 HTTP 客户端、Base URL 与有效管理令牌（若尚未鉴权则自动触发鉴权）
    pub async fn client_and_credentials(&mut self) -> Result<(reqwest::Client, String, String), String> {
        if !self.check_process_alive() {
            self.start_or_restart().await?;
        }
        let token = match &self.admin_token {
            Some(t) => t.clone(),
            None => self.authenticate_admin().await?,
        };
        Ok((self.local_http.clone(), self.base_url(), token))
    }

    pub fn snapshot(&mut self) -> EngineStatusSnapshot {
        let alive = self.check_process_alive();
        let state = if alive {
            EngineRunState::Running
        } else if self.last_error.is_some() {
            EngineRunState::Error
        } else {
            EngineRunState::Stopped
        };

        let pid = self.child.as_ref().map(|c| c.id());
        let binary_path = self
            .paths
            .find_openlist_binary()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "未找到内核".to_string());

        EngineStatusSnapshot {
            state,
            pid,
            port: self.active_port,
            base_url: self.base_url(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            version: self.version.clone(),
            binary_path,
            data_dir: self.paths.data_dir.to_string_lossy().to_string(),
            bin_dir: self.paths.bin_dir.to_string_lossy().to_string(),
            temp_dir: self.paths.temp_dir.to_string_lossy().to_string(),
            webview_dir: self.paths.webview_dir.to_string_lossy().to_string(),
            job_object_bound: self.job_bound,
            zero_appdata_compliant: self.paths.is_zero_appdata_compliant(),
            admin_authenticated: self.admin_token.is_some(),
            mounted_storages_count: self.mounted_storages_count,
            proxy: self.resolved_proxy.clone(),
            google_drive: self.gdrive_status.clone(),
            standby_drives: crate::vpn_guard::read_standby_mounts(&self.paths.data_dir),
            ink_color: self.config.ink_color.clone(),
            close_to_tray: self.config.close_to_tray,
            keep_alive_background: self.config.keep_alive_background,
            preferences: self.config.preferences_dto(),
            last_error: self.last_error.clone(),
        }
    }
}

impl Drop for OpenListManager {
    fn drop(&mut self) {
        self.stop();
    }
}
